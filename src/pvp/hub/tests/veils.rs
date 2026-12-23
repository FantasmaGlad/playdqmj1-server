use playdqmj1_core::proto::{DigestKey, MatchStarted, SkillGroup, TurnResolved, seed_commitment};
use playdqmj1_core::sim::{ItemStack, item_slot};

use super::*;
use crate::pvp::MatchSecrets;
use crate::pvp::session::encode;
use crate::tables::{FIREBALL, HERB};

const SEED: [u8; 32] = [0x39; 32];
const KEYS: [DigestKey; 2] = [DigestKey([0x51; 32]), DigestKey([0x52; 32])];
const TURNS: u16 = 24;

#[derive(Clone, Copy)]
struct Hidden {
    max_hp: u16,
    max_mp: u16,
    herbs: u8,
    points: u8,
}

const PLAIN: Hidden = Hidden {
    max_hp: 900,
    max_mp: 200,
    herbs: 30,
    points: 100,
};
const VEILED: Hidden = Hidden {
    max_hp: 947,
    max_mp: 311,
    herbs: 77,
    points: 80,
};

fn hiding(hidden: Hidden) -> TestResult<Team> {
    let stats = [hidden.max_hp, hidden.max_mp, 90, 80, 60, 70];
    let mut members = team_of(&[stats, stats])?.members().to_vec();
    members[0].origin.skill_groups[0] = SkillGroup {
        group: 1,
        points: 100,
    };
    members[1].origin.skill_groups[0] = SkillGroup {
        group: 1,
        points: hidden.points,
    };
    let herbs = ItemStack {
        item_id: HERB,
        count: hidden.herbs,
    };
    Ok(Team::new(&members, Inventory::new(&[herbs])?)?)
}

fn masked(frame: &Bytes) -> TestResult<Bytes> {
    Ok(match message(frame)? {
        ServerMessage::TurnResolved(resolved) => {
            let turn_digest = [0; 8];
            encode(&ServerMessage::TurnResolved(TurnResolved {
                turn_digest,
                ..resolved
            }))?
        }
        ServerMessage::MatchStarted(started) => {
            let seed_commitment = [0; 32];
            encode(&ServerMessage::MatchStarted(MatchStarted {
                seed_commitment,
                ..started
            }))?
        }
        ServerMessage::SeedPublished { .. } => return Err("a seed before the end".into()),
        _ => frame.clone(),
    })
}

impl Peer {
    fn screen(&mut self, seen: &mut Vec<Bytes>) -> TestResult {
        while let Ok(frame) = self.frames.try_recv() {
            seen.push(masked(&frame)?);
        }
        Ok(())
    }
}

fn orders(side: u8, turn: u16) -> [BattleOrder; 3] {
    let first = 4 * side;
    let foe = 4 * (1 - side) + u8::from(turn.is_multiple_of(3));
    let order = |actor, target, kind| BattleOrder {
        actor,
        target,
        kind,
    };
    let second = match turn % 4 {
        0 => order(first + 1, first + 1, ActionKind::PsycheUp),
        1 => order(first + 1, first + 1, ActionKind::Defend),
        _ => order(first + 1, foe, ActionKind::Attack),
    };
    let kind = if turn.is_multiple_of(2) {
        ActionKind::Skill(FIREBALL)
    } else {
        ActionKind::Attack
    };
    let hurt = first + u8::from(turn.is_multiple_of(3));
    [
        order(first, foe, kind),
        second,
        order(item_slot(side), hurt, ActionKind::Item(HERB)),
    ]
}

fn watch_against(hidden: Hidden, key: DigestKey) -> TestResult<[Vec<Bytes>; 3]> {
    let bench = Bench::new()?;
    let now = Moment::now();
    let now = Moment {
        unix_ms: 1_800_000_000_000,
        ..now
    };
    let (mut viewer, mut opponent) = (bench.enter(1)?, bench.enter(2)?);
    let teams = [hiding(PLAIN)?, hiding(hidden)?];
    let (code, started) = bench.meet_with(&mut viewer, &mut opponent, teams, now)?;
    let match_id = started.match_id;
    let shared = bench.hub.lobby()?.matches[&match_id].clone();
    let secrets = MatchSecrets::new(SEED, key);
    bench.hub.lock(&shared)?.battle.force_secrets(secrets);
    let watch = ClientMessage::RoomJoin(RoomJoin { code, team: None });
    let mut witness = bench.enter(3)?;
    bench.hub.handle(&witness.session, &watch, now);
    let mut screens = [Vec::new(), Vec::new(), Vec::new()];
    for turn in 0..TURNS {
        if turn == TURNS / 2 {
            viewer.screen(&mut screens[0])?;
            let returned = bench.enter(1)?;
            bench.hub.disconnect(&viewer.session, now);
            viewer = returned;
            let resume = ClientMessage::Resume { match_id };
            bench.hub.handle(&viewer.session, &resume, now);
            bench
                .hub
                .handle(&witness.session, &ClientMessage::RoomLeave, now);
            bench.hub.handle(&witness.session, &watch, now);
        }
        for (side, peer) in [(1, &opponent), (0, &viewer)] {
            bench.give(peer, match_id, turn, &orders(side, turn), now)?;
        }
        assert_eq!(bench.turn_of(match_id), turn + 1);
    }
    let peers = [&mut viewer, &mut witness, &mut opponent];
    for (peer, screen) in peers.into_iter().zip(&mut screens) {
        peer.screen(screen)?;
    }
    Ok(screens)
}

#[test]
fn a_viewer_receives_the_same_bytes_whatever_its_opponent_hides() -> TestResult {
    let [seen, shown, own] = watch_against(PLAIN, KEYS[0])?;
    let [seen_other, shown_other, own_other] = watch_against(VEILED, KEYS[1])?;
    let outlined = |frames: &[Bytes]| -> TestResult<usize> {
        let mut outlined = 0;
        for frame in frames {
            if let ServerMessage::TurnResolved(resolved) = message(frame)? {
                let hidden = |event| matches!(event, ShownEvent::Outlined(_));
                outlined += resolved
                    .events
                    .iter()
                    .filter(|&event| hidden(event))
                    .count();
            }
        }
        Ok(outlined)
    };
    for frames in [&seen, &shown] {
        assert!(frames.len() > usize::from(TURNS));
        assert!(outlined(frames)? >= usize::from(TURNS));
    }
    assert_eq!(seen, seen_other);
    assert_eq!(shown, shown_other);
    assert_ne!(own, own_other);
    Ok(())
}

#[test]
fn the_digest_follows_its_own_key_and_not_the_seed() -> TestResult {
    let bench = Bench::new()?;
    let now = Moment::now();
    let mut digests = Vec::new();
    for key in KEYS {
        let (mut host, mut guest) = (bench.enter(1)?, bench.enter(2)?);
        let (_, started) = bench.meet(&mut host, &mut guest, now)?;
        let match_id = started.match_id;
        let shared = bench.hub.lobby()?.matches[&match_id].clone();
        let mut active = bench.hub.lock(&shared)?;
        assert_ne!(active.battle.commitment(), seed_commitment(match_id, &SEED));
        active.battle.force_secrets(MatchSecrets::new(SEED, key));
        let described = format!("{active:?}");
        for secret in [SEED, key.0] {
            let secret = format!("{:?}", &secret[..4]).replace(['[', ']'], "");
            assert!(!described.contains(&secret), "{secret} in {described}");
        }
        drop(active);
        bench.give(&host, match_id, 0, &[defend(0)], now)?;
        bench.give(&guest, match_id, 0, &[defend(4)], now)?;
        while let Ok(frame) = host.frames.try_recv() {
            if let ServerMessage::TurnResolved(resolved) = message(&frame)? {
                digests.push(resolved.turn_digest);
            }
        }
        let forfeit = ClientMessage::Forfeit { match_id };
        bench.hub.handle(&guest.session, &forfeit, now);
    }
    assert_eq!(digests.len(), 2);
    assert_ne!(digests[0], digests[1]);
    Ok(())
}
