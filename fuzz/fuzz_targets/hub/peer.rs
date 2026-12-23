use std::collections::{BTreeMap, BTreeSet};

use playdqmj1_server::auth::Player;
use playdqmj1_server::proto::{
    COMMITMENT_LEN, ClientMessage, ErrorDetail, Incoming, KeyId, MatchEnded, MatchStarted,
    Nickname, OrderList, ProtocolErrorCode, RoomCode, SEED_LEN, SPECTATOR_SIDE, ServerMessage,
    SignatureAlgorithm, SubmitOrders, decode_server_frame, verify_seed,
};
use playdqmj1_server::pvp::{Moment, PvpHub, Session};
use playdqmj1_server::sim::{ActionKind, BattleOrder, FoeView, MonsterView, item_slot};

use crate::tables::{FIREBALL, FIREBALL_COST, HERB};

const UNWRITTEN_RATING: u16 = 3;

struct Seat {
    match_id: u64,
    side: u8,
    turn: u16,
    allies: Vec<MonsterView>,
    foes: Vec<FoeView>,
    ordered: bool,
}

pub struct Peer {
    pub session: Session,
    pub room: Option<RoomCode>,
    pub resumable: Option<u64>,
    pub submitted: Option<SubmitOrders>,
    pub queued: bool,
    next: Box<dyn FnMut() -> Option<Vec<u8>>>,
    seat: Option<Seat>,
    watched: Option<u64>,
    ended: u64,
    sealed: BTreeMap<u64, [u8; COMMITMENT_LEN]>,
    revealed: BTreeSet<u64>,
}

impl Peer {
    pub fn enter(hub: &PvpHub, key: usize, now: Moment) -> Self {
        let alg = SignatureAlgorithm::Ed25519;
        let public_key = [key.to_le_bytes()[0] + 1; 32];
        let player = Player {
            key_id: KeyId::derive(alg, &public_key),
            public_key,
            alg,
            nickname: Nickname::from_str_checked("Fuzz").unwrap_or_else(|err| panic!("{err}")),
        };
        let (session, mut frames) = hub.admit(player, now).unwrap_or_else(|err| panic!("{err}"));
        let mut peer = Self {
            session,
            room: None,
            resumable: None,
            submitted: None,
            queued: false,
            next: Box::new(move || frames.try_recv().ok().map(|frame| frame.to_vec())),
            seat: None,
            watched: None,
            ended: 0,
            sealed: BTreeMap::new(),
            revealed: BTreeSet::new(),
        };
        peer.read();
        peer
    }

    pub fn standing(&self) -> Vec<u8> {
        let allies = self.seat.iter().flat_map(|seat| &seat.allies);
        allies
            .filter(|ally| ally.hp > 0)
            .map(|ally| ally.slot)
            .collect()
    }

    pub fn attack(&self) -> Option<ClientMessage> {
        let seat = self.seat.as_ref()?;
        let target = seat.foes.iter().find(|foe| foe.alive)?.slot;
        let standing = seat.allies.iter().filter(|ally| ally.hp > 0);
        let attack = |ally: &MonsterView| BattleOrder {
            actor: ally.slot,
            target,
            kind: ActionKind::Attack,
        };
        let attacks: Vec<BattleOrder> = standing.map(attack).collect();
        Some(ClientMessage::SubmitOrders(SubmitOrders {
            match_id: seat.match_id,
            turn: seat.turn,
            orders: OrderList::new(&attacks).ok()?,
        }))
    }

    pub fn match_id(&self) -> u64 {
        self.seat.as_ref().map_or(self.ended, |seat| seat.match_id)
    }

    pub fn turn(&self) -> u16 {
        self.seat.as_ref().map_or(0, |seat| seat.turn)
    }

    pub fn read(&mut self) {
        while let Some(frame) = (self.next)() {
            match decode_server_frame(&frame) {
                Ok(Incoming::Message(message)) => self.learn(&message),
                other => panic!("unreadable server frame {frame:?}: {other:?}"),
            }
        }
    }

    fn learn(&mut self, message: &ServerMessage<'_>) {
        match message {
            ServerMessage::AuthAccepted(accepted) => self.resumable = accepted.resumable_match,
            ServerMessage::QueueStatus(status) => self.queued = status.waiting_count > 0,
            ServerMessage::RoomCreated(created) => self.room = Some(created.code),
            ServerMessage::MatchStarted(started) => self.start(started),
            ServerMessage::OrdersAccepted { match_id, turn } => self.accept(*match_id, *turn),
            ServerMessage::TurnResolved(resolved) => {
                let seat = self.seat.as_mut();
                if let Some(seat) = seat.filter(|seat| seat.match_id == resolved.match_id) {
                    assert_eq!(resolved.turn, seat.turn, "turns follow each other");
                    seat.turn = resolved.turn + 1;
                    seat.allies = resolved.board.allies().to_vec();
                    seat.foes = resolved.board.foes().to_vec();
                    seat.ordered = false;
                } else {
                    assert_eq!(self.watched, Some(resolved.match_id));
                    assert_eq!(resolved.board.allies(), []);
                }
            }
            ServerMessage::MatchEnded(ended) => self.end(ended),
            ServerMessage::SeedPublished { match_id, seed } => self.reveal(*match_id, seed),
            ServerMessage::Error(error) => {
                self.submitted = None;
                let unwritten = error.detail == ErrorDetail::Other(UNWRITTEN_RATING);
                let internal = error.code == ProtocolErrorCode::InternalError;
                assert!(!internal || unwritten, "{error:?}");
            }
            _ => {}
        }
    }

    fn start(&mut self, started: &MatchStarted) {
        self.queued = false;
        self.sealed
            .insert(started.match_id, started.seed_commitment);
        if started.your_side == SPECTATOR_SIDE {
            assert_eq!(started.board.allies(), []);
            self.watched = Some(started.match_id);
            return;
        }
        let held = self.seat.as_ref().map(|seat| seat.match_id);
        assert!(held.is_none() || started.resumed && held == Some(started.match_id));
        self.seat = Some(Seat {
            match_id: started.match_id,
            side: started.your_side,
            turn: started.turn,
            allies: started.board.allies().to_vec(),
            foes: started.board.foes().to_vec(),
            ordered: false,
        });
    }

    fn accept(&mut self, match_id: u64, turn: u16) {
        let Some(seat) = &mut self.seat else {
            panic!("orders accepted without a seat");
        };
        assert_eq!((match_id, turn), (seat.match_id, seat.turn));
        assert!(!seat.ordered, "orders are accepted once a turn");
        seat.ordered = true;
        if let Some(submit) = self.submitted.take() {
            assert_eq!((submit.match_id, submit.turn), (match_id, turn));
            assert!(seat.allows(&submit), "{submit:?} {:?}", seat.allies);
        }
    }

    fn end(&mut self, ended: &MatchEnded) {
        self.ended = ended.match_id;
        if self.watched == Some(ended.match_id) {
            self.watched = None;
        } else if let Some(seat) = self.seat.take() {
            assert_eq!(seat.match_id, ended.match_id);
        }
    }

    fn reveal(&mut self, match_id: u64, seed: &[u8; SEED_LEN]) {
        assert!(self.revealed.insert(match_id), "a seed is published once");
        let held = self.seat.as_ref().map(|seat| seat.match_id);
        assert_ne!(held, Some(match_id), "a seed is published after the match");
        if let Some(commitment) = self.sealed.get(&match_id) {
            let checked = verify_seed(match_id, seed, commitment);
            assert!(checked.is_ok(), "{checked:?}");
        }
    }
}

impl Seat {
    fn allows(&self, submit: &SubmitOrders) -> bool {
        let orders = submit.orders.as_slice();
        let mut actors: Vec<u8> = orders.iter().map(|order| order.actor).collect();
        actors.sort_unstable();
        actors.dedup();
        let mut standing = self.allies.iter().filter(|ally| ally.hp > 0);
        actors.len() == orders.len()
            && standing.all(|ally| actors.contains(&ally.slot))
            && orders.iter().all(|order| {
                let actor = self.allies.iter().find(|ally| ally.slot == order.actor);
                let standing = actor.filter(|ally| ally.hp > 0);
                match order.kind {
                    ActionKind::Item(item) => item == HERB && order.actor == item_slot(self.side),
                    ActionKind::Skill(FIREBALL) => {
                        standing.is_some_and(|ally| ally.mp >= FIREBALL_COST)
                    }
                    ActionKind::Skill(_) => false,
                    _ => standing.is_some(),
                }
            })
    }
}
