use std::collections::{BTreeMap, VecDeque};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use playdqmj1_core::proto::{
    BattleTeamSnapshot, ClientMessage, KeyId, League, MatchEndReason, MatchEnded, MatchStarted,
    Nickname, ProtocolErrorFrame, QueueJoin, QueueStatus, RoomCode, RoomCreate, RoomCreated,
    RoomJoin, RoomRole, ServerMessage, SubmitTurnOrders,
};

use crate::auth::{random_u32, unix_timestamp_secs};
use crate::error::ServerError;
use crate::pvp::match_state::{ActiveMatch, PlayerSeat};
use crate::pvp::room::{
    WaitingRoom, allocate_room_code, join_live_match_as_spectator, join_waiting_room_spectator,
    leave_waiting_room,
};
use crate::rules::LoadedRules;
use crate::storage::{MatchRecord, StorageHandle};

pub type SessionId = u64;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SessionIdentity {
    pub session_id: SessionId,
    pub key_id: KeyId,
    pub nickname: Nickname,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Delivery {
    pub recipients: Vec<SessionId>,
    pub message: ServerMessage,
}

impl Delivery {
    pub fn single(session_id: SessionId, message: ServerMessage) -> Self {
        Self {
            recipients: vec![session_id],
            message,
        }
    }

    pub const fn broadcast(recipients: Vec<SessionId>, message: ServerMessage) -> Self {
        Self {
            recipients,
            message,
        }
    }
}

#[derive(Debug, Clone, Copy)]
struct QueuedPlayer {
    seat: PlayerSeat,
    team: BattleTeamSnapshot,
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
pub(crate) struct HubInner {
    next_session_id: SessionId,
    next_match_id: u64,
    max_rooms: usize,
    max_queue_size: usize,
    pub(crate) max_spectators: usize,
    turn_timeout: Duration,
    vanilla_queue: VecDeque<QueuedPlayer>,
    untested_queue: VecDeque<QueuedPlayer>,
    pub(crate) waiting_rooms: BTreeMap<RoomCode, WaitingRoom>,
    pub(crate) matches: BTreeMap<u64, ActiveMatch>,
    pub(crate) room_to_match: BTreeMap<RoomCode, u64>,
    pub(crate) locations: BTreeMap<SessionId, SessionLocation>,
}

#[derive(Debug, Clone)]
pub struct PvpHub {
    inner: Arc<Mutex<HubInner>>,
    rules: Arc<LoadedRules>,
    storage: StorageHandle,
}

impl PvpHub {
    pub fn new(
        rules: Arc<LoadedRules>,
        storage: StorageHandle,
        max_rooms: usize,
        max_queue_size: usize,
        max_spectators: usize,
        turn_timeout: Duration,
    ) -> Self {
        let next_match_id = storage.initial_next_match_id();
        let inner = HubInner {
            next_session_id: 1,
            next_match_id,
            max_rooms,
            max_queue_size,
            max_spectators,
            turn_timeout,
            vanilla_queue: VecDeque::new(),
            untested_queue: VecDeque::new(),
            waiting_rooms: BTreeMap::new(),
            matches: BTreeMap::new(),
            room_to_match: BTreeMap::new(),
            locations: BTreeMap::new(),
        };
        Self {
            inner: Arc::new(Mutex::new(inner)),
            rules,
            storage,
        }
    }

    pub fn allocate_session_id(&self) -> Result<SessionId, ServerError> {
        let mut guard = self.inner.lock().map_err(|_| ServerError::LockPoisoned)?;
        let id = guard.next_session_id;
        guard.next_session_id = guard.next_session_id.wrapping_add(1).max(1);
        Ok(id)
    }

    pub fn register_session(&self, session_id: SessionId) -> Result<(), ServerError> {
        let mut guard = self.inner.lock().map_err(|_| ServerError::LockPoisoned)?;
        guard.locations.insert(session_id, SessionLocation::Idle);
        Ok(())
    }

    pub fn active_location_count(&self) -> usize {
        self.inner.lock().map_or(0, |g| g.locations.len())
    }

    pub fn handle_client_message(
        &self,
        ident: SessionIdentity,
        msg: &ClientMessage,
    ) -> Vec<Delivery> {
        let outcome = match *msg {
            ClientMessage::Ping { seq } => {
                return vec![Delivery::single(
                    ident.session_id,
                    ServerMessage::Pong { seq },
                )];
            }
            ClientMessage::QueueJoin(req) => self.handle_queue_join(ident, req),
            ClientMessage::QueueLeave => Ok(self.handle_queue_leave(ident.session_id)),
            ClientMessage::RoomCreate(req) => self.handle_room_create(ident, req),
            ClientMessage::RoomJoin(req) => self.handle_room_join(ident, req),
            ClientMessage::RoomLeave => Ok(self.handle_room_leave(ident.session_id)),
            ClientMessage::SubmitTurnOrders(orders) => {
                self.handle_submit_orders(ident.session_id, orders)
            }
            ClientMessage::Forfeit { match_id } => self.handle_forfeit(ident.session_id, match_id),
            ClientMessage::Auth(_) => Err(ServerError::InvalidAction(0)),
        };
        match outcome {
            Ok(deliveries) => deliveries,
            Err(err) => {
                let (code, detail_code) = err.protocol_code();
                vec![Delivery::single(
                    ident.session_id,
                    ServerMessage::Error(ProtocolErrorFrame { code, detail_code }),
                )]
            }
        }
    }

    pub fn handle_disconnect(&self, session_id: SessionId) -> Vec<Delivery> {
        let Ok(mut guard) = self.inner.lock() else {
            return Vec::new();
        };
        let Some(loc) = guard.locations.remove(&session_id) else {
            return Vec::new();
        };
        match loc {
            SessionLocation::Idle => Vec::new(),
            SessionLocation::Queued(league) => {
                remove_from_queue(queue_mut(&mut guard, league), session_id);
                Vec::new()
            }
            SessionLocation::InRoom(code) => leave_waiting_room(&mut guard, code, session_id),
            SessionLocation::SpectatingMatch(match_id) => {
                if let Some(m) = guard.matches.get_mut(&match_id) {
                    m.spectators.retain(|&s| s != session_id);
                }
                Vec::new()
            }
            SessionLocation::InMatch(match_id) => self.finish_forfeit_locked(
                &mut guard,
                session_id,
                match_id,
                MatchEndReason::Disconnect,
            ),
        }
    }

    pub fn expire_timed_out_turns(&self, now: Instant) -> Vec<Delivery> {
        let Ok(mut guard) = self.inner.lock() else {
            return Vec::new();
        };
        let timeout = guard.turn_timeout;
        let expired: Vec<(u64, u8)> = guard
            .matches
            .iter()
            .filter_map(|(&id, active)| {
                active
                    .check_turn_timeout(now, timeout)
                    .map(|winner| (id, winner))
            })
            .collect();
        let mut deliveries = Vec::new();
        for (match_id, winner_side) in expired {
            deliveries.extend(self.conclude_match_locked(
                &mut guard,
                match_id,
                winner_side,
                MatchEndReason::Timeout,
            ));
        }
        deliveries
    }

    fn handle_queue_join(
        &self,
        ident: SessionIdentity,
        req: QueueJoin,
    ) -> Result<Vec<Delivery>, ServerError> {
        self.rules.validate_team(req.league, &req.team)?;
        let mut guard = self.inner.lock().map_err(|_| ServerError::LockPoisoned)?;
        ensure_idle(&guard, ident.session_id)?;
        let (max_rooms, max_queue) = (guard.max_rooms, guard.max_queue_size);
        let active_rooms = guard.waiting_rooms.len() + guard.matches.len();
        let queue = queue_mut(&mut guard, req.league);
        if queue.iter().any(|e| e.seat.key_id == ident.key_id) {
            return Err(ServerError::SelfMatchForbidden);
        }
        if let Some(pos) = queue.iter().position(|e| e.seat.key_id != ident.key_id) {
            if active_rooms >= max_rooms {
                return Err(ServerError::RoomFull);
            }
            let prng_seed = random_prng_seed()?;
            let opponent = queue.remove(pos).ok_or(ServerError::RoomFull)?;
            return Ok(start_match_locked(
                &mut guard,
                MatchStartSpec::ranked(req.league, opponent, seat_of(ident), &req.team, prng_seed),
            ));
        }
        enqueue_waiting(&mut guard, req.league, seat_of(ident), req.team, max_queue)
    }

    fn handle_queue_leave(&self, session_id: SessionId) -> Vec<Delivery> {
        let Ok(mut guard) = self.inner.lock() else {
            return Vec::new();
        };
        if let Some(SessionLocation::Queued(league)) = guard.locations.get(&session_id).copied() {
            remove_from_queue(queue_mut(&mut guard, league), session_id);
            guard.locations.insert(session_id, SessionLocation::Idle);
        }
        Vec::new()
    }

    fn handle_room_create(
        &self,
        ident: SessionIdentity,
        req: RoomCreate,
    ) -> Result<Vec<Delivery>, ServerError> {
        self.rules.validate_team(req.league, &req.team)?;
        let mut guard = self.inner.lock().map_err(|_| ServerError::LockPoisoned)?;
        ensure_idle(&guard, ident.session_id)?;
        if guard.waiting_rooms.len() + guard.matches.len() >= guard.max_rooms {
            return Err(ServerError::RoomFull);
        }
        let code = allocate_room_code(&guard)?;
        guard.waiting_rooms.insert(
            code,
            WaitingRoom {
                code,
                league: req.league,
                allow_spectators: req.allow_spectators,
                host: seat_of(ident),
                host_team: req.team,
                spectators: Vec::new(),
            },
        );
        guard
            .locations
            .insert(ident.session_id, SessionLocation::InRoom(code));
        Ok(vec![Delivery::single(
            ident.session_id,
            ServerMessage::RoomCreated(RoomCreated {
                code,
                league: req.league,
            }),
        )])
    }

    fn handle_room_join(
        &self,
        ident: SessionIdentity,
        req: RoomJoin,
    ) -> Result<Vec<Delivery>, ServerError> {
        let mut guard = self.inner.lock().map_err(|_| ServerError::LockPoisoned)?;
        ensure_idle(&guard, ident.session_id)?;
        if let Some(&match_id) = guard.room_to_match.get(&req.code) {
            return join_live_match_as_spectator(&mut guard, match_id, ident.session_id, req.role);
        }
        let Some(room) = guard.waiting_rooms.get(&req.code) else {
            return Err(ServerError::RoomNotFound);
        };
        match req.role {
            RoomRole::Spectator => {
                join_waiting_room_spectator(&mut guard, req.code, ident.session_id)
            }
            RoomRole::Player => {
                if room.host.key_id == ident.key_id {
                    return Err(ServerError::SelfMatchForbidden);
                }
                let Some(team) = req.team else {
                    return Err(ServerError::InvalidTeam(0));
                };
                self.rules.validate_team(room.league, &team)?;
                let prng_seed = random_prng_seed()?;
                let Some(room) = guard.waiting_rooms.remove(&req.code) else {
                    return Err(ServerError::RoomNotFound);
                };
                Ok(start_match_locked(
                    &mut guard,
                    MatchStartSpec {
                        league: room.league,
                        ranked: false,
                        p0: (room.host, room.host_team),
                        p1: (seat_of(ident), &team),
                        allow_spectators: room.allow_spectators,
                        spectators: room.spectators,
                        room_code: Some(room.code),
                        prng_seed,
                    },
                ))
            }
        }
    }

    fn handle_room_leave(&self, session_id: SessionId) -> Vec<Delivery> {
        let Ok(mut guard) = self.inner.lock() else {
            return Vec::new();
        };
        match guard.locations.get(&session_id).copied() {
            Some(SessionLocation::InRoom(code)) => {
                guard.locations.insert(session_id, SessionLocation::Idle);
                leave_waiting_room(&mut guard, code, session_id)
            }
            Some(SessionLocation::SpectatingMatch(match_id)) => {
                if let Some(m) = guard.matches.get_mut(&match_id) {
                    m.spectators.retain(|&s| s != session_id);
                }
                guard.locations.insert(session_id, SessionLocation::Idle);
                Vec::new()
            }
            _ => Vec::new(),
        }
    }

    fn handle_submit_orders(
        &self,
        session_id: SessionId,
        orders: SubmitTurnOrders,
    ) -> Result<Vec<Delivery>, ServerError> {
        let battle_rules = self.rules.battle_rules()?;
        let mut guard = self.inner.lock().map_err(|_| ServerError::LockPoisoned)?;
        let Some(SessionLocation::InMatch(match_id)) = guard.locations.get(&session_id).copied()
        else {
            return Err(ServerError::NotInMatch);
        };
        let Some(active) = guard.matches.get_mut(&match_id) else {
            return Err(ServerError::NotInMatch);
        };
        let ready = active.submit_orders(session_id, orders, &self.rules)?;
        if !ready {
            return Ok(Vec::new());
        }
        let outcome = match active.resolve_ready_turn(&battle_rules) {
            Ok(Some(out)) => out,
            Ok(None) => return Ok(Vec::new()),
            Err(err) => {
                active.clear_pending_for(session_id);
                return Err(err);
            }
        };
        let mut deliveries = vec![Delivery::broadcast(
            active.all_recipients(),
            ServerMessage::TurnResolved(outcome.resolved),
        )];
        if let Some((winner_side, reason)) = outcome.finished {
            deliveries.extend(self.conclude_match_locked(
                &mut guard,
                match_id,
                winner_side,
                reason,
            ));
        }
        Ok(deliveries)
    }

    fn handle_forfeit(
        &self,
        session_id: SessionId,
        match_id: u64,
    ) -> Result<Vec<Delivery>, ServerError> {
        let mut guard = self.inner.lock().map_err(|_| ServerError::LockPoisoned)?;
        let Some(SessionLocation::InMatch(active_id)) = guard.locations.get(&session_id).copied()
        else {
            return Err(ServerError::NotInMatch);
        };
        if active_id != match_id {
            return Err(ServerError::NotInMatch);
        }
        Ok(self.finish_forfeit_locked(&mut guard, session_id, match_id, MatchEndReason::Forfeit))
    }

    fn finish_forfeit_locked(
        &self,
        guard: &mut HubInner,
        leaver_session: SessionId,
        match_id: u64,
        reason: MatchEndReason,
    ) -> Vec<Delivery> {
        let Some(active) = guard.matches.get(&match_id) else {
            return Vec::new();
        };
        let winner_side = match active.side_of(leaver_session) {
            Some(0) => 1,
            Some(1) => 0,
            _ => return Vec::new(),
        };
        self.conclude_match_locked(guard, match_id, winner_side, reason)
    }

    fn conclude_match_locked(
        &self,
        guard: &mut HubInner,
        match_id: u64,
        winner_side: u8,
        reason: MatchEndReason,
    ) -> Vec<Delivery> {
        let Some(active) = guard.matches.remove(&match_id) else {
            return Vec::new();
        };
        guard.room_to_match.retain(|_, &mut mid| mid != match_id);
        let (rating_delta_p0, rating_delta_p1) =
            self.persist_match_result(&active, match_id, winner_side, reason);
        let recipients = active.all_recipients();
        for &sid in &recipients {
            if let Some(loc) = guard.locations.get_mut(&sid) {
                *loc = SessionLocation::Idle;
            }
        }
        vec![Delivery::broadcast(
            recipients,
            ServerMessage::MatchEnded(MatchEnded {
                match_id,
                winner_side,
                reason,
                rating_delta_p0,
                rating_delta_p1,
            }),
        )]
    }

    fn persist_match_result(
        &self,
        active: &ActiveMatch,
        match_id: u64,
        winner_side: u8,
        reason: MatchEndReason,
    ) -> (i16, i16) {
        if !active.ranked {
            return (0, 0);
        }
        let Ok(elo) = self.storage.compute_and_apply_elo(
            active.league,
            active.players[0].key_id,
            active.players[1].key_id,
            winner_side,
        ) else {
            tracing::error!(match_id, "failed to compute authoritative elo");
            return (0, 0);
        };
        if let Err(err) = self.storage.try_record_match(MatchRecord {
            match_id,
            league: active.league,
            p0_key_id: active.players[0].key_id,
            p1_key_id: active.players[1].key_id,
            winner_side,
            end_reason: reason,
            turns: active.state.turn,
            p0_new_rating: elo.p0_new,
            p1_new_rating: elo.p1_new,
            p0_delta: elo.p0_delta,
            p1_delta: elo.p1_delta,
            finished_at_s: unix_timestamp_secs(),
        }) {
            tracing::error!(match_id, error = %err, "failed to enqueue match record");
        }
        (elo.p0_delta, elo.p1_delta)
    }
}

fn seat_of(ident: SessionIdentity) -> PlayerSeat {
    PlayerSeat {
        session_id: ident.session_id,
        key_id: ident.key_id,
        nickname: ident.nickname,
    }
}

fn queue_mut(guard: &mut HubInner, league: League) -> &mut VecDeque<QueuedPlayer> {
    match league {
        League::Vanilla => &mut guard.vanilla_queue,
        League::Untested => &mut guard.untested_queue,
    }
}

fn remove_from_queue(queue: &mut VecDeque<QueuedPlayer>, session_id: SessionId) {
    queue.retain(|entry| entry.seat.session_id != session_id);
}

fn ensure_idle(guard: &HubInner, session_id: SessionId) -> Result<(), ServerError> {
    match guard.locations.get(&session_id).copied() {
        Some(SessionLocation::Idle) => Ok(()),
        _ => Err(ServerError::InvalidAction(10)),
    }
}

fn random_prng_seed() -> Result<[u32; 4], ServerError> {
    Ok([random_u32()?, random_u32()?, random_u32()?, random_u32()?])
}

fn enqueue_waiting(
    guard: &mut HubInner,
    league: League,
    seat: PlayerSeat,
    team: BattleTeamSnapshot,
    max_queue: usize,
) -> Result<Vec<Delivery>, ServerError> {
    let queue = queue_mut(guard, league);
    if queue.len() >= max_queue {
        return Err(ServerError::RoomFull);
    }
    let session_id = seat.session_id;
    queue.push_back(QueuedPlayer { seat, team });
    let waiting_count = u32::try_from(queue.len()).unwrap_or(u32::MAX);
    guard
        .locations
        .insert(session_id, SessionLocation::Queued(league));
    Ok(vec![Delivery::single(
        session_id,
        ServerMessage::QueueStatus(QueueStatus {
            league,
            waiting_count,
        }),
    )])
}

struct MatchStartSpec<'a> {
    league: League,
    ranked: bool,
    p0: (PlayerSeat, BattleTeamSnapshot),
    p1: (PlayerSeat, &'a BattleTeamSnapshot),
    allow_spectators: bool,
    spectators: Vec<SessionId>,
    room_code: Option<RoomCode>,
    prng_seed: [u32; 4],
}

impl<'a> MatchStartSpec<'a> {
    const fn ranked(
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

fn match_started_frame(
    match_id: u64,
    league: League,
    your_side: u8,
    opponent_nick: Nickname,
    initial_state: &playdqmj1_core::sim::BattleState,
) -> ServerMessage {
    ServerMessage::MatchStarted(MatchStarted {
        match_id,
        league,
        your_side,
        opponent_nick,
        initial_state: *initial_state,
    })
}

fn start_match_locked(guard: &mut HubInner, spec: MatchStartSpec<'_>) -> Vec<Delivery> {
    let match_id = guard.next_match_id;
    guard.next_match_id = guard.next_match_id.wrapping_add(1).max(1);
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
    let state = active.state;
    let mut deliveries = vec![
        Delivery::single(
            spec.p0.0.session_id,
            match_started_frame(match_id, spec.league, 0, spec.p1.0.nickname, &state),
        ),
        Delivery::single(
            spec.p1.0.session_id,
            match_started_frame(match_id, spec.league, 1, spec.p0.0.nickname, &state),
        ),
    ];
    if !active.spectators.is_empty() {
        for &s_id in &active.spectators {
            guard
                .locations
                .insert(s_id, SessionLocation::SpectatingMatch(match_id));
        }
        deliveries.push(Delivery::broadcast(
            active.spectators.clone(),
            match_started_frame(match_id, spec.league, 2, spec.p0.0.nickname, &state),
        ));
    }
    guard
        .locations
        .insert(spec.p0.0.session_id, SessionLocation::InMatch(match_id));
    guard
        .locations
        .insert(spec.p1.0.session_id, SessionLocation::InMatch(match_id));
    if let Some(code) = spec.room_code {
        guard.room_to_match.insert(code, match_id);
    }
    guard.matches.insert(match_id, active);
    deliveries
}
