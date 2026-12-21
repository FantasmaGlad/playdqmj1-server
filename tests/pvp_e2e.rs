use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::time::Duration;

use ed25519_dalek::{Signer, SigningKey};
use futures_util::{SinkExt, StreamExt};
use playdqmj1_core::proto::{
    BattleTeamSnapshot, ClientAction, ClientAuth, ClientMessage, KeyId, League, MAX_FRAME_LEN,
    MAX_TEAM_SIZE, MatchEndReason, Nickname, ProtocolErrorCode, QueueJoin, RoomCreate, RoomJoin,
    RoomRole, ServerHello, ServerMessage, SignatureAlgorithm, SubmitTurnOrders, TeamMonster,
    build_auth_transcript, decode_server_frame, encode_client_frame, solve_pow,
};
use playdqmj1_core::sim::ActionKind;
use playdqmj1_server::{LoadedRules, ServerConfig, ServerInstance, StorageLocation};
use tokio::net::TcpStream;
use tokio::time::timeout;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::{MaybeTlsStream, WebSocketStream, connect_async};

type TestWs = WebSocketStream<MaybeTlsStream<TcpStream>>;

fn test_config() -> ServerConfig {
    ServerConfig {
        admin_bind_addr: SocketAddr::from(([127, 0, 0, 1], 0)),
        bind_addr: SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0),
        storage: StorageLocation::InMemory,
        pow_difficulty: 4,
        db_batch_ms: 10,
        ..ServerConfig::default()
    }
}

fn monster(hp: u16, atk: u16, def: u16, agi: u16) -> TeamMonster {
    TeamMonster {
        species_id: 1,
        level: 20,
        max_hp: hp,
        max_mp: 30,
        attack: atk,
        defense: def,
        agility: agi,
        wisdom: 80,
        resistances: [1; 20],
        evasion_tier: 0,
        crit_denom: 32,
    }
}

async fn send_client(
    ws: &mut TestWs,
    msg: &ClientMessage,
) -> Result<(), Box<dyn std::error::Error>> {
    let mut buf = [0u8; MAX_FRAME_LEN];
    let len = encode_client_frame(msg, &mut buf)?;
    ws.send(Message::Binary(buf[..len].to_vec().into())).await?;
    Ok(())
}

async fn recv_server(ws: &mut TestWs) -> Result<ServerMessage, Box<dyn std::error::Error>> {
    loop {
        let Some(frame) = timeout(Duration::from_secs(5), ws.next()).await? else {
            return Err("websocket closed unexpectedly".into());
        };
        if let Message::Binary(bytes) = frame? {
            return Ok(decode_server_frame(&bytes)?);
        }
    }
}

async fn connect_and_auth(
    addr: SocketAddr,
    seed: [u8; 32],
    nick_str: &str,
) -> Result<(TestWs, KeyId, ServerHello), Box<dyn std::error::Error>> {
    let url = format!("ws://{addr}/ws");
    let (mut ws, _) = connect_async(&url).await?;
    let ServerMessage::Hello(hello) = recv_server(&mut ws).await? else {
        return Err("expected ServerHello".into());
    };
    let signing_key = SigningKey::from_bytes(&seed);
    let pubkey = signing_key.verifying_key().to_bytes();
    let key_id = KeyId::derive(SignatureAlgorithm::Ed25519, &pubkey);
    let nick = Nickname::from_str_checked(nick_str)?;
    let client_nonce = [seed[0]; 16];
    let Some(pow_nonce) = solve_pow(
        &hello.challenge_nonce,
        &client_nonce,
        hello.pow_difficulty,
        200_000,
    ) else {
        return Err("failed to solve pow".into());
    };
    let transcript = build_auth_transcript(
        SignatureAlgorithm::Ed25519,
        key_id,
        &hello.challenge_nonce,
        &client_nonce,
        hello.expires_at_s,
        &nick,
    );
    let signature = signing_key.sign(transcript.as_bytes()).to_bytes();
    send_client(
        &mut ws,
        &ClientMessage::Auth(ClientAuth {
            alg: SignatureAlgorithm::Ed25519,
            key_id,
            public_key: pubkey,
            client_nonce,
            pow_nonce,
            nickname: nick,
            signature,
        }),
    )
    .await?;
    let ServerMessage::AuthAccepted(_) = recv_server(&mut ws).await? else {
        return Err("expected AuthAccepted".into());
    };
    Ok((ws, key_id, hello))
}

fn single_order(
    match_id: u64,
    turn: u16,
    actor: u8,
    target: u8,
    kind: ActionKind,
) -> ClientMessage {
    let mut actions = [ClientAction::default(); MAX_TEAM_SIZE];
    actions[0] = ClientAction {
        actor,
        target,
        kind,
    };
    ClientMessage::SubmitTurnOrders(SubmitTurnOrders {
        match_id,
        turn,
        count: 1,
        actions,
    })
}

async fn start_matched_pair(
    addr: SocketAddr,
    seeds: ([u8; 32], [u8; 32]),
    teams: (BattleTeamSnapshot, BattleTeamSnapshot),
) -> Result<(TestWs, TestWs, u64), Box<dyn std::error::Error>> {
    let (mut ws0, _, _) = connect_and_auth(addr, seeds.0, "P0").await?;
    let (mut ws1, _, _) = connect_and_auth(addr, seeds.1, "P1").await?;
    send_client(
        &mut ws0,
        &ClientMessage::QueueJoin(QueueJoin {
            league: League::Vanilla,
            team: teams.0,
        }),
    )
    .await?;
    let _ = recv_server(&mut ws0).await?;
    send_client(
        &mut ws1,
        &ClientMessage::QueueJoin(QueueJoin {
            league: League::Vanilla,
            team: teams.1,
        }),
    )
    .await?;
    let ServerMessage::MatchStarted(m0) = recv_server(&mut ws0).await? else {
        return Err("expected MatchStarted p0".into());
    };
    let _ = recv_server(&mut ws1).await?;
    Ok((ws0, ws1, m0.match_id))
}

#[tokio::test]
async fn vanilla_matchmaking_resolves_knockout_and_updates_isolated_leaderboard()
-> Result<(), Box<dyn std::error::Error>> {
    let rules = LoadedRules::synthetic()?;
    let expected_digest = rules.rules_digest();
    let server = ServerInstance::start(test_config(), rules).await?;
    let addr = server.local_addr();

    let (mut ws0, key0, hello0) = connect_and_auth(addr, [1u8; 32], "Hero").await?;
    let (mut ws1, key1, _) = connect_and_auth(addr, [2u8; 32], "Rival").await?;
    assert_eq!(hello0.rules_digest, expected_digest);

    let strong = BattleTeamSnapshot::new(&[monster(200, 180, 80, 90)])?;
    let fragile = BattleTeamSnapshot::new(&[monster(25, 20, 10, 20)])?;

    send_client(
        &mut ws0,
        &ClientMessage::QueueJoin(QueueJoin {
            league: League::Vanilla,
            team: strong,
        }),
    )
    .await?;
    let ServerMessage::QueueStatus(qs) = recv_server(&mut ws0).await? else {
        return Err("expected QueueStatus".into());
    };
    assert_eq!((qs.league, qs.waiting_count), (League::Vanilla, 1));

    send_client(
        &mut ws1,
        &ClientMessage::QueueJoin(QueueJoin {
            league: League::Vanilla,
            team: fragile,
        }),
    )
    .await?;
    let ServerMessage::MatchStarted(m0) = recv_server(&mut ws0).await? else {
        return Err("expected MatchStarted for p0".into());
    };
    let ServerMessage::MatchStarted(m1) = recv_server(&mut ws1).await? else {
        return Err("expected MatchStarted for p1".into());
    };
    assert_eq!(m0.match_id, m1.match_id);
    assert_eq!((m0.your_side, m1.your_side), (0, 1));

    send_client(
        &mut ws0,
        &single_order(m0.match_id, 0, 0, 4, ActionKind::Attack),
    )
    .await?;
    send_client(
        &mut ws1,
        &single_order(m1.match_id, 0, 4, 0, ActionKind::Attack),
    )
    .await?;

    let ServerMessage::TurnResolved(t0) = recv_server(&mut ws0).await? else {
        return Err("expected TurnResolved for p0".into());
    };
    let ServerMessage::TurnResolved(t1) = recv_server(&mut ws1).await? else {
        return Err("expected TurnResolved for p1".into());
    };
    assert_eq!(t0, t1);
    assert_eq!(t0.summary.turn, 1);

    let ServerMessage::MatchEnded(e0) = recv_server(&mut ws0).await? else {
        return Err("expected MatchEnded for p0".into());
    };
    let ServerMessage::MatchEnded(e1) = recv_server(&mut ws1).await? else {
        return Err("expected MatchEnded for p1".into());
    };
    assert_eq!(e0, e1);
    assert_eq!(e0.winner_side, 0);
    assert_eq!(e0.reason, MatchEndReason::Knockout);
    assert_eq!((e0.rating_delta_p0, e0.rating_delta_p1), (16, -16));

    server.storage().flush().await?;
    let snaps = server.storage().snapshots();
    assert_eq!(snaps.vanilla.entries.len(), 2);
    assert_eq!(snaps.untested.entries.len(), 0);
    assert_eq!(snaps.vanilla.entries[0].key_id, key0);
    assert_eq!(snaps.vanilla.entries[1].key_id, key1);
    assert_eq!(snaps.vanilla.entries[0].winning_species, [1]);
    assert_eq!(snaps.vanilla.entries[1].winning_species.len(), 0);
    server.shutdown().await?;
    Ok(())
}

#[tokio::test]
async fn private_room_is_unranked_notifies_spectators_and_blocks_self_join()
-> Result<(), Box<dyn std::error::Error>> {
    let server = ServerInstance::start(test_config(), LoadedRules::synthetic()?).await?;
    let addr = server.local_addr();

    let (mut host, _, _) = connect_and_auth(addr, [10u8; 32], "Host").await?;
    let (mut host_dup, _, _) = connect_and_auth(addr, [10u8; 32], "Host").await?;
    let (mut spec, _, _) = connect_and_auth(addr, [11u8; 32], "Spec").await?;
    let (mut guest, _, _) = connect_and_auth(addr, [12u8; 32], "Guest").await?;
    let team = BattleTeamSnapshot::new(&[monster(150, 50, 40, 40)])?;

    send_client(
        &mut host,
        &ClientMessage::RoomCreate(RoomCreate {
            league: League::Untested,
            allow_spectators: true,
            team,
        }),
    )
    .await?;
    let ServerMessage::RoomCreated(created) = recv_server(&mut host).await? else {
        return Err("expected RoomCreated".into());
    };

    send_client(
        &mut host_dup,
        &ClientMessage::RoomJoin(RoomJoin {
            code: created.code,
            role: RoomRole::Player,
            team: Some(team),
        }),
    )
    .await?;
    let ServerMessage::Error(self_err) = recv_server(&mut host_dup).await? else {
        return Err("expected self-join error".into());
    };
    assert_eq!(self_err.code, ProtocolErrorCode::InvalidAction);

    send_client(
        &mut spec,
        &ClientMessage::RoomJoin(RoomJoin {
            code: created.code,
            role: RoomRole::Spectator,
            team: None,
        }),
    )
    .await?;
    let _ = recv_server(&mut spec).await?;

    send_client(
        &mut guest,
        &ClientMessage::RoomJoin(RoomJoin {
            code: created.code,
            role: RoomRole::Player,
            team: Some(team),
        }),
    )
    .await?;
    let ServerMessage::MatchStarted(mh) = recv_server(&mut host).await? else {
        return Err("expected MatchStarted for host".into());
    };
    let _ = recv_server(&mut guest).await?;
    let _ = recv_server(&mut spec).await?;

    send_client(
        &mut host,
        &ClientMessage::Forfeit {
            match_id: mh.match_id,
        },
    )
    .await?;
    let ServerMessage::MatchEnded(eh) = recv_server(&mut host).await? else {
        return Err("expected MatchEnded".into());
    };
    let _ = recv_server(&mut guest).await?;
    let _ = recv_server(&mut spec).await?;
    assert_eq!((eh.rating_delta_p0, eh.rating_delta_p1), (0, 0));

    server.storage().flush().await?;
    assert_eq!(server.storage().snapshots().untested.entries.len(), 0);

    send_client(
        &mut host,
        &ClientMessage::RoomCreate(RoomCreate {
            league: League::Untested,
            allow_spectators: true,
            team,
        }),
    )
    .await?;
    let ServerMessage::RoomCreated(r2) = recv_server(&mut host).await? else {
        return Err("expected second RoomCreated".into());
    };
    send_client(
        &mut spec,
        &ClientMessage::RoomJoin(RoomJoin {
            code: r2.code,
            role: RoomRole::Spectator,
            team: None,
        }),
    )
    .await?;
    let _ = recv_server(&mut spec).await?;
    send_client(&mut host, &ClientMessage::RoomLeave).await?;
    let ServerMessage::Error(closed) = recv_server(&mut spec).await? else {
        return Err("expected RoomNotFound for displaced spectator".into());
    };
    assert_eq!(closed.code, ProtocolErrorCode::RoomNotFound);

    server.shutdown().await?;
    Ok(())
}

#[tokio::test]
async fn rejects_self_matchmaking_double_submit_and_invalid_item_action()
-> Result<(), Box<dyn std::error::Error>> {
    let server = ServerInstance::start(test_config(), LoadedRules::synthetic()?).await?;
    let addr = server.local_addr();
    let team = BattleTeamSnapshot::new(&[monster(300, 40, 40, 40)])?;

    let (mut same_a, _, _) = connect_and_auth(addr, [41u8; 32], "Clone").await?;
    let (mut same_b, _, _) = connect_and_auth(addr, [41u8; 32], "Clone").await?;
    send_client(
        &mut same_a,
        &ClientMessage::QueueJoin(QueueJoin {
            league: League::Vanilla,
            team,
        }),
    )
    .await?;
    let _ = recv_server(&mut same_a).await?;
    send_client(
        &mut same_b,
        &ClientMessage::QueueJoin(QueueJoin {
            league: League::Vanilla,
            team,
        }),
    )
    .await?;
    let ServerMessage::Error(self_q) = recv_server(&mut same_b).await? else {
        return Err("expected self-queue rejection".into());
    };
    assert_eq!(self_q.code, ProtocolErrorCode::InvalidAction);
    send_client(&mut same_a, &ClientMessage::QueueLeave).await?;

    let (mut ws0, ws1, match_id) =
        start_matched_pair(addr, ([42u8; 32], [43u8; 32]), (team, team)).await?;
    send_client(
        &mut ws0,
        &single_order(match_id, 0, 0, 4, ActionKind::Item(0)),
    )
    .await?;
    let ServerMessage::Error(bad_item) = recv_server(&mut ws0).await? else {
        return Err("expected invalid item error".into());
    };
    assert_eq!(bad_item.code, ProtocolErrorCode::InvalidAction);

    send_client(
        &mut ws0,
        &single_order(match_id, 0, 0, 4, ActionKind::Attack),
    )
    .await?;
    send_client(
        &mut ws0,
        &single_order(match_id, 0, 0, 4, ActionKind::Defend),
    )
    .await?;
    let ServerMessage::Error(dup) = recv_server(&mut ws0).await? else {
        return Err("expected double-submit error".into());
    };
    assert_eq!(dup.code, ProtocolErrorCode::InvalidAction);

    drop(ws1);
    let ServerMessage::MatchEnded(dc) = recv_server(&mut ws0).await? else {
        return Err("expected MatchEnded on disconnect".into());
    };
    assert_eq!((dc.winner_side, dc.reason), (0, MatchEndReason::Disconnect));
    server.shutdown().await?;
    Ok(())
}

#[tokio::test]
async fn turn_timeout_forfeits_stalled_player() -> Result<(), Box<dyn std::error::Error>> {
    let mut cfg = test_config();
    cfg.turn_timeout_secs = 1;
    let server = ServerInstance::start(cfg, LoadedRules::synthetic()?).await?;
    let team = BattleTeamSnapshot::new(&[monster(300, 40, 40, 40)])?;
    let (mut ws0, mut ws1, match_id) =
        start_matched_pair(server.local_addr(), ([51u8; 32], [52u8; 32]), (team, team)).await?;

    send_client(
        &mut ws0,
        &single_order(match_id, 0, 0, 4, ActionKind::Attack),
    )
    .await?;
    let ServerMessage::MatchEnded(e0) = recv_server(&mut ws0).await? else {
        return Err("expected MatchEnded timeout for p0".into());
    };
    let ServerMessage::MatchEnded(e1) = recv_server(&mut ws1).await? else {
        return Err("expected MatchEnded timeout for p1".into());
    };
    assert_eq!(e0, e1);
    assert_eq!((e0.winner_side, e0.reason), (0, MatchEndReason::Timeout));
    server.shutdown().await?;
    Ok(())
}

#[tokio::test]
async fn enforces_auth_quotas_rate_limits_and_slow_consumer_eviction()
-> Result<(), Box<dyn std::error::Error>> {
    let mut cfg = test_config();
    cfg.max_per_ip = 3;
    cfg.max_per_key = 1;
    cfg.max_frames_per_sec = 2;
    cfg.frame_burst = 2;
    let server = ServerInstance::start(cfg, LoadedRules::synthetic()?).await?;
    let addr = server.local_addr();
    let url = format!("ws://{addr}/ws");

    let (mut ws_a, key_a, _) = connect_and_auth(addr, [61u8; 32], "LimitA").await?;
    let (mut ws_dup, _) = connect_async(&url).await?;
    let ServerMessage::Hello(hello) = recv_server(&mut ws_dup).await? else {
        return Err("expected Hello".into());
    };
    let signing_key = SigningKey::from_bytes(&[61u8; 32]);
    let pubkey = signing_key.verifying_key().to_bytes();
    let nick = Nickname::from_str_checked("LimitA")?;
    let client_nonce = [61u8; 16];
    let Some(pow_nonce) = solve_pow(
        &hello.challenge_nonce,
        &client_nonce,
        hello.pow_difficulty,
        200_000,
    ) else {
        return Err("pow failed".into());
    };
    let transcript = build_auth_transcript(
        SignatureAlgorithm::Ed25519,
        key_a,
        &hello.challenge_nonce,
        &client_nonce,
        hello.expires_at_s,
        &nick,
    );
    let sig = signing_key.sign(transcript.as_bytes()).to_bytes();
    send_client(
        &mut ws_dup,
        &ClientMessage::Auth(ClientAuth {
            alg: SignatureAlgorithm::Ed25519,
            key_id: key_a,
            public_key: pubkey,
            client_nonce,
            pow_nonce,
            nickname: nick,
            signature: sig,
        }),
    )
    .await?;
    let ServerMessage::Error(key_err) = recv_server(&mut ws_dup).await? else {
        return Err("expected max_per_key RateLimited".into());
    };
    assert_eq!(key_err.code, ProtocolErrorCode::RateLimited);
    drop(ws_dup);

    send_client(&mut ws_a, &ClientMessage::Ping { seq: 1 }).await?;
    send_client(&mut ws_a, &ClientMessage::Ping { seq: 2 }).await?;
    send_client(&mut ws_a, &ClientMessage::Ping { seq: 3 }).await?;
    let mut saw_rate_limit = false;
    for _ in 0..3 {
        if let ServerMessage::Error(e) = recv_server(&mut ws_a).await?
            && e.code == ProtocolErrorCode::RateLimited
        {
            saw_rate_limit = true;
        }
    }
    assert!(saw_rate_limit);

    let (ws_b, _, _) = connect_and_auth(addr, [62u8; 32], "LimitB").await?;
    let (ws_c, _, _) = connect_and_auth(addr, [63u8; 32], "LimitC").await?;
    assert!(connect_async(&url).await.is_err());
    drop(ws_a);
    drop(ws_b);
    drop(ws_c);

    for _ in 0..40 {
        if server.limiter().active_connections() == 0 && server.hub().active_location_count() == 0 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    assert_eq!(server.limiter().active_connections(), 0);
    assert_eq!(server.hub().active_location_count(), 0);
    server.shutdown().await?;
    Ok(())
}

#[tokio::test]
async fn slow_consumer_eviction_releases_leases_and_hub_location()
-> Result<(), Box<dyn std::error::Error>> {
    let mut cfg = test_config();
    cfg.outbound_queue_capacity = 1;
    cfg.max_frames_per_sec = 200;
    cfg.frame_burst = 200;
    let server = ServerInstance::start(cfg, LoadedRules::synthetic()?).await?;
    let addr = server.local_addr();

    let (mut slow_ws, key_slow, _) = connect_and_auth(addr, [71u8; 32], "Slow").await?;
    for seq in 0..128u32 {
        if send_client(&mut slow_ws, &ClientMessage::Ping { seq })
            .await
            .is_err()
        {
            break;
        }
    }
    for _ in 0..40 {
        if server.limiter().active_for_key(key_slow) == 0
            && server.hub().active_location_count() == 0
        {
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    assert_eq!(server.limiter().active_for_key(key_slow), 0);
    assert_eq!(server.hub().active_location_count(), 0);
    drop(slow_ws);
    server.shutdown().await?;
    Ok(())
}

#[tokio::test]
async fn malformed_frame_delivers_error_and_max_rooms_caps_queue_matches()
-> Result<(), Box<dyn std::error::Error>> {
    let mut cfg = test_config();
    cfg.max_rooms = 1;
    let server = ServerInstance::start(cfg, LoadedRules::synthetic()?).await?;
    let addr = server.local_addr();
    let team = BattleTeamSnapshot::new(&[monster(300, 40, 40, 40)])?;

    let (mut bad, _, _) = connect_and_auth(addr, [81u8; 32], "Bad").await?;
    bad.send(Message::Binary(vec![0xFF, 0x00, 0x01].into()))
        .await?;
    let ServerMessage::Error(mal) = recv_server(&mut bad).await? else {
        return Err("expected MalformedFrame error before close".into());
    };
    assert_eq!(mal.code, ProtocolErrorCode::MalformedFrame);

    let (_ws0, _ws1, _) = start_matched_pair(addr, ([82u8; 32], [83u8; 32]), (team, team)).await?;
    let (mut ws2, _, _) = connect_and_auth(addr, [84u8; 32], "Third").await?;
    let (mut ws3, _, _) = connect_and_auth(addr, [85u8; 32], "Fourth").await?;
    send_client(
        &mut ws2,
        &ClientMessage::QueueJoin(QueueJoin {
            league: League::Vanilla,
            team,
        }),
    )
    .await?;
    let _ = recv_server(&mut ws2).await?;
    send_client(
        &mut ws3,
        &ClientMessage::QueueJoin(QueueJoin {
            league: League::Vanilla,
            team,
        }),
    )
    .await?;
    let ServerMessage::Error(full) = recv_server(&mut ws3).await? else {
        return Err("expected RoomFull when max_rooms reached".into());
    };
    assert_eq!(full.code, ProtocolErrorCode::RoomFull);

    server.shutdown().await?;
    Ok(())
}

#[tokio::test]
async fn failed_sqlite_match_never_announces_uncommitted_points()
-> Result<(), Box<dyn std::error::Error>> {
    let nonce = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)?
        .as_nanos();
    let path = std::env::temp_dir().join(format!("match-reject-{nonce}.sqlite"));
    assert!(!path.exists());
    let cfg = ServerConfig {
        storage: StorageLocation::File(path.clone()),
        ..test_config()
    };
    let server = ServerInstance::start(cfg, LoadedRules::synthetic()?).await?;
    let team = BattleTeamSnapshot::new(&[monster(200, 100, 100, 100)])?;
    let (mut a, mut b, id) =
        start_matched_pair(server.local_addr(), ([1; 32], [2; 32]), (team, team)).await?;
    server.storage().flush().await?;
    let db = rusqlite::Connection::open(&path)?;
    assert_eq!(server.hub().active_match_count(), 1);
    let before = server.storage().snapshots();
    db.execute_batch("CREATE TRIGGER reject_insert BEFORE INSERT ON matches BEGIN SELECT RAISE(ABORT,'write rejected'); END;")?;
    send_client(&mut a, &ClientMessage::Forfeit { match_id: id }).await?;
    for ws in [&mut a, &mut b] {
        let ServerMessage::MatchEnded(end) = recv_server(ws).await? else {
            return Err("missing end".into());
        };
        assert_eq!((end.rating_delta_p0, end.rating_delta_p1), (0, 0));
        assert_eq!(end.match_id, id);
        assert_eq!(end.winner_side, 1);
        assert_eq!(end.reason, MatchEndReason::Forfeit);
        let ServerMessage::Error(error) = recv_server(ws).await? else {
            return Err("missing persistence error".into());
        };
        assert_eq!(error.code, ProtocolErrorCode::InternalError);
        assert_eq!(error.detail_code, 3);
    }
    server.storage().flush().await?;
    assert_eq!(
        db.query_row("SELECT COUNT(*) FROM matches", [], |row| row
            .get::<_, u32>(0))?,
        0
    );
    assert_eq!(server.storage().snapshots().vanilla.entries.len(), 0);
    assert_eq!(server.hub().active_match_count(), 0);
    assert_eq!(before, server.storage().snapshots());
    assert!(server.storage().is_stale());
    assert_eq!(server.storage().error_count(), 1);
    drop((a, b, db));
    server.shutdown().await?;
    std::fs::remove_file(path)?;
    Ok(())
}
