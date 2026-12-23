#![no_main]

mod duel;
#[path = "../../tests/common/tables.rs"]
mod tables;

use std::sync::Once;

use libfuzzer_sys::fuzz_target;
use playdqmj1_server::proto::{DigestKey, League};
use playdqmj1_server::pvp::{Battle, MatchSecrets};
use playdqmj1_server::rules::{LoadedRules, Roster};
use playdqmj1_server::sim::BattleLog;

const MATCH_ID: u64 = 1;
const SECRETS: MatchSecrets = MatchSecrets::new([7; 32], DigestKey([8; 32]));
const ATTACKS_OF_BOTH_SIDES: [u8; 14] = [33, 32, 0, 32, 0, 32, 0, 33, 0, 0, 0, 0, 0, 0];

static CHECKED: Once = Once::new();

fn check_that_turns_are_played() {
    CHECKED.call_once(|| {
        let rules =
            LoadedRules::from_files(tables::synthetic()).unwrap_or_else(|err| panic!("{err}"));
        assert_eq!(play_in_both_leagues(&rules, &ATTACKS_OF_BOTH_SIDES), 2);
    });
}

fn play(rules: &LoadedRules, rosters: [&Roster; 2], data: &[u8]) -> u16 {
    let Ok(battle_rules) = rules.battle() else {
        return 0;
    };
    let mut battle = Battle::start(MATCH_ID, SECRETS, rosters)
        .unwrap_or_else(|err| panic!("admitted rosters must start: {err}"));
    let mut bytes = data.iter().copied();
    while bytes.len() > 0 && battle.outcome().is_none() {
        let turn = battle.turn();
        for side in 0..2 {
            let board = battle
                .board(Some(side))
                .unwrap_or_else(|err| panic!("{err}"));
            let standing = board.allies().iter().filter(|ally| ally.hp > 0);
            let standing: Vec<u8> = standing.map(|ally| ally.slot).collect();
            assert!(!standing.is_empty(), "a side without a fighter has lost");
            let Some(orders) = duel::orders(&mut bytes, &standing) else {
                continue;
            };
            let given = battle.has_orders(side);
            let accepted = battle.submit(side, turn, orders, &battle_rules).is_ok();
            assert!(
                !(given && accepted),
                "orders of a side are given once a turn"
            );
            assert_eq!(battle.has_orders(side), given || accepted);
        }
        let mut log = BattleLog::new();
        let resolved = battle
            .resolve(&battle_rules, &mut log)
            .unwrap_or_else(|err| panic!("accepted orders must resolve: {err}"));
        if resolved.is_some() {
            assert_eq!(battle.turn(), turn + 1);
        }
        for viewer in [None, Some(0), Some(1)] {
            assert!(battle.board(viewer).is_ok());
        }
    }
    battle.turn()
}

fn play_in_both_leagues(rules: &LoadedRules, orders: &[u8]) -> u16 {
    let mut turns = 0;
    for (league, herbs) in [(League::Vanilla, 0), (League::Untested, 2)] {
        let teams = [duel::team(40, 0), duel::team(60, herbs)];
        let sides = teams.map(|team| rules.admit(league, &team));
        if let [Ok(first), Ok(second)] = &sides {
            turns += play(rules, [first, second], orders);
        }
    }
    turns
}

fuzz_target!(|data: &[u8]| {
    check_that_turns_are_played();
    let Some((&changes, data)) = data.split_first() else {
        return;
    };
    let mut files = tables::synthetic();
    let altered = data.len().min(usize::from(changes % 16) * 4);
    let (edits, orders) = data.split_at(altered);
    for edit in edits.as_chunks::<4>().0 {
        let file = &mut files[usize::from(edit[0]) % files.len()];
        let offset = usize::from(u16::from_le_bytes([edit[1], edit[2]])) % file.len();
        file[offset] = edit[3];
    }
    let Ok(rules) = LoadedRules::from_files(files) else {
        return;
    };
    play_in_both_leagues(&rules, orders);
});
