use super::*;
use crate::pvp::RatingOutcome;

fn watch(code: RoomCode) -> ClientMessage {
    ClientMessage::RoomJoin(RoomJoin { code, team: None })
}

#[test]
fn a_player_who_resumes_a_match_no_longer_watches_another() -> TestResult {
    let bench = Bench::new()?;
    let now = Moment::now();
    let (_host, _guest, code, _) = bench.private_match(now)?;
    let mut elsewhere = bench.enter(3)?;
    bench.hub.handle(&elsewhere.session, &watch(code), now);
    elsewhere.started()?;
    let (_, _second, started) = bench.ranked_match(now)?;
    let match_id = started.match_id;
    let resume = ClientMessage::Resume { match_id };
    bench.hub.handle(&elsewhere.session, &resume, now);
    let back = elsewhere.started()?;
    assert_eq!((back.match_id, back.your_side), (match_id, 0));
    let lobby = bench.hub.lobby()?;
    assert!(lobby.watching.is_empty());
    for shared in lobby.matches.values() {
        assert_eq!(bench.hub.lock(shared)?.spectators.len(), 0);
    }
    Ok(())
}

#[test]
fn a_running_match_has_a_limit_of_spectators() -> TestResult {
    let bench = Bench::new()?;
    let now = Moment::now();
    let (_host, _guest, code, _) = bench.private_match(now)?;
    let full = Some((ProtocolErrorCode::RoomFull, ErrorDetail::Other(0)));
    let mut watching = Vec::new();
    for (seed, refused) in (3..8).zip([None, None, None, None, full]) {
        let mut witness = bench.enter(seed)?;
        bench.hub.handle(&witness.session, &watch(code), now);
        assert_eq!(witness.refusal(), refused, "{seed}");
        watching.push(witness);
    }
    assert_eq!(bench.hub.lobby()?.watching.len(), 4);
    Ok(())
}

#[test]
fn a_written_rating_is_shown_in_the_next_match_whatever_is_read_late() -> TestResult {
    let bench = Bench::new()?;
    let now = Moment::now();
    let (mut first, mut second, started) = bench.ranked_match(now)?;
    let match_id = started.match_id;
    let forfeit = ClientMessage::Forfeit { match_id };
    bench.hub.handle(&second.session, &forfeit, now);
    let written = RatingOutcome {
        p0_new: 1_016,
        p1_new: 984,
        p0_delta: 16,
        p1_delta: -16,
    };
    bench.hub.settle(match_id, Some(written));
    bench.hub.learn_ratings(&first.session, [Some(700); 2]);
    for peer in [&first, &second] {
        bench.hub.handle(&peer.session, &queue_join()?, now);
    }
    let next = first.started()?;
    assert_eq!(second.started()?.players, next.players);
    let shown = next.players.map(|card| (card.rating, card.ranked));
    assert_eq!(shown, [(1_016, true), (984, true)]);
    Ok(())
}

#[test]
fn a_result_names_the_species_of_the_winner() -> TestResult {
    for loser in 0..2 {
        let mut bench = Bench::new()?;
        let now = Moment::now();
        let mut players = [bench.enter(3)?, bench.enter(4)?];
        for (species_id, peer) in (1..).zip(&players) {
            let mut member = team()?.members()[0];
            member.origin.species_id = species_id;
            let join = ClientMessage::QueueJoin(QueueJoin {
                league: League::Untested,
                team: Team::new(&[member], Inventory::default())?,
            });
            bench.hub.handle(&peer.session, &join, now);
        }
        let forfeit = ClientMessage::Forfeit {
            match_id: players[loser].started()?.match_id,
        };
        bench.hub.handle(&players[loser].session, &forfeit, now);
        let StorageCommand::RecordMatch { record, .. } = bench.stored.try_recv()? else {
            return Err("expected a result".into());
        };
        let winner = u16::try_from(1 - loser)?;
        assert_eq!(u16::from(record.winner_side), winner);
        assert_eq!(record.winning_species, [Some(winner + 1), None, None]);
    }
    Ok(())
}

#[test]
fn a_refusal_names_the_kind_of_the_refused_frame() -> TestResult {
    let bench = Bench::new()?;
    let now = Moment::now();
    let mut peer = bench.enter(3)?;
    for refused in [
        ClientMessage::Forfeit { match_id: 9 },
        ClientMessage::Resume { match_id: 9 },
        ClientMessage::Rematch { match_id: 9 },
    ] {
        bench.hub.handle(&peer.session, &refused, now);
        let frame = peer.next()?;
        let ServerMessage::Error(error) = message(&frame)? else {
            return Err("expected a refusal".into());
        };
        assert_eq!(error.frame_kind, refused.kind());
    }
    Ok(())
}

#[test]
fn no_order_is_accepted_while_a_result_is_written() -> TestResult {
    let bench = Bench::new()?;
    let now = Moment::now();
    let (mut first, second, started) = bench.ranked_match(now)?;
    let match_id = started.match_id;
    let forfeit = ClientMessage::Forfeit { match_id };
    bench.hub.handle(&second.session, &forfeit, now);
    bench.strike(&first, match_id, 0, 0, now)?;
    let refused = first.refusal().map(|(code, _)| code);
    assert_eq!(refused, Some(ProtocolErrorCode::NotInMatch));
    assert_eq!(bench.turn_of(match_id), 0);
    Ok(())
}

#[test]
fn leaving_a_room_during_a_match_closes_nothing() -> TestResult {
    let bench = Bench::new()?;
    let now = Moment::now();
    let (mut host, mut guest, _, started) = bench.private_match(now)?;
    let former = started.match_id;
    let forfeit = ClientMessage::Forfeit { match_id: former };
    bench.hub.handle(&guest.session, &forfeit, now);
    let (_, started) = bench.meet(&mut host, &mut guest, now)?;
    let leave = ClientMessage::RoomLeave;
    bench.hub.handle(&host.session, &leave, now);
    assert!(bench.hub.lobby()?.kept_room(former).is_some());
    assert_eq!(bench.turn_of(started.match_id), 0);
    Ok(())
}
