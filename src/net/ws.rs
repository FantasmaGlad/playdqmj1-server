use std::net::{IpAddr, SocketAddr};
use std::sync::Arc;
use std::time::Duration;

use axum::extract::ws::WebSocketUpgrade;
use axum::extract::{ConnectInfo, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use playdqmj1_core::proto::{MAX_CLIENT_FRAME, MAX_SERVER_FRAME, RULES_DIGEST_LEN, ServerName};
use tokio::sync::watch;

use crate::net::heartbeat::Rhythm;
use crate::net::limits::ConnectionLimiter;
use crate::net::peer::client_ip;
use crate::net::session::serve;
use crate::pvp::PvpHub;
use crate::storage::StorageHandle;

const MASKED_HEADER_LEN: usize = 14;
const READ_BUFFER: usize = MASKED_HEADER_LEN + MAX_CLIENT_FRAME;
const MAX_UNSENT: usize = 2 * MAX_SERVER_FRAME;

#[derive(Debug)]
pub struct WsState {
    pub server_name: ServerName,
    pub trusted_proxy: Option<IpAddr>,
    pub rules_digest: [u8; RULES_DIGEST_LEN],
    pub storage: StorageHandle,
    pub hub: PvpHub,
    pub limiter: ConnectionLimiter,
    pub pow_difficulty: u8,
    pub auth_timeout: Duration,
    pub rhythm: Rhythm,
    pub max_frames_per_sec: u32,
    pub frame_burst: u32,
    pub shutdown_rx: watch::Receiver<bool>,
}

pub async fn ws_upgrade(
    ws: WebSocketUpgrade,
    headers: HeaderMap,
    ConnectInfo(addr): ConnectInfo<SocketAddr>,
    State(state): State<Arc<WsState>>,
) -> Response {
    if *state.shutdown_rx.borrow() {
        return StatusCode::SERVICE_UNAVAILABLE.into_response();
    }
    let Ok(ip) = client_ip(addr.ip(), state.trusted_proxy, &headers) else {
        state.limiter.refusals().address.increment();
        return StatusCode::BAD_REQUEST.into_response();
    };
    let Some(address) = state.limiter.try_acquire_ip(ip) else {
        return StatusCode::TOO_MANY_REQUESTS.into_response();
    };
    ws.read_buffer_size(READ_BUFFER)
        .write_buffer_size(0)
        .max_write_buffer_size(MAX_UNSENT)
        .max_frame_size(MAX_CLIENT_FRAME)
        .max_message_size(MAX_CLIENT_FRAME)
        .on_upgrade(move |socket| serve(socket, state, address))
}
