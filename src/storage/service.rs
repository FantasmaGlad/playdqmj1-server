use rusqlite::{Connection, OptionalExtension, TransactionBehavior};

use crate::error::ServerError;
use crate::storage::results::next_match_id;

const NUMBERS_OF_A_SERVICE: i64 = 1 << 32;

pub(super) fn open_service(conn: &mut Connection) -> Result<u64, ServerError> {
    conn.pragma_update(None, "synchronous", "FULL")?;
    let first = reserve_numbers(conn);
    conn.pragma_update(None, "synchronous", "NORMAL")?;
    first
}

fn reserve_numbers(conn: &mut Connection) -> Result<u64, ServerError> {
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let former: Option<(i64, bool)> = tx
        .query_row(
            "SELECT next_match_id, stopped FROM service_state",
            [],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()?;
    if matches!(former, Some((_, false))) {
        tracing::warn!(
            "the former service was cut, its matches in progress have neither result nor seed"
        );
    }
    let reserved = former.map_or(1, |(next, _)| next);
    let first = next_match_id(&tx)?.max(reserved);
    tx.execute(
        "INSERT OR REPLACE INTO service_state (only_row, next_match_id, stopped)
         VALUES (1, ?1, 0)",
        [first.saturating_add(NUMBERS_OF_A_SERVICE)],
    )?;
    tx.commit()?;
    u64::try_from(first).map_err(|_| ServerError::Config(format!("match number {first}")))
}

pub(super) fn close_service(conn: &Connection) -> Result<(), ServerError> {
    conn.execute("UPDATE service_state SET stopped = 1", [])?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::storage::schema::configure_and_migrate;

    #[test]
    fn each_service_has_numbers_of_its_own_however_the_former_one_ended() -> Result<(), ServerError>
    {
        let mut conn = Connection::open_in_memory()?;
        configure_and_migrate(&conn, 4_096)?;
        let first = open_service(&mut conn)?;
        assert_eq!(first, 1);
        let after_a_cut = open_service(&mut conn)?;
        assert!(after_a_cut >= first + (1 << 32));
        close_service(&conn)?;
        let after_a_stop = open_service(&mut conn)?;
        assert!(after_a_stop >= after_a_cut + (1 << 32));
        Ok(())
    }

    #[test]
    fn numbers_follow_the_matches_of_an_older_database() -> Result<(), ServerError> {
        let mut conn = Connection::open_in_memory()?;
        configure_and_migrate(&conn, 4_096)?;
        conn.execute_batch("INSERT INTO matches VALUES (41, 1, x'01', x'02', 0, 0, 1, 0, 0, 1);")?;
        assert_eq!(open_service(&mut conn)?, 42);
        let level: i64 = conn.pragma_query_value(None, "synchronous", |row| row.get(0))?;
        assert_eq!(level, 1);
        Ok(())
    }
}
