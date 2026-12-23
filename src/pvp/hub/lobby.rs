use std::collections::BTreeMap;
use std::sync::Arc;

use playdqmj1_core::proto::{KeyId, League, RoomCode};
use tokio::sync::Notify;

use super::deadlines::{Deadlines, Subject};
use super::series::Series;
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
    sessions: Vec<SessionId>,
    position: Option<Position>,
    last_room: Option<RoomCode>,
    ratings: KnownRatings,
}

#[derive(Debug)]
pub(super) struct Rematch {
    pub match_id: u64,
    pub sides: [Contender; 2],
    pub asked: Option<usize>,
}

impl Rematch {
    pub fn players(&self) -> [KeyId; 2] {
        self.sides.each_ref().map(|side| side.session.key_id())
    }
}

#[derive(Debug)]
pub(super) enum Stage {
    Waiting(Box<Contender>),
    Playing(u64),
    Over(Box<Rematch>),
}

#[derive(Debug)]
pub(super) struct Room {
    pub league: League,
    pub allow_spectators: bool,
    pub spectators: Vec<Session>,
    pub stage: Stage,
    pub series: Series,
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
    kept_rooms: BTreeMap<u64, RoomCode>,
    pub matches: BTreeMap<u64, SharedMatch>,
    pub deadlines: Deadlines,
    pub stop_at_ms: Option<u64>,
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
            kept_rooms: BTreeMap::new(),
            matches: BTreeMap::new(),
            deadlines: Deadlines::new(sooner_deadline),
            stop_at_ms: None,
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
        let entry = self.players.entry(session.key_id()).or_default();
        entry.sessions.push(session.id());
    }

    pub fn exit(&mut self, session: &Session) {
        if self.sessions.remove(&session.id()).is_some()
            && let Some(entry) = self.players.get_mut(&session.key_id())
        {
            entry.sessions.retain(|&id| id != session.id());
        }
        self.forget_if_unused(session.key_id());
    }

    pub fn sessions_of(&self, player: KeyId) -> impl Iterator<Item = &Session> {
        let entry = self.players.get(&player);
        let ids = entry.map_or(&[][..], |entry| &entry.sessions);
        ids.iter().filter_map(|id| self.sessions.get(id))
    }

    pub fn last_room(&self, player: KeyId) -> Option<RoomCode> {
        self.players.get(&player)?.last_room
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

    fn forget_room(&mut self, player: KeyId, code: RoomCode) {
        if let Some(entry) = self.players.get_mut(&player)
            && entry.last_room == Some(code)
        {
            entry.last_room = None;
        }
        self.forget_if_unused(player);
    }

    fn forget_if_unused(&mut self, player: KeyId) {
        let unused = |entry: &PlayerEntry| {
            entry.sessions.is_empty() && entry.position.is_none() && entry.last_room.is_none()
        };
        if self.players.get(&player).is_some_and(unused) {
            self.players.remove(&player);
        }
    }

    pub fn ensure_open(&self) -> Result<(), Refusal> {
        match self.stop_at_ms {
            Some(_) => Err(Refusal::Draining),
            None => Ok(()),
        }
    }

    pub fn ensure_free(&self, session: &Session) -> Result<(), Refusal> {
        self.ensure_open()?;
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

    pub const fn take_waiting(&mut self, league: League) -> Option<Contender> {
        self.queues[league_index(league)].take()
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

    pub fn kept_rooms(&self) -> usize {
        self.kept_rooms.len()
    }

    pub fn kept_room(&self, match_id: u64) -> Option<RoomCode> {
        self.kept_rooms.get(&match_id).copied()
    }

    pub fn idle_rooms(&self) -> Vec<RoomCode> {
        let idle = |room: &Room| !matches!(room.stage, Stage::Playing(_));
        let rooms = self.rooms.iter();
        rooms
            .filter_map(|(code, room)| idle(room).then_some(*code))
            .collect()
    }

    pub fn room(&self, code: RoomCode) -> Option<&Room> {
        self.rooms.get(&code)
    }

    pub fn room_mut(&mut self, code: RoomCode) -> Option<&mut Room> {
        self.rooms.get_mut(&code)
    }

    pub fn open_room(&mut self, code: RoomCode, room: Room) {
        self.close_room(code);
        match &room.stage {
            Stage::Waiting(_) => self.waiting_rooms += 1,
            Stage::Playing(_) => {}
            Stage::Over(rematch) => {
                self.kept_rooms.insert(rematch.match_id, code);
                for player in rematch.players() {
                    self.players.entry(player).or_default().last_room = Some(code);
                }
            }
        }
        self.rooms.insert(code, room);
    }

    pub fn close_room(&mut self, code: RoomCode) -> Option<Room> {
        let room = self.rooms.remove(&code)?;
        self.deadlines.clear(Subject::Room(code));
        match &room.stage {
            Stage::Waiting(_) => self.waiting_rooms -= 1,
            Stage::Playing(_) => {}
            Stage::Over(rematch) => {
                self.kept_rooms.remove(&rematch.match_id);
                for player in rematch.players() {
                    self.forget_room(player, code);
                }
            }
        }
        Some(room)
    }

    pub fn change_stage(&mut self, code: RoomCode, stage: Stage, spectators: Vec<Session>) {
        if let Some(room) = self.close_room(code) {
            let changed = Room {
                spectators,
                stage,
                ..room
            };
            self.open_room(code, changed);
        }
    }
}

impl Room {
    pub fn waiting_player(&self) -> Option<&Session> {
        match &self.stage {
            Stage::Waiting(host) => Some(&host.session),
            Stage::Playing(_) => None,
            Stage::Over(rematch) => Some(&rematch.sides[rematch.asked?].session),
        }
    }

    pub fn invited_player(&self) -> Option<&Session> {
        match &self.stage {
            Stage::Waiting(_) | Stage::Playing(_) => None,
            Stage::Over(rematch) => Some(&rematch.sides[1 - rematch.asked?].session),
        }
    }
}

#[cfg(test)]
impl Lobby {
    pub fn known_players(&self) -> usize {
        self.players.len()
    }
}
