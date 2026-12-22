mod listener;
pub mod notify;
mod socket;

use std::net::SocketAddr;
use std::sync::Arc;
use std::time::{Duration, Instant};

use axum::Router;
use axum::routing::get;
use futures_util::FutureExt;
use tokio::net::TcpListener;
use tokio::sync::watch;
use tokio::task::{JoinError, JoinHandle, JoinSet};
use tokio::time::timeout;

use crate::config::ServerConfig;
use crate::error::ServerError;
use crate::net::limits::ConnectionLimiter;
use crate::net::registry::SessionRegistry;
use crate::net::ws::{WsState, ws_upgrade};
use crate::pvp::PvpHub;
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
    state: WsState,
    shutdown_timeout: Duration,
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
        let state = ws_state.clone();
        let stall_limit = Duration::from_secs(config.send_timeout_secs);
        let sockets = Arc::new(TcpSlots::new(config.max_tcp_connections, stall_limit));
        let api = crate::api::Api::new(&ws_state, Arc::clone(&sockets))?;
        let sweep_task = spawn_turn_deadlines(
            state.hub.clone(),
            state.registry.clone(),
            shutdown_rx.clone(),
        );
        let publish_task = api.publish(shutdown_rx.clone());
        let app = Router::new()
            .route("/ws", get(ws_upgrade))
            .with_state(ws_state)
            .merge(api.public());
        let timing = HttpTiming {
            header_read: Duration::from_secs(config.header_timeout_secs),
            shutdown: Duration::from_secs(config.shutdown_timeout_secs),
        };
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
            state,
            shutdown_timeout: timing.shutdown,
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
        &self.state.storage
    }

    pub const fn hub(&self) -> &PvpHub {
        &self.state.hub
    }

    pub const fn limiter(&self) -> &ConnectionLimiter {
        &self.state.limiter
    }

    pub fn open_sockets(&self) -> usize {
        self.sockets.open()
    }

    pub async fn shutdown(self) -> Result<(), ServerError> {
        let WsState { hub, registry, .. } = &self.state;
        close_matches(hub, registry, self.shutdown_timeout).await;
        let _ = self.shutdown_tx.send(true);
        let (sweep, publish, public, admin) = tokio::join!(
            self.sweep_task,
            self.publish_task,
            self.task,
            self.admin_task
        );
        let result = self.state.storage.shutdown().await;
        sweep.map_err(std::io::Error::other)?;
        publish.map_err(std::io::Error::other)?;
        public.map_err(std::io::Error::other)?;
        admin.map_err(std::io::Error::other)?;
        result
    }
}

async fn close_matches(hub: &PvpHub, registry: &SessionRegistry, limit: Duration) {
    let closed = async {
        registry.deliver(hub, hub.stop()).await;
        hub.results_told().await;
    };
    if timeout(limit, closed).await.is_err() {
        tracing::error!("ranked results still unwritten when stopping");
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
    let expired = hub.expire_timed_out_turns(Instant::now());
    registry.deliver(&hub, expired).await;
}

fn report_settlement(settled: Result<(), JoinError>) {
    if let Err(err) = settled {
        tracing::error!(error = %err, "expired turn settlement failed");
    }
}

pub(crate) fn build_state(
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
        max_frames_per_sec: config.max_frames_per_sec,
        frame_burst: config.frame_burst,
        outbound_queue_capacity: config.outbound_queue_capacity,
        shutdown_rx,
    })
}

#[cfg(test)]
mod tests {
    use axum::body::Bytes;
    use playdqmj1_core::proto::{
        BattleTeamSnapshot, ClientMessage, KeyId, League, Nickname, QueueJoin, ServerMessage,
        SignatureAlgorithm, TeamMonster, decode_server_frame,
    };
    use tokio::sync::{Notify, mpsc};
    use tokio::time::sleep;

    use super::*;
    use crate::auth::Player;
    use crate::pvp::{RatingOutcome, SessionIdentity};
    use crate::storage::StorageCommand;

    type TestResult<T = ()> = Result<T, Box<dyn std::error::Error>>;

    fn queue_player(
        hub: &PvpHub,
        registry: &SessionRegistry,
        seed: u8,
    ) -> TestResult<mpsc::Receiver<Bytes>> {
        let session_id = hub.allocate_session_id()?;
        hub.register_session(session_id)?;
        let (frames, received) = mpsc::channel(4);
        registry.insert(session_id, frames, Arc::new(Notify::new()));
        let player = Player {
            key_id: KeyId([seed; 16]),
            public_key: [seed; 32],
            alg: SignatureAlgorithm::Ed25519,
            nickname: Nickname::from_str_checked("Player")?,
        };
        let identity = SessionIdentity { session_id, player };
        let monster = TeamMonster {
            species_id: 1,
            level: 20,
            max_hp: 200,
            max_mp: 30,
            attack: 50,
            defense: 50,
            agility: 50,
            wisdom: 50,
            resistances: [1; 20],
            evasion_tier: 0,
            crit_denom: 32,
        };
        let join = ClientMessage::QueueJoin(QueueJoin {
            league: League::Vanilla,
            team: BattleTeamSnapshot::new(&[monster])?,
        });
        assert!(!hub.handle_client_message(identity, &join).is_empty());
        Ok(received)
    }

    #[tokio::test]
    async fn the_deadline_task_settles_expired_results_before_it_ends() -> TestResult {
        let (storage, mut commands) = StorageHandle::unserved(4);
        let rules = Arc::new(LoadedRules::synthetic()?);
        let hub = PvpHub::new(rules, storage, 8, 8, 4, Duration::ZERO);
        let registry = SessionRegistry::new();
        let mut player = queue_player(&hub, &registry, 1)?;
        let _opponent = queue_player(&hub, &registry, 2)?;
        let (stop, stopped) = watch::channel(false);
        let task = spawn_turn_deadlines(hub, registry, stopped);
        let Some(StorageCommand::RecordMatch { reply, .. }) = commands.recv().await else {
            return Err("expected a ranked result".into());
        };
        stop.send(true)?;
        sleep(Duration::from_millis(20)).await;
        assert!(!task.is_finished());
        let outcome = RatingOutcome {
            p0_new: 1_007,
            p1_new: 993,
            p0_delta: 7,
            p1_delta: -7,
        };
        reply.send(outcome).map_err(|_| "result abandoned")?;
        timeout(Duration::from_secs(5), task).await??;
        let ServerMessage::MatchEnded(end) = decode_server_frame(&player.try_recv()?)? else {
            return Err("expected MatchEnded".into());
        };
        assert_eq!((end.rating_delta_p0, end.rating_delta_p1), (7, -7));
        Ok(())
    }

    #[tokio::test]
    async fn a_result_that_storage_never_confirms_does_not_hold_the_stop() -> TestResult {
        let (storage, _commands) = StorageHandle::unserved(4);
        let rules = Arc::new(LoadedRules::synthetic()?);
        let hub = PvpHub::new(rules, storage, 8, 8, 4, Duration::ZERO);
        let registry = SessionRegistry::new();
        let _player = queue_player(&hub, &registry, 1)?;
        let _opponent = queue_player(&hub, &registry, 2)?;
        let unconfirmed = hub.expire_timed_out_turns(Instant::now());
        assert!(unconfirmed[0].awaits_rating());
        let closed = close_matches(&hub, &registry, Duration::from_millis(20));
        timeout(Duration::from_secs(5), closed).await?;
        let told = hub.results_told();
        drop(unconfirmed);
        timeout(Duration::from_secs(5), told).await?;
        Ok(())
    }
}
