use std::fs::File;
use std::io::{ErrorKind, Read};
use std::path::Path;

use playdqmj1_core::formats::tables::growth::{DamageItemTable, DamageTable};
use playdqmj1_core::formats::tables::item::ItemTable;
use playdqmj1_core::formats::tables::monster::MonsterSpeciesTable;
use playdqmj1_core::formats::tables::skill::TokugiTable;
use playdqmj1_core::proto::{BattleTeamSnapshot, League};
use playdqmj1_core::sim::{ActionKind, BattleRules};
use sha2::{Digest, Sha256};

use crate::error::ServerError;

const MAX_TABLE_FILE_BYTES: u64 = 4 * 1024 * 1024;
const EKT_RECORD_LEN: usize = 136;

#[derive(Debug, Clone)]
pub struct LoadedRules {
    damage: Vec<u8>,
    tokugi: Vec<u8>,
    damage_item: Option<Vec<u8>>,
    items: Option<Vec<u8>>,
    species: Option<Vec<u8>>,
    skill_count: usize,
    item_count: usize,
    digest: [u8; 32],
}

impl LoadedRules {
    pub fn from_dir(dir: &Path) -> Result<Self, ServerError> {
        let damage = read_bounded(&dir.join("DamageTbl.bin"))?;
        let tokugi = read_bounded(&dir.join("TokugiDataTbl.bin"))?;
        let species = read_bounded(&dir.join("EnmyKindTbl.bin"))?;
        let damage_item = read_optional_bounded(&dir.join("DamageItemTbl.bin"))?;
        let items = read_optional_bounded(&dir.join("ItemTbl.bin"))?;
        Self::from_raw(damage, tokugi, damage_item, items, Some(species))
    }

    pub fn from_raw(
        damage: Vec<u8>,
        tokugi: Vec<u8>,
        damage_item: Option<Vec<u8>>,
        items: Option<Vec<u8>>,
        species: Option<Vec<u8>>,
    ) -> Result<Self, ServerError> {
        let dmg_tbl = DamageTable::parse(&damage)?;
        let tok_tbl = TokugiTable::parse(&tokugi)?;
        let skill_count = dmg_tbl.len().min(tok_tbl.len());
        let item_count = match (&damage_item, &items) {
            (Some(ditem_raw), Some(items_raw)) => {
                let d = DamageItemTable::parse(ditem_raw)?;
                let i = ItemTable::parse(items_raw)?;
                d.len().min(i.len())
            }
            (Some(ditem_raw), None) => {
                let _ = DamageItemTable::parse(ditem_raw)?;
                0
            }
            (None, Some(items_raw)) => {
                let _ = ItemTable::parse(items_raw)?;
                0
            }
            (None, None) => 0,
        };
        if let Some(ref raw) = species {
            let _ = MonsterSpeciesTable::parse(raw)?;
        }
        let digest = compute_digest(
            &damage,
            &tokugi,
            damage_item.as_deref(),
            items.as_deref(),
            species.as_deref(),
        );
        Ok(Self {
            damage,
            tokugi,
            damage_item,
            items,
            species,
            skill_count,
            item_count,
            digest,
        })
    }

    pub fn synthetic() -> Result<Self, ServerError> {
        let (dmg, tok) = build_synthetic_combat_tables();
        let species = build_synthetic_species_table(16, [500, 300, 400, 400, 400, 400]);
        Self::from_raw(dmg, tok, None, None, Some(species))
    }

    pub const fn rules_digest(&self) -> [u8; 32] {
        self.digest
    }

    pub fn battle_rules(&self) -> Result<BattleRules<'_>, ServerError> {
        let dmg = DamageTable::parse(&self.damage)?;
        let tok = TokugiTable::parse(&self.tokugi)?;
        let mut rules = BattleRules::new(dmg, tok);
        if let (Some(ditem_raw), Some(items_raw)) = (&self.damage_item, &self.items) {
            let ditem = DamageItemTable::parse(ditem_raw)?;
            let items = ItemTable::parse(items_raw)?;
            rules = rules.with_items(ditem, items);
        }
        Ok(rules)
    }

    pub fn validate_action_kind(&self, kind: ActionKind) -> Result<(), ServerError> {
        match kind {
            ActionKind::Attack | ActionKind::Defend | ActionKind::PsycheUp => Ok(()),
            ActionKind::Skill(id) => {
                if usize::from(id) < self.skill_count {
                    Ok(())
                } else {
                    Err(ServerError::InvalidAction(7))
                }
            }
            ActionKind::Item(id) => {
                if usize::from(id) < self.item_count {
                    Ok(())
                } else {
                    Err(ServerError::InvalidAction(8))
                }
            }
        }
    }

    pub fn validate_team(
        &self,
        league: League,
        team: &BattleTeamSnapshot,
    ) -> Result<(), ServerError> {
        team.validate_bounds()
            .map_err(|_| ServerError::InvalidTeam(1))?;
        if league != League::Vanilla {
            return Ok(());
        }
        let Some(ref species_raw) = self.species else {
            return Err(ServerError::SpeciesTableMissing);
        };
        let table = MonsterSpeciesTable::parse(species_raw)?;
        for (idx, monster) in team.members().iter().enumerate() {
            let Some(spec) = table.get(usize::from(monster.species_id)) else {
                return Err(ServerError::InvalidTeam(
                    u16::try_from(100 + idx).unwrap_or(100),
                ));
            };
            let cap = spec.max_stats();
            let exceeds = monster.max_hp > cap.hp
                || monster.max_mp > cap.mp
                || monster.attack > cap.attack
                || monster.defense > cap.defense
                || monster.agility > cap.agility
                || monster.wisdom > cap.wisdom;
            if exceeds {
                return Err(ServerError::InvalidTeam(
                    u16::try_from(200 + idx).unwrap_or(200),
                ));
            }
        }
        Ok(())
    }
}

fn build_synthetic_combat_tables() -> (Vec<u8>, Vec<u8>) {
    let mut dmg = vec![0u8; 256 * 8];
    dmg[0] = 0;
    dmg[8] = 2;
    dmg[218 * 8] = 1;
    dmg[220 * 8] = 177;

    let mut tok = vec![0u8; 256 * 40];
    tok[28..32].copy_from_slice(&0x03B1_EF61u32.to_le_bytes());
    tok[32..34].copy_from_slice(&9999u16.to_le_bytes());
    tok[34..36].copy_from_slice(&3u16.to_le_bytes());
    tok[40 + 2..40 + 4].copy_from_slice(&2u16.to_le_bytes());
    tok[40 + 12..40 + 14].copy_from_slice(&12i16.to_le_bytes());
    tok[40 + 14..40 + 16].copy_from_slice(&99i16.to_le_bytes());
    tok[40 + 16..40 + 18].copy_from_slice(&50i16.to_le_bytes());
    tok[40 + 18..40 + 20].copy_from_slice(&499i16.to_le_bytes());
    tok[40 + 20..40 + 22].copy_from_slice(&2i16.to_le_bytes());
    tok[40 + 22] = 1;
    tok[40 + 23] = 5;
    tok[40 + 24] = 5;
    tok[40 + 28..40 + 32].copy_from_slice(&0x0275_D842u32.to_le_bytes());
    tok[40 + 32..40 + 34].copy_from_slice(&307u16.to_le_bytes());
    tok[40 + 34..40 + 36].copy_from_slice(&3u16.to_le_bytes());
    tok[218 * 40 + 28..218 * 40 + 32].copy_from_slice(&0x0002_0810u32.to_le_bytes());
    tok[220 * 40 + 28..220 * 40 + 32].copy_from_slice(&0x0002_0800u32.to_le_bytes());
    (dmg, tok)
}

fn build_synthetic_species_table(count: u32, caps: [u16; 6]) -> Vec<u8> {
    let entries = usize::try_from(count).unwrap_or(0);
    let mut raw = vec![0u8; 8 + entries * EKT_RECORD_LEN];
    raw[0..4].copy_from_slice(b"EKT\0");
    raw[4..8].copy_from_slice(&count.to_le_bytes());
    for i in 0..entries {
        let base = 8 + i * EKT_RECORD_LEN;
        for (slot, val) in caps.iter().enumerate() {
            let off = base + 0x1C + slot * 2;
            raw[off..off + 2].copy_from_slice(&val.to_le_bytes());
        }
    }
    raw
}

fn read_bounded(path: &Path) -> Result<Vec<u8>, ServerError> {
    let file = File::open(path)?;
    read_file_bounded(file)
}

fn read_optional_bounded(path: &Path) -> Result<Option<Vec<u8>>, ServerError> {
    match File::open(path) {
        Ok(file) => read_file_bounded(file).map(Some),
        Err(err) if err.kind() == ErrorKind::NotFound => Ok(None),
        Err(err) => Err(ServerError::Io(err)),
    }
}

fn read_file_bounded(file: File) -> Result<Vec<u8>, ServerError> {
    let mut buf = Vec::new();
    let max_len = usize::try_from(MAX_TABLE_FILE_BYTES).unwrap_or(usize::MAX);
    file.take(MAX_TABLE_FILE_BYTES + 1).read_to_end(&mut buf)?;
    if buf.is_empty() || buf.len() > max_len {
        return Err(ServerError::Rules("table file size out of bounds"));
    }
    Ok(buf)
}

fn compute_digest(
    damage: &[u8],
    tokugi: &[u8],
    damage_item: Option<&[u8]>,
    items: Option<&[u8]>,
    species: Option<&[u8]>,
) -> [u8; 32] {
    let mut h = Sha256::new();
    h.update(b"playdqmj1-rules-v1");
    hash_part(&mut h, damage);
    hash_part(&mut h, tokugi);
    hash_opt(&mut h, damage_item);
    hash_opt(&mut h, items);
    hash_opt(&mut h, species);
    h.finalize().into()
}

fn hash_part(h: &mut Sha256, bytes: &[u8]) {
    let len = u64::try_from(bytes.len()).unwrap_or(u64::MAX);
    h.update(len.to_le_bytes());
    h.update(bytes);
}

fn hash_opt(h: &mut Sha256, opt: Option<&[u8]>) {
    match opt {
        Some(bytes) => {
            h.update([1]);
            hash_part(h, bytes);
        }
        None => h.update([0]),
    }
}
