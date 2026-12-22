use rusqlite::{Connection, ErrorCode, Savepoint, TransactionBehavior, params};

use crate::error::ServerError;
use crate::storage::results::{record_match, sql_integer};
use crate::storage::{Health, PlayerUpsert, StorageCommand};

const PRUNE_BATCH_SIZE: i64 = 256;
const VACUUM_STEP_PAGES: i64 = 64;
const UNRANKED_PLAYER_GRACE_SECS: u64 = 3_600;

pub(super) fn apply_batch(
    conn: &mut Connection,
    batch: &mut [StorageCommand],
    max_page_count: u32,
    health: &Health,
    last_try: bool,
) -> Result<bool, ServerError> {
    prune_if_near_cap(conn, max_page_count)?;
    let mut tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let mut refresh = false;
    for command in batch {
        let mut sp = tx.savepoint()?;
        let outcome = match command {
            StorageCommand::UpsertPlayer(p) => upsert_player(&sp, p),
            StorageCommand::RecordMatch {
                record, confirmed, ..
            } => {
                *confirmed = None;
                record_match(&sp, record).map(|recorded| {
                    *confirmed = Some(recorded);
                    true
                })
            }
            StorageCommand::Flush(_) | StorageCommand::Shutdown(_) => Ok(false),
        };
        match outcome {
            Ok(changed) => {
                sp.commit()?;
                refresh |= changed;
            }
            Err(err) if !last_try && is_transient(&err) => return Err(err),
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

fn is_transient(err: &ServerError) -> bool {
    let ServerError::Db(err) = err else {
        return false;
    };
    matches!(
        err.sqlite_error_code(),
        Some(
            ErrorCode::DatabaseBusy
                | ErrorCode::DatabaseLocked
                | ErrorCode::DiskFull
                | ErrorCode::OutOfMemory
                | ErrorCode::SystemIoFailure
        )
    )
}

pub(super) fn prune_if_near_cap(conn: &Connection, max_page_count: u32) -> Result<(), ServerError> {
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
