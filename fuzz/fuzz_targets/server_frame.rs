#![no_main]

#[path = "../../tests/common/tables.rs"]
mod tables;

use std::sync::OnceLock;

use libfuzzer_sys::fuzz_target;
use playdqmj1_server::auth::LoginChallenge;
use playdqmj1_server::proto::{
    AuthChallenge, ClientMessage, Incoming, League, ServerName, decode_client_frame,
    encode_client_frame,
};
use playdqmj1_server::rules::LoadedRules;

static SHARED: OnceLock<(ServerName, LoadedRules)> = OnceLock::new();

const CHALLENGE: LoginChallenge = LoginChallenge {
    terms: AuthChallenge {
        nonce: [0x5A; 32],
        expires_at_ms: 1_750_000_030_000,
        pow_difficulty: 4,
    },
    server_time_ms: 1_750_000_000_000,
};

fuzz_target!(|data: &[u8]| {
    let Ok(Incoming::Message(message)) = decode_client_frame(data) else {
        return;
    };
    let mut frame = vec![0; data.len()];
    assert_eq!(encode_client_frame(&message, &mut frame), Ok(data.len()));
    assert_eq!(frame, data);
    let (server_name, rules) = SHARED.get_or_init(|| {
        let name = ServerName::parse("play.example.test").unwrap_or_else(|err| panic!("{err}"));
        let rules = LoadedRules::from_files(tables::synthetic());
        (name, rules.unwrap_or_else(|err| panic!("{err}")))
    });
    let team = match &message {
        ClientMessage::Auth(auth) => {
            let _ = CHALLENGE.verify(server_name, 1_750_000_010_000, auth);
            return;
        }
        ClientMessage::QueueJoin(join) => &join.team,
        ClientMessage::RoomCreate(create) => &create.team,
        ClientMessage::RoomJoin(join) => match &join.team {
            Some(team) => team,
            None => return,
        },
        _ => return,
    };
    let vanilla = rules.admit(League::Vanilla, team);
    let untested = rules.admit(League::Untested, team);
    assert!(vanilla.is_err() || vanilla.ok() == untested.ok());
});
