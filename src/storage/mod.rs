pub mod schema;
pub mod writer;

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

use arc_swap::ArcSwap;
use playdqmj1_core::proto::{KeyId, League, MatchEndReason, PUBLIC_KEY_LEN, SignatureAlgorithm};
use tokio::sync::{mpsc, oneshot};

use crate::config::StorageLocation;
use crate::error::ServerError;
use crate::pvp::rating::{INITIAL_RATING, RatingOutcome, compute_elo_update};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LeaderboardEntry {
    pub key_id: KeyId,
    pub nickname: String,
    pub rating: i32,
    pub wins: u32,
    pub losses: u32,
    pub draws: u32,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LeagueLeaderboard {
    pub entries: Vec<LeaderboardEntry>,
    pub etag: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LeaderboardSnapshots {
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

#[derive(Debug)]
pub struct PlayerUpsert {
    pub key_id: KeyId,
    pub public_key: [u8; PUBLIC_KEY_LEN],
    pub alg: SignatureAlgorithm,
    pub nickname: String,
    pub seen_at_s: u64,
}

#[derive(Debug)]
pub struct MatchRecord {
    pub match_id: u64,
    pub league: League,
    pub p0_key_id: KeyId,
    pub p1_key_id: KeyId,
    pub winner_side: u8,
    pub end_reason: MatchEndReason,
    pub turns: u16,
    pub p0_new_rating: i32,
    pub p1_new_rating: i32,
    pub p0_delta: i16,
    pub p1_delta: i16,
    pub finished_at_s: u64,
}

#[derive(Debug)]
pub enum StorageCommand {
    UpsertPlayer(PlayerUpsert),
    RecordMatch(MatchRecord),
    Flush(oneshot::Sender<()>),
    Shutdown(oneshot::Sender<()>),
}

#[derive(Debug, Clone)]
pub struct StorageHandle {
    pub(crate) tx: mpsc::Sender<StorageCommand>,
    pub(crate) snapshots: Arc<ArcSwap<LeaderboardSnapshots>>,
    pub(crate) ratings: Arc<Mutex<BTreeMap<(u8, KeyId), i32>>>,
    pub(crate) initial_next_match_id: u64,
    pub(crate) join_handle: Arc<Mutex<Option<thread::JoinHandle<()>>>>,
}

impl StorageHandle {
    pub fn spawn(
        location: &StorageLocation,
        max_page_count: u32,
        batch_interval: Duration,
        queue_capacity: usize,
    ) -> Result<Self, ServerError> {
        writer::spawn_writer(location, max_page_count, batch_interval, queue_capacity)
    }

    pub const fn initial_next_match_id(&self) -> u64 {
        self.initial_next_match_id
    }

    pub fn try_upsert_player(&self, record: PlayerUpsert) -> Result<(), ServerError> {
        self.tx
            .try_send(StorageCommand::UpsertPlayer(record))
            .map_err(|e| map_send_err(&e))
    }

    pub fn try_record_match(&self, record: MatchRecord) -> Result<(), ServerError> {
        self.tx
            .try_send(StorageCommand::RecordMatch(record))
            .map_err(|e| map_send_err(&e))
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

    pub fn snapshots(&self) -> Arc<LeaderboardSnapshots> {
        self.snapshots.load_full()
    }

    pub fn rating_for(&self, league: League, key_id: KeyId) -> i32 {
        self.ratings
            .lock()
            .ok()
            .and_then(|map| map.get(&(league.as_u8(), key_id)).copied())
            .unwrap_or(INITIAL_RATING)
    }

    pub fn compute_and_apply_elo(
        &self,
        league: League,
        p0: KeyId,
        p1: KeyId,
        winner_side: u8,
    ) -> Result<RatingOutcome, ServerError> {
        let mut map = self.ratings.lock().map_err(|_| ServerError::LockPoisoned)?;
        let lid = league.as_u8();
        let r0 = map.get(&(lid, p0)).copied().unwrap_or(INITIAL_RATING);
        let r1 = map.get(&(lid, p1)).copied().unwrap_or(INITIAL_RATING);
        let outcome = compute_elo_update(r0, r1, winner_side);
        map.insert((lid, p0), outcome.p0_new);
        map.insert((lid, p1), outcome.p1_new);
        Ok(outcome)
    }
}

fn map_send_err(err: &mpsc::error::TrySendError<StorageCommand>) -> ServerError {
    match err {
        mpsc::error::TrySendError::Full(_) => ServerError::StorageQueueFull,
        mpsc::error::TrySendError::Closed(_) => ServerError::StorageClosed,
    }
}
