use rusqlite::Connection;

use crate::error::ServerError;

pub const SCHEMA_VERSION: i64 = 2;
const MMAP_BYTES: i64 = 64 * 1024 * 1024;

pub fn configure_and_migrate(conn: &Connection, max_page_count: u32) -> Result<(), ServerError> {
    apply_pragmas(conn, max_page_count)?;
    let tx = conn.unchecked_transaction()?;
    create_tables(&tx)?;
    let current: i64 = tx.query_row(
        "SELECT COALESCE(MAX(version),0) FROM schema_meta",
        [],
        |r| r.get(0),
    )?;
    match current {
        0 | 1 => add_public_ratings(&tx)?,
        SCHEMA_VERSION => {}
        _ => {
            return Err(ServerError::Config(format!(
                "unsupported database schema {current}"
            )));
        }
    }
    tx.commit()?;
    Ok(())
}

fn add_public_ratings(conn: &Connection) -> Result<(), ServerError> {
    conn.execute_batch(
        "ALTER TABLE league_ratings ADD COLUMN public_id BLOB NOT NULL
             DEFAULT X'00000000000000000000000000000000'
             CHECK(typeof(public_id)='blob' AND length(public_id)=16);
         UPDATE league_ratings SET public_id = randomblob(16);
         CREATE UNIQUE INDEX idx_ratings_public ON league_ratings(public_id);
         ALTER TABLE league_ratings ADD COLUMN species_1 INTEGER
             CHECK(species_1 BETWEEN 0 AND 65535);
         ALTER TABLE league_ratings ADD COLUMN species_2 INTEGER
             CHECK(species_2 IS NULL OR (species_1 IS NOT NULL AND species_2 BETWEEN 0 AND 65535));
         ALTER TABLE league_ratings ADD COLUMN species_3 INTEGER
             CHECK(species_3 IS NULL OR (species_2 IS NOT NULL AND species_3 BETWEEN 0 AND 65535));"
    )?;
    conn.execute(
        "INSERT INTO schema_meta (version, applied_at_s) VALUES (?1, unixepoch())",
        [SCHEMA_VERSION],
    )?;
    Ok(())
}

fn apply_pragmas(conn: &Connection, max_page_count: u32) -> Result<(), ServerError> {
    conn.pragma_update(None, "auto_vacuum", "INCREMENTAL")?;
    conn.pragma_update(None, "journal_mode", "WAL")?;
    conn.pragma_update(None, "synchronous", "NORMAL")?;
    conn.pragma_update(None, "foreign_keys", "ON")?;
    conn.pragma_update(None, "temp_store", "MEMORY")?;
    conn.pragma_update(None, "mmap_size", MMAP_BYTES)?;
    conn.pragma_update(None, "max_page_count", max_page_count)?;
    let applied_max: u32 = conn.pragma_query_value(None, "max_page_count", |row| row.get(0))?;
    if applied_max > max_page_count {
        tracing::warn!(
            requested = max_page_count,
            applied = applied_max,
            "sqlite max_page_count pragma did not shrink existing database"
        );
    }
    Ok(())
}

fn create_tables(conn: &Connection) -> Result<(), ServerError> {
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS schema_meta (
            version INTEGER PRIMARY KEY,
            applied_at_s INTEGER NOT NULL
        );
        CREATE TABLE IF NOT EXISTS players (
            key_id BLOB PRIMARY KEY,
            public_key BLOB NOT NULL UNIQUE,
            alg INTEGER NOT NULL,
            nickname TEXT NOT NULL,
            first_seen_s INTEGER NOT NULL,
            last_seen_s INTEGER NOT NULL
        );
        CREATE INDEX IF NOT EXISTS idx_players_last_seen
            ON players (last_seen_s ASC);
        CREATE TABLE IF NOT EXISTS league_ratings (
            league INTEGER NOT NULL,
            key_id BLOB NOT NULL,
            rating INTEGER NOT NULL,
            wins INTEGER NOT NULL,
            losses INTEGER NOT NULL,
            draws INTEGER NOT NULL,
            updated_at_s INTEGER NOT NULL,
            PRIMARY KEY (league, key_id),
            FOREIGN KEY (key_id) REFERENCES players(key_id)
        );
        CREATE INDEX IF NOT EXISTS idx_ratings_rank
            ON league_ratings (league, rating DESC, wins DESC, key_id ASC);
        CREATE TABLE IF NOT EXISTS matches (
            match_id INTEGER PRIMARY KEY,
            league INTEGER NOT NULL,
            p0_key_id BLOB NOT NULL,
            p1_key_id BLOB NOT NULL,
            winner_side INTEGER NOT NULL,
            end_reason INTEGER NOT NULL,
            turns INTEGER NOT NULL,
            p0_delta INTEGER NOT NULL,
            p1_delta INTEGER NOT NULL,
            finished_at_s INTEGER NOT NULL
        );
        CREATE INDEX IF NOT EXISTS idx_matches_finished
            ON matches (finished_at_s ASC);",
    )?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn migrates_existing_rows_once_and_preserves_standings() -> Result<(), ServerError> {
        let conn = Connection::open_in_memory()?;
        create_tables(&conn)?;
        conn.execute_batch(
            "INSERT INTO schema_meta VALUES(1,100);
             INSERT INTO players VALUES (x'01',x'01',1,'A',100,100);
             INSERT INTO league_ratings VALUES(1,x'01',1050,6,2,0,100),(2,x'01',930,2,6,0,100);",
        )?;
        let read = || {
            conn.prepare("SELECT public_id,rating,species_1 FROM league_ratings ORDER BY league")?
                .query_map([], |r| {
                    Ok((
                        r.get::<_, [u8; 16]>(0)?,
                        r.get::<_, i32>(1)?,
                        r.get::<_, Option<u16>>(2)?,
                    ))
                })?
                .collect::<Result<Vec<_>, _>>()
        };
        configure_and_migrate(&conn, 4096)?;
        let original = read()?;
        assert_eq!(original.len(), 2);
        assert_ne!(original[0].0, original[1].0);
        assert_eq!((original[0].1, original[1].1), (1050, 930));
        assert!(original.iter().all(|item| item.2.is_none()));
        configure_and_migrate(&conn, 4096)?;
        assert_eq!(read()?, original);
        assert!(
            conn.execute("UPDATE league_ratings SET public_id=?1", [&original[0].0])
                .is_err()
        );
        assert!(
            conn.execute("UPDATE league_ratings SET species_3=3", [])
                .is_err()
        );
        Ok(())
    }

    #[test]
    fn migration_failure_keeps_original_schema() -> Result<(), ServerError> {
        let conn = Connection::open_in_memory()?;
        create_tables(&conn)?;
        conn.execute_batch(
            "INSERT INTO schema_meta VALUES(1,100);
            CREATE INDEX idx_ratings_public ON players(nickname);",
        )?;
        assert!(configure_and_migrate(&conn, 4096).is_err());
        assert_eq!(
            conn.query_row("SELECT MAX(version) FROM schema_meta", [], |r| r
                .get::<_, i64>(0))?,
            1
        );
        assert_eq!(
            conn.query_row(
                "SELECT COUNT(*) FROM pragma_table_info('league_ratings') WHERE name='public_id'",
                [],
                |r| r.get::<_, i64>(0)
            )?,
            0
        );
        Ok(())
    }
}
