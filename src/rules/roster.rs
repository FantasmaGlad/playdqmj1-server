use playdqmj1_core::sim::{
    BattleMode, BattlePrng, BattleState, FighterSpec, Inventory, MAX_TEAM_SIZE, SimError, TeamSpec,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Roster {
    fighters: [FighterSpec; MAX_TEAM_SIZE],
    count: usize,
    items: Inventory,
}

impl Roster {
    pub(super) fn new(fighters: &[FighterSpec], items: Inventory) -> Result<Self, SimError> {
        let spec = TeamSpec { fighters, items };
        BattleState::start(BattleMode::WifiSynced, BattlePrng::default(), [spec, spec])?;
        let mut roster = Self {
            fighters: [FighterSpec::default(); MAX_TEAM_SIZE],
            count: fighters.len(),
            items,
        };
        roster.fighters[..fighters.len()].copy_from_slice(fighters);
        Ok(roster)
    }

    pub fn spec(&self) -> TeamSpec<'_> {
        TeamSpec {
            fighters: &self.fighters[..self.count],
            items: self.items,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_resistance_above_the_last_rank_is_refused() {
        let admitted = |rank| {
            let mut fighter = FighterSpec {
                level: 1,
                max_hp: 1,
                ..FighterSpec::default()
            };
            fighter.resistances[0] = rank;
            Roster::new(&[fighter], Inventory::default()).map(|_| ())
        };
        assert_eq!(admitted(7), Ok(()));
        let refused = SimError::InvalidFighter { side: 0, member: 0 };
        assert_eq!(admitted(8), Err(refused));
    }
}
