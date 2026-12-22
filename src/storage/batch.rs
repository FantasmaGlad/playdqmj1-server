use rusqlite::{Connection, ErrorCode, Savepoint, TransactionBehavior, params};

use crate::error::ServerError;
use crate::storage::results::{record_match, sql_integer};
use crate::storage::{Health, PlayerUpsert, StorageCommand};

pub(super) fn apply_batch(
    conn: &mut Connection,
    batch: &mut [StorageCommand],
    health: &Health,
    last_try: bool,
) -> Result<bool, ServerError> {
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

fn upsert_player(sp: &Savepoint<'_>, p: &PlayerUpsert) -> Result<bool, ServerError> {
    let ts = sql_integer(p.seen_at_s)?;
    let id = p.key_id.as_bytes().as_slice();
    let ranked_under_another_name = sp
        .prepare_cached(
            "SELECT EXISTS(
                 SELECT 1 FROM players p JOIN league_ratings r ON r.key_id = p.key_id
                 WHERE p.key_id = ?1 AND p.nickname <> ?2
             )",
        )?
        .query_row(params![id, p.nickname], |row| row.get(0))?;
    sp.prepare_cached(
        "INSERT INTO players (key_id, public_key, alg, nickname, first_seen_s, last_seen_s)
         VALUES (?1, ?2, ?3, ?4, ?5, ?5)
         ON CONFLICT(key_id) DO UPDATE SET
             nickname = excluded.nickname,
             last_seen_s = excluded.last_seen_s",
    )?
    .execute(params![
        id,
        p.public_key.as_slice(),
        i64::from(p.alg.as_u8()),
        p.nickname,
        ts
    ])?;
    Ok(ranked_under_another_name)
}
