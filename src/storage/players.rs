use rusqlite::{Savepoint, params};

use crate::error::ServerError;
use crate::storage::PlayerUpsert;
use crate::storage::results::sql_integer;

pub(super) fn record_login(sp: &Savepoint<'_>, p: &PlayerUpsert) -> Result<bool, ServerError> {
    let ranked_under_another_name = sp
        .prepare_cached(
            "SELECT EXISTS(
                 SELECT 1 FROM players p JOIN league_ratings r ON r.key_id = p.key_id
                 WHERE p.key_id = ?1 AND p.nickname <> ?2
             )",
        )?
        .query_row(params![p.key_id.as_bytes().as_slice(), p.nickname], |row| {
            row.get(0)
        })?;
    insert(
        sp,
        p,
        "INSERT INTO players (key_id, public_key, alg, nickname, first_seen_s, last_seen_s)
         VALUES (?1, ?2, ?3, ?4, ?5, ?5)
         ON CONFLICT(key_id) DO UPDATE SET
             nickname = excluded.nickname,
             last_seen_s = excluded.last_seen_s",
    )?;
    Ok(ranked_under_another_name)
}

pub(super) fn register_missing(sp: &Savepoint<'_>, p: &PlayerUpsert) -> Result<(), ServerError> {
    insert(
        sp,
        p,
        "INSERT INTO players (key_id, public_key, alg, nickname, first_seen_s, last_seen_s)
         VALUES (?1, ?2, ?3, ?4, ?5, ?5)
         ON CONFLICT(key_id) DO NOTHING",
    )
}

fn insert(sp: &Savepoint<'_>, p: &PlayerUpsert, statement: &str) -> Result<(), ServerError> {
    sp.prepare_cached(statement)?.execute(params![
        p.key_id.as_bytes().as_slice(),
        p.public_key.as_slice(),
        i64::from(p.alg.as_u8()),
        p.nickname,
        sql_integer(p.seen_at_s)?
    ])?;
    Ok(())
}
