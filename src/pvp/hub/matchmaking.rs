use playdqmj1_core::proto::{
    QueueJoin, RoomCreate, RoomCreated, RoomJoin, RoomRole, ServerMessage,
};

use super::lobby::MatchStartSpec;
use super::{
    Delivery, PvpHub, SessionId, SessionIdentity, SessionLocation, lock, random_prng_seed,
    remove_from_queue, seat_of, stop_spectating,
};
use crate::error::ServerError;
use crate::pvp::room::{
    WaitingRoom, allocate_room_code, join_live_match_as_spectator, join_waiting_room_spectator,
    leave_waiting_room,
};

impl PvpHub {
    pub(super) fn handle_queue_join(
        &self,
        ident: SessionIdentity,
        req: QueueJoin,
    ) -> Result<Vec<Delivery>, ServerError> {
        self.rules.validate_team(req.league, &req.team)?;
        let mut lobby = lock(&self.lobby)?;
        lobby.ensure_idle(ident.session_id)?;
        let rooms_full = lobby.rooms_in_use() >= lobby.max_rooms;
        let queue = lobby.queue_mut(req.league);
        if queue
            .iter()
            .any(|e| e.seat.player.key_id == ident.player.key_id)
        {
            return Err(ServerError::SelfMatchForbidden);
        }
        let Some(pos) = queue
            .iter()
            .position(|e| e.seat.player.key_id != ident.player.key_id)
        else {
            return lobby.enqueue(req.league, seat_of(ident), req.team);
        };
        if rooms_full {
            return Err(ServerError::RoomFull);
        }
        let prng_seed = random_prng_seed()?;
        let opponent = queue.remove(pos).ok_or(ServerError::RoomFull)?;
        let spec =
            MatchStartSpec::ranked(req.league, opponent, seat_of(ident), &req.team, prng_seed);
        self.start_match(&mut lobby, spec)
    }

    pub(super) fn handle_queue_leave(
        &self,
        session_id: SessionId,
    ) -> Result<Vec<Delivery>, ServerError> {
        let mut lobby = lock(&self.lobby)?;
        if let Some(SessionLocation::Queued(league)) = lobby.locations.get(&session_id).copied() {
            remove_from_queue(&mut lobby, league, session_id);
            lobby.locations.insert(session_id, SessionLocation::Idle);
        }
        Ok(Vec::new())
    }

    pub(super) fn handle_room_create(
        &self,
        ident: SessionIdentity,
        req: RoomCreate,
    ) -> Result<Vec<Delivery>, ServerError> {
        self.rules.validate_team(req.league, &req.team)?;
        let mut lobby = lock(&self.lobby)?;
        lobby.ensure_idle(ident.session_id)?;
        if lobby.rooms_in_use() >= lobby.max_rooms {
            return Err(ServerError::RoomFull);
        }
        let code = allocate_room_code(&lobby)?;
        lobby.waiting_rooms.insert(
            code,
            WaitingRoom {
                code,
                league: req.league,
                allow_spectators: req.allow_spectators,
                host: seat_of(ident),
                host_team: req.team,
                spectators: Vec::new(),
            },
        );
        lobby
            .locations
            .insert(ident.session_id, SessionLocation::InRoom(code));
        Ok(vec![Delivery::single(
            ident.session_id,
            ServerMessage::RoomCreated(RoomCreated {
                code,
                league: req.league,
            }),
        )])
    }

    pub(super) fn handle_room_join(
        &self,
        ident: SessionIdentity,
        req: RoomJoin,
    ) -> Result<Vec<Delivery>, ServerError> {
        let mut lobby = lock(&self.lobby)?;
        lobby.ensure_idle(ident.session_id)?;
        if let Some(&match_id) = lobby.room_to_match.get(&req.code) {
            return join_live_match_as_spectator(&mut lobby, match_id, ident.session_id, req.role);
        }
        let Some(room) = lobby.waiting_rooms.get(&req.code) else {
            return Err(ServerError::RoomNotFound);
        };
        if req.role == RoomRole::Spectator {
            return join_waiting_room_spectator(&mut lobby, req.code, ident.session_id);
        }
        if room.host.player.key_id == ident.player.key_id {
            return Err(ServerError::SelfMatchForbidden);
        }
        let Some(team) = req.team else {
            return Err(ServerError::InvalidTeam(0));
        };
        self.rules.validate_team(room.league, &team)?;
        let prng_seed = random_prng_seed()?;
        let room = lobby
            .waiting_rooms
            .remove(&req.code)
            .ok_or(ServerError::RoomNotFound)?;
        let spec = MatchStartSpec {
            league: room.league,
            ranked: false,
            p0: (room.host, room.host_team),
            p1: (seat_of(ident), &team),
            allow_spectators: room.allow_spectators,
            spectators: room.spectators,
            room_code: Some(room.code),
            prng_seed,
        };
        self.start_match(&mut lobby, spec)
    }

    pub(super) fn handle_room_leave(
        &self,
        session_id: SessionId,
    ) -> Result<Vec<Delivery>, ServerError> {
        let mut lobby = lock(&self.lobby)?;
        match lobby.locations.get(&session_id).copied() {
            Some(SessionLocation::InRoom(code)) => {
                lobby.locations.insert(session_id, SessionLocation::Idle);
                Ok(leave_waiting_room(&mut lobby, code, session_id))
            }
            Some(SessionLocation::SpectatingMatch(match_id)) => {
                stop_spectating(&lobby, match_id, session_id);
                lobby.locations.insert(session_id, SessionLocation::Idle);
                Ok(Vec::new())
            }
            _ => Ok(Vec::new()),
        }
    }
}
