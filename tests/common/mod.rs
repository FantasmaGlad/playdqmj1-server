#![allow(
    dead_code,
    reason = "each test crate uses a different subset of these helpers"
)]

use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::time::Duration;

use ed25519_dalek::{Signer, SigningKey};
use futures_util::{SinkExt, StreamExt};
use playdqmj1_core::proto::{
    ClientAction, ClientAuth, ClientMessage, KeyId, MAX_FRAME_LEN, MAX_TEAM_SIZE, Nickname,
    ServerHello, ServerMessage, SignatureAlgorithm, SubmitTurnOrders, TeamMonster,
    build_auth_transcript, decode_server_frame, encode_client_frame, solve_pow,
};
use playdqmj1_core::sim::ActionKind;
use playdqmj1_server::{ServerConfig, StorageLocation};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio::time::timeout;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::{MaybeTlsStream, WebSocketStream, connect_async};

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
