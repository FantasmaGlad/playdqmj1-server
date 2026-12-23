#![cfg(unix)]

mod common;

use std::io::{BufRead, BufReader};
use std::net::SocketAddr;
use std::process::{Child, ChildStdout, Command, Stdio};
use std::time::Duration;

use common::{
    Folder, TestResult, TestWs, close_frame, ended, login, send_client, single_order,
    start_private, start_ranked, team,
};
use futures_util::StreamExt;
use playdqmj1_core::proto::{ClientMessage, MatchEndReason};
use playdqmj1_core::sim::ActionKind;
use tokio::time::timeout;
use tokio_tungstenite::tungstenite::protocol::frame::coding::CloseCode;

const PATIENCE: Duration = Duration::from_secs(20);

struct Process {
    child: Child,
    log: BufReader<ChildStdout>,
}

impl Process {
    fn launch(folder: &Folder) -> TestResult<Self> {
        let mut child = Command::new(env!("CARGO_BIN_EXE_playdqmj1-server"))
            .env_clear()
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

async fn assert_told_of_the_stop(ws: &mut TestWs) -> TestResult {
    let frame = close_frame(ws).await?.ok_or("close frame")?;
    assert_eq!(frame.code, CloseCode::Away);
    assert_eq!(frame.reason.as_str(), "server stopping");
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

async fn players(addr: SocketAddr) -> TestResult<Vec<TestWs>> {
    let mut players = Vec::new();
    for seed in 1..=8 {
        players.push(login(addr, seed).await?);
    }
    Ok(players)
}

async fn stop_during_three_matches(process: &mut Process, finish_one_first: bool) -> TestResult {
    let address = process.address()?;
    let mut players = players(address).await?;
    let [a, b, c, d, host, guest, spectator, waiting] = players.as_mut_slice() else {
        return Err("eight players".into());
    };
    let teams = [team(500, 10)?; 2];
    if finish_one_first {
        let match_id = start_ranked(a, b, teams).await?;
        send_client(b, &ClientMessage::Forfeit { match_id }).await?;
        for ws in [&mut *a, &mut *b] {
            assert_eq!(ended(ws).await?.rating_delta_p0, 16);
        }
    }
    start_ranked(a, b, teams).await?;
    let match_id = start_ranked(c, d, teams).await?;
    let order = single_order(match_id, 0, 0, 4, ActionKind::Attack);
    send_client(c, &order).await?;
    start_private(host, guest, Some(spectator)).await?;
    process.terminate()?;
    for ws in [a, b, c, d, host, guest, spectator] {
        let end = ended(ws).await?;
        assert_eq!(
            (end.winner_side, end.reason),
            (2, MatchEndReason::Disconnect)
        );
        assert_eq!((end.rating_delta_p0, end.rating_delta_p1), (0, 0));
        assert_told_of_the_stop(ws).await?;
    }
    assert_told_of_the_stop(waiting).await?;
    assert!(process.child.wait()?.success());
    Ok(())
}

#[tokio::test]
async fn a_server_stopped_during_matches_writes_no_result() -> TestResult {
    let folder = Folder::new()?;
    folder.write_tables()?;
    for round in 0..6 {
        let mut process = Process::launch(&folder)?;
        timeout(
            PATIENCE,
            stop_during_three_matches(&mut process, round == 0),
        )
        .await??;
        assert_eq!(written(&folder)?, one_result(), "{round}");
    }
    Ok(())
}

#[tokio::test]
async fn a_result_acquired_before_the_stop_is_written_and_told() -> TestResult {
    let folder = Folder::new()?;
    let server = folder.serve(|_| {}).await?;
    let addr = server.local_addr();
    let (mut first, mut second) = (login(addr, 1).await?, login(addr, 2).await?);
    let match_id = start_ranked(&mut first, &mut second, [team(500, 10)?; 2]).await?;
    server.storage().flush().await?;
    let external = folder.lock_database()?;
    send_client(&mut second, &ClientMessage::Forfeit { match_id }).await?;
    timeout(PATIENCE, async {
        while server.hub().active_match_count() > 0 {
            tokio::task::yield_now().await;
        }
    })
    .await?;
    let stopping = tokio::spawn(server.shutdown());
    let early = timeout(Duration::from_millis(50), first.next()).await;
    assert!(early.is_err(), "the stop awaits the result: {early:?}");
    external.execute_batch("COMMIT")?;
    for ws in [&mut first, &mut second] {
        let end = ended(ws).await?;
        assert_eq!(
            (end.reason, end.rating_delta_p0),
            (MatchEndReason::Forfeit, 16)
        );
        assert_told_of_the_stop(ws).await?;
    }
    timeout(PATIENCE, stopping).await???;
    assert_eq!(written(&folder)?, one_result());
    Ok(())
}
