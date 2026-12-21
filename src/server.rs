use std::net::SocketAddr;
use std::sync::Arc;
use std::time::{Duration, Instant};

use axum::Router;
use axum::routing::get;
use tokio::net::TcpListener;
use tokio::sync::watch;
use tokio::task::JoinHandle;
use tokio::time::MissedTickBehavior;

use crate::config::ServerConfig;
use crate::error::ServerError;
use crate::net::limits::ConnectionLimiter;
use crate::net::ws::{SessionRegistry, WsState, ws_upgrade};
use crate::pvp::PvpHub;
use crate::rules::LoadedRules;
use crate::storage::StorageHandle;
use crate::storage::writer::WriterTiming;

const TURN_SWEEP_INTERVAL: Duration = Duration::from_millis(250);

#[derive(Debug)]
pub struct ServerInstance {
    local_addr: SocketAddr,
    storage: StorageHandle,
    hub: PvpHub,
    limiter: ConnectionLimiter,
    shutdown_tx: watch::Sender<bool>,
    sweep_task: JoinHandle<()>,
    task: JoinHandle<Result<(), std::io::Error>>,
}

impl ServerInstance {
    pub async fn start(config: ServerConfig, rules: LoadedRules) -> Result<Self, ServerError> {
        config.validate()?;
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
        let registry = SessionRegistry::new();
        let (shutdown_tx, shutdown_rx) = watch::channel(false);
        let ws_state = WsState {
            rules,
            storage: storage.clone(),
            hub: hub.clone(),
            limiter: limiter.clone(),
            registry: registry.clone(),
            pow_difficulty: config.pow_difficulty,
            auth_timeout: Duration::from_secs(config.auth_timeout_secs),
            send_timeout: Duration::from_secs(config.send_timeout_secs),
            max_frames_per_sec: config.max_frames_per_sec,
            frame_burst: config.frame_burst,
            outbound_queue_capacity: config.outbound_queue_capacity,
            shutdown_rx: shutdown_rx.clone(),
        };
        let sweep_task = spawn_turn_sweep(hub.clone(), registry, shutdown_rx.clone());
        let (local_addr, task) = spawn_http_server(config.bind_addr, ws_state, shutdown_rx).await?;
        Ok(Self {
            local_addr,
            storage,
            hub,
            limiter,
            shutdown_tx,
            sweep_task,
            task,
        })
    }

    pub const fn local_addr(&self) -> SocketAddr {
        self.local_addr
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

    pub async fn shutdown(self) -> Result<(), ServerError> {
        let _ = self.shutdown_tx.send(true);
        let _ = self.sweep_task.await;
        match self.task.await {
            Ok(Ok(())) => {}
            Ok(Err(io_err)) => {
                let _ = self.storage.shutdown().await;
                return Err(ServerError::Io(io_err));
            }
            Err(join_err) => {
                tracing::error!(error = %join_err, "http server task join error");
            }
        }
        self.storage.shutdown().await
    }
}

async fn spawn_http_server(
    bind_addr: SocketAddr,
    ws_state: WsState,
    mut shutdown_rx: watch::Receiver<bool>,
) -> Result<(SocketAddr, JoinHandle<Result<(), std::io::Error>>), ServerError> {
    let app = Router::new()
        .route("/ws", get(ws_upgrade))
        .with_state(ws_state);
    let listener = TcpListener::bind(bind_addr).await?;
    let local_addr = listener.local_addr()?;
    let task = tokio::spawn(async move {
        axum::serve(
            listener,
            app.into_make_service_with_connect_info::<SocketAddr>(),
        )
        .with_graceful_shutdown(async move {
            let _ = shutdown_rx.wait_for(|&stopped| stopped).await;
        })
        .await
    });
    Ok((local_addr, task))
}

fn spawn_turn_sweep(
    hub: PvpHub,
    registry: SessionRegistry,
    mut shutdown_rx: watch::Receiver<bool>,
) -> JoinHandle<()> {
    tokio::spawn(async move {
        let mut ticker = tokio::time::interval(TURN_SWEEP_INTERVAL);
        ticker.set_missed_tick_behavior(MissedTickBehavior::Skip);
        loop {
            tokio::select! {
                biased;
                _ = shutdown_rx.changed() => break,
                _ = ticker.tick() => {
                    let deliveries = hub.expire_timed_out_turns(Instant::now()).await;
                    if !deliveries.is_empty() {
                        registry.dispatch(&deliveries);
                    }
                }
            }
        }
    })
}
