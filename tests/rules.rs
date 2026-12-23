mod common;

use common::{Folder, STURDY, TestResult, member, rules, tables, team};
use playdqmj1_core::proto::{League, Team, TeamFault};
use playdqmj1_core::sim::Inventory;
use playdqmj1_server::rules::TABLE_FILES;
use playdqmj1_server::{LoadedRules, ServerError};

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
    let without_rule = alter(damage, 233 * 8, 250).map(|_| ());
    let known = "battle table DamageTbl.bin: ";
    assert!(without_rule.is_err_and(|cause| cause.starts_with(known)));
    for (table, row, name) in [(damage, 8, "DamageTbl"), (skills, 40, "TokugiDataTbl")] {
        let mut files = tables::synthetic();
        files[table].truncate(255 * row);
        let short = LoadedRules::from_files(files).map_err(|err| err.to_string());
        let known = format!("battle table {name}.bin: battle catalog {name} holds only 255 rows");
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
