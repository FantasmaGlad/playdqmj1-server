mod common;

use std::time::Duration;

use common::{
    Folder, TestResult, TestWs, ended, login, recv_server, send_client, single_order,
    start_private, start_ranked, team,
};
use playdqmj1_core::proto::{BattleTeamSnapshot, MatchEndReason, ServerMessage};
use playdqmj1_core::sim::ActionKind;

fn teams() -> TestResult<[BattleTeamSnapshot; 2]> {
    Ok([team(200, 180)?, team(25, 20)?])
}

async fn expect_ranked_end(
    ranked: &mut TestWs,
    external: &rusqlite::Connection,
    reason: MatchEndReason,
) -> TestResult<i16> {
    let early = tokio::time::timeout(Duration::from_millis(50), recv_server(ranked)).await;
    assert!(early.is_err(), "the ranked result awaits the lock");
    external.execute_batch("COMMIT")?;
    let end = ended(ranked).await?;
    assert_eq!(end.reason, reason);
    Ok(end.rating_delta_p0)
}

#[tokio::test]
async fn turns_expiring_together_do_not_wait_for_a_ranked_result() -> TestResult {
    let folder = Folder::new()?;
    let server = folder.serve(|config| config.turn_timeout_secs = 1).await?;
    let addr = server.local_addr();
    let (mut ranked, mut opponent) = (login(addr, 1).await?, login(addr, 2).await?);
    let (mut host, mut guest) = (login(addr, 3).await?, login(addr, 4).await?);
    server.storage().flush().await?;
    let external = folder.lock_database()?;
    start_ranked(&mut ranked, &mut opponent, teams()?).await?;
    start_private(&mut host, &mut guest, None).await?;
    std::thread::sleep(Duration::from_millis(1_100));
    assert_eq!(ended(&mut host).await?.reason, MatchEndReason::Timeout);
    expect_ranked_end(&mut ranked, &external, MatchEndReason::Timeout).await?;
    server.storage().flush().await?;
    assert_eq!(server.storage().snapshots().vanilla.ranked_matches, 1);
    server.shutdown().await?;
    Ok(())
}

#[tokio::test]
async fn the_last_turn_is_shown_before_its_rating() -> TestResult {
    let folder = Folder::new()?;
    let server = folder.serve(|config| config.turn_timeout_secs = 1).await?;
    let addr = server.local_addr();
    let (mut winner, mut loser) = (login(addr, 1).await?, login(addr, 2).await?);
    let match_id = start_ranked(&mut winner, &mut loser, teams()?).await?;
    server.storage().flush().await?;
    let external = folder.lock_database()?;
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
