use std::num::NonZeroU64;
use std::sync::{Arc, Mutex};
use std::time::Instant;

use axum::body::Bytes;
use playdqmj1_core::proto::{
    Events, KeyId, League, MatchEndReason, MatchStarted, OpponentState, OpponentStatus, PlayerCard,
    ProtoError, RoomCode, SPECTATOR_SIDE, ServerMessage, TurnResolved,
};
use playdqmj1_core::sim::{BattleLog, BattleWinner};

use crate::pvp::battle::{Battle, Outcome, ResolvedTurn};
use crate::pvp::moment::Moment;
use crate::pvp::rating::{INITIAL_RATING, displayed};
use crate::pvp::session::{Session, SessionId, broadcast, encode};
use crate::rules::Roster;
use crate::storage::{MatchRecord, MatchSeed, PlayerUpsert};

pub(super) const MAX_SILENCES: u8 = 3;

pub(super) type SharedMatch = Arc<Mutex<ActiveMatch>>;

#[derive(Debug, Clone)]
pub(super) struct Contender {
    pub session: Session,
    pub roster: Roster,
}

#[derive(Debug)]
pub(super) struct Seat {
    pub contender: Contender,
    pub rating: Option<i32>,
    pub absent_until: Option<Moment>,
    pub silences: u8,
}

#[derive(Debug)]
pub(super) struct ActiveMatch {
    pub match_id: u64,
    pub league: League,
    pub ranked: bool,
    pub room: Option<RoomCode>,
    pub seats: [Seat; 2],
    pub spectators: Vec<Session>,
    pub battle: Battle,
    pub turn_deadline: Moment,
    pub ending: Option<Outcome>,
    pub recorded: bool,
}

fn seen_from(viewer: Option<usize>) -> u8 {
    viewer.map_or(SPECTATOR_SIDE, |side| side.to_le_bytes()[0])
}

impl ActiveMatch {
    pub fn side_of(&self, session: SessionId) -> Option<usize> {
        self.seats
            .iter()
            .position(|seat| seat.contender.session.id() == session)
    }

    pub fn side_of_key(&self, key: KeyId) -> Option<usize> {
        self.seats
            .iter()
            .position(|seat| seat.contender.session.key_id() == key)
    }

    pub const fn session(&self, side: usize) -> &Session {
        &self.seats[side].contender.session
    }

    pub fn send_to_all(&self, message: &ServerMessage<'_>) {
        broadcast(self.audience(None), || encode(message));
    }

    fn status(&self, state: OpponentState) -> ServerMessage<'static> {
        ServerMessage::OpponentStatus(OpponentStatus {
            match_id: self.match_id,
            state,
        })
    }

    pub fn send_state_of(&self, side: usize, state: OpponentState) {
        let status = self.status(state);
        broadcast(self.audience(Some(side)), || encode(&status));
    }

    pub fn tell_opponent(&self, side: usize, state: OpponentState) {
        self.session(1 - side).send(&self.status(state));
    }

    pub fn repeat_progress(&self, side: usize) {
        let opponent = 1 - side;
        if self.battle.has_orders(side) {
            self.session(side).send(&ServerMessage::OrdersAccepted {
                match_id: self.match_id,
                turn: self.battle.turn(),
            });
        }
        if self.battle.has_orders(opponent) {
            self.tell_opponent(opponent, OpponentState::OrdersReceived);
        }
        if let Some(until) = self.seats[opponent].absent_until {
            let resume_deadline_ms = until.unix_ms;
            self.tell_opponent(opponent, OpponentState::Disconnected { resume_deadline_ms });
        }
    }

    fn audience(&self, except: Option<usize>) -> impl Iterator<Item = &Session> {
        let players = (0..2).filter(move |&side| Some(side) != except);
        players
            .map(|side| self.session(side))
            .chain(&self.spectators)
    }

    pub fn introduce(&self, side: usize, resumed: bool) {
        broadcast([self.session(side)], || self.started(Some(side), resumed));
    }

    pub fn introduce_to<'s>(&self, spectators: impl IntoIterator<Item = &'s Session>) {
        broadcast(spectators, || self.started(None, false));
    }

    fn started(&self, viewer: Option<usize>, resumed: bool) -> Result<Bytes, ProtoError> {
        let card = |seat: &Seat| {
            let player = seat.contender.session.player();
            PlayerCard {
                nickname: player.nickname,
                key_id: player.key_id,
                rating: displayed(seat.rating.unwrap_or(INITIAL_RATING)),
                ranked: seat.rating.is_some(),
            }
        };
        encode(&ServerMessage::MatchStarted(MatchStarted {
            match_id: self.match_id,
            league: self.league,
            ranked: self.ranked,
            your_side: seen_from(viewer),
            resumed,
            turn: self.battle.turn(),
            deadline_ms: self.turn_deadline.unix_ms,
            seed_commitment: self.battle.commitment(),
            players: self.seats.each_ref().map(card),
            board: self.battle.board(viewer)?,
        }))
    }

    pub fn send_turn(&self, resolved: ResolvedTurn, log: &BattleLog, continues: bool) {
        let deadline = NonZeroU64::new(self.turn_deadline.unix_ms).filter(|_| continues);
        let shown = |viewer| {
            let board = self.battle.board(viewer)?;
            encode(&ServerMessage::TurnResolved(TurnResolved {
                match_id: self.match_id,
                turn: resolved.number,
                turn_digest: resolved.digest,
                next_deadline_ms: deadline,
                board,
                events: Events::new(log.as_slice(), seen_from(viewer))?,
            }))
        };
        for side in 0..2 {
            broadcast([self.session(side)], || shown(Some(side)));
        }
        broadcast(&self.spectators, || shown(None));
    }

    pub fn next_deadline(&self) -> Instant {
        let returns = self.seats.iter().filter_map(|seat| seat.absent_until);
        returns
            .map(|until| until.instant)
            .fold(self.turn_deadline.instant, Instant::min)
    }

    pub fn count_silences(&mut self) {
        for side in 0..2 {
            if !self.battle.has_orders(side) {
                self.seats[side].silences += 1;
            }
        }
    }

    pub fn verdict(&self, now: Instant) -> Option<Outcome> {
        let lost = self.seats.each_ref().map(|seat| {
            if seat.absent_until.is_some_and(|until| now >= until.instant) {
                Some(MatchEndReason::Disconnect)
            } else {
                (seat.silences >= MAX_SILENCES).then_some(MatchEndReason::Timeout)
            }
        });
        match lost {
            [None, None] => None,
            [Some(reason), None] => Some(Outcome::won_by(1, reason)),
            [None, Some(reason)] => Some(Outcome::won_by(0, reason)),
            [Some(_), Some(_)] => Some(Outcome::draw(MatchEndReason::Timeout)),
        }
    }

    pub fn record(&self, outcome: Outcome, finished_at_s: u64) -> MatchRecord {
        let winner = match outcome.winner {
            Some(BattleWinner::Side(side)) => Some(usize::from(side)),
            _ => None,
        };
        MatchRecord {
            match_id: self.match_id,
            league: self.league,
            players: self
                .seats
                .each_ref()
                .map(|seat| PlayerUpsert::new(seat.contender.session.player(), finished_at_s)),
            winner_side: winner.map_or(2, |side| side.to_le_bytes()[0]),
            end_reason: outcome.reason,
            turns: self.battle.turn(),
            winning_species: winner.map_or([None; 3], |side| self.battle.species(side)),
            finished_at_s,
            seed: MatchSeed(self.battle.seed()),
        }
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use playdqmj1_core::proto::{DigestKey, Nickname, OrderList, SignatureAlgorithm, Team};
    use playdqmj1_core::sim::{
        ActionKind, BattleOrder, FighterStats, Inventory, MonsterOrigin, TeamMember,
    };
    use tokio::sync::mpsc;

    use super::*;
    use crate::auth::Player;
    use crate::pvp::secrets::MatchSecrets;
    use crate::rules::LoadedRules;
    use crate::tables::synthetic;

    type TestResult<T = ()> = Result<T, Box<dyn std::error::Error>>;

    const SEED: [u8; 32] = [9; 32];
    const SECRETS: MatchSecrets = MatchSecrets::new(SEED, DigestKey([0xA7; 32]));
    const TURN_RESOLVED: u8 = 0x48;
    const DIGEST: std::ops::Range<usize> = 18..26;

    fn session(id: SessionId) -> TestResult<(Session, mpsc::Receiver<Bytes>)> {
        let seed = id.to_le_bytes()[0];
        let player = Player {
            key_id: KeyId([seed; 16]),
            public_key: [seed; 32],
            alg: SignatureAlgorithm::Ed25519,
            nickname: Nickname::from_str_checked("Tester")?,
        };
        Ok(Session::open(id, player, 64))
    }

    fn frames(mut received: mpsc::Receiver<Bytes>) -> Vec<Vec<u8>> {
        let mut frames = Vec::new();
        while let Ok(frame) = received.try_recv() {
            let mut frame = frame.to_vec();
            if frame[5] == TURN_RESOLVED {
                frame[DIGEST].fill(0);
            }
            frames.push(frame);
        }
        frames
    }

    fn defend(slot: u8) -> TestResult<OrderList> {
        Ok(OrderList::new(&[BattleOrder {
            actor: slot,
            target: slot,
            kind: ActionKind::Defend,
        }])?)
    }

    #[test]
    fn the_seed_of_a_running_match_is_absent_from_its_description() -> TestResult {
        let rules = LoadedRules::from_files(synthetic())?;
        let roster = roster(&rules, [400, 40, 90, 80, 900, 60])?;
        let battle = Battle::start(7, SECRETS, [&roster, &roster])?;
        assert_eq!(battle.seed(), SEED);
        assert_eq!(format!("{battle:?}"), "Battle { match_id: 7, turn: 0, .. }");
        Ok(())
    }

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
        let team = Team::new(&[member], Inventory::default())?;
        Ok(rules.admit(League::Untested, &team)?)
    }

    fn play_against(stats: [u16; 6]) -> TestResult<[Vec<Vec<u8>>; 3]> {
        let rules = LoadedRules::from_files(synthetic())?;
        let rosters = [
            roster(&rules, [400, 40, 90, 80, 900, 60])?,
            roster(&rules, stats)?,
        ];
        let [viewer, opponent] = [1, 2].map(session);
        let ((viewer, seen), (opponent, own)) = (viewer?, opponent?);
        let (spectator, shown) = session(3)?;
        let seat = |session, roster| Seat {
            contender: Contender { session, roster },
            rating: None,
            absent_until: None,
            silences: 0,
        };
        let now = Moment {
            instant: Instant::now(),
            unix_ms: 1_000,
        };
        let mut active = ActiveMatch {
            match_id: 7,
            league: League::Untested,
            ranked: true,
            room: None,
            battle: Battle::start(7, SECRETS, [&rosters[0], &rosters[1]])?,
            seats: [seat(viewer, rosters[0]), seat(opponent, rosters[1])],
            spectators: vec![spectator],
            turn_deadline: now,
            ending: None,
            recorded: false,
        };
        active.introduce(0, false);
        active.introduce(1, false);
        active.introduce_to(&active.spectators);
        let battle_rules = rules.battle()?;
        for turn in 0..3 {
            for (side, slot) in [(0, 0), (1, 4)] {
                let orders = defend(slot)?;
                active
                    .battle
                    .submit(side, turn, orders, &battle_rules)
                    .map_err(|refusal| format!("{refusal:?}"))?;
                active.tell_opponent(side, OpponentState::OrdersReceived);
            }
            let mut log = BattleLog::new();
            let resolved = active.battle.resolve(&battle_rules, &mut log)?;
            active.send_turn(resolved.ok_or("both sides gave orders")?, &log, true);
        }
        active.seats[1].absent_until = Some(now.after(Duration::from_secs(60)));
        active.repeat_progress(0);
        Ok([seen, shown, own].map(frames))
    }

    #[test]
    fn frames_do_not_depend_on_the_hidden_values_of_an_opponent() -> TestResult {
        let [seen, shown, own] = play_against([300, 30, 50, 60, 40, 70])?;
        let [seen_other, shown_other, own_other] = play_against([301, 31, 51, 61, 41, 71])?;
        assert_eq!((seen.len(), shown.len()), (8, 4));
        assert_eq!(seen, seen_other);
        assert_eq!(shown, shown_other);
        assert_ne!(own, own_other);
        Ok(())
    }
}
