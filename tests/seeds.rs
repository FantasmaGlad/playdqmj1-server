mod common;

use std::collections::BTreeMap;
use std::net::SocketAddr;
use std::time::{Duration, Instant};

use common::{Folder, PATIENCE, TestResult, start, wait_until};
use playdqmj1_core::proto::seed_commitment;
use playdqmj1_server::StorageLocation;
use playdqmj1_server::storage::writer::WriterTiming;
use playdqmj1_server::storage::{LongestPlay, MatchOrigin, StorageHandle};
use rusqlite::{Connection, OptionalExtension};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio::time::timeout;

const LONGEST_S: [i64; 2] = [9_000, 144_960];
const REFUSED: &str = "CREATE TRIGGER refuse BEFORE INSERT ON seed_keys
     BEGIN SELECT RAISE(ABORT, 'refused'); END;";

#[derive(Debug, PartialEq, Eq)]
struct Answer {
    status: u16,
    headers: BTreeMap<String, String>,
    body: String,
}

async fn ask(addr: SocketAddr, method: &str, path: &str, headers: &str) -> TestResult<Answer> {
    let mut tcp = TcpStream::connect(addr).await?;
    let request = format!("{method} {path} HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n");
    tcp.write_all(format!("{request}{headers}\r\n").as_bytes())
        .await?;
    let mut raw = String::new();
    timeout(PATIENCE, tcp.take(131_072).read_to_string(&mut raw)).await??;
    let (head, body) = raw.split_once("\r\n\r\n").ok_or("invalid HTTP")?;
    let mut lines = head.lines();
    let status = lines
        .next()
        .and_then(|line| line.split(' ').nth(1))
        .ok_or("missing status")?;
    let headers = lines
        .filter_map(|line| line.split_once(": "))
        .filter(|(name, _)| !["date", "ratelimit"].contains(name))
        .map(|(name, value)| (name.to_owned(), value.to_owned()))
        .collect();
    Ok(Answer {
        status: status.parse()?,
        headers,
        body: body.to_owned(),
    })
}

fn path(match_id: impl std::fmt::Display) -> String {
    format!("/api/v1/matches/{match_id}/seed")
}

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

#[tokio::test]
async fn a_seed_is_served_once_public_and_never_hinted_before() -> TestResult {
    let folder = Folder::new()?;
    let store = open(&folder)?;
    let keys = store.seed_keys();
    let (queued, seed) = keys.start_match(MatchOrigin::Queue, Instant::now())?;
    let (in_room, _) = keys.start_match(MatchOrigin::Room, Instant::now())?;
    store.shutdown().await?;
    let database = Connection::open(folder.database())?;
    let [public, _] = dates_of(&database, queued)?.ok_or("dates")?;
    database.execute("UPDATE service_time SET served_s = ?1", [public])?;

    let storage = StorageLocation::File(folder.database());
    let server = start(|config| config.storage = storage).await?;
    let addr = server.local_addr();
    let shown = ask(addr, "GET", &path(queued), "").await?;
    assert_eq!(shown.status, 200);
    let document: serde_json::Value = serde_json::from_str(&shown.body)?;
    let hex = |bytes: [u8; 32]| bytes.map(|byte| format!("{byte:02x}")).concat();
    let expected = serde_json::json!({
        "matchId": queued,
        "seed": hex(seed),
        "commitment": hex(seed_commitment(queued, &seed)),
    });
    assert_eq!(document, expected);
    let spec = ask(addr, "GET", "/api/v1/openapi.json", "").await?;
    let mut schema: serde_json::Value = serde_json::from_str(&spec.body)?;
    schema["$ref"] = "#/components/schemas/MatchSeed".into();
    jsonschema::draft202012::validate(&schema, &document).map_err(|err| err.to_string())?;
    let known = format!("If-None-Match: {}\r\n", shown.headers["etag"]);
    let unchanged = ask(addr, "GET", &path(queued), &known).await?;
    assert_eq!((unchanged.status, unchanged.body), (304, String::new()));
    let never_played = ask(addr, "GET", &path(queued + 200), "").await?;
    assert_eq!(never_played.status, 200);

    let running = server.storage().seed_keys();
    let (running, _) = running.start_match(MatchOrigin::Queue, Instant::now())?;
    let unknown_hour = queued - (1 << 22);
    let hidden = [
        in_room,
        in_room + 200,
        running,
        running + 200,
        unknown_hour,
        5,
    ];
    let hidden = hidden.map(|number| number.to_string());
    let malformed = ["01", "x", "18446744073709551616"].map(str::to_owned);
    for method in ["GET", "HEAD"] {
        for headers in ["", "If-None-Match: *\r\n"] {
            let unknown = ask(addr, method, "/api/v1/unknown", headers).await?;
            assert_eq!(unknown.status, 404);
            for number in hidden.iter().chain(&malformed) {
                let answer = ask(addr, method, &path(number), headers).await?;
                assert_eq!(answer, unknown, "{method} {number}");
            }
        }
    }
    server.shutdown().await?;
    Ok(())
}

#[tokio::test]
async fn the_dates_of_the_keys_follow_the_settings_of_the_server() -> TestResult {
    let folder = Folder::new()?;
    let storage = StorageLocation::File(folder.database());
    let server = start(|config| {
        config.storage = storage;
        config.turn_timeout_secs = 10;
        config.rematch_timeout_secs = 5;
    })
    .await?;
    let keys = server.storage().seed_keys();
    let (match_id, _) = keys.start_match(MatchOrigin::Queue, Instant::now())?;
    let database = Connection::open(folder.database())?;
    let longest = [200 * 10, 16 * (200 * 10 + 5)];
    let expected = longest.map(|longest| 3_600 + longest + 86_400);
    assert_eq!(dates_of(&database, match_id)?, Some(expected));
    server.shutdown().await?;
    Ok(())
}
