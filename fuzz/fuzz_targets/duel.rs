use playdqmj1_server::auth::Player;
use playdqmj1_server::proto::{
    BattleTeamSnapshot, ClientMessage, KeyId, League, MAX_FRAME_LEN, Nickname, ServerMessage,
    SignatureAlgorithm, SubmitTurnOrders, TeamMonster, decode_client_frame, decode_server_frame,
    encode_server_frame,
};
use playdqmj1_server::pvp::{ActiveMatch, PlayerSeat, SessionId};
use playdqmj1_server::rules::LoadedRules;

const SESSIONS: [SessionId; 2] = [1, 2];

pub fn team() -> Option<BattleTeamSnapshot> {
    let monster = |agility| TeamMonster {
        species_id: 1,
        level: 20,
        max_hp: 200,
        max_mp: 30,
        attack: 90,
        defense: 50,
        agility,
        wisdom: 70,
        resistances: [1; 20],
        evasion_tier: 0,
        crit_denom: 32,
    };
    BattleTeamSnapshot::new(&[monster(60), monster(50), monster(40)]).ok()
}

fn start() -> Option<ActiveMatch> {
    let team = team()?;
    let nickname = Nickname::from_str_checked("P").ok()?;
    let [first, second] = [1, 2].map(|seed| PlayerSeat {
        session_id: SESSIONS[usize::from(seed) - 1],
        player: Player {
            key_id: KeyId([seed; 16]),
            public_key: [seed; 32],
            alg: SignatureAlgorithm::Ed25519,
            nickname,
        },
    });
    Some(ActiveMatch::new(
        1,
        League::Vanilla,
        true,
        (first, &team),
        (second, &team),
        false,
        [1, 2, 3, 4],
    ))
}

fn orders(
    active: &ActiveMatch,
    side: usize,
    bytes: &mut impl Iterator<Item = u8>,
) -> Option<SubmitTurnOrders> {
    let slots = 4 * side..4 * side + 3;
    let actions: Vec<[u8; 4]> = slots
        .filter(|&slot| active.state.combatants[slot].is_alive())
        .map_while(|slot| {
            let kind = bytes.next()? % 5;
            let argument = if kind < 3 { 0 } else { bytes.next()? };
            Some([u8::try_from(slot).ok()?, bytes.next()? % 8, kind, argument])
        })
        .collect();
    let mut body = active.match_id.to_le_bytes().to_vec();
    body.extend(active.state.turn.to_le_bytes());
    body.push(u8::try_from(actions.len()).ok()?);
    body.extend(actions.concat());
    let mut frame = b"DQMP\x01\x07".to_vec();
    frame.extend(u16::try_from(body.len()).ok()?.to_le_bytes());
    frame.extend(body);
    match decode_client_frame(&frame) {
        Ok(ClientMessage::SubmitTurnOrders(orders)) => Some(orders),
        _ => None,
    }
}

fn encoded(message: &ServerMessage) -> Vec<u8> {
    let mut frame = vec![0u8; MAX_FRAME_LEN];
    let length = encode_server_frame(message, &mut frame).unwrap_or(0);
    frame.truncate(length);
    frame
}

pub fn play(rules: &LoadedRules, data: &[u8]) {
    let (Some(mut active), Ok(battle)) = (start(), rules.battle_rules()) else {
        return;
    };
    let mut bytes = data.iter().copied();
    while bytes.len() > 0 {
        let turn = active.state.turn;
        for (side, session) in SESSIONS.into_iter().enumerate() {
            if let Some(orders) = orders(&active, side, &mut bytes) {
                let _ = active.submit_orders(session, orders, rules);
            }
        }
        if let Ok(Some(outcome)) = active.resolve_ready_turn(&battle) {
            assert_eq!(outcome.resolved.summary.turn, turn + 1);
            let frame = encoded(&ServerMessage::TurnResolved(outcome.resolved));
            assert!(!frame.is_empty());
            assert_eq!(
                decode_server_frame(&frame).map(|decoded| encoded(&decoded)),
                Ok(frame)
            );
            if outcome.finished.is_some() {
                return;
            }
        }
        for session in SESSIONS {
            active.clear_pending_for(session);
        }
    }
}
