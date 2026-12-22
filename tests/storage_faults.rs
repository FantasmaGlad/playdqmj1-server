use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use playdqmj1_core::proto::{KeyId, League, MatchEndReason, SignatureAlgorithm};
use playdqmj1_server::StorageLocation;
use playdqmj1_server::pvp::RatingOutcome;
use playdqmj1_server::storage::writer::WriterTiming;
use playdqmj1_server::storage::{MatchRecord, PlayerUpsert, StorageHandle};
use tokio::sync::oneshot;

type TestResult<T = ()> = Result<T, Box<dyn std::error::Error>>;

struct Database(PathBuf);

impl Database {
    fn new(tag: &str) -> TestResult<Self> {
        let mut nonce = [0u8; 8];
        playdqmj1_server::auth::fill_random_bytes(&mut nonce)?;
        let dir = std::env::temp_dir().join(format!(
            "playdqmj1-{tag}-{:016x}",
            u64::from_le_bytes(nonce)
        ));
        std::fs::create_dir(&dir)?;
        Ok(Self(dir))
    }

    fn path(&self) -> PathBuf {
        self.0.join("state.sqlite3")
    }

    fn open(&self) -> TestResult<StorageHandle> {
        let timing = WriterTiming {
            batch: Duration::from_millis(5),
            recovery: Duration::from_millis(100),
        };
        let location = StorageLocation::File(self.path());
        Ok(StorageHandle::spawn(&location, 65_536, timing, 4_096)?)
    }
}

impl Drop for Database {
    fn drop(&mut self) {
        if let Err(err) = std::fs::remove_dir_all(&self.0) {
            eprintln!("temporary database left behind: {err}");
        }
    }
}

fn player(seed: u8) -> PlayerUpsert {
    let alg = SignatureAlgorithm::Ed25519;
    PlayerUpsert {
        key_id: KeyId::derive(alg, &[seed; 32]),
        public_key: [seed; 32],
        alg,
        nickname: format!("P{seed}"),
        seen_at_s: 100,
    }
}

fn play(store: &StorageHandle, match_id: u64) -> TestResult<oneshot::Receiver<RatingOutcome>> {
    Ok(store.try_record_match(MatchRecord {
        match_id,
        league: League::Vanilla,
        p0_key_id: player(1).key_id,
        p1_key_id: player(2).key_id,
        winner_side: 0,
        end_reason: MatchEndReason::Knockout,
        turns: 1,
        winning_species: [Some(1), None, None],
        finished_at_s: 100,
    })?)
}

async fn with_two_players(database: &Database) -> TestResult<StorageHandle> {
    let store = database.open()?;
    for seed in [1, 2] {
        store.try_upsert_player(player(seed))?;
    }
    store.flush().await?;
    Ok(store)
}

fn wal_bytes(database: &Path) -> TestResult<u64> {
    let mut path = database.as_os_str().to_owned();
    path.push("-wal");
    Ok(std::fs::metadata(path)?.len())
}

#[tokio::test]
async fn a_two_second_external_lock_keeps_the_result() -> TestResult {
    let database = Database::new("lock")?;
    let store = with_two_players(&database).await?;
    let external = rusqlite::Connection::open(database.path())?;
    external.execute_batch("BEGIN IMMEDIATE")?;
    let receipt = play(&store, 1)?;
    tokio::time::sleep(Duration::from_secs(2)).await;
    assert!(store.is_stale());
    external.execute_batch("COMMIT")?;
    assert_eq!(receipt.await?.p0_delta, 16);
    store.flush().await?;
    assert!(!store.is_stale());
    assert_eq!(store.snapshots().vanilla.ranked_matches, 1);
    store.shutdown().await?;
    Ok(())
}

#[tokio::test]
async fn a_lasting_lock_releases_waiters_and_storage_recovers() -> TestResult {
    let database = Database::new("outage")?;
    let store = with_two_players(&database).await?;
    let external = rusqlite::Connection::open(database.path())?;
    external.execute_batch("BEGIN IMMEDIATE")?;
    let refused = Instant::now();
    assert!(play(&store, 1)?.await.is_err());
    assert!(refused.elapsed() < Duration::from_secs(10));
    let next = Instant::now();
    assert!(play(&store, 2)?.await.is_err());
    assert!(next.elapsed() < Duration::from_secs(5));
    external.execute_batch("COMMIT")?;
    assert_eq!(play(&store, 3)?.await?.p0_delta, 16);
    store.flush().await?;
    assert!(!store.is_stale());
    assert_eq!(store.snapshots().vanilla.ranked_matches, 1);
    store.shutdown().await?;
    Ok(())
}

#[tokio::test]
async fn the_journal_shrinks_after_a_long_reader() -> TestResult {
    const LIMIT: u64 = 16 * 1024 * 1024;
    let database = Database::new("journal")?;
    let store = with_two_players(&database).await?;
    let reader = rusqlite::Connection::open(database.path())?;
    reader.execute_batch("BEGIN; SELECT COUNT(*) FROM players;")?;
    let writer = rusqlite::Connection::open(database.path())?;
    writer.execute_batch(
        "PRAGMA wal_autocheckpoint = 0;
         CREATE TABLE padding (bytes BLOB);
         INSERT INTO padding VALUES (zeroblob(20 * 1024 * 1024));
         DROP TABLE padding;",
    )?;
    assert!(wal_bytes(&database.path())? > LIMIT);
    reader.execute_batch("COMMIT")?;
    for match_id in 1..=3 {
        play(&store, match_id)?.await?;
    }
    assert!(wal_bytes(&database.path())? <= LIMIT);
    store.shutdown().await?;
    Ok(())
}
