use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use playdqmj1_core::proto::{
    ClientMessage, KeyId, League, MatchEndReason, Nickname, ProtocolErrorFrame, ServerMessage,
    SubmitTurnOrders,
};

use crate::auth::random_u32;
use crate::error::ServerError;
use crate::pvp::match_state::{ActiveMatch, PlayerSeat};
use crate::pvp::room::leave_waiting_room;
use crate::rules::LoadedRules;
use crate::storage::StorageHandle;

pub type SessionId = u64;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SessionIdentity {
    pub session_id: SessionId,
    pub key_id: KeyId,
    pub nickname: Nickname,
}

pub use settlement::Delivery;
mod deadlines;
mod lobby;
mod matchmaking;
mod settlement;
#[cfg(test)]
mod tests;

use deadlines::{Deadlines, TurnDeadline};
pub(crate) use lobby::{Lobby, SessionLocation, match_started_frame};
use lobby::{MatchStartSpec, SharedMatch};

#[derive(Debug, Clone)]
pub struct PvpHub {
    lobby: Arc<Mutex<Lobby>>,
    deadlines: Arc<Deadlines>,
    turn_timeout: Duration,
    rules: Arc<LoadedRules>,
    storage: StorageHandle,
}

pub(crate) fn lock<T>(mutex: &Mutex<T>) -> Result<MutexGuard<'_, T>, ServerError> {
    mutex.lock().map_err(|_| {
        tracing::error!("pvp hub lock poisoned");
        ServerError::LockPoisoned
    })
}

impl PvpHub {
    pub fn new(
        rules: Arc<LoadedRules>,
        storage: StorageHandle,
        max_rooms: usize,
        max_queue_size: usize,
        max_spectators: usize,
        turn_timeout: Duration,
    ) -> Self {
        let lobby = Lobby::new(
            storage.initial_next_match_id(),
            max_rooms,
            max_queue_size,
            max_spectators,
        );
        Self {
            lobby: Arc::new(Mutex::new(lobby)),
            deadlines: Arc::new(Deadlines::default()),
            turn_timeout,
            rules,
            storage,
        }
    }

    pub fn allocate_session_id(&self) -> Result<SessionId, ServerError> {
        let mut lobby = lock(&self.lobby)?;
        let id = lobby.next_session_id;
        lobby.next_session_id = lobby.next_session_id.wrapping_add(1).max(1);
        Ok(id)
    }

    pub fn register_session(&self, session_id: SessionId) -> Result<(), ServerError> {
        lock(&self.lobby)?
            .locations
            .insert(session_id, SessionLocation::Idle);
        Ok(())
    }

    pub fn active_match_count(&self) -> usize {
        lock(&self.lobby).map_or(0, |lobby| lobby.matches.len())
    }

    pub fn active_location_count(&self) -> usize {
        lock(&self.lobby).map_or(0, |lobby| lobby.locations.len())
    }

    pub async fn handle_client_message(
        &self,
        ident: SessionIdentity,
        msg: &ClientMessage,
    ) -> Vec<Delivery> {
        self.confirm(self.process_message(ident, msg)).await
    }

    pub async fn handle_disconnect(&self, session_id: SessionId) -> Vec<Delivery> {
        self.confirm(self.remove_session(session_id)).await
    }

    pub async fn wait_for_turn_deadline(&self) {
        self.deadlines.wait().await;
    }

    pub async fn expire_timed_out_turns(&self, now: Instant) -> Vec<Delivery> {
        self.confirm(self.expire_matches(now)).await
    }

    fn process_message(&self, ident: SessionIdentity, msg: &ClientMessage) -> Vec<Delivery> {
        let outcome = match *msg {
            ClientMessage::Ping { seq } => {
                return vec![Delivery::single(
                    ident.session_id,
                    ServerMessage::Pong { seq },
                )];
            }
            ClientMessage::QueueJoin(req) => self.handle_queue_join(ident, req),
            ClientMessage::QueueLeave => self.handle_queue_leave(ident.session_id),
            ClientMessage::RoomCreate(req) => self.handle_room_create(ident, req),
            ClientMessage::RoomJoin(req) => self.handle_room_join(ident, req),
            ClientMessage::RoomLeave => self.handle_room_leave(ident.session_id),
            ClientMessage::SubmitTurnOrders(orders) => {
                self.handle_submit_orders(ident.session_id, orders)
            }
            ClientMessage::Forfeit { match_id } => self.handle_forfeit(ident.session_id, match_id),
            ClientMessage::Auth(_) => Err(ServerError::InvalidAction(0)),
        };
        outcome.unwrap_or_else(|err| {
            let (code, detail_code) = err.protocol_code();
            vec![Delivery::single(
                ident.session_id,
                ServerMessage::Error(ProtocolErrorFrame { code, detail_code }),
            )]
        })
    }

    fn remove_session(&self, session_id: SessionId) -> Vec<Delivery> {
        let Ok(mut lobby) = lock(&self.lobby) else {
            return Vec::new();
        };
        let Some(location) = lobby.locations.remove(&session_id) else {
            return Vec::new();
        };
        match location {
            SessionLocation::Idle => Vec::new(),
            SessionLocation::Queued(league) => {
                remove_from_queue(&mut lobby, league, session_id);
                Vec::new()
            }
            SessionLocation::InRoom(code) => leave_waiting_room(&mut lobby, code, session_id),
            SessionLocation::SpectatingMatch(match_id) => {
                stop_spectating(&lobby, match_id, session_id);
                Vec::new()
            }
            SessionLocation::InMatch(match_id) => self.conclude(&mut lobby, match_id, |active| {
                forfeit_by(active, session_id, MatchEndReason::Disconnect)
            }),
        }
    }

    fn expire_matches(&self, now: Instant) -> Vec<Delivery> {
        let Ok(due) = self.deadlines.take_due(now) else {
            return Vec::new();
        };
        let mut deliveries = Vec::new();
        for deadline in due {
            let Ok(mut lobby) = lock(&self.lobby) else {
                return deliveries;
            };
            deliveries.extend(self.conclude(&mut lobby, deadline.match_id, |active| {
                if active.state.turn != deadline.turn {
                    return None;
                }
                let winner = active.check_turn_timeout(now, self.turn_timeout)?;
                Some((winner, MatchEndReason::Timeout))
            }));
        }
        deliveries
    }

    pub(super) fn start_match(
        &self,
        lobby: &mut Lobby,
        spec: MatchStartSpec<'_>,
    ) -> Result<Vec<Delivery>, ServerError> {
        let (deliveries, shared) = lobby.start_match(spec);
        let active = lock(&shared)?;
        self.schedule_turn(&active)?;
        Ok(deliveries)
    }

    fn schedule_turn(&self, active: &ActiveMatch) -> Result<(), ServerError> {
        self.deadlines.schedule(TurnDeadline {
            at: active.turn_deadline(self.turn_timeout),
            match_id: active.match_id,
            turn: active.state.turn,
        })
    }

    fn match_of(&self, session_id: SessionId) -> Result<(u64, SharedMatch), ServerError> {
        let lobby = lock(&self.lobby)?;
        let Some(SessionLocation::InMatch(match_id)) = lobby.locations.get(&session_id).copied()
        else {
            return Err(ServerError::NotInMatch);
        };
        let shared = lobby
            .matches
            .get(&match_id)
            .ok_or(ServerError::NotInMatch)?;
        Ok((match_id, Arc::clone(shared)))
    }

    fn handle_submit_orders(
        &self,
        session_id: SessionId,
        orders: SubmitTurnOrders,
    ) -> Result<Vec<Delivery>, ServerError> {
        let battle_rules = self.rules.battle_rules()?;
        let (match_id, shared) = self.match_of(session_id)?;
        let (mut deliveries, finished) = {
            let mut active = lock(&shared)?;
            if !active.submit_orders(session_id, orders, &self.rules)? {
                return Ok(Vec::new());
            }
            let outcome = match active.resolve_ready_turn(&battle_rules) {
                Ok(Some(outcome)) => outcome,
                Ok(None) => return Ok(Vec::new()),
                Err(err) => {
                    active.clear_pending_for(session_id);
                    return Err(err);
                }
            };
            let finished = outcome.finished.is_some();
            if !finished {
                self.schedule_turn(&active)?;
            }
            let resolved = Delivery::broadcast(
                active.all_recipients(),
                ServerMessage::TurnResolved(outcome.resolved),
            );
            (vec![resolved], finished)
        };
        if finished {
            let mut lobby = lock(&self.lobby)?;
            deliveries.extend(self.conclude(&mut lobby, match_id, |_| None));
        }
        Ok(deliveries)
    }

    fn handle_forfeit(
        &self,
        session_id: SessionId,
        match_id: u64,
    ) -> Result<Vec<Delivery>, ServerError> {
        let mut lobby = lock(&self.lobby)?;
        let Some(SessionLocation::InMatch(active_id)) = lobby.locations.get(&session_id).copied()
        else {
            return Err(ServerError::NotInMatch);
        };
        if active_id != match_id {
            return Err(ServerError::NotInMatch);
        }
        Ok(self.conclude(&mut lobby, match_id, |active| {
            forfeit_by(active, session_id, MatchEndReason::Forfeit)
        }))
    }
}

fn forfeit_by(
    active: &ActiveMatch,
    leaver: SessionId,
    reason: MatchEndReason,
) -> Option<(u8, MatchEndReason)> {
    match active.side_of(leaver)? {
        0 => Some((1, reason)),
        _ => Some((0, reason)),
    }
}

pub(super) fn stop_spectating(lobby: &Lobby, match_id: u64, session_id: SessionId) {
    if let Some(shared) = lobby.matches.get(&match_id)
        && let Ok(mut active) = lock(shared)
    {
        active.spectators.retain(|&s| s != session_id);
    }
}

pub(super) fn seat_of(ident: SessionIdentity) -> PlayerSeat {
    PlayerSeat {
        session_id: ident.session_id,
        key_id: ident.key_id,
        nickname: ident.nickname,
    }
}

pub(super) fn remove_from_queue(lobby: &mut Lobby, league: League, session_id: SessionId) {
    lobby
        .queue_mut(league)
        .retain(|entry| entry.seat.session_id != session_id);
}

pub(super) fn random_prng_seed() -> Result<[u32; 4], ServerError> {
    Ok([random_u32()?, random_u32()?, random_u32()?, random_u32()?])
}
