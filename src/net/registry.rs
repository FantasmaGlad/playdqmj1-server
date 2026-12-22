use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use axum::body::Bytes;
use playdqmj1_core::proto::{MAX_FRAME_LEN, ServerMessage, encode_server_frame};
use tokio::sync::mpsc::error::TrySendError;
use tokio::sync::{Notify, mpsc};

use crate::metrics::Counter;
use crate::pvp::{Delivery, PvpHub, SessionId};

#[derive(Debug, Clone)]
pub(super) struct SessionSlot {
    tx: mpsc::Sender<Bytes>,
    pub(super) evict: Arc<Notify>,
}

#[derive(Debug, Clone)]
pub struct SessionRegistry {
    slots: Arc<Mutex<BTreeMap<SessionId, SessionSlot>>>,
    evictions: Arc<Counter>,
}

impl Default for SessionRegistry {
    fn default() -> Self {
        Self::new()
    }
}

impl SessionRegistry {
    pub fn new() -> Self {
        Self {
            slots: Arc::new(Mutex::new(BTreeMap::new())),
            evictions: Arc::default(),
        }
    }

    pub fn insert(&self, id: SessionId, tx: mpsc::Sender<Bytes>, evict: Arc<Notify>) {
        if let Ok(mut guard) = self.slots.lock() {
            guard.insert(id, SessionSlot { tx, evict });
        }
    }

    pub fn remove(&self, id: SessionId) {
        self.take(id);
    }

    pub(crate) fn evictions(&self) -> u64 {
        self.evictions.value()
    }

    pub(super) fn take(&self, id: SessionId) -> Option<SessionSlot> {
        self.slots.lock().ok()?.remove(&id)
    }

    pub(super) fn evict(&self, id: SessionId) {
        if let Some(slot) = self.take(id) {
            tracing::warn!(session_id = id, "evicting slow websocket consumer");
            self.evictions.increment();
            slot.evict.notify_one();
        }
    }

    pub async fn deliver(&self, hub: &PvpHub, deliveries: Vec<Delivery>) {
        let (awaiting, ready): (Vec<_>, Vec<_>) =
            deliveries.into_iter().partition(Delivery::awaits_rating);
        self.dispatch(&ready);
        for delivery in awaiting {
            self.dispatch(&hub.confirm(delivery).await);
        }
    }

    pub(super) fn dispatch(&self, deliveries: &[Delivery]) {
        for delivery in deliveries {
            if delivery.recipients.is_empty() {
                continue;
            }
            let Some(encoded) = encode_message_bytes(&delivery.message) else {
                continue;
            };
            let targets = self.lookup_slots(&delivery.recipients);
            for (session_id, slot) in targets {
                match slot.tx.try_send(encoded.clone()) {
                    Ok(()) => {}
                    Err(TrySendError::Full(_)) => self.evict(session_id),
                    Err(TrySendError::Closed(_)) => self.remove(session_id),
                }
            }
        }
    }

    fn lookup_slots(&self, recipients: &[SessionId]) -> Vec<(SessionId, SessionSlot)> {
        let Ok(guard) = self.slots.lock() else {
            return Vec::new();
        };
        recipients
            .iter()
            .filter_map(|&id| guard.get(&id).cloned().map(|slot| (id, slot)))
            .collect()
    }
}

pub(super) fn encode_message_bytes(msg: &ServerMessage) -> Option<Bytes> {
    let mut buf = [0u8; MAX_FRAME_LEN];
    let len = encode_server_frame(msg, &mut buf).ok()?;
    Some(Bytes::copy_from_slice(&buf[..len]))
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use tokio::time::timeout;

    use super::*;

    #[tokio::test]
    async fn slow_consumer_triggers_evict_notify_and_removes_slot() {
        let registry = SessionRegistry::new();
        let (tx, _rx_stalled) = mpsc::channel::<Bytes>(1);
        let evict = Arc::new(Notify::new());
        registry.insert(42, tx, Arc::clone(&evict));

        let d1 = [Delivery::single(42, ServerMessage::Pong { seq: 1 })];
        let d2 = [Delivery::single(42, ServerMessage::Pong { seq: 2 })];
        registry.dispatch(&d1);
        registry.dispatch(&d2);

        let notified = timeout(Duration::from_millis(100), evict.notified()).await;
        assert!(notified.is_ok());
        assert!(registry.lookup_slots(&[42]).is_empty());
        assert_eq!(registry.evictions(), 1);
        registry.evict(42);
        assert_eq!(registry.evictions(), 1);
    }
}
