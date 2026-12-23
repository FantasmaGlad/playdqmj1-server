use std::fmt;
use std::fs::File;
use std::io::{self, Read};
use std::path::Path;

use playdqmj1_core::formats::FormatError;
use playdqmj1_core::formats::tables::ai::AiTables;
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
const AI_ACTIONS: &str = "AI_ActionTBL.bin";
const AI_CORRECTIONS: &str = "AI_CorrectTbl.bin";
const AI_INTEL: &str = "AI_IntelTBL.bin";
const AI_PATTERNS: &str = "AI_PatternTbl.bin";
const AI_ALLY_TARGETS: &str = "AI_TargetSelectAllyTbl.bin";
const AI_ENEMY_TARGETS: &str = "AI_TargetSelectEnemyTbl.bin";
const AI_ITEM_TARGETS: &str = "AI_TargetSelectItemTbl.bin";

pub const TABLE_FILES: [&str; 16] = [
    DAMAGE,
    TOKUGI,
    DAMAGE_ITEMS,
    ITEMS,
    SPECIES,
    ENEMIES,
    GROWTH,
    SKILL_SETS,
    BONUSES,
    AI_ACTIONS,
    AI_CORRECTIONS,
    AI_INTEL,
    AI_PATTERNS,
    AI_ALLY_TARGETS,
    AI_ENEMY_TARGETS,
    AI_ITEM_TARGETS,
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
        let minds = self.minds()?;
        let rules = BattleRules::new(damage, tokugi, &minds).map_err(|err| TableError {
            file: match err {
                SimError::IncompleteCatalog { name, .. } => file_of(name).unwrap_or(DAMAGE),
                _ => DAMAGE,
            },
            cause: Cause::Unplayable(err),
        })?;
        Ok(rules.with_items(damage_items, items))
    }

    fn minds(&self) -> Result<AiTables<'_>, TableError> {
        let tables = AiTables::parse(
            self.bytes(AI_ACTIONS),
            self.bytes(AI_CORRECTIONS),
            self.bytes(AI_INTEL),
            self.bytes(AI_PATTERNS),
            self.bytes(AI_ALLY_TARGETS),
            self.bytes(AI_ENEMY_TARGETS),
            self.bytes(AI_ITEM_TARGETS),
        );
        tables.map_err(|err| TableError {
            file: match err {
                FormatError::InvalidLength { table, .. }
                | FormatError::InvalidAlignment { table, .. } => file_of(table),
                _ => None,
            }
            .unwrap_or(AI_ACTIONS),
            cause: Cause::Malformed(err),
        })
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
            file: file_of(err.table).unwrap_or(SPECIES),
            cause: Cause::Refused(err),
        })
    }

    fn bytes(&self, file: &str) -> &[u8] {
        let index = TABLE_FILES.iter().position(|&name| name == file);
        index.map_or(&[], |index| &self.0[index])
    }

    fn parse<'a, T>(
        &'a self,
        file: &'static str,
        parse: impl FnOnce(&'a [u8]) -> Result<T, FormatError>,
    ) -> Result<T, TableError> {
        parse(self.bytes(file)).map_err(|err| TableError {
            file,
            cause: Cause::Malformed(err),
        })
    }
}

fn file_of(table: &str) -> Option<&'static str> {
    TABLE_FILES
        .into_iter()
        .find(|file| file.strip_suffix(".bin") == Some(table))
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
