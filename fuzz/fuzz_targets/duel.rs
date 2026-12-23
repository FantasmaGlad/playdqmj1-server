use playdqmj1_server::proto::{OrderList, Team, TeamMember};
use playdqmj1_server::sim::{
    ActionKind, BattleOrder, FighterStats, Inventory, ItemStack, MonsterOrigin, SkillGroup,
};

pub fn team(agility: u16, herbs: u8) -> Team {
    let member = |agility| {
        let mut origin = MonsterOrigin {
            species_id: 1,
            level: 20,
            ..MonsterOrigin::default()
        };
        origin.skill_groups[0] = SkillGroup {
            group: 1,
            points: 100,
        };
        TeamMember {
            origin,
            stats: FighterStats::from_array([200, 30, 90, 50, agility, 70]),
            ..TeamMember::default()
        }
    };
    let herbs = ItemStack {
        item_id: 1,
        count: herbs,
    };
    let stock = if herbs.count > 0 { &[herbs][..] } else { &[] };
    let items = Inventory::new(stock).unwrap_or_default();
    Team::new(&[agility + 20, agility + 10, agility].map(member), items)
        .unwrap_or_else(|err| panic!("{err}"))
}

fn kind(bytes: &mut impl Iterator<Item = u8>) -> Option<ActionKind> {
    Some(match bytes.next()? {
        0..=99 => ActionKind::Attack,
        100..=139 => ActionKind::Defend,
        140..=169 => ActionKind::PsycheUp,
        170..=239 => ActionKind::Skill(1),
        _ => ActionKind::Skill(bytes.next()?),
    })
}

pub fn orders(bytes: &mut impl Iterator<Item = u8>, standing: &[u8]) -> Option<OrderList> {
    let mode = bytes.next()?;
    let mut orders = Vec::new();
    for &slot in standing {
        let packed = bytes.next()?;
        let actor = if mode < 32 { packed & 7 } else { slot };
        if packed < 224 {
            orders.push(BattleOrder {
                actor,
                target: (packed >> 3) & 7,
                kind: kind(bytes)?,
            });
        }
    }
    if mode.is_multiple_of(4) {
        orders.push(BattleOrder {
            actor: 3 + (mode & 4),
            target: bytes.next()? & 7,
            kind: ActionKind::Item(1),
        });
    }
    OrderList::new(&orders).ok()
}
