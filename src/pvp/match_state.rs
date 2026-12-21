use std::time::{Duration, Instant};

use playdqmj1_core::proto::{
    BattleTeamSnapshot, KeyId, League, MAX_TEAM_SIZE, MatchEndReason, Nickname, RoomCode,
    SubmitTurnOrders, TurnResolved,
};
use playdqmj1_core::sim::{
    ActionKind, BattleMode, BattlePrng, BattleRules, BattleState, Combatant, EventBuffer,
    MAX_SLOTS, PrngState, SlotAction, resolve_ordered_turn,
};

use crate::error::ServerError;
use crate::pvp::hub::SessionId;
use crate::rules::LoadedRules;

pub const MAX_MATCH_TURNS: u16 = 200;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PlayerSeat {
    pub session_id: SessionId,
    pub key_id: KeyId,
    pub nickname: Nickname,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TurnOutcome {
    pub resolved: TurnResolved,
    pub finished: Option<(u8, MatchEndReason)>,
}

#[derive(Debug)]
pub struct ActiveMatch {
    pub match_id: u64,
    pub league: League,
    pub ranked: bool,
    pub players: [PlayerSeat; 2],
    pub spectators: Vec<SessionId>,
    pub allow_spectators: bool,
    pub room_code: Option<RoomCode>,
    pub state: BattleState,
    pub turn_started_at: Instant,
    pub ending: Option<(u8, MatchEndReason)>,
    pending: [Option<SubmitTurnOrders>; 2],
    events: EventBuffer,
}

impl ActiveMatch {
    pub fn new(
        match_id: u64,
        league: League,
        ranked: bool,
        p0: (PlayerSeat, &BattleTeamSnapshot),
        p1: (PlayerSeat, &BattleTeamSnapshot),
        allow_spectators: bool,
        prng_seed: [u32; 4],
    ) -> Self {
        let mut combatants = [Combatant::default(); MAX_SLOTS];
        for (idx, monster) in p0.1.members().iter().enumerate() {
            combatants[idx] = monster.to_combatant(0);
        }
        for (idx, monster) in p1.1.members().iter().enumerate() {
            combatants[4 + idx] = monster.to_combatant(1);
        }
        let state = BattleState {
            mode: BattleMode::WifiSynced,
            turn: 0,
            player_side_bit: 0,
            enemy_side_bit: 4,
            prng: BattlePrng::new(
                PrngState::new(prng_seed[0], prng_seed[1]),
                PrngState::new(prng_seed[2], prng_seed[3]),
            ),
            combatants,
        };
        Self {
            match_id,
            league,
            ranked,
            players: [p0.0, p1.0],
            spectators: Vec::new(),
            allow_spectators,
            room_code: None,
            state,
            turn_started_at: Instant::now(),
            ending: None,
            pending: [None, None],
            events: EventBuffer::new(),
        }
    }

    pub fn side_of(&self, session_id: SessionId) -> Option<u8> {
        if self.players[0].session_id == session_id {
            Some(0)
        } else if self.players[1].session_id == session_id {
            Some(1)
        } else {
            None
        }
    }

    pub fn submit_orders(
        &mut self,
        session_id: SessionId,
        orders: SubmitTurnOrders,
        rules: &LoadedRules,
    ) -> Result<bool, ServerError> {
        let Some(side) = self.side_of(session_id) else {
            return Err(ServerError::NotInMatch);
        };
        if self.ending.is_some() || orders.match_id != self.match_id {
            return Err(ServerError::NotInMatch);
        }
        if orders.turn != self.state.turn {
            return Err(ServerError::InvalidTurn {
                expected: self.state.turn,
                actual: orders.turn,
            });
        }
        if self.pending[usize::from(side)].is_some() {
            return Err(ServerError::AlreadySubmitted);
        }
        validate_side_orders(&self.state, side, &orders, rules)?;
        self.pending[usize::from(side)] = Some(orders);
        Ok(self.pending[0].is_some() && self.pending[1].is_some())
    }

    pub fn clear_pending_for(&mut self, session_id: SessionId) {
        if let Some(side) = self.side_of(session_id) {
            self.pending[usize::from(side)] = None;
        }
    }

    pub fn resolve_ready_turn(
        &mut self,
        rules: &BattleRules<'_>,
    ) -> Result<Option<TurnOutcome>, ServerError> {
        let (Some(o0), Some(o1)) = (self.pending[0], self.pending[1]) else {
            return Ok(None);
        };
        let mut combined = [SlotAction {
            actor: 0,
            target: 0,
            kind: ActionKind::Attack,
            critical: false,
        }; MAX_TEAM_SIZE * 2];
        let mut total = 0usize;
        for act in o0.actions() {
            combined[total] = act.to_slot_action();
            total += 1;
        }
        for act in o1.actions() {
            combined[total] = act.to_slot_action();
            total += 1;
        }
        let mut next_state = self.state;
        let summary =
            resolve_ordered_turn(&mut next_state, &combined[..total], rules, &mut self.events)?;
        self.state = next_state;
        self.pending = [None, None];
        self.turn_started_at = Instant::now();
        let finished = detect_match_end(&self.state);
        self.ending = finished;
        Ok(Some(TurnOutcome {
            resolved: TurnResolved {
                match_id: self.match_id,
                summary,
                events: self.events,
            },
            finished,
        }))
    }

    pub fn turn_deadline(&self, timeout: Duration) -> Instant {
        self.turn_started_at + timeout
    }

    pub fn check_turn_timeout(&self, now: Instant, timeout: Duration) -> Option<u8> {
        if now.saturating_duration_since(self.turn_started_at) < timeout {
            return None;
        }
        match (self.pending[0].is_some(), self.pending[1].is_some()) {
            (true, false) => Some(0),
            (false, true) => Some(1),
            (false, false) => Some(2),
            (true, true) => None,
        }
    }

    pub(crate) fn winning_species(&self, winner_side: u8) -> [Option<u16>; MAX_TEAM_SIZE] {
        let mut species = [None; MAX_TEAM_SIZE];
        if winner_side < 2 {
            let base = 4 * usize::from(winner_side);
            for (slot, entry) in species.iter_mut().enumerate() {
                let combatant = &self.state.combatants[base + slot];
                *entry = combatant.is_active().then_some(combatant.species_id);
            }
        }
        species
    }

    pub fn all_recipients(&self) -> Vec<SessionId> {
        let mut out = Vec::with_capacity(2 + self.spectators.len());
        out.push(self.players[0].session_id);
        out.push(self.players[1].session_id);
        out.extend_from_slice(&self.spectators);
        out
    }
}

fn validate_side_orders(
    state: &BattleState,
    side: u8,
    orders: &SubmitTurnOrders,
    rules: &LoadedRules,
) -> Result<(), ServerError> {
    let mut seen_mask: u8 = 0;
    let slot_base = if side == 0 { 0u8 } else { 4u8 };
    let slot_end = slot_base + u8::try_from(MAX_TEAM_SIZE).unwrap_or(3);
    for act in orders.actions() {
        if act.actor < slot_base || act.actor >= slot_end {
            return Err(ServerError::InvalidAction(1));
        }
        let bit = 1u8 << act.actor;
        if (seen_mask & bit) != 0 {
            return Err(ServerError::InvalidAction(2));
        }
        seen_mask |= bit;
        let actor = state
            .slot(act.actor)
            .map_err(|_| ServerError::InvalidAction(3))?;
        if !actor.is_alive() {
            return Err(ServerError::InvalidAction(4));
        }
        let target = state
            .slot(act.target)
            .map_err(|_| ServerError::InvalidAction(5))?;
        if !target.is_active() {
            return Err(ServerError::InvalidAction(6));
        }
        rules.validate_action_kind(act.kind)?;
    }
    Ok(())
}

fn detect_match_end(state: &BattleState) -> Option<(u8, MatchEndReason)> {
    let p0_alive = state.combatants[0..4].iter().any(Combatant::is_alive);
    let p1_alive = state.combatants[4..8].iter().any(Combatant::is_alive);
    match (p0_alive, p1_alive) {
        (true, false) => Some((0, MatchEndReason::Knockout)),
        (false, true) => Some((1, MatchEndReason::Knockout)),
        (false, false) => Some((2, MatchEndReason::Knockout)),
        (true, true) => {
            if state.turn >= MAX_MATCH_TURNS {
                Some((2, MatchEndReason::TurnLimit))
            } else {
                None
            }
        }
    }
}
