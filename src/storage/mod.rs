mod batch;
mod days;
mod expiry;
mod inbox;
mod players;
mod prune;
mod publisher;
mod results;
mod retention;
pub mod schema;
mod seeds;
mod service;
mod snapshots;
pub mod writer;

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;

use arc_swap::ArcSwap;
use playdqmj1_core::proto::{KeyId, League, MatchEndReason, PUBLIC_KEY_LEN, SignatureAlgorithm};
use tokio::sync::{mpsc, oneshot, watch};

use crate::auth::Player;
use crate::config::StorageLocation;
use crate::error::ServerError;
use crate::metrics::{Counter, Histogram};
use crate::net::limits::ConnectionLimiter;
use crate::pvp::rating::RatingOutcome;
use results::RecordedMatch;
use retention::{Hold, Retention};
pub use seeds::MatchSeed;
use seeds::SeedQuery;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LeaderboardEntry {
    pub key_id: KeyId,
    pub nickname: String,
    pub public_id: [u8; 16],
    pub winning_species: Vec<u16>,
    pub rating: i32,
    pub wins: u32,
    pub losses: u32,
    pub draws: u32,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LeagueLeaderboard {
    pub entries: Vec<LeaderboardEntry>,
    pub ranked_players: u64,
    pub ranked_matches: u64,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LeaderboardSnapshots {
    pub generation: u64,
    pub updated_at_s: u64,
    pub vanilla: LeagueLeaderboard,
    pub untested: LeagueLeaderboard,
}

impl LeaderboardSnapshots {
    pub fn for_league(&self, league: League) -> &LeagueLeaderboard {
        match league {
            League::Vanilla => &self.vanilla,
            League::Untested => &self.untested,
        }
    }
}

#[derive(Debug, Clone)]
pub struct PlayerUpsert {
    pub key_id: KeyId,
    pub public_key: [u8; PUBLIC_KEY_LEN],
    pub alg: SignatureAlgorithm,
    pub nickname: String,
    pub seen_at_s: u64,
}

impl PlayerUpsert {
    pub fn new(player: &Player, seen_at_s: u64) -> Self {
        Self {
            key_id: player.key_id,
            public_key: player.public_key,
            alg: player.alg,
            nickname: player.nickname.as_str().to_owned(),
            seen_at_s,
        }
    }
}

#[derive(Debug, Clone)]
pub struct MatchRecord {
    pub match_id: u64,
    pub league: League,
    pub players: [PlayerUpsert; 2],
    pub winner_side: u8,
    pub end_reason: MatchEndReason,
    pub turns: u16,
    pub winning_species: [Option<u16>; 3],
    pub finished_at_s: u64,
    pub seed: MatchSeed,
}

pub type StoredRatings = [Option<i32>; 2];

#[derive(Debug)]
pub(crate) enum StorageCommand {
    UpsertPlayer {
        player: PlayerUpsert,
        reply: oneshot::Sender<StoredRatings>,
        ratings: Option<StoredRatings>,
    },
    RecordMatch {
        record: Box<MatchRecord>,
        reply: oneshot::Sender<RatingOutcome>,
        confirmed: Option<RecordedMatch>,
        _hold: Hold,
    },
    RecordSeed {
        match_id: u64,
        seed: MatchSeed,
        withheld: bool,
    },
    ReleaseSeeds(Vec<u64>),
    Flush(oneshot::Sender<()>),
    Shutdown(oneshot::Sender<()>),
}

impl StorageCommand {
    fn matches(&self) -> Vec<u64> {
        match self {
            Self::RecordMatch { record, .. } => vec![record.match_id],
            Self::RecordSeed { match_id, .. } => vec![*match_id],
            Self::ReleaseSeeds(matches) => matches.clone(),
            Self::UpsertPlayer { .. } | Self::Flush(_) | Self::Shutdown(_) => Vec::new(),
        }
    }
}

#[derive(Debug, Clone)]
pub struct StorageHandle {
    pub(crate) tx: mpsc::Sender<StorageCommand>,
    queries: mpsc::Sender<SeedQuery>,
    pub(crate) snapshots: Arc<ArcSwap<LeaderboardSnapshots>>,
    pub(crate) generations: watch::Receiver<u64>,
    health: Arc<Health>,
    retention: Arc<Retention>,
    pub(crate) initial_next_match_id: u64,
    pub(crate) join_handle: Arc<Mutex<Option<thread::JoinHandle<()>>>>,
}

impl StorageHandle {
    pub fn spawn(
        location: &StorageLocation,
        max_page_count: u32,
        timing: writer::WriterTiming,
        queue_capacity: usize,
    ) -> Result<Self, ServerError> {
        writer::spawn_writer(location, max_page_count, timing, queue_capacity)
    }

    pub const fn initial_next_match_id(&self) -> u64 {
        self.initial_next_match_id
    }

    pub fn protect_connected(&self, online: ConnectionLimiter) {
        self.retention.track(online);
    }

    pub fn try_upsert_player(
        &self,
        player: PlayerUpsert,
    ) -> Result<oneshot::Receiver<StoredRatings>, ServerError> {
        let (reply, ratings) = oneshot::channel();
        self.tx
            .try_send(StorageCommand::UpsertPlayer {
                player,
                reply,
                ratings: None,
            })
            .map_err(|e| self.health.send_error(&e))?;
        Ok(ratings)
    }

    pub fn try_record_match(
        &self,
        record: MatchRecord,
    ) -> Result<oneshot::Receiver<RatingOutcome>, ServerError> {
        let [p0, p1] = &record.players;
        let hold = self.retention.hold([p0.key_id, p1.key_id])?;
        let (tx, rx) = oneshot::channel();
        self.tx
            .try_send(StorageCommand::RecordMatch {
                record: Box::new(record),
                reply: tx,
                confirmed: None,
                _hold: hold,
            })
            .map_err(|e| self.health.send_error(&e))?;
        Ok(rx)
    }

    pub fn try_record_seed(
        &self,
        match_id: u64,
        seed: MatchSeed,
        withheld: bool,
    ) -> Result<(), ServerError> {
        let command = StorageCommand::RecordSeed {
            match_id,
            seed,
            withheld,
        };
        self.tx
            .try_send(command)
            .map_err(|e| self.health.send_error(&e))
    }

    pub fn try_release_seeds(&self, matches: Vec<u64>) -> Result<(), ServerError> {
        self.tx
            .try_send(StorageCommand::ReleaseSeeds(matches))
            .map_err(|e| self.health.send_error(&e))
    }

    pub async fn published_seed(&self, match_id: u64) -> Result<Option<MatchSeed>, ServerError> {
        let (reply, seed) = oneshot::channel();
        self.queries
            .try_send(SeedQuery { match_id, reply })
            .map_err(|err| match err {
                mpsc::error::TrySendError::Full(_) => ServerError::StorageQueueFull,
                mpsc::error::TrySendError::Closed(_) => ServerError::StorageClosed,
            })?;
        seed.await.map_err(|_| ServerError::StorageClosed)
    }

    pub async fn flush(&self) -> Result<(), ServerError> {
        let (tx, rx) = oneshot::channel();
        self.tx
            .send(StorageCommand::Flush(tx))
            .await
            .map_err(|_| ServerError::StorageClosed)?;
        rx.await.map_err(|_| ServerError::StorageClosed)
    }

    pub async fn shutdown(&self) -> Result<(), ServerError> {
        let (tx, rx) = oneshot::channel();
        self.tx
            .send(StorageCommand::Shutdown(tx))
            .await
            .map_err(|_| ServerError::StorageClosed)?;
        rx.await.map_err(|_| ServerError::StorageClosed)?;
        let maybe_handle = self
            .join_handle
            .lock()
            .map_err(|_| ServerError::LockPoisoned)?
            .take();
        if let Some(handle) = maybe_handle {
            let join_res = tokio::task::spawn_blocking(move || handle.join()).await;
            if join_res.is_err() {
                tracing::error!("storage writer join task aborted");
            }
        }
        Ok(())
    }

    pub fn is_stale(&self) -> bool {
        self.tx.is_closed() || self.health.is_stale()
    }

    pub fn queue_depth(&self) -> usize {
        self.tx.max_capacity() - self.tx.capacity()
    }

    pub fn error_count(&self) -> u64 {
        self.health.error_count()
    }

    pub(crate) fn refused_count(&self) -> u64 {
        self.health.refused.value()
    }

    pub(crate) fn postponements(&self) -> [(&'static str, u64); 2] {
        let postponed = &self.health.postponed;
        [
            ("clock", postponed.clock.value()),
            ("storage", postponed.storage.value()),
        ]
    }

    pub(crate) fn durations(&self) -> &Durations {
        &self.health.durations
    }

    pub fn snapshots(&self) -> Arc<LeaderboardSnapshots> {
        self.snapshots.load_full()
    }

    pub fn subscribe(&self) -> watch::Receiver<u64> {
        self.generations.clone()
    }
}

#[derive(Default, Debug)]
struct Health {
    errors: AtomicU64,
    recovered: AtomicU64,
    refused: Counter,
    postponed: Postponements,
    durations: Durations,
}

#[derive(Default, Debug)]
struct Postponements {
    clock: Counter,
    storage: Counter,
}

#[derive(Default, Debug)]
pub(crate) struct Durations {
    pub(crate) commit: Histogram,
    pub(crate) publish: Histogram,
}

impl Health {
    fn fail(&self) {
        self.errors.fetch_add(1, Ordering::AcqRel);
    }

    fn error_count(&self) -> u64 {
        self.errors.load(Ordering::Acquire)
    }

    fn is_stale(&self) -> bool {
        self.recovered.load(Ordering::Acquire) != self.error_count()
    }

    fn refreshed(&self, before: u64) {
        self.recovered.store(before, Ordering::Release);
    }

    fn send_error(&self, err: &mpsc::error::TrySendError<StorageCommand>) -> ServerError {
        self.fail();
        self.refused.increment();
        match err {
            mpsc::error::TrySendError::Full(_) => ServerError::StorageQueueFull,
            mpsc::error::TrySendError::Closed(_) => ServerError::StorageClosed,
        }
    }
}

#[cfg(test)]
impl MatchRecord {
    fn sample(match_id: u64, finished_at_s: u64) -> Self {
        Self {
            match_id,
            league: League::Vanilla,
            players: [1, 2].map(|seed| PlayerUpsert {
                key_id: KeyId([seed; 16]),
                public_key: [seed; PUBLIC_KEY_LEN],
                alg: SignatureAlgorithm::Ed25519,
                nickname: format!("P{seed}"),
                seen_at_s: 10,
            }),
            winner_side: 0,
            end_reason: MatchEndReason::Knockout,
            turns: 3,
            winning_species: [Some(1), None, None],
            finished_at_s,
            seed: MatchSeed([9; 32]),
        }
    }
}

#[cfg(test)]
impl StorageHandle {
    pub(crate) fn unserved(capacity: usize) -> (Self, mpsc::Receiver<StorageCommand>) {
        let (tx, commands) = mpsc::channel(capacity);
        let handle = Self {
            tx,
            queries: mpsc::channel(1).0,
            snapshots: Arc::default(),
            generations: watch::channel(0).1,
            health: Arc::default(),
            retention: Arc::default(),
            initial_next_match_id: 1,
            join_handle: Arc::default(),
        };
        (handle, commands)
    }

    pub(crate) fn silent() -> (Self, impl Sized) {
        let (queries, unread) = mpsc::channel(1);
        let (handle, commands) = Self::unserved(1);
        (Self { queries, ..handle }, (commands, unread))
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;

    fn spawn_saturable(recovery: Duration) -> Result<StorageHandle, ServerError> {
        let timing = writer::WriterTiming {
            batch: Duration::from_millis(10),
            recovery,
            retention: Duration::MAX,
        };
        StorageHandle::spawn(&StorageLocation::InMemory, 4096, timing, 1)
    }

    fn player() -> PlayerUpsert {
        let public_key = [1u8; PUBLIC_KEY_LEN];
        let alg = SignatureAlgorithm::Ed25519;
        PlayerUpsert {
            key_id: KeyId::derive(alg, &public_key),
            public_key,
            alg,
            nickname: "Test".into(),
            seen_at_s: 100,
        }
    }

    fn saturate(store: &StorageHandle) -> Result<mpsc::Permit<'_, StorageCommand>, ServerError> {
        let permit = store
            .tx
            .try_reserve()
            .map_err(|_| ServerError::StorageClosed)?;
        assert_eq!(store.queue_depth(), 1);
        assert!(matches!(
            store.try_upsert_player(player()),
            Err(ServerError::StorageQueueFull)
        ));
        assert_eq!(store.error_count(), 1);
        assert_eq!(store.refused_count(), 1);
        assert!(store.is_stale());
        Ok(permit)
    }

    #[tokio::test]
    async fn queue_saturation_marks_snapshots_stale_until_recovery() -> Result<(), ServerError> {
        let store = spawn_saturable(Duration::from_secs(3_600))?;
        let old = store.snapshots();
        drop(saturate(&store)?);
        assert_eq!(old, store.snapshots());
        store.try_upsert_player(player())?;
        store.flush().await?;
        assert_eq!(store.error_count(), 1);
        assert!(!store.is_stale());
        assert_ne!(old.generation, store.snapshots().generation);
        store.shutdown().await?;
        assert!(store.is_stale());
        Ok(())
    }

    #[tokio::test]
    async fn idle_writer_recovers_without_new_writes() -> Result<(), ServerError> {
        let store = spawn_saturable(Duration::from_millis(20))?;
        let mut generations = store.subscribe();
        let old = store.snapshots().generation;
        drop(saturate(&store)?);
        let published = tokio::time::timeout(Duration::from_secs(5), generations.changed()).await;
        assert!(published.is_ok_and(|changed| changed.is_ok()));
        assert!(!store.is_stale());
        assert_eq!(store.error_count(), 1);
        assert_ne!(old, store.snapshots().generation);
        store.shutdown().await
    }
}
