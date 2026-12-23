mod common;

use std::collections::BTreeMap;
use std::net::SocketAddr;
use std::time::Duration;

use common::{Folder, PATIENCE, TestResult, start};
use playdqmj1_core::proto::{
    KeyId, League, MatchEndReason, SEED_LEN, SignatureAlgorithm, seed_commitment,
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

    let database = rusqlite::Connection::open(folder.database())?;
    let waits = "SELECT public_from_s - unixepoch() FROM match_seeds WHERE match_id = 1";
    let wait: i64 = database.query_row(waits, [], |row| row.get(0))?;
    assert!((86_390..=86_401).contains(&wait), "{wait}");
    for (match_id, delay_s) in [(1, -1), (2, 3_600), (3, YEAR_S)] {
        database.execute(
            "UPDATE match_seeds SET public_from_s = unixepoch() + ?2 WHERE match_id = ?1",
            [match_id, delay_s],
        )?;
    }
    drop(database);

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
