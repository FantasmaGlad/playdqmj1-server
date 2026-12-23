#[cfg(test)]
mod clocks;

use std::time::{Duration, Instant};

use playdqmj1_core::proto::KEY_ID_LEN;
use rusqlite::{Connection, Transaction, TransactionBehavior, params};

use crate::error::ServerError;
use crate::storage::days::{self, DAY, DAY_SECS, TOLERANCE_SECS, Window, last_credible};
use crate::storage::prune::{Removal, ScanPosition, Scope, remove_absent};
use crate::storage::retention::Retention;
use crate::storage::snapshots::LeagueTotals;

const REFUSAL_PAUSE: Duration = Duration::from_hours(1);
const JOURNAL_PAUSE: Duration = Duration::from_mins(1);
const BATCH_SIZE: u16 = 64;
const MATCHES_READ: u16 = 1_024;
const ERASED_PLAYER: [u8; KEY_ID_LEN] = [0; KEY_ID_LEN];

#[derive(Debug, Clone, Copy)]
enum Stage {
    Day,
    Absent { from: ScanPosition, window: Window },
    Future { from: ScanPosition },
    Matches { after: i64 },
    Journal,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Step {
    Kept,
    Erased,
    Refused,
}

#[derive(Debug)]
pub(super) struct Expiry {
    max_absence: Duration,
    retry: Duration,
    due: Instant,
    next_day: Instant,
    doubted_since: Option<Instant>,
    stage: Stage,
    erased: u64,
}

impl Expiry {
    pub const fn new(max_absence: Duration, retry: Duration, now: Instant) -> Self {
        Self {
            max_absence,
            retry,
            due: now,
            next_day: now,
            doubted_since: None,
            stage: Stage::Day,
            erased: 0,
        }
    }

    pub const fn due(&self) -> Instant {
        self.due
    }

    pub fn retry_later(&mut self, now: Instant) {
        self.due = now + self.retry;
    }

    pub fn advance(
        &mut self,
        conn: &mut Connection,
        retention: &Retention,
        totals: &mut LeagueTotals,
        (now, date): (Instant, i64),
    ) -> Result<Step, ServerError> {
        match self.stage {
            Stage::Day => return self.open_day(conn, now, date),
            Stage::Absent { from, window } => {
                let next = self.erase(conn, retention, totals, from, window.earliest)?;
                let Some(from) = next else {
                    let from = ScanPosition::after(last_credible(window.latest));
                    return Ok(self.finish(Stage::Future { from }));
                };
                self.stage = Stage::Absent { from, window };
            }
            Stage::Future { from } => {
                let next = self.erase(conn, retention, totals, from, i64::MAX)?;
                let Some(from) = next else {
                    return Ok(self.finish(Stage::Matches { after: i64::MIN }));
                };
                self.stage = Stage::Future { from };
            }
            Stage::Matches { after } => {
                let last = forget_erased_players(conn, after)?;
                self.stage = last.map_or(Stage::Journal, |after| Stage::Matches { after });
            }
            Stage::Journal if empty_journal(conn)? => {
                self.stage = Stage::Day;
                self.due = self.next_day;
            }
            Stage::Journal => {
                tracing::info!("journal still read, erased players remain in it");
                self.due = now + JOURNAL_PAUSE;
            }
        }
        Ok(Step::Kept)
    }

    fn open_day(
        &mut self,
        conn: &Connection,
        now: Instant,
        date: i64,
    ) -> Result<Step, ServerError> {
        let latest = days::latest(conn)?;
        let gap = latest.map_or(DAY_SECS, |latest| date.saturating_sub(latest));
        if !(0..=TOLERANCE_SECS).contains(&gap) && !self.is_confirmed(now) {
            tracing::error!(
                date,
                latest,
                "clock too far from the last recorded day, no player erased"
            );
            self.due = now + REFUSAL_PAUSE;
            return Ok(Step::Refused);
        }
        let left = if (0..DAY_SECS).contains(&gap) {
            Duration::from_secs((DAY_SECS - gap).unsigned_abs())
        } else {
            days::record(conn, date)?;
            DAY
        };
        self.next_day = now + left;
        self.doubted_since = None;
        self.stage = days::window(conn, self.max_absence)?.map_or(
            Stage::Matches { after: i64::MIN },
            |window| Stage::Absent {
                from: ScanPosition::default(),
                window,
            },
        );
        Ok(Step::Kept)
    }

    fn is_confirmed(&mut self, now: Instant) -> bool {
        let since = *self.doubted_since.get_or_insert(now);
        now.duration_since(since) >= DAY
    }

    fn erase(
        &mut self,
        conn: &mut Connection,
        retention: &Retention,
        totals: &mut LeagueTotals,
        from: ScanPosition,
        seen_before: i64,
    ) -> Result<Option<ScanPosition>, ServerError> {
        let scope = Scope {
            seen_before,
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
        Ok(next)
    }

    fn finish(&mut self, next: Stage) -> Step {
        self.stage = next;
        let players = std::mem::take(&mut self.erased);
        if players == 0 {
            return Step::Kept;
        }
        tracing::info!(players, "absent players erased");
        Step::Erased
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
    const RETRY: Duration = Duration::from_secs(1);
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
        days::record_past(&conn, 365)?;
        let clock = (start, days::latest(&conn)?.unwrap_or_default());
        let mut expiry = Expiry::new(YEAR, RETRY, start);
        let mut totals = LeagueTotals::load(&conn)?;
        let mut advance = |conn: &mut Connection, totals: &mut LeagueTotals| {
            let step = expiry.advance(conn, &retention, totals, clock);
            step.map(|step| (step == Step::Erased, expiry.due()))
        };
        assert_eq!(advance(&mut conn, &mut totals)?, (false, start));
        for step in 1..=ABSENT.div_ceil(BATCH_SIZE.into()) {
            let left = ABSENT.saturating_sub(step * u32::from(BATCH_SIZE));
            let (erased, due) = advance(&mut conn, &mut totals)?;
            assert_eq!((erased, due), (left == 0, start));
            assert_eq!(count(&conn, "players")?, left + 2);
            assert_eq!(totals, LeagueTotals::load(&conn)?);
        }
        let next = loop {
            let (erased, due) = advance(&mut conn, &mut totals)?;
            assert!(!erased);
            if due > start {
                break due;
            }
        };
        assert_eq!(next, start + DAY);
        assert_eq!(count(&conn, "league_ratings")?, 2);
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
        let today = days::today();
        let mut expiry = Expiry::new(YEAR, RETRY, start);
        let mut totals = LeagueTotals::load(&conn)?;
        while expiry.due() == start {
            expiry.advance(&mut conn, &retention, &mut totals, (start, today))?;
        }
        let later = start + JOURNAL_PAUSE;
        assert_eq!(expiry.due(), later);
        assert!(journal()? > 0);
        reader.execute_batch("COMMIT")?;
        expiry.advance(&mut conn, &retention, &mut totals, (later, today))?;
        assert_eq!(expiry.due(), start + DAY);
        assert_eq!(journal()?, 0);
        drop((conn, reader));
        std::fs::remove_dir_all(&folder)?;
        Ok(())
    }
}
