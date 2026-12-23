mod absences;
mod results;
mod seeds;
mod veils;

use std::sync::Arc;
use std::time::Duration;

use axum::body::Bytes;
use playdqmj1_core::proto::{
    ClientMessage, ErrorDetail, Incoming, KeyId, League, MatchEndReason, MatchEnded, MatchStarted,
    Nickname, OrderList, ProtocolErrorCode, QueueJoin, RoomCode, RoomCreate, RoomJoin,
    ServerMessage, ShownEvent, SignatureAlgorithm, SubmitOrders, Team, decode_server_frame,
};
use playdqmj1_core::sim::{
    ActionKind, BattleOrder, BattleWinner, FighterStats, Inventory, MonsterOrigin, TeamMember,
};
use tokio::sync::mpsc;

use super::{HubLimits, PendingResults, PvpHub, Subject};
use crate::auth::Player;
use crate::pvp::{MAX_MATCH_TURNS, Moment, Outcome, Session};
use crate::rules::LoadedRules;
use crate::storage::{StorageCommand, StorageHandle};
use crate::tables::synthetic;

type TestResult<T = ()> = Result<T, Box<dyn std::error::Error>>;

const TURN: Duration = Duration::from_secs(45);
const RESUME: Duration = Duration::from_secs(60);
const REMATCH: Duration = Duration::from_secs(60);

struct Bench {
    hub: PvpHub,
    _results: PendingResults,
    stored: mpsc::Receiver<StorageCommand>,
}

impl Bench {
    fn new() -> TestResult<Self> {
        Self::returning_within(RESUME)
    }

    fn returning_within(resume_timeout: Duration) -> TestResult<Self> {
        Self::limited(resume_timeout, 4_096)
    }

    fn waiting_for(waiting_frames: usize) -> TestResult<Self> {
        Self::limited(RESUME, waiting_frames)
    }

    fn limited(resume_timeout: Duration, waiting_frames: usize) -> TestResult<Self> {
        let limits = HubLimits {
            max_rooms: 8,
            max_matches: 8,
            max_spectators: 4,
            waiting_frames,
            turn_timeout: TURN,
            resume_timeout,
            room_timeout: Duration::from_secs(600),
            rematch_timeout: REMATCH,
        };
        let (storage, commands) = StorageHandle::unserved(16);
        let rules = Arc::new(LoadedRules::from_files(synthetic())?);
        let (hub, results) = PvpHub::new(rules, storage, limits);
        Ok(Self {
            hub,
            _results: results,
            stored: commands,
        })
    }

    fn enter(&self, seed: u8) -> TestResult<Peer> {
        let alg = SignatureAlgorithm::Ed25519;
        let player = Player {
            key_id: KeyId::derive(alg, &[seed; 32]),
            public_key: [seed; 32],
            alg,
            nickname: Nickname::from_str_checked("Tester")?,
        };
        let (session, frames) = self.hub.admit(player, Moment::now())?;
        let mut peer = Peer { session, frames };
        peer.next()?;
        Ok(peer)
    }

    fn private_match(&self, now: Moment) -> TestResult<(Peer, Peer, RoomCode, MatchStarted)> {
        let (mut host, mut guest) = (self.enter(1)?, self.enter(2)?);
        let (code, started) = self.meet(&mut host, &mut guest, now)?;
        Ok((host, guest, code, started))
    }

    fn ranked_match(&self, now: Moment) -> TestResult<(Peer, Peer, MatchStarted)> {
        let (mut first, mut second) = (self.enter(3)?, self.enter(4)?);
        for peer in [&first, &second] {
            self.hub.handle(&peer.session, &queue_join()?, now);
        }
        let started = first.started()?;
        second.started()?;
        Ok((first, second, started))
    }

    fn meet(
        &self,
        host: &mut Peer,
        guest: &mut Peer,
        now: Moment,
    ) -> TestResult<(RoomCode, MatchStarted)> {
        self.meet_with(host, guest, [team()?; 2], now)
    }

    fn meet_with(
        &self,
        host: &mut Peer,
        guest: &mut Peer,
        teams: [Team; 2],
        now: Moment,
    ) -> TestResult<(RoomCode, MatchStarted)> {
        let create = ClientMessage::RoomCreate(RoomCreate {
            league: League::Untested,
            allow_spectators: true,
            team: teams[0],
        });
        self.hub.handle(&host.session, &create, now);
        let code = host.room_created()?;
        let team = Some(teams[1]);
        let join = ClientMessage::RoomJoin(RoomJoin { code, team });
        self.hub.handle(&guest.session, &join, now);
        let started = host.started()?;
        guest.started()?;
        Ok((code, started))
    }

    fn strike(&self, peer: &Peer, match_id: u64, turn: u16, side: u8, now: Moment) -> TestResult {
        let (actor, target) = if side == 0 { (0, 4) } else { (4, 0) };
        let kind = ActionKind::Attack;
        let strike = BattleOrder {
            actor,
            target,
            kind,
        };
        self.give(peer, match_id, turn, &[strike], now)
    }

    fn give(
        &self,
        peer: &Peer,
        match_id: u64,
        turn: u16,
        orders: &[BattleOrder],
        now: Moment,
    ) -> TestResult {
        let submit = ClientMessage::SubmitOrders(SubmitOrders {
            match_id,
            turn,
            orders: OrderList::new(orders)?,
        });
        self.hub.handle(&peer.session, &submit, now);
        Ok(())
    }
}

struct Peer {
    session: Session,
    frames: mpsc::Receiver<Bytes>,
}

impl Peer {
    fn next(&mut self) -> TestResult<Bytes> {
        Ok(self.frames.try_recv()?)
    }

    fn room_created(&mut self) -> TestResult<RoomCode> {
        loop {
            let frame = self.next()?;
            if let ServerMessage::RoomCreated(created) = message(&frame)? {
                return Ok(created.code);
            }
        }
    }

    fn started(&mut self) -> TestResult<MatchStarted> {
        loop {
            let frame = self.next()?;
            if let ServerMessage::MatchStarted(started) = message(&frame)? {
                return Ok(started);
            }
        }
    }

    fn offers(&mut self) -> Vec<u64> {
        let mut offers = Vec::new();
        while let Ok(frame) = self.frames.try_recv() {
            if let Ok(ServerMessage::RematchOffered { match_id }) = message(&frame) {
                offers.push(match_id);
            }
        }
        offers
    }

    fn refusal(&mut self) -> Option<(ProtocolErrorCode, ErrorDetail)> {
        while let Ok(frame) = self.frames.try_recv() {
            if let Ok(ServerMessage::Error(error)) = message(&frame) {
                return Some((error.code, error.detail));
            }
        }
        None
    }

    fn ended(&mut self) -> Option<MatchEnded> {
        while let Ok(frame) = self.frames.try_recv() {
            if let Ok(ServerMessage::MatchEnded(end)) = message(&frame) {
                return Some(end);
            }
        }
        None
    }
}

fn message(frame: &[u8]) -> TestResult<ServerMessage<'_>> {
    match decode_server_frame(frame)? {
        Incoming::Message(message) => Ok(message),
        Incoming::Ignorable { kind } => Err(format!("unknown frame {kind}").into()),
    }
}

fn queue_join() -> TestResult<ClientMessage> {
    Ok(ClientMessage::QueueJoin(QueueJoin {
        league: League::Untested,
        team: team()?,
    }))
}

const STURDY: [u16; 6] = [999, 30, 1, 999, 50, 50];

fn team() -> TestResult<Team> {
    team_of(&[STURDY])
}

fn team_of(stats: &[[u16; 6]]) -> TestResult<Team> {
    let member = |stats: &[u16; 6]| TeamMember {
        origin: MonsterOrigin {
            species_id: 1,
            level: 20,
            ..MonsterOrigin::default()
        },
        stats: FighterStats::from_array(*stats),
        ..TeamMember::default()
    };
    let members: Vec<TeamMember> = stats.iter().map(member).collect();
    Ok(Team::new(&members, Inventory::default())?)
}

const fn defend(slot: u8) -> BattleOrder {
    BattleOrder {
        actor: slot,
        target: slot,
        kind: ActionKind::Defend,
    }
}

#[test]
fn a_pending_ending_wins_over_a_later_disconnection() -> TestResult {
    let bench = Bench::new()?;
    let now = Moment::now();
    let (host, mut guest, _, started) = bench.private_match(now)?;
    let won = Outcome::won_by(0, MatchEndReason::Knockout);
    let shared = bench.hub.lobby()?.matches[&started.match_id].clone();
    bench.hub.lock(&shared)?.ending = Some(won);
    bench.hub.disconnect(&host.session, now);
    bench.hub.expire(now.after(RESUME));
    let end = guest.ended().ok_or("end")?;
    assert_eq!((end.winner, end.reason), (won.winner, won.reason));
    assert_eq!(bench.hub.active_match_count(), 0);
    Ok(())
}

#[test]
fn an_ending_seen_by_two_callers_is_announced_once() -> TestResult {
    let bench = Bench::new()?;
    let now = Moment::now();
    let (host, mut guest, _, started) = bench.private_match(now)?;
    let match_id = started.match_id;
    let shared = bench.hub.lobby()?.matches[&match_id].clone();
    let forfeit = ClientMessage::Forfeit { match_id };
    bench.hub.handle(&host.session, &forfeit, now);
    let late = Some(Outcome::CANCELLED);
    let mut lobby = bench.hub.lobby()?;
    bench.hub.conclude(&mut lobby, &shared, now, late)?;
    assert_eq!(lobby.deadlines.take_due(now.instant), None);
    drop(lobby);
    assert!(guest.ended().is_some());
    assert!(guest.ended().is_none());
    let rematch = ClientMessage::Rematch { match_id };
    bench.hub.handle(&guest.session, &rematch, now);
    assert_eq!(guest.refusal(), None);
    Ok(())
}

#[test]
fn an_outdated_deadline_leaves_the_match_running() -> TestResult {
    let bench = Bench::new()?;
    let start = Moment::now();
    let (host, guest, _, started) = bench.private_match(start)?;
    let later = start.after(Duration::from_secs(44));
    bench.strike(&host, started.match_id, 0, 0, later)?;
    bench.strike(&guest, started.match_id, 0, 1, later)?;
    bench.hub.expire(start.after(TURN));
    assert_eq!(bench.turn_of(started.match_id), 1);
    bench.hub.expire(later.after(TURN));
    assert_eq!(bench.turn_of(started.match_id), 2);
    Ok(())
}

#[test]
fn a_match_without_a_winner_is_a_draw_at_the_last_turn() -> TestResult {
    let bench = Bench::new()?;
    let now = Moment::now();
    let (mut host, guest, _, started) = bench.private_match(now)?;
    for turn in 0..MAX_MATCH_TURNS {
        assert_eq!(bench.turn_of(started.match_id), turn);
        bench.give(&host, started.match_id, turn, &[defend(0)], now)?;
        bench.give(&guest, started.match_id, turn, &[defend(4)], now)?;
    }
    let end = host.ended().ok_or("end")?;
    assert_eq!(end.winner, Some(BattleWinner::Draw));
    assert_eq!(
        (end.reason, end.turns),
        (MatchEndReason::TurnLimit, MAX_MATCH_TURNS)
    );
    Ok(())
}

#[test]
fn a_ranked_seat_stays_taken_until_the_rating_is_known() -> TestResult {
    let bench = Bench::new()?;
    let now = Moment::now();
    let (mut first, second, started) = bench.ranked_match(now)?;
    let match_id = started.match_id;
    let forfeit = ClientMessage::Forfeit { match_id };
    bench.hub.handle(&second.session, &forfeit, now);
    assert!(first.ended().is_none());
    bench.hub.handle(&first.session, &queue_join()?, now);
    let refused = first.next()?;
    assert!(matches!(message(&refused)?, ServerMessage::Error(_)));
    bench.hub.settle(match_id, None);
    assert!(first.ended().is_some());
    assert_eq!(bench.hub.active_match_count(), 0);
    Ok(())
}

#[test]
fn a_battle_the_engine_refuses_is_cancelled_without_a_winner() -> TestResult {
    let mut bench = Bench::new()?;
    let now = Moment::now();
    let (mut host, mut guest, _, private) = bench.private_match(now)?;
    let (mut first, mut second, ranked) = bench.ranked_match(now)?;
    assert!(ranked.ranked && !private.ranked);
    let impossible = BattleOrder {
        actor: 0,
        target: 4,
        kind: ActionKind::Skill(crate::tables::UNSUPPORTED),
    };
    for (started, players) in [
        (private, [&mut host, &mut guest]),
        (ranked, [&mut first, &mut second]),
    ] {
        let shared = bench.hub.lobby()?.matches[&started.match_id].clone();
        bench
            .hub
            .lock(&shared)?
            .battle
            .force_orders(0, OrderList::new(&[impossible])?);
        bench.strike(players[1], started.match_id, 0, 1, now)?;
        for peer in players {
            let end = peer.ended().ok_or("end")?;
            assert_eq!((end.winner, end.ratings), (None, None));
            assert_eq!(end.reason, MatchEndReason::Cancelled);
        }
    }
    assert!(bench.stored.try_recv().is_err());
    assert_eq!(bench.hub.active_match_count(), 0);
    assert_eq!(bench.hub.metrics().battle_failures.value(), 2);
    Ok(())
}

#[test]
fn a_spectator_sees_the_turns_in_order_while_others_come_and_go() -> TestResult {
    const TURNS: u16 = 120;
    let bench = Bench::new()?;
    let now = Moment::now();
    let (host, guest, code, started) = bench.private_match(now)?;
    let watch = ClientMessage::RoomJoin(RoomJoin { code, team: None });
    let mut witness = bench.enter(5)?;
    bench.hub.handle(&witness.session, &watch, now);
    witness.started()?;
    let visitor = bench.enter(6)?;
    let match_id = started.match_id;
    std::thread::scope(|scope| {
        for (peer, side) in [(&host, 0), (&guest, 1)] {
            let bench = &bench;
            scope.spawn(move || {
                for turn in 0..TURNS {
                    while bench.turn_of(match_id) < turn {
                        std::thread::yield_now();
                    }
                    bench.strike(peer, match_id, turn, side, now).ok();
                }
            });
        }
        scope.spawn(|| {
            for _ in 0..TURNS {
                bench.hub.handle(&visitor.session, &watch, now);
                bench
                    .hub
                    .handle(&visitor.session, &ClientMessage::RoomLeave, now);
            }
        });
    });
    let mut expected = 0;
    while let Ok(frame) = witness.frames.try_recv() {
        if let ServerMessage::TurnResolved(resolved) = message(&frame)? {
            assert_eq!(resolved.turn, expected);
            expected += 1;
        }
    }
    assert_eq!(expected, TURNS);
    Ok(())
}

impl Bench {
    fn turn_of(&self, match_id: u64) -> u16 {
        let found = self.hub.lobby().ok();
        let shared = found.and_then(|lobby| lobby.matches.get(&match_id).cloned());
        let active = shared
            .as_ref()
            .and_then(|shared| self.hub.lock(shared).ok());
        active.map_or(u16::MAX, |active| active.battle.turn())
    }
}

#[test]
fn a_match_and_a_room_hold_one_deadline_however_busy_they_are() -> TestResult {
    let bench = Bench::new()?;
    let now = Moment::now();
    let (host, guest, _, started) = bench.private_match(now)?;
    let visitor = bench.enter(6)?;
    let create = ClientMessage::RoomCreate(RoomCreate {
        league: League::Untested,
        allow_spectators: true,
        team: team()?,
    });
    for turn in 0..100 {
        bench.strike(&host, started.match_id, turn, 0, now)?;
        bench.strike(&guest, started.match_id, turn, 1, now)?;
        bench.hub.handle(&visitor.session, &create, now);
        bench
            .hub
            .handle(&visitor.session, &ClientMessage::RoomLeave, now);
    }
    assert_eq!(bench.turn_of(started.match_id), 100);
    let last = now.after(RESUME * 60).instant;
    let mut lobby = bench.hub.lobby()?;
    let left = Subject::Match(started.match_id);
    assert_eq!(lobby.deadlines.take_due(last), Some(left));
    assert_eq!(lobby.deadlines.next(), None);
    drop(lobby);
    Ok(())
}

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
fn a_stop_refuses_every_entry_and_leaves_the_matches_to_their_players() -> TestResult {
    let bench = Bench::new()?;
    let now = Moment::now();
    let (mut host, mut guest, code, started) = bench.private_match(now)?;
    let match_id = started.match_id;
    let (mut visitor, mut waiting) = (bench.enter(3)?, bench.enter(4)?);
    let team = team()?;
    let create = ClientMessage::RoomCreate(RoomCreate {
        league: League::Untested,
        allow_spectators: true,
        team,
    });
    bench.hub.handle(&waiting.session, &create, now);
    let closed = waiting.room_created()?;
    bench.hub.drain(now.after(TURN));
    assert!(bench.hub.is_draining());
    let join = |code, team| ClientMessage::RoomJoin(RoomJoin { code, team });
    let entries = [
        ClientMessage::QueueJoin(QueueJoin {
            league: League::Untested,
            team,
        }),
        create,
        join(code, None),
        join(code, Some(team)),
        join(closed, None),
        join(closed, Some(team)),
        ClientMessage::Rematch { match_id },
    ];
    let refused = Some((ProtocolErrorCode::Draining, ErrorDetail::Other(0)));
    for entry in &entries {
        bench.hub.handle(&visitor.session, entry, now);
        assert_eq!(visitor.refusal(), refused, "{entry:?}");
    }
    bench.strike(&host, match_id, 0, 0, now)?;
    bench.strike(&guest, match_id, 0, 1, now)?;
    assert_eq!(bench.turn_of(match_id), 1);
    bench.hub.cancel_matches(now);
    for player in [&mut host, &mut guest] {
        let end = player.ended().ok_or("end")?;
        assert_eq!((end.winner, end.turns), (None, 1));
        assert_eq!(end.reason, MatchEndReason::Cancelled);
    }
    let rematch = ClientMessage::Rematch { match_id };
    bench.hub.handle(&host.session, &rematch, now);
    assert_eq!(host.refusal(), refused);
    assert_eq!(bench.hub.lobby()?.kept_rooms(), 0);
    Ok(())
}
