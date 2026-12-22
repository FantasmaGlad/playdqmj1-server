use playdqmj1_core::proto::{KEY_ID_LEN, KeyId};
use rusqlite::{Connection, Transaction, TransactionBehavior, params};

use crate::error::ServerError;
use crate::storage::retention::Retention;

const PRUNE_BATCH_SIZE: u16 = 256;
const SCAN_SIZE: u16 = 1_024;
const VACUUM_STEP_PAGES: u32 = 64;
const UNRANKED_PLAYER_GRACE_SECS: u64 = 3_600;

#[derive(Debug, Clone, Copy, Default)]
pub(super) struct ScanPosition {
    last_seen_s: i64,
    rowid: i64,
}

pub(super) fn prune_if_near_cap(
    conn: &mut Connection,
    max_page_count: u32,
    retention: &Retention,
    position: &mut ScanPosition,
) -> Result<(), ServerError> {
    let page_count: u32 = conn.pragma_query_value(None, "page_count", |r| r.get(0))?;
    let freelist_count: u32 = conn.pragma_query_value(None, "freelist_count", |r| r.get(0))?;
    let active_pages = page_count.saturating_sub(freelist_count);
    let threshold = max_page_count.saturating_mul(85) / 100;
    if active_pages >= threshold {
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        delete_oldest_matches(&tx)?;
        let reached = delete_absent_players(&tx, retention, *position)?;
        tx.commit()?;
        *position = reached;
    }
    if freelist_count > VACUUM_STEP_PAGES {
        release_free_pages(conn)?;
    }
    Ok(())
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
    ranked: bool,
}

impl Candidate {
    fn is_absent(&self, retention: &Retention) -> bool {
        !self.ranked
            && <[u8; KEY_ID_LEN]>::try_from(self.key_id.as_slice())
                .map_or(true, |key| !retention.keeps(KeyId(key)))
    }
}

fn delete_absent_players(
    tx: &Transaction<'_>,
    retention: &Retention,
    from: ScanPosition,
) -> Result<ScanPosition, ServerError> {
    let mut delete = tx.prepare_cached("DELETE FROM players WHERE rowid = ?1")?;
    let candidates = scan_players(tx, from)?;
    let mut deleted = 0;
    for candidate in &candidates {
        if candidate.is_absent(retention) {
            delete.execute([candidate.position.rowid])?;
            deleted += 1;
        }
        if deleted == PRUNE_BATCH_SIZE {
            return Ok(candidate.position);
        }
    }
    let end_reached = candidates.len() < usize::from(SCAN_SIZE);
    let last = candidates.last().filter(|_| !end_reached);
    Ok(last.map_or_else(ScanPosition::default, |candidate| candidate.position))
}

fn scan_players(tx: &Transaction<'_>, from: ScanPosition) -> Result<Vec<Candidate>, ServerError> {
    let seen_before = i64::try_from(
        crate::auth::unix_timestamp_secs().saturating_sub(UNRANKED_PLAYER_GRACE_SECS),
    )
    .unwrap_or(0);
    let mut oldest = tx.prepare_cached(
        "SELECT p.last_seen_s, p.rowid, p.key_id,
                EXISTS (SELECT 1 FROM league_ratings r WHERE r.key_id = p.key_id)
         FROM players p
         WHERE p.last_seen_s < ?1 AND (p.last_seen_s, p.rowid) > (?2, ?3)
         ORDER BY p.last_seen_s ASC, p.rowid ASC
         LIMIT ?4",
    )?;
    let bounds = params![seen_before, from.last_seen_s, from.rowid, SCAN_SIZE];
    Ok(oldest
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

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use super::*;
    use crate::net::limits::ConnectionLimiter;
    use crate::storage::schema::configure_and_migrate;

    const RANKED: u32 = 5_000;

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
        prune_if_near_cap(&mut conn, 4_096, &Retention::default(), &mut position)?;
        assert_eq!(count(&conn, free)?, before - VACUUM_STEP_PAGES);
        Ok(())
    }

    #[test]
    fn ranked_players_are_scanned_a_few_at_a_time() -> Result<(), ServerError> {
        let mut conn = database(4_096)?;
        conn.execute(
            "WITH RECURSIVE seed(n) AS (SELECT 1 UNION ALL SELECT n + 1 FROM seed WHERE n < ?1)
             INSERT INTO players
             SELECT CAST(printf('%016d', n) AS BLOB), n, 1, 'P', n, n FROM seed",
            [RANKED + 1],
        )?;
        conn.execute(
            "INSERT INTO league_ratings (league, key_id, rating, wins, losses, draws, updated_at_s, public_id)
             SELECT 1, key_id, 1000, 1, 0, 0, 1, randomblob(16) FROM players WHERE last_seen_s <= ?1",
            [RANKED],
        )?;
        let retention = Arc::new(Retention::default());
        retention.track(ConnectionLimiter::new(1, 1, 1));
        let players = "SELECT COUNT(*) FROM players";
        let mut position = ScanPosition::default();
        let mut calls = 0;
        while count(&conn, players)? > RANKED {
            prune_if_near_cap(&mut conn, 1, &retention, &mut position)?;
            calls += 1;
            assert!(calls <= 10, "the unranked player is never reached");
        }
        assert!(calls > 1, "the whole table was scanned in one call");
        assert_eq!(count(&conn, "SELECT COUNT(*) FROM league_ratings")?, RANKED);
        Ok(())
    }
}
