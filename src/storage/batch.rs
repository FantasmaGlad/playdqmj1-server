use rusqlite::{Connection, ErrorCode, Savepoint, TransactionBehavior};

use crate::error::ServerError;
use crate::storage::players::record_login;
use crate::storage::results::record_match;
use crate::storage::seeds::{SeedDates, record_seed, release_seeds};
use crate::storage::{Health, StorageCommand};

pub(super) fn apply_batch(
    conn: &mut Connection,
    batch: &mut [StorageCommand],
    health: &Health,
    dates: SeedDates,
    last_try: bool,
) -> Result<bool, ServerError> {
    let mut tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let mut refresh = false;
    for command in batch {
        let mut sp = tx.savepoint()?;
        match apply(&sp, command, dates) {
            Ok(changed) => {
                sp.commit()?;
                refresh |= changed;
            }
            Err(err) if !last_try && is_transient(&err) => return Err(err),
            Err(err) => {
                health.fail();
                let matches = command.matches();
                tracing::error!(error = %err, ?matches, "isolated sqlite command failed");
                sp.rollback()?;
            }
        }
    }
    tx.commit()?;
    Ok(refresh)
}

fn apply(
    sp: &Savepoint<'_>,
    command: &mut StorageCommand,
    dates: SeedDates,
) -> Result<bool, ServerError> {
    match command {
        StorageCommand::UpsertPlayer {
            player, ratings, ..
        } => {
            *ratings = None;
            record_login(sp, player).map(|login| {
                *ratings = Some(login.ratings);
                login.renamed
            })
        }
        StorageCommand::RecordMatch {
            record, confirmed, ..
        } => {
            *confirmed = None;
            record_match(sp, record, dates.public_from_s).map(|recorded| {
                *confirmed = Some(recorded);
                true
            })
        }
        StorageCommand::RecordSeed {
            match_id,
            seed,
            withheld,
        } => record_seed(sp, *match_id, *seed, dates.public_from_s, *withheld).map(|()| false),
        StorageCommand::ReleaseSeeds(matches) => {
            release_seeds(sp, matches, dates.now_s).map(|()| false)
        }
        StorageCommand::Flush(_) | StorageCommand::Shutdown(_) => Ok(false),
    }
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

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use tokio::sync::oneshot;

    use super::*;
    use crate::storage::MatchRecord;
    use crate::storage::retention::Retention;
    use crate::storage::schema::configure_and_migrate;

    const DATES: SeedDates = SeedDates {
        now_s: 0,
        public_from_s: 0,
    };

    fn result(retention: &Arc<Retention>, match_id: u64) -> Result<StorageCommand, ServerError> {
        let record = MatchRecord::sample(match_id, 10);
        let [p0, p1] = &record.players;
        Ok(StorageCommand::RecordMatch {
            _hold: retention.hold([p0.key_id, p1.key_id])?,
            record: Box::new(record),
            reply: oneshot::channel().0,
            confirmed: None,
        })
    }

    #[test]
    fn a_retry_forgets_what_the_refused_attempt_recorded() -> Result<(), ServerError> {
        let mut conn = Connection::open_in_memory()?;
        configure_and_migrate(&conn, 256)?;
        conn.execute_batch(
            "CREATE TABLE padding (bytes BLOB);
             CREATE TRIGGER fill AFTER INSERT ON matches WHEN NEW.match_id = 2
             BEGIN INSERT INTO padding VALUES (zeroblob(4 * 1024 * 1024)); END;",
        )?;
        let retention = Arc::new(Retention::default());
        let health = Health::default();
        let mut batch = [result(&retention, 1)?, result(&retention, 2)?];
        assert!(apply_batch(&mut conn, &mut batch, &health, DATES, false).is_err());
        assert_eq!(health.error_count(), 0);
        conn.execute_batch(
            "DROP TRIGGER fill;
             CREATE TRIGGER refuse BEFORE INSERT ON matches WHEN NEW.match_id = 1
             BEGIN SELECT RAISE(ABORT, 'refused'); END;",
        )?;
        assert!(apply_batch(&mut conn, &mut batch, &health, DATES, false)?);
        assert_eq!(health.error_count(), 1);
        let confirmed = batch.map(|command| {
            matches!(
                command,
                StorageCommand::RecordMatch {
                    confirmed: Some(_),
                    ..
                }
            )
        });
        assert_eq!(confirmed, [false, true]);
        Ok(())
    }
}
