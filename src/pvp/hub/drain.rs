use playdqmj1_core::proto::{Notice, NoticeKind, ServerMessage};

use super::lobby::{Lobby, Position};
use super::{LEAGUES, PvpHub};
use crate::pvp::battle::Outcome;
use crate::pvp::match_state::SharedMatch;
use crate::pvp::moment::Moment;
use crate::pvp::refusal::Refusal;
use crate::pvp::session::{Session, broadcast, encode};

impl Lobby {
    pub(super) fn tell_stop<'s>(&self, sessions: impl IntoIterator<Item = &'s Session>) {
        if let Some(at_ms) = self.stop_at_ms {
            let kind = NoticeKind::ScheduledShutdown;
            let notice = ServerMessage::Notice(Notice { kind, at_ms });
            broadcast(sessions, || encode(&notice));
        }
    }
}

impl PvpHub {
    pub fn drain(&self, stop: Moment) {
        let Ok(mut lobby) = self.lobby() else {
            return;
        };
        lobby.stop_at_ms = Some(stop.unix_ms);
        lobby.tell_stop(lobby.sessions.values());
        for league in LEAGUES {
            if let Some(waiting) = lobby.take_waiting(league) {
                lobby.leave_position(waiting.session.key_id(), Position::Queue(league));
                waiting.session.send(&Refusal::Draining.answer(0));
            }
        }
        for code in lobby.idle_rooms() {
            Self::close_room(&mut lobby, code, None);
        }
    }

    pub fn is_draining(&self) -> bool {
        self.lobby().is_ok_and(|lobby| lobby.stop_at_ms.is_some())
    }

    pub async fn matches_over(&self) {
        loop {
            let last_ended = self.last_match_ended.notified();
            if self.active_match_count() == 0 {
                return;
            }
            last_ended.await;
        }
    }

    pub fn cancel_matches(&self, now: Moment) {
        let Ok(mut lobby) = self.lobby() else {
            return;
        };
        let running: Vec<SharedMatch> = lobby.matches.values().cloned().collect();
        for shared in running {
            let cancelled = |_: &_| Some(Outcome::CANCELLED);
            if let Err(err) = self.conclude(&mut lobby, &shared, now, cancelled) {
                tracing::error!(error = %err, "match could not be cancelled");
            }
        }
    }
}
