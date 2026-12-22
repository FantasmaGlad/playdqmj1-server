#![allow(
    dead_code,
    reason = "each test crate uses a different subset of these helpers"
)]

use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::path::{Path, PathBuf};
use std::time::Duration;

use ed25519_dalek::{Signer, SigningKey};
use futures_util::{SinkExt, StreamExt};
use playdqmj1_core::proto::{
    BattleTeamSnapshot, ClientAction, ClientAuth, ClientMessage, KeyId, League, MAX_FRAME_LEN,
    MAX_TEAM_SIZE, MatchEnded, Nickname, QueueJoin, RoomCreate, RoomJoin, RoomRole, ServerHello,
    ServerMessage, SignatureAlgorithm, SubmitTurnOrders, TeamMonster, build_auth_transcript,
    decode_server_frame, encode_client_frame, solve_pow,
};
use playdqmj1_core::sim::ActionKind;
use playdqmj1_server::{LoadedRules, ServerConfig, ServerInstance, StorageLocation};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio::time::timeout;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::tungstenite::protocol::CloseFrame;
use tokio_tungstenite::{MaybeTlsStream, WebSocketStream, connect_async};

pub type TestResult<T = ()> = Result<T, Box<dyn std::error::Error>>;
pub type TestWs = WebSocketStream<MaybeTlsStream<TcpStream>>;

pub fn monster(hp: u16, atk: u16, def: u16, agi: u16) -> TeamMonster {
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

pub async fn send_client(
    ws: &mut TestWs,
    msg: &ClientMessage,
) -> Result<(), Box<dyn std::error::Error>> {
    let mut buf = [0u8; MAX_FRAME_LEN];
    let len = encode_client_frame(msg, &mut buf)?;
    ws.send(Message::Binary(buf[..len].to_vec().into())).await?;
    Ok(())
}

pub async fn recv_server(ws: &mut TestWs) -> Result<ServerMessage, Box<dyn std::error::Error>> {
    loop {
        let Some(frame) = timeout(Duration::from_secs(5), ws.next()).await? else {
            return Err("websocket closed unexpectedly".into());
        };
        if let Message::Binary(bytes) = frame? {
            return Ok(decode_server_frame(&bytes)?);
        }
    }
}

pub async fn close_frame(ws: &mut TestWs) -> TestResult<Option<CloseFrame>> {
    let mut closed = None;
    while let Some(received) = timeout(Duration::from_secs(5), ws.next()).await? {
        if let Message::Close(frame) = received? {
            closed = frame;
        }
    }
    Ok(closed)
}

pub async fn connect_and_auth(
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

pub async fn metric(admin: SocketAddr, name: &str) -> Result<u64, Box<dyn std::error::Error>> {
    let mut tcp = TcpStream::connect(admin).await?;
    tcp.write_all(b"GET /metrics HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n")
        .await?;
    let mut page = String::new();
    timeout(Duration::from_secs(5), tcp.read_to_string(&mut page)).await??;
    let value = page
        .lines()
        .find_map(|line| line.strip_prefix(name)?.strip_prefix(' '))
        .ok_or_else(|| format!("no metric {name}"))?;
    Ok(value.parse()?)
}

pub fn single_order(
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

pub fn test_config() -> ServerConfig {
    ServerConfig {
        admin_bind_addr: SocketAddr::from(([127, 0, 0, 1], 0)),
        bind_addr: SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0),
        storage: StorageLocation::InMemory,
        pow_difficulty: 4,
        db_batch_ms: 10,
        ..ServerConfig::default()
    }
}

pub struct Folder(PathBuf);

impl Folder {
    pub fn new() -> TestResult<Self> {
        let mut nonce = [0u8; 8];
        playdqmj1_server::auth::fill_random_bytes(&mut nonce)?;
        let name = format!("playdqmj1-test-{:016x}", u64::from_le_bytes(nonce));
        let path = std::env::temp_dir().join(name);
        std::fs::create_dir(&path)?;
        Ok(Self(path))
    }

    pub fn path(&self) -> &Path {
        &self.0
    }

    pub fn database(&self) -> PathBuf {
        self.0.join("state.sqlite3")
    }

    pub fn lock_database(&self) -> TestResult<rusqlite::Connection> {
        let external = rusqlite::Connection::open(self.database())?;
        external.execute_batch("BEGIN IMMEDIATE")?;
        Ok(external)
    }

    pub async fn serve(
        &self,
        change: impl FnOnce(&mut ServerConfig),
    ) -> TestResult<ServerInstance> {
        let mut config = test_config();
        config.storage = StorageLocation::File(self.database());
        change(&mut config);
        Ok(ServerInstance::start(config, LoadedRules::synthetic()?).await?)
    }

    pub fn write_tables(&self) -> TestResult {
        let mut species = vec![0u8; 8 + 2 * 136];
        species[..4].copy_from_slice(b"EKT\0");
        species[4] = 2;
        for cap in species[8 + 136 + 0x1C..][..12].as_chunks_mut().0 {
            *cap = 500u16.to_le_bytes();
        }
        std::fs::write(self.0.join("DamageTbl.bin"), vec![0u8; 256 * 8])?;
        std::fs::write(self.0.join("TokugiDataTbl.bin"), vec![0u8; 256 * 40])?;
        std::fs::write(self.0.join("EnmyKindTbl.bin"), species)?;
        Ok(())
    }
}

impl Drop for Folder {
    fn drop(&mut self) {
        if let Err(err) = std::fs::remove_dir_all(&self.0) {
            eprintln!("temporary folder left behind: {err}");
        }
    }
}

pub fn team(hp: u16, attack: u16) -> TestResult<BattleTeamSnapshot> {
    Ok(BattleTeamSnapshot::new(&[monster(hp, attack, 10, 50)])?)
}

pub async fn login(addr: SocketAddr, seed: u8) -> TestResult<TestWs> {
    Ok(connect_and_auth(addr, [seed; 32], "Player").await?.0)
}

async fn started(ws: &mut TestWs) -> TestResult<u64> {
    match recv_server(ws).await? {
        ServerMessage::MatchStarted(start) => Ok(start.match_id),
        other => Err(format!("expected MatchStarted, got {other:?}").into()),
    }
}

pub async fn ended(ws: &mut TestWs) -> TestResult<MatchEnded> {
    match recv_server(ws).await? {
        ServerMessage::MatchEnded(end) => Ok(end),
        other => Err(format!("expected MatchEnded, got {other:?}").into()),
    }
}

pub async fn join_queue(ws: &mut TestWs, team: BattleTeamSnapshot) -> TestResult {
    let league = League::Vanilla;
    send_client(ws, &ClientMessage::QueueJoin(QueueJoin { league, team })).await
}

pub async fn start_ranked(
    first: &mut TestWs,
    second: &mut TestWs,
    teams: [BattleTeamSnapshot; 2],
) -> TestResult<u64> {
    join_queue(first, teams[0]).await?;
    let ServerMessage::QueueStatus(_) = recv_server(first).await? else {
        return Err("expected QueueStatus".into());
    };
    join_queue(second, teams[1]).await?;
    started(second).await?;
    started(first).await
}

pub async fn start_private(
    host: &mut TestWs,
    guest: &mut TestWs,
    spectator: Option<&mut TestWs>,
) -> TestResult<u64> {
    let create = ClientMessage::RoomCreate(RoomCreate {
        league: League::Untested,
        allow_spectators: spectator.is_some(),
        team: team(200, 180)?,
    });
    send_client(host, &create).await?;
    let ServerMessage::RoomCreated(room) = recv_server(host).await? else {
        return Err("expected RoomCreated".into());
    };
    let code = room.code;
    let mut watch = None;
    if let Some(ws) = spectator {
        let role = RoomRole::Spectator;
        send_client(
            ws,
            &ClientMessage::RoomJoin(RoomJoin {
                code,
                role,
                team: None,
            }),
        )
        .await?;
        let ServerMessage::RoomCreated(_) = recv_server(ws).await? else {
            return Err("expected RoomCreated".into());
        };
        watch = Some(ws);
    }
    let role = RoomRole::Player;
    let team = Some(team(200, 180)?);
    send_client(
        guest,
        &ClientMessage::RoomJoin(RoomJoin { code, role, team }),
    )
    .await?;
    if let Some(ws) = watch {
        started(ws).await?;
    }
    started(guest).await?;
    started(host).await
}
