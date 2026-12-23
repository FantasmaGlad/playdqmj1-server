mod common;

use std::time::{Duration, Instant};

use common::{Folder, TestResult, wait_until};
use playdqmj1_server::StorageLocation;
use playdqmj1_server::storage::writer::WriterTiming;
use playdqmj1_server::storage::{LongestPlay, MatchOrigin, StorageHandle};
use rusqlite::{Connection, OptionalExtension};

const LONGEST_S: [i64; 2] = [9_000, 144_960];
const REFUSED: &str = "CREATE TRIGGER refuse BEFORE INSERT ON seed_keys
     BEGIN SELECT RAISE(ABORT, 'refused'); END;";

fn open(folder: &Folder) -> TestResult<StorageHandle> {
    let timing = WriterTiming {
        batch: Duration::from_millis(1),
        recovery: Duration::from_millis(20),
        retention: Duration::MAX,
        longest_play: LongestPlay {
            queue: Duration::from_secs(LONGEST_S[0].unsigned_abs()),
            room: Duration::from_secs(LONGEST_S[1].unsigned_abs()),
        },
    };
    let location = StorageLocation::File(folder.database());
    Ok(StorageHandle::spawn(&location, 4_096, timing, 64)?)
}

fn dates_of(database: &Connection, match_id: u64) -> TestResult<Option<[i64; 2]>> {
    let stored = database.query_row(
        "SELECT queue_public_from_s, room_public_from_s FROM seed_keys WHERE slot = ?1",
        [i64::try_from(match_id >> 22)?],
        |row| Ok([row.get(0)?, row.get(1)?]),
    );
    Ok(stored.optional()?)
}

#[tokio::test]
async fn a_key_is_stored_with_its_dates_before_its_first_match() -> TestResult {
    let folder = Folder::new()?;
    open(&folder)?.shutdown().await?;
    let database = Connection::open(folder.database())?;
    database.execute("UPDATE service_time SET served_s = 500", [])?;
    let mut numbers = Vec::new();
    for origin in [MatchOrigin::Queue, MatchOrigin::Room] {
        let store = open(&folder)?;
        let served: i64 =
            database.query_row("SELECT served_s FROM service_time", [], |row| row.get(0))?;
        let (match_id, seed) = store.seed_keys().start_match(origin, Instant::now())?;
        let expected = LONGEST_S.map(|longest| served + 3_600 + longest + 86_400);
        assert_eq!(dates_of(&database, match_id)?, Some(expected));
        assert!(!numbers.contains(&(match_id >> 22)));
        numbers.push(match_id >> 22);
        tokio::time::sleep(Duration::from_millis(1_100)).await;
        store.shutdown().await?;
        let ended: i64 =
            database.query_row("SELECT served_s FROM service_time", [], |row| row.get(0))?;
        assert!(ended > served, "{ended} {served}");
        let public = expected[usize::from(origin == MatchOrigin::Room)];
        for (now_s, shown) in [(public - 60, None), (public, Some(seed))] {
            database.execute("UPDATE service_time SET served_s = ?1", [now_s])?;
            let store = open(&folder)?;
            let published = store.seed_keys().published(match_id, Instant::now())?;
            assert_eq!(published, shown);
            store.shutdown().await?;
        }
    }
    Ok(())
}

#[tokio::test]
async fn a_refused_key_serves_and_is_written_later() -> TestResult {
    let folder = Folder::new()?;
    open(&folder)?.shutdown().await?;
    let database = Connection::open(folder.database())?;
    let mut seeds = Vec::new();
    for is_repaired in [true, false] {
        database.execute_batch(REFUSED)?;
        let store = open(&folder)?;
        assert!(store.is_stale());
        let keys = store.seed_keys();
        let started = keys.start_match(MatchOrigin::Queue, Instant::now())?;
        assert_eq!(dates_of(&database, started.0)?, None);
        if is_repaired {
            database.execute_batch("DROP TRIGGER refuse")?;
            let written = || matches!(dates_of(&database, started.0), Ok(Some(_)));
            wait_until(written).await?;
            wait_until(|| !store.is_stale()).await?;
        }
        store.shutdown().await?;
        seeds.push(started);
    }
    database.execute_batch("DROP TRIGGER refuse; UPDATE service_time SET served_s = 1000000;")?;
    let store = open(&folder)?;
    for ((match_id, seed), proof) in seeds.into_iter().zip([true, false]) {
        let published = store.seed_keys().published(match_id, Instant::now())?;
        assert_eq!(published, proof.then_some(seed));
    }
    store.shutdown().await?;
    Ok(())
}
