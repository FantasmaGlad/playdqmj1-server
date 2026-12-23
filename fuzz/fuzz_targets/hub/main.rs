#![no_main]

#[path = "../duel.rs"]
mod duel;
mod peer;
#[path = "../../../tests/common/tables.rs"]
mod tables;

use std::iter::Copied;
use std::slice::Iter;
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use libfuzzer_sys::fuzz_target;
use peer::Peer;
use playdqmj1_server::proto::{
    ClientMessage, League, QueueJoin, RoomCreate, RoomJoin, SubmitOrders,
};
use playdqmj1_server::pvp::{HubLimits, Moment, PendingResults, PvpHub};
use playdqmj1_server::rules::LoadedRules;
use playdqmj1_server::storage::StorageHandle;
use playdqmj1_server::storage::writer::WriterTiming;
use playdqmj1_server::{ServerError, StorageLocation};

const PLAYERS: usize = 3;
const LEAGUES: [League; 2] = [League::Vanilla, League::Untested];
const LIMITS: HubLimits = HubLimits {
    max_rooms: 2,
    max_matches: 2,
    max_spectators: 1,
    waiting_frames: 4_096,
    turn_timeout: Duration::from_secs(45),
    resume_timeout: Duration::from_secs(20),
    room_timeout: Duration::from_secs(600),
    rematch_timeout: Duration::from_secs(60),
};

const OPENINGS_WITH_A_NEW_DATABASE: u8 = 16;

static RULES: OnceLock<Arc<LoadedRules>> = OnceLock::new();
static USED_DATABASE: OnceLock<StorageHandle> = OnceLock::new();

fn rules() -> Result<Arc<LoadedRules>, ServerError> {
    Ok(Arc::new(LoadedRules::from_files(tables::synthetic())?))
}

fn storage() -> Result<StorageHandle, ServerError> {
    let timing = WriterTiming {
        batch: Duration::from_millis(50),
        recovery: Duration::from_secs(1),
        retention: Duration::MAX,
        longest_play: LIMITS.longest_play(),
    };
    StorageHandle::spawn(&StorageLocation::InMemory, 1_024, timing, 64)
}

type Bytes<'a> = Copied<Iter<'a, u8>>;

struct Scene {
    hub: PvpHub,
    results: PendingResults,
    now: Moment,
    peers: Vec<Peer>,
}

impl Scene {
    fn new(opening: u8) -> Self {
        let rules = RULES.get_or_init(|| rules().unwrap_or_else(|err| panic!("{err}")));
        let create = || storage().unwrap_or_else(|err| panic!("{err}"));
        let storage = if opening.is_multiple_of(OPENINGS_WITH_A_NEW_DATABASE) {
            create()
        } else {
            USED_DATABASE.get_or_init(create).clone()
        };
        let (hub, results) = PvpHub::new(Arc::clone(rules), storage, LIMITS);
        let now = Moment::now();
        let peers = (0..PLAYERS).map(|key| Peer::enter(&hub, key, now));
        let peers = peers.collect();
        Self {
            hub,
            results,
            now,
            peers,
        }
    }

    fn open(&mut self, opening: u8) {
        if opening.is_multiple_of(4) {
            for at in [0, 1] {
                let team = duel::team(u16::from(opening), 0);
                let league = LEAGUES[usize::from(opening / 8) % 2];
                self.send(at, &ClientMessage::QueueJoin(QueueJoin { league, team }));
            }
            return;
        }
        let team = duel::team(u16::from(opening), opening / 64);
        let create = RoomCreate {
            league: League::Untested,
            allow_spectators: true,
            team,
        };
        self.send(0, &ClientMessage::RoomCreate(create));
        let Some(code) = self.peers[0].room else {
            panic!("the first room is always created");
        };
        let join = |team| ClientMessage::RoomJoin(RoomJoin { code, team });
        if opening % 4 > 1 {
            self.send(2, &join(None));
        }
        self.send(1, &join(Some(team)));
        if opening % 4 > 2 {
            let match_id = self.peers[0].match_id();
            self.send(0, &ClientMessage::Forfeit { match_id });
        }
    }

    fn send(&mut self, at: usize, message: &ClientMessage) {
        let peer = &mut self.peers[at];
        peer.submitted = match message {
            ClientMessage::SubmitOrders(submit) => Some(*submit),
            _ => None,
        };
        self.hub.handle(&peer.session, message, self.now);
        self.read();
    }

    fn read(&mut self) {
        for peer in &mut self.peers {
            peer.read();
        }
    }

    fn message(&self, at: usize, code: u8, bytes: &mut Bytes<'_>) -> Option<ClientMessage> {
        let mut byte = || bytes.next().unwrap_or(0);
        let peer = &self.peers[at];
        let known = &self.peers[usize::from(byte()) % PLAYERS];
        let league = LEAGUES[usize::from(code / 16) % 2];
        let (agility, herbs) = (u16::from(byte()), byte() % 4);
        let team = || duel::team(agility, herbs);
        let match_id = known.match_id();
        Some(match code % 16 {
            0 => ClientMessage::QueueJoin(QueueJoin {
                league,
                team: team(),
            }),
            1 => ClientMessage::QueueLeave,
            2 => ClientMessage::RoomCreate(RoomCreate {
                league,
                allow_spectators: true,
                team: team(),
            }),
            3 | 4 => ClientMessage::RoomJoin(RoomJoin {
                code: known.room?,
                team: (code % 16 == 3).then(team),
            }),
            5 => ClientMessage::RoomLeave,
            6 => ClientMessage::Forfeit { match_id },
            7 => ClientMessage::Resume { match_id },
            8 | 9 => ClientMessage::Rematch { match_id },
            _ => ClientMessage::SubmitOrders(SubmitOrders {
                match_id,
                turn: peer.turn() + u16::from(code >= 240),
                orders: duel::orders(bytes, &peer.standing())?,
            }),
        })
    }

    fn attack(&mut self, at: usize) {
        if let Some(attack) = self.peers[at].attack() {
            self.send(at, &attack);
        }
    }

    fn reconnect(&mut self, at: usize, cut_first: bool) {
        let former = Peer::enter(&self.hub, at, self.now);
        let former = std::mem::replace(&mut self.peers[at], former);
        if cut_first {
            self.hub.disconnect(&former.session, self.now);
        }
        self.read();
        if let Some(match_id) = self.peers[at].resumable {
            self.send(at, &ClientMessage::Resume { match_id });
        }
        if !cut_first {
            self.hub.disconnect(&former.session, self.now);
        }
        self.read();
    }

    fn act(&mut self, code: u8, bytes: &mut Bytes<'_>) {
        let at = usize::from(code >> 4) % PLAYERS;
        match code % 16 {
            0..=8 => {
                let choice = bytes.next().unwrap_or(0);
                if let Some(message) = self.message(at, choice, bytes) {
                    self.send(at, &message);
                }
            }
            9 => self.reconnect(at, true),
            10 => self.reconnect(at, false),
            11 => {
                let secs = bytes.next().unwrap_or(0) % 64;
                self.now = self.now.after(Duration::from_secs(u64::from(secs)));
                self.hub.expire(self.now);
                self.read();
            }
            12 if code >= 240 => self.hub.drain(self.now),
            13 if code >= 240 => self.hub.cancel_matches(self.now),
            12 | 13 => {
                let match_id = self.peers[at].match_id();
                self.send(at, &ClientMessage::Rematch { match_id });
            }
            14 => {
                self.results.settle_received(&self.hub);
                self.read();
            }
            _ => {
                for _ in 0..=code / 64 {
                    (0..PLAYERS).for_each(|at| self.attack(at));
                }
            }
        }
    }

    fn close(mut self) {
        self.read();
        for peer in &self.peers {
            self.hub.disconnect(&peer.session, self.now);
        }
        let day = Duration::from_secs(86_400);
        self.now = self.now.after(day);
        self.hub.expire(self.now);
        self.results.settle_received(&self.hub);
        assert_eq!(self.hub.active_match_count(), 0);
        assert_eq!(self.hub.waiting_room_count(), 0);
        assert_eq!(self.hub.session_count(), 0);
        if self.hub.is_draining() {
            return;
        }
        for (key, league) in [(0, League::Vanilla), (1, League::Untested)] {
            let mut peer = Peer::enter(&self.hub, key, self.now);
            let team = duel::team(10, 0);
            let join = ClientMessage::QueueJoin(QueueJoin { league, team });
            self.hub.handle(&peer.session, &join, self.now);
            peer.read();
            assert!(peer.queued, "a player without a position joins a queue");
        }
    }
}

fuzz_target!(|data: &[u8]| {
    let mut bytes = data.iter().copied();
    let opening = bytes.next().unwrap_or(0);
    let mut scene = Scene::new(opening);
    scene.open(opening.rotate_right(4));
    while let Some(code) = bytes.next() {
        scene.act(code, &mut bytes);
        assert!(scene.hub.active_match_count() <= LIMITS.max_matches);
        assert!(scene.hub.waiting_room_count() <= LIMITS.max_rooms);
    }
    scene.close();
});
