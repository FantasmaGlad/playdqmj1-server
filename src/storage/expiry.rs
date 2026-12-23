use std::time::{Duration, Instant};

use playdqmj1_core::proto::KEY_ID_LEN;
use rusqlite::{Connection, Transaction, TransactionBehavior, params};

use crate::error::ServerError;
use crate::storage::prune::{Removal, ScanPosition, Scope, remove_absent};
use crate::storage::retention::Retention;
use crate::storage::snapshots::LeagueTotals;

const RUN_INTERVAL: Duration = Duration::from_hours(24);
const RETRY_PAUSE: Duration = Duration::from_secs(60);
const BATCH_SIZE: u16 = 64;
const MATCHES_READ: u16 = 1_024;
const ERASED_PLAYER: [u8; KEY_ID_LEN] = [0; KEY_ID_LEN];

#[derive(Debug, Clone, Copy)]
enum Stage {
    Players(ScanPosition),
    Matches { after: i64 },
    Journal,
}

#[derive(Debug)]
pub(super) struct Expiry {
    max_absence: Duration,
    due: Instant,
    stage: Stage,
    erased: u64,
}

impl Expiry {
    pub fn new(max_absence: Duration, now: Instant) -> Self {
        Self {
            max_absence,
            due: now,
            stage: Stage::Players(ScanPosition::default()),
            erased: 0,
        }
    }

    pub const fn due(&self) -> Instant {
        self.due
    }

    pub const fn postpone(&mut self, until: Instant) {
        self.due = until;
    }

    pub fn retry_later(&mut self, now: Instant) {
        self.due = now + RETRY_PAUSE;
    }

    pub fn advance(
        &mut self,
        conn: &mut Connection,
        retention: &Retention,
        totals: &mut LeagueTotals,
        now: Instant,
    ) -> Result<bool, ServerError> {
        match self.stage {
            Stage::Players(from) => return self.erase_players(conn, retention, totals, from),
            Stage::Matches { after } => {
                let last = forget_erased_players(conn, after)?;
                self.stage = last.map_or(Stage::Journal, |after| Stage::Matches { after });
            }
            Stage::Journal if empty_journal(conn)? => {
                *self = Self::new(self.max_absence, now + RUN_INTERVAL);
            }
            Stage::Journal => {
                tracing::info!("journal still read, erased players remain in it");
                self.retry_later(now);
            }
        }
        Ok(false)
    }

    fn erase_players(
        &mut self,
        conn: &mut Connection,
        retention: &Retention,
        totals: &mut LeagueTotals,
        from: ScanPosition,
    ) -> Result<bool, ServerError> {
        let scope = Scope {
            absent_for: self.max_absence,
            ranked: true,
            scanned: BATCH_SIZE,
            removed: BATCH_SIZE,
        };
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let mut removal = Removal::default();
        let next = remove_absent(&tx, retention, from, scope, &mut removal)?;
        tx.commit()?;
        removal.leave(totals);
        self.erased += u64::from(removal.players);
        if let Some(position) = next {
            self.stage = Stage::Players(position);
            return Ok(false);
        }
        let players = self.erased;
        if players > 0 {
            tracing::info!(players, "absent players erased");
        }
        self.stage = Stage::Matches { after: i64::MIN };
        Ok(players > 0)
    }
}

fn forget_erased_players(conn: &mut Connection, after: i64) -> Result<Option<i64>, ServerError> {
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let last = last_match_read(&tx, after)?;
    if let Some(last) = last {
        for side in ["p0_key_id", "p1_key_id"] {
            tx.prepare_cached(&format!(
                "UPDATE matches SET {side} = ?1
                 WHERE match_id > ?2 AND match_id <= ?3 AND {side} <> ?1
                   AND NOT EXISTS (SELECT 1 FROM players WHERE key_id = {side})"
            ))?
            .execute(params![ERASED_PLAYER, after, last])?;
        }
    }
    tx.commit()?;
    Ok(last)
}

fn last_match_read(tx: &Transaction<'_>, after: i64) -> Result<Option<i64>, ServerError> {
    let mut next = tx.prepare_cached(
        "SELECT MAX(match_id) FROM (
            SELECT match_id FROM matches WHERE match_id > ?1 ORDER BY match_id LIMIT ?2
        )",
    )?;
    Ok(next.query_row(params![after, MATCHES_READ], |row| row.get(0))?)
}

fn empty_journal(conn: &Connection) -> Result<bool, ServerError> {
    let busy: bool = conn.query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |row| row.get(0))?;
    Ok(!busy)
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use super::*;
    use crate::net::limits::ConnectionLimiter;
    use crate::storage::schema::configure_and_migrate;

    const YEAR: Duration = Duration::from_hours(365 * 24);
    const ABSENT: u32 = 1_000;

    #[test]
    fn absent_players_are_erased_a_few_at_a_time_once_a_day() -> Result<(), ServerError> {
        let mut conn = Connection::open_in_memory()?;
        configure_and_migrate(&conn, 4_096)?;
        conn.execute(
            "WITH RECURSIVE seed(n) AS (SELECT 1 UNION ALL SELECT n + 1 FROM seed WHERE n < ?1 + 2)
             INSERT INTO players
             SELECT CAST(printf('%016d', n) AS BLOB), n, 1, 'P', 1,
                    unixepoch() - CASE WHEN n <= ?1 THEN ?2 ELSE ?2 - 3600 END FROM seed",
            [ABSENT, 365 * 86_400 + 60],
        )?;
        conn.execute_batch(
            "INSERT INTO league_ratings (league, key_id, rating, wins, losses, draws, updated_at_s, public_id)
             SELECT league, key_id, 1000, 1, 0, 0, 1, randomblob(16)
             FROM players, (SELECT 1 AS league UNION SELECT 2) WHERE rowid % 2 = 0;",
        )?;
        let retention = Arc::new(Retention::default());
        retention.track(ConnectionLimiter::new(1, 1, 1));
        let count = |conn: &Connection, table: &str| -> Result<u32, ServerError> {
            let query = format!("SELECT COUNT(*) FROM {table}");
            Ok(conn.query_row(&query, [], |row| row.get(0))?)
        };
        let start = Instant::now();
        let mut expiry = Expiry::new(YEAR, start);
        let mut totals = LeagueTotals::load(&conn)?;
        for step in 1..=ABSENT.div_ceil(BATCH_SIZE.into()) {
            assert_eq!(expiry.due(), start);
            let left = ABSENT.saturating_sub(step * u32::from(BATCH_SIZE));
            let erased = expiry.advance(&mut conn, &retention, &mut totals, start)?;
            assert_eq!((erased, count(&conn, "players")?), (left == 0, left + 2));
            assert_eq!(totals, LeagueTotals::load(&conn)?);
        }
        while expiry.due() == start {
            assert!(!expiry.advance(&mut conn, &retention, &mut totals, start)?);
        }
        assert_eq!(expiry.due(), start + RUN_INTERVAL);
        assert_eq!(count(&conn, "league_ratings")?, 2);
        assert!(!expiry.advance(&mut conn, &retention, &mut totals, start)?);
        Ok(())
    }

    #[test]
    fn a_journal_still_read_is_emptied_later() -> Result<(), ServerError> {
        let mut nonce = [0; 8];
        crate::auth::fill_random_bytes(&mut nonce)?;
        let name = format!("playdqmj1-journal-{:016x}", u64::from_le_bytes(nonce));
        let folder = std::env::temp_dir().join(name);
        std::fs::create_dir(&folder)?;
        let path = folder.join("state.sqlite3");
        let mut conn = Connection::open(&path)?;
        configure_and_migrate(&conn, 4_096)?;
        conn.busy_timeout(Duration::ZERO)?;
        let reader = Connection::open(&path)?;
        reader.execute_batch("BEGIN; SELECT COUNT(*) FROM players;")?;
        conn.execute_batch("INSERT INTO players VALUES (x'01', x'01', 1, 'P', 1, unixepoch());")?;
        let retention = Arc::new(Retention::default());
        retention.track(ConnectionLimiter::new(1, 1, 1));
        let journal = || std::fs::metadata(folder.join("state.sqlite3-wal")).map(|file| file.len());
        let start = Instant::now();
        let mut expiry = Expiry::new(YEAR, start);
        let mut totals = LeagueTotals::load(&conn)?;
        while expiry.due() == start {
            expiry.advance(&mut conn, &retention, &mut totals, start)?;
        }
        let later = start + RETRY_PAUSE;
        assert_eq!(expiry.due(), later);
        assert!(journal()? > 0);
        reader.execute_batch("COMMIT")?;
        expiry.advance(&mut conn, &retention, &mut totals, later)?;
        assert_eq!(expiry.due(), later + RUN_INTERVAL);
        assert_eq!(journal()?, 0);
        drop((conn, reader));
        std::fs::remove_dir_all(&folder)?;
        Ok(())
    }
}
