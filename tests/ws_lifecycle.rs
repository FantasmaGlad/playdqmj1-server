mod common;

use std::time::Duration;

use common::{TestWs, connect_and_auth, test_config};
use futures_util::StreamExt;
use playdqmj1_server::{LoadedRules, ServerInstance};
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
