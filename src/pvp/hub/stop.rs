use playdqmj1_core::proto::MatchEndReason;

use super::{Delivery, Lobby, PvpHub, lock};

const NO_WINNER: u8 = 2;

impl PvpHub {
    pub fn stop(&self) -> Vec<Delivery> {
        let Ok(mut lobby) = lock(&self.lobby) else {
            return Vec::new();
        };
        lobby.stopping = true;
        let running: Vec<u64> = lobby.matches.keys().copied().collect();
        running
            .into_iter()
            .flat_map(|match_id| self.close_match(&mut lobby, match_id))
            .collect()
    }

    pub async fn results_told(&self) {
        self.settling.closed().await;
    }

    fn close_match(&self, lobby: &mut Lobby, match_id: u64) -> Vec<Delivery> {
        if let Some(shared) = lobby.matches.get(&match_id)
            && let Ok(mut active) = lock(shared)
            && active.ending.is_none()
        {
            active.ending = Some((NO_WINNER, MatchEndReason::Disconnect));
            active.ranked = false;
        }
        self.conclude(lobby, match_id, |_| None)
    }
}
