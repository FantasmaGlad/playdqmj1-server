mod common;

use std::time::Duration;

use common::client::{
    Anonymous, Client, close_frame, message, next_frame, send_message, sign_login,
};
use common::{PATIENCE, TestResult, metric, start, wait_until};
use futures_util::{SinkExt, StreamExt};
use playdqmj1_core::proto::{
    ClientMessage, ErrorDetail, MAX_CLIENT_FRAME, PROTO_VERSION, ProtocolErrorCode, ServerMessage,
};
use tokio::io::AsyncWriteExt;
use tokio::time::timeout;
use tokio_tungstenite::connect_async;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::tungstenite::protocol::frame::coding::CloseCode;

#[tokio::test]
async fn a_client_close_is_answered_before_and_after_login() -> TestResult {
    let server = start(|_| {}).await?;
    let addr = server.local_addr();
    let mut anonymous = Anonymous::connect(addr).await?;
    let mut player = Client::connect(addr, 71).await?;
    for ws in [&mut anonymous.ws, &mut player.ws] {
        let normal = tokio_tungstenite::tungstenite::protocol::CloseFrame {
            code: CloseCode::Normal,
            reason: "".into(),
        };
        ws.close(Some(normal)).await?;
        let echoed = close_frame(ws).await?.ok_or("close reply")?;
        assert_eq!(echoed.code, CloseCode::Normal);
    }
    wait_until(|| server.limiter().active_connections() == 0).await?;
    assert_eq!(server.hub().session_count(), 0);
    server.shutdown().await?;
    Ok(())
}

#[tokio::test]
async fn a_stop_closes_every_session_with_its_own_code() -> TestResult {
    let server = start(|_| {}).await?;
    let addr = server.local_addr();
    let mut anonymous = Anonymous::connect(addr).await?;
    let mut player = Client::connect(addr, 72).await?;
    let stopped = tokio::spawn(server.shutdown());
    for ws in [&mut anonymous.ws, &mut player.ws] {
        let closed = close_frame(ws).await?.ok_or("close frame")?;
        assert_eq!(closed.code, CloseCode::Away);
    }
    timeout(PATIENCE, stopped).await???;
    Ok(())
}

#[tokio::test]
async fn unreadable_frames_are_explained_then_closed() -> TestResult {
    let server = start(|_| {}).await?;
    let addr = server.local_addr();
    let mut old = b"DQMP\x01\x09\x04\x00".to_vec();
    old.extend([0; 4]);
    let version = ErrorDetail::Other(u16::from(PROTO_VERSION));
    for (frame, code, detail) in [
        (
            vec![0xFF, 0, 1],
            ProtocolErrorCode::MalformedFrame,
            ErrorDetail::Other(0),
        ),
        (old, ProtocolErrorCode::UnsupportedVersion, version),
    ] {
        let mut anonymous = Anonymous::connect(addr).await?;
        let mut player = Client::connect(addr, 73).await?;
        for ws in [&mut anonymous.ws, &mut player.ws] {
            ws.send(Message::Binary(frame.clone().into())).await?;
            let reply = next_frame(ws).await?;
            let ServerMessage::Error(error) = message(&reply)? else {
                return Err("expected an error".into());
            };
            assert_eq!((error.code, error.detail), (code, detail));
            let closed = close_frame(ws).await?.ok_or("close frame")?;
            assert_eq!(closed.code, CloseCode::Protocol);
        }
    }
    server.shutdown().await?;
    Ok(())
}

#[tokio::test]
async fn text_and_oversized_frames_end_the_session() -> TestResult {
    let server = start(|_| {}).await?;
    let addr = server.local_addr();
    for frame in [
        Message::Text("DQMP".into()),
        Message::Binary(vec![0; 4_096].into()),
    ] {
        let mut player = Client::connect(addr, 74).await?;
        player.ws.send(frame).await?;
        wait_until(|| server.hub().session_count() == 0).await?;
    }
    server.shutdown().await?;
    Ok(())
}

#[tokio::test]
async fn unknown_optional_frames_are_ignored() -> TestResult {
    let server = start(|_| {}).await?;
    let mut player = Client::connect(server.local_addr(), 75).await?;
    let optional = b"DQMP\x02\xFF\x01\x00\x2A".to_vec();
    player.ws.send(Message::Binary(optional.into())).await?;
    player.send(&ClientMessage::Ping { seq: 9 }).await?;
    let reply = player.receive().await?;
    let ServerMessage::Pong { seq: 9, .. } = message(&reply)? else {
        return Err("expected the pong".into());
    };
    server.shutdown().await?;
    Ok(())
}

#[tokio::test]
async fn logins_are_refused_with_a_reason() -> TestResult {
    let server = start(|config| {
        config.max_per_key = 1;
        config.auth_timeout_secs = 1;
    })
    .await?;
    let addr = server.local_addr();
    let _first = Client::connect(addr, 76).await?;
    let mut twice = Anonymous::connect(addr).await?;
    let same_key = ClientMessage::Auth(twice.sign_login([76; 32], "P76")?);
    let mut forged = Anonymous::connect(addr).await?;
    let mut altered = forged.sign_login([77; 32], "P77")?;
    altered.signature[0] ^= 1;
    let mut early = Anonymous::connect(addr).await?;
    let mut relayed = Anonymous::connect(addr).await?;
    let elsewhere = sign_login("play.example.test", &relayed.hello, [78; 32], "P78")?;
    for (ws, sent, code, detail) in [
        (&mut twice.ws, same_key, ProtocolErrorCode::RateLimited, 1),
        (
            &mut forged.ws,
            ClientMessage::Auth(altered),
            ProtocolErrorCode::AuthFailed,
            2,
        ),
        (
            &mut relayed.ws,
            ClientMessage::Auth(elsewhere),
            ProtocolErrorCode::AuthFailed,
            2,
        ),
        (
            &mut early.ws,
            ClientMessage::QueueLeave,
            ProtocolErrorCode::AuthFailed,
            1,
        ),
    ] {
        send_message(ws, &sent).await?;
        let reply = next_frame(ws).await?;
        let ServerMessage::Error(error) = message(&reply)? else {
            return Err("expected an error".into());
        };
        assert_eq!(
            (error.code, error.detail),
            (code, ErrorDetail::Other(detail))
        );
        let closed = close_frame(ws).await?.ok_or("close frame")?;
        assert_eq!(closed.code, CloseCode::Policy);
    }
    let mut silent = Anonymous::connect(addr).await?;
    let closed = close_frame(&mut silent.ws).await?.ok_or("close frame")?;
    assert_eq!(closed.reason, "login refused");
    server.shutdown().await?;
    Ok(())
}

#[tokio::test]
async fn sessions_of_one_address_are_capped_and_freed() -> TestResult {
    let server = start(|config| config.max_per_ip = 2).await?;
    let addr = server.local_addr();
    let held = [
        Client::connect(addr, 78).await?,
        Client::connect(addr, 79).await?,
    ];
    assert!(connect_async(format!("ws://{addr}/ws")).await.is_err());
    drop(held);
    wait_until(|| server.limiter().active_connections() == 0).await?;
    assert_eq!(server.hub().session_count(), 0);
    let _next = Client::connect(addr, 78).await?;
    server.shutdown().await?;
    Ok(())
}

#[tokio::test]
async fn control_frames_spend_the_frame_budget() -> TestResult {
    let server = start(|config| {
        config.max_frames_per_sec = 1;
        config.frame_burst = 5;
    })
    .await?;
    let addr = server.local_addr();
    let mut tolerated = Anonymous::connect(addr).await?;
    tolerated.ws.send(Message::Ping("a".into())).await?;
    let login = ClientMessage::Auth(tolerated.sign_login([80; 32], "P80")?);
    send_message(&mut tolerated.ws, &login).await?;
    let reply = next_frame(&mut tolerated.ws).await?;
    assert!(matches!(message(&reply)?, ServerMessage::AuthAccepted(_)));
    for _ in 0..5 {
        tolerated.ws.send(Message::Ping("b".into())).await?;
    }
    let reply = next_frame(&mut tolerated.ws).await?;
    let ServerMessage::Error(error) = message(&reply)? else {
        return Err("expected an error".into());
    };
    assert_eq!(error.code, ProtocolErrorCode::RateLimited);
    let closed = close_frame(&mut tolerated.ws).await?.ok_or("close frame")?;
    assert_eq!(
        (closed.code, closed.reason.as_str()),
        (CloseCode::Policy, "too many frames")
    );
    let mut flooding = Anonymous::connect(addr).await?;
    for _ in 0..6 {
        flooding.ws.send(Message::Ping("c".into())).await?;
    }
    let closed = close_frame(&mut flooding.ws).await?.ok_or("close frame")?;
    assert_eq!(closed.reason, "too many frames");
    let evicted = "playdqmj1_websocket_evictions_total{cause=\"frame_rate\"}";
    assert_eq!(metric(server.admin_addr(), evicted).await?, 2);
    server.shutdown().await?;
    Ok(())
}

#[tokio::test]
async fn a_slow_reader_is_evicted_once_and_frees_its_leases() -> TestResult {
    let server = start(|config| {
        config.outbound_queue_capacity = 1;
        config.max_frames_per_sec = 1_000_000;
        config.frame_burst = 1_000_000;
        config.send_timeout_secs = 1;
    })
    .await?;
    let mut slow = Client::connect(server.local_addr(), 81).await?;
    let flood = async {
        for seq in 0.. {
            if slow.send(&ClientMessage::Ping { seq }).await.is_err() {
                break;
            }
        }
    };
    let evicted = wait_until(|| server.limiter().active_for_key(slow_key()) == 0);
    tokio::select! {
        () = flood => {}
        ended = evicted => ended?,
    }
    wait_until(|| server.hub().session_count() == 0).await?;
    let page = common::metrics(server.admin_addr()).await?;
    let count = |cause: &str| {
        let name = format!("playdqmj1_websocket_evictions_total{{cause=\"{cause}\"}} 1");
        usize::from(page.contains(&name))
    };
    assert_eq!(count("queue_full") + count("stalled"), 1, "{page}");
    server.shutdown().await?;
    Ok(())
}

fn slow_key() -> playdqmj1_core::proto::KeyId {
    use playdqmj1_core::proto::{KeyId, SignatureAlgorithm};
    let key = ed25519_dalek::SigningKey::from_bytes(&[81; 32]);
    KeyId::derive(SignatureAlgorithm::Ed25519, &key.verifying_key().to_bytes())
}

#[tokio::test]
async fn a_player_who_answers_the_pings_stays_connected() -> TestResult {
    let server = start(|config| {
        config.ping_interval_secs = 1;
        config.idle_timeout_secs = 2;
    })
    .await?;
    let mut player = Client::connect(server.local_addr(), 82).await?;
    let quiet = timeout(Duration::from_secs(3), player.receive()).await;
    assert!(quiet.is_err(), "{quiet:?}");
    assert_eq!(server.hub().session_count(), 1);
    server.shutdown().await?;
    Ok(())
}

#[tokio::test]
async fn a_frame_over_the_limit_is_refused_by_its_header() -> TestResult {
    const FINAL_BINARY: u8 = 0x82;
    const MASKED_WITH_A_64_BIT_LENGTH: u8 = 0xFF;
    let server = start(|_| {}).await?;
    let mut player = Client::connect(server.local_addr(), 84).await?;
    let mut header = vec![FINAL_BINARY, MASKED_WITH_A_64_BIT_LENGTH];
    header.extend((MAX_CLIENT_FRAME as u64 + 1).to_be_bytes());
    header.extend([0; 4]);
    player.ws.get_mut().write_all(&header).await?;
    wait_until(|| server.hub().session_count() == 0).await?;
    server.shutdown().await?;
    Ok(())
}

#[tokio::test]
async fn a_dead_connection_is_pinged_then_evicted() -> TestResult {
    let server = start(|config| {
        config.ping_interval_secs = 1;
        config.idle_timeout_secs = 2;
    })
    .await?;
    let mut frozen = Client::connect(server.local_addr(), 83).await?;
    wait_until(|| server.hub().session_count() == 0).await?;
    let received = timeout(PATIENCE, frozen.ws.next()).await?;
    let pinged = received.ok_or("ping")??;
    assert!(matches!(pinged, Message::Ping(_)), "{pinged:?}");
    let closed = frozen.closed().await?.ok_or("close frame")?;
    assert_eq!(
        (closed.code, closed.reason.as_str()),
        (CloseCode::Policy, "idle connection")
    );
    let evicted = "playdqmj1_websocket_evictions_total{cause=\"idle\"}";
    assert_eq!(metric(server.admin_addr(), evicted).await?, 1);
    server.shutdown().await?;
    Ok(())
}

#[tokio::test]
async fn fragments_over_the_limit_together_end_the_session() -> TestResult {
    const UNFINISHED: [u8; 2] = [0x02, 0x00];
    const MASKED_WITH_A_16_BIT_LENGTH: u8 = 0xFE;
    let length = u16::try_from(MAX_CLIENT_FRAME / 2 + 1)?;
    let server = start(|_| {}).await?;
    let mut player = Client::connect(server.local_addr(), 85).await?;
    for kind in UNFINISHED {
        assert_eq!(server.hub().session_count(), 1);
        let mut fragment = vec![kind, MASKED_WITH_A_16_BIT_LENGTH];
        fragment.extend(length.to_be_bytes());
        fragment.resize(fragment.len() + 4 + usize::from(length), 0);
        player.ws.get_mut().write_all(&fragment).await?;
    }
    wait_until(|| server.hub().session_count() == 0).await?;
    server.shutdown().await?;
    Ok(())
}
