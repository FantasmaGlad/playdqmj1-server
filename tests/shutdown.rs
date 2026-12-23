#![cfg(unix)]

mod common;

use std::io::{BufRead, BufReader};
use std::net::SocketAddr;
use std::process::{Child, ChildStdout, Command, Stdio};
use std::time::Duration;

use common::client::{Client, compete, meet, ranked_match};
use common::{Folder, SERVER_NAME, STURDY, TestResult, attack, start, team};
use playdqmj1_core::proto::{ClientMessage, MatchEndReason};
use playdqmj1_server::StorageLocation;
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
            .args(["--pow-difficulty", "4", "--data-dir"])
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
    first.stays_silent().await?;
    external.execute_batch("COMMIT")?;
    for player in [&mut first, &mut second] {
        let end = player.ended().await?;
        assert_eq!(end.reason, MatchEndReason::Forfeit);
        assert!(end.ratings.is_some());
        assert_stopped(player).await?;
    }
    timeout(STOP_LIMIT, stopping).await???;
    assert_eq!(written(&folder)?, one_result());
    Ok(())
}
