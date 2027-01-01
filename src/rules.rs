mod roster;
mod tables;

use std::path::Path;

use playdqmj1_core::proto::{League, MAX_TEAM_SIZE, RULES_DIGEST_LEN, Team, TeamFault};
use playdqmj1_core::sim::{BattleRules, FighterSpec, RULES_VERSION};
use sha2::{Digest, Sha256};

use crate::error::ServerError;
pub use roster::Roster;
use tables::Tables;
pub use tables::{TABLE_FILES, TableError};

const DIGEST_DOMAIN: &str = "playdqmj1-rules-v";

#[derive(Debug, Clone)]
pub struct LoadedRules {
    tables: Tables,
    digest: [u8; RULES_DIGEST_LEN],
}

impl LoadedRules {
    pub fn from_dir(dir: &Path) -> Result<Self, ServerError> {
        Ok(Self::new(Tables::read(dir)?))
    }

    pub fn from_files(files: [Vec<u8>; TABLE_FILES.len()]) -> Result<Self, ServerError> {
        Ok(Self::new(Tables::new(files)?))
    }

    fn new(tables: Tables) -> Self {
        let mut hasher = Sha256::new();
        hasher.update(format!("{DIGEST_DOMAIN}{RULES_VERSION}"));
        for file in tables.files() {
            hasher.update((file.len() as u64).to_le_bytes());
            hasher.update(file);
        }
        Self {
            digest: hasher.finalize().into(),
            tables,
        }
    }

    pub const fn digest(&self) -> [u8; RULES_DIGEST_LEN] {
        self.digest
    }

    pub fn battle(&self) -> Result<BattleRules<'_>, ServerError> {
        Ok(self.tables.battle_rules()?)
    }

    pub fn admit(&self, league: League, team: &Team) -> Result<Roster, ServerError> {
        let rules = self.tables.roster_rules()?;
        if league == League::Vanilla {
            rules
                .judge(team.members(), team.items())
                .map_err(TeamFault::from)?;
        }
        let mut fighters = [FighterSpec::default(); MAX_TEAM_SIZE];
        let fielded = &mut fighters[..team.members().len()];
        for (fighter, member) in fielded.iter_mut().zip(team.members()) {
            *fighter = rules.fighter(member).map_err(TeamFault::from)?;
        }
        Ok(Roster::new(fielded, *team.items())?)
    }
}
