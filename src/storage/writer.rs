use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use arc_swap::ArcSwap;
use playdqmj1_core::proto::{KEY_ID_LEN, KeyId, League};
use rusqlite::{Connection, Savepoint, TransactionBehavior, params};
use tokio::sync::{mpsc, oneshot, watch};

use crate::config::StorageLocation;
use crate::error::ServerError;
use crate::storage::Health;
use crate::storage::idle::Idle;
use crate::storage::results::{next_match_id, record_match, sql_integer};
use crate::storage::schema::configure_and_migrate;
use crate::storage::snapshots::{LeagueTotals, load_snapshots};
use crate::storage::{LeaderboardSnapshots, PlayerUpsert, Ratings, StorageCommand, StorageHandle};

const PRUNE_BATCH_SIZE: i64 = 256;
const VACUUM_STEP_PAGES: i64 = 64;
const UNRANKED_PLAYER_GRACE_SECS: u64 = 3_600;

pub fn spawn_writer(
    location: &StorageLocation,
    max_page_count: u32,
    timing: WriterTiming,
    queue_capacity: usize,
) -> Result<StorageHandle, ServerError> {
    let conn = open_connection(location)?;
    configure_and_migrate(&conn, max_page_count)?;
    let initial_next_match_id = next_match_id(&conn)?;
    let all_ratings = load_all_ratings(&conn)?;
    let totals = LeagueTotals::load(&conn)?;
    let mut seed = [0u8; 8];
    crate::auth::fill_random_bytes(&mut seed)?;
    let initial = load_snapshots(&conn, u64::from_le_bytes(seed), &totals)?;
    let (generation, generations) = watch::channel(initial.generation);
    let snapshots = Arc::new(ArcSwap::from_pointee(initial));
    let ratings = Arc::new(Mutex::new(all_ratings));
    let (tx, rx) = mpsc::channel(queue_capacity);
    let idle = Idle::new(timing.recovery)?;

    let health = Arc::new(Health::default());
    let publisher = Publisher {
        snapshots: Arc::clone(&snapshots),
        ratings: Arc::clone(&ratings),
        health: Arc::clone(&health),
        totals,
        generation,
    };
    let handle = thread::Builder::new()
        .name("playdqmj1-db-writer".to_string())
        .spawn(move || writer_loop(conn, rx, publisher, &idle, max_page_count, timing.batch))
        .map_err(ServerError::Io)?;
    Ok(StorageHandle {
        tx,
        health,
        snapshots,
        generations,
        ratings,
        initial_next_match_id,
        join_handle: Arc::new(Mutex::new(Some(handle))),
    })
}

fn open_connection(location: &StorageLocation) -> Result<Connection, ServerError> {
    match location {
        StorageLocation::File(path) => Ok(Connection::open(path)?),
        StorageLocation::InMemory => Ok(Connection::open_in_memory()?),
    }
}

fn load_all_ratings(conn: &Connection) -> Result<BTreeMap<(u8, KeyId), i32>, ServerError> {
    let mut stmt = conn.prepare("SELECT league, key_id, rating FROM league_ratings")?;
    let rows = stmt.query_map([], |row| {
        let league_raw: i64 = row.get(0)?;
        let raw_id: Vec<u8> = row.get(1)?;
        let rating: i32 = row.get(2)?;
        Ok((league_raw, raw_id, rating))
    })?;
    let mut map = BTreeMap::new();
    for item in rows {
        let (league_raw, raw_id, rating) = item?;
        let Ok(byte) = u8::try_from(league_raw) else {
            continue;
        };
        let Ok(league) = League::from_raw(byte) else {
            continue;
        };
        if raw_id.len() == KEY_ID_LEN {
            let mut arr = [0u8; KEY_ID_LEN];
            arr.copy_from_slice(&raw_id);
            map.insert((league.as_u8(), KeyId(arr)), rating);
        }
    }
    Ok(map)
}

#[derive(Debug, Clone, Copy)]
pub struct WriterTiming {
    pub batch: Duration,
    pub recovery: Duration,
}

fn writer_loop(
    mut conn: Connection,
    mut rx: mpsc::Receiver<StorageCommand>,
    mut publisher: Publisher,
    idle: &Idle,
    max_page_count: u32,
    batch_interval: Duration,
) {
    let mut pending = Vec::with_capacity(64);
    let mut flush_waiters: Vec<oneshot::Sender<()>> = Vec::new();
    let mut last_flush = Instant::now();

    loop {
        if pending.is_empty() {
            match idle.wait(&mut rx, || publisher.recover(&mut conn, max_page_count)) {
                Some(cmd) => {
                    if handle_incoming(cmd, &mut pending, &mut flush_waiters) {
                        commit_and_refresh(&mut conn, &mut pending, &mut publisher, max_page_count);
                        notify_waiters(&mut flush_waiters);
                        break;
                    }
                }
                None => break,
            }
        }
        let shutdown = drain_incoming(&mut rx, &mut pending, &mut flush_waiters);
        let should_commit = shutdown
            || !flush_waiters.is_empty()
            || pending.len() >= 64
            || last_flush.elapsed() >= batch_interval;
        if should_commit {
            commit_and_refresh(&mut conn, &mut pending, &mut publisher, max_page_count);
            notify_waiters(&mut flush_waiters);
            last_flush = Instant::now();
            if shutdown {
                break;
            }
        } else {
            thread::sleep(Duration::from_millis(5));
        }
    }
}

fn drain_incoming(
    rx: &mut mpsc::Receiver<StorageCommand>,
    pending: &mut Vec<StorageCommand>,
    waiters: &mut Vec<oneshot::Sender<()>>,
) -> bool {
    while let Ok(cmd) = rx.try_recv() {
        if handle_incoming(cmd, pending, waiters) {
            return true;
        }
        if pending.len() >= 128 {
            break;
        }
    }
    false
}

fn handle_incoming(
    cmd: StorageCommand,
    pending: &mut Vec<StorageCommand>,
    waiters: &mut Vec<oneshot::Sender<()>>,
) -> bool {
    match cmd {
        StorageCommand::Flush(reply) => {
            waiters.push(reply);
            false
        }
        StorageCommand::Shutdown(reply) => {
            waiters.push(reply);
            true
        }
        write_cmd => {
            pending.push(write_cmd);
            false
        }
    }
}

fn notify_waiters(waiters: &mut Vec<oneshot::Sender<()>>) {
    for reply in waiters.drain(..) {
        let _ = reply.send(());
    }
}

fn commit_and_refresh(
    conn: &mut Connection,
    pending: &mut Vec<StorageCommand>,
    publisher: &mut Publisher,
    max_page_count: u32,
) {
    if pending.is_empty() {
        return;
    }
    let before = publisher.health.error_count();
    let result = apply_batch(conn, pending, max_page_count, &publisher.health);
    let refresh = match result {
        Ok(refresh) => refresh,
        Err(err) => {
            publisher.health.fail();
            pending.clear();
            tracing::error!(error = %err, "sqlite batch commit failed");
            return;
        }
    };
    let retry = publisher.health.is_stale() && before == publisher.health.error_count();
    if (refresh || retry)
        && let Err(err) = publisher.publish(conn, pending, before)
    {
        publisher.health.fail();
        tracing::error!(error = %err, "failed to refresh leaderboard snapshots");
    }
    for entry in pending.drain(..) {
        if let StorageCommand::RecordMatch {
            reply,
            confirmed: Some(elo),
            ..
        } = entry
            && reply.send(elo).is_err()
        {
            tracing::debug!("rating receiver dropped");
        }
    }
}

struct Publisher {
    snapshots: Arc<ArcSwap<LeaderboardSnapshots>>,
    ratings: Ratings,
    health: Arc<Health>,
    totals: LeagueTotals,
    generation: watch::Sender<u64>,
}

impl Publisher {
    fn publish(
        &mut self,
        conn: &Connection,
        batch: &[StorageCommand],
        before: u64,
    ) -> Result<(), ServerError> {
        {
            let mut map = self.ratings.lock().map_err(|_| ServerError::LockPoisoned)?;
            for entry in batch {
                let StorageCommand::RecordMatch {
                    record,
                    confirmed: Some(elo),
                    ..
                } = entry
                else {
                    continue;
                };
                let lid = record.league.as_u8();
                let new_p0 = map.insert((lid, record.p0_key_id), elo.p0_new).is_none();
                let new_p1 = map.insert((lid, record.p1_key_id), elo.p1_new).is_none();
                self.totals
                    .record(record.league, u64::from(new_p0) + u64::from(new_p1));
            }
        }
        let generation = self.snapshots.load().generation.wrapping_add(1);
        let next = load_snapshots(conn, generation, &self.totals)?;
        self.snapshots.store(Arc::new(next));
        self.health.refreshed(before);
        self.generation.send_replace(generation);
        Ok(())
    }

    fn recover(&mut self, conn: &mut Connection, max_page_count: u32) {
        if !self.health.is_stale() {
            return;
        }
        let before = self.health.error_count();
        let checked = prune_if_near_cap(conn, max_page_count).and_then(|()| {
            conn.transaction_with_behavior(TransactionBehavior::Immediate)?
                .commit()?;
            self.publish(conn, &[], before)
        });
        match checked {
            Ok(()) => tracing::info!("sqlite storage recovered"),
            Err(err) => tracing::warn!(error = %err, "sqlite recovery check failed"),
        }
    }
}

fn apply_batch(
    conn: &mut Connection,
    batch: &mut [StorageCommand],
    max_page_count: u32,
    health: &Health,
) -> Result<bool, ServerError> {
    prune_if_near_cap(conn, max_page_count)?;
    let mut tx = conn.transaction()?;
    let mut refresh = false;
    for command in batch {
        let mut sp = tx.savepoint()?;
        let outcome = match command {
            StorageCommand::UpsertPlayer(p) => upsert_player(&sp, p),
            StorageCommand::RecordMatch {
                record, confirmed, ..
            } => record_match(&sp, record).map(|elo| {
                *confirmed = Some(elo);
                true
            }),
            StorageCommand::Flush(_) | StorageCommand::Shutdown(_) => Ok(false),
        };
        match outcome {
            Ok(changed) => {
                sp.commit()?;
                refresh |= changed;
            }
            Err(err) => {
                health.fail();
                tracing::error!(error = %err, "isolated sqlite command failed");
                sp.rollback()?;
            }
        }
    }
    tx.commit()?;
    Ok(refresh)
}

fn prune_if_near_cap(conn: &Connection, max_page_count: u32) -> Result<(), ServerError> {
    let page_count: u32 = conn.pragma_query_value(None, "page_count", |r| r.get(0))?;
    let freelist_count: u32 = conn.pragma_query_value(None, "freelist_count", |r| r.get(0))?;
    let active_pages = page_count.saturating_sub(freelist_count);
    let threshold = max_page_count.saturating_mul(85) / 100;
    if active_pages >= threshold {
        conn.execute(
            "DELETE FROM matches WHERE match_id IN (
                SELECT match_id FROM matches ORDER BY finished_at_s ASC LIMIT ?1
            )",
            params![PRUNE_BATCH_SIZE],
        )?;
        let cutoff = i64::try_from(
            crate::auth::unix_timestamp_secs().saturating_sub(UNRANKED_PLAYER_GRACE_SECS),
        )
        .unwrap_or(0);
        conn.execute(
            "DELETE FROM players WHERE key_id IN (
                SELECT p.key_id FROM players p
                LEFT JOIN league_ratings r ON r.key_id = p.key_id
                WHERE r.key_id IS NULL AND p.last_seen_s < ?1
                ORDER BY p.last_seen_s ASC LIMIT ?2
            )",
            params![cutoff, PRUNE_BATCH_SIZE],
        )?;
    }
    if freelist_count > u32::try_from(VACUUM_STEP_PAGES).unwrap_or(64) {
        conn.execute_batch(&format!("PRAGMA incremental_vacuum({VACUUM_STEP_PAGES});"))?;
    }
    Ok(())
}

fn upsert_player(sp: &Savepoint<'_>, p: &PlayerUpsert) -> Result<bool, ServerError> {
    let ts = sql_integer(p.seen_at_s)?;
    let id = p.key_id.as_bytes().as_slice();
    sp.execute(
        "INSERT INTO players (key_id, public_key, alg, nickname, first_seen_s, last_seen_s)
         VALUES (?1, ?2, ?3, ?4, ?5, ?5)
         ON CONFLICT(key_id) DO UPDATE SET
             nickname = excluded.nickname,
             last_seen_s = excluded.last_seen_s",
        params![
            id,
            p.public_key.as_slice(),
            i64::from(p.alg.as_u8()),
            p.nickname,
            ts
        ],
    )?;
    let ranked: i64 = sp.query_row(
        "SELECT EXISTS(SELECT 1 FROM league_ratings WHERE key_id = ?1)",
        params![id],
        |r| r.get(0),
    )?;
    Ok(ranked != 0)
}
