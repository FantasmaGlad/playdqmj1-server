use rusqlite::Connection;

use crate::error::ServerError;

pub const SCHEMA_VERSION: i64 = 1;
const MMAP_BYTES: i64 = 64 * 1024 * 1024;

pub fn configure_and_migrate(conn: &Connection, max_page_count: u32) -> Result<(), ServerError> {
    apply_pragmas(conn, max_page_count)?;
    create_tables(conn)?;
    let now = i64::try_from(crate::auth::unix_timestamp_secs()).unwrap_or(0);
    conn.execute(
        "INSERT OR IGNORE INTO schema_meta (version, applied_at_s) VALUES (?1, ?2)",
        rusqlite::params![SCHEMA_VERSION, now],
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
    let effective_max: u32 = conn.pragma_query_value(None, "max_page_count", |row| row.get(0))?;
    conn.pragma_update(None, "max_page_count", max_page_count)?;
    let applied_max: u32 = conn.pragma_query_value(None, "max_page_count", |row| row.get(0))?;
    if applied_max > max_page_count && applied_max == effective_max {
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
