mod common;

use common::client::Client;
use common::tables::{FIREBALL, FIREBALL_COST, HERB};
use common::{Folder, TestResult, member, rules, start};
use playdqmj1_core::proto::{
    Board, ClientMessage, DigestKey, Events, League, MatchEndReason, OrderList, ProtocolErrorCode,
    SEED_LEN, ShownEvent, SubmitOrders, TURN_DIGEST_LEN, Team, seed_turn, turn_digest, verify_seed,
};
use playdqmj1_core::sim::{
    ActionKind, BattleLog, BattleMode, BattleOrder, BattlePrng, BattleState, Inventory, ItemStack,
    item_slot, resolve_turn,
};
use playdqmj1_server::pvp::{Battle, MatchSecrets};
use playdqmj1_server::{LoadedRules, StorageLocation};

struct Dice(u64);

impl Dice {
    fn below(&mut self, sides: usize) -> usize {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        usize::try_from(self.0 % sides as u64).unwrap_or(0)
    }
}

fn choose(board: &Board, side: u8, herbs: &mut u8, dice: &mut Dice) -> Vec<BattleOrder> {
    let foes: Vec<u8> = board
        .foes()
        .iter()
        .filter(|foe| foe.alive)
        .map(|foe| foe.slot)
        .collect();
    let mut orders = Vec::new();
    for ally in board.allies().iter().filter(|ally| ally.hp > 0) {
        let foe = foes[dice.below(foes.len())];
        let (target, kind) = match dice.below(5) {
            0 => (ally.slot, ActionKind::Defend),
            1 => (ally.slot, ActionKind::PsycheUp),
            2 if ally.mp >= FIREBALL_COST => (foe, ActionKind::Skill(FIREBALL)),
            _ => (foe, ActionKind::Attack),
        };
        let actor = ally.slot;
        orders.push(BattleOrder {
            actor,
            target,
            kind,
        });
    }
    if *herbs > 0 && dice.below(3) == 0 {
        *herbs -= 1;
        orders.push(BattleOrder {
            actor: item_slot(side),
            target: board.allies()[0].slot,
            kind: ActionKind::Item(HERB),
        });
    }
    orders
}

struct PlayedTurn {
    orders: [Vec<BattleOrder>; 2],
    digest: [u8; TURN_DIGEST_LEN],
    boards: [Board; 3],
    events: [Vec<ShownEvent>; 3],
}

fn replay(
    rules: &LoadedRules,
    teams: &[Team; 2],
    match_id: u64,
    seed: [u8; SEED_LEN],
    played: &[PlayedTurn],
) -> TestResult<BattleState> {
    const KEY: DigestKey = DigestKey([0x5C; 32]);
    let rosters = [
        rules.admit(League::Untested, &teams[0])?,
        rules.admit(League::Untested, &teams[1])?,
    ];
    let [first, second] = &rosters;
    let sides = [first.spec(), second.spec()];
    let mut state = BattleState::start(BattleMode::WifiSynced, BattlePrng::default(), sides)?;
    let secrets = MatchSecrets::new(seed, KEY);
    let mut battle = Battle::start(match_id, secrets, [first, second])?;
    let battle_rules = rules.battle()?;
    let mut log = BattleLog::new();
    for turn in played {
        for (side, orders) in turn.orders.iter().enumerate() {
            let orders = OrderList::new(orders)?;
            let submitted = battle.submit(side, battle.turn(), orders, &battle_rules);
            submitted.map_err(|refusal| format!("{refusal:?}"))?;
        }
        seed_turn(&mut state, match_id, &seed);
        let summary = resolve_turn(&mut state, &turn.orders.concat(), &battle_rules, &mut log)?;
        for (side, events) in (0..).zip(&turn.events) {
            let shown: Vec<_> = Events::new(log.as_slice(), side)?.iter().collect();
            assert_eq!(shown, *events);
        }
        let digest = |key| turn_digest(&key, match_id, summary.turn, summary.digest);
        let resolved = battle.resolve(&battle_rules, &mut log)?.ok_or("orders")?;
        assert_eq!(resolved.digest, digest(KEY));
        assert_ne!(turn.digest, digest(DigestKey(seed)));
        for (viewer, board) in [Some(0), Some(1), None].into_iter().zip(&turn.boards) {
            assert_eq!(battle.board(viewer)?, *board);
        }
    }
    Ok(state)
}

#[tokio::test]
async fn the_published_seed_and_the_orders_replay_every_turn() -> TestResult {
    let folder = Folder::new()?;
    let storage = StorageLocation::File(folder.database());
    let server = start(|config| config.storage = storage).await?;
    let mut games = Vec::new();
    let addr = server.local_addr();
    let rules = rules()?;
    for seed in 1..=4 {
        let mut dice = Dice(0x9E37_79B9_7F4A_7C15_u64.wrapping_mul(u64::from(seed)));
        let mut herbs = [3; 2];
        let stock = Inventory::new(&[ItemStack {
            item_id: HERB,
            count: herbs[0],
        }])?;
        let teams = [
            Team::new(&[member([90, 60, 40, 50]), member([70, 80, 30, 70])], stock)?,
            Team::new(&[member([80, 70, 35, 60]), member([75, 75, 45, 55])], stock)?,
        ];
        let mut host = Client::connect(addr, 2 * seed).await?;
        let mut guest = Client::connect(addr, 2 * seed + 1).await?;
        let code = host.create_room(true, teams[0]).await?;
        let mut witness = Client::connect(addr, 100 + seed).await?;
        witness.join_room(code, None).await?;
        witness.room_created().await?;
        guest.join_room(code, Some(teams[1])).await?;
        let started = host.started().await?;
        witness.started().await?;
        let mut boards = [started.board, guest.started().await?.board];
        let mut played = Vec::new();
        loop {
            let turn = u16::try_from(played.len())?;
            let mut plan = [Vec::new(), Vec::new()];
            for (side, player) in [(0u8, &mut host), (1, &mut guest)] {
                let at = usize::from(side);
                let orders = choose(&boards[at], side, &mut herbs[at], &mut dice);
                let submit = SubmitOrders {
                    match_id: started.match_id,
                    turn,
                    orders: OrderList::new(&orders)?,
                };
                player.give(&ClientMessage::SubmitOrders(submit)).await?;
                plan[at] = orders;
            }
            let (seen, other) = (host.turn().await?, guest.turn().await?);
            let shown = witness.turn().await?;
            boards = [seen.board, other.board];
            assert_eq!([other.digest, shown.digest], [seen.digest; 2]);
            let over = seen.next_deadline_ms.is_none();
            played.push(PlayedTurn {
                orders: plan,
                digest: seen.digest,
                boards: [seen.board, other.board, shown.board],
                events: [seen.events, other.events, shown.events],
            });
            if over {
                break;
            }
        }
        let end = host.ended().await?;
        assert_eq!(end.reason, MatchEndReason::Knockout);
        assert_eq!(usize::from(end.turns), played.len());
        host.send(&ClientMessage::RoomLeave).await?;
        for client in [&mut guest, &mut witness] {
            assert_eq!(client.ended().await?, end);
        }
        assert_eq!(witness.error().await?.code, ProtocolErrorCode::RoomNotFound);
        games.push((started, teams, played, end));
    }
    server.shutdown().await?;
    let matches: Vec<_> = games.iter().map(|game| game.0.match_id).collect();
    let seeds = folder.published_seeds(&matches).await?;
    for ((started, teams, played, end), seed) in games.iter().zip(seeds) {
        verify_seed(started.match_id, &seed, &started.seed_commitment)?;
        let state = replay(&rules, teams, started.match_id, seed, played)?;
        assert_eq!(state.winner(), end.winner);
    }
    Ok(())
}
