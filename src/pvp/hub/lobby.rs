use std::collections::BTreeMap;
use std::sync::Arc;

use playdqmj1_core::proto::{KeyId, League, RoomCode};
use tokio::sync::Notify;

use super::deadlines::{Deadlines, Subject};
use crate::pvp::match_state::{Contender, SharedMatch};
use crate::pvp::refusal::Refusal;
use crate::pvp::session::{Session, SessionId};

pub(super) type KnownRatings = [Option<i32>; 2];

pub(super) const fn league_index(league: League) -> usize {
    match league {
        League::Vanilla => 0,
        League::Untested => 1,
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Position {
    Queue(League),
    Room(RoomCode),
    Match(u64),
}

#[derive(Debug, Default)]
struct PlayerEntry {
    sessions: usize,
    position: Option<Position>,
    ratings: KnownRatings,
}

#[derive(Debug)]
pub(super) enum Stage {
    Waiting(Box<Contender>),
    Playing(u64),
}

#[derive(Debug)]
pub(super) struct Room {
    pub league: League,
    pub allow_spectators: bool,
    pub spectators: Vec<Session>,
    pub stage: Stage,
}

#[derive(Debug)]
pub(super) struct Lobby {
    next_session_id: SessionId,
    next_match_id: u64,
    pub sessions: BTreeMap<SessionId, Session>,
    players: BTreeMap<KeyId, PlayerEntry>,
    pub watching: BTreeMap<SessionId, RoomCode>,
    pub queues: [Option<Contender>; 2],
    rooms: BTreeMap<RoomCode, Room>,
    waiting_rooms: usize,
    pub matches: BTreeMap<u64, SharedMatch>,
    pub deadlines: Deadlines,
    pub stopping: bool,
}

impl Lobby {
    pub fn new(next_match_id: u64, sooner_deadline: Arc<Notify>) -> Self {
        Self {
            next_session_id: 1,
            next_match_id,
            sessions: BTreeMap::new(),
            players: BTreeMap::new(),
            watching: BTreeMap::new(),
            queues: [None, None],
            rooms: BTreeMap::new(),
            waiting_rooms: 0,
            matches: BTreeMap::new(),
            deadlines: Deadlines::new(sooner_deadline),
            stopping: false,
        }
    }

    pub fn take_session_id(&mut self) -> SessionId {
        let id = self.next_session_id;
        self.next_session_id = id.wrapping_add(1).max(1);
        id
    }

    pub fn take_match_id(&mut self) -> u64 {
        let id = self.next_match_id;
        self.next_match_id = id.wrapping_add(1).max(1);
        id
    }

    pub fn enter(&mut self, session: &Session) {
        self.sessions.insert(session.id(), session.clone());
        self.players.entry(session.key_id()).or_default().sessions += 1;
    }

    pub fn exit(&mut self, session: &Session) {
        if self.sessions.remove(&session.id()).is_some()
            && let Some(entry) = self.players.get_mut(&session.key_id())
        {
            entry.sessions -= 1;
        }
        self.forget_if_unused(session.key_id());
    }

    pub fn position(&self, player: KeyId) -> Option<Position> {
        self.players.get(&player)?.position
    }

    pub fn take_position(&mut self, player: KeyId, position: Position) {
        self.players.entry(player).or_default().position = Some(position);
    }

    pub fn leave_position(&mut self, player: KeyId, position: Position) {
        if let Some(entry) = self.players.get_mut(&player)
            && entry.position == Some(position)
        {
            entry.position = None;
        }
        self.forget_if_unused(player);
    }

    fn forget_if_unused(&mut self, player: KeyId) {
        let unused = |entry: &PlayerEntry| entry.sessions == 0 && entry.position.is_none();
        if self.players.get(&player).is_some_and(unused) {
            self.players.remove(&player);
        }
    }

    pub fn ensure_free(&self, session: &Session) -> Result<(), Refusal> {
        if self.stopping {
            return Err(Refusal::Draining);
        }
        let watching = self.watching.contains_key(&session.id());
        if watching || self.position(session.key_id()).is_some() {
            return Err(Refusal::AlreadyEngaged);
        }
        Ok(())
    }

    pub fn rating(&self, player: KeyId, league: League) -> Option<i32> {
        self.players.get(&player)?.ratings[league_index(league)]
    }

    pub fn learn_ratings(&mut self, player: KeyId, stored: KnownRatings) {
        if let Some(entry) = self.players.get_mut(&player) {
            for (known, stored) in entry.ratings.iter_mut().zip(stored) {
                *known = known.or(stored);
            }
        }
    }

    pub fn update_rating(&mut self, player: KeyId, league: League, rating: i32) {
        if let Some(entry) = self.players.get_mut(&player) {
            entry.ratings[league_index(league)] = Some(rating);
        }
    }

    pub fn leave_queue_held_by(&mut self, session: &Session, league: League) {
        let queue = &mut self.queues[league_index(league)];
        if queue
            .as_ref()
            .is_some_and(|waiting| waiting.session.id() == session.id())
        {
            *queue = None;
            self.leave_position(session.key_id(), Position::Queue(league));
        }
    }

    pub const fn waiting_rooms(&self) -> usize {
        self.waiting_rooms
    }

    pub fn room(&self, code: RoomCode) -> Option<&Room> {
        self.rooms.get(&code)
    }

    pub fn room_mut(&mut self, code: RoomCode) -> Option<&mut Room> {
        self.rooms.get_mut(&code)
    }

    pub fn open_room(&mut self, code: RoomCode, room: Room) {
        self.waiting_rooms += usize::from(room.is_waiting());
        if let Some(replaced) = self.rooms.insert(code, room) {
            self.waiting_rooms -= usize::from(replaced.is_waiting());
        }
    }

    pub fn change_stage(&mut self, code: RoomCode, stage: Stage) {
        if let Some(mut room) = self.close_room(code) {
            room.stage = stage;
            self.open_room(code, room);
        }
    }

    pub fn close_room(&mut self, code: RoomCode) -> Option<Room> {
        let room = self.rooms.remove(&code)?;
        self.deadlines.clear(Subject::Room(code));
        self.waiting_rooms -= usize::from(room.is_waiting());
        Some(room)
    }
}

impl Room {
    const fn is_waiting(&self) -> bool {
        matches!(self.stage, Stage::Waiting(_))
    }
}
