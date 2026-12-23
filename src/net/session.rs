use std::error::Error;
use std::io;
use std::pin::pin;
use std::sync::Arc;
use std::time::Duration;

use axum::body::Bytes;
use axum::extract::ws::{CloseFrame, Message, Utf8Bytes, WebSocket};
use futures_util::SinkExt;
use playdqmj1_core::proto::{
    ErrorDetail, Incoming, ProtoError, ProtocolErrorCode, ProtocolErrorFrame, ServerMessage,
    decode_client_frame,
};
use tokio::sync::{mpsc, watch};
use tokio::time::{sleep_until, timeout};

use crate::net::handshake::{Opened, log_in};
use crate::net::heartbeat::{Beat, Heartbeat};
use crate::net::limits::{FrameRateLimiter, IpLease};
use crate::net::ws::WsState;
use crate::pvp::{Eviction, Moment, Session};

const CLOSE_LIMIT: Duration = Duration::from_secs(1);
const KIND_OFFSET: usize = 5;

const GOING_AWAY: u16 = 1001;
const PROTOCOL_ERROR: u16 = 1002;
const POLICY: u16 = 1008;
const SERVER_ERROR: u16 = 1011;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Ending {
    PeerGone,
    Stopping,
    Unreadable,
    LoginRefused,
    ServerFault,
    Evicted(Eviction),
}

impl Ending {
    fn close_frame(self) -> Option<CloseFrame> {
        let (code, reason) = match self {
            Self::PeerGone => return None,
            Self::Stopping => (GOING_AWAY, "server stopping"),
            Self::Unreadable => (PROTOCOL_ERROR, "unreadable frame"),
            Self::LoginRefused => (POLICY, "login refused"),
            Self::ServerFault | Self::Evicted(Eviction::Unsendable) => {
                (SERVER_ERROR, "server error")
            }
            Self::Evicted(Eviction::FrameRate) => (POLICY, "too many frames"),
            Self::Evicted(Eviction::Idle) => (POLICY, "idle connection"),
            Self::Evicted(Eviction::Replaced) => (POLICY, "session replaced"),
            Self::Evicted(Eviction::QueueFull | Eviction::Stalled) => (POLICY, "slow reader"),
        };
        let reason = Utf8Bytes::from_static(reason);
        Some(CloseFrame { code, reason })
    }
}

pub(super) fn explain(state: &WsState, err: ProtoError, frame: &[u8]) -> ServerMessage<'static> {
    let (code, detail) = match err {
        ProtoError::UnsupportedVersion { expected, .. } => {
            (ProtocolErrorCode::UnsupportedVersion, u16::from(expected))
        }
        _ => (ProtocolErrorCode::MalformedFrame, 0),
    };
    state.hub.metrics().count_refusal(code);
    ServerMessage::Error(ProtocolErrorFrame {
        code,
        detail: ErrorDetail::Other(detail),
        frame_kind: frame.get(KIND_OFFSET).copied().unwrap_or(0),
        retry_after_ms: 0,
    })
}

pub(super) async fn serve(mut socket: WebSocket, state: Arc<WsState>, _address: IpLease) {
    let mut stopped = state.shutdown_rx.clone();
    let mut limiter = FrameRateLimiter::new(state.max_frames_per_sec, state.frame_burst);
    let login = timeout(
        state.auth_timeout,
        log_in(&mut socket, &state, &mut limiter),
    );
    let opened = tokio::select! {
        biased;
        _ = stopped.changed() => Err(Ending::Stopping),
        opened = login => opened.unwrap_or(Err(Ending::LoginRefused)),
    };
    let ending = match opened {
        Ok(opened) => play(&mut socket, &state, opened, limiter, stopped).await,
        Err(ending) => ending,
    };
    if let Ending::Evicted(cause) = ending {
        tracing::debug!(?cause, "websocket session evicted");
        state.hub.metrics().count_eviction(cause);
    }
    close(socket, ending).await;
}

async fn play(
    socket: &mut WebSocket,
    state: &WsState,
    mut opened: Opened,
    mut limiter: FrameRateLimiter,
    mut stopped: watch::Receiver<bool>,
) -> Ending {
    let ending = exchange(socket, state, &mut opened, &mut limiter, &mut stopped).await;
    let Opened {
        session,
        mut frames,
        ..
    } = opened;
    state.hub.disconnect(&session, Moment::now());
    if ending != Ending::PeerGone {
        let flushed = timeout(CLOSE_LIMIT, flush(socket, &mut frames)).await;
        tracing::trace!(complete = flushed.is_ok(), "last frames written");
    }
    ending
}

async fn exchange(
    socket: &mut WebSocket,
    state: &WsState,
    opened: &mut Opened,
    limiter: &mut FrameRateLimiter,
    stopped: &mut watch::Receiver<bool>,
) -> Ending {
    let session = opened.session.clone();
    let mut ratings_unknown = true;
    let mut heartbeat = Heartbeat::new(state.rhythm, Moment::now().instant);
    let mut alarm = pin!(sleep_until(heartbeat.next().into()));
    loop {
        tokio::select! {
            biased;
            cause = session.evicted() => return Ending::Evicted(cause),
            _ = stopped.changed() => return Ending::Stopping,
            Some(frame) = opened.frames.recv() => {
                if let Err(ending) = send(socket, Message::Binary(frame)).await {
                    return ending;
                }
            }
            stored = &mut opened.ratings, if ratings_unknown => {
                ratings_unknown = false;
                if let Ok(stored) = stored {
                    state.hub.learn_ratings(&session, stored);
                }
            }
            received = socket.recv() => {
                let Some(Ok(message)) = received else {
                    return Ending::PeerGone;
                };
                let now = Moment::now();
                heartbeat.frame_received(now.instant);
                if let Err(ending) = receive(state, &session, message, limiter, now) {
                    return ending;
                }
            }
            () = &mut alarm => {
                if let Err(ending) = beat(socket, &mut heartbeat).await {
                    return ending;
                }
                alarm.as_mut().reset(heartbeat.next().into());
            }
        }
    }
}

async fn beat(socket: &mut WebSocket, heartbeat: &mut Heartbeat) -> Result<(), Ending> {
    match heartbeat.beat(Moment::now().instant) {
        Beat::Dead => Err(Ending::Evicted(Eviction::Idle)),
        Beat::Wait => Ok(()),
        Beat::Ping => send(socket, Message::Ping(Bytes::new())).await,
    }
}

async fn send(socket: &mut WebSocket, message: Message) -> Result<(), Ending> {
    socket.send(message).await.map_err(|err| lost(&err))
}

fn receive(
    state: &WsState,
    session: &Session,
    message: Message,
    limiter: &mut FrameRateLimiter,
    now: Moment,
) -> Result<(), Ending> {
    if !limiter.allow(now.instant) {
        let code = ProtocolErrorCode::RateLimited;
        state.hub.metrics().count_refusal(code);
        session.send(&ServerMessage::Error(ProtocolErrorFrame {
            code,
            detail: ErrorDetail::Other(3),
            frame_kind: 0,
            retry_after_ms: 0,
        }));
        return Err(Ending::Evicted(Eviction::FrameRate));
    }
    let frame = match message {
        Message::Binary(frame) => frame,
        Message::Ping(_) | Message::Pong(_) => return Ok(()),
        Message::Close(_) => return Err(Ending::PeerGone),
        Message::Text(_) => return Err(Ending::Unreadable),
    };
    match decode_client_frame(&frame) {
        Ok(Incoming::Message(message)) => state.hub.handle(session, &message, now),
        Ok(Incoming::Ignorable { .. }) => {}
        Err(err) => {
            session.send(&explain(state, err, &frame));
            return Err(Ending::Unreadable);
        }
    }
    Ok(())
}

fn lost(err: &axum::Error) -> Ending {
    if is_stalled(err) {
        Ending::Evicted(Eviction::Stalled)
    } else {
        Ending::PeerGone
    }
}

fn is_stalled(err: &(dyn Error + 'static)) -> bool {
    std::iter::successors(Some(err), |&err| err.source())
        .filter_map(|err| err.downcast_ref::<io::Error>())
        .any(|err| err.kind() == io::ErrorKind::TimedOut)
}

async fn flush(socket: &mut WebSocket, frames: &mut mpsc::Receiver<Bytes>) {
    while let Ok(frame) = frames.try_recv() {
        if socket.send(Message::Binary(frame)).await.is_err() {
            return;
        }
    }
}

async fn close(mut socket: WebSocket, ending: Ending) {
    let farewell = async {
        if let Some(frame) = ending.close_frame() {
            socket.flush().await?;
            socket.send(Message::Close(Some(frame))).await?;
        }
        while socket.recv().await.transpose()?.is_some() {}
        Ok::<(), axum::Error>(())
    };
    let answered = timeout(CLOSE_LIMIT, farewell).await;
    tracing::trace!(answered = answered.is_ok(), "websocket closed");
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_stalled_socket_is_a_slow_reader() {
        for (kind, ending) in [
            (io::ErrorKind::TimedOut, Ending::Evicted(Eviction::Stalled)),
            (io::ErrorKind::ConnectionReset, Ending::PeerGone),
        ] {
            let nested = axum::Error::new(axum::Error::new(io::Error::from(kind)));
            assert_eq!(lost(&nested), ending, "{kind}");
        }
    }
}
