use playdqmj1_core::proto::{
    MatchEndReason, MatchEnded, ProtocolErrorCode, ProtocolErrorFrame, ServerMessage,
};
use tokio::sync::{oneshot, watch};

use super::{Lobby, PvpHub, SessionId, lock};
use crate::auth::unix_timestamp_secs;
use crate::pvp::RatingOutcome;
use crate::pvp::match_state::ActiveMatch;
use crate::storage::{MatchRecord, PlayerUpsert};

#[derive(Debug)]
pub struct Delivery {
    pub recipients: Vec<SessionId>,
    pub message: ServerMessage,
    rating: Option<oneshot::Receiver<RatingOutcome>>,
    settling: Option<watch::Receiver<()>>,
}

impl Delivery {
    pub fn single(session_id: SessionId, message: ServerMessage) -> Self {
        Self::broadcast(vec![session_id], message)
    }

    pub const fn broadcast(recipients: Vec<SessionId>, message: ServerMessage) -> Self {
        Self {
            recipients,
            message,
            rating: None,
            settling: None,
        }
    }

    pub(crate) const fn awaits_rating(&self) -> bool {
        self.rating.is_some()
    }

    fn failed_rating(&self) -> Self {
        Self::broadcast(
            self.recipients.clone(),
            ServerMessage::Error(ProtocolErrorFrame {
                code: ProtocolErrorCode::InternalError,
                detail_code: 3,
            }),
        )
    }
}

impl PvpHub {
    pub(super) fn conclude(
        &self,
        lobby: &mut Lobby,
        match_id: u64,
        decide: impl FnOnce(&ActiveMatch) -> Option<(u8, MatchEndReason)>,
    ) -> Vec<Delivery> {
        let Some(shared) = lobby.matches.get(&match_id).cloned() else {
            return Vec::new();
        };
        let Ok(active) = lock(&shared) else {
            return Vec::new();
        };
        let Some((winner_side, reason)) = active.ending.or_else(|| decide(&active)) else {
            return Vec::new();
        };
        lobby.matches.remove(&match_id);
        if let Some(code) = active.room_code {
            lobby.room_to_match.remove(&code);
        }
        let delivery = Delivery::broadcast(
            active.all_recipients(),
            ServerMessage::MatchEnded(MatchEnded {
                match_id,
                winner_side,
                reason,
                rating_delta_p0: 0,
                rating_delta_p1: 0,
            }),
        );
        if active.ranked {
            return self.record_ranked(lobby, &active, delivery, winner_side, reason);
        }
        lobby.release(&delivery.recipients);
        vec![delivery]
    }

    fn record_ranked(
        &self,
        lobby: &mut Lobby,
        active: &ActiveMatch,
        mut delivery: Delivery,
        winner_side: u8,
        reason: MatchEndReason,
    ) -> Vec<Delivery> {
        let finished_at_s = unix_timestamp_secs();
        let players = active.players;
        let result = self.storage.try_record_match(MatchRecord {
            match_id: active.match_id,
            league: active.league,
            players: players.map(|seat| PlayerUpsert::new(&seat.player, finished_at_s)),
            winner_side,
            end_reason: reason,
            turns: active.state.turn,
            winning_species: active.winning_species(winner_side),
            finished_at_s,
        });
        match result {
            Ok(rx) => {
                delivery.rating = Some(rx);
                delivery.settling = Some(self.settling.subscribe());
                vec![delivery]
            }
            Err(err) => {
                tracing::error!(match_id = active.match_id, error = %err, "failed to enqueue match record");
                lobby.release(&delivery.recipients);
                let error = delivery.failed_rating();
                vec![delivery, error]
            }
        }
    }

    pub(crate) async fn confirm(&self, mut delivery: Delivery) -> Vec<Delivery> {
        let Some(rating) = delivery.rating.take() else {
            return vec![delivery];
        };
        let outcome = rating.await;
        if let Ok(mut lobby) = lock(&self.lobby) {
            lobby.release(&delivery.recipients);
        }
        let ServerMessage::MatchEnded(ref mut end) = delivery.message else {
            return vec![delivery];
        };
        if let Ok(elo) = outcome {
            end.rating_delta_p0 = elo.p0_delta;
            end.rating_delta_p1 = elo.p1_delta;
            return vec![delivery];
        }
        tracing::error!(match_id = end.match_id, "ranked match commit unconfirmed");
        let error = delivery.failed_rating();
        vec![delivery, error]
    }
}
