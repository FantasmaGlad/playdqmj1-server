mod common;

use std::time::Duration;

use common::{TestWs, connect_and_auth, test_config};
use futures_util::StreamExt;
use playdqmj1_server::{LoadedRules, ServerInstance};
use tokio_tungstenite::connect_async;
use tokio_tungstenite::tungstenite::Message;

async fn close_and_expect_reply(ws: &mut TestWs) -> Result<(), Box<dyn std::error::Error>> {
    ws.close(None).await?;
    let mut replied = false;
    while let Some(frame) = tokio::time::timeout(Duration::from_secs(5), ws.next()).await? {
        if let Message::Close(_) = frame? {
            replied = true;
        }
    }
    assert!(replied, "the server must answer the close frame");
    Ok(())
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
