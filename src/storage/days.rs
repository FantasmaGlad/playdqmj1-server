use std::time::Duration;

use rusqlite::{Connection, OptionalExtension};

use crate::error::ServerError;

pub(super) const DAY: Duration = Duration::from_hours(24);
pub(super) const DAY_SECS: i64 = 86_400;
pub(super) const TOLERANCE_SECS: i64 = 2 * DAY_SECS;

const LATEST: &str = "SELECT seen_at_s FROM recorded_days ORDER BY day DESC LIMIT 1";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Window {
    pub earliest: i64,
    pub latest: i64,
}

pub(super) const fn last_credible(date: i64) -> i64 {
    date.saturating_add(TOLERANCE_SECS)
}

pub(super) fn today() -> i64 {
    i64::try_from(crate::auth::unix_timestamp_secs()).unwrap_or(i64::MAX)
}

pub(super) fn latest(conn: &Connection) -> Result<Option<i64>, ServerError> {
    let mut stmt = conn.prepare_cached(LATEST)?;
    Ok(stmt.query_row([], |row| row.get(0)).optional()?)
}

pub(super) fn record(conn: &Connection, date: i64) -> Result<(), ServerError> {
    conn.prepare_cached("INSERT INTO recorded_days (seen_at_s) VALUES (?1)")?
        .execute([date])?;
    Ok(())
}

pub(super) fn window(conn: &Connection, elapsed: Duration) -> Result<Option<Window>, ServerError> {
    let whole_days = elapsed.as_secs().div_ceil(DAY.as_secs());
    let recorded = i64::try_from(whole_days)
        .unwrap_or(i64::MAX)
        .saturating_add(1);
    let mut stmt = conn.prepare_cached(
        "SELECT MIN(seen_at_s), MAX(seen_at_s) FROM (
            SELECT seen_at_s FROM recorded_days ORDER BY day DESC LIMIT ?1
        ) HAVING COUNT(*) = ?1",
    )?;
    let window = stmt.query_row([recorded], |row| {
        Ok(Window {
            earliest: row.get(0)?,
            latest: row.get(1)?,
        })
    });
    Ok(window.optional()?)
}

pub(super) fn latest_activity(conn: &Connection) -> Result<Option<i64>, ServerError> {
    let mut stmt = conn.prepare_cached(&format!(
        "SELECT MAX(seen_at_s) FROM (
            SELECT MAX(last_seen_s) AS seen_at_s FROM players UNION ALL SELECT ({LATEST})
        )"
    ))?;
    Ok(stmt.query_row([], |row| row.get(0))?)
}

#[cfg(test)]
pub(super) fn record_past(conn: &Connection, days: u32) -> Result<(), ServerError> {
    let today = today();
    (0..=i64::from(days))
        .rev()
        .try_for_each(|ago| record(conn, today - ago * DAY_SECS))
}
