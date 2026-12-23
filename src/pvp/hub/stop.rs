use super::PvpHub;
use crate::pvp::battle::Outcome;
use crate::pvp::match_state::SharedMatch;
use crate::pvp::moment::Moment;

impl PvpHub {
    pub fn cancel_matches(&self, now: Moment) {
        let Ok(mut lobby) = self.lobby() else {
            return;
        };
        lobby.stopping = true;
        let running: Vec<SharedMatch> = lobby.matches.values().cloned().collect();
        for shared in running {
            let cancelled = |_: &_| Some(Outcome::CANCELLED);
            if let Err(err) = self.conclude(&mut lobby, &shared, now, cancelled) {
                tracing::error!(error = %err, "match could not be cancelled");
            }
        }
    }

    pub async fn matches_over(&self) {
        loop {
            let last_ended = self.last_match_ended.notified();
            if self.active_match_count() == 0 {
                return;
            }
            last_ended.await;
        }
    }
}
