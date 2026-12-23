mod common;

use std::collections::BTreeMap;
use std::net::SocketAddr;
use std::time::Duration;

use common::client::{Client, private_match, ranked_match};
use common::{Folder, PATIENCE, STURDY, StoredSeed, TestResult, start, team};
use playdqmj1_core::proto::{
    ClientMessage, KeyId, League, MatchEndReason, SEED_LEN, SignatureAlgorithm, seed_commitment,
    verify_seed,
};
use playdqmj1_server::storage::{MatchRecord, MatchSeed, PlayerUpsert};
use playdqmj1_server::{ServerInstance, StorageLocation};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio::time::timeout;

const SEED: [u8; SEED_LEN] = [0xA7; SEED_LEN];
const YEAR_S: i64 = 365 * 86_400;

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

async fn open(folder: &Folder) -> TestResult<ServerInstance> {
    start(|config| {
        config.storage = StorageLocation::File(folder.database());
        config.db_batch_ms = 1;
        config.db_recovery_ms = 5;
    })
    .await
}

fn result(match_id: u64) -> MatchRecord {
    let alg = SignatureAlgorithm::Ed25519;
    MatchRecord {
        match_id,
        league: League::Vanilla,
        players: [1, 2].map(|seed| PlayerUpsert {
            key_id: KeyId::derive(alg, &[seed; 32]),
            public_key: [seed; 32],
            alg,
            nickname: format!("P{seed}"),
            seen_at_s: 1_750_000_000,
        }),
        winner_side: 0,
        end_reason: MatchEndReason::Knockout,
        turns: 1,
        winning_species: [Some(1), None, None],
        finished_at_s: 1_750_000_000,
        seed: MatchSeed(SEED),
    }
}

fn stored(folder: &Folder, match_id: u64) -> TestResult<StoredSeed> {
    let seed = folder.seed_of(match_id)?;
    Ok(seed.ok_or_else(|| format!("no seed of the match {match_id}"))?)
}

async fn wait_for_clock(folder: &Folder, server: &ServerInstance) -> TestResult {
    let marker = u64::from(u32::MAX);
    let storage = server.storage();
    storage.try_record_seed(marker, MatchSeed(SEED), false)?;
    storage.flush().await?;
    folder.delay_seed(marker, -1)?;
    wait_for_seed(server.local_addr(), marker).await?;
    Ok(())
}

async fn wait_for_seed(addr: SocketAddr, match_id: u64) -> TestResult<Answer> {
    timeout(PATIENCE, async {
        loop {
            let answer = ask(addr, "GET", &path(match_id), "").await?;
            if answer.status == 200 {
                return Ok(answer);
            }
            assert_eq!(answer.status, 404);
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await?
}

#[tokio::test]
async fn a_seed_is_served_once_public_and_never_hinted_before() -> TestResult {
    let folder = Folder::new()?;
    let server = open(&folder).await?;
    for match_id in 1..=4 {
        let stored = server.storage().try_record_match(result(match_id))?;
        stored.await?;
    }
    let fresh = ask(server.local_addr(), "GET", &path(1), "").await?;
    assert_eq!(fresh.status, 404);
    server.shutdown().await?;

    assert!(stored(&folder, 1)?.waits_a_day());
    for (match_id, wait_s) in [(1, -1), (2, 3_600), (3, YEAR_S)] {
        folder.delay_seed(match_id, wait_s)?;
    }

    let server = open(&folder).await?;
    let addr = server.local_addr();
    let public = wait_for_seed(addr, 1).await?;
    let expected = serde_json::json!({
        "matchId": 1,
        "seed": "a7".repeat(SEED_LEN),
        "commitment": seed_commitment(1, &SEED).map(|b| format!("{b:02x}")).concat(),
    });
    let document: serde_json::Value = serde_json::from_str(&public.body)?;
    assert_eq!(document, expected);
    let spec = ask(addr, "GET", "/api/v1/openapi.json", "").await?;
    let mut schema: serde_json::Value = serde_json::from_str(&spec.body)?;
    schema["$ref"] = "#/components/schemas/MatchSeed".into();
    jsonschema::draft202012::validate(&schema, &document).map_err(|err| err.to_string())?;
    let known = format!("If-None-Match: {}\r\n", public.headers["etag"]);
    let unchanged = ask(addr, "GET", &path(1), &known).await?;
    assert_eq!((unchanged.status, unchanged.body), (304, String::new()));

    for method in ["GET", "HEAD"] {
        for headers in ["", "If-None-Match: *\r\n"] {
            let unknown = ask(addr, method, "/api/v1/unknown", headers).await?;
            assert_eq!(unknown.status, 404);
            for hidden in ["2", "3", "4", "99", "01", "x", "18446744073709551616"] {
                let answer = ask(addr, method, &path(hidden), headers).await?;
                assert_eq!(answer, unknown, "{method} {hidden}");
            }
        }
    }
    server.shutdown().await?;
    Ok(())
}

#[tokio::test]
async fn the_seeds_of_a_room_stay_withheld_until_it_closes() -> TestResult {
    let folder = Folder::new()?;
    let server = open(&folder).await?;
    let addr = server.local_addr();
    wait_for_clock(&folder, &server).await?;
    let (mut host, mut guest, _, first) = private_match(addr, [1, 2], team(STURDY)?).await?;
    forfeit(&mut host, &mut guest, first.match_id).await?;
    let again = ClientMessage::Rematch {
        match_id: first.match_id,
    };
    host.send(&again).await?;
    assert_eq!(guest.rematch_offered().await?, first.match_id);
    guest.send(&again).await?;
    let second = host.started().await?;
    guest.started().await?;
    forfeit(&mut host, &mut guest, second.match_id).await?;
    server.storage().flush().await?;
    for started in [&first, &second] {
        let kept = stored(&folder, started.match_id)?;
        assert!(kept.withheld);
        verify_seed(started.match_id, &kept.seed, &started.seed_commitment)?;
    }
    folder.delay_seed(first.match_id, -1)?;
    let withheld = ask(addr, "GET", &path(first.match_id), "").await?;
    assert_eq!(withheld.status, 404);
    guest.send(&ClientMessage::RoomLeave).await?;
    wait_for_seed(addr, first.match_id).await?;
    assert!(stored(&folder, second.match_id)?.waits_a_day());
    let recent = ask(addr, "GET", &path(second.match_id), "").await?;
    assert_eq!(recent, withheld);
    server.shutdown().await?;
    Ok(())
}

async fn forfeit(host: &mut Client, guest: &mut Client, match_id: u64) -> TestResult {
    host.send(&ClientMessage::Forfeit { match_id }).await?;
    for client in [host, guest] {
        assert_eq!(client.ended().await?.reason, MatchEndReason::Forfeit);
    }
    Ok(())
}

#[tokio::test]
async fn a_seed_withheld_by_a_former_service_waits_a_day_from_the_start() -> TestResult {
    let folder = Folder::new()?;
    let server = open(&folder).await?;
    let storage = server.storage();
    storage.try_record_seed(1, MatchSeed(SEED), true)?;
    storage.shutdown().await?;
    assert!(stored(&folder, 1)?.withheld);
    folder.delay_seed(1, -YEAR_S)?;
    let server = open(&folder).await?;
    wait_for_clock(&folder, &server).await?;
    assert!(stored(&folder, 1)?.waits_a_day());
    let answer = ask(server.local_addr(), "GET", &path(1), "").await?;
    assert_eq!(answer.status, 404);
    server.shutdown().await?;
    Ok(())
}

#[tokio::test]
async fn a_match_cancelled_by_a_stop_keeps_its_seed() -> TestResult {
    let folder = Folder::new()?;
    let server = open(&folder).await?;
    let addr = server.local_addr();
    wait_for_clock(&folder, &server).await?;
    let (mut host, _guest, _, private) = private_match(addr, [1, 2], team(STURDY)?).await?;
    let teams = [team(STURDY)?; 2];
    let (mut first, _second, ranked) = ranked_match(addr, [3, 4], teams).await?;
    server.shutdown().await?;
    for (client, started) in [(&mut host, private), (&mut first, ranked)] {
        client.notice().await?;
        assert_eq!(client.ended().await?.reason, MatchEndReason::Cancelled);
        let kept = stored(&folder, started.match_id)?;
        assert!(kept.waits_a_day(), "{}", kept.wait_s);
        verify_seed(started.match_id, &kept.seed, &started.seed_commitment)?;
    }
    let database = rusqlite::Connection::open(folder.database())?;
    let results: i64 = database.query_row("SELECT COUNT(*) FROM matches", [], |row| row.get(0))?;
    assert_eq!(results, 0);
    Ok(())
}

#[tokio::test]
async fn a_seed_leaves_the_storage_with_age_and_number() -> TestResult {
    const KEPT: u64 = 1_000_000;
    let folder = Folder::new()?;
    let server = open(&folder).await?;
    let storage = server.storage();
    for match_id in 1..=2 {
        storage.try_record_seed(match_id, MatchSeed(SEED), false)?;
    }
    server.shutdown().await?;
    for (match_id, days) in [(1, 91), (2, 89)] {
        folder.delay_seed(match_id, -days * 86_400)?;
    }
    let server = open(&folder).await?;
    wait_for_seed(server.local_addr(), 2).await?;
    timeout(PATIENCE, async {
        while folder.seed_of(1)?.is_some() {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        TestResult::Ok(())
    })
    .await??;
    server.shutdown().await?;

    let database = rusqlite::Connection::open(folder.database())?;
    database.execute(
        "WITH RECURSIVE played(id) AS (SELECT 2 UNION ALL SELECT id + 1 FROM played WHERE id < ?1)
         INSERT OR IGNORE INTO match_seeds SELECT id, zeroblob(32), unixepoch(), 0 FROM played",
        [i64::try_from(KEPT + 2)?],
    )?;
    drop(database);
    let server = open(&folder).await?;
    let storage = server.storage();
    storage.try_record_seed(KEPT + 3, MatchSeed(SEED), false)?;
    storage.flush().await?;
    assert_eq!(folder.seed_of(2)?, None);
    for kept in [3, KEPT + 3] {
        assert!(folder.seed_of(kept)?.is_some());
    }
    server.shutdown().await?;
    Ok(())
}
