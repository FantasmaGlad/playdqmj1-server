use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use axum::body::Bytes;
use playdqmj1_core::proto::{AuthAccepted, ClientMessage, League, ServerMessage};
use tokio::sync::{Notify, mpsc, oneshot};

use crate::auth::Player;
use crate::error::ServerError;
use crate::integrity::Integrity;
use crate::pvp::MAX_MATCH_TURNS;
use crate::pvp::metrics::PvpMetrics;
use crate::pvp::moment::Moment;
use crate::pvp::rating::RatingOutcome;
use crate::pvp::refusal::Refusal;
use crate::pvp::session::Session;
use crate::rules::LoadedRules;
use crate::storage::{LongestPlay, StorageHandle};

mod deadlines;
mod drain;
mod lobby;
mod matchmaking;
mod play;
mod rematch;
mod rooms;
mod series;
mod settlement;
#[cfg(test)]
mod tests;

use deadlines::Subject;
use lobby::{Lobby, Position};
use series::MAX_SERIES;
pub use settlement::PendingResults;

const LEAGUES: [League; 2] = [League::Vanilla, League::Untested];

#[derive(Debug, Clone, Copy)]
pub struct HubLimits {
    pub max_rooms: usize,
    pub max_matches: usize,
    pub max_spectators: usize,
    pub waiting_frames: usize,
    pub turn_timeout: Duration,
    pub resume_timeout: Duration,
    pub room_timeout: Duration,
    pub rematch_timeout: Duration,
}

impl HubLimits {
    pub fn longest_play(&self) -> LongestPlay {
        let queue = self.turn_timeout * u32::from(MAX_MATCH_TURNS);
        LongestPlay {
            queue,
            room: (queue + self.rematch_timeout) * u32::from(MAX_SERIES),
        }
    }
}

#[derive(Debug)]
struct PendingResult {
    match_id: u64,
    receipt: oneshot::Receiver<RatingOutcome>,
}

#[derive(Debug, Clone)]
pub struct PvpHub {
    lobby: Arc<Mutex<Lobby>>,
    sooner_deadline: Arc<Notify>,
    last_match_ended: Arc<Notify>,
    rules: Arc<LoadedRules>,
    storage: StorageHandle,
    limits: HubLimits,
    results: mpsc::UnboundedSender<PendingResult>,
    metrics: Arc<PvpMetrics>,
    integrity: Arc<Integrity>,
}

fn millis(duration: Duration) -> u32 {
    u32::try_from(duration.as_millis()).unwrap_or(u32::MAX)
}

impl PvpHub {
    pub fn new(
        rules: Arc<LoadedRules>,
        storage: StorageHandle,
        limits: HubLimits,
    ) -> (Self, PendingResults) {
        let (results, pending) = mpsc::unbounded_channel();
        let sooner_deadline = Arc::new(Notify::new());
        let lobby = Lobby::new(Arc::clone(&sooner_deadline));
        let hub = Self {
            lobby: Arc::new(Mutex::new(lobby)),
            sooner_deadline,
            last_match_ended: Arc::default(),
            rules,
            storage,
            limits,
            results,
            metrics: Arc::default(),
            integrity: Arc::default(),
        };
        (hub, PendingResults::new(pending))
    }

    fn lock<'m, T>(&self, mutex: &'m Mutex<T>) -> Result<MutexGuard<'m, T>, ServerError> {
        self.integrity.lock(mutex)
    }

    fn lobby(&self) -> Result<MutexGuard<'_, Lobby>, ServerError> {
        self.lock(&self.lobby)
    }

    pub(crate) fn is_lost(&self) -> bool {
        self.integrity.is_lost()
    }

    pub(crate) fn metrics(&self) -> &PvpMetrics {
        &self.metrics
    }

    pub fn active_match_count(&self) -> usize {
        self.lobby().map_or(0, |lobby| lobby.matches.len())
    }

    pub fn waiting_room_count(&self) -> usize {
        self.lobby().map_or(0, |lobby| lobby.waiting_rooms())
    }

    pub fn session_count(&self) -> usize {
        self.lobby().map_or(0, |lobby| lobby.sessions.len())
    }

    pub fn admit(
        &self,
        player: Player,
        now: Moment,
    ) -> Result<(Session, mpsc::Receiver<Bytes>), ServerError> {
        let mut lobby = self.lobby()?;
        let session_id = lobby.take_session_id();
        let (session, frames) = Session::open(session_id, player, self.limits.waiting_frames);
        session.send(&ServerMessage::AuthAccepted(AuthAccepted {
            session_id,
            server_time_ms: now.unix_ms,
            resumable_match: match lobby.position(player.key_id) {
                Some(Position::Match(match_id)) => Some(match_id),
                _ => None,
            },
            turn_duration_ms: millis(self.limits.turn_timeout),
            resume_window_ms: millis(self.limits.resume_timeout),
        }));
        lobby.tell_stop([&session]);
        lobby.enter(&session);
        Ok((session, frames))
    }

    pub fn learn_ratings(&self, session: &Session, stored: [Option<i32>; 2]) {
        if let Ok(mut lobby) = self.lobby() {
            lobby.learn_ratings(session.key_id(), stored);
        }
    }

    pub fn handle(&self, session: &Session, message: &ClientMessage, now: Moment) {
        if let Err(refusal) = self.process(session, message, now) {
            self.metrics.count_refusal(refusal.code().0);
            session.send(&refusal.answer(message.kind()));
        }
    }

    fn process(
        &self,
        session: &Session,
        message: &ClientMessage,
        now: Moment,
    ) -> Result<(), Refusal> {
        match message {
            ClientMessage::QueueJoin(join) => self.join_queue(session, join, now),
            ClientMessage::QueueLeave => self.leave_queue(session),
            ClientMessage::RoomCreate(create) => self.create_room(session, create, now),
            ClientMessage::RoomJoin(join) => self.join_room(session, join, now),
            ClientMessage::RoomLeave => self.leave_room(session),
            ClientMessage::SubmitOrders(submit) => self.submit_orders(session, submit, now),
            ClientMessage::Forfeit { match_id } => self.forfeit(session, *match_id, now),
            ClientMessage::Resume { match_id } => self.resume(session, *match_id),
            ClientMessage::Rematch { match_id } => self.ask_rematch(session, *match_id, now),
            ClientMessage::Auth(_) => Err(Refusal::RepeatedLogin),
            ClientMessage::Ping { seq } => {
                session.send(&ServerMessage::Pong {
                    seq: *seq,
                    server_time_ms: now.unix_ms,
                });
                Ok(())
            }
        }
    }

    pub fn disconnect(&self, session: &Session, now: Moment) {
        let Ok(mut lobby) = self.lobby() else {
            return;
        };
        self.stop_watching(&mut lobby, session);
        let left = match lobby.position(session.key_id()) {
            Some(Position::Queue(league)) => {
                lobby.leave_queue_held_by(session, league);
                Ok(())
            }
            Some(Position::Room(code)) => {
                Self::leave_room_held_by(&mut lobby, session, code);
                Ok(())
            }
            Some(Position::Match(match_id)) => {
                self.keep_seat_of_absent(&mut lobby, session, match_id, now)
            }
            None => Ok(()),
        };
        lobby.exit(session);
        if let Err(err) = left {
            tracing::error!(error = %err, "disconnected player could not leave its position");
        }
    }

    pub async fn wait_for_deadline(&self) {
        let sooner = self.sooner_deadline.notified();
        let next = self.lobby().ok().and_then(|lobby| lobby.deadlines.next());
        match next {
            Some(at) => {
                tokio::select! {
                    () = tokio::time::sleep_until(at.into()) => {}
                    () = sooner => {}
                }
            }
            None => sooner.await,
        }
    }

    pub fn expire(&self, now: Moment) {
        loop {
            let Ok(mut lobby) = self.lobby() else {
                return;
            };
            match lobby.deadlines.take_due(now.instant) {
                Some(Subject::Match(match_id)) => {
                    let expired = lobby.matches.get(&match_id).cloned();
                    drop(lobby);
                    if let Some(shared) = expired {
                        self.expire_match(match_id, &shared, now);
                    }
                }
                Some(Subject::Room(code)) => Self::close_room(&mut lobby, code, None),
                None => return,
            }
        }
    }
}

#[cfg(test)]
impl PvpHub {
    pub(crate) fn abandon_lobby(&self) {
        crate::integrity::abandon(&self.lobby);
    }
}
