use playdqmj1_core::proto::{MatchEndReason, ProtocolErrorCode};

use crate::metrics::{Counter, Histogram};
use crate::pvp::session::Eviction;

type Labelled = Vec<(&'static str, u64)>;

#[derive(Debug, Default)]
pub(crate) struct PvpMetrics {
    evictions: [Counter; Eviction::ALL.len()],
    endings: [Counter; MatchEndReason::ALL.len()],
    refusals: [Counter; ProtocolErrorCode::ALL.len()],
    pub resumes: Counter,
    pub battle_failures: Counter,
    pub turns: Histogram,
}

const fn ending_label(reason: MatchEndReason) -> &'static str {
    match reason {
        MatchEndReason::Knockout => "knockout",
        MatchEndReason::Forfeit => "forfeit",
        MatchEndReason::Timeout => "timeout",
        MatchEndReason::Disconnect => "disconnect",
        MatchEndReason::TurnLimit => "turn_limit",
        MatchEndReason::Cancelled => "cancelled",
    }
}

const fn refusal_label(code: ProtocolErrorCode) -> &'static str {
    match code {
        ProtocolErrorCode::MalformedFrame => "malformed_frame",
        ProtocolErrorCode::UnsupportedVersion => "unsupported_version",
        ProtocolErrorCode::AuthFailed => "auth_failed",
        ProtocolErrorCode::RateLimited => "rate_limited",
        ProtocolErrorCode::InvalidTeam => "invalid_team",
        ProtocolErrorCode::RoomNotFound => "room_not_found",
        ProtocolErrorCode::RoomFull => "room_full",
        ProtocolErrorCode::NotInMatch => "not_in_match",
        ProtocolErrorCode::InvalidTurn => "invalid_turn",
        ProtocolErrorCode::InvalidAction => "invalid_action",
        ProtocolErrorCode::InternalError => "internal_error",
        ProtocolErrorCode::Draining => "draining",
        ProtocolErrorCode::AlreadyEngaged => "already_engaged",
        ProtocolErrorCode::NothingToResume => "nothing_to_resume",
    }
}

fn count<T: PartialEq>(known: &[T], counters: &[Counter], value: &T) {
    let counted = known
        .iter()
        .zip(counters)
        .find(|(known, _)| *known == value);
    if let Some((_, counter)) = counted {
        counter.increment();
    }
}

fn labelled<T: Copy>(known: &[T], counters: &[Counter], label: fn(T) -> &'static str) -> Labelled {
    let counted = known.iter().zip(counters);
    counted
        .map(|(&known, counter)| (label(known), counter.value()))
        .collect()
}

impl PvpMetrics {
    pub fn count_eviction(&self, cause: Eviction) {
        count(&Eviction::ALL, &self.evictions, &cause);
    }

    pub fn count_ending(&self, reason: MatchEndReason) {
        count(MatchEndReason::ALL, &self.endings, &reason);
    }

    pub fn count_refusal(&self, code: ProtocolErrorCode) {
        count(ProtocolErrorCode::ALL, &self.refusals, &code);
    }

    pub fn evictions(&self) -> Labelled {
        labelled(&Eviction::ALL, &self.evictions, Eviction::label)
    }

    pub fn endings(&self) -> Labelled {
        labelled(MatchEndReason::ALL, &self.endings, ending_label)
    }

    pub fn refusals(&self) -> Labelled {
        labelled(ProtocolErrorCode::ALL, &self.refusals, refusal_label)
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;

    use super::*;

    #[test]
    fn every_cause_has_its_own_counter_and_label() {
        let metrics = PvpMetrics::default();
        for cause in Eviction::ALL {
            metrics.count_eviction(cause);
        }
        for &reason in MatchEndReason::ALL {
            metrics.count_ending(reason);
        }
        for &code in ProtocolErrorCode::ALL {
            metrics.count_refusal(code);
        }
        for counted in [metrics.evictions(), metrics.endings(), metrics.refusals()] {
            let labels: BTreeSet<_> = counted.iter().map(|(label, _)| label).collect();
            assert_eq!(labels.len(), counted.len());
            assert!(counted.iter().all(|&(_, value)| value == 1), "{counted:?}");
        }
    }
}
