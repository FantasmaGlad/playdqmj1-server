mod common;

use std::time::Duration;

use common::{
    TestWs, close_frame, connect_and_auth, metric, recv_server, send_client, test_config,
};
use futures_util::{SinkExt, StreamExt};
use playdqmj1_core::proto::{ClientMessage, MAX_FRAME_LEN, ProtocolErrorCode, ServerMessage};
use playdqmj1_server::{LoadedRules, ServerInstance};
use tokio::io::AsyncWriteExt;
use tokio::time::timeout;
use tokio_tungstenite::connect_async;
use tokio_tungstenite::tungstenite::Message;

const PATIENCE: Duration = Duration::from_secs(5);

async fn close_and_expect_reply(ws: &mut TestWs) -> Result<(), Box<dyn std::error::Error>> {
    ws.close(None).await?;
    assert!(
        is_closed_by_a_frame(ws).await?,
        "the server must answer the close frame"
    );
    Ok(())
}

async fn is_closed_by_a_frame(ws: &mut TestWs) -> Result<bool, Box<dyn std::error::Error>> {
    let mut closed = false;
    while let Some(frame) = timeout(PATIENCE, ws.next()).await? {
        closed |= matches!(frame?, Message::Close(_));
    }
    Ok(closed)
}

#[tokio::test]
async fn client_close_is_answered_before_and_after_auth() -> Result<(), Box<dyn std::error::Error>>
{
    let server = ServerInstance::start(test_config(), LoadedRules::synthetic()?).await?;
    let addr = server.local_addr();
    let (mut anonymous, _) = connect_async(format!("ws://{addr}/ws")).await?;
    let Some(Ok(Message::Binary(_))) = anonymous.next().await else {
        return Err("expected the server hello".into());
    };
    close_and_expect_reply(&mut anonymous).await?;
    let (mut player, _, _) = connect_and_auth(addr, [71u8; 32], "Closer").await?;
    close_and_expect_reply(&mut player).await?;
    server.shutdown().await?;
    Ok(())
}

#[tokio::test]
async fn shutdown_ends_sessions_that_never_authenticate() -> Result<(), Box<dyn std::error::Error>>
{
    let server = ServerInstance::start(test_config(), LoadedRules::synthetic()?).await?;
    let (mut anonymous, _) = connect_async(format!("ws://{}/ws", server.local_addr())).await?;
    let Some(Ok(Message::Binary(_))) = anonymous.next().await else {
        return Err("expected the server hello".into());
    };
    timeout(PATIENCE, server.shutdown()).await??;
    assert!(is_closed_by_a_frame(&mut anonymous).await?);
    Ok(())
}

#[tokio::test]
async fn control_frames_spend_the_frame_budget() -> Result<(), Box<dyn std::error::Error>> {
    let mut config = test_config();
    config.max_frames_per_sec = 1;
    config.frame_burst = 60;
    let server = ServerInstance::start(config, LoadedRules::synthetic()?).await?;
    let evictions = "playdqmj1_websocket_evictions_total";
    for control in [
        Message::Ping(vec![0; 125].into()),
        Message::Pong(vec![0; 125].into()),
    ] {
        let (mut player, _, _) = connect_and_auth(server.local_addr(), [72; 32], "Pinger").await?;
        for _ in 0..30 {
            player.feed(control.clone()).await?;
        }
        send_client(&mut player, &ClientMessage::Ping { seq: 9 }).await?;
        let ServerMessage::Pong { seq: 9 } = recv_server(&mut player).await? else {
            return Err("expected the pong".into());
        };
        for _ in 0..60 {
            player.feed(control.clone()).await?;
        }
        player.flush().await?;
        let ServerMessage::Error(error) = recv_server(&mut player).await? else {
            return Err("expected an error".into());
        };
        assert_eq!(error.code, ProtocolErrorCode::RateLimited);
        close_frame(&mut player).await?;
    }
    assert_eq!(metric(server.admin_addr(), evictions).await?, 0);
    server.shutdown().await?;
    Ok(())
}

#[tokio::test]
async fn a_frame_over_the_limit_is_refused_by_its_header() -> Result<(), Box<dyn std::error::Error>>
{
    const FINAL_BINARY: u8 = 0x82;
    const MASKED_WITH_A_64_BIT_LENGTH: u8 = 0xFF;
    let server = ServerInstance::start(test_config(), LoadedRules::synthetic()?).await?;
    let (mut player, _, _) = connect_and_auth(server.local_addr(), [73; 32], "Large").await?;
    let mut header = vec![FINAL_BINARY, MASKED_WITH_A_64_BIT_LENGTH];
    header.extend((MAX_FRAME_LEN as u64 + 1).to_be_bytes());
    header.extend([0; 4]);
    player.get_mut().write_all(&header).await?;
    timeout(PATIENCE, async {
        while server.hub().active_location_count() > 0 {
            tokio::task::yield_now().await;
        }
    })
    .await?;
    server.shutdown().await?;
    Ok(())
}
