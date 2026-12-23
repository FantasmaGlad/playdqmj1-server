mod common;

use common::client::{Client, private_match, ranked_match};
use common::{FRAGILE, Folder, STURDY, TestResult, attack, start, team, wait_until};
use playdqmj1_core::proto::{
    ClientMessage, ErrorDetail, League, MatchEndReason, ProtocolErrorCode,
};
use playdqmj1_core::sim::BattleWinner;
use playdqmj1_server::StorageLocation;

#[tokio::test]
async fn a_rematch_swaps_the_sides_and_keeps_teams_and_spectators() -> TestResult {
    let server = start(|_| {}).await?;
    let addr = server.local_addr();
    let mut host = Client::connect(addr, 1).await?;
    let mut guest = Client::connect(addr, 2).await?;
    let mut spectator = Client::connect(addr, 3).await?;
    let code = host.create_room(true, team(STURDY)?).await?;
    spectator.join_room(code, None).await?;
    assert_eq!(spectator.room_created().await?, code);
    guest.join_room(code, Some(team(FRAGILE)?)).await?;
    let mut former = host.started().await?;
    assert_eq!(guest.started().await?.your_side, 1);
    assert_eq!(spectator.started().await?.match_id, former.match_id);
    for _ in 0..2 {
        let match_id = former.match_id;
        let (loser, winner) = (&mut guest, &mut host);
        loser.send(&ClientMessage::Forfeit { match_id }).await?;
        for client in [&mut *loser, &mut *winner, &mut spectator] {
            assert_eq!(client.ended().await?.reason, MatchEndReason::Forfeit);
        }
        assert_eq!(spectator.room_members().await?, (0, 1));
        loser.send(&ClientMessage::Rematch { match_id }).await?;
        for member in [&mut *loser, &mut spectator] {
            assert_eq!(member.room_members().await?, (1, 1));
        }
        assert_eq!(winner.rematch_offered().await?, match_id);
        winner.send(&ClientMessage::Rematch { match_id }).await?;
        let (seen, other) = (winner.started().await?, loser.started().await?);
        assert_eq!(seen.your_side, 1 - former.your_side);
        assert_eq!(other.your_side, former.your_side);
        assert_eq!(spectator.started().await?.match_id, seen.match_id);
        assert!(!seen.ranked && !seen.resumed && seen.match_id != match_id);
        assert_ne!(seen.seed_commitment, former.seed_commitment);
        assert_eq!(seen.players, [former.players[1], former.players[0]]);
        assert_eq!(seen.board.allies()[0].max_hp, STURDY[0]);
        assert_eq!(other.board.allies()[0].max_hp, FRAGILE[0]);
        former = seen;
    }
    let match_id = former.match_id;
    for (client, side) in [
        (&mut host, former.your_side),
        (&mut guest, 1 - former.your_side),
    ] {
        client.give(&attack(match_id, 0, side)?).await?;
    }
    assert_eq!(spectator.turn().await?.number, 0);
    server.shutdown().await?;
    Ok(())
}

#[tokio::test]
async fn only_the_players_of_a_finished_private_match_ask_for_another() -> TestResult {
    let server = start(|_| {}).await?;
    let addr = server.local_addr();
    let (mut host, mut guest, _, started) = private_match(addr, [4, 5], team(STURDY)?).await?;
    let teams = [team(STURDY)?; 2];
    let (mut first, mut second, ranked) = ranked_match(addr, [6, 7], teams).await?;
    let private = started.match_id;
    guest
        .send(&ClientMessage::Rematch { match_id: private })
        .await?;
    assert_eq!(guest.error().await?.code, ProtocolErrorCode::NotInMatch);
    for (loser, winner, match_id) in [
        (&mut guest, &mut host, private),
        (&mut second, &mut first, ranked.match_id),
    ] {
        loser.send(&ClientMessage::Forfeit { match_id }).await?;
        loser.ended().await?;
        assert_eq!(winner.ended().await?.winner, Some(BattleWinner::Side(0)));
    }
    for (client, match_id) in [(&mut first, private), (&mut second, ranked.match_id)] {
        client.send(&ClientMessage::Rematch { match_id }).await?;
        let error = client.error().await?;
        assert_eq!(error.code, ProtocolErrorCode::NotInMatch);
    }
    host.wait_in_queue(League::Vanilla, team(STURDY)?).await?;
    host.send(&ClientMessage::Rematch { match_id: private })
        .await?;
    assert_eq!(host.error().await?.code, ProtocolErrorCode::AlreadyEngaged);
    guest.stays_silent().await?;
    server.shutdown().await?;
    Ok(())
}

#[tokio::test]
async fn a_player_who_lost_by_absence_can_return_for_the_rematch() -> TestResult {
    let server = start(|config| config.resume_timeout_secs = 0).await?;
    let addr = server.local_addr();
    let (mut host, guest, _, started) = private_match(addr, [8, 9], team(STURDY)?).await?;
    let match_id = started.match_id;
    drop(guest);
    assert_eq!(host.ended().await?.reason, MatchEndReason::Disconnect);
    host.send(&ClientMessage::Rematch { match_id }).await?;
    assert_eq!(host.room_members().await?, (1, 0));
    let mut back = Client::connect(addr, 9).await?;
    back.send(&ClientMessage::Rematch { match_id }).await?;
    assert_eq!(back.started().await?.your_side, 0);
    assert_eq!(host.started().await?.your_side, 1);
    server.shutdown().await?;
    Ok(())
}

#[tokio::test]
async fn a_match_never_takes_the_number_of_a_match_of_the_former_service() -> TestResult {
    let folder = Folder::new()?;
    let mut numbers = Vec::new();
    for is_ended in [false, true, true] {
        let storage = StorageLocation::File(folder.database());
        let server = start(|config| config.storage = storage).await?;
        let addr = server.local_addr();
        let (mut host, _guest, _, started) = private_match(addr, [13, 14], team(STURDY)?).await?;
        let match_id = started.match_id;
        if is_ended {
            host.send(&ClientMessage::Forfeit { match_id }).await?;
            host.ended().await?;
        }
        assert!(!numbers.contains(&match_id), "{match_id} in {numbers:?}");
        numbers.push(match_id);
        server.shutdown().await?;
    }
    Ok(())
}

#[tokio::test]
async fn an_unanswered_rematch_closes_the_room() -> TestResult {
    let server = start(|config| config.rematch_timeout_secs = 1).await?;
    let addr = server.local_addr();
    let (mut host, mut guest, code, started) = private_match(addr, [10, 11], team(STURDY)?).await?;
    let match_id = started.match_id;
    let mut spectator = Client::connect(addr, 12).await?;
    spectator.join_room(code, None).await?;
    spectator.started().await?;
    host.send(&ClientMessage::Forfeit { match_id }).await?;
    for member in [&mut host, &mut guest, &mut spectator] {
        member.ended().await?;
    }
    guest.send(&ClientMessage::Rematch { match_id }).await?;
    assert_eq!(host.rematch_offered().await?, match_id);
    for member in [&mut guest, &mut spectator, &mut host] {
        let error = member.error().await?;
        assert_eq!(error.code, ProtocolErrorCode::RoomNotFound);
        assert_eq!(error.detail, ErrorDetail::Other(1));
        member.wait_in_queue(League::Vanilla, team(STURDY)?).await?;
        member.send(&ClientMessage::QueueLeave).await?;
    }
    host.send(&ClientMessage::Rematch { match_id }).await?;
    assert_eq!(host.error().await?.code, ProtocolErrorCode::NotInMatch);
    wait_until(|| server.hub().active_match_count() == 0).await?;
    server.shutdown().await?;
    Ok(())
}
