#![no_main]

use std::sync::OnceLock;

use libfuzzer_sys::fuzz_target;
use playdqmj1_server::auth::AuthChallenge;
use playdqmj1_server::proto::{
    BattleTeamSnapshot, ClientMessage, KeyId, League, Nickname, TeamMonster, decode_client_frame,
};
use playdqmj1_server::pvp::{ActiveMatch, PlayerSeat};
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

fn sample_match() -> Option<ActiveMatch> {
    let m = TeamMonster {
        species_id: 1,
        level: 20,
        max_hp: 200,
        max_mp: 30,
        attack: 90,
        defense: 50,
        agility: 60,
        wisdom: 70,
        resistances: [1; 20],
        evasion_tier: 0,
        crit_denom: 32,
    };
    let team = BattleTeamSnapshot::new(&[m]).ok()?;
    let n0 = Nickname::from_str_checked("P0").ok()?;
    let n1 = Nickname::from_str_checked("P1").ok()?;
    let s0 = PlayerSeat {
        session_id: 1,
        key_id: KeyId([1u8; 16]),
        nickname: n0,
    };
    let s1 = PlayerSeat {
        session_id: 2,
        key_id: KeyId([2u8; 16]),
        nickname: n1,
    };
    Some(ActiveMatch::new(
        1,
        League::Vanilla,
        true,
        (s0, &team),
        (s1, &team),
        false,
        [1, 2, 3, 4],
    ))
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
            ClientMessage::SubmitTurnOrders(orders) => {
                if let Some(mut active) = sample_match() {
                    let _ = active.submit_orders(1, orders, rules);
                    let _ = active.submit_orders(2, orders, rules);
                    if let Ok(br) = rules.battle_rules() {
                        let _ = active.resolve_ready_turn(&br);
                    }
                }
            }
            ClientMessage::Forfeit { .. }
            | ClientMessage::Ping { .. }
            | ClientMessage::QueueLeave
            | ClientMessage::RoomLeave => {}
        }
    }
});
