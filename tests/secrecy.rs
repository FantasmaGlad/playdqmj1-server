mod common;

use axum::body::Bytes;
use common::client::{Client, message, private_match, ranked_match};
use common::tables::HERB;
use common::{Folder, STURDY, TestResult, member, order, start, submit, team};
use playdqmj1_core::proto::{
    ClientMessage, MAX_SERVER_FRAME, MatchStarted, OpponentState, OpponentStatus, RoomCode,
    ServerMessage, ShownEvent, Team, TurnResolved, encode_server_frame,
};
use playdqmj1_core::sim::{ActionKind, Inventory, ItemStack, item_slot};
use playdqmj1_server::StorageLocation;

const TURNS: u16 = 6;
const FAST: u16 = 900;
const SLOW: u16 = 1;

fn masked(frame: &Bytes) -> TestResult<Vec<u8>> {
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
    Ok(buffer[..length].to_vec())
}

async fn watch_until(
    client: &mut Client,
    screen: &mut Vec<Vec<u8>>,
    reached: impl Fn(&ServerMessage<'_>) -> bool,
) -> TestResult {
    loop {
        let frame = client.receive().await?;
        screen.push(masked(&frame)?);
        if reached(&message(&frame)?) {
            return Ok(());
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
    for turn in 0..TURNS {
        if turn == TURNS / 2 {
            drop(viewer);
            other.opponent().await?;
            viewer = Client::connect(addr, 1).await?;
            viewer.send(&ClientMessage::Resume { match_id: 1 }).await?;
            other.opponent().await?;
        }
        give(&mut viewer, 1, turn, 0).await?;
        let accepted =
            |message: &ServerMessage<'_>| matches!(message, ServerMessage::OrdersAccepted { .. });
        watch_until(&mut viewer, &mut screens[0], accepted).await?;
        give(&mut other, 1, turn, 1).await?;
        for (client, screen) in [&mut viewer, &mut witness, &mut other]
            .into_iter()
            .zip(&mut screens)
        {
            let played = |message: &ServerMessage<'_>| matches!(message, ServerMessage::TurnResolved(resolved) if resolved.turn == turn);
            watch_until(client, screen, played).await?;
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
async fn no_connection_receives_a_seed() -> TestResult {
    let folder = Folder::new()?;
    let storage = StorageLocation::File(folder.database());
    let server = start(|config| config.storage = storage).await?;
    let addr = server.local_addr();
    let (mut host, mut guest, code, first) = private_match(addr, [4, 5], team(STURDY)?).await?;
    let mut witness = Client::connect(addr, 6).await?;
    witness.join_room(code, None).await?;
    let match_id = first.match_id;
    guest.send(&ClientMessage::Forfeit { match_id }).await?;
    for client in [&mut guest, &mut host] {
        client.send(&ClientMessage::Rematch { match_id }).await?;
    }
    let mut screens = [Vec::new(), Vec::new(), Vec::new()];
    let started = |message: &ServerMessage<'_>| matches!(message, ServerMessage::MatchStarted(started) if started.match_id != match_id);
    let mut members = [host, guest, witness];
    for (client, screen) in members.iter_mut().zip(&mut screens) {
        read_until(client, screen, started).await?;
    }
    let teams = [team(STURDY)?; 2];
    let (first, second, ranked) = ranked_match(addr, [7, 8], teams).await?;
    server.shutdown().await?;
    let mut frames: Vec<Bytes> = screens.concat();
    for mut client in members.into_iter().chain([first, second]) {
        while let Ok(frame) = client.receive().await {
            frames.push(frame);
        }
    }
    for match_id in 1..=ranked.match_id {
        let seed = folder.seed_of(match_id)?.ok_or("no seed")?.seed;
        for part in seed.as_chunks::<8>().0 {
            let told = |frame: &Bytes| frame.windows(8).any(|bytes| bytes == part);
            assert!(!frames.iter().any(told), "{match_id}");
        }
    }
    let ends = frames.iter().map(|frame| message(frame));
    let ends = ends.filter(|told| matches!(told, Ok(ServerMessage::MatchEnded(_))));
    assert_eq!(ends.count(), 8);
    Ok(())
}

async fn read_until(
    client: &mut Client,
    screen: &mut Vec<Bytes>,
    reached: impl Fn(&ServerMessage<'_>) -> bool,
) -> TestResult {
    loop {
        let frame = client.receive().await?;
        screen.push(frame.clone());
        if reached(&message(&frame)?) {
            return Ok(());
        }
    }
}
