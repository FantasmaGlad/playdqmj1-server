#![no_main]

mod duel;

use std::sync::Once;

use libfuzzer_sys::fuzz_target;
use playdqmj1_server::proto::League;
use playdqmj1_server::rules::LoadedRules;

static CHECKED: Once = Once::new();

fn check_that_turns_are_played() {
    CHECKED.call_once(|| {
        let rules = LoadedRules::synthetic();
        assert!(rules.is_ok_and(|rules| duel::resolves_a_turn(&rules)));
    });
}

fn records(data: &[u8], count: usize, stride: usize) -> Vec<u8> {
    data.iter().copied().cycle().take(count * stride).collect()
}

fn catalog(magic: &[u8; 4], data: &[u8], count: u8, stride: usize) -> Vec<u8> {
    let mut table = magic.to_vec();
    table.extend(u32::from(count).to_le_bytes());
    table.extend(records(data, usize::from(count), stride));
    table
}

fuzz_target!(|data: &[u8]| {
    check_that_turns_are_played();
    let Some((&[presence, skills, items, species], bytes)) = data.split_first_chunk() else {
        return;
    };
    let _ = LoadedRules::from_raw(
        bytes.to_vec(),
        bytes.to_vec(),
        Some(bytes.to_vec()),
        Some(bytes.to_vec()),
        Some(bytes.to_vec()),
    );
    if bytes.is_empty() {
        return;
    }
    let skills = usize::from(skills) + 1;
    let rules = LoadedRules::from_raw(
        records(bytes, skills, 8),
        records(bytes, skills, 40),
        (presence & 1 != 0).then(|| records(bytes, usize::from(items) + 1, 8)),
        (presence & 2 != 0).then(|| catalog(b"ITEM", bytes, items, 92)),
        (presence & 4 != 0).then(|| catalog(b"EKT\0", bytes, species, 136)),
    );
    let Ok(rules) = rules else {
        panic!("well-formed tables must load");
    };
    if let Some(team) = duel::team() {
        let _ = rules.validate_team(League::Vanilla, &team);
        assert!(rules.validate_team(League::Untested, &team).is_ok());
    }
    duel::play(&rules, bytes);
});
