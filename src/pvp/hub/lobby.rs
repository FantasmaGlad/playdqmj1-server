use std::collections::{BTreeMap, VecDeque};
use std::sync::{Arc, Mutex};

use playdqmj1_core::proto::{
    BattleTeamSnapshot, League, MatchStarted, Nickname, QueueStatus, RoomCode, ServerMessage,
};

use super::{Delivery, SessionId};
use crate::error::ServerError;
use crate::pvp::match_state::{ActiveMatch, PlayerSeat};
use crate::pvp::room::WaitingRoom;

pub(crate) type SharedMatch = Arc<Mutex<ActiveMatch>>;

#[derive(Debug, Clone, Copy)]
pub(crate) struct QueuedPlayer {
    pub seat: PlayerSeat,
    pub team: BattleTeamSnapshot,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum SessionLocation {
    Idle,
    Queued(League),
    InRoom(RoomCode),
    InMatch(u64),
    SpectatingMatch(u64),
}

#[derive(Debug)]
pub(crate) struct Lobby {
    pub next_session_id: SessionId,
    pub next_match_id: u64,
    pub max_rooms: usize,
    pub max_queue_size: usize,
    pub max_spectators: usize,
    pub vanilla_queue: VecDeque<QueuedPlayer>,
    pub untested_queue: VecDeque<QueuedPlayer>,
    pub waiting_rooms: BTreeMap<RoomCode, WaitingRoom>,
    pub matches: BTreeMap<u64, SharedMatch>,
    pub room_to_match: BTreeMap<RoomCode, u64>,
    pub locations: BTreeMap<SessionId, SessionLocation>,
    pub stopping: bool,
}

impl Lobby {
    pub fn new(
        next_match_id: u64,
        max_rooms: usize,
        max_queue_size: usize,
        max_spectators: usize,
    ) -> Self {
        Self {
            next_session_id: 1,
            next_match_id,
            max_rooms,
            max_queue_size,
            max_spectators,
            vanilla_queue: VecDeque::new(),
            untested_queue: VecDeque::new(),
            waiting_rooms: BTreeMap::new(),
            matches: BTreeMap::new(),
            room_to_match: BTreeMap::new(),
            locations: BTreeMap::new(),
            stopping: false,
        }
    }

    pub fn queue_mut(&mut self, league: League) -> &mut VecDeque<QueuedPlayer> {
        match league {
            League::Vanilla => &mut self.vanilla_queue,
            League::Untested => &mut self.untested_queue,
        }
    }

    pub fn ensure_idle(&self, session_id: SessionId) -> Result<(), ServerError> {
        if self.stopping {
            return Err(ServerError::Stopping);
        }
        match self.locations.get(&session_id).copied() {
            Some(SessionLocation::Idle) => Ok(()),
            _ => Err(ServerError::InvalidAction(10)),
        }
    }

    pub fn rooms_in_use(&self) -> usize {
        self.waiting_rooms.len() + self.matches.len()
    }

    pub fn enqueue(
        &mut self,
        league: League,
        seat: PlayerSeat,
        team: BattleTeamSnapshot,
    ) -> Result<Vec<Delivery>, ServerError> {
        let max_queue = self.max_queue_size;
        let queue = self.queue_mut(league);
        if queue.len() >= max_queue {
            return Err(ServerError::RoomFull);
        }
        let session_id = seat.session_id;
        queue.push_back(QueuedPlayer { seat, team });
        let waiting_count = u32::try_from(queue.len()).unwrap_or(u32::MAX);
        self.locations
            .insert(session_id, SessionLocation::Queued(league));
        Ok(vec![Delivery::single(
            session_id,
            ServerMessage::QueueStatus(QueueStatus {
                league,
                waiting_count,
            }),
        )])
    }

    pub fn release(&mut self, recipients: &[SessionId]) {
        for session_id in recipients {
            if let Some(location) = self.locations.get_mut(session_id) {
                *location = SessionLocation::Idle;
            }
        }
    }

    pub fn start_match(&mut self, spec: MatchStartSpec<'_>) -> (Vec<Delivery>, SharedMatch) {
        let match_id = self.next_match_id;
        self.next_match_id = self.next_match_id.wrapping_add(1).max(1);
        let mut active = ActiveMatch::new(
            match_id,
            spec.league,
            spec.ranked,
            (spec.p0.0, &spec.p0.1),
            spec.p1,
            spec.allow_spectators,
            spec.prng_seed,
        );
        active.spectators = spec.spectators;
        active.room_code = spec.room_code;
        let deliveries = self.announce_start(&active, spec.p0.0, spec.p1.0);
        if let Some(code) = spec.room_code {
            self.room_to_match.insert(code, match_id);
        }
        let shared = Arc::new(Mutex::new(active));
        self.matches.insert(match_id, Arc::clone(&shared));
        (deliveries, shared)
    }

    fn announce_start(
        &mut self,
        active: &ActiveMatch,
        p0: PlayerSeat,
        p1: PlayerSeat,
    ) -> Vec<Delivery> {
        let started = |side, opponent: Nickname| match_started_frame(active, side, opponent);
        let mut deliveries = vec![
            Delivery::single(p0.session_id, started(0, p1.player.nickname)),
            Delivery::single(p1.session_id, started(1, p0.player.nickname)),
        ];
        if !active.spectators.is_empty() {
            for &spectator in &active.spectators {
                self.locations
                    .insert(spectator, SessionLocation::SpectatingMatch(active.match_id));
            }
            deliveries.push(Delivery::broadcast(
                active.spectators.clone(),
                started(2, p0.player.nickname),
            ));
        }
        for seat in [p0, p1] {
            self.locations
                .insert(seat.session_id, SessionLocation::InMatch(active.match_id));
        }
        deliveries
    }
}

pub(crate) fn match_started_frame(
    active: &ActiveMatch,
    your_side: u8,
    opponent_nick: Nickname,
) -> ServerMessage {
    ServerMessage::MatchStarted(MatchStarted {
        match_id: active.match_id,
        league: active.league,
        your_side,
        opponent_nick,
        initial_state: active.state,
    })
}

pub(crate) struct MatchStartSpec<'a> {
    pub league: League,
    pub ranked: bool,
    pub p0: (PlayerSeat, BattleTeamSnapshot),
    pub p1: (PlayerSeat, &'a BattleTeamSnapshot),
    pub allow_spectators: bool,
    pub spectators: Vec<SessionId>,
    pub room_code: Option<RoomCode>,
    pub prng_seed: [u32; 4],
}

impl<'a> MatchStartSpec<'a> {
    pub const fn ranked(
        league: League,
        opponent: QueuedPlayer,
        p1: PlayerSeat,
        p1_team: &'a BattleTeamSnapshot,
        prng_seed: [u32; 4],
    ) -> Self {
        Self {
            league,
            ranked: true,
            p0: (opponent.seat, opponent.team),
            p1: (p1, p1_team),
            allow_spectators: false,
            spectators: Vec::new(),
            room_code: None,
            prng_seed,
        }
    }
}
