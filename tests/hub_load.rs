mod common;

use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::time::{Duration, Instant};

use common::{TestWs, connect_and_auth, monster, recv_server, send_client, single_order};
use playdqmj1_core::proto::{
    BattleTeamSnapshot, ClientMessage, League, RoomCreate, RoomJoin, RoomRole, ServerMessage,
};
use playdqmj1_core::sim::ActionKind;
use playdqmj1_server::{LoadedRules, ServerConfig, ServerInstance, StorageLocation};
use tokio::task::JoinSet;

type BenchResult<T> = Result<T, Box<dyn std::error::Error + Send + Sync>>;

fn env_usize(name: &str, default: usize) -> usize {
    std::env::var(name)
        .ok()
        .and_then(|value| value.parse().ok())
        .unwrap_or(default)
}

fn load_config(matches: usize) -> ServerConfig {
    ServerConfig {
        admin_bind_addr: SocketAddr::from(([127, 0, 0, 1], 0)),
        bind_addr: SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0),
        storage: StorageLocation::InMemory,
        pow_difficulty: 4,
        db_batch_ms: 10,
        max_connections: matches * 2 + 16,
        max_per_ip: matches * 2 + 16,
        max_rooms: matches + 16,
        max_frames_per_sec: 100_000,
        frame_burst: 100_000,
        ..ServerConfig::default()
    }
}

fn seed(index: usize) -> [u8; 32] {
    let mut seed = [7u8; 32];
    seed[..8].copy_from_slice(&(index as u64 + 1).to_le_bytes());
    seed
}

fn sturdy_team() -> BenchResult<BattleTeamSnapshot> {
    Ok(BattleTeamSnapshot::new(&[monster(9_999, 1, 9_999, 50)])?)
}

async fn expect_turn(ws: &mut TestWs) -> BenchResult<()> {
    match recv_server(ws).await {
        Ok(ServerMessage::TurnResolved(_)) => Ok(()),
        Ok(other) => Err(format!("expected TurnResolved, got {other:?}").into()),
        Err(err) => Err(err.to_string().into()),
    }
}

async fn open_match(addr: SocketAddr, index: usize) -> BenchResult<(TestWs, TestWs, u64)> {
    let team = sturdy_team()?;
    let (mut host, _, _) = connect_and_auth(addr, seed(2 * index), "Host")
        .await
        .map_err(|err| err.to_string())?;
    let (mut guest, _, _) = connect_and_auth(addr, seed(2 * index + 1), "Guest")
        .await
        .map_err(|err| err.to_string())?;
    let create = ClientMessage::RoomCreate(RoomCreate {
        league: League::Untested,
        allow_spectators: false,
        team,
    });
    send_client(&mut host, &create)
        .await
        .map_err(|err| err.to_string())?;
    let room = match recv_server(&mut host)
        .await
        .map_err(|err| err.to_string())?
    {
        ServerMessage::RoomCreated(room) => room,
        other => return Err(format!("expected RoomCreated, got {other:?}").into()),
    };
    let join = ClientMessage::RoomJoin(RoomJoin {
        code: room.code,
        role: RoomRole::Player,
        team: Some(team),
    });
    send_client(&mut guest, &join)
        .await
        .map_err(|err| err.to_string())?;
    let Ok(ServerMessage::MatchStarted(started)) = recv_server(&mut host).await else {
        return Err("expected MatchStarted for the host".into());
    };
    let Ok(ServerMessage::MatchStarted(_)) = recv_server(&mut guest).await else {
        return Err("expected MatchStarted for the guest".into());
    };
    Ok((host, guest, started.match_id))
}

async fn play_turns(
    (mut host, mut guest, match_id): (TestWs, TestWs, u64),
    turns: u16,
) -> BenchResult<Vec<Duration>> {
    let mut latencies = Vec::with_capacity(usize::from(turns));
    for turn in 0..turns {
        let host_order = single_order(match_id, turn, 0, 4, ActionKind::Attack);
        let guest_order = single_order(match_id, turn, 4, 0, ActionKind::Attack);
        send_client(&mut host, &host_order)
            .await
            .map_err(|err| err.to_string())?;
        let sent = Instant::now();
        send_client(&mut guest, &guest_order)
            .await
            .map_err(|err| err.to_string())?;
        expect_turn(&mut host).await?;
        latencies.push(sent.elapsed());
        expect_turn(&mut guest).await?;
    }
    Ok(latencies)
}

fn percentile(sorted: &[Duration], per_mille: usize) -> Duration {
    let index = (sorted.len().saturating_sub(1) * per_mille) / 1000;
    sorted.get(index).copied().unwrap_or_default()
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "load bench, run with --release -- --ignored --nocapture"]
async fn concurrent_matches_resolve_turns_under_load() -> BenchResult<()> {
    let matches = env_usize("HUB_LOAD_MATCHES", 200);
    let turns = u16::try_from(env_usize("HUB_LOAD_TURNS", 100).min(199))?;
    let server = ServerInstance::start(load_config(matches), LoadedRules::synthetic()?).await?;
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
