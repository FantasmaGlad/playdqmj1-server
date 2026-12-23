mod common;

use axum::body::Bytes;
use common::client::{Client, message, private_match};
use common::tables::HERB;
use common::{STURDY, TestResult, member, order, start, submit, team};
use playdqmj1_core::proto::{
    ClientMessage, MAX_SERVER_FRAME, MatchEndReason, MatchStarted, OpponentState, OpponentStatus,
    RoomCode, ServerMessage, ShownEvent, Team, TurnResolved, encode_server_frame, verify_seed,
};
use playdqmj1_core::sim::{ActionKind, Inventory, ItemStack, item_slot};

const TURNS: u16 = 6;
const FAST: u16 = 900;
const SLOW: u16 = 1;

fn masked(frame: &Bytes, match_id: u64) -> TestResult<Vec<u8>> {
    let shown = match message(frame)? {
        ServerMessage::MatchStarted(started) => ServerMessage::MatchStarted(MatchStarted {
            seed_commitment: [0; 32],
            deadline_ms: 0,
            ..started
        }),
        ServerMessage::TurnResolved(resolved) => ServerMessage::TurnResolved(TurnResolved {
            turn_digest: [0; 8],
            next_deadline_ms: None,
            ..resolved
        }),
        ServerMessage::OpponentStatus(OpponentStatus {
            match_id,
            state: OpponentState::Disconnected { .. },
        }) => ServerMessage::OpponentStatus(OpponentStatus {
            match_id,
            state: OpponentState::Disconnected {
                resume_deadline_ms: 0,
            },
        }),
        other => other,
    };
    let mut buffer = [0; MAX_SERVER_FRAME];
    let length = encode_server_frame(&shown, &mut buffer)?;
    let mut shown = buffer[..length].to_vec();
    let number = match_id.to_le_bytes();
    while let Some(at) = shown.windows(8).position(|bytes| bytes == number) {
        shown[at..at + 8].fill(0);
    }
    Ok(shown)
}

async fn watch_until(
    client: &mut Client,
    screen: &mut Vec<Vec<u8>>,
    match_id: u64,
    reached: impl Fn(&ServerMessage<'_>) -> bool,
) -> TestResult {
    loop {
        let frame = client.receive().await?;
        screen.push(masked(&frame, match_id)?);
        if reached(&message(&frame)?) {
            return Ok(());
        }
    }
}

async fn first_of_match(client: &mut Client, match_id: &mut u64) -> TestResult<Bytes> {
    loop {
        let frame = client.receive().await?;
        if let ServerMessage::MatchStarted(started) = message(&frame)? {
            *match_id = started.match_id;
            return Ok(frame);
        }
    }
}

async fn give(client: &mut Client, match_id: u64, turn: u16, side: u8) -> TestResult {
    let slot = 4 * side;
    let kind = [ActionKind::PsycheUp, ActionKind::Defend][usize::from(turn % 2)];
    let herb = order(item_slot(side), slot, ActionKind::Item(HERB));
    let orders = [order(slot, slot, kind), herb];
    client.send(&submit(match_id, turn, &orders)?).await
}

fn stocked(agility: u16, max_hp: u16, herbs: u8) -> TestResult<Team> {
    let herbs = ItemStack {
        item_id: HERB,
        count: herbs,
    };
    let member = member([max_hp, 10, 400, agility]);
    Ok(Team::new(&[member], Inventory::new(&[herbs])?)?)
}

async fn screens_against(opponent: Team) -> TestResult<[Vec<Vec<u8>>; 3]> {
    let server = start(|_| {}).await?;
    let addr = server.local_addr();
    let mut viewer = Client::connect(addr, 1).await?;
    let mut other = Client::connect(addr, 2).await?;
    let mut witness = Client::connect(addr, 3).await?;
    let code: RoomCode = viewer.create_room(true, stocked(FAST, 500, 9)?).await?;
    witness.join_room(code, None).await?;
    witness.room_created().await?;
    other.join_room(code, Some(opponent)).await?;
    let mut screens = [Vec::new(), Vec::new(), Vec::new()];
    let mut match_id = 0;
    for (client, screen) in [&mut viewer, &mut witness, &mut other]
        .into_iter()
        .zip(&mut screens)
    {
        let frame = first_of_match(client, &mut match_id).await?;
        screen.push(masked(&frame, match_id)?);
    }
    for turn in 0..TURNS {
        if turn == TURNS / 2 {
            drop(viewer);
            other.opponent().await?;
            viewer = Client::connect(addr, 1).await?;
            viewer.send(&ClientMessage::Resume { match_id }).await?;
            other.opponent().await?;
        }
        give(&mut viewer, match_id, turn, 0).await?;
        let accepted =
            |message: &ServerMessage<'_>| matches!(message, ServerMessage::OrdersAccepted { .. });
        watch_until(&mut viewer, &mut screens[0], match_id, accepted).await?;
        give(&mut other, match_id, turn, 1).await?;
        for (client, screen) in [&mut viewer, &mut witness, &mut other]
            .into_iter()
            .zip(&mut screens)
        {
            let played = |message: &ServerMessage<'_>| matches!(message, ServerMessage::TurnResolved(resolved) if resolved.turn == turn);
            watch_until(client, screen, match_id, played).await?;
        }
    }
    server.shutdown().await?;
    Ok(screens)
}

fn outlines(screen: &[Vec<u8>]) -> TestResult<usize> {
    let mut count = 0;
    for frame in screen {
        if let ServerMessage::TurnResolved(resolved) = message(frame)? {
            let hidden = |event: &ShownEvent| matches!(event, ShownEvent::Outlined(_));
            count += resolved.events.iter().filter(hidden).count();
        }
    }
    Ok(count)
}

#[tokio::test]
async fn a_connection_receives_the_same_bytes_whatever_its_opponent_hides() -> TestResult {
    let [seen, shown, own] = screens_against(stocked(SLOW, 500, 9)?).await?;
    let [seen_other, shown_other, own_other] = screens_against(stocked(SLOW, 640, 80)?).await?;
    for screen in [&seen, &shown] {
        assert!(outlines(screen)? >= usize::from(TURNS));
    }
    assert_eq!(seen, seen_other);
    assert_eq!(shown, shown_other);
    assert_ne!(own, own_other);
    Ok(())
}

#[tokio::test]
async fn a_stop_delivers_the_seeds_before_the_connections_close() -> TestResult {
    let server = start(|_| {}).await?;
    let addr = server.local_addr();
    let (mut host, mut guest, code, first) = private_match(addr, [4, 5], team(STURDY)?).await?;
    let mut witness = Client::connect(addr, 6).await?;
    witness.join_room(code, None).await?;
    witness.started().await?;
    let match_id = first.match_id;
    guest.send(&ClientMessage::Forfeit { match_id }).await?;
    for client in [&mut host, &mut guest, &mut witness] {
        assert_eq!(client.ended().await?.reason, MatchEndReason::Forfeit);
    }
    guest.send(&ClientMessage::Rematch { match_id }).await?;
    assert_eq!(host.rematch_offered().await?, match_id);
    host.send(&ClientMessage::Rematch { match_id }).await?;
    let second = host.started().await?;
    server.shutdown().await?;
    let mut published = Vec::new();
    for client in [&mut host, &mut guest, &mut witness] {
        let mut seeds = Vec::new();
        while let Ok(frame) = client.receive().await {
            if let ServerMessage::SeedPublished { match_id, seed } = message(&frame)? {
                seeds.push((match_id, seed));
            } else {
                assert_eq!(seeds, []);
            }
        }
        published.push(seeds);
    }
    assert_eq!(published[1], published[0]);
    assert_eq!(published[2], published[0]);
    let [(former, seed), (last, other)] = published[0][..] else {
        return Err("two seeds".into());
    };
    assert_eq!((former, last), (first.match_id, second.match_id));
    verify_seed(former, &seed, &first.seed_commitment)?;
    verify_seed(last, &other, &second.seed_commitment)?;
    Ok(())
}
