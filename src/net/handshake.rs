use axum::body::Bytes;
use axum::extract::ws::{Message, WebSocket};
use playdqmj1_core::proto::{
    ClientAuth, ClientMessage, ErrorDetail, Incoming, ProtocolErrorCode, ProtocolErrorFrame,
    ServerMessage, decode_client_frame,
};
use tokio::sync::{mpsc, oneshot};

use crate::auth::{LoginChallenge, unix_timestamp_ms, unix_timestamp_secs};
use crate::error::ServerError;
use crate::net::limits::{FrameRateLimiter, KeyLease};
use crate::net::session::{Ending, explain};
use crate::net::ws::WsState;
use crate::pvp::{Eviction, Moment, Session, encode};
use crate::storage::{PlayerUpsert, StoredRatings};

const RETRY_MS: u32 = 1_000;

#[derive(Debug)]
pub(super) struct Opened {
    pub session: Session,
    pub frames: mpsc::Receiver<Bytes>,
    pub ratings: oneshot::Receiver<StoredRatings>,
    pub _key: KeyLease,
}

pub(super) async fn log_in(
    socket: &mut WebSocket,
    state: &WsState,
    limiter: &mut FrameRateLimiter,
) -> Result<Opened, Ending> {
    let challenge = LoginChallenge::generate(state.auth_timeout, state.pow_difficulty)
        .map_err(|err| server_fault(&err))?;
    let hello = challenge.hello(state.rules_digest);
    send(socket, &ServerMessage::Hello(hello)).await?;
    let auth = receive_login(socket, state, limiter).await?;
    let verified = challenge.verify(&state.server_name, unix_timestamp_ms(), &auth);
    let Ok(player) = verified else {
        return Err(refuse(socket, state, ProtocolErrorCode::AuthFailed, 2, 0).await);
    };
    let Some(key) = state.limiter.try_acquire_key(player.key_id) else {
        return Err(refuse(socket, state, ProtocolErrorCode::RateLimited, 1, 0).await);
    };
    let login = PlayerUpsert::new(&player, unix_timestamp_secs());
    let ratings = match state.storage.try_upsert_player(login) {
        Ok(ratings) => ratings,
        Err(ServerError::StorageQueueFull) => {
            tracing::warn!("login refused: storage queue full");
            return Err(refuse(socket, state, ProtocolErrorCode::RateLimited, 2, RETRY_MS).await);
        }
        Err(err) => return Err(server_fault(&err)),
    };
    let (session, frames) = state
        .hub
        .admit(player, Moment::now())
        .map_err(|err| server_fault(&err))?;
    Ok(Opened {
        session,
        frames,
        ratings,
        _key: key,
    })
}

fn server_fault(err: &ServerError) -> Ending {
    if !matches!(err, ServerError::LockPoisoned) {
        tracing::error!(error = %err, "login failed on the server side");
    }
    Ending::ServerFault
}

async fn receive_login(
    socket: &mut WebSocket,
    state: &WsState,
    limiter: &mut FrameRateLimiter,
) -> Result<ClientAuth, Ending> {
    loop {
        let Some(Ok(message)) = socket.recv().await else {
            return Err(Ending::PeerGone);
        };
        if !limiter.allow(std::time::Instant::now()) {
            return Err(Ending::Evicted(Eviction::FrameRate));
        }
        let frame = match message {
            Message::Binary(frame) => frame,
            Message::Ping(_) | Message::Pong(_) => continue,
            Message::Close(_) => return Err(Ending::PeerGone),
            Message::Text(_) => return Err(Ending::Unreadable),
        };
        match decode_client_frame(&frame) {
            Ok(Incoming::Message(ClientMessage::Auth(auth))) => return Ok(auth),
            Ok(Incoming::Message(_)) => {
                return Err(refuse(socket, state, ProtocolErrorCode::AuthFailed, 1, 0).await);
            }
            Ok(Incoming::Ignorable { .. }) => {}
            Err(err) => {
                send(socket, &explain(state, err, &frame)).await?;
                return Err(Ending::Unreadable);
            }
        }
    }
}

async fn refuse(
    socket: &mut WebSocket,
    state: &WsState,
    code: ProtocolErrorCode,
    detail: u16,
    retry_after_ms: u32,
) -> Ending {
    state.hub.metrics().count_refusal(code);
    let error = ServerMessage::Error(ProtocolErrorFrame {
        code,
        detail: ErrorDetail::Other(detail),
        frame_kind: 1,
        retry_after_ms,
    });
    match send(socket, &error).await {
        Ok(()) => Ending::LoginRefused,
        Err(ending) => ending,
    }
}

async fn send(socket: &mut WebSocket, message: &ServerMessage<'_>) -> Result<(), Ending> {
    let frame = encode(message).map_err(|err| {
        tracing::error!(error = %err, "login frame cannot be encoded");
        Ending::ServerFault
    })?;
    let sent = socket.send(Message::Binary(frame)).await;
    sent.map_err(|_| Ending::PeerGone)
}
