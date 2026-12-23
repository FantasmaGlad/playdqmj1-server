use std::time::Instant;

use playdqmj1_core::proto::{MatchEndReason, OpponentState, ServerMessage, SubmitOrders};
use playdqmj1_core::sim::{BattleLog, BattleRules};

use super::lobby::{Lobby, Position};
use super::{PvpHub, Subject};
use crate::error::ServerError;
use crate::pvp::battle::Outcome;
use crate::pvp::match_state::{ActiveMatch, SharedMatch};
use crate::pvp::moment::Moment;
use crate::pvp::refusal::Refusal;
use crate::pvp::session::{Eviction, Session};

impl PvpHub {
    fn find_match(&self, match_id: u64) -> Result<SharedMatch, Refusal> {
        let found = self.lobby()?.matches.get(&match_id).cloned();
        found.ok_or(Refusal::NotInMatch)
    }

    pub(super) fn submit_orders(
        &self,
        session: &Session,
        submit: &SubmitOrders,
        now: Moment,
    ) -> Result<(), Refusal> {
        let shared = self.find_match(submit.match_id)?;
        let rules = self.rules.battle()?;
        let over = {
            let mut active = self.lock(&shared)?;
            let playing = active.side_of(session.id());
            let side = playing
                .filter(|_| active.ending.is_none())
                .ok_or(Refusal::NotInMatch)?;
            let SubmitOrders { turn, orders, .. } = *submit;
            active.battle.submit(side, turn, orders, &rules)?;
            session.send(&ServerMessage::OrdersAccepted {
                match_id: active.match_id,
                turn,
            });
            active.tell_opponent(side, OpponentState::OrdersReceived);
            self.resolve_turn(&mut active, &rules, now);
            active.ending.is_some()
        };
        if over {
            self.conclude(&mut *self.lobby()?, &shared, now, |_| None)?;
        }
        Ok(())
    }

    fn resolve_turn(&self, active: &mut ActiveMatch, rules: &BattleRules<'_>, now: Moment) {
        let started = Instant::now();
        let mut log = BattleLog::new();
        let resolved = match active.battle.resolve(rules, &mut log) {
            Ok(Some(resolved)) => resolved,
            Ok(None) => return,
            Err(err) => {
                let (match_id, turn) = (active.match_id, active.battle.turn());
                tracing::error!(match_id, turn, error = %err, "match cancelled by the battle engine");
                self.metrics.battle_failures.increment();
                active.ending = Some(Outcome::CANCELLED);
                return;
            }
        };
        active.ending = active.battle.outcome();
        let continues = active.ending.is_none();
        if continues {
            active.turn_deadline = now.after(self.limits.turn_timeout);
        }
        active.send_turn(resolved, &log, continues);
        active.ending = active.ending.or_else(|| active.verdict(now.instant));
        self.metrics.turns.observe(started.elapsed());
    }

    pub(super) fn forfeit(
        &self,
        session: &Session,
        match_id: u64,
        now: Moment,
    ) -> Result<(), Refusal> {
        let shared = self.find_match(match_id)?;
        let mut lobby = self.lobby()?;
        let side = self.lock(&shared)?.side_of(session.id());
        let opponent = match side.ok_or(Refusal::NotInMatch)? {
            0 => 1,
            _ => 0,
        };
        let lost = Outcome::won_by(opponent, MatchEndReason::Forfeit);
        Ok(self.conclude(&mut lobby, &shared, now, |_| Some(lost))?)
    }

    pub(super) fn resume(&self, session: &Session, match_id: u64) -> Result<(), Refusal> {
        let mut lobby = self.lobby()?;
        let shared = match lobby.position(session.key_id()) {
            Some(Position::Match(current)) if current == match_id => {
                lobby.matches.get(&match_id).cloned()
            }
            _ => None,
        };
        let shared = shared.ok_or(Refusal::NothingToResume)?;
        self.stop_watching(&mut lobby, session);
        let mut active = self.lock(&shared).map_err(Refusal::from)?;
        let side = active
            .side_of_key(session.key_id())
            .ok_or(Refusal::NothingToResume)?;
        let seat = &mut active.seats[side];
        let former = std::mem::replace(&mut seat.contender.session, session.clone());
        let returned = seat.absent_until.take().is_some();
        if former.id() != session.id() {
            former.evict(Eviction::Replaced);
        }
        self.metrics.resumes.increment();
        active.introduce(side, true);
        active.repeat_progress(side);
        if returned {
            active.send_state_of(side, OpponentState::Returned);
        }
        Ok(())
    }

    pub(super) fn keep_seat_of_absent(
        &self,
        lobby: &mut Lobby,
        session: &Session,
        match_id: u64,
        now: Moment,
    ) -> Result<(), ServerError> {
        let Some(shared) = lobby.matches.get(&match_id).cloned() else {
            return Ok(());
        };
        let mut active = self.lock(&shared)?;
        let Some(side) = active.side_of(session.id()) else {
            return Ok(());
        };
        let until = now.after(self.limits.resume_timeout);
        active.seats[side].absent_until = Some(until);
        let resume_deadline_ms = until.unix_ms;
        active.send_state_of(side, OpponentState::Disconnected { resume_deadline_ms });
        if active.ending.is_none() {
            let subject = Subject::Match(match_id);
            lobby.deadlines.bring_forward(subject, until.instant);
        }
        Ok(())
    }

    pub(super) fn expire_match(&self, lobby: &mut Lobby, match_id: u64, now: Moment) {
        let Some(shared) = lobby.matches.get(&match_id).cloned() else {
            return;
        };
        let expired = self.conclude(lobby, &shared, now, |active| active.verdict(now.instant));
        if let Err(err) = expired {
            tracing::error!(match_id, error = %err, "expired match could not be judged");
        }
    }
}
