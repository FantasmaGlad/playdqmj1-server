mod listener;
pub mod notify;

use std::net::SocketAddr;
use std::sync::Arc;
use std::time::{Duration, Instant};

use axum::Router;
use axum::routing::get;
use futures_util::FutureExt;
use tokio::net::TcpListener;
use tokio::sync::watch;
use tokio::task::{JoinError, JoinHandle, JoinSet};

use crate::config::ServerConfig;
use crate::error::ServerError;
use crate::net::limits::ConnectionLimiter;
use crate::net::ws::{SessionRegistry, WsState, ws_upgrade};
use crate::pvp::PvpHub;
use crate::rules::LoadedRules;
use crate::storage::StorageHandle;
use crate::storage::writer::WriterTiming;
pub(crate) use listener::TcpSlots;
use listener::{HttpTiming, spawn_http_server};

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
    sweep_task: JoinHandle<()>,
    task: JoinHandle<()>,
    sockets: Arc<TcpSlots>,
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
        let ws_state = build_state(config, rules, shutdown_rx.clone())?;
        let storage = ws_state.storage.clone();
        let hub = ws_state.hub.clone();
        let limiter = ws_state.limiter.clone();
        let sockets = Arc::new(TcpSlots::new(config.max_tcp_connections));
        let api = crate::api::Api::new(&ws_state, Arc::clone(&sockets))?;
        let sweep_task =
            spawn_turn_deadlines(hub.clone(), ws_state.registry.clone(), shutdown_rx.clone());
        let publish_task = api.publish(shutdown_rx.clone());
        let app = Router::new()
            .route("/ws", get(ws_upgrade))
            .with_state(ws_state)
            .merge(api.public());
        let timing = HttpTiming {
            header_read: Duration::from_secs(config.header_timeout_secs),
            shutdown: Duration::from_secs(config.shutdown_timeout_secs),
        };
        let admin_sockets = Arc::new(TcpSlots::new(ADMIN_TCP_CONNECTIONS));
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
            sweep_task,
            task,
            sockets,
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
        let _ = self.shutdown_tx.send(true);
        let (sweep, publish, public, admin) = tokio::join!(
            self.sweep_task,
            self.publish_task,
            self.task,
            self.admin_task
        );
        let result = self.storage.shutdown().await;
        sweep.map_err(std::io::Error::other)?;
        publish.map_err(std::io::Error::other)?;
        public.map_err(std::io::Error::other)?;
        admin.map_err(std::io::Error::other)?;
        result
    }
}

fn spawn_turn_deadlines(
    hub: PvpHub,
    registry: SessionRegistry,
    mut shutdown_rx: watch::Receiver<bool>,
) -> JoinHandle<()> {
    tokio::spawn(async move {
        let mut settling = JoinSet::new();
        loop {
            tokio::select! {
                biased;
                _ = shutdown_rx.changed() => break,
                () = hub.wait_for_turn_deadline() => {
                    let mut expiry = Box::pin(expire_turns(hub.clone(), registry.clone()));
                    if expiry.as_mut().now_or_never().is_none() {
                        settling.spawn(expiry);
                    }
                }
                Some(settled) = settling.join_next() => report_settlement(settled),
            }
        }
        while let Some(settled) = settling.join_next().await {
            report_settlement(settled);
        }
    })
}

async fn expire_turns(hub: PvpHub, registry: SessionRegistry) {
    let deliveries = hub.expire_timed_out_turns(Instant::now()).await;
    registry.dispatch(&deliveries);
}

fn report_settlement(settled: Result<(), JoinError>) {
    if let Err(err) = settled {
        tracing::error!(error = %err, "expired turn settlement failed");
    }
}

fn build_state(
    config: &ServerConfig,
    rules: LoadedRules,
    shutdown_rx: watch::Receiver<bool>,
) -> Result<WsState, ServerError> {
    let rules = Arc::new(rules);
    let storage = StorageHandle::spawn(
        &config.storage,
        config.db_max_page_count,
        WriterTiming {
            batch: Duration::from_millis(config.db_batch_ms),
            recovery: Duration::from_millis(config.db_recovery_ms),
        },
        config.db_queue_capacity,
    )?;
    let hub = PvpHub::new(
        Arc::clone(&rules),
        storage.clone(),
        config.max_rooms,
        config.max_queue_size,
        config.max_spectators_per_room,
        Duration::from_secs(config.turn_timeout_secs),
    );
    let limiter = ConnectionLimiter::new(
        config.max_connections,
        config.max_per_ip,
        config.max_per_key,
    );
    storage.protect_connected(limiter.clone());
    let registry = SessionRegistry::new();

    Ok(WsState {
        trusted_proxy: config.trusted_proxy,
        rules,
        storage,
        hub,
        limiter,
        registry,
        pow_difficulty: config.pow_difficulty,
        auth_timeout: Duration::from_secs(config.auth_timeout_secs),
        send_timeout: Duration::from_secs(config.send_timeout_secs),
        max_frames_per_sec: config.max_frames_per_sec,
        frame_burst: config.frame_burst,
        outbound_queue_capacity: config.outbound_queue_capacity,
        shutdown_rx,
    })
}
