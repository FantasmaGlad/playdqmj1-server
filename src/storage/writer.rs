use std::collections::BTreeMap;
use std::fmt::Write;
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use arc_swap::ArcSwap;
use playdqmj1_core::proto::{KEY_ID_LEN, KeyId, League, Sha256};
use rusqlite::{Connection, Savepoint, params};
use tokio::sync::{mpsc, oneshot};

use crate::config::StorageLocation;
use crate::error::ServerError;
use crate::storage::schema::configure_and_migrate;
use crate::storage::{
    LeaderboardEntry, LeaderboardSnapshots, LeagueLeaderboard, MatchRecord, PlayerUpsert,
    StorageCommand, StorageHandle,
};

const MAX_SNAPSHOT_ENTRIES: usize = 500;
const PRUNE_BATCH_SIZE: i64 = 256;
const VACUUM_STEP_PAGES: i64 = 64;
const UNRANKED_PLAYER_GRACE_SECS: u64 = 3_600;

pub fn spawn_writer(
    location: &StorageLocation,
    max_page_count: u32,
    batch_interval: Duration,
    queue_capacity: usize,
) -> Result<StorageHandle, ServerError> {
    let conn = open_connection(location)?;
    configure_and_migrate(&conn, max_page_count)?;
    let initial_next_match_id = load_next_match_id(&conn)?;
    let all_ratings = load_all_ratings(&conn)?;
    let initial = load_snapshots(&conn)?;
    let snapshots = Arc::new(ArcSwap::from_pointee(initial));
    let ratings = Arc::new(Mutex::new(all_ratings));
    let (tx, rx) = mpsc::channel(queue_capacity);

    let thread_snaps = Arc::clone(&snapshots);
    let handle = thread::Builder::new()
        .name("playdqmj1-db-writer".to_string())
        .spawn(move || writer_loop(conn, rx, &thread_snaps, max_page_count, batch_interval))
        .map_err(ServerError::Io)?;

    Ok(StorageHandle {
        tx,
        snapshots,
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

fn load_next_match_id(conn: &Connection) -> Result<u64, ServerError> {
    let max_id: i64 =
        conn.query_row("SELECT COALESCE(MAX(match_id), 0) FROM matches", [], |r| {
            r.get(0)
        })?;
    let next = u64::try_from(max_id).unwrap_or(0).saturating_add(1);
    Ok(next)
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

fn writer_loop(
    mut conn: Connection,
    mut rx: mpsc::Receiver<StorageCommand>,
    snapshots: &Arc<ArcSwap<LeaderboardSnapshots>>,
    max_page_count: u32,
    batch_interval: Duration,
) {
    let mut pending = Vec::with_capacity(64);
    let mut flush_waiters: Vec<oneshot::Sender<()>> = Vec::new();
    let mut last_flush = Instant::now();

    loop {
        if pending.is_empty() {
            match rx.blocking_recv() {
                Some(cmd) => {
                    if handle_incoming(cmd, &mut pending, &mut flush_waiters) {
                        commit_and_refresh(&mut conn, &mut pending, snapshots, max_page_count);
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
            commit_and_refresh(&mut conn, &mut pending, snapshots, max_page_count);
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
    snapshots: &Arc<ArcSwap<LeaderboardSnapshots>>,
    max_page_count: u32,
) {
    if pending.is_empty() {
        return;
    }
    let result = apply_batch(conn, pending, max_page_count);
    pending.clear();
    match result {
        Ok(true) => match load_snapshots(conn) {
            Ok(next) => snapshots.store(Arc::new(next)),
            Err(err) => tracing::error!(error = %err, "failed to refresh leaderboard snapshots"),
        },
        Ok(false) => {}
        Err(err) => {
            tracing::error!(error = %err, "sqlite batch commit failed");
        }
    }
}

fn apply_batch(
    conn: &mut Connection,
    batch: &[StorageCommand],
    max_page_count: u32,
) -> Result<bool, ServerError> {
    prune_if_near_cap(conn, max_page_count)?;
    let mut tx = conn.transaction()?;
    let mut refresh = false;
    for cmd in batch {
        let mut sp = tx.savepoint()?;
        let outcome = match cmd {
            StorageCommand::UpsertPlayer(p) => upsert_player(&sp, p),
            StorageCommand::RecordMatch(m) => record_match(&sp, m).map(|()| true),
            StorageCommand::Flush(_) | StorageCommand::Shutdown(_) => Ok(false),
        };
        match outcome {
            Ok(changed) => {
                sp.commit()?;
                refresh |= changed;
            }
            Err(err) => {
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
        let _ = conn.execute_batch(&format!("PRAGMA incremental_vacuum({VACUUM_STEP_PAGES});"));
    }
    Ok(())
}

fn upsert_player(sp: &Savepoint<'_>, p: &PlayerUpsert) -> Result<bool, ServerError> {
    let ts = i64::try_from(p.seen_at_s).unwrap_or(i64::MAX);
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

fn record_match(sp: &Savepoint<'_>, m: &MatchRecord) -> Result<(), ServerError> {
    let ts = i64::try_from(m.finished_at_s).unwrap_or(i64::MAX);
    let league = i64::from(m.league.as_u8());
    let match_id = i64::try_from(m.match_id).unwrap_or(i64::MAX);
    sp.execute(
        "INSERT INTO matches
         (match_id, league, p0_key_id, p1_key_id, winner_side, end_reason, turns, p0_delta, p1_delta, finished_at_s)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
        params![
            match_id,
            league,
            m.p0_key_id.as_bytes().as_slice(),
            m.p1_key_id.as_bytes().as_slice(),
            i64::from(m.winner_side),
            i64::from(m.end_reason.as_u8()),
            i64::from(m.turns),
            i64::from(m.p0_delta),
            i64::from(m.p1_delta),
            ts
        ],
    )?;
    let (d0, d1) = build_rating_updates(m, league, ts);
    upsert_rating(sp, &d0)?;
    upsert_rating(sp, &d1)
}

fn build_rating_updates(m: &MatchRecord, league: i64, ts: i64) -> (RatingUpdate, RatingUpdate) {
    let (w0, l0, d0, w1, l1, d1) = match m.winner_side {
        0 => (1, 0, 0, 0, 1, 0),
        1 => (0, 1, 0, 1, 0, 0),
        _ => (0, 0, 1, 0, 0, 1),
    };
    (
        RatingUpdate {
            league,
            key_id: m.p0_key_id,
            rating: m.p0_new_rating,
            win: w0,
            loss: l0,
            draw: d0,
            ts,
        },
        RatingUpdate {
            league,
            key_id: m.p1_key_id,
            rating: m.p1_new_rating,
            win: w1,
            loss: l1,
            draw: d1,
            ts,
        },
    )
}

struct RatingUpdate {
    league: i64,
    key_id: KeyId,
    rating: i32,
    win: i64,
    loss: i64,
    draw: i64,
    ts: i64,
}

fn upsert_rating(sp: &Savepoint<'_>, u: &RatingUpdate) -> Result<(), ServerError> {
    sp.execute(
        "INSERT INTO league_ratings (league, key_id, rating, wins, losses, draws, updated_at_s)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)
         ON CONFLICT(league, key_id) DO UPDATE SET
             rating = excluded.rating,
             wins = league_ratings.wins + excluded.wins,
             losses = league_ratings.losses + excluded.losses,
             draws = league_ratings.draws + excluded.draws,
             updated_at_s = excluded.updated_at_s",
        params![
            u.league,
            u.key_id.as_bytes().as_slice(),
            u.rating,
            u.win,
            u.loss,
            u.draw,
            u.ts
        ],
    )?;
    Ok(())
}

fn load_snapshots(conn: &Connection) -> Result<LeaderboardSnapshots, ServerError> {
    Ok(LeaderboardSnapshots {
        vanilla: load_league_board(conn, League::Vanilla)?,
        untested: load_league_board(conn, League::Untested)?,
    })
}

fn load_league_board(conn: &Connection, league: League) -> Result<LeagueLeaderboard, ServerError> {
    let mut stmt = conn.prepare(
        "SELECT r.key_id, p.nickname, r.rating, r.wins, r.losses, r.draws
         FROM league_ratings r
         JOIN players p ON p.key_id = r.key_id
         WHERE r.league = ?1
         ORDER BY r.rating DESC, r.wins DESC, r.key_id ASC
         LIMIT ?2",
    )?;
    let limit = i64::try_from(MAX_SNAPSHOT_ENTRIES).unwrap_or(500);
    let rows = stmt.query_map(params![i64::from(league.as_u8()), limit], |row| {
        let raw_id: Vec<u8> = row.get(0)?;
        let nickname: String = row.get(1)?;
        let rating: i32 = row.get(2)?;
        let wins: u32 = row.get(3)?;
        let losses: u32 = row.get(4)?;
        let draws: u32 = row.get(5)?;
        Ok((raw_id, nickname, rating, wins, losses, draws))
    })?;
    let mut entries = Vec::new();
    for item in rows {
        let (raw_id, nickname, rating, wins, losses, draws) = item?;
        if raw_id.len() == KEY_ID_LEN {
            let mut arr = [0u8; KEY_ID_LEN];
            arr.copy_from_slice(&raw_id);
            entries.push(LeaderboardEntry {
                key_id: KeyId(arr),
                nickname,
                rating,
                wins,
                losses,
                draws,
            });
        }
    }
    let etag = compute_etag(league, &entries);
    Ok(LeagueLeaderboard { entries, etag })
}

fn compute_etag(league: League, entries: &[LeaderboardEntry]) -> String {
    let mut h = Sha256::new();
    h.update(&[league.as_u8()]);
    for e in entries {
        h.update(e.key_id.as_bytes());
        h.update(&e.rating.to_le_bytes());
        h.update(&e.wins.to_le_bytes());
        h.update(&e.losses.to_le_bytes());
        h.update(&e.draws.to_le_bytes());
        h.update(e.nickname.as_bytes());
    }
    let digest = h.finalize();
    let mut out = String::with_capacity(34);
    out.push('"');
    for byte in &digest[..16] {
        let _ = write!(&mut out, "{byte:02x}");
    }
    out.push('"');
    out
}
