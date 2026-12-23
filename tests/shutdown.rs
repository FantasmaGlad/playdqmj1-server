#![cfg(unix)]

mod common;

use std::io::{BufRead, BufReader};
use std::net::SocketAddr;
use std::process::{Child, ChildStdout, Command, Stdio};
use std::time::Duration;

use common::client::{Client, compete, fight, meet, private_match, ranked_match};
use common::{
    FRAGILE, Folder, PATIENCE, SERVER_NAME, STRONG, STURDY, TestResult, attack, metric, start, team,
};
use playdqmj1_core::proto::{
    ClientMessage, League, MatchEndReason, ProtocolErrorCode, verify_seed,
};
use playdqmj1_core::sim::BattleWinner;
use playdqmj1_server::StorageLocation;
use playdqmj1_server::auth::unix_timestamp_ms;
use tokio::time::timeout;
use tokio_tungstenite::tungstenite::protocol::frame::coding::CloseCode;

const STOP_LIMIT: Duration = Duration::from_secs(20);

struct Process {
    child: Child,
    log: BufReader<ChildStdout>,
}

impl Process {
    fn launch(folder: &Folder) -> TestResult<Self> {
        let mut child = Command::new(env!("CARGO_BIN_EXE_playdqmj1-server"))
            .env_clear()
            .args(["--server-name", SERVER_NAME])
            .args(["--bind", "127.0.0.1:0", "--admin-bind", "127.0.0.1:0"])
            .args(["--pow-difficulty", "4", "--drain-timeout", "0"])
            .arg("--data-dir")
            .arg(folder.path())
            .arg("--db")
            .arg(folder.database())
            .stdout(Stdio::piped())
            .spawn()?;
        let log = BufReader::new(child.stdout.take().ok_or("stdout")?);
        Ok(Self { child, log })
    }

    fn address(&mut self) -> TestResult<SocketAddr> {
        for line in (&mut self.log).lines() {
            let entry: serde_json::Value = serde_json::from_str(&line?)?;
            if let Some(address) = entry["fields"]["addr"].as_str() {
                return Ok(address.parse()?);
            }
        }
        Err("the server never listened".into())
    }

    fn terminate(&self) -> TestResult {
        let id = self.child.id().to_string();
        assert!(Command::new("kill").arg(id).status()?.success());
        Ok(())
    }
}

impl Drop for Process {
    fn drop(&mut self) {
        if let Err(err) = self.child.kill().and_then(|()| self.child.wait()) {
            eprintln!("server not stopped: {err}");
        }
    }
}

async fn assert_stopped(client: &mut Client) -> TestResult {
    let closed = client.closed().await?.ok_or("close frame")?;
    assert_eq!(closed.code, CloseCode::Away);
    assert_eq!(closed.reason.as_str(), "server stopping");
    Ok(())
}

#[derive(Debug, PartialEq, Eq)]
struct Written {
    matches: i64,
    ratings: Vec<[i64; 3]>,
}

fn written(folder: &Folder) -> TestResult<Written> {
    let database = rusqlite::Connection::open(folder.database())?;
    let matches = database.query_row("SELECT COUNT(*) FROM matches", [], |row| row.get(0))?;
    let ratings = database
        .prepare("SELECT rating, wins, losses FROM league_ratings ORDER BY rating")?
        .query_map([], |row| Ok([row.get(0)?, row.get(1)?, row.get(2)?]))?
        .collect::<Result<_, _>>()?;
    Ok(Written { matches, ratings })
}

fn one_result() -> Written {
    Written {
        matches: 1,
        ratings: vec![[984, 0, 1], [1_016, 1, 0]],
    }
}

async fn stop_during_three_matches(process: &mut Process, finish_one_first: bool) -> TestResult {
    let address = process.address()?;
    let mut players = Vec::new();
    for seed in 1..=8 {
        players.push(Client::connect(address, seed).await?);
    }
    let [a, b, c, d, host, guest, spectator, waiting] = players.as_mut_slice() else {
        return Err("eight players".into());
    };
    let teams = [team(STURDY)?; 2];
    if finish_one_first {
        let match_id = compete(a, b, teams).await?.match_id;
        b.send(&ClientMessage::Forfeit { match_id }).await?;
        for player in [&mut *a, &mut *b] {
            assert!(player.ended().await?.ratings.is_some());
        }
    }
    compete(a, b, teams).await?;
    let started = compete(c, d, teams).await?;
    c.give(&attack(started.match_id, 0, 0)?).await?;
    let (code, _) = meet(host, guest, teams[0]).await?;
    spectator.join_room(code, None).await?;
    spectator.started().await?;
    process.terminate()?;
    for player in [a, b, c, d, host, guest, spectator] {
        let end = player.ended().await?;
        assert_eq!((end.winner, end.ratings), (None, None));
        assert_eq!(end.reason, MatchEndReason::Cancelled);
        assert_stopped(player).await?;
    }
    assert_stopped(waiting).await?;
    assert!(process.child.wait()?.success());
    Ok(())
}

#[tokio::test]
async fn a_server_stopped_during_matches_writes_no_result() -> TestResult {
    let folder = Folder::new()?;
    folder.write_tables()?;
    for round in 0..6 {
        let mut process = Process::launch(&folder)?;
        let stopped = stop_during_three_matches(&mut process, round == 0);
        timeout(STOP_LIMIT, stopped).await??;
        assert_eq!(written(&folder)?, one_result(), "{round}");
    }
    Ok(())
}

#[tokio::test]
async fn a_stop_during_ten_ranked_matches_changes_no_rating() -> TestResult {
    let folder = Folder::new()?;
    let open = || {
        start(|config| {
            config.storage = StorageLocation::File(folder.database());
            config.max_per_ip = 64;
        })
    };
    let server = open().await?;
    let addr = server.local_addr();
    let teams = [team(STRONG)?, team(FRAGILE)?];
    let (mut winner, mut loser, rated) = ranked_match(addr, [1, 2], teams).await?;
    let match_id = rated.match_id;
    loser.send(&ClientMessage::Forfeit { match_id }).await?;
    assert!(loser.ended().await?.ratings.is_some());
    assert!(winner.ended().await?.ratings.is_some());
    drop((winner, loser));
    let mut players = Vec::new();
    for pair in 0..10 {
        let seeds = [2 * pair + 1, 2 * pair + 2];
        let teams = [team(STURDY)?; 2];
        let (mut first, mut second, started) = ranked_match(addr, seeds, teams).await?;
        if pair % 2 == 1 {
            first.give(&attack(started.match_id, 0, 0)?).await?;
        }
        if pair % 3 == 1 {
            second.give(&attack(started.match_id, 0, 1)?).await?;
        }
        if pair % 5 == 0 {
            drop(second);
            first.opponent().await?;
        } else {
            players.push(second);
        }
        players.push(first);
    }
    server.storage().flush().await?;
    let before = server.storage().snapshots().vanilla.entries.clone();
    assert_eq!(before.len(), 2);
    let stopping = tokio::spawn(server.shutdown());
    assert_eq!(players.len(), 18);
    for player in &mut players {
        let end = loop {
            match player.turn_or_end().await? {
                Ok(turn) => assert_eq!(turn.number, 0),
                Err(end) => break end,
            }
        };
        assert_eq!((end.winner, end.ratings), (None, None));
        assert_eq!(end.reason, MatchEndReason::Cancelled);
        assert_stopped(player).await?;
    }
    timeout(PATIENCE, stopping).await???;
    let server = open().await?;
    assert_eq!(server.storage().snapshots().vanilla.entries, before);
    server.shutdown().await?;
    assert_eq!(written(&folder)?.matches, 1);
    Ok(())
}

#[tokio::test]
async fn a_result_being_written_is_announced_before_the_stop() -> TestResult {
    let folder = Folder::new()?;
    let storage = StorageLocation::File(folder.database());
    let server = start(|config| config.storage = storage).await?;
    let teams = [team(STURDY)?; 2];
    let (mut first, mut second, started) =
        ranked_match(server.local_addr(), [33, 34], teams).await?;
    server.storage().flush().await?;
    let external = folder.lock_database()?;
    let match_id = started.match_id;
    second.send(&ClientMessage::Forfeit { match_id }).await?;
    first.stays_silent().await?;
    let stopping = tokio::spawn(server.shutdown());
    assert!(first.notice().await? > 0);
    first.stays_silent().await?;
    external.execute_batch("COMMIT")?;
    for player in [&mut first, &mut second] {
        let end = player.ended().await?;
        assert_eq!(end.reason, MatchEndReason::Forfeit);
        assert!(end.ratings.is_some());
        assert_stopped(player).await?;
    }
    timeout(PATIENCE, stopping).await???;
    assert_eq!(written(&folder)?, one_result());
    Ok(())
}

#[tokio::test]
async fn a_result_that_cannot_be_written_in_time_is_still_announced() -> TestResult {
    let folder = Folder::new()?;
    let storage = StorageLocation::File(folder.database());
    let server = start(|config| {
        config.storage = storage;
        config.shutdown_timeout_secs = 1;
    })
    .await?;
    let teams = [team(STURDY)?; 2];
    let (mut first, mut second, started) =
        ranked_match(server.local_addr(), [35, 36], teams).await?;
    server.storage().flush().await?;
    let external = folder.lock_database()?;
    let match_id = started.match_id;
    second.send(&ClientMessage::Forfeit { match_id }).await?;
    first.stays_silent().await?;
    let stopping = tokio::spawn(server.shutdown());
    let mut published = Vec::new();
    for player in [&mut first, &mut second] {
        let end = player.ended().await?;
        assert_eq!((end.reason, end.ratings), (MatchEndReason::Forfeit, None));
        assert_eq!(player.error().await?.code, ProtocolErrorCode::InternalError);
        published.push(player.seed().await?);
        assert_stopped(player).await?;
    }
    assert_eq!(published[0], published[1]);
    verify_seed(match_id, &published[0].1, &started.seed_commitment)?;
    external.execute_batch("COMMIT")?;
    timeout(PATIENCE, stopping).await???;
    Ok(())
}

#[tokio::test]
async fn a_match_may_end_while_the_server_drains() -> TestResult {
    let server = start(|config| config.drain_timeout_secs = 60).await?;
    let (addr, admin) = (server.local_addr(), server.admin_addr());
    let teams = [team(STRONG)?, team(FRAGILE)?];
    let (mut winner, loser, started) = ranked_match(addr, [21, 22], teams).await?;
    assert_eq!(metric(admin, "playdqmj1_ready").await?, 1);
    drop(loser);
    winner.opponent().await?;
    let asked = unix_timestamp_ms();
    let stopping = tokio::spawn(server.shutdown());
    let stop_at_ms = winner.notice().await?;
    let allowed = Duration::from_secs(60).as_millis()..Duration::from_secs(65).as_millis();
    assert!(allowed.contains(&u128::from(stop_at_ms - asked)));
    assert_eq!(metric(admin, "playdqmj1_ready").await?, 0);
    let mut late = Client::connect(addr, 23).await?;
    assert_eq!(late.notice().await?, stop_at_ms);
    late.join_queue(League::Vanilla, team(STURDY)?).await?;
    assert_eq!(late.error().await?.code, ProtocolErrorCode::Draining);
    let mut back = Client::connect(addr, 22).await?;
    let match_id = started.match_id;
    assert_eq!(back.accepted.resumable_match, Some(match_id));
    back.send(&ClientMessage::Resume { match_id }).await?;
    assert!(back.started().await?.resumed);
    fight(&mut winner, &mut back, match_id).await?;
    for player in [&mut winner, &mut back] {
        let end = player.ended().await?;
        assert_eq!(end.winner, Some(BattleWinner::Side(0)));
        assert_eq!(end.reason, MatchEndReason::Knockout);
        assert!(end.ratings.is_some());
        assert_stopped(player).await?;
    }
    assert_stopped(&mut late).await?;
    timeout(PATIENCE, stopping).await???;
    Ok(())
}

#[tokio::test]
async fn players_and_spectators_who_wait_are_released_by_a_stop() -> TestResult {
    let server = start(|_| {}).await?;
    let addr = server.local_addr();
    let mut queued = Client::connect(addr, 24).await?;
    queued.wait_in_queue(League::Vanilla, team(STURDY)?).await?;
    let mut host = Client::connect(addr, 25).await?;
    let mut watcher = Client::connect(addr, 26).await?;
    let code = host.create_room(true, team(STURDY)?).await?;
    watcher.join_room(code, None).await?;
    assert_eq!(watcher.room_created().await?, code);
    let mut asker = Client::connect(addr, 27).await?;
    let mut other = Client::connect(addr, 28).await?;
    let (code, started) = meet(&mut asker, &mut other, team(STURDY)?).await?;
    let mut fan = Client::connect(addr, 29).await?;
    fan.join_room(code, None).await?;
    fan.started().await?;
    let match_id = started.match_id;
    other.send(&ClientMessage::Forfeit { match_id }).await?;
    asker.ended().await?;
    fan.ended().await?;
    asker.send(&ClientMessage::Rematch { match_id }).await?;
    assert_eq!(asker.room_members().await?, (1, 1));
    let (_home, _away, code, _) = private_match(addr, [30, 31], team(STURDY)?).await?;
    let mut witness = Client::connect(addr, 32).await?;
    witness.join_room(code, None).await?;
    witness.started().await?;
    server.shutdown().await?;
    assert_eq!(witness.ended().await?.reason, MatchEndReason::Cancelled);
    for client in [
        &mut queued,
        &mut host,
        &mut watcher,
        &mut asker,
        &mut fan,
        &mut witness,
    ] {
        assert_eq!(client.error().await?.code, ProtocolErrorCode::Draining);
        assert_stopped(client).await?;
    }
    Ok(())
}
