use std::fmt;
use std::time::{Duration, Instant};

use playdqmj1_core::proto::SEED_LEN;
use rusqlite::{Connection, OptionalExtension};
use tokio::sync::oneshot;

use crate::error::ServerError;
use crate::storage::days::DAY_SECS;

pub(super) const WAITING_QUERIES: usize = 64;
pub(super) const MAX_SEEDS: u32 = 1_000_000;
pub(super) const SEEDS_BETWEEN_COUNTS: usize = 4_096;
const AGED_AT_ONCE: u16 = 1_024;
const KEPT_ONCE_PUBLIC_SECS: i64 = 90 * DAY_SECS;
const UNDATED: i64 = i64::MAX;

#[derive(Clone, Copy, PartialEq, Eq)]
pub struct MatchSeed(pub [u8; SEED_LEN]);

impl fmt::Debug for MatchSeed {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("MatchSeed(..)")
    }
}

#[derive(Debug)]
pub(super) struct SeedQuery {
    pub match_id: u64,
    pub reply: oneshot::Sender<Option<MatchSeed>>,
}

#[derive(Debug, Clone, Copy, Default)]
pub(super) struct ServiceClock(Option<(Instant, i64)>);

impl ServiceClock {
    pub fn start(&mut self, now: Instant, date: i64) {
        self.0.get_or_insert((now, date));
    }

    pub fn date(&self, now: Instant) -> Option<i64> {
        self.0
            .map(|(start, date)| date.saturating_add(whole_secs(now.duration_since(start))))
    }

    pub fn a_day_after(&self, now: Instant) -> i64 {
        self.0.map_or(UNDATED, |(start, date)| {
            let elapsed = now.duration_since(start);
            let started = i64::from(elapsed.subsec_nanos() > 0);
            date.saturating_add(whole_secs(elapsed) + started + DAY_SECS)
        })
    }
}

fn whole_secs(elapsed: Duration) -> i64 {
    i64::try_from(elapsed.as_secs()).unwrap_or(i64::MAX - 2 * DAY_SECS)
}

pub(super) fn record_seed(
    conn: &Connection,
    match_id: i64,
    seed: MatchSeed,
    public_from_s: i64,
) -> Result<(), ServerError> {
    conn.prepare_cached(
        "INSERT INTO match_seeds (match_id, seed, public_from_s) VALUES (?1, ?2, ?3)",
    )?
    .execute((match_id, seed.0, public_from_s))?;
    Ok(())
}

pub(super) fn date_late_seeds(conn: &Connection, public_from_s: i64) -> Result<(), ServerError> {
    conn.execute(
        "UPDATE match_seeds SET public_from_s = ?1 WHERE public_from_s > ?1",
        [public_from_s],
    )?;
    Ok(())
}

pub(super) fn published_seed(
    conn: &Connection,
    match_id: u64,
    date: i64,
) -> Result<Option<MatchSeed>, ServerError> {
    let Ok(match_id) = i64::try_from(match_id) else {
        return Ok(None);
    };
    let mut stmt = conn.prepare_cached(
        "SELECT seed FROM match_seeds WHERE match_id = ?1 AND public_from_s <= ?2",
    )?;
    let seed = stmt.query_row([match_id, date], |row| Ok(MatchSeed(row.get(0)?)));
    Ok(seed.optional()?)
}

pub(super) fn forget_old_seeds(conn: &Connection, date: i64) -> Result<bool, ServerError> {
    let removed = conn
        .prepare_cached(
            "DELETE FROM match_seeds
             WHERE match_id IN (SELECT match_id FROM match_seeds ORDER BY match_id LIMIT ?1)
               AND public_from_s < ?2",
        )?
        .execute((AGED_AT_ONCE, date.saturating_sub(KEPT_ONCE_PUBLIC_SECS)))?;
    Ok(removed == usize::from(AGED_AT_ONCE))
}

pub(super) fn bound_seeds(
    conn: &Connection,
    kept: u32,
    date: Option<i64>,
) -> Result<(), ServerError> {
    let count: u32 = conn.query_row("SELECT COUNT(*) FROM match_seeds", [], |row| row.get(0))?;
    let excess = count.saturating_sub(kept);
    if excess == 0 {
        return Ok(());
    }
    let mut stmt = conn.prepare_cached(
        "DELETE FROM match_seeds
         WHERE match_id IN (SELECT match_id FROM match_seeds ORDER BY match_id LIMIT ?1)
         RETURNING public_from_s > ?2",
    )?;
    let mut lost = 0_usize;
    for secret in stmt.query_map((excess, date.unwrap_or(i64::MIN)), |row| {
        row.get::<_, bool>(0)
    })? {
        lost += usize::from(secret?);
    }
    if lost > 0 {
        tracing::error!(lost, kept, "seeds removed before their publication");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::storage::schema::configure_and_migrate;

    const DATE: i64 = 1_800_000_000;
    const SEED: MatchSeed = MatchSeed([0xA7; SEED_LEN]);

    fn database() -> Result<Connection, ServerError> {
        let conn = Connection::open_in_memory()?;
        configure_and_migrate(&conn, 4_096)?;
        Ok(conn)
    }

    fn after(start: Instant, millis: u64) -> Instant {
        start + Duration::from_millis(millis)
    }

    fn numbers(conn: &Connection) -> Result<Vec<i64>, ServerError> {
        Ok(conn
            .prepare("SELECT match_id FROM match_seeds ORDER BY match_id")?
            .query_map([], |row| row.get(0))?
            .collect::<Result<_, _>>()?)
    }

    #[test]
    fn a_seed_is_public_a_whole_day_after_its_match_and_not_before() -> Result<(), ServerError> {
        const DAY_MS: u64 = 86_400_000;
        for ended_ms in [0, 1, 999, 1_000, 5_500] {
            let conn = database()?;
            let start = Instant::now();
            let mut clock = ServiceClock::default();
            clock.start(start, DATE);
            let ended = after(start, ended_ms);
            record_seed(&conn, 1, SEED, clock.a_day_after(ended))?;
            let seen = |millis| -> Result<Option<MatchSeed>, ServerError> {
                let date = clock.date(after(ended, millis)).unwrap_or(i64::MIN);
                published_seed(&conn, 1, date)
            };
            for early in [0, DAY_MS - 1_000, DAY_MS - 1] {
                assert_eq!(seen(early)?, None, "{ended_ms} {early}");
            }
            assert_eq!(seen(DAY_MS)?.is_some(), ended_ms % 1_000 == 0);
            assert_eq!(seen(DAY_MS + 999)?, Some(SEED));
        }
        Ok(())
    }

    #[test]
    fn the_first_date_of_a_service_is_kept() {
        let start = Instant::now();
        let mut clock = ServiceClock::default();
        assert_eq!(clock.date(start), None);
        assert_eq!(clock.a_day_after(start), UNDATED);
        clock.start(start, DATE);
        clock.start(after(start, 5_000), DATE + 400 * DAY_SECS);
        assert_eq!(clock.date(after(start, 9_000)), Some(DATE + 9));
    }

    #[test]
    fn a_seed_dated_too_late_waits_a_day_from_the_next_credible_date() -> Result<(), ServerError> {
        let conn = database()?;
        let now = Instant::now();
        let mut clock = ServiceClock::default();
        for (match_id, public_from_s) in [
            (1, clock.a_day_after(now)),
            (2, DATE + 366 * DAY_SECS),
            (3, DATE - 1),
        ] {
            record_seed(&conn, match_id, SEED, public_from_s)?;
        }
        clock.start(now, DATE);
        date_late_seeds(&conn, clock.a_day_after(now))?;
        for (date, public) in [
            (DATE, [false, false, true]),
            (DATE + DAY_SECS - 1, [false, false, true]),
            (DATE + DAY_SECS, [true; 3]),
        ] {
            for (match_id, public) in (1..).zip(public) {
                let seed = published_seed(&conn, match_id, date)?;
                assert_eq!(seed.is_some(), public, "{match_id} {date}");
            }
        }
        Ok(())
    }

    #[test]
    fn a_seed_is_forgotten_ninety_days_after_its_publication() -> Result<(), ServerError> {
        let conn = database()?;
        let limit = DATE - 90 * DAY_SECS;
        for (match_id, public_from_s) in (1..).zip([limit - 1, limit, DATE, UNDATED]) {
            record_seed(&conn, match_id, SEED, public_from_s)?;
        }
        assert!(!forget_old_seeds(&conn, DATE)?);
        assert_eq!(numbers(&conn)?, [2, 3, 4]);
        Ok(())
    }

    #[test]
    fn the_oldest_seeds_leave_beyond_the_limit() -> Result<(), ServerError> {
        let conn = database()?;
        for match_id in 1..=5 {
            record_seed(&conn, match_id, SEED, DATE + match_id)?;
        }
        bound_seeds(&conn, 5, Some(DATE))?;
        assert_eq!(numbers(&conn)?.len(), 5);
        bound_seeds(&conn, 3, Some(DATE))?;
        assert_eq!(numbers(&conn)?, [3, 4, 5]);
        Ok(())
    }

    #[test]
    fn a_seed_is_never_described() {
        assert_eq!(format!("{SEED:?}"), "MatchSeed(..)");
    }
}
