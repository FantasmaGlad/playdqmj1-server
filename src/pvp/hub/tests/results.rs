use playdqmj1_core::proto::verify_seed;
use tokio::time::timeout;

use super::*;
use crate::server::{StopLimits, end_matches};

const PATIENCE: Duration = Duration::from_secs(5);

#[test]
fn a_stop_keeps_a_result_already_decided() -> TestResult {
    let mut bench = Bench::new()?;
    let now = Moment::now();
    let (mut first, mut second, started) = bench.ranked_match(now)?;
    let match_id = started.match_id;
    let shared = bench.hub.lobby()?.matches[&match_id].clone();
    let won = Outcome::won_by(1, MatchEndReason::Knockout);
    bench.hub.lock(&shared)?.ending = Some(won);
    bench.hub.cancel_matches(now);
    let StorageCommand::RecordMatch { record, .. } = bench.stored.try_recv()? else {
        return Err("expected a result".into());
    };
    let written = (record.match_id, record.winner_side, record.end_reason);
    assert_eq!(written, (match_id, 1, MatchEndReason::Knockout));
    bench.hub.cancel_matches(now);
    assert!(bench.stored.try_recv().is_err());
    bench.hub.settle(match_id, None);
    for player in [&mut first, &mut second] {
        let end = player.ended().ok_or("end")?;
        assert_eq!((end.winner, end.reason), (won.winner, won.reason));
    }
    Ok(())
}

#[tokio::test]
async fn a_result_that_storage_never_confirms_does_not_hold_the_stop() -> TestResult {
    let bench = Bench::new()?;
    let now = Moment::now();
    let (mut first, second, started) = bench.ranked_match(now)?;
    let match_id = started.match_id;
    let forfeit = ClientMessage::Forfeit { match_id };
    bench.hub.handle(&second.session, &forfeit, now);
    let limits = StopLimits {
        drain: Duration::ZERO,
        results: Duration::from_millis(20),
    };
    timeout(PATIENCE, end_matches(&bench.hub, limits)).await?;
    timeout(PATIENCE, bench.hub.matches_over()).await?;
    bench.hub.settle(match_id, None);
    let end = first.ended().ok_or("end")?;
    assert_eq!((end.reason, end.ratings), (MatchEndReason::Forfeit, None));
    assert!(first.ended().is_none());
    Ok(())
}

#[test]
fn a_match_without_a_result_leaves_its_seed_to_the_storage() -> TestResult {
    let mut bench = Bench::new()?;
    let now = Moment::now();
    let (_host, guest, _, private) = bench.private_match(now)?;
    let (_first, _second, ranked) = bench.ranked_match(now)?;
    bench.hub.cancel_matches(now);
    bench
        .hub
        .handle(&guest.session, &ClientMessage::RoomLeave, now);
    let mut sent = Vec::new();
    while let Ok(command) = bench.stored.try_recv() {
        sent.push(match command {
            StorageCommand::RecordSeed {
                match_id,
                seed,
                withheld,
            } => {
                let started = [&private, &ranked][usize::from(match_id == ranked.match_id)];
                verify_seed(match_id, &seed.0, &started.seed_commitment)?;
                (vec![match_id], Some(withheld))
            }
            StorageCommand::ReleaseSeeds(matches) => (matches, None),
            other => return Err(format!("{other:?}").into()),
        });
    }
    let (private, ranked) = (private.match_id, ranked.match_id);
    assert_eq!(
        sent,
        [
            (vec![private], Some(true)),
            (vec![ranked], Some(false)),
            (vec![private], None),
        ]
    );
    Ok(())
}

#[test]
fn a_seed_that_storage_refuses_keeps_neither_players_nor_room() -> TestResult {
    let mut bench = Bench::new()?;
    let now = Moment::now();
    let (mut host, guest, _, started) = bench.private_match(now)?;
    bench.stored.close();
    let match_id = started.match_id;
    let forfeit = ClientMessage::Forfeit { match_id };
    bench.hub.handle(&guest.session, &forfeit, now);
    assert_eq!(host.ended().ok_or("end")?.reason, MatchEndReason::Forfeit);
    bench
        .hub
        .handle(&guest.session, &ClientMessage::RoomLeave, now);
    let lobby = bench.hub.lobby()?;
    assert_eq!((lobby.matches.len(), lobby.kept_rooms()), (0, 0));
    Ok(())
}

#[test]
fn players_are_free_after_a_result_that_storage_refuses() -> TestResult {
    let mut bench = Bench::new()?;
    let now = Moment::now();
    let (mut first, mut second, started) = bench.ranked_match(now)?;
    let match_id = started.match_id;
    bench.stored.close();
    let forfeit = ClientMessage::Forfeit { match_id };
    bench.hub.handle(&second.session, &forfeit, now);
    let unwritten = Some((ProtocolErrorCode::InternalError, ErrorDetail::Other(3)));
    for player in [&mut first, &mut second] {
        let end = player.ended().ok_or("end")?;
        assert_eq!((end.reason, end.ratings), (MatchEndReason::Forfeit, None));
        assert_eq!(player.refusal(), unwritten);
        bench.hub.handle(&player.session, &queue_join()?, now);
    }
    first.started()?;
    second.started()?;
    assert_eq!(bench.hub.active_match_count(), 1);
    Ok(())
}
