use playdqmj1_core::proto::{
    MatchEndReason, MatchEnded, ProtocolErrorCode, ProtocolErrorFrame, ServerMessage,
};
use tokio::sync::oneshot;

use super::{HubInner, PvpHub, SessionId, SessionLocation};
use crate::auth::unix_timestamp_secs;
use crate::pvp::RatingOutcome;
use crate::storage::MatchRecord;

#[derive(Debug)]
pub struct Delivery {
    pub recipients: Vec<SessionId>,
    pub message: ServerMessage,
    rating: Option<oneshot::Receiver<RatingOutcome>>,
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
        }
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
    pub(super) fn conclude_match_locked(
        &self,
        guard: &mut HubInner,
        match_id: u64,
        winner_side: u8,
        reason: MatchEndReason,
    ) -> Vec<Delivery> {
        let Some(active) = guard.matches.remove(&match_id) else {
            return Vec::new();
        };
        guard
            .match_count
            .store(guard.matches.len(), std::sync::atomic::Ordering::Relaxed);
        guard.room_to_match.retain(|_, &mut mid| mid != match_id);
        let mut delivery = Delivery::broadcast(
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
            let result = self.storage.try_record_match(MatchRecord {
                match_id,
                league: active.league,
                p0_key_id: active.players[0].key_id,
                p1_key_id: active.players[1].key_id,
                winner_side,
                end_reason: reason,
                turns: active.state.turn,
                winning_species: active.winning_species(winner_side),
                finished_at_s: unix_timestamp_secs(),
            });
            match result {
                Ok(rx) => delivery.rating = Some(rx),
                Err(err) => {
                    tracing::error!(match_id, error = %err, "failed to enqueue match record");
                    release_players(guard, &delivery.recipients);
                    let error = delivery.failed_rating();
                    return vec![delivery, error];
                }
            }
        } else {
            release_players(guard, &delivery.recipients);
        }
        vec![delivery]
    }

    pub(super) async fn confirm(&self, mut deliveries: Vec<Delivery>) -> Vec<Delivery> {
        let mut errors = Vec::new();
        for delivery in &mut deliveries {
            let Some(rx) = delivery.rating.take() else {
                continue;
            };
            let result = rx.await;
            if let Ok(mut guard) = self.inner.lock() {
                release_players(&mut guard, &delivery.recipients);
            } else {
                tracing::error!("failed to release ranked players");
            }
            if let ServerMessage::MatchEnded(ref mut end) = delivery.message {
                if let Ok(elo) = result {
                    end.rating_delta_p0 = elo.p0_delta;
                    end.rating_delta_p1 = elo.p1_delta;
                } else {
                    tracing::error!(match_id = end.match_id, "ranked match commit unconfirmed");
                    errors.push(delivery.failed_rating());
                }
            }
        }
        deliveries.extend(errors);
        deliveries
    }
}

fn release_players(guard: &mut HubInner, recipients: &[SessionId]) {
    for sid in recipients {
        if let Some(loc) = guard.locations.get_mut(sid) {
            *loc = SessionLocation::Idle;
        }
    }
}
