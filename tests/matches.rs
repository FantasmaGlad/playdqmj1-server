mod common;

use std::time::Duration;

use common::client::{Client, fight, private_match, ranked_match};
use common::tables::{FIREBALL, HERB, UNSUPPORTED};
use common::{
    FRAGILE, Folder, STRONG, STURDY, TestResult, attack, member, order, rules, start, submit, team,
};
use playdqmj1_core::proto::{
    ActionFault, ClientMessage, ErrorDetail, League, MatchEndReason, ProtocolErrorCode,
    RatingChange, RoomCreate, SPECTATOR_SIDE, ShownEvent, Team, TeamFault, verify_seed,
};
use playdqmj1_core::sim::{ActionKind, BattleWinner, Inventory, ItemStack, LogEvent};
use playdqmj1_server::{ServerInstance, StorageLocation};

const RISE: RatingChange = RatingChange {
    before: 1_000,
    after: 1_016,
};
const FALL: RatingChange = RatingChange {
    before: 1_000,
    after: 984,
};

#[tokio::test]
async fn a_ranked_knockout_moves_both_ratings_of_its_league_only() -> TestResult {
    let server = start(|_| {}).await?;
    let teams = [team(STRONG)?, team(FRAGILE)?];
    let (mut winner, mut loser, started) = ranked_match(server.local_addr(), [1, 2], teams).await?;
    assert_eq!(winner.hello.rules_digest, rules()?.digest());
    assert!(started.ranked && !started.resumed);
    assert_eq!((started.league, started.turn), (League::Vanilla, 0));
    let id = started.match_id;
    let [seen, other] = fight(&mut winner, &mut loser, id).await?;
    assert_eq!(other.next_deadline_ms, None);
    assert_eq!((seen.digest, &seen.events), (other.digest, &other.events));
    let last = ShownEvent::Told(LogEvent::BattleEnded {
        winner: BattleWinner::Side(0),
    });
    assert_eq!(seen.events.last(), Some(&last));
    let end = winner.ended().await?;
    assert_eq!(loser.ended().await?, end);
    assert_eq!(end.winner, Some(BattleWinner::Side(0)));
    assert_eq!(end.reason, MatchEndReason::Knockout);
    assert_eq!(end.turns, seen.number + 1);
    assert_eq!(end.ratings, Some([RISE, FALL]));
    let published = winner.seed().await?;
    assert_eq!(loser.seed().await?, published);
    assert_eq!(published.0, id);
    verify_seed(id, &published.1, &started.seed_commitment)?;
    server.storage().flush().await?;
    let standings = server.storage().snapshots();
    let names: Vec<_> = standings.vanilla.entries.iter().map(|e| e.key_id).collect();
    assert_eq!(names, [winner.key_id, loser.key_id]);
    assert_eq!(standings.vanilla.entries[0].winning_species, [1]);
    assert_eq!(standings.vanilla.entries[1].winning_species.len(), 0);
    assert_eq!(standings.untested.entries.len(), 0);
    server.shutdown().await?;
    Ok(())
}

#[tokio::test]
async fn cards_show_the_stored_rating_of_a_returning_player() -> TestResult {
    let server = start(|_| {}).await?;
    let addr = server.local_addr();
    let teams = [team(STRONG)?, team(FRAGILE)?];
    let (mut winner, mut loser, started) = ranked_match(addr, [1, 2], teams).await?;
    let fresh = started.players.map(|card| (card.rating, card.ranked));
    assert_eq!(fresh, [(1_000, false); 2]);
    let forfeit = ClientMessage::Forfeit {
        match_id: started.match_id,
    };
    loser.send(&forfeit).await?;
    assert_eq!(winner.ended().await?.reason, MatchEndReason::Forfeit);
    assert_eq!(loser.ended().await?.ratings, Some([RISE, FALL]));
    drop((winner, loser));
    common::wait_until(|| server.hub().session_count() == 0).await?;
    let mut returning = Client::connect(addr, 2).await?;
    server.storage().flush().await?;
    returning.stays_silent().await?;
    returning.wait_in_queue(League::Vanilla, teams[1]).await?;
    let mut fresh = Client::connect(addr, 3).await?;
    fresh.join_queue(League::Vanilla, teams[0]).await?;
    let cards = fresh.started().await?.players;
    let shown = cards.map(|card| (card.rating, card.ranked));
    assert_eq!(shown, [(984, true), (1_000, false)]);
    server.shutdown().await?;
    Ok(())
}

#[tokio::test]
async fn a_private_match_is_unranked_and_shown_to_its_spectators() -> TestResult {
    let server = start(|_| {}).await?;
    let addr = server.local_addr();
    let mut host = Client::connect(addr, 10).await?;
    let mut early = Client::connect(addr, 11).await?;
    let mut guest = Client::connect(addr, 12).await?;
    let mut late = Client::connect(addr, 13).await?;
    let code = host.create_room(true, team(STURDY)?).await?;
    early.join_room(code, None).await?;
    assert_eq!(early.room_created().await?, code);
    assert_eq!(host.room_members().await?, (1, 1));
    guest.join_room(code, Some(team(STURDY)?)).await?;
    let started = host.started().await?;
    assert!(!started.ranked);
    assert_eq!(guest.started().await?.your_side, 1);
    late.join_room(code, None).await?;
    for spectator in [&mut early, &mut late] {
        let seen = spectator.started().await?;
        assert_eq!(
            (seen.match_id, seen.your_side),
            (started.match_id, SPECTATOR_SIDE)
        );
        assert_eq!(seen.board.allies(), []);
        assert_eq!(seen.board.foes().len(), 2);
    }
    for spectators in 1..=2 {
        assert_eq!(host.room_members().await?, (2, spectators));
    }
    let id = started.match_id;
    for (player, side) in [(&mut host, 0), (&mut guest, 1)] {
        player.give(&attack(id, 0, side)?).await?;
    }
    let events = host.turn().await?.events;
    for spectator in [&mut early, &mut late] {
        assert_eq!(spectator.turn().await?.events, events);
    }
    guest.send(&ClientMessage::Forfeit { match_id: id }).await?;
    for client in [&mut host, &mut early, &mut late] {
        let end = client.ended().await?;
        assert_eq!(end.winner, Some(BattleWinner::Side(0)));
        assert_eq!((end.reason, end.ratings), (MatchEndReason::Forfeit, None));
    }
    server.storage().flush().await?;
    assert_eq!(server.storage().snapshots().untested.entries.len(), 0);
    server.shutdown().await?;
    Ok(())
}

#[tokio::test]
async fn a_closed_room_is_announced_to_its_spectators() -> TestResult {
    let server = start(|config| config.max_spectators_per_room = 1).await?;
    let addr = server.local_addr();
    let mut host = Client::connect(addr, 20).await?;
    let mut spectator = Client::connect(addr, 21).await?;
    let mut refused = Client::connect(addr, 22).await?;
    let code = host.create_room(true, team(STURDY)?).await?;
    spectator.join_room(code, None).await?;
    spectator.room_created().await?;
    refused.join_room(code, None).await?;
    assert_eq!(refused.error().await?.code, ProtocolErrorCode::RoomFull);
    host.send(&ClientMessage::RoomLeave).await?;
    let closed = spectator.error().await?;
    assert_eq!(closed.code, ProtocolErrorCode::RoomNotFound);
    assert_eq!(closed.detail, ErrorDetail::Other(1));
    let quiet = host.create_room(false, team(STURDY)?).await?;
    spectator.join_room(quiet, None).await?;
    let refused = spectator.error().await?;
    assert_eq!(refused.code, ProtocolErrorCode::RoomFull);
    assert_eq!(refused.detail, ErrorDetail::Other(1));
    server.shutdown().await?;
    Ok(())
}

#[tokio::test]
async fn a_key_holds_one_position_whatever_its_sessions() -> TestResult {
    let server = start(|_| {}).await?;
    let addr = server.local_addr();
    let sturdy = team(STURDY)?;
    let mut first = Client::connect(addr, 30).await?;
    let mut second = Client::connect(addr, 30).await?;
    first.wait_in_queue(League::Vanilla, sturdy).await?;
    second.join_queue(League::Vanilla, sturdy).await?;
    assert_eq!(
        second.error().await?.code,
        ProtocolErrorCode::AlreadyEngaged
    );
    second.send(&ClientMessage::QueueLeave).await?;
    assert_eq!(first.queue_status().await?, (League::Vanilla, 0));
    second.wait_in_queue(League::Untested, sturdy).await?;
    first.join_queue(League::Vanilla, sturdy).await?;
    assert_eq!(first.error().await?.code, ProtocolErrorCode::AlreadyEngaged);
    second.send(&ClientMessage::QueueLeave).await?;
    let code = second.create_room(false, sturdy).await?;
    first.join_room(code, Some(sturdy)).await?;
    assert_eq!(first.error().await?.code, ProtocolErrorCode::AlreadyEngaged);
    server.shutdown().await?;
    Ok(())
}

#[tokio::test]
async fn a_spectator_who_leaves_is_no_longer_counted_and_may_play() -> TestResult {
    let server = start(|_| {}).await?;
    let addr = server.local_addr();
    let sturdy = team(STURDY)?;
    let (mut host, _guest, code, _) = private_match(addr, [31, 32], sturdy).await?;
    let mut spectator = Client::connect(addr, 33).await?;
    spectator.join_room(code, None).await?;
    spectator.started().await?;
    spectator.join_queue(League::Vanilla, sturdy).await?;
    let refused = spectator.error().await?;
    assert_eq!(refused.code, ProtocolErrorCode::AlreadyEngaged);
    spectator.send(&ClientMessage::RoomLeave).await?;
    spectator.wait_in_queue(League::Vanilla, sturdy).await?;
    let mut cut = Client::connect(addr, 34).await?;
    cut.join_room(code, None).await?;
    cut.started().await?;
    drop(cut);
    for spectators in [0, 1, 0, 1, 0] {
        assert_eq!(host.room_members().await?, (2, spectators));
    }
    server.shutdown().await?;
    Ok(())
}

#[tokio::test]
async fn each_refused_order_names_its_fault_and_spares_the_opponent() -> TestResult {
    let server = start(|_| {}).await?;
    let teams = [team(STURDY)?; 2];
    let (mut player, mut opponent, started) =
        ranked_match(server.local_addr(), [40, 41], teams).await?;
    let id = started.match_id;
    opponent.give(&attack(id, 0, 1)?).await?;
    let strike = order(0, 4, ActionKind::Attack);
    for (orders, fault) in [
        (
            vec![order(4, 0, ActionKind::Attack)],
            ActionFault::OtherSide,
        ),
        (
            vec![order(1, 4, ActionKind::Attack)],
            ActionFault::EmptySlot,
        ),
        (
            vec![order(0, 0, ActionKind::Attack)],
            ActionFault::ImpossibleTarget,
        ),
        (
            vec![order(0, 4, ActionKind::Skill(UNSUPPORTED))],
            ActionFault::UnsupportedSkill,
        ),
        (
            vec![strike, order(3, 0, ActionKind::Item(HERB))],
            ActionFault::MissingItem,
        ),
        (vec![strike, strike], ActionFault::DuplicateOrder),
    ] {
        player.send(&submit(id, 0, &orders)?).await?;
        let error = player.error().await?;
        assert_eq!(error.code, ProtocolErrorCode::InvalidAction);
        assert_eq!(error.detail, ErrorDetail::Action(fault));
    }
    opponent.send(&attack(id, 0, 1)?).await?;
    let repeated = ErrorDetail::Action(ActionFault::DuplicateOrder);
    assert_eq!(opponent.error().await?.detail, repeated);
    player.give(&attack(id, 0, 0)?).await?;
    assert_eq!(player.turn().await?.number, 0);
    assert_eq!(opponent.turn().await?.number, 0);
    for turn in [0, 2] {
        player.send(&attack(id, turn, 0)?).await?;
        let error = player.error().await?;
        assert_eq!(error.code, ProtocolErrorCode::InvalidTurn);
        assert_eq!(error.detail, ErrorDetail::Other(1));
    }
    server.shutdown().await?;
    Ok(())
}

#[tokio::test]
async fn every_standing_fighter_needs_an_order() -> TestResult {
    let server = start(|_| {}).await?;
    let addr = server.local_addr();
    let pair = Team::new(&[member(STURDY); 2], Inventory::default())?;
    let (mut player, mut opponent, _, started) = private_match(addr, [44, 45], pair).await?;
    let id = started.match_id;
    let orders = [0, 1].map(|slot| order(slot, 4, ActionKind::Attack));
    for alone in orders {
        player.send(&submit(id, 0, &[alone])?).await?;
        let missing = ErrorDetail::Action(ActionFault::MissingOrder);
        assert_eq!(player.error().await?.detail, missing);
    }
    player.give(&submit(id, 0, &orders)?).await?;
    let answers = [4, 5].map(|slot| order(slot, 0, ActionKind::Attack));
    opponent.give(&submit(id, 0, &answers)?).await?;
    assert_eq!(player.turn().await?.number, 0);
    server.shutdown().await?;
    Ok(())
}

#[tokio::test]
async fn a_skill_without_enough_mp_is_refused_on_reception() -> TestResult {
    let server = start(|_| {}).await?;
    let teams = [team(STURDY)?; 2];
    let (mut player, mut opponent, started) =
        ranked_match(server.local_addr(), [42, 43], teams).await?;
    let id = started.match_id;
    let fireball = [order(0, 4, ActionKind::Skill(FIREBALL))];
    player.give(&submit(id, 0, &fireball)?).await?;
    opponent.give(&attack(id, 0, 1)?).await?;
    let allies = player.turn().await?;
    assert_eq!(allies.board.allies()[0].mp, 0);
    opponent.turn().await?;
    player.send(&submit(id, 1, &fireball)?).await?;
    let error = player.error().await?;
    assert_eq!(error.detail, ErrorDetail::Action(ActionFault::NotEnoughMp));
    opponent.give(&attack(id, 1, 1)?).await?;
    player.give(&attack(id, 1, 0)?).await?;
    assert_eq!(opponent.turn().await?.number, 1);
    server.shutdown().await?;
    Ok(())
}

#[tokio::test]
async fn teams_follow_the_rules_of_their_league() -> TestResult {
    let server = start(|_| {}).await?;
    let mut player = Client::connect(server.local_addr(), 50).await?;
    let herbs = Inventory::new(&[ItemStack {
        item_id: HERB,
        count: 1,
    }])?;
    let overgrown = [501, 10, 10, 10];
    for (refused, fault) in [
        (team(overgrown)?, TeamFault::Stats),
        (Team::new(&[member(STURDY)], herbs)?, TeamFault::Items),
    ] {
        player.join_queue(League::Vanilla, refused).await?;
        let error = player.error().await?;
        assert_eq!(error.code, ProtocolErrorCode::InvalidTeam);
        assert_eq!(error.detail, ErrorDetail::Team(fault));
        player.wait_in_queue(League::Untested, refused).await?;
        player.send(&ClientMessage::QueueLeave).await?;
    }
    let mut stranger = member(STURDY);
    stranger.origin.species_id = 9;
    let unknown = Team::new(&[stranger], Inventory::default())?;
    player.join_queue(League::Untested, unknown).await?;
    let error = player.error().await?;
    assert_eq!(error.detail, ErrorDetail::Team(TeamFault::Species));
    server.shutdown().await?;
    Ok(())
}

#[tokio::test]
async fn a_silent_player_loses_a_ranked_match_at_its_third_deadline() -> TestResult {
    let server = start(|config| config.turn_timeout_secs = 1).await?;
    let teams = [team(STURDY)?; 2];
    let (mut player, mut silent, started) =
        ranked_match(server.local_addr(), [51, 52], teams).await?;
    for turn in 0..3 {
        player.give(&attack(started.match_id, turn, 0)?).await?;
        if turn < 2 {
            assert_eq!(player.turn().await?.number, turn);
            assert_eq!(silent.turn().await?.number, turn);
        }
    }
    let end = player.ended().await?;
    assert_eq!(silent.ended().await?, end);
    assert_eq!(end.winner, Some(BattleWinner::Side(0)));
    assert_eq!((end.reason, end.turns), (MatchEndReason::Timeout, 2));
    assert_eq!(end.ratings, Some([RISE, FALL]));
    server.shutdown().await?;
    Ok(())
}

#[tokio::test]
async fn waiting_rooms_and_matches_have_their_own_limits() -> TestResult {
    let server = start(|config| {
        config.max_rooms = 1;
        config.max_matches = 1;
    })
    .await?;
    let addr = server.local_addr();
    let sturdy = team(STURDY)?;
    let mut host = Client::connect(addr, 60).await?;
    let code = host.create_room(false, sturdy).await?;
    let mut other = Client::connect(addr, 61).await?;
    other.send(&ClientMessage::RoomLeave).await?;
    let create = ClientMessage::RoomCreate(playdqmj1_core::proto::RoomCreate {
        league: League::Untested,
        allow_spectators: false,
        team: sturdy,
    });
    other.send(&create).await?;
    let refused = other.error().await?;
    assert_eq!(refused.code, ProtocolErrorCode::RoomFull);
    assert_eq!(refused.detail, ErrorDetail::Other(2));
    assert!(refused.retry_after_ms > 0);
    let (_first, _second, _) = ranked_match(addr, [62, 63], [sturdy; 2]).await?;
    other.join_room(code, Some(sturdy)).await?;
    assert_eq!(other.error().await?.detail, ErrorDetail::Other(2));
    assert_eq!(server.hub().active_match_count(), 1);
    server.shutdown().await?;
    Ok(())
}

#[tokio::test]
async fn a_room_without_an_opponent_expires() -> TestResult {
    let server = start(|config| config.room_timeout_secs = 1).await?;
    let addr = server.local_addr();
    let mut host = Client::connect(addr, 70).await?;
    let mut spectator = Client::connect(addr, 71).await?;
    let code = host.create_room(true, team(STURDY)?).await?;
    spectator.join_room(code, None).await?;
    spectator.room_created().await?;
    for member in [&mut host, &mut spectator] {
        let closed = member.error().await?;
        assert_eq!(closed.code, ProtocolErrorCode::RoomNotFound);
        assert_eq!(closed.detail, ErrorDetail::Other(1));
    }
    let (_host, _guest, played, _) = private_match(addr, [72, 73], team(STURDY)?).await?;
    tokio::time::sleep(Duration::from_millis(1_100)).await;
    host.join_room(played, None).await?;
    host.started().await?;
    server.shutdown().await?;
    Ok(())
}

#[tokio::test]
async fn a_result_refused_by_the_database_announces_no_rating() -> TestResult {
    let folder = Folder::new()?;
    let database = folder.database();
    let server: ServerInstance = start(|config| {
        config.storage = StorageLocation::File(database.clone());
    })
    .await?;
    let teams = [team(STURDY)?; 2];
    let (mut a, mut b, started) = ranked_match(server.local_addr(), [1, 2], teams).await?;
    server.storage().flush().await?;
    let external = rusqlite::Connection::open(&database)?;
    let before = server.storage().snapshots();
    external.execute_batch(
        "CREATE TRIGGER reject_insert BEFORE INSERT ON matches
         BEGIN SELECT RAISE(ABORT,'write rejected'); END;",
    )?;
    let match_id = started.match_id;
    a.send(&ClientMessage::Forfeit { match_id }).await?;
    for client in [&mut a, &mut b] {
        let end = client.ended().await?;
        assert_eq!((end.match_id, end.ratings), (match_id, None));
        assert_eq!(end.winner, Some(BattleWinner::Side(1)));
        assert_eq!(end.reason, MatchEndReason::Forfeit);
        let error = client.error().await?;
        assert_eq!(error.code, ProtocolErrorCode::InternalError);
        assert_eq!(error.detail, ErrorDetail::Other(3));
    }
    server.storage().flush().await?;
    let stored = external.query_row("SELECT COUNT(*) FROM matches", [], |row| row.get(0));
    assert_eq!(stored, Ok(0));
    assert_eq!(server.hub().active_match_count(), 0);
    assert_eq!(before, server.storage().snapshots());
    assert!(server.storage().is_stale());
    assert_eq!(server.storage().error_count(), 1);
    drop(external);
    server.shutdown().await?;
    Ok(())
}

#[tokio::test]
async fn a_guest_with_a_forbidden_team_leaves_the_room_open() -> TestResult {
    let server = start(|_| {}).await?;
    let addr = server.local_addr();
    let (mut host, mut guest) = (
        Client::connect(addr, 91).await?,
        Client::connect(addr, 92).await?,
    );
    let create = ClientMessage::RoomCreate(RoomCreate {
        league: League::Vanilla,
        allow_spectators: false,
        team: team(STURDY)?,
    });
    host.send(&create).await?;
    let code = host.room_created().await?;
    let mut forbidden = member(STURDY);
    forbidden.stats.attack = 999;
    let forbidden = Team::new(&[forbidden], Inventory::default())?;
    guest.join_room(code, Some(forbidden)).await?;
    assert_eq!(guest.error().await?.code, ProtocolErrorCode::InvalidTeam);
    guest.join_room(code, Some(team(STURDY)?)).await?;
    assert_eq!(guest.started().await?.league, League::Vanilla);
    assert_eq!(host.started().await?.league, League::Vanilla);
    server.shutdown().await?;
    Ok(())
}
