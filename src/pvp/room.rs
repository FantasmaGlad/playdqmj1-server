use playdqmj1_core::proto::{
    BattleTeamSnapshot, League, MatchStarted, ProtocolErrorCode, ProtocolErrorFrame, RoomCode,
    RoomCreated, RoomRole, ServerMessage,
};

use crate::auth::random_u32;
use crate::error::ServerError;
use crate::pvp::hub::{Delivery, HubInner, SessionId, SessionLocation};
use crate::pvp::match_state::PlayerSeat;

#[derive(Debug)]
pub(crate) struct WaitingRoom {
    pub code: RoomCode,
    pub league: League,
    pub allow_spectators: bool,
    pub host: PlayerSeat,
    pub host_team: BattleTeamSnapshot,
    pub spectators: Vec<SessionId>,
}

pub(crate) fn allocate_room_code(guard: &HubInner) -> Result<RoomCode, ServerError> {
    for _ in 0..32 {
        let code = RoomCode::from_u32_entropy(random_u32()?);
        if !guard.waiting_rooms.contains_key(&code) && !guard.room_to_match.contains_key(&code) {
            return Ok(code);
        }
    }
    Err(ServerError::RoomFull)
}

pub(crate) fn leave_waiting_room(
    guard: &mut HubInner,
    code: RoomCode,
    session_id: SessionId,
) -> Vec<Delivery> {
    let is_host = guard
        .waiting_rooms
        .get(&code)
        .is_some_and(|r| r.host.session_id == session_id);
    if is_host {
        let Some(room) = guard.waiting_rooms.remove(&code) else {
            return Vec::new();
        };
        let mut displaced = Vec::with_capacity(room.spectators.len());
        for spec in room.spectators {
            if let Some(loc) = guard.locations.get_mut(&spec) {
                *loc = SessionLocation::Idle;
                displaced.push(spec);
            }
        }
        if displaced.is_empty() {
            return Vec::new();
        }
        return vec![Delivery::broadcast(
            displaced,
            ServerMessage::Error(ProtocolErrorFrame {
                code: ProtocolErrorCode::RoomNotFound,
                detail_code: 1,
            }),
        )];
    }
    if let Some(room) = guard.waiting_rooms.get_mut(&code) {
        room.spectators.retain(|&s| s != session_id);
    }
    Vec::new()
}

pub(crate) fn join_waiting_room_spectator(
    guard: &mut HubInner,
    code: RoomCode,
    session_id: SessionId,
) -> Result<Vec<Delivery>, ServerError> {
    let max_spec = guard.max_spectators;
    let Some(room) = guard.waiting_rooms.get_mut(&code) else {
        return Err(ServerError::RoomNotFound);
    };
    if !room.allow_spectators {
        return Err(ServerError::SpectatorsDisabled);
    }
    if room.spectators.len() >= max_spec {
        return Err(ServerError::RoomFull);
    }
    let league = room.league;
    room.spectators.push(session_id);
    guard
        .locations
        .insert(session_id, SessionLocation::InRoom(code));
    Ok(vec![Delivery::single(
        session_id,
        ServerMessage::RoomCreated(RoomCreated { code, league }),
    )])
}

pub(crate) fn join_live_match_as_spectator(
    guard: &mut HubInner,
    match_id: u64,
    session_id: SessionId,
    role: RoomRole,
) -> Result<Vec<Delivery>, ServerError> {
    if role != RoomRole::Spectator {
        return Err(ServerError::RoomFull);
    }
    let max_spec = guard.max_spectators;
    let Some(active) = guard.matches.get_mut(&match_id) else {
        return Err(ServerError::RoomNotFound);
    };
    if !active.allow_spectators {
        return Err(ServerError::SpectatorsDisabled);
    }
    if active.spectators.len() >= max_spec {
        return Err(ServerError::RoomFull);
    }
    active.spectators.push(session_id);
    let msg = ServerMessage::MatchStarted(MatchStarted {
        match_id: active.match_id,
        league: active.league,
        your_side: 2,
        opponent_nick: active.players[0].nickname,
        initial_state: active.state,
    });
    guard
        .locations
        .insert(session_id, SessionLocation::SpectatingMatch(match_id));
    Ok(vec![Delivery::single(session_id, msg)])
}
