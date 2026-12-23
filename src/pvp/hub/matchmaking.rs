use std::sync::{Arc, Mutex};

use playdqmj1_core::proto::{League, QueueJoin, QueueStatus, RoomCode, ServerMessage};

use super::lobby::{Lobby, Position, league_index};
use super::{PvpHub, Subject};
use crate::error::ServerError;
use crate::pvp::battle::Battle;
use crate::pvp::match_state::{ActiveMatch, Contender, Seat};
use crate::pvp::moment::Moment;
use crate::pvp::refusal::Refusal;
use crate::pvp::secrets::MatchSecrets;
use crate::pvp::session::Session;
use crate::storage::MatchOrigin;

pub(super) struct Pairing {
    pub league: League,
    pub room: Option<RoomCode>,
    pub contenders: [Contender; 2],
    pub spectators: Vec<Session>,
}

impl PvpHub {
    pub(super) fn join_queue(
        &self,
        session: &Session,
        join: &QueueJoin,
        now: Moment,
    ) -> Result<(), Refusal> {
        let league = join.league;
        let contender = Contender {
            session: session.clone(),
            roster: self.rules.admit(league, &join.team)?,
        };
        let mut lobby = self.lobby()?;
        lobby.ensure_free(session)?;
        let Some(opponent) = lobby.queues[league_index(league)].clone() else {
            lobby.take_position(session.key_id(), Position::Queue(league));
            lobby.queues[league_index(league)] = Some(contender);
            session.send(&ServerMessage::QueueStatus(QueueStatus {
                league,
                waiting_count: 1,
            }));
            return Ok(());
        };
        let pairing = Pairing {
            league,
            room: None,
            contenders: [opponent, contender],
            spectators: Vec::new(),
        };
        self.start_match(&mut lobby, pairing, now)?;
        lobby.queues[league_index(league)] = None;
        Ok(())
    }

    pub(super) fn leave_queue(&self, session: &Session) -> Result<(), Refusal> {
        let mut lobby = self.lobby()?;
        let Some(Position::Queue(league)) = lobby.position(session.key_id()) else {
            return Ok(());
        };
        lobby.leave_position(session.key_id(), Position::Queue(league));
        let waiting = lobby.take_waiting(league);
        if let Some(other) = waiting.filter(|waiting| waiting.session.id() != session.id()) {
            other.session.send(&ServerMessage::QueueStatus(QueueStatus {
                league,
                waiting_count: 0,
            }));
        }
        Ok(())
    }

    pub(super) fn start_match(
        &self,
        lobby: &mut Lobby,
        pairing: Pairing,
        now: Moment,
    ) -> Result<u64, Refusal> {
        if lobby.matches.len() >= self.limits.max_matches {
            return Err(Refusal::ServerFull);
        }
        let origin = pairing
            .room
            .map_or(MatchOrigin::Queue, |_| MatchOrigin::Room);
        let digest_key = MatchSecrets::draw_digest_key()?;
        let (match_id, seed) = self.storage.seed_keys().start_match(origin, now.instant)?;
        let secrets = MatchSecrets::new(seed, digest_key);
        let rosters = pairing.contenders.each_ref().map(|side| &side.roster);
        let battle = Battle::start(match_id, secrets, rosters).map_err(ServerError::from)?;
        let turn_deadline = now.after(self.limits.turn_timeout);
        let league = pairing.league;
        let active = ActiveMatch {
            match_id,
            league,
            ranked: pairing.room.is_none(),
            room: pairing.room,
            seats: pairing.contenders.map(|contender| Seat {
                rating: lobby.rating(contender.session.key_id(), league),
                contender,
                absent_until: None,
                silences: 0,
            }),
            spectators: pairing.spectators,
            battle,
            turn_deadline,
            ending: None,
            recorded: false,
        };
        for side in 0..2 {
            let player = active.session(side).key_id();
            lobby.take_position(player, Position::Match(match_id));
            active.introduce(side, false);
        }
        active.introduce_to(&active.spectators);
        if active.room.is_some() {
            active.announce_room();
        }
        lobby.matches.insert(match_id, Arc::new(Mutex::new(active)));
        let first = turn_deadline.instant;
        lobby.deadlines.set(Subject::Match(match_id), first);
        Ok(match_id)
    }
}
