mod common;

use common::TestResult;
use std::net::SocketAddr;
use std::time::Duration;

use playdqmj1_server::proto::{KeyId, League, MatchEndReason, SignatureAlgorithm};
use playdqmj1_server::storage::{MatchRecord, PlayerUpsert};
use playdqmj1_server::{ServerConfig, ServerInstance};
use serde_json::Value;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio::time::timeout;

fn config() -> ServerConfig {
    ServerConfig {
        db_recovery_ms: 3_600_000,
        ..common::test_config()
    }
}

struct Reply {
    status: u16,
    headers: String,
    body: String,
}

impl Reply {
    fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .lines()
            .filter_map(|l| l.split_once(':'))
            .find(|(key, _)| key.eq_ignore_ascii_case(name))
            .map(|(_, value)| value.trim())
    }

    fn json(&self) -> TestResult<Value> {
        Ok(serde_json::from_str(&self.body)?)
    }

    fn validate(&self, spec: &Value, path: &str) -> TestResult<Value> {
        let mut entry = &spec["paths"][path]["get"]["responses"][self.status.to_string()];
        if let Some(reference) = entry["$ref"].as_str() {
            entry = spec
                .pointer(reference.trim_start_matches('#'))
                .ok_or("response reference")?;
        }
        let mime = self.header("content-type").ok_or("content type")?;
        let mut schema = entry["content"][mime]["schema"].clone();
        assert!(schema.is_object(), "{path} {} {mime}", self.status);
        schema["components"] = spec["components"].clone();
        let validator = jsonschema::draft202012::options()
            .should_validate_formats(true)
            .build(&schema)?;
        let data = self.json()?;
        validator.validate(&data).map_err(|e| e.to_string())?;
        Ok(data)
    }
}

async fn request(addr: SocketAddr, method: &str, path: &str, headers: &str) -> TestResult<Reply> {
    let mut tcp = TcpStream::connect(addr).await?;
    let message = format!(
        "{method} {path} HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n{headers}\r\n"
    );
    tcp.write_all(message.as_bytes()).await?;
    let mut raw = String::new();
    timeout(
        Duration::from_secs(5),
        tcp.take(131_072).read_to_string(&mut raw),
    )
    .await??;
    let (head, body) = raw.split_once("\r\n\r\n").ok_or("invalid HTTP")?;
    let status = head
        .split_whitespace()
        .nth(1)
        .ok_or("missing status")?
        .parse()?;
    Ok(Reply {
        status,
        headers: head.to_string(),
        body: body.to_string(),
    })
}

fn assert_cross_origin(reply: &Reply) {
    assert_eq!(reply.header("access-control-allow-origin"), Some("*"));
    assert_eq!(
        reply.header("access-control-expose-headers"),
        Some("ETag, RateLimit, RateLimit-Policy, Retry-After")
    );
    assert!(reply.header("access-control-allow-credentials").is_none());
}

async fn get(addr: SocketAddr, path: &str) -> TestResult<Reply> {
    request(addr, "GET", path, "").await
}

async fn spec(addr: SocketAddr) -> TestResult<Value> {
    let path = "/api/v1/openapi.json";
    let res = get(addr, path).await?;
    let schema = res.json()?;
    assert_eq!(schema["openapi"], "3.1.0");
    res.validate(&schema, path)?;
    for name in ["Leaderboard", "Statistics", "Status"] {
        let updated = &schema["components"]["schemas"][name]["properties"]["updatedAt"];
        let meaning = updated["description"].as_str().unwrap_or_default();
        assert!(meaning.starts_with("Time of the last change "), "{name}");
    }
    Ok(schema)
}

#[tokio::test]
async fn public_contract_caches_and_separates_admin_routes() -> TestResult {
    let server = ServerInstance::start(config(), common::rules()?).await?;
    let addr = server.local_addr();
    let admin = server.admin_addr();
    let schema = spec(addr).await?;
    let mut validators = Vec::new();
    for path in [
        "/api/v1/",
        "/api/v1/openapi.json",
        "/api/v1/replays",
        "/api/v1/stats",
        "/api/v1/status",
        "/api/v1/leaderboards?league=untested",
    ] {
        let res = get(addr, path).await?;
        assert_eq!(res.status, 200);
        let base = path.split('?').next().ok_or("missing path")?;
        res.validate(&schema, base)?;
        assert!(
            res.header("cache-control")
                .is_some_and(|h| h.starts_with("public"))
        );
        assert!(res.header("ratelimit").is_none());
        assert!(res.header("ratelimit-policy").is_some());
        assert_cross_origin(&res);
        let etag = res.header("etag").ok_or("missing ETag")?;
        validators.push((path, etag.to_owned()));
        let head = request(addr, "HEAD", path, "").await?;
        assert_eq!(head.status, 200);
        assert_eq!(head.body, "");
        let internal = get(admin, path).await?;
        assert_eq!(internal.status, 404);
        assert!(internal.header("access-control-allow-origin").is_none());
    }
    tokio::time::sleep(Duration::from_millis(1_100)).await;
    for (path, etag) in validators {
        let known = format!("If-None-Match: \"old\", W/{etag}\r\n");
        let conditional = request(addr, "GET", path, &known).await?;
        assert_eq!(conditional.status, 304, "{path}");
        assert_eq!(conditional.header("etag"), Some(etag.as_str()));
        assert_eq!(conditional.body, "");
        assert_cross_origin(&conditional);
    }
    for path in ["/healthz", "/readyz", "/metrics"] {
        assert_eq!(get(addr, path).await?.status, 404);
        let internal = get(admin, path).await?;
        assert_eq!(internal.status, 200);
        assert!(internal.header("access-control-allow-origin").is_none());
    }
    let metrics = get(admin, "/metrics").await?;
    assert!(metrics.body.ends_with("# EOF\n"));
    assert!(
        metrics
            .header("content-type")
            .is_some_and(|v| v.starts_with("application/openmetrics-text"))
    );
    for name in [
        "playdqmj1_api_requests_total ",
        "playdqmj1_tcp_connections ",
        "playdqmj1_rejections_total{cause=\"tcp_capacity\"} 0",
        "playdqmj1_storage_commit_duration_seconds_count ",
        "playdqmj1_storage_publish_duration_seconds_bucket{le=\"+Inf\"} ",
    ] {
        assert!(metrics.body.contains(name), "{name}");
    }
    let build = concat!(
        "playdqmj1_build_info{version=\"",
        env!("CARGO_PKG_VERSION"),
        "\",revision=\""
    );
    assert!(metrics.body.contains(build));
    server.shutdown().await?;
    Ok(())
}

#[tokio::test]
async fn status_follows_online_players_and_validates_only_real_changes() -> TestResult {
    let server = ServerInstance::start(config(), common::rules()?).await?;
    let addr = server.local_addr();
    let quiet = get(addr, "/api/v1/status").await?;
    assert_eq!(quiet.json()?["playersOnline"], 0);
    let player = KeyId::derive(SignatureAlgorithm::Ed25519, &[1; 32]);
    let lease = server.limiter().try_acquire_key(player);
    assert!(lease.is_some());
    let busy = wait_for_status(addr, "playersOnline", 1.into()).await?;
    assert_ne!(busy.header("etag"), quiet.header("etag"));
    drop(lease);
    wait_for_status(addr, "playersOnline", 0.into()).await?;
    server.shutdown().await?;
    Ok(())
}

fn check_refusal(reply: &Reply, schema: &Value, path: &str, status: u16) -> TestResult {
    assert_eq!(reply.status, status);
    assert_eq!(
        reply.header("content-type"),
        Some("application/problem+json")
    );
    assert_eq!(reply.header("cache-control"), Some("private, no-store"));
    assert_cross_origin(reply);
    let problem = reply.validate(schema, path)?;
    assert_eq!(problem["status"], status);
    Ok(())
}

#[tokio::test]
async fn invalid_requests_are_private_problems() -> TestResult {
    let server = ServerInstance::start(config(), common::rules()?).await?;
    let addr = server.local_addr();
    let schema = spec(addr).await?;
    let path = "/api/v1/leaderboards";
    for (method, params, status) in [
        ("GET", "", 400),
        ("GET", "?league=other", 400),
        ("GET", "?league=vanilla&league=untested", 400),
        ("GET", "?league=vanilla&cursor=bad", 400),
        ("GET", "?league=vanilla&limit=501", 400),
        (
            "GET",
            "?league=vanilla&cursor=123456789012345678901234567890ab",
            409,
        ),
        ("POST", "", 405),
        ("GET", "/unknown", 404),
    ] {
        let reply = request(addr, method, &format!("{path}{params}"), "").await?;
        check_refusal(&reply, &schema, path, status)?;
    }
    for body in ["Content-Length: 1\r\n", "Transfer-Encoding: chunked\r\n"] {
        let reply = request(addr, "GET", "/api/v1/status", body).await?;
        check_refusal(&reply, &schema, "/api/v1/status", 413)?;
    }
    server.shutdown().await?;
    Ok(())
}

#[tokio::test]
async fn trusted_proxy_separates_http_and_ws_quotas() -> TestResult {
    let mut cfg = config();
    cfg.trusted_proxy = Some(cfg.bind_addr.ip());
    cfg.max_per_ip = 1;
    let server = ServerInstance::start(cfg, common::rules()?).await?;
    let addr = server.local_addr();
    let path = "/api/v1/status";
    let first = "X-Real-IP: 192.0.2.1\r\n";
    let second = "X-Real-IP: 192.0.2.2\r\n";
    assert_eq!(get(addr, path).await?.status, 400);
    for _ in 0..120 {
        assert_eq!(request(addr, "GET", path, first).await?.status, 200);
    }
    let limited = request(addr, "GET", path, first).await?;
    assert_eq!(limited.status, 429);
    assert!(
        limited
            .header("ratelimit")
            .is_some_and(|v| v.contains("a=0"))
    );
    assert!(limited.header("retry-after").is_some());
    assert_cross_origin(&limited);
    assert_eq!(request(addr, "GET", path, second).await?.status, 200);
    let spec = request(addr, "GET", "/api/v1/openapi.json", second)
        .await?
        .json()?;
    limited.validate(&spec, path)?;
    verify_websocket_pairs(addr).await?;
    let metrics = get(server.admin_addr(), "/metrics").await?;
    for rejection in [
        "{cause=\"websocket_client\"} 4",
        "{cause=\"websocket_capacity\"} 0",
        "{cause=\"websocket_invalid_address\"} 1",
        "{cause=\"http_client\"} 1",
        "{cause=\"http_invalid_address\"} 1",
    ] {
        let line = format!("playdqmj1_rejections_total{rejection}");
        assert!(metrics.body.contains(&line), "{line}");
    }
    server.shutdown().await?;
    Ok(())
}

async fn verify_websocket_pairs(addr: SocketAddr) -> TestResult {
    use tokio_tungstenite::{
        connect_async,
        tungstenite::{Error, client::IntoClientRequest},
    };
    let ws_request = |ip: &str| -> TestResult<_> {
        let mut req = format!("ws://{addr}/ws").into_client_request()?;
        req.headers_mut().insert("x-real-ip", ip.parse()?);
        Ok(req)
    };
    let unidentified = connect_async(format!("ws://{addr}/ws")).await;
    assert!(matches!(unidentified, Err(Error::Http(res)) if res.status() == 400));
    let mut open = Vec::new();
    for (first, same_client) in [
        ("192.0.2.1", "192.0.2.1"),
        ("192.0.2.2", "::ffff:192.0.2.2"),
        ("2001:db8:0:1::1", "2001:db8:0:1:ffff::2"),
        ("2001:db8:0:2::1", "2001:db8:0:2::2"),
    ] {
        open.push(connect_async(ws_request(first)?).await?);
        let duplicate = connect_async(ws_request(same_client)?).await;
        assert!(matches!(duplicate, Err(Error::Http(res)) if res.status() == 429));
    }
    Ok(())
}

async fn seed(server: &ServerInstance) -> TestResult<MatchRecord> {
    let storage = server.storage();
    let player = |i| PlayerUpsert {
        key_id: KeyId::derive(SignatureAlgorithm::Ed25519, &[i; 32]),
        public_key: [i; 32],
        alg: SignatureAlgorithm::Ed25519,
        nickname: format!("P{i}"),
        seen_at_s: 1_750_000_000,
    };
    for i in 1..=52 {
        storage.try_upsert_player(player(i))?;
    }
    let mut last = None;
    for i in 1..=51 {
        let record = MatchRecord {
            match_id: u64::from(i),
            league: League::Vanilla,
            players: [player(i), player(52)],
            winner_side: 0,
            end_reason: MatchEndReason::Knockout,
            turns: 4,
            finished_at_s: 1_750_000_001,
            winning_species: [Some(12), Some(7), None],
        };
        drop(storage.try_record_match(record.clone())?);
        last = Some(record);
    }
    storage.flush().await?;
    last.ok_or_else(|| "no match".into())
}

async fn wait_for_status(addr: SocketAddr, field: &str, expected: Value) -> TestResult<Reply> {
    timeout(Duration::from_secs(5), async {
        loop {
            let reply = get(addr, "/api/v1/status").await?;
            if reply.json()?[field] == expected {
                return Ok(reply);
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    })
    .await?
}

async fn wait_for_matches(addr: SocketAddr, expected: u64) -> TestResult<Reply> {
    timeout(Duration::from_secs(8), async {
        loop {
            let stats = get(addr, "/api/v1/stats").await?.json()?;
            if stats["vanilla"]["rankedMatches"] == expected {
                return get(addr, "/api/v1/leaderboards?league=vanilla").await;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    })
    .await?
}

#[tokio::test]
async fn confirmed_pages_survive_new_results_and_failures() -> TestResult {
    let mut cfg = config();
    cfg.db_batch_ms = 1;
    let server = ServerInstance::start(cfg, common::rules()?).await?;
    let addr = server.local_addr();
    let schema = spec(addr).await?;
    let path = "/api/v1/leaderboards";
    let mut record = seed(&server).await?;
    let first = wait_for_matches(addr, 51).await?;
    let page = first.validate(&schema, path)?;
    assert_eq!(page["items"].as_array().ok_or("items")?.len(), 50);
    assert_eq!(page["items"][0]["winningTeam"], serde_json::json!([12, 7]));
    let token = page["nextCursor"].as_str().ok_or("cursor")?;
    let next = format!("{path}?league=vanilla&cursor={token}");
    let original = get(addr, &next).await?;
    let data = original.validate(&schema, path)?;
    assert_eq!(data["items"][0]["rank"], 51);
    assert_eq!(data["items"][1]["rank"], 52);
    assert_eq!(data["nextCursor"], Value::Null);
    assert_eq!(
        get(addr, &next.replace("vanilla", "untested"))
            .await?
            .status,
        409
    );
    record.match_id += 1;
    server.storage().try_record_match(record.clone())?.await?;
    let second = wait_for_matches(addr, 52).await?;
    assert_ne!(second.header("etag"), first.header("etag"));
    assert_eq!(get(addr, &next).await?.body, original.body);
    let totals = get(addr, "/api/v1/stats")
        .await?
        .validate(&schema, "/api/v1/stats")?;
    assert_eq!(totals["vanilla"]["rankedPlayers"], 52);
    assert_eq!(totals["vanilla"]["rankedMatches"], 52);
    assert_eq!(totals["untested"]["rankedMatches"], 0);
    assert!(server.storage().try_record_match(record)?.await.is_err());
    server.storage().flush().await?;
    let stale = get(addr, &format!("{path}?league=vanilla")).await?;
    assert_eq!(stale.validate(&schema, path)?["stale"], true);
    assert_eq!(stale.header("cache-control"), Some("private, no-store"));
    assert_eq!(get(server.admin_addr(), "/readyz").await?.status, 503);
    let degraded = wait_for_status(addr, "status", "degraded".into()).await?;
    assert_eq!(degraded.header("cache-control"), Some("private, no-store"));
    assert_eq!(get(server.admin_addr(), "/healthz").await?.status, 200);
    server.shutdown().await?;
    Ok(())
}

#[tokio::test]
async fn failed_storage_command_recovers_readiness_while_idle() -> TestResult {
    let mut cfg = config();
    cfg.db_recovery_ms = 20;
    let server = ServerInstance::start(cfg, common::rules()?).await?;
    let admin = server.admin_addr();
    let record = seed(&server).await?;
    assert!(server.storage().try_record_match(record)?.await.is_err());
    timeout(Duration::from_secs(5), async {
        while get(admin, "/readyz").await?.status != 200 {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        TestResult::Ok(())
    })
    .await??;
    let board = get(server.local_addr(), "/api/v1/leaderboards?league=vanilla").await?;
    assert_eq!(board.json()?["stale"], false);
    assert!(
        board
            .header("cache-control")
            .is_some_and(|h| h.starts_with("public"))
    );
    server.shutdown().await?;
    Ok(())
}

#[tokio::test]
async fn returning_players_keep_the_edition_and_renames_keep_cursors() -> TestResult {
    let mut cfg = config();
    cfg.db_batch_ms = 1;
    let server = ServerInstance::start(cfg, common::rules()?).await?;
    let addr = server.local_addr();
    let ranked = |nickname: String| PlayerUpsert {
        key_id: KeyId::derive(SignatureAlgorithm::Ed25519, &[1; 32]),
        public_key: [1; 32],
        alg: SignatureAlgorithm::Ed25519,
        nickname,
        seen_at_s: 1_750_000_100,
    };
    seed(&server).await?;
    let first = wait_for_matches(addr, 51).await?;
    let edition = server.storage().snapshots().generation;
    for _ in 0..40 {
        server.storage().try_upsert_player(ranked("P1".into()))?;
        server.storage().flush().await?;
    }
    assert_eq!(server.storage().snapshots().generation, edition);
    let board = "/api/v1/leaderboards?league=vanilla";
    assert_eq!(get(addr, board).await?.header("etag"), first.header("etag"));
    let cursor = first.json()?["nextCursor"]
        .as_str()
        .ok_or("cursor")?
        .to_owned();
    for n in 0..60 {
        server
            .storage()
            .try_upsert_player(ranked(format!("N{n}")))?;
        server.storage().flush().await?;
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    let next = get(addr, &format!("{board}&cursor={cursor}")).await?;
    assert_eq!(next.status, 200);
    timeout(Duration::from_secs(8), async {
        while !get(addr, board).await?.body.contains("\"N59\"") {
            tokio::time::sleep(Duration::from_millis(200)).await;
        }
        TestResult::Ok(())
    })
    .await??;
    server.shutdown().await?;
    Ok(())
}
