use std::collections::BTreeMap;
use std::fmt;

use playdqmj1_core::proto::{KeyId, SEED_LEN, ServerMessage};

use super::lobby::{Lobby, Room, Stage};
use crate::pvp::session::{Session, SessionId, broadcast, encode};

pub(super) const MAX_SERIES: usize = 16;
const QUEUE_SHARE: usize = 4;

pub(super) fn longest_series(waiting_frames: usize) -> usize {
    (waiting_frames / QUEUE_SHARE).clamp(1, MAX_SERIES)
}

#[derive(Default)]
pub(super) struct Series(Vec<(u64, [u8; SEED_LEN])>);

impl fmt::Debug for Series {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Series({} matches)", self.0.len())
    }
}

impl Series {
    pub fn of(match_id: u64, seed: [u8; SEED_LEN]) -> Self {
        Self(vec![(match_id, seed)])
    }

    pub fn add(&mut self, match_id: u64, seed: [u8; SEED_LEN]) {
        self.0.push((match_id, seed));
    }

    pub fn matches(&self) -> Vec<u64> {
        self.0.iter().map(|&(match_id, _)| match_id).collect()
    }

    pub const fn len(&self) -> usize {
        self.0.len()
    }
}

impl Lobby {
    pub(super) fn publish_seeds(
        &self,
        players: [KeyId; 2],
        spectators: &[Session],
        series: &Series,
    ) {
        let players = players.into_iter().flat_map(|key| self.sessions_of(key));
        let told: BTreeMap<SessionId, &Session> = players
            .chain(spectators)
            .map(|session| (session.id(), session))
            .collect();
        for &(match_id, seed) in &series.0 {
            let published = ServerMessage::SeedPublished { match_id, seed };
            broadcast(told.values().copied(), || encode(&published));
        }
    }

    pub(super) fn publish_series_of(&self, room: &Room) {
        if let Stage::Over(rematch) = &room.stage {
            let players = rematch.players();
            self.publish_seeds(players, &room.spectators, &room.series);
        }
    }
}
