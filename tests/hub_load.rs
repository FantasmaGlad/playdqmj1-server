mod common;

use std::net::SocketAddr;
use std::time::{Duration, Instant};

use common::client::{Client, meet};
use common::{TestResult, attack, start, team};
use tokio::task::JoinSet;

const TIRELESS: [u16; 4] = [9_999, 1, 999, 50];

fn env_usize(name: &str, default: usize) -> usize {
    std::env::var(name)
        .ok()
        .and_then(|value| value.parse().ok())
        .unwrap_or(default)
}

fn seed(index: usize) -> [u8; 32] {
    let mut seed = [7u8; 32];
    seed[..8].copy_from_slice(&(index as u64 + 1).to_le_bytes());
    seed
}

async fn open_match(addr: SocketAddr, index: usize) -> TestResult<(Client, Client, u64)> {
    let mut host = Client::connect_with(addr, seed(2 * index), "Host").await?;
    let mut guest = Client::connect_with(addr, seed(2 * index + 1), "Guest").await?;
    let (_, started) = meet(&mut host, &mut guest, team(TIRELESS)?).await?;
    Ok((host, guest, started.match_id))
}

async fn play_turns(
    (mut host, mut guest, match_id): (Client, Client, u64),
    turns: u16,
) -> TestResult<Vec<Duration>> {
    let mut latencies = Vec::with_capacity(usize::from(turns));
    for turn in 0..turns {
        host.send(&attack(match_id, turn, 0)?).await?;
        let sent = Instant::now();
        guest.send(&attack(match_id, turn, 1)?).await?;
        host.orders_accepted().await?;
        host.turn().await?;
        latencies.push(sent.elapsed());
        guest.orders_accepted().await?;
        guest.turn().await?;
    }
    Ok(latencies)
}

fn percentile(sorted: &[Duration], per_mille: usize) -> Duration {
    let index = (sorted.len().saturating_sub(1) * per_mille) / 1000;
    sorted.get(index).copied().unwrap_or_default()
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "load bench, run with --release -- --ignored --nocapture"]
async fn concurrent_matches_resolve_turns_under_load() -> TestResult {
    let matches = env_usize("HUB_LOAD_MATCHES", 200);
    let turns = u16::try_from(env_usize("HUB_LOAD_TURNS", 100).min(199))?;
    let server = start(|config| {
        config.max_connections = matches * 2 + 16;
        config.max_per_ip = matches * 2 + 16;
        config.max_rooms = matches + 16;
        config.max_matches = matches + 16;
        config.max_frames_per_sec = 100_000;
        config.frame_burst = 100_000;
    })
    .await?;
    let addr = server.local_addr();

    let mut opening = JoinSet::new();
    for index in 0..matches {
        opening.spawn(open_match(addr, index));
    }
    let mut pairs = Vec::with_capacity(matches);
    while let Some(pair) = opening.join_next().await {
        pairs.push(pair??);
    }

    let started = Instant::now();
    let mut playing = JoinSet::new();
    for pair in pairs {
        playing.spawn(play_turns(pair, turns));
    }
    let mut latencies = Vec::with_capacity(matches * usize::from(turns));
    while let Some(result) = playing.join_next().await {
        latencies.extend(result??);
    }
    let elapsed = started.elapsed();
    latencies.sort_unstable();

    let resolved = latencies.len();
    assert_eq!(resolved, matches * usize::from(turns));
    println!(
        "hub_load matches={matches} turns={turns} resolved={resolved} elapsed_ms={} turns_per_s={} p50_us={} p99_us={} max_us={}",
        elapsed.as_millis(),
        u128::try_from(resolved)? * 1_000_000 / elapsed.as_micros().max(1),
        percentile(&latencies, 500).as_micros(),
        percentile(&latencies, 990).as_micros(),
        latencies.last().copied().unwrap_or_default().as_micros(),
    );
    server.shutdown().await?;
    Ok(())
}
