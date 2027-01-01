mod common;

use common::{Folder, STURDY, TestResult, member, rules, tables, team};
use playdqmj1_core::proto::{League, Team, TeamFault};
use playdqmj1_core::sim::{Inventory, RULES_VERSION};
use playdqmj1_server::rules::TABLE_FILES;
use playdqmj1_server::{LoadedRules, ServerError};
use sha2::{Digest, Sha256};

fn refusal(folder: &Folder) -> String {
    match LoadedRules::from_dir(folder.path()) {
        Ok(_) => String::from("accepted"),
        Err(err) => err.to_string(),
    }
}

#[test]
fn a_missing_or_broken_table_is_named_with_its_cause() -> TestResult {
    let folder = Folder::new()?;
    let files = tables::synthetic();
    for (name, bytes) in TABLE_FILES.iter().zip(&files) {
        std::fs::write(folder.path().join(name), bytes)?;
    }
    assert_eq!(
        LoadedRules::from_dir(folder.path())?.digest(),
        rules()?.digest()
    );
    for (name, bytes) in TABLE_FILES.iter().zip(&files) {
        let path = folder.path().join(name);
        std::fs::remove_file(&path)?;
        let missing = refusal(&folder);
        assert!(
            missing.starts_with(&format!("battle table {name}: ")),
            "{missing}"
        );
        std::fs::write(&path, &bytes[..bytes.len() - 1])?;
        let truncated = refusal(&folder);
        assert!(
            truncated.starts_with(&format!("battle table {name}: ")),
            "{truncated}"
        );
        std::fs::write(&path, bytes)?;
    }
    assert_eq!(refusal(&folder), "accepted");
    Ok(())
}

#[test]
fn a_table_beyond_four_mebibytes_is_not_read() -> TestResult {
    const LIMIT: usize = 4 * 1024 * 1024;
    let folder = Folder::new()?;
    folder.write_tables()?;
    let path = folder.path().join(TABLE_FILES[0]);
    let too_large = format!("battle table {}: larger than {LIMIT} bytes", TABLE_FILES[0]);
    for (size, is_read) in [(LIMIT, true), (LIMIT + 1, false)] {
        std::fs::write(&path, vec![0; size])?;
        assert_eq!(refusal(&folder) != too_large, is_read, "{size}");
    }
    Ok(())
}

#[test]
fn the_digest_is_that_of_the_version_of_the_rules_and_of_the_tables() -> TestResult {
    let mut hasher = Sha256::new();
    hasher.update(format!("playdqmj1-rules-v{RULES_VERSION}"));
    for table in tables::synthetic() {
        hasher.update((table.len() as u64).to_le_bytes());
        hasher.update(table);
    }
    let expected: [u8; 32] = hasher.finalize().into();
    assert_eq!(rules()?.digest(), expected);
    Ok(())
}

#[test]
fn a_change_in_any_table_changes_the_digest() -> TestResult {
    let known = rules()?.digest();
    for (table, name) in TABLE_FILES.iter().enumerate() {
        let accepted = (0..tables::synthetic()[table].len())
            .rev()
            .find_map(|offset| {
                let mut files = tables::synthetic();
                files[table][offset] ^= 1;
                LoadedRules::from_files(files).ok()
            });
        let changed = accepted.ok_or(format!("no accepted change of {name}"))?;
        assert_ne!(changed.digest(), known, "{name}");
    }
    Ok(())
}

#[test]
fn tables_outside_the_rules_of_the_game_are_refused() {
    let [damage, skills, .., species, _, _, skill_sets, _] = [0, 1, 2, 3, 4, 5, 6, 7, 8];
    let alter = |table: usize, offset: usize, value: u8| {
        let mut files = tables::synthetic();
        files[table][offset] = value;
        LoadedRules::from_files(files).map_err(|err| err.to_string())
    };
    let wild_curve = alter(species, 8 + 136 + 0x28, 32);
    let known =
        "battle table EnmyKindTbl.bin: EnmyKindTbl row 1 holds a value outside the game rules";
    assert_eq!(wild_curve.map(|_| ()), Err(known.to_owned()));
    let wild_effect = alter(skill_sets, 8 + 240 + 0xA4, 250);
    let known = "battle table SkillTbl.bin: SkillTbl row 1 holds a value outside the game rules";
    assert_eq!(wild_effect.map(|_| ()), Err(known.to_owned()));
    for (table, name) in [
        (13, "AI_TargetSelectAllyTbl"),
        (14, "AI_TargetSelectEnemyTbl"),
    ] {
        let unknown_routine = alter(table, 0, 149).map(|_| ());
        let known = format!(
            "battle table {name}.bin: row 0 of battle catalog {name} is missing or unknown"
        );
        assert_eq!(unknown_routine, Err(known));
    }
    assert!(alter(9, 7, 1).is_ok());
    let without_group = alter(9, 7, 2).map(|_| ());
    let known =
        "battle table AI_ActionTBL.bin: row 7 of battle catalog AI_ActionTBL is missing or unknown";
    assert_eq!(without_group, Err(known.to_owned()));
    let without_rule = alter(damage, 233 * 8, 250).map(|_| ());
    let known = "battle table DamageTbl.bin: ";
    assert!(without_rule.is_err_and(|cause| cause.starts_with(known)));
    for (table, row, name) in [(damage, 8, "DamageTbl"), (skills, 40, "TokugiDataTbl")] {
        let mut files = tables::synthetic();
        files[table].truncate(255 * row);
        let short = LoadedRules::from_files(files).map_err(|err| err.to_string());
        let known = format!(
            "battle table {name}.bin: row 255 of battle catalog {name} is missing or unknown"
        );
        assert_eq!(short.map(|_| ()), Err(known));
    }
}

#[test]
fn both_leagues_derive_fighters_and_only_one_judges_them() -> TestResult {
    let rules = rules()?;
    let legal = team(STURDY)?;
    let mut strong = member(STURDY);
    strong.stats.attack = 999;
    let strong = Team::new(&[strong], Inventory::default())?;
    let roster = rules.admit(League::Vanilla, &legal)?;
    assert_eq!(roster, rules.admit(League::Untested, &legal)?);
    let fighter = roster.spec().fighters[0];
    assert_eq!(fighter.skills.as_slice(), [tables::FIREBALL]);
    let refused = rules.admit(League::Vanilla, &strong);
    assert!(matches!(refused, Err(ServerError::Team(TeamFault::Stats))));
    let admitted = rules.admit(League::Untested, &strong)?;
    assert_eq!(admitted.spec().fighters[0].attack, 999);
    Ok(())
}
