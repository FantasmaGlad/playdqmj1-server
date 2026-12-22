mod common;

use std::net::SocketAddr;
use std::path::PathBuf;
use std::time::Duration;

use common::{
    TestWs, connect_and_auth, monster, recv_server, send_client, single_order, test_config,
};
use playdqmj1_core::proto::{
    BattleTeamSnapshot, ClientMessage, League, MatchEndReason, QueueJoin, RoomCreate, RoomJoin,
    RoomRole, ServerMessage,
};
use playdqmj1_core::sim::ActionKind;
use playdqmj1_server::{LoadedRules, ServerInstance, StorageLocation};

type TestResult<T = ()> = Result<T, Box<dyn std::error::Error>>;

struct Database(PathBuf);

impl Database {
    fn new() -> TestResult<Self> {
        let mut nonce = [0u8; 8];
        playdqmj1_server::auth::fill_random_bytes(&mut nonce)?;
        let dir = std::env::temp_dir().join(format!(
            "playdqmj1-deadlines-{:016x}",
            u64::from_le_bytes(nonce)
        ));
        std::fs::create_dir(&dir)?;
        Ok(Self(dir))
    }

    fn path(&self) -> PathBuf {
        self.0.join("state.sqlite3")
    }

    fn lock(&self) -> TestResult<rusqlite::Connection> {
        let external = rusqlite::Connection::open(self.path())?;
        external.execute_batch("BEGIN IMMEDIATE")?;
        Ok(external)
    }

    async fn serve(&self) -> TestResult<ServerInstance> {
        let mut config = test_config();
        config.storage = StorageLocation::File(self.path());
        config.turn_timeout_secs = 1;
        Ok(ServerInstance::start(config, LoadedRules::synthetic()?).await?)
    }
}

impl Drop for Database {
    fn drop(&mut self) {
        if let Err(err) = std::fs::remove_dir_all(&self.0) {
            eprintln!("temporary database left behind: {err}");
        }
    }
}

fn team(hp: u16, attack: u16) -> TestResult<BattleTeamSnapshot> {
    Ok(BattleTeamSnapshot::new(&[monster(hp, attack, 10, 50)])?)
}

async fn login(addr: SocketAddr, seed: u8) -> TestResult<TestWs> {
    Ok(connect_and_auth(addr, [seed; 32], "Player").await?.0)
}

async fn start_ranked(first: &mut TestWs, second: &mut TestWs) -> TestResult<u64> {
    let join = |team| {
        ClientMessage::QueueJoin(QueueJoin {
            league: League::Vanilla,
            team,
        })
    };
    send_client(first, &join(team(200, 180)?)).await?;
    let ServerMessage::QueueStatus(_) = recv_server(first).await? else {
        return Err("expected QueueStatus".into());
    };
    send_client(second, &join(team(25, 20)?)).await?;
    let ServerMessage::MatchStarted(start) = recv_server(first).await? else {
        return Err("expected MatchStarted".into());
    };
    let ServerMessage::MatchStarted(_) = recv_server(second).await? else {
        return Err("expected MatchStarted".into());
    };
    Ok(start.match_id)
}

async fn start_private(host: &mut TestWs, guest: &mut TestWs) -> TestResult {
    let create = ClientMessage::RoomCreate(RoomCreate {
        league: League::Untested,
        allow_spectators: false,
        team: team(200, 180)?,
    });
    send_client(host, &create).await?;
    let ServerMessage::RoomCreated(room) = recv_server(host).await? else {
        return Err("expected RoomCreated".into());
    };
    let join = ClientMessage::RoomJoin(RoomJoin {
        code: room.code,
        role: RoomRole::Player,
        team: Some(team(200, 180)?),
    });
    send_client(guest, &join).await?;
    for ws in [host, guest] {
        let ServerMessage::MatchStarted(_) = recv_server(ws).await? else {
            return Err("expected MatchStarted".into());
        };
    }
    Ok(())
}

async fn expect_ranked_end(
    ranked: &mut TestWs,
    external: &rusqlite::Connection,
    reason: MatchEndReason,
) -> TestResult<i16> {
    let early = tokio::time::timeout(Duration::from_millis(50), recv_server(ranked)).await;
    assert!(early.is_err(), "the ranked result awaits the lock");
    external.execute_batch("COMMIT")?;
    let ServerMessage::MatchEnded(end) = recv_server(ranked).await? else {
        return Err("expected the ranked MatchEnded".into());
    };
    assert_eq!(end.reason, reason);
    Ok(end.rating_delta_p0)
}

#[tokio::test]
async fn turns_expiring_together_do_not_wait_for_a_ranked_result() -> TestResult {
    let database = Database::new()?;
    let server = database.serve().await?;
    let addr = server.local_addr();
    let (mut ranked, mut opponent) = (login(addr, 1).await?, login(addr, 2).await?);
    let (mut host, mut guest) = (login(addr, 3).await?, login(addr, 4).await?);
    server.storage().flush().await?;
    let external = database.lock()?;
    start_ranked(&mut ranked, &mut opponent).await?;
    start_private(&mut host, &mut guest).await?;
    std::thread::sleep(Duration::from_millis(1_100));
    let ServerMessage::MatchEnded(private) = recv_server(&mut host).await? else {
        return Err("expected the private MatchEnded".into());
    };
    assert_eq!(private.reason, MatchEndReason::Timeout);
    expect_ranked_end(&mut ranked, &external, MatchEndReason::Timeout).await?;
    server.storage().flush().await?;
    assert_eq!(server.storage().snapshots().vanilla.ranked_matches, 1);
    server.shutdown().await?;
    Ok(())
}

#[tokio::test]
async fn the_last_turn_is_shown_before_its_rating() -> TestResult {
    let database = Database::new()?;
    let server = database.serve().await?;
    let addr = server.local_addr();
    let (mut winner, mut loser) = (login(addr, 1).await?, login(addr, 2).await?);
    let match_id = start_ranked(&mut winner, &mut loser).await?;
    server.storage().flush().await?;
    let external = database.lock()?;
    for (ws, actor, target) in [(&mut winner, 0, 4), (&mut loser, 4, 0)] {
        let order = single_order(match_id, 0, actor, target, ActionKind::Attack);
        send_client(ws, &order).await?;
    }
    let ServerMessage::TurnResolved(last) = recv_server(&mut winner).await? else {
        return Err("expected the last TurnResolved".into());
    };
    assert_eq!(last.summary.turn, 1);
    let delta = expect_ranked_end(&mut winner, &external, MatchEndReason::Knockout).await?;
    assert_eq!(delta, 16);
    server.shutdown().await?;
    Ok(())
}
