use rusqlite::{Connection, ErrorCode, TransactionBehavior};

use crate::error::ServerError;
use crate::storage::players::record_login;
use crate::storage::results::record_match;
use crate::storage::{Health, StorageCommand};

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
            StorageCommand::UpsertPlayer(p) => record_login(&sp, p),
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
