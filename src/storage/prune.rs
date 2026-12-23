use std::time::Duration;

use playdqmj1_core::proto::{KEY_ID_LEN, KeyId};
use rusqlite::{Connection, Transaction, TransactionBehavior, params};

use crate::error::ServerError;
use crate::storage::days;
use crate::storage::retention::Retention;
use crate::storage::snapshots::LeagueTotals;

const PRUNE_BATCH_SIZE: u16 = 256;
const URGENT_BATCH_SIZE: u16 = 1_024;
const URGENT_MATCHES: u16 = 4_096;
const URGENT_SCAN_SIZE: u16 = 4_096;
const LONG_ABSENCE: Duration = Duration::from_hours(90 * 24);
const VACUUM_STEP_PAGES: u32 = 64;
const OLDEST_MATCHES: &str = "SELECT COUNT(*), MAX(match_id) FROM (
    SELECT match_id FROM matches UNION SELECT match_id FROM match_seeds
    ORDER BY match_id LIMIT ?1
)";
const PASSING: &str = "p.last_seen_s - p.first_seen_s < 86400 AND";
const SHORT_ABSENCE_SECS: i64 = 3_600;
const ANY_DATE: i64 = i64::MAX;

#[derive(Debug, Clone, Copy, Default)]
pub(super) struct ScanPosition {
    last_seen_s: i64,
    rowid: i64,
}

impl ScanPosition {
    pub const fn after(last_seen_s: i64) -> Self {
        Self {
            last_seen_s,
            rowid: i64::MAX,
        }
    }
}

#[derive(Debug, Clone, Copy)]
pub(super) struct Scope {
    pub seen_before: i64,
    pub ranked: bool,
    pub scanned: u16,
    pub removed: u16,
}

struct Usage {
    pages: u32,
    free: u32,
}

impl Usage {
    fn measure(conn: &Connection) -> Result<Self, ServerError> {
        Ok(Self {
            pages: conn.pragma_query_value(None, "page_count", |r| r.get(0))?,
            free: conn.pragma_query_value(None, "freelist_count", |r| r.get(0))?,
        })
    }

    fn reaches(&self, percent: u64, max_page_count: u32) -> bool {
        let active = u64::from(self.pages.saturating_sub(self.free));
        active >= u64::from(max_page_count) * percent / 100
    }
}

pub(super) fn prune_if_near_cap(
    conn: &mut Connection,
    max_page_count: u32,
    retention: &Retention,
    position: &mut ScanPosition,
    totals: &mut LeagueTotals,
) -> Result<bool, ServerError> {
    let usage = Usage::measure(conn)?;
    let mut removal = Removal::default();
    if usage.reaches(85, max_page_count) {
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let limit = if usage.reaches(95, max_page_count) {
            URGENT_MATCHES
        } else {
            PRUNE_BATCH_SIZE
        };
        let matches_are_gone = delete_oldest_matches(&tx, limit)? < usize::from(limit);
        let reached = remove_absent(&tx, retention, *position, unranked(&tx)?, &mut removal)?;
        let lacks_room = || Usage::measure(&tx).map(|usage| usage.reaches(95, max_page_count));
        if matches_are_gone && lacks_room()? {
            remove_recent_unranked(&tx, retention, &mut removal)?;
            let long_absent = days::window(&tx, LONG_ABSENCE)?.map(|days| ("", days.earliest));
            let others = [(PASSING, ANY_DATE), ("", ANY_DATE)];
            for scope in long_absent.into_iter().chain(others) {
                if !lacks_room()? || remove_oldest(&tx, retention, scope, &mut removal)? {
                    break;
                }
            }
        }
        tx.commit()?;
        *position = reached.unwrap_or_default();
    }
    removal.leave(totals);
    if usage.free > VACUUM_STEP_PAGES {
        release_free_pages(conn)?;
    }
    Ok(!removal.standings.is_empty())
}

fn unranked(tx: &Transaction<'_>) -> Result<Scope, ServerError> {
    let known = days::latest_activity(tx)?.unwrap_or(i64::MIN);
    Ok(Scope {
        seen_before: known.min(days::today()).saturating_sub(SHORT_ABSENCE_SECS),
        ranked: false,
        scanned: 1_024,
        removed: PRUNE_BATCH_SIZE,
    })
}

fn release_free_pages(conn: &Connection) -> Result<(), ServerError> {
    let mut vacuum = conn.prepare(&format!("PRAGMA incremental_vacuum({VACUUM_STEP_PAGES})"))?;
    let mut pages = vacuum.query([])?;
    while pages.next()?.is_some() {}
    Ok(())
}

fn delete_oldest_matches(tx: &Transaction<'_>, limit: u16) -> Result<usize, ServerError> {
    let (count, last): (u16, Option<i64>) = tx.query_row(OLDEST_MATCHES, [limit], |row| {
        Ok((row.get(0)?, row.get(1)?))
    })?;
    for table in ["matches", "match_seeds"] {
        tx.execute(&format!("DELETE FROM {table} WHERE match_id <= ?1"), [last])?;
    }
    Ok(count.into())
}

struct Candidate {
    position: ScanPosition,
    key_id: Vec<u8>,
    ranked: bool,
}

pub(super) struct Standing {
    pub(super) league: u8,
    pub(super) wins: u32,
    pub(super) draws: u32,
}

#[derive(Default)]
pub(super) struct Removal {
    pub players: u16,
    standings: Vec<Standing>,
}

impl Candidate {
    fn is_absent(&self, retention: &Retention) -> bool {
        <[u8; KEY_ID_LEN]>::try_from(self.key_id.as_slice())
            .map_or(true, |key| !retention.keeps(KeyId(key)))
    }
}

impl Removal {
    pub fn leave(&self, totals: &mut LeagueTotals) {
        for standing in &self.standings {
            totals.forget(standing);
        }
    }

    const fn holds(&self, players: u16) -> bool {
        self.players >= players
    }

    fn remove(&mut self, tx: &Transaction<'_>, player: &Candidate) -> Result<(), ServerError> {
        let mut forget = tx.prepare_cached(
            "DELETE FROM league_ratings WHERE key_id = ?1 RETURNING league, wins, draws",
        )?;
        let forgotten = forget.query_map([&player.key_id], |row| {
            Ok(Standing {
                league: row.get(0)?,
                wins: row.get(1)?,
                draws: row.get(2)?,
            })
        })?;
        for standing in forgotten {
            self.standings.push(standing?);
        }
        tx.prepare_cached("DELETE FROM players WHERE rowid = ?1")?
            .execute([player.position.rowid])?;
        self.players += 1;
        Ok(())
    }
}

pub(super) fn remove_absent(
    tx: &Transaction<'_>,
    retention: &Retention,
    from: ScanPosition,
    scope: Scope,
    removal: &mut Removal,
) -> Result<Option<ScanPosition>, ServerError> {
    let scan = Scan {
        filter: "",
        order: "ASC",
        seen_before: scope.seen_before,
        limit: scope.scanned,
    };
    let candidates = scan.read(tx, from)?;
    for candidate in &candidates {
        if candidate.ranked && !scope.ranked || !candidate.is_absent(retention) {
            continue;
        }
        removal.remove(tx, candidate)?;
        if removal.holds(scope.removed) {
            return Ok(Some(candidate.position));
        }
    }
    let last = candidates.last().filter(|_| scan.is_cut(&candidates));
    Ok(last.map(|candidate| candidate.position))
}

fn remove_recent_unranked(
    tx: &Transaction<'_>,
    retention: &Retention,
    removal: &mut Removal,
) -> Result<(), ServerError> {
    let scan = Scan {
        filter: "",
        order: "DESC",
        seen_before: ANY_DATE,
        limit: URGENT_SCAN_SIZE,
    };
    for candidate in &scan.read(tx, ScanPosition::default())? {
        if removal.holds(URGENT_BATCH_SIZE) {
            break;
        }
        if !candidate.ranked && candidate.is_absent(retention) {
            removal.remove(tx, candidate)?;
        }
    }
    Ok(())
}

fn remove_oldest(
    tx: &Transaction<'_>,
    retention: &Retention,
    (filter, seen_before): (&'static str, i64),
    removal: &mut Removal,
) -> Result<bool, ServerError> {
    let scan = Scan {
        filter,
        order: "ASC",
        seen_before,
        limit: URGENT_SCAN_SIZE,
    };
    let mut from = ScanPosition::default();
    let mut found = false;
    loop {
        let candidates = scan.read(tx, from)?;
        for candidate in &candidates {
            if removal.holds(URGENT_BATCH_SIZE) {
                return Ok(true);
            }
            if candidate.is_absent(retention) {
                removal.remove(tx, candidate)?;
                found = true;
            }
        }
        match candidates.last() {
            Some(last) if scan.is_cut(&candidates) => from = last.position,
            _ => return Ok(found),
        }
    }
}

struct Scan {
    filter: &'static str,
    order: &'static str,
    seen_before: i64,
    limit: u16,
}

impl Scan {
    fn is_cut(&self, candidates: &[Candidate]) -> bool {
        candidates.len() == usize::from(self.limit)
    }

    fn query(&self) -> String {
        let Self { filter, order, .. } = self;
        format!(
            "SELECT p.last_seen_s, p.rowid, p.key_id,
                    EXISTS (SELECT 1 FROM league_ratings r WHERE r.key_id = p.key_id)
             FROM players p
             WHERE {filter} p.last_seen_s < ?1 AND (p.last_seen_s, p.rowid) > (?2, ?3)
             ORDER BY p.last_seen_s {order}, p.rowid {order}
             LIMIT ?4"
        )
    }

    fn read(
        &self,
        tx: &Transaction<'_>,
        from: ScanPosition,
    ) -> Result<Vec<Candidate>, ServerError> {
        let bounds = params![self.seen_before, from.last_seen_s, from.rowid, self.limit];
        Ok(tx
            .prepare_cached(&self.query())?
            .query_map(bounds, |row| {
                Ok(Candidate {
                    position: ScanPosition {
                        last_seen_s: row.get(0)?,
                        rowid: row.get(1)?,
                    },
                    key_id: row.get(2)?,
                    ranked: row.get(3)?,
                })
            })?
            .collect::<Result<_, _>>()?)
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use super::*;
    use crate::net::limits::ConnectionLimiter;
    use crate::storage::schema::configure_and_migrate;

    const RANKED: u32 = 5_000;
    const SETTLED_SECS: i64 = 86_400;

    fn database(max_page_count: u32) -> Result<Connection, ServerError> {
        let conn = Connection::open_in_memory()?;
        configure_and_migrate(&conn, max_page_count)?;
        Ok(conn)
    }

    fn count(conn: &Connection, query: &str) -> Result<u32, ServerError> {
        Ok(conn.query_row(query, [], |row| row.get(0))?)
    }

    #[test]
    fn a_vacuum_step_frees_all_its_pages() -> Result<(), ServerError> {
        let mut conn = database(4_096)?;
        conn.execute_batch(
            "CREATE TABLE padding (bytes BLOB);
             INSERT INTO padding VALUES (zeroblob(1024 * 1024));
             DELETE FROM padding;",
        )?;
        let free = "SELECT freelist_count FROM pragma_freelist_count";
        let before = count(&conn, free)?;
        assert!(before > 2 * VACUUM_STEP_PAGES);
        let mut position = ScanPosition::default();
        let mut totals = LeagueTotals::load(&conn)?;
        let retention = Retention::default();
        prune_if_near_cap(&mut conn, 4_096, &retention, &mut position, &mut totals)?;
        assert_eq!(count(&conn, free)?, before - VACUUM_STEP_PAGES);
        Ok(())
    }

    #[test]
    fn ranked_players_are_scanned_a_few_at_a_time() -> Result<(), ServerError> {
        let mut conn = database(4_096)?;
        conn.execute(
            "WITH RECURSIVE seed(n) AS (SELECT 1 UNION ALL SELECT n + 1 FROM seed WHERE n < ?1)
             INSERT INTO players
             SELECT CAST(printf('%016d', n) AS BLOB), n, 1, 'P', n - ?2, n FROM seed",
            params![RANKED + 1, SETTLED_SECS],
        )?;
        conn.execute(
            "INSERT INTO league_ratings (league, key_id, rating, wins, losses, draws, updated_at_s, public_id)
             SELECT 1, key_id, 1000, 1, 0, 0, 1, randomblob(16) FROM players WHERE last_seen_s <= ?1",
            [RANKED],
        )?;
        days::record_past(&conn, 0)?;
        let retention = Arc::new(Retention::default());
        retention.track(ConnectionLimiter::new(1, 1, 1));
        let players = "SELECT COUNT(*) FROM players";
        let mut position = ScanPosition::default();
        let mut totals = LeagueTotals::load(&conn)?;
        let cap = count(&conn, "SELECT page_count FROM pragma_page_count")? * 100 / 90;
        let mut calls = 0;
        while count(&conn, players)? > RANKED {
            prune_if_near_cap(&mut conn, cap, &retention, &mut position, &mut totals)?;
            calls += 1;
            assert!(calls <= 10, "the unranked player is never reached");
        }
        assert!(calls > 1, "the whole table was scanned in one call");
        assert_eq!(count(&conn, "SELECT COUNT(*) FROM league_ratings")?, RANKED);
        Ok(())
    }

    #[test]
    fn unranked_players_leave_a_few_at_a_time() -> Result<(), ServerError> {
        const UNRANKED_PLAYERS: u32 = 600;
        let (mut conn, pages) = padded_database()?;
        conn.execute(
            "WITH RECURSIVE seed(n) AS (SELECT 1 UNION ALL SELECT n + 1 FROM seed WHERE n < ?1)
             INSERT INTO players
             SELECT CAST(printf('%016d', n) AS BLOB), n, 1, 'P', n, n FROM seed",
            [UNRANKED_PLAYERS],
        )?;
        days::record_past(&conn, 0)?;
        let retention = Retention::default();
        retention.track(ConnectionLimiter::new(1, 1, 1));
        let mut position = ScanPosition::default();
        let mut totals = LeagueTotals::load(&conn)?;
        for left in [344, 88, 0] {
            let cap = pages * 100 / 88;
            prune_if_near_cap(&mut conn, cap, &retention, &mut position, &mut totals)?;
            assert_eq!(count(&conn, "SELECT COUNT(*) FROM players")?, left);
        }
        Ok(())
    }

    fn insert_player(
        conn: &Connection,
        id: u8,
        last_seen_s: i64,
        followed_for: i64,
        draws: u32,
    ) -> Result<(), ServerError> {
        let key = [id; KEY_ID_LEN];
        conn.execute(
            "INSERT INTO players VALUES (?1, ?1, 1, 'P', ?2, ?3)",
            params![key, last_seen_s - followed_for, last_seen_s],
        )?;
        for league in 1..=u8::from(draws > 0) * 2 {
            conn.execute(
                "INSERT INTO league_ratings
                 (league, key_id, rating, wins, losses, draws, updated_at_s, public_id)
                 VALUES (?1, ?2, 1000, 3, 0, ?3, 1, randomblob(16))",
                params![league, key, draws],
            )?;
        }
        Ok(())
    }

    fn remaining(conn: &Connection) -> Result<Vec<u8>, ServerError> {
        Ok(conn
            .prepare("SELECT key_id FROM players ORDER BY key_id")?
            .query_map([], |row| Ok(row.get::<_, [u8; KEY_ID_LEN]>(0)?[0]))?
            .collect::<Result<_, _>>()?)
    }

    fn padded_database() -> Result<(Connection, u32), ServerError> {
        let conn = database(4_096)?;
        conn.execute_batch(
            "CREATE TABLE padding (bytes BLOB);
             INSERT INTO padding VALUES (zeroblob(1024 * 1024));",
        )?;
        let pages = count(&conn, "SELECT page_count FROM pragma_page_count")?;
        Ok((conn, pages))
    }

    #[test]
    fn room_is_made_by_long_absent_players_then_passing_ones_then_the_oldest()
    -> Result<(), ServerError> {
        const ONLINE: u8 = 3;
        let online = ConnectionLimiter::new(1, 1, 1);
        let lease = online.try_acquire_key(KeyId([ONLINE; KEY_ID_LEN]));
        assert!(lease.is_some());
        let retention = Retention::default();
        retention.track(online);
        let (mut conn, pages) = padded_database()?;
        days::record_past(&conn, 90)?;
        let recent = days::today() - SHORT_ABSENCE_SECS / 2;
        let long_ago = days::today() - 90 * days::DAY_SECS;
        insert_player(&conn, 1, long_ago - 60, SETTLED_SECS, 200)?;
        insert_player(&conn, 2, recent, SETTLED_SECS - 1, 200)?;
        insert_player(&conn, ONLINE, 100, 0, 1)?;
        insert_player(&conn, 4, long_ago + 3_600, SETTLED_SECS, 1)?;
        insert_player(&conn, 5, recent, 0, 0)?;
        insert_player(&conn, 6, 100, SETTLED_SECS, 0)?;
        let mut totals = LeagueTotals::load(&conn)?;
        let mut position = ScanPosition::default();
        for (percent, unranked, kept) in [
            (80, false, vec![1, 2, 3, 4, 5, 6]),
            (90, false, vec![1, 2, 3, 4, 5]),
            (90, false, vec![1, 2, 3, 4, 5]),
            (100, true, vec![2, 3, 4]),
            (100, true, vec![3, 4]),
            (100, true, vec![3]),
        ] {
            let cap = pages * 100 / percent;
            let pruned = prune_if_near_cap(&mut conn, cap, &retention, &mut position, &mut totals)?;
            assert_eq!(pruned, unranked, "{percent}");
            assert_eq!(remaining(&conn)?, kept, "{percent}");
            assert_eq!(totals, LeagueTotals::load(&conn)?, "{percent}");
        }
        Ok(())
    }

    #[test]
    fn a_wrong_clock_makes_nobody_long_absent() -> Result<(), ServerError> {
        let (mut conn, pages) = padded_database()?;
        let last_day = days::today() - 366 * days::DAY_SECS;
        days::record(&conn, last_day)?;
        insert_player(&conn, 1, last_day, SETTLED_SECS, 1)?;
        insert_player(&conn, 2, last_day, 0, 1)?;
        insert_player(&conn, 3, last_day, 0, 0)?;
        let retention = Retention::default();
        retention.track(ConnectionLimiter::new(1, 1, 1));
        let mut totals = LeagueTotals::load(&conn)?;
        let mut position = ScanPosition::default();
        for (percent, kept) in [(90, vec![1, 2, 3]), (100, vec![1])] {
            let cap = pages * 100 / percent;
            prune_if_near_cap(&mut conn, cap, &retention, &mut position, &mut totals)?;
            assert_eq!(remaining(&conn)?, kept, "{percent}");
        }
        Ok(())
    }

    fn insert_matches(conn: &Connection, matches: u16) -> Result<(), ServerError> {
        conn.execute(
            "WITH RECURSIVE seed(n) AS (SELECT 1 UNION ALL SELECT n + 1 FROM seed WHERE n < ?1)
             INSERT INTO matches SELECT n, 1, x'01', x'02', 0, 1, 1, 0, 0, n FROM seed",
            [matches],
        )?;
        Ok(())
    }

    #[test]
    fn a_ranked_player_stays_while_old_matches_can_make_room() -> Result<(), ServerError> {
        let retention = Retention::default();
        retention.track(ConnectionLimiter::new(1, 1, 1));
        let (mut conn, _) = padded_database()?;
        insert_player(&conn, 1, 100, 0, 1)?;
        insert_matches(&conn, URGENT_MATCHES + 1)?;
        let (_, bare) = padded_database()?;
        let mut totals = LeagueTotals::load(&conn)?;
        let mut position = ScanPosition::default();
        for (matches, kept) in [(1, vec![1]), (0, vec![])] {
            prune_if_near_cap(&mut conn, bare, &retention, &mut position, &mut totals)?;
            assert_eq!(count(&conn, "SELECT COUNT(*) FROM matches")?, matches);
            assert_eq!(remaining(&conn)?, kept);
        }
        Ok(())
    }

    #[test]
    fn a_seed_leaves_with_its_match_and_counts_as_a_match() -> Result<(), ServerError> {
        let retention = Retention::default();
        retention.track(ConnectionLimiter::new(1, 1, 1));
        let (mut conn, pages) = padded_database()?;
        insert_player(&conn, 1, 100, 0, 1)?;
        insert_matches(&conn, 2 * PRUNE_BATCH_SIZE)?;
        conn.execute(
            "WITH RECURSIVE seed(n) AS (SELECT 1 UNION ALL SELECT n + 1 FROM seed WHERE n < ?1)
             INSERT INTO match_seeds SELECT 2 * n, zeroblob(32), 1, 0 FROM seed",
            [2 * PRUNE_BATCH_SIZE],
        )?;
        let mut totals = LeagueTotals::load(&conn)?;
        let mut position = ScanPosition::default();
        prune_if_near_cap(
            &mut conn,
            pages * 100 / 88,
            &retention,
            &mut position,
            &mut totals,
        )?;
        for (table, left) in [("matches", 256), ("match_seeds", 384)] {
            let first = format!("SELECT MIN(match_id) FROM {table}");
            assert!(count(&conn, &first)? > 256, "{table}");
            assert_eq!(
                count(&conn, &format!("SELECT COUNT(*) FROM {table}"))?,
                left
            );
        }
        let plan: String = conn
            .prepare(&format!("EXPLAIN QUERY PLAN {OLDEST_MATCHES}"))?
            .query_map([1], |row| row.get::<_, String>(3))?
            .collect::<Result<_, _>>()?;
        assert!(!plan.contains("TEMP B-TREE"), "{plan}");
        Ok(())
    }

    #[test]
    fn a_login_of_the_last_hour_leaves_before_a_ranked_player() -> Result<(), ServerError> {
        const LOGINS: u8 = 200;
        let retention = Retention::default();
        retention.track(ConnectionLimiter::new(1, 1, 1));
        let (mut conn, pages) = padded_database()?;
        let recent = days::today() - SHORT_ABSENCE_SECS / 2;
        insert_player(&conn, 1, 100, 0, 1)?;
        for id in 2..=LOGINS {
            insert_player(&conn, id, recent, 0, 0)?;
        }
        let filled = count(&conn, "SELECT page_count FROM pragma_page_count")?;
        assert!(filled > pages + 2);
        let mut totals = LeagueTotals::load(&conn)?;
        let mut position = ScanPosition::default();
        let cap = (pages + 2) * 100 / 95;
        prune_if_near_cap(&mut conn, cap, &retention, &mut position, &mut totals)?;
        assert_eq!(remaining(&conn)?, [1]);
        Ok(())
    }

    #[test]
    fn players_beyond_the_first_window_are_reached() -> Result<(), ServerError> {
        let mut conn = database(4_096)?;
        let window = u32::from(URGENT_SCAN_SIZE);
        conn.execute(
            "WITH RECURSIVE seed(n) AS (SELECT 1 UNION ALL SELECT n + 1 FROM seed WHERE n <= ?1)
             INSERT INTO players
             SELECT CAST(printf('%016d', n) AS BLOB), n, 1, 'P',
                    unixepoch() - 200000 - ?2 + n, unixepoch() - 200000 + n FROM seed",
            params![window, SETTLED_SECS],
        )?;
        conn.execute_batch(
            "INSERT INTO league_ratings (league, key_id, rating, wins, losses, draws, updated_at_s, public_id)
             SELECT 1, key_id, 1000, 1, 0, 0, 1, randomblob(16) FROM players;",
        )?;
        insert_player(&conn, 200, days::today() - SHORT_ABSENCE_SECS / 2, 0, 0)?;
        let online = ConnectionLimiter::new(1, 1, 1);
        let connected = (1..=window).filter_map(|n| {
            let key = <[u8; KEY_ID_LEN]>::try_from(format!("{n:016}").as_bytes()).ok()?;
            online.try_acquire_key(KeyId(key))
        });
        let connected: Vec<_> = connected.collect();
        assert_eq!(connected.len(), usize::from(URGENT_SCAN_SIZE));
        let retention = Retention::default();
        retention.track(online.clone());
        let cap = count(&conn, "SELECT page_count FROM pragma_page_count")?;
        let mut totals = LeagueTotals::load(&conn)?;
        let mut position = ScanPosition::default();
        prune_if_near_cap(&mut conn, cap, &retention, &mut position, &mut totals)?;
        assert_eq!(count(&conn, "SELECT COUNT(*) FROM players")?, window);
        assert_eq!(count(&conn, "SELECT COUNT(*) FROM league_ratings")?, window);
        drop(connected);
        Ok(())
    }

    #[test]
    fn passing_players_are_found_by_their_index() -> Result<(), ServerError> {
        let conn = database(4_096)?;
        let scan = Scan {
            filter: PASSING,
            order: "ASC",
            seen_before: ANY_DATE,
            limit: 1,
        };
        let plan: String = conn.query_row(
            &format!("EXPLAIN QUERY PLAN {}", scan.query()),
            params![1, 0, 0, 1],
            |row| row.get(3),
        )?;
        assert!(plan.contains("idx_players_passing"), "{plan}");
        Ok(())
    }
}
