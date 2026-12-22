mod common;

use std::net::SocketAddr;
use std::time::Duration;

use common::{TestWs, connect_and_auth, monster, recv_server, send_client, test_config};
use playdqmj1_core::proto::{
    BattleTeamSnapshot, ClientMessage, League, MatchEndReason, QueueJoin, RoomCreate, RoomJoin,
    RoomRole, ServerMessage,
};
use playdqmj1_server::{LoadedRules, ServerInstance, StorageLocation};

type TestResult<T = ()> = Result<T, Box<dyn std::error::Error>>;

fn team() -> TestResult<BattleTeamSnapshot> {
    Ok(BattleTeamSnapshot::new(&[monster(200, 100, 100, 100)])?)
}

async fn login(addr: SocketAddr, seed: u8) -> TestResult<TestWs> {
    Ok(connect_and_auth(addr, [seed; 32], "Player").await?.0)
}

async fn start_ranked(first: &mut TestWs, second: &mut TestWs) -> TestResult {
    let join = ClientMessage::QueueJoin(QueueJoin {
        league: League::Vanilla,
        team: team()?,
    });
    send_client(first, &join).await?;
    let ServerMessage::QueueStatus(_) = recv_server(first).await? else {
        return Err("expected QueueStatus".into());
    };
    send_client(second, &join).await?;
    for ws in [first, second] {
        let ServerMessage::MatchStarted(_) = recv_server(ws).await? else {
            return Err("expected MatchStarted".into());
        };
    }
    Ok(())
}

async fn start_private(host: &mut TestWs, guest: &mut TestWs) -> TestResult {
    let create = ClientMessage::RoomCreate(RoomCreate {
        league: League::Untested,
        allow_spectators: false,
        team: team()?,
    });
    send_client(host, &create).await?;
    let ServerMessage::RoomCreated(room) = recv_server(host).await? else {
        return Err("expected RoomCreated".into());
    };
    let join = ClientMessage::RoomJoin(RoomJoin {
        code: room.code,
        role: RoomRole::Player,
        team: Some(team()?),
    });
    send_client(guest, &join).await?;
    for ws in [host, guest] {
        let ServerMessage::MatchStarted(_) = recv_server(ws).await? else {
            return Err("expected MatchStarted".into());
        };
    }
    Ok(())
}

#[tokio::test]
async fn a_result_awaiting_storage_does_not_delay_other_turns() -> TestResult {
    let mut nonce = [0u8; 8];
    playdqmj1_server::auth::fill_random_bytes(&mut nonce)?;
    let path = std::env::temp_dir().join(format!(
        "playdqmj1-deadlines-{:016x}.sqlite3",
        u64::from_le_bytes(nonce)
    ));
    let mut config = test_config();
    config.storage = StorageLocation::File(path.clone());
    config.turn_timeout_secs = 1;
    let server = ServerInstance::start(config, LoadedRules::synthetic()?).await?;
    let addr = server.local_addr();
    let (mut ranked, mut opponent) = (login(addr, 1).await?, login(addr, 2).await?);
    let (mut host, mut guest) = (login(addr, 3).await?, login(addr, 4).await?);
    server.storage().flush().await?;
    let external = rusqlite::Connection::open(&path)?;
    external.execute_batch("BEGIN IMMEDIATE")?;
    start_ranked(&mut ranked, &mut opponent).await?;
    tokio::time::sleep(Duration::from_millis(200)).await;
    start_private(&mut host, &mut guest).await?;
    let ServerMessage::MatchEnded(private) = recv_server(&mut host).await? else {
        return Err("expected the private MatchEnded".into());
    };
    assert_eq!(private.reason, MatchEndReason::Timeout);
    let early = tokio::time::timeout(Duration::from_millis(50), recv_server(&mut ranked)).await;
    assert!(early.is_err(), "the ranked result awaits the lock");
    external.execute_batch("COMMIT")?;
    let ServerMessage::MatchEnded(end) = recv_server(&mut ranked).await? else {
        return Err("expected the ranked MatchEnded".into());
    };
    assert_eq!(end.reason, MatchEndReason::Timeout);
    server.storage().flush().await?;
    assert_eq!(server.storage().snapshots().vanilla.ranked_matches, 1);
    server.shutdown().await?;
    drop(external);
    for suffix in ["", "-wal", "-shm"] {
        let mut file = path.clone().into_os_string();
        file.push(suffix);
        if std::path::Path::new(&file).exists() {
            std::fs::remove_file(file)?;
        }
    }
    Ok(())
}
