use std::error::Error;
use std::io;
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::{Duration, Instant};

use axum::body::Bytes;
use axum::extract::ws::{CloseFrame, Message, Utf8Bytes, WebSocket, WebSocketUpgrade, close_code};
use axum::extract::{ConnectInfo, State};
use axum::http::StatusCode;
use axum::response::IntoResponse;
use futures_util::{Sink, SinkExt, Stream, StreamExt};
use playdqmj1_core::proto::{
    AuthAccepted, ClientMessage, MAX_FRAME_LEN, ProtocolErrorCode, ProtocolErrorFrame,
    ServerMessage, decode_client_frame,
};
use tokio::sync::{Notify, mpsc, watch};
use tokio::task::JoinHandle;
use tokio::time::timeout;

use crate::auth::{AuthChallenge, Player, unix_timestamp_secs};
use crate::error::ServerError;
use crate::net::limits::{ConnectionLimiter, FrameRateLimiter, IpLease, KeyLease};
use crate::net::registry::{SessionRegistry, encode_message_bytes};
use crate::pvp::{Delivery, PvpHub, SessionId, SessionIdentity};
use crate::rules::LoadedRules;
use crate::storage::{PlayerUpsert, StorageHandle};

const CLOSE_FLUSH_TIMEOUT: Duration = Duration::from_millis(250);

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
        state.limiter.refusals().address.increment();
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
        let _ = timeout(CLOSE_FLUSH_TIMEOUT, close(&mut socket, &stopped)).await;
        return;
    };
    let evict = Arc::new(Notify::new());
    let (out_tx, out_rx) = mpsc::channel::<Bytes>(state.outbound_queue_capacity);
    state
        .registry
        .insert(ident.session_id, out_tx, Arc::clone(&evict));

    let (ws_tx, mut ws_rx) = socket.split();
    let registry = state.registry.clone();
    let writer_task = tokio::spawn(write_frames(
        ws_tx,
        out_rx,
        registry,
        ident.session_id,
        stopped,
    ));

    let flush_before_close = read_client_loop(&mut ws_rx, &mut state, ident, &evict).await;

    state.registry.remove(ident.session_id);
    let cleanup = state.hub.handle_disconnect(ident.session_id);
    state.registry.deliver(&state.hub, cleanup).await;
    if flush_before_close {
        hang_up(writer_task, ws_rx).await;
    } else {
        writer_task.abort();
    }
}

async fn hang_up(
    mut writer_task: JoinHandle<()>,
    mut unread: impl Stream<Item = Result<Message, axum::Error>> + Unpin,
) {
    if timeout(CLOSE_FLUSH_TIMEOUT, &mut writer_task)
        .await
        .is_err()
    {
        writer_task.abort();
    }
    let read_to_the_end = async { while let Some(Ok(_)) = unread.next().await {} };
    let _ = timeout(CLOSE_FLUSH_TIMEOUT, read_to_the_end).await;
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

async fn write_frames(
    mut ws_tx: impl Sink<Message, Error = axum::Error> + Unpin,
    mut out_rx: mpsc::Receiver<Bytes>,
    registry: SessionRegistry,
    session_id: SessionId,
    stopped: watch::Receiver<bool>,
) {
    while let Some(payload) = out_rx.recv().await {
        if let Err(err) = ws_tx.send(Message::Binary(payload)).await {
            if is_stalled(&err) {
                registry.evict(session_id);
            } else if let Some(slot) = registry.take(session_id) {
                slot.evict.notify_one();
            }
            return;
        }
    }
    let _ = close(&mut ws_tx, &stopped).await;
}

async fn close(
    socket: &mut (impl Sink<Message, Error = axum::Error> + Unpin),
    stopped: &watch::Receiver<bool>,
) -> Result<(), axum::Error> {
    if *stopped.borrow() {
        let going_away = CloseFrame {
            code: close_code::AWAY,
            reason: Utf8Bytes::from_static("server stopping"),
        };
        socket.send(Message::Close(Some(going_away))).await?;
    }
    socket.close().await
}

fn is_stalled(err: &(dyn Error + 'static)) -> bool {
    std::iter::successors(Some(err), |&err| err.source())
        .filter_map(|err| err.downcast_ref::<io::Error>())
        .any(|err| err.kind() == io::ErrorKind::TimedOut)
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
        if !rate_limiter.allow(Instant::now()) {
            refuse(state, ident, ProtocolErrorCode::RateLimited, 3);
            return true;
        }
        match frame {
            Message::Binary(bytes) => {
                if !handle_binary_frame(state, ident, &bytes).await {
                    return true;
                }
            }
            Message::Close(_) | Message::Text(_) => return true,
            Message::Ping(_) | Message::Pong(_) => {}
        }
    }
}

fn refuse(state: &WsState, ident: SessionIdentity, code: ProtocolErrorCode, detail_code: u16) {
    let error = ServerMessage::Error(ProtocolErrorFrame { code, detail_code });
    let refusal = [Delivery::single(ident.session_id, error)];
    state.registry.dispatch(&refusal);
}

async fn handle_binary_frame(state: &WsState, ident: SessionIdentity, bytes: &[u8]) -> bool {
    if bytes.len() > MAX_FRAME_LEN {
        return false;
    }
    if let Ok(msg) = decode_client_frame(bytes) {
        let deliveries = state.hub.handle_client_message(ident, &msg);
        state.registry.deliver(&state.hub, deliveries).await;
        true
    } else {
        refuse(state, ident, ProtocolErrorCode::MalformedFrame, 0);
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
    let player = Player::from(&auth);
    persist_authenticated_player(socket, state, PlayerUpsert::new(&player, now_s)).await?;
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
    Some((SessionIdentity { session_id, player }, key_lease))
}

async fn persist_authenticated_player(
    socket: &mut WebSocket,
    state: &WsState,
    upsert: PlayerUpsert,
) -> Option<()> {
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
    use futures_util::FutureExt;

    use super::*;

    #[test]
    fn only_a_stalled_socket_is_a_slow_consumer() {
        for (kind, stalled) in [
            (io::ErrorKind::TimedOut, true),
            (io::ErrorKind::ConnectionReset, false),
        ] {
            let nested = axum::Error::new(axum::Error::new(io::Error::from(kind)));
            assert_eq!(is_stalled(&nested), stalled, "{kind}");
        }
    }

    #[tokio::test]
    async fn a_session_whose_writes_fail_is_ended() {
        for (kind, evictions) in [
            (io::ErrorKind::TimedOut, 1),
            (io::ErrorKind::ConnectionReset, 0),
        ] {
            let registry = SessionRegistry::new();
            let (frames, queued) = mpsc::channel(1);
            let ended = Arc::new(Notify::new());
            registry.insert(7, frames, Arc::clone(&ended));
            let broken = futures_util::sink::unfold((), move |(), _: Message| async move {
                Err(axum::Error::new(io::Error::from(kind)))
            });
            let (_stop, stopped) = watch::channel(false);
            let writer = write_frames(Box::pin(broken), queued, registry.clone(), 7, stopped);
            registry.dispatch(&[Delivery::single(7, ServerMessage::Pong { seq: 1 })]);
            writer.await;
            assert!(ended.notified().now_or_never().is_some(), "{kind}");
            assert_eq!(registry.evictions(), evictions, "{kind}");
        }
    }

    #[tokio::test]
    async fn frames_that_arrive_during_the_close_are_read() {
        let mut read = 0;
        let late = futures_util::stream::iter([1, 2, 3].map(|_| Ok(Message::Ping(Bytes::new()))));
        hang_up(tokio::spawn(async {}), late.inspect(|_| read += 1)).await;
        assert_eq!(read, 3);
        let silent = futures_util::stream::pending();
        let left = hang_up(tokio::spawn(std::future::pending()), silent);
        assert!(timeout(Duration::from_secs(5), left).await.is_ok());
    }
}
