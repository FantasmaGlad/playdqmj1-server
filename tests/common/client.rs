use std::net::SocketAddr;

use axum::body::Bytes;
use ed25519_dalek::{Signer, SigningKey};
use futures_util::{SinkExt, StreamExt};
use playdqmj1_core::proto::{
    AuthAccepted, AuthClaims, Board, ClientAuth, ClientMessage, Incoming, KeyId, League,
    MAX_CLIENT_FRAME, MatchEnded, MatchStarted, Nickname, OPTIONAL_KIND, OpponentState,
    ProtocolErrorFrame, QueueJoin, RoomCode, RoomCreate, RoomJoin, SEED_LEN, ServerHello,
    ServerMessage, ServerName, ShownEvent, SignatureAlgorithm, TURN_DIGEST_LEN, Team, TurnResolved,
    Version, build_auth_transcript, decode_server_frame, encode_client_frame, solve_pow,
};
use tokio::net::TcpStream;
use tokio::time::timeout;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::tungstenite::protocol::CloseFrame;
use tokio_tungstenite::{MaybeTlsStream, WebSocketStream, connect_async};

use super::{PATIENCE, SERVER_NAME, TestResult, attack};

pub type TestWs = WebSocketStream<MaybeTlsStream<TcpStream>>;

pub struct Client {
    pub ws: TestWs,
    pub key_id: KeyId,
    pub hello: ServerHello,
    pub accepted: AuthAccepted,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Turn {
    pub match_id: u64,
    pub number: u16,
    pub digest: [u8; TURN_DIGEST_LEN],
    pub next_deadline_ms: Option<u64>,
    pub board: Board,
    pub events: Vec<ShownEvent>,
}

impl From<&TurnResolved<'_>> for Turn {
    fn from(resolved: &TurnResolved<'_>) -> Self {
        Self {
            match_id: resolved.match_id,
            number: resolved.turn,
            digest: resolved.turn_digest,
            next_deadline_ms: resolved.next_deadline_ms.map(std::num::NonZeroU64::get),
            board: resolved.board,
            events: resolved.events.iter().collect(),
        }
    }
}

pub struct Anonymous {
    pub ws: TestWs,
    pub hello: ServerHello,
}

impl Anonymous {
    pub async fn connect(addr: SocketAddr) -> TestResult<Self> {
        let (mut ws, _) = connect_async(format!("ws://{addr}/ws")).await?;
        let frame = next_frame(&mut ws).await?;
        match message(&frame)? {
            ServerMessage::Hello(hello) => Ok(Self { ws, hello }),
            other => Err(format!("expected Hello, got {other:?}").into()),
        }
    }

    pub fn sign_login(&self, seed: [u8; 32], nickname: &str) -> TestResult<ClientAuth> {
        sign_login(SERVER_NAME, &self.hello, seed, nickname)
    }
}

pub fn sign_login(
    server_name: &str,
    hello: &ServerHello,
    seed: [u8; 32],
    nickname: &str,
) -> TestResult<ClientAuth> {
    let server_name = ServerName::parse(server_name)?;
    let key = SigningKey::from_bytes(&seed);
    let public_key = key.verifying_key().to_bytes();
    let alg = SignatureAlgorithm::Ed25519;
    let client_nonce = [seed[0]; 16];
    let nonce = &hello.challenge_nonce;
    let pow_nonce = solve_pow(nonce, &client_nonce, hello.pow_difficulty, 200_000);
    let claims = AuthClaims {
        alg,
        key_id: KeyId::derive(alg, &public_key),
        public_key,
        client_nonce,
        pow_nonce: pow_nonce.ok_or("pow")?,
        nickname: Nickname::from_str_checked(nickname)?,
        client_version: Version::default(),
        capabilities: 0,
    };
    let transcript = build_auth_transcript(&server_name, nonce, hello.expires_at_ms, &claims)?;
    Ok(ClientAuth {
        claims,
        signature: key.sign(transcript.as_bytes()).to_bytes(),
    })
}

impl Client {
    pub async fn connect(addr: SocketAddr, seed: u8) -> TestResult<Self> {
        Self::connect_with(addr, [seed; 32], &format!("P{seed}")).await
    }

    pub async fn connect_with(
        addr: SocketAddr,
        seed: [u8; 32],
        nickname: &str,
    ) -> TestResult<Self> {
        let mut anonymous = Anonymous::connect(addr).await?;
        let auth = anonymous.sign_login(seed, nickname)?;
        send_message(&mut anonymous.ws, &ClientMessage::Auth(auth)).await?;
        let frame = next_frame(&mut anonymous.ws).await?;
        match message(&frame)? {
            ServerMessage::AuthAccepted(accepted) => Ok(Self {
                ws: anonymous.ws,
                key_id: auth.claims.key_id,
                hello: anonymous.hello,
                accepted,
            }),
            other => Err(format!("expected AuthAccepted, got {other:?}").into()),
        }
    }

    pub async fn send(&mut self, message: &ClientMessage) -> TestResult {
        send_message(&mut self.ws, message).await
    }

    pub async fn receive(&mut self) -> TestResult<Bytes> {
        next_frame(&mut self.ws).await
    }

    async fn expect<T>(
        &mut self,
        expected: &str,
        pick: impl Fn(&ServerMessage<'_>) -> Option<T>,
    ) -> TestResult<T> {
        loop {
            let frame = self.receive().await?;
            let message = message(&frame)?;
            if let Some(picked) = pick(&message) {
                return Ok(picked);
            }
            if message.kind() & OPTIONAL_KIND == 0 {
                return Err(format!("expected {expected}, got {message:?}").into());
            }
        }
    }

    pub async fn started(&mut self) -> TestResult<MatchStarted> {
        self.expect("MatchStarted", |message| match message {
            ServerMessage::MatchStarted(started) => Some(*started),
            _ => None,
        })
        .await
    }

    pub async fn ended(&mut self) -> TestResult<MatchEnded> {
        self.expect("MatchEnded", |message| match message {
            ServerMessage::MatchEnded(ended) => Some(*ended),
            _ => None,
        })
        .await
    }

    pub async fn seed(&mut self) -> TestResult<(u64, [u8; SEED_LEN])> {
        self.expect("SeedPublished", |message| match message {
            ServerMessage::SeedPublished { match_id, seed } => Some((*match_id, *seed)),
            _ => None,
        })
        .await
    }

    pub async fn error(&mut self) -> TestResult<ProtocolErrorFrame> {
        self.expect("Error", |message| match message {
            ServerMessage::Error(error) => Some(*error),
            _ => None,
        })
        .await
    }

    pub async fn orders_accepted(&mut self) -> TestResult<u16> {
        self.expect("OrdersAccepted", |message| match message {
            ServerMessage::OrdersAccepted { turn, .. } => Some(*turn),
            _ => None,
        })
        .await
    }

    pub async fn turn(&mut self) -> TestResult<Turn> {
        self.expect("TurnResolved", |message| match message {
            ServerMessage::TurnResolved(resolved) => Some(Turn::from(resolved)),
            _ => None,
        })
        .await
    }

    pub async fn turn_or_end(&mut self) -> TestResult<Result<Turn, MatchEnded>> {
        self.expect("TurnResolved or MatchEnded", |message| match message {
            ServerMessage::TurnResolved(resolved) => Some(Ok(Turn::from(resolved))),
            ServerMessage::MatchEnded(ended) => Some(Err(*ended)),
            _ => None,
        })
        .await
    }

    pub async fn notice(&mut self) -> TestResult<u64> {
        self.expect("Notice", |message| match message {
            ServerMessage::Notice(notice) => Some(notice.at_ms),
            _ => None,
        })
        .await
    }

    pub async fn opponent(&mut self) -> TestResult<OpponentState> {
        self.expect("OpponentStatus", |message| match message {
            ServerMessage::OpponentStatus(status) => Some(status.state),
            _ => None,
        })
        .await
    }

    pub async fn room_members(&mut self) -> TestResult<(u8, u16)> {
        self.expect("RoomStatus", |message| match message {
            ServerMessage::RoomStatus(status) => Some((status.players, status.spectators)),
            _ => None,
        })
        .await
    }

    pub async fn rematch_offered(&mut self) -> TestResult<u64> {
        self.expect("RematchOffered", |message| match message {
            ServerMessage::RematchOffered { match_id } => Some(*match_id),
            _ => None,
        })
        .await
    }

    pub async fn join_queue(&mut self, league: League, team: Team) -> TestResult {
        self.send(&ClientMessage::QueueJoin(QueueJoin { league, team }))
            .await
    }

    pub async fn queue_status(&mut self) -> TestResult<(League, u32)> {
        self.expect("QueueStatus", |message| match message {
            ServerMessage::QueueStatus(status) => Some((status.league, status.waiting_count)),
            _ => None,
        })
        .await
    }

    pub async fn wait_in_queue(&mut self, league: League, team: Team) -> TestResult {
        self.join_queue(league, team).await?;
        assert_eq!(self.queue_status().await?, (league, 1));
        Ok(())
    }

    pub async fn give(&mut self, order: &ClientMessage) -> TestResult {
        self.send(order).await?;
        self.orders_accepted().await?;
        Ok(())
    }

    pub async fn create_room(
        &mut self,
        allow_spectators: bool,
        team: Team,
    ) -> TestResult<RoomCode> {
        self.send(&ClientMessage::RoomCreate(RoomCreate {
            league: League::Untested,
            allow_spectators,
            team,
        }))
        .await?;
        self.room_created().await
    }

    pub async fn room_created(&mut self) -> TestResult<RoomCode> {
        self.expect("RoomCreated", |message| match message {
            ServerMessage::RoomCreated(created) => Some(created.code),
            _ => None,
        })
        .await
    }

    pub async fn join_room(&mut self, code: RoomCode, team: Option<Team>) -> TestResult {
        self.send(&ClientMessage::RoomJoin(RoomJoin { code, team }))
            .await
    }

    pub async fn closed(&mut self) -> TestResult<Option<CloseFrame>> {
        close_frame(&mut self.ws).await
    }

    pub async fn stays_silent(&mut self) -> TestResult {
        let quiet = std::time::Duration::from_millis(50);
        match timeout(quiet, self.receive()).await {
            Err(_) => Ok(()),
            Ok(frame) => Err(format!("unexpected {:?}", message(&frame?)?).into()),
        }
    }
}

pub async fn ranked_match(
    addr: SocketAddr,
    seeds: [u8; 2],
    teams: [Team; 2],
) -> TestResult<(Client, Client, MatchStarted)> {
    let mut first = Client::connect(addr, seeds[0]).await?;
    let mut second = Client::connect(addr, seeds[1]).await?;
    let started = compete(&mut first, &mut second, teams).await?;
    Ok((first, second, started))
}

pub async fn compete(
    first: &mut Client,
    second: &mut Client,
    teams: [Team; 2],
) -> TestResult<MatchStarted> {
    first.wait_in_queue(League::Vanilla, teams[0]).await?;
    second.join_queue(League::Vanilla, teams[1]).await?;
    let started = first.started().await?;
    let other = second.started().await?;
    assert_eq!(started.match_id, other.match_id);
    assert_eq!((started.your_side, other.your_side), (0, 1));
    Ok(started)
}

pub async fn fight(
    first: &mut Client,
    second: &mut Client,
    match_id: u64,
) -> TestResult<[Turn; 2]> {
    for turn in 0.. {
        first.give(&attack(match_id, turn, 0)?).await?;
        second.give(&attack(match_id, turn, 1)?).await?;
        let seen = [first.turn().await?, second.turn().await?];
        assert_eq!(seen.each_ref().map(|turn| turn.number), [turn; 2]);
        if seen[0].next_deadline_ms.is_none() {
            return Ok(seen);
        }
    }
    Err("the match never ended".into())
}

pub async fn private_match(
    addr: SocketAddr,
    seeds: [u8; 2],
    team: Team,
) -> TestResult<(Client, Client, RoomCode, MatchStarted)> {
    let mut host = Client::connect(addr, seeds[0]).await?;
    let mut guest = Client::connect(addr, seeds[1]).await?;
    let (code, started) = meet(&mut host, &mut guest, team).await?;
    Ok((host, guest, code, started))
}

pub async fn meet(
    host: &mut Client,
    guest: &mut Client,
    team: Team,
) -> TestResult<(RoomCode, MatchStarted)> {
    let code = host.create_room(true, team).await?;
    guest.join_room(code, Some(team)).await?;
    let started = host.started().await?;
    assert_eq!(guest.started().await?.match_id, started.match_id);
    Ok((code, started))
}

pub fn message(frame: &[u8]) -> TestResult<ServerMessage<'_>> {
    match decode_server_frame(frame)? {
        Incoming::Message(message) => Ok(message),
        Incoming::Ignorable { kind } => Err(format!("unknown optional frame {kind}").into()),
    }
}

pub async fn send_message(ws: &mut TestWs, message: &ClientMessage) -> TestResult {
    let mut buffer = [0; MAX_CLIENT_FRAME];
    let length = encode_client_frame(message, &mut buffer)?;
    ws.send(Message::Binary(buffer[..length].to_vec().into()))
        .await?;
    Ok(())
}

pub async fn next_frame(ws: &mut TestWs) -> TestResult<Bytes> {
    loop {
        let received = timeout(PATIENCE, ws.next()).await?;
        match received.ok_or("connection closed")?? {
            Message::Binary(frame) => return Ok(frame),
            Message::Close(frame) => return Err(format!("closed by the server: {frame:?}").into()),
            _ => {}
        }
    }
}

pub async fn close_frame(ws: &mut TestWs) -> TestResult<Option<CloseFrame>> {
    let mut closed = None;
    while let Some(received) = timeout(PATIENCE, ws.next()).await? {
        if let Message::Close(frame) = received? {
            closed = frame;
        }
    }
    Ok(closed)
}
