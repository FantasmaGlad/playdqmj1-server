mod common;

use common::client::{Client, private_match, ranked_match};
use common::{STURDY, TestResult, attack, start, team};
use playdqmj1_core::proto::{
    ClientMessage, League, MatchEndReason, OpponentState, ProtocolErrorCode,
};
use playdqmj1_core::sim::BattleWinner;
use tokio_tungstenite::tungstenite::protocol::frame::coding::CloseCode;

fn is_absent(state: OpponentState) -> bool {
    matches!(state, OpponentState::Disconnected { .. })
}

#[tokio::test]
async fn a_player_cut_before_its_orders_returns_and_plays_on() -> TestResult {
    let server = start(|_| {}).await?;
    let addr = server.local_addr();
    let teams = [team(STURDY)?; 2];
    let (mut stayer, cut, started) = ranked_match(addr, [1, 2], teams).await?;
    let match_id = started.match_id;
    assert_eq!(cut.accepted.resumable_match, None);
    drop(cut);
    let OpponentState::Disconnected { resume_deadline_ms } = stayer.opponent().await? else {
        return Err("expected the disconnection".into());
    };
    assert!(resume_deadline_ms > started.deadline_ms);
    stayer.give(&attack(match_id, 0, 0)?).await?;
    let mut back = Client::connect(addr, 2).await?;
    assert_eq!(back.accepted.resumable_match, Some(match_id));
    assert_eq!(back.accepted.turn_duration_ms, 45_000);
    assert_eq!(back.accepted.resume_window_ms, 60_000);
    back.send(&ClientMessage::Resume { match_id }).await?;
    let resumed = back.started().await?;
    assert!(resumed.resumed);
    assert_eq!((resumed.your_side, resumed.turn), (1, 0));
    assert_eq!(resumed.deadline_ms, started.deadline_ms);
    assert_eq!(resumed.seed_commitment, started.seed_commitment);
    assert_eq!(back.opponent().await?, OpponentState::OrdersReceived);
    assert_eq!(stayer.opponent().await?, OpponentState::Returned);
    back.give(&attack(match_id, 0, 1)?).await?;
    assert_eq!(stayer.turn().await?.digest, back.turn().await?.digest);
    server.shutdown().await?;
    Ok(())
}

#[tokio::test]
async fn a_player_cut_after_its_orders_finds_the_resolved_turn() -> TestResult {
    let server = start(|_| {}).await?;
    let addr = server.local_addr();
    let (mut host, mut guest, code, started) = private_match(addr, [3, 4], team(STURDY)?).await?;
    let match_id = started.match_id;
    let mut spectator = Client::connect(addr, 5).await?;
    spectator.join_room(code, None).await?;
    spectator.started().await?;
    guest.give(&attack(match_id, 0, 1)?).await?;
    drop(guest);
    assert!(is_absent(spectator.opponent().await?));
    let mut early = Client::connect(addr, 4).await?;
    early.send(&ClientMessage::Resume { match_id }).await?;
    assert_eq!(early.started().await?.turn, 0);
    assert_eq!(early.orders_accepted().await?, 0);
    assert_eq!(spectator.opponent().await?, OpponentState::Returned);
    drop(early);
    host.give(&attack(match_id, 0, 0)?).await?;
    let turn = host.turn().await?;
    let mut back = Client::connect(addr, 4).await?;
    back.send(&ClientMessage::Resume { match_id }).await?;
    let resumed = back.started().await?;
    assert_eq!(
        (resumed.turn, Some(resumed.deadline_ms)),
        (1, turn.next_deadline_ms)
    );
    assert!(resumed.board.allies()[0].hp <= 500);
    back.stays_silent().await?;
    server.shutdown().await?;
    Ok(())
}

#[tokio::test]
async fn a_second_session_takes_the_seat_and_closes_the_first() -> TestResult {
    let server = start(|_| {}).await?;
    let addr = server.local_addr();
    let teams = [team(STURDY)?; 2];
    let (mut opponent, mut first, started) = ranked_match(addr, [6, 7], teams).await?;
    let match_id = started.match_id;
    let mut second = Client::connect(addr, 7).await?;
    second.send(&ClientMessage::Resume { match_id }).await?;
    assert!(second.started().await?.resumed);
    let closed = first.closed().await?.ok_or("close frame")?;
    assert_eq!(closed.code, CloseCode::Policy);
    assert_eq!(closed.reason, "session replaced");
    second.give(&attack(match_id, 0, 1)?).await?;
    assert_eq!(opponent.opponent().await?, OpponentState::OrdersReceived);
    opponent.give(&attack(match_id, 0, 0)?).await?;
    assert_eq!(second.turn().await?.number, 0);
    server.shutdown().await?;
    Ok(())
}

#[tokio::test]
async fn an_absent_player_loses_when_its_seat_is_no_longer_kept() -> TestResult {
    let server = start(|config| config.resume_timeout_secs = 1).await?;
    let addr = server.local_addr();
    let teams = [team(STURDY)?; 2];
    let (mut stayer, absent, started) = ranked_match(addr, [8, 9], teams).await?;
    drop(absent);
    let end = stayer.ended().await?;
    assert_eq!(end.winner, Some(BattleWinner::Side(0)));
    assert_eq!(end.reason, MatchEndReason::Disconnect);
    assert!(end.ratings.is_some());
    let match_id = started.match_id;
    let mut late = Client::connect(addr, 9).await?;
    assert_eq!(late.accepted.resumable_match, None);
    late.send(&ClientMessage::Resume { match_id }).await?;
    let error = late.error().await?;
    assert_eq!(error.code, ProtocolErrorCode::NothingToResume);
    late.wait_in_queue(League::Vanilla, team(STURDY)?).await?;
    server.shutdown().await?;
    Ok(())
}

#[tokio::test]
async fn orders_given_before_the_cut_do_not_keep_the_seat() -> TestResult {
    let server = start(|config| config.resume_timeout_secs = 1).await?;
    let addr = server.local_addr();
    let teams = [team(STURDY)?; 2];
    let (mut stayer, mut absent, started) = ranked_match(addr, [10, 11], teams).await?;
    let match_id = started.match_id;
    absent.give(&attack(match_id, 0, 1)?).await?;
    drop(absent);
    let end = stayer.ended().await?;
    assert_eq!(end.winner, Some(BattleWinner::Side(0)));
    assert_eq!((end.reason, end.turns), (MatchEndReason::Disconnect, 0));
    server.shutdown().await?;
    Ok(())
}

#[tokio::test]
async fn two_absent_players_draw_at_the_third_deadline() -> TestResult {
    let server = start(|config| config.turn_timeout_secs = 1).await?;
    let addr = server.local_addr();
    let (host, guest, code, _) = private_match(addr, [12, 13], team(STURDY)?).await?;
    let mut spectator = Client::connect(addr, 14).await?;
    spectator.join_room(code, None).await?;
    spectator.started().await?;
    drop((host, guest));
    assert!(is_absent(spectator.opponent().await?));
    for turn in 0..2 {
        assert_eq!(spectator.turn().await?.number, turn);
    }
    let end = spectator.ended().await?;
    assert_eq!(end.winner, Some(BattleWinner::Draw));
    assert_eq!(end.reason, MatchEndReason::Timeout);
    assert_eq!(server.hub().active_match_count(), 0);
    server.shutdown().await?;
    Ok(())
}
