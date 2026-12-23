use super::*;

const ROOM_CLOSED: Option<(ProtocolErrorCode, ErrorDetail)> =
    Some((ProtocolErrorCode::RoomNotFound, ErrorDetail::Other(1)));

#[test]
fn a_player_who_asked_and_leaves_closes_the_room() -> TestResult {
    let bench = Bench::new()?;
    let now = Moment::now();
    let (mut host, mut guest) = (bench.enter(1)?, bench.enter(2)?);
    for leave in [
        (|hub, host, now| hub.handle(host, &ClientMessage::RoomLeave, now))
            as fn(&PvpHub, &Session, Moment),
        PvpHub::disconnect,
    ] {
        let (code, started) = bench.meet(&mut host, &mut guest, now)?;
        let mut witness = bench.enter(3)?;
        let watch = ClientMessage::RoomJoin(RoomJoin { code, team: None });
        bench.hub.handle(&witness.session, &watch, now);
        let match_id = started.match_id;
        let hub = &bench.hub;
        hub.handle(&guest.session, &ClientMessage::Forfeit { match_id }, now);
        for _ in 0..2 {
            hub.handle(&host.session, &ClientMessage::Rematch { match_id }, now);
        }
        assert_eq!(guest.offers(), [match_id]);
        let elsewhere = bench.enter(1)?;
        hub.disconnect(&elsewhere.session, now);
        assert_eq!(hub.lobby()?.kept_room(match_id), Some(code));
        leave(hub, &host.session, now);
        assert_eq!(witness.refusal(), ROOM_CLOSED);
        assert_eq!(guest.refusal(), ROOM_CLOSED);
        hub.handle(&guest.session, &ClientMessage::Rematch { match_id }, now);
        let refused = guest.refusal().map(|(code, _)| code);
        assert_eq!(refused, Some(ProtocolErrorCode::NotInMatch));
        assert_eq!(hub.lobby()?.deadlines.next(), None);
    }
    Ok(())
}

#[test]
fn a_player_who_answers_a_rematch_no_longer_watches() -> TestResult {
    let bench = Bench::new()?;
    let now = Moment::now();
    let (host, guest, code, started) = bench.private_match(now)?;
    let match_id = started.match_id;
    let hub = &bench.hub;
    hub.handle(&guest.session, &ClientMessage::Forfeit { match_id }, now);
    let mut second = bench.enter(1)?;
    let watch = ClientMessage::RoomJoin(RoomJoin { code, team: None });
    hub.handle(&second.session, &watch, now);
    for peer in [&host, &second, &guest] {
        hub.handle(&peer.session, &ClientMessage::Rematch { match_id }, now);
    }
    assert_eq!(second.started()?.your_side, 1);
    assert!(
        second.started().is_err(),
        "the player is told as a spectator"
    );
    assert!(hub.lobby()?.watching.is_empty());
    Ok(())
}

#[test]
fn rooms_kept_for_a_rematch_are_limited_and_expire() -> TestResult {
    let bench = Bench::new()?;
    let now = Moment::now();
    let (mut players, mut matches) = (Vec::new(), Vec::new());
    for pair in 0..10 {
        let (mut host, mut guest) = (bench.enter(2 * pair + 1)?, bench.enter(2 * pair + 2)?);
        let (_, started) = bench.meet(&mut host, &mut guest, now)?;
        let match_id = started.match_id;
        let forfeit = ClientMessage::Forfeit { match_id };
        bench.hub.handle(&guest.session, &forfeit, now);
        matches.push(match_id);
        players.push((host, guest));
    }
    let (_, mut guest) = players.remove(8);
    let (mut host, _) = players.remove(7);
    assert_eq!(bench.hub.lobby()?.kept_rooms(), 8);
    let ask = |match_id| ClientMessage::Rematch { match_id };
    bench.hub.handle(&host.session, &ask(matches[7]), now);
    bench.hub.handle(&guest.session, &ask(matches[8]), now);
    let refused = guest.refusal().map(|(code, _)| code);
    assert_eq!(refused, Some(ProtocolErrorCode::NotInMatch));
    bench.hub.expire(now.after(REMATCH));
    assert_eq!(host.refusal(), ROOM_CLOSED);
    let lobby = bench.hub.lobby()?;
    assert_eq!((lobby.kept_rooms(), lobby.deadlines.next()), (0, None));
    assert_eq!(lobby.position(host.session.key_id()), None);
    drop(lobby);
    Ok(())
}

#[test]
fn a_withdrawn_offer_is_told_only_to_a_player_who_is_free() -> TestResult {
    let bench = Bench::new()?;
    let now = Moment::now();
    let (mut host, mut guest) = (bench.enter(1)?, bench.enter(2)?);
    for (engaged, told) in [(false, ROOM_CLOSED), (true, None)] {
        let (_, started) = bench.meet(&mut host, &mut guest, now)?;
        let match_id = started.match_id;
        let hub = &bench.hub;
        hub.handle(&guest.session, &ClientMessage::Forfeit { match_id }, now);
        hub.handle(&host.session, &ClientMessage::Rematch { match_id }, now);
        if engaged {
            hub.handle(&guest.session, &queue_join()?, now);
        }
        assert_eq!(guest.offers(), [match_id]);
        hub.handle(&host.session, &ClientMessage::RoomLeave, now);
        assert_eq!(guest.refusal(), told);
    }
    Ok(())
}
