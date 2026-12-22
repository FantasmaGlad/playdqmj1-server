use playdqmj1_core::proto::{KEY_ID_LEN, KeyId};
use rusqlite::{Connection, Transaction, TransactionBehavior, params};

use crate::error::ServerError;
use crate::storage::retention::Retention;
use crate::storage::snapshots::LeagueTotals;

const PRUNE_BATCH_SIZE: u16 = 256;
const SCAN_SIZE: u16 = 1_024;
const VACUUM_STEP_PAGES: u32 = 64;
const ABSENT_PLAYER_GRACE_SECS: u64 = 3_600;
const PASSING_PLAYER_SECS: u64 = 86_400;

#[derive(Debug, Clone, Copy, Default)]
struct ScanPosition {
    last_seen_s: i64,
    rowid: i64,
}

#[derive(Debug, Default)]
pub(super) struct Sweeper {
    position: ScanPosition,
    removed: bool,
    fruitless: bool,
}

impl Sweeper {
    fn advance(&mut self, deleted: u16, reached: Option<ScanPosition>, urgent: bool) {
        self.removed |= deleted > 0;
        self.position = reached.unwrap_or_default();
        if reached.is_none() {
            self.fruitless = urgent && !self.removed;
            self.removed = false;
        }
    }
}

#[derive(Debug, Clone, Copy)]
struct Scope {
    grace: u64,
    anyone: bool,
}

pub(super) fn prune_if_near_cap(
    conn: &mut Connection,
    max_page_count: u32,
    retention: &Retention,
    sweeper: &mut Sweeper,
    totals: &mut LeagueTotals,
) -> Result<bool, ServerError> {
    let page_count: u32 = conn.pragma_query_value(None, "page_count", |r| r.get(0))?;
    let freelist_count: u32 = conn.pragma_query_value(None, "freelist_count", |r| r.get(0))?;
    let active_pages = page_count.saturating_sub(freelist_count);
    let exceeds =
        |percent: u64| u64::from(active_pages) >= u64::from(max_page_count) * percent / 100;
    let mut unranked = false;
    if exceeds(85) {
        let urgent = exceeds(95);
        let scope = Scope {
            grace: if urgent { 0 } else { ABSENT_PLAYER_GRACE_SECS },
            anyone: urgent && sweeper.fruitless,
        };
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        delete_oldest_matches(&tx)?;
        let sweep = delete_absent_players(&tx, retention, sweeper.position, scope)?;
        tx.commit()?;
        sweeper.advance(sweep.deleted, sweep.reached, urgent);
        unranked = !sweep.standings.is_empty();
        for standing in sweep.standings {
            totals.forget(&standing);
        }
    }
    if freelist_count > VACUUM_STEP_PAGES {
        release_free_pages(conn)?;
    }
    Ok(unranked)
}

fn release_free_pages(conn: &Connection) -> Result<(), ServerError> {
    let mut vacuum = conn.prepare(&format!("PRAGMA incremental_vacuum({VACUUM_STEP_PAGES})"))?;
    let mut pages = vacuum.query([])?;
    while pages.next()?.is_some() {}
    Ok(())
}

fn delete_oldest_matches(tx: &Transaction<'_>) -> Result<(), ServerError> {
    tx.execute(
        "DELETE FROM matches WHERE match_id IN (
            SELECT match_id FROM matches ORDER BY finished_at_s ASC LIMIT ?1
        )",
        params![PRUNE_BATCH_SIZE],
    )?;
    Ok(())
}

struct Candidate {
    position: ScanPosition,
    key_id: Vec<u8>,
    settled: bool,
}

pub(super) struct Standing {
    pub(super) league: u8,
    pub(super) wins: u32,
    pub(super) draws: u32,
}

#[derive(Default)]
struct Sweep {
    deleted: u16,
    reached: Option<ScanPosition>,
    standings: Vec<Standing>,
}

impl Candidate {
    fn is_absent(&self, retention: &Retention) -> bool {
        <[u8; KEY_ID_LEN]>::try_from(self.key_id.as_slice())
            .map_or(true, |key| !retention.keeps(KeyId(key)))
    }
}

fn delete_absent_players(
    tx: &Transaction<'_>,
    retention: &Retention,
    from: ScanPosition,
    scope: Scope,
) -> Result<Sweep, ServerError> {
    let mut sweep = Sweep::default();
    let mut forget = tx.prepare_cached(
        "DELETE FROM league_ratings WHERE key_id = ?1 RETURNING league, wins, draws",
    )?;
    let mut delete = tx.prepare_cached("DELETE FROM players WHERE rowid = ?1")?;
    let candidates = scan_players(tx, from, scope.grace)?;
    for candidate in &candidates {
        if (scope.anyone || !candidate.settled) && candidate.is_absent(retention) {
            let forgotten = forget.query_map([&candidate.key_id], |row| {
                Ok(Standing {
                    league: row.get(0)?,
                    wins: row.get(1)?,
                    draws: row.get(2)?,
                })
            })?;
            for standing in forgotten {
                sweep.standings.push(standing?);
            }
            delete.execute([candidate.position.rowid])?;
            sweep.deleted += 1;
        }
        if sweep.deleted == PRUNE_BATCH_SIZE {
            sweep.reached = Some(candidate.position);
            return Ok(sweep);
        }
    }
    if candidates.len() == usize::from(SCAN_SIZE) {
        sweep.reached = candidates.last().map(|last| last.position);
    }
    Ok(sweep)
}

fn scan_players(
    tx: &Transaction<'_>,
    from: ScanPosition,
    grace: u64,
) -> Result<Vec<Candidate>, ServerError> {
    let now = crate::auth::unix_timestamp_secs();
    let seen_before = i64::try_from(now.saturating_sub(grace)).unwrap_or(0);
    let settled_after = i64::try_from(PASSING_PLAYER_SECS).unwrap_or(i64::MAX);
    let mut oldest = tx.prepare_cached(
        "SELECT p.last_seen_s, p.rowid, p.key_id,
                p.last_seen_s - p.first_seen_s >= ?5
                AND EXISTS (SELECT 1 FROM league_ratings r WHERE r.key_id = p.key_id)
         FROM players p
         WHERE p.last_seen_s < ?1 AND (p.last_seen_s, p.rowid) > (?2, ?3)
         ORDER BY p.last_seen_s ASC, p.rowid ASC
         LIMIT ?4",
    )?;
    let bounds = params![
        seen_before,
        from.last_seen_s,
        from.rowid,
        SCAN_SIZE,
        settled_after
    ];
    Ok(oldest
        .query_map(bounds, |row| {
            Ok(Candidate {
                position: ScanPosition {
                    last_seen_s: row.get(0)?,
                    rowid: row.get(1)?,
                },
                key_id: row.get(2)?,
                settled: row.get(3)?,
            })
        })?
        .collect::<Result<_, _>>()?)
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
        let mut sweeper = Sweeper::default();
        let mut totals = LeagueTotals::load(&conn)?;
        let retention = Retention::default();
        prune_if_near_cap(&mut conn, 4_096, &retention, &mut sweeper, &mut totals)?;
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
        let retention = Arc::new(Retention::default());
        retention.track(ConnectionLimiter::new(1, 1, 1));
        let players = "SELECT COUNT(*) FROM players";
        let mut sweeper = Sweeper::default();
        let mut totals = LeagueTotals::load(&conn)?;
        let mut calls = 0;
        while count(&conn, players)? > RANKED {
            prune_if_near_cap(&mut conn, 1, &retention, &mut sweeper, &mut totals)?;
            calls += 1;
            assert!(calls <= 10, "the unranked player is never reached");
        }
        assert!(calls > 1, "the whole table was scanned in one call");
        assert_eq!(count(&conn, "SELECT COUNT(*) FROM league_ratings")?, RANKED);
        Ok(())
    }

    fn insert_player(
        conn: &Connection,
        id: u8,
        last_seen_s: u64,
        followed_for: i64,
        draws: u32,
    ) -> Result<(), ServerError> {
        let key = [id; KEY_ID_LEN];
        let last_seen_s = i64::try_from(last_seen_s).unwrap_or(i64::MAX);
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
    fn room_is_made_by_passing_players_then_by_the_oldest_absent() -> Result<(), ServerError> {
        const ONLINE: u8 = 3;
        let online = ConnectionLimiter::new(1, 1, 1);
        let lease = online.try_acquire_key(KeyId([ONLINE; KEY_ID_LEN]));
        assert!(lease.is_some());
        let retention = Retention::default();
        retention.track(online);
        let (mut conn, pages) = padded_database()?;
        let recent = crate::auth::unix_timestamp_secs() - ABSENT_PLAYER_GRACE_SECS / 2;
        insert_player(&conn, 1, 100, SETTLED_SECS, 1)?;
        insert_player(&conn, 2, 100, SETTLED_SECS - 1, 200)?;
        insert_player(&conn, ONLINE, 100, 0, 1)?;
        insert_player(&conn, 4, recent, 0, 200)?;
        insert_player(&conn, 5, recent, 0, 0)?;
        insert_player(&conn, 6, 100, SETTLED_SECS, 0)?;
        let mut totals = LeagueTotals::load(&conn)?;
        let mut sweeper = Sweeper::default();
        for (percent, unranked, kept) in [
            (80, false, vec![1, 2, 3, 4, 5, 6]),
            (90, true, vec![1, 3, 4, 5]),
            (90, false, vec![1, 3, 4, 5]),
            (90, false, vec![1, 3, 4, 5]),
            (100, true, vec![1, 3]),
            (100, false, vec![1, 3]),
            (100, true, vec![3]),
        ] {
            let cap = pages * 100 / percent;
            let pruned = prune_if_near_cap(&mut conn, cap, &retention, &mut sweeper, &mut totals)?;
            assert_eq!(pruned, unranked, "{percent}");
            assert_eq!(remaining(&conn)?, kept, "{percent}");
            assert_eq!(totals, LeagueTotals::load(&conn)?, "{percent}");
        }
        Ok(())
    }
}
