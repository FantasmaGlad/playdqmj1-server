#![cfg(target_os = "linux")]

mod common;

use std::io::{BufRead, BufReader, Read, Write};
use std::net::SocketAddr;
use std::path::Path;
use std::process::{Child, ChildStdout, Command, ExitStatus, Stdio};
use std::time::{Duration, Instant};

use common::client::Client;
use common::{Folder, TestResult, attack, start, team};
use playdqmj1_core::proto::{ClientMessage, League};
use playdqmj1_server::StorageLocation;
use tokio::task::JoinSet;

const TIRELESS: [u16; 4] = [9_999, 1, 999, 50];
const CONNECTIONS: &str = "16 64 256 1000 2000";
const LOGINS_AT_ONCE: usize = 64;
const LONGEST_MATCH: usize = 199;
const TICKS_PER_SECOND: f64 = 100.0;
const SERVED_DATABASE: &str = "HUB_LOAD_DATABASE";
const DESCRIPTORS_RAISED: &str = "HUB_LOAD_DESCRIPTORS_RAISED";
const RAISE_DESCRIPTORS: &str = "ulimit -n \"$(ulimit -Hn)\" && exec \"$0\" \"$@\"";

type Pair = (Client, Client, u64);

fn bench(name: &str) -> TestResult<Command> {
    let mut command = Command::new("sh");
    command
        .args(["-c", RAISE_DESCRIPTORS])
        .arg(std::env::current_exe()?)
        .args(["--ignored", "--exact", "--nocapture", name]);
    Ok(command)
}

struct Server {
    process: Child,
    output: BufReader<ChildStdout>,
    address: SocketAddr,
}

struct Usage {
    resident_kib: u64,
    peak_kib: u64,
    processor_s: f64,
}

impl Server {
    fn spawn(database: &Path) -> TestResult<Self> {
        let mut process = bench("a_server_for_the_load")?
            .env(SERVED_DATABASE, database)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()?;
        let mut output = BufReader::new(process.stdout.take().ok_or("stdout")?);
        for line in output.by_ref().lines() {
            if let Some((_, address)) = line?.split_once("listening on ") {
                let address = address.parse()?;
                return Ok(Self {
                    process,
                    output,
                    address,
                });
            }
        }
        Err("the server never listened".into())
    }

    fn usage(&self) -> TestResult<Usage> {
        let folder = format!("/proc/{}", self.process.id());
        let status = std::fs::read_to_string(format!("{folder}/status"))?;
        let kib = |name: &str| -> TestResult<u64> {
            let mut lines = status.lines();
            let value = lines.find_map(|line| line.strip_prefix(name)?.strip_suffix("kB"));
            Ok(value.ok_or("memory")?.trim().parse()?)
        };
        let stat = std::fs::read_to_string(format!("{folder}/stat"))?;
        let (_, fields) = stat.rsplit_once(") ").ok_or("stat")?;
        let mut ticks = 0.0;
        for field in fields.split(' ').skip(11).take(2) {
            ticks += field.parse::<f64>()?;
        }
        Ok(Usage {
            resident_kib: kib("VmRSS:")?,
            peak_kib: kib("VmHWM:")?,
            processor_s: ticks / TICKS_PER_SECOND,
        })
    }

    fn stop(mut self) -> TestResult<ExitStatus> {
        drop(self.process.stdin.take());
        std::io::copy(&mut self.output, &mut std::io::sink())?;
        Ok(self.process.wait()?)
    }
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "serves the load bench, which starts it in a process of its own"]
async fn a_server_for_the_load() -> TestResult {
    let Some(database) = std::env::var_os(SERVED_DATABASE) else {
        return Ok(());
    };
    let server = start(|config| {
        config.storage = StorageLocation::File(database.into());
        config.max_connections = 1 << 16;
        config.max_tcp_connections = 1 << 16;
        config.max_per_ip = 1 << 16;
        config.max_matches = 1 << 15;
        config.max_frames_per_sec = 1_000_000;
        config.frame_burst = 1_000_000;
        config.turn_timeout_secs = 600;
    })
    .await?;
    println!("\nlistening on {}", server.local_addr());
    std::io::stdout().flush()?;
    tokio::task::spawn_blocking(|| std::io::stdin().read_to_end(&mut Vec::new())).await??;
    server.shutdown().await?;
    Ok(())
}

fn seed(index: usize) -> [u8; 32] {
    let mut seed = [7u8; 32];
    seed[..8].copy_from_slice(&(index as u64 + 1).to_le_bytes());
    seed
}

async fn log_in(address: SocketAddr, connections: usize) -> TestResult<Vec<Client>> {
    let mut clients = Vec::with_capacity(connections);
    let mut opening = JoinSet::new();
    let mut next = 0;
    while clients.len() < connections {
        while next < connections && opening.len() < LOGINS_AT_ONCE {
            let key = seed(next);
            opening.spawn(async move { Client::connect_with(address, key, "Load").await });
            next += 1;
        }
        clients.push(opening.join_next().await.ok_or("login")???);
    }
    Ok(clients)
}

async fn pair_up(clients: Vec<Client>) -> TestResult<Vec<Pair>> {
    let team = team(TIRELESS)?;
    let mut pairs = Vec::with_capacity(clients.len() / 2);
    let mut clients = clients.into_iter();
    while let (Some(mut first), Some(mut second)) = (clients.next(), clients.next()) {
        first.wait_in_queue(League::Untested, team).await?;
        second.join_queue(League::Untested, team).await?;
        let match_id = first.started().await?.match_id;
        second.started().await?;
        pairs.push((first, second, match_id));
    }
    Ok(pairs)
}

async fn play_turns(pair: Pair, turns: u16) -> TestResult<(Pair, Vec<Duration>)> {
    let (mut first, mut second, match_id) = pair;
    let mut latencies = Vec::with_capacity(usize::from(turns));
    for turn in 0..turns {
        first.send(&attack(match_id, turn, 0)?).await?;
        let sent = Instant::now();
        second.send(&attack(match_id, turn, 1)?).await?;
        first.orders_accepted().await?;
        first.turn().await?;
        latencies.push(sent.elapsed());
        second.orders_accepted().await?;
        second.turn().await?;
    }
    Ok(((first, second, match_id), latencies))
}

async fn end(pair: Pair) -> TestResult {
    let (mut first, mut second, match_id) = pair;
    second.send(&ClientMessage::Forfeit { match_id }).await?;
    for player in [&mut first, &mut second] {
        assert!(player.ended().await?.ratings.is_some());
    }
    Ok(())
}

fn percentile(sorted: &[Duration], per_mille: usize) -> u128 {
    let index = (sorted.len().saturating_sub(1) * per_mille) / 1000;
    sorted.get(index).map_or(0, Duration::as_micros)
}

fn per_second(count: usize, elapsed: f64) -> f64 {
    u32::try_from(count).map_or(f64::NAN, f64::from) / elapsed
}

async fn measure(connections: usize, turns: u16) -> TestResult {
    let folder = Folder::new()?;
    let server = Server::spawn(&folder.database())?;
    let idle = server.usage()?;
    let opened = Instant::now();
    let clients = log_in(server.address, connections).await?;
    let logins = opened.elapsed().as_secs_f64();
    let connected = server.usage()?;
    let pairs = pair_up(clients).await?;
    let matches = pairs.len();
    let before = server.usage()?;
    let started = Instant::now();
    let mut playing = JoinSet::new();
    for pair in pairs {
        playing.spawn(play_turns(pair, turns));
    }
    let mut latencies = Vec::with_capacity(matches * usize::from(turns));
    let mut over = Vec::with_capacity(matches);
    while let Some(played) = playing.join_next().await {
        let (pair, measured) = played??;
        latencies.extend(measured);
        over.push(pair);
    }
    let elapsed = started.elapsed().as_secs_f64();
    let after = server.usage()?;
    let ended = Instant::now();
    let mut ending = JoinSet::new();
    for pair in over {
        ending.spawn(end(pair));
    }
    while let Some(result) = ending.join_next().await {
        result??;
    }
    let results = ended.elapsed().as_secs_f64();
    latencies.sort_unstable();
    let resolved = latencies.len();
    assert_eq!(resolved, matches * usize::from(turns));
    println!(
        "hub_load connections={connections} matches={matches} turns={resolved} \
         turns_per_s={:.0} turns_per_cpu_s={:.0} p50_us={} p99_us={} max_us={} \
         logins_per_s={:.0} results_per_s={:.0} idle_kib={} connected_kib={} playing_kib={} peak_kib={}",
        per_second(resolved, elapsed),
        per_second(resolved, after.processor_s - before.processor_s),
        percentile(&latencies, 500),
        percentile(&latencies, 990),
        percentile(&latencies, 1_000),
        per_second(connections, logins),
        per_second(matches, results),
        idle.resident_kib,
        connected.resident_kib,
        after.resident_kib,
        server.usage()?.peak_kib,
    );
    assert!(server.stop()?.success());
    Ok(())
}

fn setting(name: &str, default: &str) -> TestResult<Vec<usize>> {
    let chosen = std::env::var(name).unwrap_or_else(|_| default.to_owned());
    let values = chosen.split_whitespace().map(str::parse);
    Ok(values.collect::<Result<_, _>>()?)
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "load bench, run with --release -- --ignored --nocapture"]
async fn concurrent_matches_resolve_turns_under_load() -> TestResult {
    if std::env::var_os(DESCRIPTORS_RAISED).is_none() {
        let mut raised = bench("concurrent_matches_resolve_turns_under_load")?;
        assert!(raised.env(DESCRIPTORS_RAISED, "1").status()?.success());
        return Ok(());
    }
    let turns = setting("HUB_LOAD_TURNS", "100")?;
    let turns = turns.first().copied().unwrap_or_default();
    let turns = u16::try_from(turns.clamp(1, LONGEST_MATCH))?;
    for connections in setting("HUB_LOAD_CONNECTIONS", CONNECTIONS)? {
        measure(connections, turns).await?;
    }
    Ok(())
}
