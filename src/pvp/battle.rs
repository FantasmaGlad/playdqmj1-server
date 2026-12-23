use std::fmt;

use playdqmj1_core::proto::{
    ActionFault, Board, COMMITMENT_LEN, MAX_FOES, MAX_TEAM_SIZE, MatchEndReason, OrderList,
    ProtoError, TURN_DIGEST_LEN, seed_commitment, seed_turn, turn_digest,
};
use playdqmj1_core::sim::{
    ActionKind, BattleLog, BattleMode, BattleOrder, BattlePrng, BattleRules, BattleState,
    BattleWinner, FoeView, MAX_SLOTS, MonsterView, SIDE_SLOTS, SimError, resolve_turn,
    validate_orders,
};

use crate::pvp::refusal::Refusal;
use crate::pvp::secrets::MatchSecrets;
use crate::rules::Roster;

pub const MAX_MATCH_TURNS: u16 = 200;

const PLACEHOLDER: BattleOrder = BattleOrder {
    actor: 0,
    target: 0,
    kind: ActionKind::Defend,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Outcome {
    pub winner: Option<BattleWinner>,
    pub reason: MatchEndReason,
}

impl Outcome {
    pub const CANCELLED: Self = Self {
        winner: None,
        reason: MatchEndReason::Cancelled,
    };

    pub const fn won_by(side: u8, reason: MatchEndReason) -> Self {
        Self {
            winner: Some(BattleWinner::Side(side)),
            reason,
        }
    }

    pub const fn draw(reason: MatchEndReason) -> Self {
        Self {
            winner: Some(BattleWinner::Draw),
            reason,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ResolvedTurn {
    pub number: u16,
    pub digest: [u8; TURN_DIGEST_LEN],
}

pub struct Battle {
    match_id: u64,
    secrets: MatchSecrets,
    state: BattleState,
    orders: [Option<OrderList>; 2],
}

impl fmt::Debug for Battle {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Battle")
            .field("match_id", &self.match_id)
            .field("turn", &self.turn())
            .finish_non_exhaustive()
    }
}

const fn side_of(slot: u8) -> usize {
    slot as usize / SIDE_SLOTS
}

fn side_slots(side: usize) -> [u8; MAX_TEAM_SIZE] {
    std::array::from_fn(|member| (SIDE_SLOTS * side + member).to_le_bytes()[0])
}

impl Battle {
    pub fn start(
        match_id: u64,
        secrets: MatchSecrets,
        rosters: [&Roster; 2],
    ) -> Result<Self, SimError> {
        let teams = rosters.map(Roster::spec);
        Ok(Self {
            match_id,
            secrets,
            state: BattleState::start(BattleMode::WifiSynced, BattlePrng::default(), teams)?,
            orders: [None; 2],
        })
    }

    pub const fn turn(&self) -> u16 {
        self.state.turn()
    }

    pub const fn state(&self) -> &BattleState {
        &self.state
    }

    pub fn commitment(&self) -> [u8; COMMITMENT_LEN] {
        seed_commitment(self.match_id, &self.secrets.seed)
    }

    pub const fn has_orders(&self, side: usize) -> bool {
        self.orders[side].is_some()
    }

    pub fn submit(
        &mut self,
        side: usize,
        turn: u16,
        orders: OrderList,
        rules: &BattleRules<'_>,
    ) -> Result<(), Refusal> {
        let expected = self.turn();
        if turn != expected {
            return Err(Refusal::WrongTurn { expected });
        }
        if self.has_orders(side) {
            return Err(Refusal::Action(ActionFault::DuplicateOrder));
        }
        let camp = side.to_le_bytes()[0];
        validate_orders(&self.state, camp, orders.as_slice(), rules)?;
        self.orders[side] = Some(orders);
        Ok(())
    }

    pub fn defend(&mut self, side: usize) -> Result<(), ProtoError> {
        let mut orders = [PLACEHOLDER; MAX_TEAM_SIZE];
        let mut count = 0;
        for slot in side_slots(side) {
            if self.state.foe_view(slot).is_some_and(|view| view.alive) {
                orders[count].actor = slot;
                orders[count].target = slot;
                count += 1;
            }
        }
        self.orders[side] = Some(OrderList::new(&orders[..count])?);
        Ok(())
    }

    pub fn resolve(
        &mut self,
        rules: &BattleRules<'_>,
        log: &mut BattleLog,
    ) -> Result<Option<ResolvedTurn>, SimError> {
        let [Some(first), Some(second)] = &self.orders else {
            return Ok(None);
        };
        let mut plan = [PLACEHOLDER; MAX_SLOTS];
        let mut count = 0;
        for order in first.as_slice().iter().chain(second.as_slice()) {
            plan[count] = *order;
            count += 1;
        }
        seed_turn(&mut self.state, self.match_id, &self.secrets.seed);
        let plan: &[BattleOrder] = &plan[..count];
        let summary = resolve_turn(&mut self.state, plan, rules, log)?;
        self.orders = [None; 2];
        let number = summary.turn;
        let digest = turn_digest(
            &self.secrets.digest_key,
            self.match_id,
            number,
            summary.digest,
        );
        Ok(Some(ResolvedTurn { number, digest }))
    }

    pub fn outcome(&self) -> Option<Outcome> {
        if let Some(winner) = self.state.winner() {
            return Some(Outcome {
                winner: Some(winner),
                reason: MatchEndReason::Knockout,
            });
        }
        (self.turn() >= MAX_MATCH_TURNS).then_some(Outcome::draw(MatchEndReason::TurnLimit))
    }

    pub fn board(&self, viewer: Option<usize>) -> Result<Board, ProtoError> {
        let mut allies = [MonsterView::default(); MAX_TEAM_SIZE];
        let mut foes = [FoeView::default(); MAX_FOES];
        let (mut own, mut other) = (0, 0);
        for slot in 0..MAX_SLOTS.to_le_bytes()[0] {
            if viewer == Some(side_of(slot)) {
                own += store(&mut allies, own, self.state.monster_view(slot));
            } else {
                other += store(&mut foes, other, self.state.foe_view(slot));
            }
        }
        let sides = [0, 1].map(|side| self.state.side_view(side).unwrap_or_default());
        Board::new(&allies[..own], &foes[..other], sides)
    }

    pub fn species(&self, side: usize) -> [Option<u16>; MAX_TEAM_SIZE] {
        side_slots(side).map(|slot| Some(self.state.foe_view(slot)?.species_id))
    }
}

fn store<T>(views: &mut [T], at: usize, view: Option<T>) -> usize {
    match (views.get_mut(at), view) {
        (Some(stored), Some(view)) => {
            *stored = view;
            1
        }
        _ => 0,
    }
}

#[cfg(test)]
impl Battle {
    pub(super) const fn seed(&self) -> [u8; playdqmj1_core::proto::SEED_LEN] {
        self.secrets.seed
    }

    pub(super) const fn force_secrets(&mut self, secrets: MatchSecrets) {
        self.secrets = secrets;
    }

    pub(super) const fn force_orders(&mut self, side: usize, orders: OrderList) {
        self.orders[side] = Some(orders);
    }
}

#[cfg(test)]
mod tests {
    use playdqmj1_core::proto::{DigestKey, League, SEED_LEN, Team};
    use playdqmj1_core::sim::{FighterStats, Inventory, MonsterOrigin, TeamMember};

    use super::*;
    use crate::rules::LoadedRules;

    type TestResult<T = ()> = Result<T, Box<dyn std::error::Error>>;

    fn roster(rules: &LoadedRules, stats: [u16; 6]) -> TestResult<Roster> {
        let member = TeamMember {
            origin: MonsterOrigin {
                species_id: 1,
                level: 20,
                ..MonsterOrigin::default()
            },
            stats: FighterStats::from_array(stats),
            ..TeamMember::default()
        };
        let team = Team::new(&[member; 2], Inventory::default())?;
        Ok(rules.admit(League::Untested, &team)?)
    }

    fn standing(battle: &Battle, side: usize) -> Vec<u8> {
        let slots = side_slots(side).into_iter();
        let up = |slot: &u8| battle.state.foe_view(*slot).is_some_and(|view| view.alive);
        slots.filter(up).collect()
    }

    fn strike(battle: &Battle, side: usize) -> TestResult<OrderList> {
        let target = standing(battle, 1 - side)[0];
        let kind = ActionKind::Attack;
        let strikes = standing(battle, side).into_iter().map(|actor| BattleOrder {
            actor,
            target,
            kind,
        });
        Ok(OrderList::new(&strikes.collect::<Vec<_>>())?)
    }

    #[test]
    fn a_side_without_a_fighter_has_lost_and_receives_no_order() -> TestResult {
        let rules = LoadedRules::from_files(crate::tables::synthetic())?;
        let battle_rules = rules.battle()?;
        let rosters = [
            roster(&rules, [70, 9, 90, 40, 60, 50])?,
            roster(&rules, [60, 9, 80, 50, 70, 50])?,
        ];
        let mut losers = [0; 2];
        for seed in 0..40 {
            let secrets = MatchSecrets::new([seed; SEED_LEN], DigestKey([1; 32]));
            let mut battle = Battle::start(1, secrets, rosters.each_ref())?;
            let mut log = BattleLog::new();
            while battle.outcome().is_none() {
                for side in 0..2 {
                    let orders = strike(&battle, side)?;
                    let submitted = battle.submit(side, battle.turn(), orders, &battle_rules);
                    submitted.map_err(|refusal| format!("{refusal:?}"))?;
                }
                battle.resolve(&battle_rules, &mut log)?.ok_or("orders")?;
                let fallen = [0, 1].map(|side| standing(&battle, side).is_empty());
                assert_eq!(battle.state.winner().is_some(), fallen[0] || fallen[1]);
            }
            let empty = [0, 1].map(|side| standing(&battle, side).is_empty());
            for side in (0..2).filter(|&side| empty[side]) {
                losers[side] += 1;
                let refused = battle.defend(side);
                assert!(matches!(
                    refused,
                    Err(ProtoError::InvalidOrderCount { count: 0, .. })
                ));
                assert!(!battle.has_orders(side));
                assert_eq!(battle.resolve(&battle_rules, &mut log)?, None);
            }
        }
        assert!(losers.iter().all(|&lost| lost > 0), "{losers:?}");
        Ok(())
    }
}
