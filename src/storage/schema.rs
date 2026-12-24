use rusqlite::{Connection, ErrorCode};

use crate::error::ServerError;

pub const SCHEMA_VERSION: i64 = 3;
const MMAP_BYTES: i64 = 64 * 1024 * 1024;
const JOURNAL_BYTES: i64 = 16 * 1024 * 1024;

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
        SCHEMA_VERSION => {}
        0..SCHEMA_VERSION => migrate(&tx, current)?,
        _ => {
            return Err(ServerError::Config(format!(
                "unsupported database schema {current}"
            )));
        }
    }
    tx.commit()?;
    create_optional_indexes(conn)
}

fn migrate(tx: &Connection, former: i64) -> Result<(), ServerError> {
    if former < 2 {
        add_public_ratings(tx)?;
    }
    add_seed_keys(tx)?;
    tx.execute(
        "INSERT INTO schema_meta (version, applied_at_s) VALUES (?1, unixepoch())",
        [SCHEMA_VERSION],
    )?;
    Ok(())
}

fn add_seed_keys(conn: &Connection) -> Result<(), ServerError> {
    conn.execute_batch(
        "CREATE TABLE seed_keys (
             slot INTEGER PRIMARY KEY,
             queue_key BLOB NOT NULL CHECK(typeof(queue_key)='blob' AND length(queue_key)=32),
             queue_public_from_s INTEGER NOT NULL,
             room_key BLOB NOT NULL CHECK(typeof(room_key)='blob' AND length(room_key)=32),
             room_public_from_s INTEGER NOT NULL
         );
         CREATE TABLE service_time (
             only_row INTEGER PRIMARY KEY CHECK(only_row = 1),
             served_s INTEGER NOT NULL
         );
         INSERT INTO service_time VALUES (1, 0);",
    )?;
    Ok(())
}

fn create_optional_indexes(conn: &Connection) -> Result<(), ServerError> {
    let indexes = [
        "CREATE INDEX IF NOT EXISTS idx_ratings_player ON league_ratings (key_id)",
        "CREATE INDEX IF NOT EXISTS idx_players_passing ON players (last_seen_s ASC)
         WHERE last_seen_s - first_seen_s < 86400",
    ];
    for index in indexes {
        match conn.execute_batch(index) {
            Err(err) if err.sqlite_error_code() == Some(ErrorCode::DiskFull) => {
                tracing::warn!(error = %err, index, "no room for an optional index");
            }
            other => other?,
        }
    }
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
    Ok(())
}

fn apply_pragmas(conn: &Connection, max_page_count: u32) -> Result<(), ServerError> {
    conn.pragma_update(None, "auto_vacuum", "INCREMENTAL")?;
    conn.pragma_update(None, "journal_mode", "WAL")?;
    conn.pragma_update(None, "journal_size_limit", JOURNAL_BYTES)?;
    conn.pragma_update(None, "synchronous", "NORMAL")?;
    conn.pragma_update(None, "foreign_keys", "ON")?;
    conn.pragma_update(None, "secure_delete", "ON")?;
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
            ON matches (finished_at_s ASC);
        CREATE TABLE IF NOT EXISTS recorded_days (
            day INTEGER PRIMARY KEY,
            seen_at_s INTEGER NOT NULL
        );",
    )?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    const OPTIONAL: [&str; 2] = ["idx_ratings_player", "idx_players_passing"];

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
    fn the_schema_2_gains_the_seed_keys_and_keeps_its_rows() -> Result<(), ServerError> {
        let conn = Connection::open_in_memory()?;
        create_tables(&conn)?;
        add_public_ratings(&conn)?;
        conn.execute_batch(
            "INSERT INTO schema_meta VALUES(2,100);
             INSERT INTO players VALUES (x'01',x'01',1,'A',100,100);
             INSERT INTO league_ratings
                 VALUES(1,x'01',1050,6,2,0,100,X'0102030405060708090A0B0C0D0E0F10',7,NULL,NULL);
             INSERT INTO matches VALUES(5,1,x'01',x'02',0,0,3,16,-16,100);",
        )?;
        let rows = "SELECT (SELECT group_concat(match_id) FROM matches),
                           (SELECT hex(public_id) || species_1 FROM league_ratings)";
        let read = |query| -> Result<(String, String), rusqlite::Error> {
            conn.query_row(query, [], |row| row.try_into())
        };
        let before = read(rows)?;
        for _ in 0..2 {
            configure_and_migrate(&conn, 4096)?;
            assert_eq!(read(rows)?, before);
            let state = read(
                "SELECT (SELECT group_concat(version) FROM schema_meta),
                        (SELECT CAST(served_s AS TEXT) FROM service_time)",
            )?;
            assert_eq!(state, ("2,3".to_owned(), "0".to_owned()));
        }
        Ok(())
    }

    #[test]
    fn a_newer_schema_is_refused_and_left_as_it_is() -> Result<(), ServerError> {
        let conn = Connection::open_in_memory()?;
        configure_and_migrate(&conn, 4096)?;
        conn.execute(
            "INSERT INTO schema_meta VALUES (?1, 0)",
            [SCHEMA_VERSION + 1],
        )?;
        let before = schema_objects(&conn)?;
        assert!(configure_and_migrate(&conn, 4096).is_err());
        assert_eq!(schema_objects(&conn)?, before);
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

    #[test]
    fn a_database_opens_at_the_normal_level_of_synchronization() -> Result<(), ServerError> {
        const NORMAL: i64 = 1;
        let conn = Connection::open_in_memory()?;
        configure_and_migrate(&conn, 4096)?;
        let level: i64 = conn.pragma_query_value(None, "synchronous", |row| row.get(0))?;
        assert_eq!(level, NORMAL);
        Ok(())
    }

    fn schema_objects(conn: &Connection) -> Result<Vec<(String, Option<String>)>, ServerError> {
        Ok(conn
            .prepare("SELECT name, sql FROM sqlite_master ORDER BY name")?
            .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?
            .collect::<Result<_, _>>()?)
    }

    #[test]
    fn optional_indexes_are_additive_and_keep_the_schema_version() -> Result<(), ServerError> {
        let conn = Connection::open_in_memory()?;
        configure_and_migrate(&conn, 4096)?;
        conn.execute_batch("DROP INDEX idx_ratings_player; DROP INDEX idx_players_passing;")?;
        let previous = schema_objects(&conn)?;
        for _ in 0..2 {
            configure_and_migrate(&conn, 4096)?;
            let mut current = schema_objects(&conn)?;
            current.retain(|(name, _)| !OPTIONAL.contains(&name.as_str()));
            assert_eq!(current, previous);
        }
        let versions: (i64, i64) = conn.query_row(
            "SELECT (SELECT user_version FROM pragma_user_version), MAX(version) FROM schema_meta",
            [],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )?;
        assert_eq!(versions, (0, SCHEMA_VERSION));
        let plan: String = conn.query_row(
            "EXPLAIN QUERY PLAN SELECT 1 FROM league_ratings WHERE key_id = x'00'",
            [],
            |row| row.get(3),
        )?;
        assert!(plan.contains("idx_ratings_player"), "{plan}");
        Ok(())
    }

    #[test]
    fn full_database_opens_without_the_optional_indexes() -> Result<(), ServerError> {
        let conn = Connection::open_in_memory()?;
        configure_and_migrate(&conn, 4096)?;
        conn.execute_batch(
            "DROP INDEX idx_ratings_player; DROP INDEX idx_players_passing; VACUUM;",
        )?;
        let pages: u32 = conn.pragma_query_value(None, "page_count", |row| row.get(0))?;
        configure_and_migrate(&conn, pages)?;
        let count: i64 = conn.query_row(
            "SELECT COUNT(*) FROM sqlite_master WHERE name IN (?1, ?2)",
            OPTIONAL,
            |row| row.get(0),
        )?;
        assert_eq!(count, 0);
        Ok(())
    }
}
