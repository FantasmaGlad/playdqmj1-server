use playdqmj1_core::sim::LogEvent;

use super::*;
use crate::pvp::match_state::MAX_SILENCES;

const DEFENDED: ShownEvent = ShownEvent::Told(LogEvent::ActionStarted {
    actor: 4,
    target: 4,
    kind: ActionKind::Defend,
});

struct Story {
    turns: Vec<Vec<ShownEvent>>,
    end: Option<MatchEnded>,
}

impl Peer {
    fn story(&mut self) -> TestResult<Story> {
        let mut story = Story {
            turns: Vec::new(),
            end: None,
        };
        while let Ok(frame) = self.frames.try_recv() {
            match message(&frame)? {
                ServerMessage::TurnResolved(turn) => {
                    assert_eq!(usize::from(turn.turn), story.turns.len());
                    story.turns.push(turn.events.iter().collect());
                }
                ServerMessage::MatchEnded(end) => story.end = Some(end),
                _ => {}
            }
        }
        Ok(story)
    }
}

fn deadline(start: Moment, turns_over: u16) -> Moment {
    start.after(TURN * u32::from(turns_over))
}

fn assert_lost_by_silence(end: Option<MatchEnded>, winner: BattleWinner, turns: u16) {
    let end = end.map(|end| (end.winner, end.reason, end.turns));
    assert_eq!(end, Some((Some(winner), MatchEndReason::Timeout, turns)));
}

#[test]
fn a_silent_player_defends_twice_and_loses_at_the_third_deadline() -> TestResult {
    let bench = Bench::new()?;
    let start = Moment::now();
    let (mut host, mut guest, _, started) = bench.private_match(start)?;
    for turn in 0..MAX_SILENCES.into() {
        assert_eq!(bench.turn_of(started.match_id), turn);
        bench.strike(&host, started.match_id, turn, 0, start)?;
        let almost = TURN.saturating_sub(Duration::from_millis(1));
        bench.hub.expire(deadline(start, turn).after(almost));
        assert_eq!(bench.turn_of(started.match_id), turn);
        bench.hub.expire(deadline(start, turn + 1));
    }
    assert_eq!(bench.hub.active_match_count(), 0);
    for peer in [&mut host, &mut guest] {
        let story = peer.story()?;
        assert_eq!(story.turns.len(), 2);
        assert!(story.turns.iter().all(|turn| turn.contains(&DEFENDED)));
        assert_lost_by_silence(story.end, BattleWinner::Side(0), 2);
    }
    Ok(())
}

#[test]
fn an_order_starts_the_count_of_silences_again() -> TestResult {
    let bench = Bench::new()?;
    let start = Moment::now();
    let (mut host, guest, _, started) = bench.private_match(start)?;
    let match_id = started.match_id;
    for turn in 0..6 {
        assert_eq!(bench.turn_of(match_id), turn);
        if turn == 2 {
            bench.strike(&guest, match_id, turn, 1, start)?;
        } else {
            bench.strike(&host, match_id, turn, 0, start)?;
        }
        bench.hub.expire(deadline(start, turn + 1));
    }
    let story = host.story()?;
    let defended = story.turns.iter().map(|turn| turn.contains(&DEFENDED));
    let defended: Vec<bool> = defended.collect();
    assert_eq!(defended, [true, true, false, true, true]);
    assert_lost_by_silence(story.end, BattleWinner::Side(0), 5);
    Ok(())
}

#[test]
fn a_refused_order_is_a_silence() -> TestResult {
    let bench = Bench::new()?;
    let start = Moment::now();
    let (mut host, guest, _, started) = bench.private_match(start)?;
    for turn in 0..3 {
        bench.strike(&host, started.match_id, turn, 0, start)?;
        bench.strike(&guest, started.match_id, turn, 0, start)?;
        bench.hub.expire(deadline(start, turn + 1));
    }
    assert_lost_by_silence(host.story()?.end, BattleWinner::Side(0), 2);
    Ok(())
}

#[test]
fn two_silent_players_draw_only_at_the_same_deadline() -> TestResult {
    for (orders_of_host, winner) in [(0, BattleWinner::Draw), (1, BattleWinner::Side(0))] {
        let bench = Bench::new()?;
        let start = Moment::now();
        let (mut host, _guest, _, started) = bench.private_match(start)?;
        for turn in 0..orders_of_host {
            bench.strike(&host, started.match_id, turn, 0, start)?;
        }
        for over in 1..=3 {
            bench.hub.expire(deadline(start, over));
        }
        assert_lost_by_silence(host.story()?.end, winner, 2);
        assert_eq!(bench.hub.active_match_count(), 0);
    }
    Ok(())
}

#[test]
fn a_fallen_fighter_receives_no_order() -> TestResult {
    let bench = Bench::new()?;
    let start = Moment::now();
    let (mut host, mut guest) = (bench.enter(1)?, bench.enter(2)?);
    let teams = [
        team_of(&[[999, 30, 999, 999, 999, 50]])?,
        team_of(&[[1, 30, 1, 1, 1, 50], STURDY])?,
    ];
    let (_, started) = bench.meet_with(&mut host, &mut guest, teams, start)?;
    let match_id = started.match_id;
    let shared = bench.hub.lobby()?.matches[&match_id].clone();
    let standing = |slot| -> TestResult<bool> {
        let active = bench.hub.lock(&shared)?;
        let view = active.battle.state().foe_view(slot).ok_or("empty slot")?;
        Ok(view.alive)
    };
    let mut turn = 0;
    while standing(4)? {
        assert!(turn < 50, "the strikes never land");
        bench.strike(&host, match_id, turn, 0, start)?;
        bench.give(&guest, match_id, turn, &[4, 5].map(defend), start)?;
        turn += 1;
    }
    let strike = BattleOrder {
        actor: 0,
        target: 5,
        kind: ActionKind::Attack,
    };
    bench.give(&host, match_id, turn, &[strike], start)?;
    bench.hub.expire(start.after(TURN));
    assert_eq!(bench.turn_of(match_id), turn + 1);
    let story = host.story()?;
    let last = story.turns.last().ok_or("no turn")?;
    let actors = last.iter().filter_map(|event| match event {
        ShownEvent::Told(LogEvent::ActionStarted { actor, .. }) => Some(*actor),
        _ => None,
    });
    let mut actors: Vec<u8> = actors.collect();
    actors.sort_unstable();
    assert_eq!(actors, [0, 5]);
    assert_eq!(bench.hub.metrics().battle_failures.value(), 0);
    Ok(())
}

#[test]
fn an_absent_player_is_silent_until_it_returns() -> TestResult {
    let bench = Bench::returning_within(TURN * 10)?;
    let start = Moment::now();
    let (mut host, guest, _, started) = bench.private_match(start)?;
    let match_id = started.match_id;
    bench.hub.disconnect(&guest.session, start);
    for over in 1..=2 {
        bench.hub.expire(deadline(start, over));
        bench.strike(&host, match_id, over, 0, deadline(start, over))?;
    }
    assert_eq!(bench.turn_of(match_id), 2);
    let back = bench.enter(2)?;
    let resume = ClientMessage::Resume { match_id };
    bench.hub.handle(&back.session, &resume, deadline(start, 2));
    bench.strike(&back, match_id, 2, 1, deadline(start, 2))?;
    assert_eq!(bench.turn_of(match_id), 3);
    bench.hub.disconnect(&back.session, deadline(start, 2));
    for over in 3..=5 {
        assert_eq!(bench.hub.active_match_count(), 1);
        bench.strike(&host, match_id, over, 0, deadline(start, over - 1))?;
        bench.hub.expire(deadline(start, over));
    }
    assert_lost_by_silence(host.story()?.end, BattleWinner::Side(0), 5);
    Ok(())
}

#[test]
fn a_return_at_the_last_moment_keeps_the_seat() -> TestResult {
    let bench = Bench::new()?;
    let start = Moment::now();
    let (host, guest, _, started) = bench.private_match(start)?;
    let match_id = started.match_id;
    bench.strike(&host, match_id, 0, 0, start)?;
    bench.hub.disconnect(&host.session, start);
    let resolved = start.after(Duration::from_secs(40));
    bench.strike(&guest, match_id, 0, 1, resolved)?;
    let last = start.after(RESUME.saturating_sub(Duration::from_millis(1)));
    bench.hub.expire(last);
    let mut back = bench.enter(1)?;
    let resume = ClientMessage::Resume { match_id };
    bench.hub.handle(&back.session, &resume, last);
    assert_eq!(back.started()?.turn, 1);
    bench.hub.expire(start.after(RESUME));
    assert_eq!(bench.hub.active_match_count(), 1);
    bench.strike(&back, match_id, 1, 0, last)?;
    bench.hub.expire(resolved.after(TURN));
    assert_eq!(bench.turn_of(match_id), 2);
    Ok(())
}

#[test]
fn the_first_absence_to_expire_loses_whatever_its_orders() -> TestResult {
    let bench = Bench::returning_within(Duration::from_secs(10))?;
    let start = Moment::now();
    let at = |secs| start.after(Duration::from_secs(secs));
    let (host, guest, code, started) = bench.private_match(start)?;
    let mut witness = bench.enter(5)?;
    let watch = ClientMessage::RoomJoin(RoomJoin { code, team: None });
    bench.hub.handle(&witness.session, &watch, start);
    bench.strike(&host, started.match_id, 0, 0, start)?;
    bench.hub.disconnect(&host.session, at(1));
    bench.hub.disconnect(&guest.session, at(3));
    for (secs, running) in [(10, 1), (11, 0)] {
        bench.hub.expire(at(secs));
        assert_eq!(bench.hub.active_match_count(), running, "{secs}");
    }
    let end = witness.ended().ok_or("end")?;
    assert_eq!(end.winner, Some(BattleWinner::Side(1)));
    assert_eq!(end.reason, MatchEndReason::Disconnect);
    Ok(())
}

#[test]
fn two_players_absent_since_the_same_moment_draw() -> TestResult {
    let bench = Bench::returning_within(Duration::from_secs(10))?;
    let start = Moment::now();
    let (host, guest, code, _) = bench.private_match(start)?;
    let mut witness = bench.enter(5)?;
    let watch = ClientMessage::RoomJoin(RoomJoin { code, team: None });
    bench.hub.handle(&witness.session, &watch, start);
    for peer in [&host, &guest] {
        bench.hub.disconnect(&peer.session, start);
    }
    bench.hub.expire(start.after(Duration::from_secs(10)));
    assert_lost_by_silence(witness.story()?.end, BattleWinner::Draw, 0);
    Ok(())
}
