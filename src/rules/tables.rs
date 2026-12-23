use std::fmt;
use std::fs::File;
use std::io::{self, Read};
use std::path::Path;

use playdqmj1_core::formats::FormatError;
use playdqmj1_core::formats::tables::growth::{AbilityCurveTable, DamageItemTable, DamageTable};
use playdqmj1_core::formats::tables::item::ItemTable;
use playdqmj1_core::formats::tables::monster::{BattleEnemyTable, MonsterSpeciesTable};
use playdqmj1_core::formats::tables::skill::{SkillBonusTable, SkillSetTable, TokugiTable};
use playdqmj1_core::sim::{BattleRules, RosterError, RosterRules, RosterTables, SimError};

const MAX_FILE_BYTES: u64 = 4 * 1024 * 1024;

const DAMAGE: &str = "DamageTbl.bin";
const TOKUGI: &str = "TokugiDataTbl.bin";
const DAMAGE_ITEMS: &str = "DamageItemTbl.bin";
const ITEMS: &str = "ItemTbl.bin";
const SPECIES: &str = "EnmyKindTbl.bin";
const ENEMIES: &str = "BtlEnmyPrm.bin";
const GROWTH: &str = "AbilityTbl.bin";
const SKILL_SETS: &str = "SkillTbl.bin";
const BONUSES: &str = "SkillBonusTbl.bin";

pub const TABLE_FILES: [&str; 9] = [
    DAMAGE,
    TOKUGI,
    DAMAGE_ITEMS,
    ITEMS,
    SPECIES,
    ENEMIES,
    GROWTH,
    SKILL_SETS,
    BONUSES,
];

#[derive(Debug)]
pub struct TableError {
    file: &'static str,
    cause: Cause,
}

#[derive(Debug)]
enum Cause {
    Unreadable(io::Error),
    TooLarge,
    Malformed(FormatError),
    Unplayable(SimError),
    Refused(RosterError),
}

impl fmt::Display for TableError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}: ", self.file)?;
        match &self.cause {
            Cause::Unreadable(err) => write!(f, "{err}"),
            Cause::TooLarge => write!(f, "larger than {MAX_FILE_BYTES} bytes"),
            Cause::Malformed(err) => write!(f, "{err}"),
            Cause::Unplayable(err) => write!(f, "{err}"),
            Cause::Refused(err) => write!(f, "{err}"),
        }
    }
}

impl std::error::Error for TableError {}

#[derive(Debug, Clone)]
pub(super) struct Tables([Vec<u8>; TABLE_FILES.len()]);

impl Tables {
    pub fn new(files: [Vec<u8>; TABLE_FILES.len()]) -> Result<Self, TableError> {
        let tables = Self(files);
        tables.battle_rules()?;
        tables.roster_rules()?;
        Ok(tables)
    }

    pub fn read(dir: &Path) -> Result<Self, TableError> {
        let mut files = <[Vec<u8>; TABLE_FILES.len()]>::default();
        for (bytes, file) in files.iter_mut().zip(TABLE_FILES) {
            *bytes = read_file(&dir.join(file)).map_err(|cause| TableError { file, cause })?;
        }
        Self::new(files)
    }

    pub fn files(&self) -> &[Vec<u8>] {
        &self.0
    }

    pub fn battle_rules(&self) -> Result<BattleRules<'_>, TableError> {
        let damage = self.parse(DAMAGE, DamageTable::parse)?;
        let tokugi = self.parse(TOKUGI, TokugiTable::parse)?;
        let damage_items = self.parse(DAMAGE_ITEMS, DamageItemTable::parse)?;
        let items = self.parse(ITEMS, ItemTable::parse)?;
        let rules = BattleRules::new(damage, tokugi).map_err(|err| TableError {
            file: match err {
                SimError::IncompleteCatalog { name, .. } if TOKUGI.starts_with(name) => TOKUGI,
                _ => DAMAGE,
            },
            cause: Cause::Unplayable(err),
        })?;
        Ok(rules.with_items(damage_items, items))
    }

    pub fn roster_rules(&self) -> Result<RosterRules<'_>, TableError> {
        let tables = RosterTables {
            species: self.parse(SPECIES, MonsterSpeciesTable::parse)?,
            enemies: self.parse(ENEMIES, BattleEnemyTable::parse)?,
            growth: self.parse(GROWTH, AbilityCurveTable::parse)?,
            skill_sets: self.parse(SKILL_SETS, SkillSetTable::parse)?,
            bonuses: self.parse(BONUSES, SkillBonusTable::parse)?,
            items: self.parse(ITEMS, ItemTable::parse)?,
        };
        RosterRules::new(tables).map_err(|err| TableError {
            file: if SKILL_SETS.starts_with(err.table) {
                SKILL_SETS
            } else {
                SPECIES
            },
            cause: Cause::Refused(err),
        })
    }

    fn parse<'a, T>(
        &'a self,
        file: &'static str,
        parse: impl FnOnce(&'a [u8]) -> Result<T, FormatError>,
    ) -> Result<T, TableError> {
        let index = TABLE_FILES.iter().position(|&name| name == file);
        let bytes = index.map_or(&[][..], |index| &self.0[index]);
        parse(bytes).map_err(|err| TableError {
            file,
            cause: Cause::Malformed(err),
        })
    }
}

fn read_file(path: &Path) -> Result<Vec<u8>, Cause> {
    let file = File::open(path).map_err(Cause::Unreadable)?;
    let mut bytes = Vec::new();
    let read = file
        .take(MAX_FILE_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(Cause::Unreadable)?;
    if read as u64 > MAX_FILE_BYTES {
        return Err(Cause::TooLarge);
    }
    Ok(bytes)
}
