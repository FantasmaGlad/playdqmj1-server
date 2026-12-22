use std::collections::BTreeMap;
use std::sync::{Arc, Mutex, OnceLock};

use playdqmj1_core::proto::KeyId;

use crate::error::ServerError;
use crate::net::limits::ConnectionLimiter;

#[derive(Debug, Default)]
pub(super) struct Retention {
    online: OnceLock<ConnectionLimiter>,
    awaiting: Mutex<BTreeMap<KeyId, usize>>,
}

#[derive(Debug)]
pub(crate) struct Hold {
    retention: Arc<Retention>,
    players: [KeyId; 2],
}

impl Retention {
    pub(super) fn track(&self, online: ConnectionLimiter) {
        if self.online.set(online).is_err() {
            tracing::warn!("connected players are already tracked");
        }
    }

    pub(super) fn hold(self: &Arc<Self>, players: [KeyId; 2]) -> Result<Hold, ServerError> {
        let mut awaiting = self
            .awaiting
            .lock()
            .map_err(|_| ServerError::LockPoisoned)?;
        for player in players {
            *awaiting.entry(player).or_default() += 1;
        }
        Ok(Hold {
            retention: Arc::clone(self),
            players,
        })
    }

    pub(super) fn knows_connected_players(&self) -> bool {
        self.online.get().is_some()
    }

    pub(super) fn keeps(&self, player: KeyId) -> bool {
        let connected = self
            .online
            .get()
            .is_none_or(|online| online.is_connected(player));
        connected
            || self
                .awaiting
                .lock()
                .map_or(true, |awaiting| awaiting.contains_key(&player))
    }
}

impl Drop for Hold {
    fn drop(&mut self) {
        let Ok(mut awaiting) = self.retention.awaiting.lock() else {
            return;
        };
        for player in self.players {
            if let Some(count) = awaiting.get_mut(&player) {
                *count -= 1;
                if *count == 0 {
                    awaiting.remove(&player);
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn players_are_kept_while_connected_or_awaiting_a_result() -> Result<(), ServerError> {
        let (first, second) = (KeyId([1; 16]), KeyId([2; 16]));
        let retention = Arc::new(Retention::default());
        assert!(retention.keeps(first));
        let online = ConnectionLimiter::new(1, 1, 1);
        retention.track(online.clone());
        assert!(!retention.keeps(first));
        let lease = online.try_acquire_key(first);
        assert!(lease.is_some() && retention.keeps(first));
        drop(lease);
        let holds = [
            retention.hold([first, second])?,
            retention.hold([first, second])?,
        ];
        for hold in holds {
            assert!(retention.keeps(first) && retention.keeps(second));
            drop(hold);
        }
        assert!(!retention.keeps(first) && !retention.keeps(second));
        Ok(())
    }
}
