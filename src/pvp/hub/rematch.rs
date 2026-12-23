use playdqmj1_core::proto::{RoomCode, ServerMessage};

use super::lobby::{Lobby, Position, Rematch, Stage};
use super::series::longest_series;
use super::{PvpHub, Subject};
use crate::pvp::match_state::ActiveMatch;
use crate::pvp::moment::Moment;
use crate::pvp::refusal::Refusal;
use crate::pvp::session::Session;

impl PvpHub {
    pub(super) fn keep_room(
        &self,
        lobby: &mut Lobby,
        code: RoomCode,
        ended: &mut ActiveMatch,
        now: Moment,
    ) {
        let rematch = Rematch {
            match_id: ended.match_id,
            sides: ended.seats.each_ref().map(|seat| seat.contender.clone()),
            asked: None,
        };
        for player in rematch.players() {
            if let Some(former) = lobby.last_room(player) {
                Self::close_room(lobby, former, None);
            }
        }
        let spectators = std::mem::take(&mut ended.spectators);
        lobby.change_stage(code, Stage::Over(Box::new(rematch)), spectators);
        let Some(room) = lobby.room_mut(code) else {
            return;
        };
        room.series.add(ended.match_id, ended.battle.seed());
        if room.series.len() >= longest_series(self.limits.waiting_frames)
            || lobby.ensure_open().is_err()
            || lobby.kept_rooms() > self.limits.max_rooms
        {
            return Self::close_room(lobby, code, None);
        }
        let until = now.after(self.limits.rematch_timeout).instant;
        lobby.deadlines.set(Subject::Room(code), until);
        lobby.announce_room(code);
    }

    pub(super) fn ask_rematch(
        &self,
        session: &Session,
        match_id: u64,
        now: Moment,
    ) -> Result<(), Refusal> {
        let player = session.key_id();
        let mut lobby = self.lobby()?;
        lobby.ensure_open()?;
        let code = lobby.kept_room(match_id).ok_or(Refusal::NotInMatch)?;
        let here = Position::Room(code);
        if lobby.position(player) != Some(here) {
            lobby.ensure_free(session)?;
        }
        let Some(Stage::Over(rematch)) = lobby.room(code).map(|room| &room.stage) else {
            return Err(Refusal::NotInMatch);
        };
        let side = rematch.players().iter().position(|&key| key == player);
        let side = side.ok_or(Refusal::NotInMatch)?;
        let other = 1 - side;
        self.stop_watching(&mut lobby, session);
        let Some(Stage::Over(rematch)) = lobby.room_mut(code).map(|room| &mut room.stage) else {
            return Err(Refusal::NotInMatch);
        };
        rematch.sides[side].session = session.clone();
        if rematch.asked == Some(other) {
            let swapped = [1, 0].map(|former: usize| rematch.sides[former].clone());
            return self.play_in_room(&mut lobby, code, swapped, now);
        }
        if rematch.asked.replace(side).is_none() {
            let offer = ServerMessage::RematchOffered { match_id };
            rematch.sides[other].session.send(&offer);
        }
        lobby.take_position(player, here);
        lobby.announce_room(code);
        Ok(())
    }
}
