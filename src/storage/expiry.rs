use std::time::{Duration, Instant};

use rusqlite::{Connection, TransactionBehavior};

use crate::error::ServerError;
use crate::storage::prune::{Removal, ScanPosition, Scope, remove_absent};
use crate::storage::retention::Retention;
use crate::storage::snapshots::LeagueTotals;

const RUN_INTERVAL: Duration = Duration::from_hours(24);
const BATCH_SIZE: u16 = 64;

#[derive(Debug)]
pub(super) struct Expiry {
    max_absence: Duration,
    due: Instant,
    position: ScanPosition,
    erased: u64,
}

impl Expiry {
    pub fn new(max_absence: Duration, now: Instant) -> Self {
        Self {
            max_absence,
            due: now,
            position: ScanPosition::default(),
            erased: 0,
        }
    }

    pub const fn due(&self) -> Instant {
        self.due
    }

    pub const fn postpone(&mut self, until: Instant) {
        self.due = until;
    }

    pub fn erase_some(
        &mut self,
        conn: &mut Connection,
        retention: &Retention,
        totals: &mut LeagueTotals,
        now: Instant,
    ) -> Result<bool, ServerError> {
        let scope = Scope {
            absent_for: self.max_absence,
            ranked: true,
            scanned: BATCH_SIZE,
            removed: BATCH_SIZE,
        };
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let mut removal = Removal::default();
        let next = remove_absent(&tx, retention, self.position, scope, &mut removal)?;
        tx.commit()?;
        removal.leave(totals);
        self.erased += u64::from(removal.players);
        if let Some(position) = next {
            self.position = position;
            return Ok(false);
        }
        let players = self.erased;
        if players > 0 {
            tracing::info!(players, "absent players erased");
        }
        *self = Self::new(self.max_absence, now + RUN_INTERVAL);
        Ok(players > 0)
    }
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
            let erased = expiry.erase_some(&mut conn, &retention, &mut totals, start)?;
            assert_eq!((erased, count(&conn, "players")?), (left == 0, left + 2));
            assert_eq!(totals, LeagueTotals::load(&conn)?);
        }
        assert_eq!(expiry.due(), start + RUN_INTERVAL);
        assert_eq!(count(&conn, "league_ratings")?, 2);
        assert!(!expiry.erase_some(&mut conn, &retention, &mut totals, start)?);
        Ok(())
    }
}
