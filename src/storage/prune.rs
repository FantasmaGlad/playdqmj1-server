use playdqmj1_core::proto::{KEY_ID_LEN, KeyId};
use rusqlite::{Connection, Transaction, TransactionBehavior, params};

use crate::error::ServerError;
use crate::storage::retention::Retention;

const PRUNE_BATCH_SIZE: u32 = 256;
const VACUUM_STEP_PAGES: u32 = 64;
const UNRANKED_PLAYER_GRACE_SECS: u64 = 3_600;

pub(super) fn prune_if_near_cap(
    conn: &mut Connection,
    max_page_count: u32,
    retention: &Retention,
) -> Result<(), ServerError> {
    let page_count: u32 = conn.pragma_query_value(None, "page_count", |r| r.get(0))?;
    let freelist_count: u32 = conn.pragma_query_value(None, "freelist_count", |r| r.get(0))?;
    let active_pages = page_count.saturating_sub(freelist_count);
    let threshold = max_page_count.saturating_mul(85) / 100;
    if active_pages >= threshold {
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        delete_oldest_matches(&tx)?;
        if retention.knows_connected_players() {
            delete_absent_players(&tx, retention)?;
        }
        tx.commit()?;
    }
    if freelist_count > VACUUM_STEP_PAGES {
        conn.execute_batch(&format!("PRAGMA incremental_vacuum({VACUUM_STEP_PAGES});"))?;
    }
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

fn delete_absent_players(tx: &Transaction<'_>, retention: &Retention) -> Result<(), ServerError> {
    let seen_before = i64::try_from(
        crate::auth::unix_timestamp_secs().saturating_sub(UNRANKED_PLAYER_GRACE_SECS),
    )
    .unwrap_or(0);
    let mut unranked = tx.prepare_cached(
        "SELECT p.key_id FROM players p
         WHERE p.last_seen_s < ?1
           AND NOT EXISTS (SELECT 1 FROM league_ratings r WHERE r.key_id = p.key_id)
         ORDER BY p.last_seen_s ASC",
    )?;
    let absent = unranked
        .query_map([seen_before], |row| row.get::<_, Vec<u8>>(0))?
        .filter(|stored| {
            stored.as_ref().map_or(true, |raw| {
                <[u8; KEY_ID_LEN]>::try_from(raw.as_slice())
                    .map_or(true, |key| !retention.keeps(KeyId(key)))
            })
        })
        .take(PRUNE_BATCH_SIZE as usize)
        .collect::<Result<Vec<_>, _>>()?;
    let mut delete = tx.prepare_cached("DELETE FROM players WHERE key_id = ?1")?;
    for key in absent {
        delete.execute([key])?;
    }
    Ok(())
}
