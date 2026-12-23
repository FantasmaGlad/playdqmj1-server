mod listener;
pub mod notify;
mod socket;

use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use axum::Router;
use axum::routing::get;
use tokio::net::TcpListener;
use tokio::sync::watch;
use tokio::task::JoinHandle;
use tokio::time::timeout;

use crate::config::ServerConfig;
use crate::error::ServerError;
use crate::net::heartbeat::Rhythm;
use crate::net::limits::ConnectionLimiter;
use crate::net::ws::{WsState, ws_upgrade};
use crate::pvp::{HubLimits, Moment, PendingResults, PvpHub};
use crate::rules::LoadedRules;
use crate::storage::StorageHandle;
use crate::storage::writer::WriterTiming;
use listener::{HttpTiming, spawn_http_server};
pub(crate) use socket::TcpSlots;

const ADMIN_TCP_CONNECTIONS: u32 = 64;

#[derive(Debug)]
pub struct ServerInstance {
    local_addr: SocketAddr,
    admin_addr: SocketAddr,
    publish_task: JoinHandle<()>,
    admin_task: JoinHandle<()>,
    storage: StorageHandle,
    hub: PvpHub,
    limiter: ConnectionLimiter,
    shutdown_tx: watch::Sender<bool>,
    deadlines_task: JoinHandle<()>,
    results_task: JoinHandle<()>,
    task: JoinHandle<()>,
    sockets: Arc<TcpSlots>,
    limits: StopLimits,
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct StopLimits {
    pub drain: Duration,
    pub results: Duration,
}

impl ServerInstance {
    pub async fn start(config: ServerConfig, rules: LoadedRules) -> Result<Self, ServerError> {
        config.validate()?;
        let public = TcpListener::bind(config.bind_addr).await?;
        let internal = TcpListener::bind(config.admin_bind_addr).await?;
        let local_addr = public.local_addr()?;
        let admin_addr = internal.local_addr()?;
        Self::serve(&config, rules, public, internal, local_addr, admin_addr)
    }

    fn serve(
        config: &ServerConfig,
        rules: LoadedRules,
        public: TcpListener,
        internal: TcpListener,
        local_addr: SocketAddr,
        admin_addr: SocketAddr,
    ) -> Result<Self, ServerError> {
        let (shutdown_tx, shutdown_rx) = watch::channel(false);
        let (ws_state, results) = build_state(config, rules, shutdown_rx.clone())?;
        let storage = ws_state.storage.clone();
        let hub = ws_state.hub.clone();
        let limiter = ws_state.limiter.clone();
        let stall_limit = Duration::from_secs(config.send_timeout_secs);
        let sockets = Arc::new(TcpSlots::new(config.max_tcp_connections, stall_limit));
        let api = crate::api::Api::new(&ws_state, Arc::clone(&sockets))?;
        let deadlines_task = tokio::spawn(expire_deadlines(hub.clone(), shutdown_rx.clone()));
        let results_task = tokio::spawn(results.settle(hub.clone(), shutdown_rx.clone()));
        let publish_task = api.publish(shutdown_rx.clone());
        let app = Router::new()
            .route("/ws", get(ws_upgrade))
            .with_state(Arc::new(ws_state))
            .merge(api.public());
        let timing = http_timing(config);
        let admin_sockets = Arc::new(TcpSlots::new(ADMIN_TCP_CONNECTIONS, stall_limit));
        let admin_task = spawn_http_server(
            internal,
            api.internal(),
            admin_sockets,
            timing,
            shutdown_rx.clone(),
        );
        let task = spawn_http_server(public, app, Arc::clone(&sockets), timing, shutdown_rx);
        Ok(Self {
            local_addr,
            admin_addr,
            publish_task,
            admin_task,
            storage,
            hub,
            limiter,
            shutdown_tx,
            deadlines_task,
            results_task,
            task,
            sockets,
            limits: stop_limits(config),
        })
    }

    pub const fn local_addr(&self) -> SocketAddr {
        self.local_addr
    }

    pub const fn admin_addr(&self) -> SocketAddr {
        self.admin_addr
    }

    pub const fn storage(&self) -> &StorageHandle {
        &self.storage
    }

    pub const fn hub(&self) -> &PvpHub {
        &self.hub
    }

    pub const fn limiter(&self) -> &ConnectionLimiter {
        &self.limiter
    }

    pub fn open_sockets(&self) -> usize {
        self.sockets.open()
    }

    pub async fn shutdown(self) -> Result<(), ServerError> {
        end_matches(&self.hub, self.limits).await;
        let _ = self.shutdown_tx.send(true);
        let ended = tokio::join!(
            self.deadlines_task,
            self.results_task,
            self.publish_task,
            self.task,
            self.admin_task
        );
        let result = self.storage.shutdown().await;
        for task in [ended.0, ended.1, ended.2, ended.3, ended.4] {
            task.map_err(std::io::Error::other)?;
        }
        result
    }
}

pub(crate) async fn end_matches(hub: &PvpHub, limits: StopLimits) {
    hub.drain(Moment::now().after(limits.drain));
    if timeout(limits.drain, hub.matches_over()).await.is_err() {
        let matches = hub.active_match_count();
        tracing::info!(matches, "drain ended with open matches");
    }
    hub.cancel_matches(Moment::now());
    if timeout(limits.results, hub.matches_over()).await.is_err() {
        tracing::error!("ranked results still unwritten when stopping");
        hub.announce_unwritten_results();
    }
}

const fn stop_limits(config: &ServerConfig) -> StopLimits {
    StopLimits {
        drain: Duration::from_secs(config.drain_timeout_secs),
        results: Duration::from_secs(config.shutdown_timeout_secs),
    }
}

const fn hub_limits(config: &ServerConfig) -> HubLimits {
    HubLimits {
        max_rooms: config.max_rooms,
        max_matches: config.max_matches,
        max_spectators: config.max_spectators_per_room,
        waiting_frames: config.outbound_queue_capacity,
        turn_timeout: Duration::from_secs(config.turn_timeout_secs),
        resume_timeout: Duration::from_secs(config.resume_timeout_secs),
        room_timeout: Duration::from_secs(config.room_timeout_secs),
        rematch_timeout: Duration::from_secs(config.rematch_timeout_secs),
    }
}

const fn http_timing(config: &ServerConfig) -> HttpTiming {
    HttpTiming {
        header_read: Duration::from_secs(config.header_timeout_secs),
        shutdown: Duration::from_secs(config.shutdown_timeout_secs),
    }
}

async fn expire_deadlines(hub: PvpHub, mut stopped: watch::Receiver<bool>) {
    loop {
        tokio::select! {
            biased;
            _ = stopped.changed() => return,
            () = hub.wait_for_deadline() => hub.expire(Moment::now()),
        }
    }
}

pub(crate) fn build_state(
    config: &ServerConfig,
    rules: LoadedRules,
    shutdown_rx: watch::Receiver<bool>,
) -> Result<(WsState, PendingResults), ServerError> {
    let server_name = config.public_name()?;
    let rules_digest = rules.digest();
    let limits = hub_limits(config);
    let storage = StorageHandle::spawn(
        &config.storage,
        config.db_max_page_count,
        WriterTiming {
            batch: Duration::from_millis(config.db_batch_ms),
            recovery: Duration::from_millis(config.db_recovery_ms),
            retention: Duration::from_hours(24 * config.retention_days),
            longest_play: limits.longest_play(),
        },
        config.db_queue_capacity,
    )?;
    let (hub, results) = PvpHub::new(Arc::new(rules), storage.clone(), limits);
    let limiter = ConnectionLimiter::new(
        config.max_connections,
        config.max_per_ip,
        config.max_per_key,
    );
    storage.protect_connected(limiter.clone());
    let state = WsState {
        server_name,
        trusted_proxy: config.trusted_proxy,
        rules_digest,
        storage,
        hub,
        limiter,
        pow_difficulty: config.pow_difficulty,
        auth_timeout: Duration::from_secs(config.auth_timeout_secs),
        rhythm: Rhythm {
            ping_interval: Duration::from_secs(config.ping_interval_secs),
            idle_timeout: Duration::from_secs(config.idle_timeout_secs),
        },
        max_frames_per_sec: config.max_frames_per_sec,
        frame_burst: config.frame_burst,
        shutdown_rx,
    };
    Ok((state, results))
}

#[cfg(test)]
mod tests {
    use playdqmj1_core::proto::ServerName;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpStream;

    use super::*;
    use crate::config::StorageLocation;

    type TestResult<T = ()> = Result<T, Box<dyn std::error::Error>>;

    async fn readiness(server: &ServerInstance) -> TestResult<String> {
        let mut tcp = TcpStream::connect(server.admin_addr()).await?;
        tcp.write_all(b"GET /readyz HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n")
            .await?;
        let mut reply = String::new();
        timeout(Duration::from_secs(5), tcp.read_to_string(&mut reply)).await??;
        Ok(reply.lines().next().unwrap_or_default().to_owned())
    }

    #[tokio::test]
    async fn a_panic_inside_the_lobby_fails_the_readiness_probe() -> TestResult {
        let any_port = SocketAddr::from(([127, 0, 0, 1], 0));
        let config = ServerConfig {
            server_name: Some(ServerName::parse("play.example.test")?),
            bind_addr: any_port,
            admin_bind_addr: any_port,
            storage: StorageLocation::InMemory,
            ..ServerConfig::default()
        };
        let rules = LoadedRules::from_files(crate::tables::synthetic())?;
        let server = ServerInstance::start(config, rules).await?;
        assert_eq!(readiness(&server).await?, "HTTP/1.1 200 OK");
        server.hub.abandon_lobby();
        let refused = "HTTP/1.1 503 Service Unavailable";
        assert_eq!(readiness(&server).await?, refused);
        timeout(Duration::from_secs(5), server.shutdown()).await??;
        Ok(())
    }
}
