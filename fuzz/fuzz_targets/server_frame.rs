#![no_main]

mod duel;

use std::sync::OnceLock;

use libfuzzer_sys::fuzz_target;
use playdqmj1_server::auth::AuthChallenge;
use playdqmj1_server::proto::{ClientMessage, League, decode_client_frame};
use playdqmj1_server::rules::LoadedRules;

static RULES: OnceLock<LoadedRules> = OnceLock::new();

fn shared_rules() -> Option<&'static LoadedRules> {
    if let Some(rules) = RULES.get() {
        return Some(rules);
    }
    let built = LoadedRules::synthetic().ok()?;
    let _ = RULES.set(built);
    RULES.get()
}

fuzz_target!(|data: &[u8]| {
    let Some(rules) = shared_rules() else {
        return;
    };
    let challenge = AuthChallenge {
        nonce: [0x5Au8; 32],
        server_time_s: 1_750_000_000,
        expires_at_s: 1_750_000_030,
        pow_difficulty: 4,
    };
    if let Ok(msg) = decode_client_frame(data) {
        match msg {
            ClientMessage::Auth(auth) => {
                let _ = challenge.verify_response(1_750_000_010, &auth);
            }
            ClientMessage::QueueJoin(q) => {
                let _ = rules.validate_team(q.league, &q.team);
            }
            ClientMessage::RoomCreate(c) => {
                let _ = rules.validate_team(c.league, &c.team);
            }
            ClientMessage::RoomJoin(j) => {
                if let Some(team) = j.team {
                    let _ = rules.validate_team(League::Vanilla, &team);
                }
            }
            ClientMessage::SubmitTurnOrders(_)
            | ClientMessage::Forfeit { .. }
            | ClientMessage::Ping { .. }
            | ClientMessage::QueueLeave
            | ClientMessage::RoomLeave => {}
        }
    }
    duel::play(rules, data);
});
