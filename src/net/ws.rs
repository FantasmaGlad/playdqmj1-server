use std::collections::BTreeMap;
use std::net::SocketAddr;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use axum::body::Bytes;
use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use axum::extract::{ConnectInfo, State};
use axum::http::StatusCode;
use axum::response::IntoResponse;
use futures_util::{SinkExt, StreamExt};
use playdqmj1_core::proto::{
    AuthAccepted, ClientMessage, MAX_FRAME_LEN, ProtocolErrorCode, ProtocolErrorFrame,
    ServerMessage, decode_client_frame, encode_server_frame,
};
use tokio::sync::{Notify, mpsc, watch};
use tokio::time::timeout;

use crate::auth::{AuthChallenge, unix_timestamp_secs};
use crate::error::ServerError;
use crate::net::limits::{ConnectionLimiter, FrameRateLimiter, IpLease, KeyLease};
use crate::pvp::{Delivery, PvpHub, SessionId, SessionIdentity};
use crate::rules::LoadedRules;
use crate::storage::{PlayerUpsert, StorageHandle};

const CLOSE_FLUSH_TIMEOUT: Duration = Duration::from_millis(250);

#[derive(Debug, Clone)]
struct SessionSlot {
    tx: mpsc::Sender<Bytes>,
    evict: Arc<Notify>,
}

#[derive(Debug, Clone)]
pub struct SessionRegistry {
    slots: Arc<Mutex<BTreeMap<SessionId, SessionSlot>>>,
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
        }
    }

    pub fn insert(&self, id: SessionId, tx: mpsc::Sender<Bytes>, evict: Arc<Notify>) {
        if let Ok(mut guard) = self.slots.lock() {
            guard.insert(id, SessionSlot { tx, evict });
        }
    }

    pub fn remove(&self, id: SessionId) {
        if let Ok(mut guard) = self.slots.lock() {
            guard.remove(&id);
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

    fn dispatch(&self, deliveries: &[Delivery]) {
        for delivery in deliveries {
            if delivery.recipients.is_empty() {
                continue;
            }
            let Some(encoded) = encode_message_bytes(&delivery.message) else {
                continue;
            };
            let targets = self.lookup_slots(&delivery.recipients);
            for (session_id, slot) in targets {
                if slot.tx.try_send(encoded.clone()).is_err() {
                    tracing::warn!(session_id, "evicting slow ws consumer");
                    self.remove(session_id);
                    slot.evict.notify_one();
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

#[derive(Debug, Clone)]
pub struct WsState {
    pub trusted_proxy: Option<std::net::IpAddr>,
    pub rules: Arc<LoadedRules>,
    pub storage: StorageHandle,
    pub hub: PvpHub,
    pub limiter: ConnectionLimiter,
    pub registry: SessionRegistry,
    pub pow_difficulty: u8,
    pub auth_timeout: Duration,
    pub send_timeout: Duration,
    pub max_frames_per_sec: u32,
    pub frame_burst: u32,
    pub outbound_queue_capacity: usize,
    pub shutdown_rx: watch::Receiver<bool>,
}

pub async fn ws_upgrade(
    ws: WebSocketUpgrade,
    headers: axum::http::HeaderMap,
    ConnectInfo(addr): ConnectInfo<SocketAddr>,
    State(state): State<WsState>,
) -> impl IntoResponse {
    if *state.shutdown_rx.borrow() {
        return StatusCode::SERVICE_UNAVAILABLE.into_response();
    }
    let Ok(ip) = crate::net::peer::client_ip(addr.ip(), state.trusted_proxy, &headers) else {
        return StatusCode::BAD_REQUEST.into_response();
    };
    let Some(ip_lease) = state.limiter.try_acquire_ip(ip) else {
        return StatusCode::TOO_MANY_REQUESTS.into_response();
    };
    ws.max_frame_size(MAX_FRAME_LEN)
        .max_message_size(MAX_FRAME_LEN)
        .on_upgrade(move |socket| handle_socket(socket, state, ip_lease))
        .into_response()
}

async fn handle_socket(mut socket: WebSocket, mut state: WsState, _ip_lease: IpLease) {
    let mut stopped = state.shutdown_rx.clone();
    let opened = tokio::select! {
        biased;
        _ = stopped.changed() => None,
        opened = open_session(&mut socket, &state) => opened,
    };
    let Some((ident, _key_lease)) = opened else {
        let _ = timeout(CLOSE_FLUSH_TIMEOUT, socket.close()).await;
        return;
    };
    let evict = Arc::new(Notify::new());
    let (out_tx, out_rx) = mpsc::channel::<Bytes>(state.outbound_queue_capacity);
    state
        .registry
        .insert(ident.session_id, out_tx, Arc::clone(&evict));

    let (ws_tx, mut ws_rx) = socket.split();
    let mut writer_task = spawn_writer(ws_tx, out_rx, state.send_timeout, Arc::clone(&evict));

    let flush_before_close = read_client_loop(&mut ws_rx, &mut state, ident, &evict).await;

    state.registry.remove(ident.session_id);
    let cleanup = state.hub.handle_disconnect(ident.session_id);
    state.registry.deliver(&state.hub, cleanup).await;
    if flush_before_close {
        if timeout(CLOSE_FLUSH_TIMEOUT, &mut writer_task)
            .await
            .is_err()
        {
            writer_task.abort();
        }
    } else {
        writer_task.abort();
    }
}

async fn open_session(
    socket: &mut WebSocket,
    state: &WsState,
) -> Option<(SessionIdentity, KeyLease)> {
    let challenge =
        AuthChallenge::generate(state.auth_timeout.as_secs(), state.pow_difficulty).ok()?;
    let hello = ServerMessage::Hello(challenge.to_server_hello(state.rules.rules_digest()));
    send_direct(socket, &hello, state.auth_timeout).await.ok()?;
    authenticate_socket(socket, state, &challenge).await
}

fn spawn_writer(
    mut ws_tx: futures_util::stream::SplitSink<WebSocket, Message>,
    mut out_rx: mpsc::Receiver<Bytes>,
    send_timeout: Duration,
    evict: Arc<Notify>,
) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        while let Some(payload) = out_rx.recv().await {
            let send_res = timeout(send_timeout, ws_tx.send(Message::Binary(payload))).await;
            if !matches!(send_res, Ok(Ok(()))) {
                evict.notify_one();
                return;
            }
        }
        let _ = timeout(send_timeout, ws_tx.close()).await;
    })
}

async fn read_client_loop(
    ws_rx: &mut futures_util::stream::SplitStream<WebSocket>,
    state: &mut WsState,
    ident: SessionIdentity,
    evict: &Arc<Notify>,
) -> bool {
    let mut rate_limiter = FrameRateLimiter::new(state.max_frames_per_sec, state.frame_burst);
    loop {
        let next = tokio::select! {
            biased;
            () = evict.notified() => return false,
            _ = state.shutdown_rx.changed() => return true,
            item = ws_rx.next() => item,
        };
        let Some(Ok(frame)) = next else {
            return false;
        };
        match frame {
            Message::Binary(bytes) => {
                if !handle_binary_frame(state, ident, &bytes, &mut rate_limiter).await {
                    return true;
                }
            }
            Message::Close(_) | Message::Text(_) => return true,
            Message::Ping(_) | Message::Pong(_) => {}
        }
    }
}

async fn handle_binary_frame(
    state: &WsState,
    ident: SessionIdentity,
    bytes: &[u8],
    rate_limiter: &mut FrameRateLimiter,
) -> bool {
    if bytes.len() > MAX_FRAME_LEN {
        return false;
    }
    if !rate_limiter.allow(Instant::now()) {
        let err_delivery = [Delivery::single(
            ident.session_id,
            ServerMessage::Error(ProtocolErrorFrame {
                code: ProtocolErrorCode::RateLimited,
                detail_code: 3,
            }),
        )];
        state.registry.dispatch(&err_delivery);
        return true;
    }
    if let Ok(msg) = decode_client_frame(bytes) {
        let deliveries = state.hub.handle_client_message(ident, &msg);
        state.registry.deliver(&state.hub, deliveries).await;
        true
    } else {
        let err_delivery = [Delivery::single(
            ident.session_id,
            ServerMessage::Error(ProtocolErrorFrame {
                code: ProtocolErrorCode::MalformedFrame,
                detail_code: 0,
            }),
        )];
        state.registry.dispatch(&err_delivery);
        false
    }
}

async fn authenticate_socket(
    socket: &mut WebSocket,
    state: &WsState,
    challenge: &AuthChallenge,
) -> Option<(SessionIdentity, KeyLease)> {
    let auth = recv_and_verify_auth(socket, state.auth_timeout, challenge).await?;
    let Some(key_lease) = state.limiter.try_acquire_key(auth.key_id) else {
        let _ = send_error(
            socket,
            ProtocolErrorCode::RateLimited,
            1,
            state.auth_timeout,
        )
        .await;
        return None;
    };
    let now_s = unix_timestamp_secs();
    persist_authenticated_player(socket, state, &auth, now_s).await?;
    let Ok(session_id) = state.hub.allocate_session_id() else {
        let _ = send_error(
            socket,
            ProtocolErrorCode::InternalError,
            2,
            state.auth_timeout,
        )
        .await;
        return None;
    };
    let accepted = ServerMessage::AuthAccepted(AuthAccepted {
        session_id,
        server_time_s: now_s,
    });
    if send_direct(socket, &accepted, state.auth_timeout)
        .await
        .is_err()
        || state.hub.register_session(session_id).is_err()
    {
        return None;
    }
    Some((
        SessionIdentity {
            session_id,
            key_id: auth.key_id,
            nickname: auth.nickname,
        },
        key_lease,
    ))
}

async fn persist_authenticated_player(
    socket: &mut WebSocket,
    state: &WsState,
    auth: &playdqmj1_core::proto::ClientAuth,
    now_s: u64,
) -> Option<()> {
    let upsert = PlayerUpsert {
        key_id: auth.key_id,
        public_key: auth.public_key,
        alg: auth.alg,
        nickname: auth.nickname.as_str().to_string(),
        seen_at_s: now_s,
    };
    if let Err(err) = state.storage.try_upsert_player(upsert) {
        tracing::warn!(error = %err, "rejecting auth due to storage pressure");
        let (code, detail) = match err {
            ServerError::StorageQueueFull => (ProtocolErrorCode::RateLimited, 2),
            _ => (ProtocolErrorCode::InternalError, 1),
        };
        let _ = send_error(socket, code, detail, state.auth_timeout).await;
        return None;
    }
    Some(())
}

async fn recv_and_verify_auth(
    socket: &mut WebSocket,
    auth_timeout: Duration,
    challenge: &AuthChallenge,
) -> Option<playdqmj1_core::proto::ClientAuth> {
    let next_msg = timeout(auth_timeout, socket.recv()).await.ok()??;
    let Ok(Message::Binary(bytes)) = next_msg else {
        return None;
    };
    if bytes.len() > MAX_FRAME_LEN {
        return None;
    }
    let Ok(ClientMessage::Auth(auth)) = decode_client_frame(&bytes) else {
        let _ = send_error(socket, ProtocolErrorCode::AuthFailed, 1, auth_timeout).await;
        return None;
    };
    let now_s = unix_timestamp_secs();
    if challenge.verify_response(now_s, &auth).is_err() {
        let _ = send_error(socket, ProtocolErrorCode::AuthFailed, 2, auth_timeout).await;
        return None;
    }
    Some(auth)
}

fn encode_message_bytes(msg: &ServerMessage) -> Option<Bytes> {
    let mut buf = [0u8; MAX_FRAME_LEN];
    let len = encode_server_frame(msg, &mut buf).ok()?;
    Some(Bytes::copy_from_slice(&buf[..len]))
}

async fn send_direct(
    socket: &mut WebSocket,
    msg: &ServerMessage,
    send_timeout: Duration,
) -> Result<(), ()> {
    let payload = encode_message_bytes(msg).ok_or(())?;
    timeout(send_timeout, socket.send(Message::Binary(payload)))
        .await
        .map_err(|_| ())?
        .map_err(|_| ())
}

async fn send_error(
    socket: &mut WebSocket,
    code: ProtocolErrorCode,
    detail_code: u16,
    send_timeout: Duration,
) -> Result<(), ()> {
    send_direct(
        socket,
        &ServerMessage::Error(ProtocolErrorFrame { code, detail_code }),
        send_timeout,
    )
    .await
}

#[cfg(test)]
mod tests {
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
    }
}
