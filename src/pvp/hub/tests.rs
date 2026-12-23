use std::sync::Arc;
use std::time::{Duration, Instant};

use playdqmj1_core::proto::{
    BattleTeamSnapshot, ClientAction, ClientMessage, KeyId, League, MAX_TEAM_SIZE, MatchEndReason,
    Nickname, ProtocolErrorCode, QueueJoin, RoomCreate, RoomJoin, RoomRole, ServerMessage,
    SignatureAlgorithm, SubmitTurnOrders, TeamMonster,
};
use playdqmj1_core::sim::ActionKind;

use super::deadlines::{Deadlines, TurnDeadline};
use super::{Delivery, PvpHub, SessionIdentity, lock};
use crate::auth::Player;
use crate::config::StorageLocation;
use crate::rules::LoadedRules;
use crate::storage::StorageHandle;
use crate::storage::writer::WriterTiming;

type TestResult = Result<(), Box<dyn std::error::Error>>;

fn hub(turn_timeout: Duration) -> Result<PvpHub, Box<dyn std::error::Error>> {
    let timing = WriterTiming {
        batch: Duration::from_millis(5),
        recovery: Duration::from_millis(5),
    };
    let storage = StorageHandle::spawn(&StorageLocation::InMemory, 4096, timing, 16)?;
    Ok(PvpHub::new(
        Arc::new(LoadedRules::synthetic()?),
        storage,
        8,
        8,
        4,
        turn_timeout,
    ))
}

fn identity(hub: &PvpHub, seed: u8) -> Result<SessionIdentity, Box<dyn std::error::Error>> {
    let session_id = hub.allocate_session_id()?;
    hub.register_session(session_id)?;
    let alg = SignatureAlgorithm::Ed25519;
    let player = Player {
        key_id: KeyId::derive(alg, &[seed; 32]),
        public_key: [seed; 32],
        alg,
        nickname: Nickname::from_str_checked("Tester")?,
    };
    Ok(SessionIdentity { session_id, player })
}

fn team() -> Result<BattleTeamSnapshot, Box<dyn std::error::Error>> {
    Ok(BattleTeamSnapshot::new(&[TeamMonster {
        species_id: 1,
        level: 20,
        max_hp: 500,
        max_mp: 30,
        attack: 50,
        defense: 50,
        agility: 50,
        wisdom: 50,
        resistances: [1; 20],
        evasion_tier: 0,
        crit_denom: 32,
    }])?)
}

fn private_match(
    hub: &PvpHub,
) -> Result<(SessionIdentity, SessionIdentity, u64), Box<dyn std::error::Error>> {
    let (host, guest) = (identity(hub, 1)?, identity(hub, 2)?);
    let create = ClientMessage::RoomCreate(RoomCreate {
        league: League::Untested,
        allow_spectators: false,
        team: team()?,
    });
    let [created] = hub
        .handle_client_message(host, &create)
        .try_into()
        .map_err(|_| "one reply")?;
    let ServerMessage::RoomCreated(room) = created.message else {
        return Err("expected RoomCreated".into());
    };
    let join = ClientMessage::RoomJoin(RoomJoin {
        code: room.code,
        role: RoomRole::Player,
        team: Some(team()?),
    });
    let started = hub.handle_client_message(guest, &join);
    let Some(ServerMessage::MatchStarted(start)) = started.first().map(|d| &d.message) else {
        return Err("expected MatchStarted".into());
    };
    Ok((host, guest, start.match_id))
}

fn ended(deliveries: &[Delivery]) -> Option<(u8, MatchEndReason)> {
    deliveries
        .iter()
        .find_map(|delivery| match delivery.message {
            ServerMessage::MatchEnded(end) => Some((end.winner_side, end.reason)),
            _ => None,
        })
}

#[tokio::test]
async fn a_pending_ending_wins_over_a_later_disconnect() -> TestResult {
    let hub = hub(Duration::from_secs(45))?;
    let (host, _, match_id) = private_match(&hub)?;
    let shared = lock(&hub.lobby)?
        .matches
        .get(&match_id)
        .cloned()
        .ok_or("match")?;
    lock(&shared)?.ending = Some((0, MatchEndReason::Knockout));
    let deliveries = hub.handle_disconnect(host.session_id);
    assert_eq!(ended(&deliveries), Some((0, MatchEndReason::Knockout)));
    assert_eq!(hub.active_match_count(), 0);
    assert!(hub.handle_disconnect(host.session_id).is_empty());
    Ok(())
}

#[tokio::test]
async fn a_stale_turn_deadline_leaves_the_match_running() -> TestResult {
    let hub = hub(Duration::ZERO)?;
    let (_, _, match_id) = private_match(&hub)?;
    let shared = lock(&hub.lobby)?
        .matches
        .get(&match_id)
        .cloned()
        .ok_or("match")?;
    lock(&shared)?.state.turn = 1;
    assert!(hub.expire_timed_out_turns(Instant::now()).is_empty());
    assert_eq!(hub.active_match_count(), 1);
    let deadline = lock(&shared)?.turn_deadline(Duration::ZERO);
    hub.deadlines.schedule(TurnDeadline {
        at: deadline,
        match_id,
        turn: 1,
    })?;
    let deliveries = hub.expire_timed_out_turns(Instant::now());
    assert_eq!(ended(&deliveries), Some((2, MatchEndReason::Timeout)));
    assert_eq!(hub.active_match_count(), 0);
    Ok(())
}

#[tokio::test]
async fn deadlines_are_taken_in_order_and_wake_the_waiter() -> TestResult {
    let deadlines = Arc::new(Deadlines::default());
    let now = Instant::now();
    let waiter = tokio::spawn({
        let deadlines = Arc::clone(&deadlines);
        async move { deadlines.wait().await }
    });
    let later = TurnDeadline {
        at: now + Duration::from_secs(60),
        match_id: 1,
        turn: 0,
    };
    let sooner = TurnDeadline {
        at: now,
        match_id: 2,
        turn: 3,
    };
    deadlines.schedule(later)?;
    tokio::time::timeout(Duration::from_secs(1), waiter).await??;
    deadlines.schedule(sooner)?;
    assert_eq!(deadlines.take_due(now)?, vec![sooner]);
    assert_eq!(deadlines.take_due(now)?, Vec::new());
    assert_eq!(deadlines.take_due(later.at)?, vec![later]);
    Ok(())
}

#[tokio::test]
async fn a_stop_keeps_an_acquired_result_and_starts_no_other_match() -> TestResult {
    let hub = hub(Duration::from_secs(45))?;
    let (host, guest, match_id) = private_match(&hub)?;
    let shared = lock(&hub.lobby)?
        .matches
        .get(&match_id)
        .cloned()
        .ok_or("match")?;
    {
        let mut active = lock(&shared)?;
        active.ending = Some((1, MatchEndReason::Knockout));
        active.ranked = true;
    }
    let [acquired] = hub.stop().try_into().map_err(|_| "one delivery")?;
    assert!(acquired.awaits_rating());
    let [confirmed] = hub
        .confirm(acquired)
        .await
        .try_into()
        .map_err(|_| "one delivery")?;
    let ServerMessage::MatchEnded(end) = confirmed.message else {
        return Err("expected MatchEnded".into());
    };
    assert_eq!((end.winner_side, end.rating_delta_p1), (1, 16));
    let (league, team) = (League::Vanilla, team()?);
    for player in [host, guest] {
        let join = ClientMessage::QueueJoin(QueueJoin { league, team });
        let refused = hub.handle_client_message(player, &join);
        let Some(ServerMessage::Error(error)) = refused.first().map(|d| &d.message) else {
            return Err("expected a refusal".into());
        };
        assert_eq!(error.code, ProtocolErrorCode::InternalError);
        assert_eq!(error.detail_code, 4);
    }
    assert!(hub.stop().is_empty());
    Ok(())
}

#[tokio::test]
async fn the_turn_after_a_resolved_one_expires_too() -> TestResult {
    let hub = hub(Duration::from_secs(45))?;
    let (host, guest, match_id) = private_match(&hub)?;
    for (player, actor, target) in [(host, 0, 4), (guest, 4, 0)] {
        let mut actions = [ClientAction::default(); MAX_TEAM_SIZE];
        actions[0] = ClientAction {
            actor,
            target,
            kind: ActionKind::Defend,
        };
        let orders = ClientMessage::SubmitTurnOrders(SubmitTurnOrders {
            match_id,
            turn: 0,
            count: 1,
            actions,
        });
        let resolved = hub.handle_client_message(player, &orders);
        assert_eq!(resolved.len(), usize::from(actor == 4));
    }
    let later = Instant::now() + Duration::from_secs(46);
    let deliveries = hub.expire_timed_out_turns(later);
    assert_eq!(ended(&deliveries), Some((2, MatchEndReason::Timeout)));
    Ok(())
}

#[tokio::test]
async fn players_are_free_after_a_result_that_storage_refuses() -> TestResult {
    let hub = hub(Duration::from_secs(45))?;
    let (host, guest, match_id) = private_match(&hub)?;
    let shared = lock(&hub.lobby)?
        .matches
        .get(&match_id)
        .cloned()
        .ok_or("match")?;
    lock(&shared)?.ranked = true;
    hub.storage.shutdown().await?;
    let deliveries = hub.handle_client_message(host, &ClientMessage::Forfeit { match_id });
    assert_eq!(ended(&deliveries), Some((1, MatchEndReason::Forfeit)));
    assert_eq!(deliveries.len(), 2);
    let (league, team) = (League::Vanilla, team()?);
    let join = ClientMessage::QueueJoin(QueueJoin { league, team });
    for player in [host, guest] {
        let accepted = hub.handle_client_message(player, &join);
        assert!(!matches!(accepted[0].message, ServerMessage::Error(_)));
    }
    assert_eq!(hub.active_match_count(), 1);
    Ok(())
}

#[tokio::test]
async fn a_guest_with_a_forbidden_team_leaves_the_room_open() -> TestResult {
    let hub = hub(Duration::from_secs(45))?;
    let (host, guest) = (identity(&hub, 1)?, identity(&hub, 2)?);
    let create = ClientMessage::RoomCreate(RoomCreate {
        league: League::Vanilla,
        allow_spectators: false,
        team: team()?,
    });
    let created = hub.handle_client_message(host, &create);
    let Some(ServerMessage::RoomCreated(room)) = created.first().map(|d| &d.message) else {
        return Err("expected RoomCreated".into());
    };
    let join = |team| {
        ClientMessage::RoomJoin(RoomJoin {
            code: room.code,
            role: RoomRole::Player,
            team: Some(team),
        })
    };
    let mut forbidden = team()?.members()[0];
    forbidden.max_hp = 999;
    let refused = hub.handle_client_message(guest, &join(BattleTeamSnapshot::new(&[forbidden])?));
    let Some(ServerMessage::Error(error)) = refused.first().map(|d| &d.message) else {
        return Err("expected a refusal".into());
    };
    assert_eq!(error.code, ProtocolErrorCode::InvalidTeam);
    let started = hub.handle_client_message(guest, &join(team()?));
    assert!(matches!(started[0].message, ServerMessage::MatchStarted(_)));
    Ok(())
}
