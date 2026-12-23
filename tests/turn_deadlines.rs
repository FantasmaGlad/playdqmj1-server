mod common;

use std::time::Duration;

use common::client::{Client, compete, fight, meet, ranked_match};
use common::{FRAGILE, Folder, STRONG, TestResult, start, team};
use playdqmj1_core::proto::{MatchEndReason, RatingChange};
use playdqmj1_server::{ServerInstance, StorageLocation};

async fn serve(folder: &Folder) -> TestResult<ServerInstance> {
    start(|config| config.storage = StorageLocation::File(folder.database())).await
}

async fn ranked_end(
    client: &mut Client,
    external: &rusqlite::Connection,
    reason: MatchEndReason,
) -> TestResult<Option<[RatingChange; 2]>> {
    client.stays_silent().await?;
    external.execute_batch("COMMIT")?;
    let end = client.ended().await?;
    assert_eq!(end.reason, reason);
    Ok(end.ratings)
}

#[tokio::test]
async fn turns_expiring_together_do_not_wait_for_a_ranked_result() -> TestResult {
    let folder = Folder::new()?;
    let server = start(|config| {
        config.storage = StorageLocation::File(folder.database());
        config.turn_timeout_secs = 1;
    })
    .await?;
    let addr = server.local_addr();
    let teams = [team(STRONG)?, team(FRAGILE)?];
    let mut ranked = Client::connect(addr, 1).await?;
    let mut opponent = Client::connect(addr, 2).await?;
    let mut host = Client::connect(addr, 3).await?;
    let mut guest = Client::connect(addr, 4).await?;
    server.storage().flush().await?;
    let external = folder.lock_database()?;
    compete(&mut ranked, &mut opponent, teams).await?;
    meet(&mut host, &mut guest, teams[0]).await?;
    for client in [&mut ranked, &mut host] {
        for turn in 0..2 {
            assert_eq!(client.turn().await?.number, turn);
        }
    }
    std::thread::sleep(Duration::from_millis(1_100));
    assert_eq!(host.ended().await?.reason, MatchEndReason::Timeout);
    let ratings = ranked_end(&mut ranked, &external, MatchEndReason::Timeout).await?;
    assert!(ratings.is_some());
    server.storage().flush().await?;
    assert_eq!(server.storage().snapshots().vanilla.ranked_matches, 1);
    server.shutdown().await?;
    Ok(())
}

#[tokio::test]
async fn the_last_turn_is_shown_before_its_rating() -> TestResult {
    let folder = Folder::new()?;
    let server = serve(&folder).await?;
    let teams = [team(STRONG)?, team(FRAGILE)?];
    let (mut winner, mut loser, started) = ranked_match(server.local_addr(), [1, 2], teams).await?;
    server.storage().flush().await?;
    let external = folder.lock_database()?;
    fight(&mut winner, &mut loser, started.match_id).await?;
    let ratings = ranked_end(&mut winner, &external, MatchEndReason::Knockout).await?;
    let gained = ratings.map(|[winner, _]| winner.after - winner.before);
    assert_eq!(gained, Some(16));
    server.shutdown().await?;
    Ok(())
}

#[tokio::test]
async fn a_player_returning_before_the_rating_receives_the_end() -> TestResult {
    let folder = Folder::new()?;
    let server = serve(&folder).await?;
    let addr = server.local_addr();
    let teams = [team(STRONG)?, team(FRAGILE)?];
    let (mut winner, mut loser, started) = ranked_match(addr, [1, 2], teams).await?;
    let match_id = started.match_id;
    server.storage().flush().await?;
    let external = folder.lock_database()?;
    let [last, _] = fight(&mut winner, &mut loser, match_id).await?;
    drop(loser);
    let mut back = Client::connect(addr, 2).await?;
    assert_eq!(back.accepted.resumable_match, Some(match_id));
    let resume = playdqmj1_core::proto::ClientMessage::Resume { match_id };
    back.send(&resume).await?;
    assert_eq!(back.started().await?.turn, last.number + 1);
    let ratings = ranked_end(&mut back, &external, MatchEndReason::Knockout).await?;
    assert!(ratings.is_some());
    server.shutdown().await?;
    Ok(())
}
