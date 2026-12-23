use playdqmj1_core::proto::{
    League, MAX_ROOM_PLAYERS, RoomCode, RoomCreate, RoomCreated, RoomJoin, RoomStatus,
    ServerMessage,
};

use super::lobby::{Lobby, Position, Room, Stage};
use super::matchmaking::Pairing;
use super::series::Series;
use super::{PvpHub, Subject};
use crate::auth::random_u32;
use crate::pvp::match_state::{ActiveMatch, Contender};
use crate::pvp::moment::Moment;
use crate::pvp::refusal::Refusal;
use crate::pvp::session::{Session, SessionId, broadcast, encode};

const CODE_DRAWS: usize = 32;

fn status(players: u8, spectators: usize) -> ServerMessage<'static> {
    ServerMessage::RoomStatus(RoomStatus {
        players,
        spectators: u16::try_from(spectators).unwrap_or(u16::MAX),
    })
}

fn free_code(lobby: &Lobby) -> Result<RoomCode, Refusal> {
    for _ in 0..CODE_DRAWS {
        let code = RoomCode::from_u32_entropy(random_u32()?);
        if lobby.room(code).is_none() {
            return Ok(code);
        }
    }
    Err(Refusal::ServerFull)
}

impl Room {
    fn announce(&self) {
        let player = self.waiting_player();
        let members = self.spectators.iter().chain(player);
        let players = u8::from(player.is_some());
        broadcast(members, || encode(&status(players, self.spectators.len())));
    }
}

impl Lobby {
    fn league_of(&self, code: RoomCode) -> Result<League, Refusal> {
        self.ensure_open()?;
        let room = self.room(code).ok_or(Refusal::RoomNotFound)?;
        Ok(room.league)
    }

    pub(super) fn announce_room(&self, code: RoomCode) {
        if let Some(room) = self.room(code) {
            room.announce();
        }
    }
}

impl ActiveMatch {
    pub(super) fn announce_room(&self) {
        self.send_to_all(&status(MAX_ROOM_PLAYERS, self.spectators.len()));
    }
}

impl PvpHub {
    pub(super) fn create_room(
        &self,
        session: &Session,
        create: &RoomCreate,
        now: Moment,
    ) -> Result<(), Refusal> {
        let league = create.league;
        let host = Box::new(Contender {
            session: session.clone(),
            roster: self.rules.admit(league, &create.team)?,
        });
        let mut lobby = self.lobby()?;
        lobby.ensure_free(session)?;
        if lobby.waiting_rooms() >= self.limits.max_rooms {
            return Err(Refusal::ServerFull);
        }
        let code = free_code(&lobby)?;
        let room = Room {
            league,
            allow_spectators: create.allow_spectators,
            spectators: Vec::new(),
            stage: Stage::Waiting(host),
            series: Series::default(),
        };
        lobby.open_room(code, room);
        let until = now.after(self.limits.room_timeout).instant;
        lobby.deadlines.set(Subject::Room(code), until);
        lobby.take_position(session.key_id(), Position::Room(code));
        session.send(&ServerMessage::RoomCreated(RoomCreated { code, league }));
        Ok(())
    }

    pub(super) fn join_room(
        &self,
        session: &Session,
        join: &RoomJoin,
        now: Moment,
    ) -> Result<(), Refusal> {
        let code = join.code;
        let Some(team) = &join.team else {
            return self.watch(session, code);
        };
        let league = self.lobby()?.league_of(code)?;
        let guest = Contender {
            session: session.clone(),
            roster: self.rules.admit(league, team)?,
        };
        let mut lobby = self.lobby()?;
        lobby.ensure_free(session)?;
        let same_league = |room: &&Room| room.league == league;
        let room = lobby.room(code).filter(same_league);
        let room = room.ok_or(Refusal::RoomNotFound)?;
        let Stage::Waiting(host) = &room.stage else {
            return Err(Refusal::RoomFull);
        };
        let contenders = [host.as_ref().clone(), guest];
        self.play_in_room(&mut lobby, code, contenders, now)
    }

    pub(super) fn play_in_room(
        &self,
        lobby: &mut Lobby,
        code: RoomCode,
        contenders: [Contender; 2],
        now: Moment,
    ) -> Result<(), Refusal> {
        let room = lobby.room(code).ok_or(Refusal::RoomNotFound)?;
        let pairing = Pairing {
            league: room.league,
            room: Some(code),
            contenders,
            spectators: room.spectators.clone(),
        };
        let match_id = self.start_match(lobby, pairing, now)?;
        lobby.change_stage(code, Stage::Playing(match_id), Vec::new());
        Ok(())
    }

    fn watch(&self, session: &Session, code: RoomCode) -> Result<(), Refusal> {
        let mut lobby = self.lobby()?;
        lobby.ensure_free(session)?;
        let max_spectators = self.limits.max_spectators;
        let shared = match lobby.room_mut(code) {
            None => return Err(Refusal::RoomNotFound),
            Some(room) if !room.allow_spectators => return Err(Refusal::SpectatorsRefused),
            Some(room) => match room.stage {
                Stage::Playing(match_id) => lobby.matches.get(&match_id).cloned(),
                Stage::Waiting(_) | Stage::Over(_) => {
                    if room.spectators.len() >= max_spectators {
                        return Err(Refusal::RoomFull);
                    }
                    let league = room.league;
                    session.send(&ServerMessage::RoomCreated(RoomCreated { code, league }));
                    room.spectators.push(session.clone());
                    room.announce();
                    None
                }
            },
        };
        if let Some(shared) = shared {
            let mut active = self.lock(&shared)?;
            if active.spectators.len() >= max_spectators {
                return Err(Refusal::RoomFull);
            }
            active.introduce_to([session]);
            active.spectators.push(session.clone());
            active.announce_room();
        }
        lobby.watching.insert(session.id(), code);
        Ok(())
    }

    pub(super) fn stop_watching(&self, lobby: &mut Lobby, session: &Session) -> bool {
        let Some(code) = lobby.watching.remove(&session.id()) else {
            return false;
        };
        let others = |spectators: &mut Vec<Session>| {
            spectators.retain(|spectator| spectator.id() != session.id());
        };
        let Some(room) = lobby.room_mut(code) else {
            return true;
        };
        if let Stage::Playing(match_id) = room.stage {
            if let Some(shared) = lobby.matches.get(&match_id)
                && let Ok(mut active) = self.lock(shared)
            {
                others(&mut active.spectators);
                active.announce_room();
            }
        } else {
            others(&mut room.spectators);
            room.announce();
        }
        true
    }

    pub(super) fn leave_room(&self, session: &Session) -> Result<(), Refusal> {
        let mut lobby = self.lobby()?;
        if self.stop_watching(&mut lobby, session) {
            return Ok(());
        }
        let player = session.key_id();
        let left = match lobby.position(player) {
            Some(Position::Room(code)) => Some(code),
            Some(Position::Queue(_) | Position::Match(_)) => None,
            None => lobby.last_room(player),
        };
        if let Some(code) = left {
            self.close_room(&mut lobby, code, Some(session.id()));
        }
        Ok(())
    }

    pub(super) fn leave_room_held_by(&self, lobby: &mut Lobby, session: &Session, code: RoomCode) {
        let holder = lobby.room(code).and_then(Room::waiting_player);
        if holder.is_some_and(|holder| holder.id() == session.id()) {
            self.close_room(lobby, code, Some(session.id()));
        }
    }

    fn release_seeds(&self, matches: Vec<u64>) {
        if matches.is_empty() {
            return;
        }
        let first = matches.first().copied();
        if let Err(err) = self.storage.try_release_seeds(matches) {
            tracing::error!(first, error = %err, "seeds of a closed room not released");
        }
    }

    pub(super) fn close_room(&self, lobby: &mut Lobby, code: RoomCode, leaver: Option<SessionId>) {
        let Some(room) = lobby.close_room(code) else {
            return;
        };
        for spectator in &room.spectators {
            lobby.watching.remove(&spectator.id());
        }
        let player = room.waiting_player();
        if let Some(player) = player {
            lobby.leave_position(player.key_id(), Position::Room(code));
        }
        let invited = room.invited_player();
        let free = invited.filter(|invited| lobby.position(invited.key_id()).is_none());
        let members = room.spectators.iter().chain(player).chain(free);
        let others = members.filter(|member| Some(member.id()) != leaver);
        let cause = lobby.ensure_open().err().unwrap_or(Refusal::RoomClosed);
        broadcast(others, || encode(&cause.answer(0)));
        lobby.publish_series_of(&room);
        self.release_seeds(room.series.matches());
    }
}
