use playdqmj1_core::proto::{
    ErrorDetail, MatchEndReason, MatchEnded, ProtocolErrorCode, ProtocolErrorFrame, RatingChange,
    ServerMessage,
};
use tokio::sync::{mpsc, watch};

use super::lobby::{Lobby, Position};
use super::series::Series;
use super::{PendingResult, PvpHub, Subject};
use crate::error::ServerError;
use crate::pvp::battle::Outcome;
use crate::pvp::match_state::{ActiveMatch, SharedMatch};
use crate::pvp::moment::Moment;
use crate::pvp::rating::{RatingOutcome, displayed};
use crate::storage::MatchSeed;

const UNWRITTEN_RATING: ServerMessage<'static> = ServerMessage::Error(ProtocolErrorFrame {
    code: ProtocolErrorCode::InternalError,
    detail: ErrorDetail::Other(3),
    frame_kind: 0,
    retry_after_ms: 0,
});

enum Rating {
    Unranked,
    Written(RatingOutcome),
    Unwritten,
}

#[derive(Debug)]
pub struct PendingResults(mpsc::UnboundedReceiver<PendingResult>);

impl PendingResults {
    pub(super) const fn new(pending: mpsc::UnboundedReceiver<PendingResult>) -> Self {
        Self(pending)
    }

    pub async fn settle(mut self, hub: PvpHub, mut stopped: watch::Receiver<bool>) {
        loop {
            let pending = tokio::select! {
                biased;
                Some(pending) = self.0.recv() => pending,
                _ = stopped.changed() => return,
            };
            let written = pending.receipt.await.ok();
            hub.settle(pending.match_id, written);
        }
    }

    pub fn settle_received(&mut self, hub: &PvpHub) {
        while let Ok(pending) = self.0.try_recv() {
            let written = pending.receipt.blocking_recv().ok();
            hub.settle(pending.match_id, written);
        }
    }
}

impl PvpHub {
    pub(super) fn conclude(
        &self,
        lobby: &mut Lobby,
        shared: &SharedMatch,
        now: Moment,
        decided: Option<Outcome>,
    ) -> Result<(), ServerError> {
        let mut active = self.lock(shared)?;
        if !lobby.matches.contains_key(&active.match_id) {
            return Ok(());
        }
        let subject = Subject::Match(active.match_id);
        let Some(outcome) = active.ending.or(decided) else {
            lobby.deadlines.set(subject, active.next_deadline());
            return Ok(());
        };
        lobby.deadlines.clear(subject);
        active.ending = Some(outcome);
        if active.recorded {
            return Ok(());
        }
        let rating = if active.ranked && outcome.reason != MatchEndReason::Cancelled {
            let record = active.record(outcome, now.unix_ms / 1_000);
            let match_id = active.match_id;
            let sent = self.storage.try_record_match(record).and_then(|receipt| {
                let pending = PendingResult { match_id, receipt };
                self.results
                    .send(pending)
                    .map_err(|_| ServerError::StorageClosed)
            });
            match sent {
                Ok(()) => {
                    active.recorded = true;
                    return Ok(());
                }
                Err(err) => {
                    tracing::error!(match_id, error = %err, "ranked result refused by storage");
                    Rating::Unwritten
                }
            }
        } else {
            self.record_seed(&active);
            Rating::Unranked
        };
        self.finish(lobby, &active, outcome, &rating);
        if let Some(code) = active.room {
            self.keep_room(lobby, code, &mut active, now);
        }
        Ok(())
    }

    fn record_seed(&self, ended: &ActiveMatch) {
        let match_id = ended.match_id;
        let seed = MatchSeed(ended.battle.seed());
        let withheld = ended.room.is_some();
        if let Err(err) = self.storage.try_record_seed(match_id, seed, withheld) {
            tracing::error!(match_id, error = %err, "seed of a match refused by storage");
        }
    }

    pub(crate) fn announce_unwritten_results(&self) {
        let waiting: Vec<u64> = self.lobby().map_or_else(
            |_| Vec::new(),
            |lobby| lobby.matches.keys().copied().collect(),
        );
        for match_id in waiting {
            self.settle(match_id, None);
        }
    }

    pub(super) fn settle(&self, match_id: u64, written: Option<RatingOutcome>) {
        let Ok(mut lobby) = self.lobby() else {
            return;
        };
        let Some(shared) = lobby.matches.get(&match_id).cloned() else {
            return;
        };
        let Ok(active) = self.lock(&shared) else {
            return;
        };
        let rating = written.map_or(Rating::Unwritten, Rating::Written);
        if matches!(rating, Rating::Unwritten) {
            tracing::error!(match_id, "ranked result not confirmed by storage");
        }
        if let Some(outcome) = active.ending {
            self.finish(&mut lobby, &active, outcome, &rating);
        }
    }

    fn finish(&self, lobby: &mut Lobby, active: &ActiveMatch, outcome: Outcome, rating: &Rating) {
        self.metrics.count_ending(outcome.reason);
        lobby.matches.remove(&active.match_id);
        if lobby.matches.is_empty() {
            self.last_match_ended.notify_one();
        }
        let change = |new: i32, delta: i16| RatingChange {
            before: displayed(new - i32::from(delta)),
            after: displayed(new),
        };
        let ratings = match rating {
            Rating::Written(elo) => {
                for (side, new) in [elo.p0_new, elo.p1_new].into_iter().enumerate() {
                    lobby.update_rating(active.session(side).key_id(), active.league, new);
                }
                Some([
                    change(elo.p0_new, elo.p0_delta),
                    change(elo.p1_new, elo.p1_delta),
                ])
            }
            Rating::Unranked | Rating::Unwritten => None,
        };
        active.send_to_all(&ServerMessage::MatchEnded(MatchEnded {
            match_id: active.match_id,
            winner: outcome.winner,
            reason: outcome.reason,
            turns: active.battle.turn(),
            ratings,
        }));
        if matches!(rating, Rating::Unwritten) {
            active.send_to_all(&UNWRITTEN_RATING);
        }
        if active.room.is_none() {
            let players = [0, 1].map(|side| active.session(side).key_id());
            let series = Series::of(active.match_id, active.battle.seed());
            lobby.publish_seeds(players, &active.spectators, &series);
        }
        for side in 0..2 {
            let player = active.session(side).key_id();
            lobby.leave_position(player, Position::Match(active.match_id));
        }
    }
}
