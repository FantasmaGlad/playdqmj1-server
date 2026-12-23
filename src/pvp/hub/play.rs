use std::error::Error;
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
            active.seats[side].silences = 0;
            session.send(&ServerMessage::OrdersAccepted {
                match_id: active.match_id,
                turn,
            });
            active.tell_opponent(side, OpponentState::OrdersReceived);
            self.resolve_turn(&mut active, &rules, now);
            active.ending.is_some()
        };
        if over {
            self.conclude(&mut *self.lobby()?, &shared, now, None)?;
        }
        Ok(())
    }

    fn resolve_turn(&self, active: &mut ActiveMatch, rules: &BattleRules<'_>, now: Moment) {
        let started = Instant::now();
        let mut log = BattleLog::new();
        let resolved = match active.battle.resolve(rules, &mut log) {
            Ok(Some(resolved)) => resolved,
            Ok(None) => return,
            Err(err) => return self.cancel(active, &err),
        };
        active.ending = active.battle.outcome();
        let continues = active.ending.is_none();
        if continues {
            active.turn_deadline = now.after(self.limits.turn_timeout);
        }
        active.send_turn(resolved, &log, continues);
        self.metrics.turns.observe(started.elapsed());
    }

    fn cancel(&self, active: &mut ActiveMatch, cause: &dyn Error) {
        let (match_id, turn) = (active.match_id, active.battle.turn());
        tracing::error!(match_id, turn, error = %cause, "match cancelled by the battle engine");
        self.metrics.battle_failures.increment();
        active.ending = Some(Outcome::CANCELLED);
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
        Ok(self.conclude(&mut lobby, &shared, now, Some(lost))?)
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

    pub(super) fn expire_match(&self, match_id: u64, shared: &SharedMatch, now: Moment) {
        let expired = self.lock(shared).and_then(|mut active| {
            if active.ending.is_none() {
                self.judge(&mut active, now);
            }
            drop(active);
            self.conclude(&mut *self.lobby()?, shared, now, None)
        });
        if let Err(err) = expired {
            tracing::error!(match_id, error = %err, "expired match could not be judged");
        }
    }

    fn judge(&self, active: &mut ActiveMatch, now: Moment) {
        let turn_over = now.instant >= active.turn_deadline.instant;
        if turn_over {
            active.count_silences();
        }
        active.ending = active.verdict(now.instant);
        if turn_over
            && active.ending.is_none()
            && let Err(err) = self.play_for_the_silent(active, now)
        {
            self.cancel(active, &err);
        }
    }

    fn play_for_the_silent(
        &self,
        active: &mut ActiveMatch,
        now: Moment,
    ) -> Result<(), ServerError> {
        for side in 0..2 {
            if !active.battle.has_orders(side) {
                active.battle.defend(side)?;
            }
        }
        self.resolve_turn(active, &self.rules.battle()?, now);
        Ok(())
    }
}
