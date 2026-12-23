mod common;

use common::client::{Client, private_match, ranked_match};
use common::{STURDY, TestResult, attack, metric, start, team};
use futures_util::SinkExt;
use playdqmj1_core::proto::{ClientMessage, ProtocolErrorCode};
use tokio_tungstenite::tungstenite::Message;

#[tokio::test]
async fn turns_endings_returns_and_refusals_are_counted() -> TestResult {
    let server = start(|_| {}).await?;
    let (addr, admin) = (server.local_addr(), server.admin_addr());
    let teams = [team(STURDY)?; 2];
    let (mut first, mut second, started) = ranked_match(addr, [1, 2], teams).await?;
    let match_id = started.match_id;
    for turn in 0..3 {
        first.give(&attack(match_id, turn, 0)?).await?;
        second.give(&attack(match_id, turn, 1)?).await?;
        assert_eq!(first.turn().await?.number, turn);
        assert_eq!(second.turn().await?.number, turn);
    }
    for (turn, side, code) in [
        (3, 1, ProtocolErrorCode::InvalidAction),
        (7, 0, ProtocolErrorCode::InvalidTurn),
    ] {
        first.send(&attack(match_id, turn, side)?).await?;
        assert_eq!(first.error().await?.code, code);
    }
    drop(second);
    first.opponent().await?;
    let mut back = Client::connect(addr, 2).await?;
    back.send(&ClientMessage::Resume { match_id }).await?;
    back.started().await?;
    back.send(&ClientMessage::Forfeit { match_id }).await?;
    first.ended().await?;
    let (mut host, mut guest, _, other) = private_match(addr, [3, 4], teams[0]).await?;
    let match_id = other.match_id;
    guest.send(&ClientMessage::Forfeit { match_id }).await?;
    host.ended().await?;
    guest.ended().await?;
    host.create_room(true, teams[0]).await?;
    let unreadable = Message::Binary(vec![0xFF; 3].into());
    guest.ws.send(unreadable).await?;
    assert_eq!(guest.error().await?.code, ProtocolErrorCode::MalformedFrame);
    for (name, value) in [
        ("playdqmj1_turn_duration_seconds_count", 3),
        ("playdqmj1_matches_ended_total{cause=\"forfeit\"}", 2),
        ("playdqmj1_matches_ended_total{cause=\"knockout\"}", 0),
        ("playdqmj1_match_resumes_total", 1),
        ("playdqmj1_battle_failures_total", 0),
        ("playdqmj1_waiting_rooms", 1),
        ("playdqmj1_active_matches", 0),
        (
            "playdqmj1_frame_refusals_total{cause=\"invalid_action\"}",
            1,
        ),
        ("playdqmj1_frame_refusals_total{cause=\"invalid_turn\"}", 1),
        (
            "playdqmj1_frame_refusals_total{cause=\"malformed_frame\"}",
            1,
        ),
        ("playdqmj1_frame_refusals_total{cause=\"draining\"}", 0),
    ] {
        assert_eq!(metric(admin, name).await?, value, "{name}");
    }
    server.shutdown().await?;
    Ok(())
}
