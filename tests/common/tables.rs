#![allow(
    dead_code,
    reason = "each user of these tables names a different subset of their rows"
)]

pub const HERB: u8 = 1;
pub const FIREBALL: u8 = 1;
pub const FIREBALL_COST: u16 = 3;
pub const UNSUPPORTED: u8 = 2;

const SKILLS: usize = 256;
const UNSUPPORTED_FORMULA: u8 = 250;
const HEALING_FORMULA: u8 = 192;
const SPECIES: [u8; 4] = [0, 1, 2, 3];
const CEILINGS: [u16; 6] = [500, 300, 400, 400, 400, 400];
const OWN_GROUP: u8 = 1;
const GROUP_POINTS: u16 = 100;
const WITS: usize = 5;
const INSTINCTS: usize = 3;
const PATTERN_GROUPS: usize = 2;

struct Skill {
    id: usize,
    formula: u8,
    side: u8,
    cost: i16,
    power: [i16; 4],
    wisdom: [i16; 2],
    element: u8,
    flags: u32,
    cap: u16,
    tension: u16,
    weapon: u16,
    aims: [u8; WITS],
}

const fn imposed(id: usize, formula: u8, side: u8, aim: u8) -> Skill {
    Skill {
        id,
        formula,
        side,
        cost: 0,
        power: [0; 4],
        wisdom: [0; 2],
        element: 0,
        flags: 0x0000_0800,
        cap: u16::MAX,
        tension: 0,
        weapon: 0,
        aims: [aim; WITS],
    }
}

const SUPPORTED: [Skill; 9] = [
    Skill {
        id: 0,
        formula: 0,
        side: 2,
        cost: 0,
        power: [0; 4],
        wisdom: [0; 2],
        element: 0,
        flags: 0x03A1_6F61,
        cap: 9_999,
        tension: 3,
        weapon: 0x1C,
        aims: [138, 139, 140, 141, 141],
    },
    Skill {
        id: FIREBALL as usize,
        formula: 2,
        side: 2,
        cost: FIREBALL_COST.cast_signed(),
        power: [20, 30, 40, 80],
        wisdom: [100, 300],
        element: 1,
        flags: 0x0264_5802,
        cap: 300,
        tension: 1,
        weapon: 0,
        aims: [144, 145, 15, 16, 16],
    },
    Skill {
        flags: 0x0000_0810,
        ..imposed(218, 1, 0, 9)
    },
    imposed(220, 177, 0, 9),
    imposed(233, 0, 1, 10),
    imposed(234, 0, 2, 11),
    imposed(235, 180, 0, 9),
    imposed(244, 189, 1, 8),
    imposed(245, 190, 1, 7),
];

fn halves(record: &mut [u8], offset: usize, values: &[u16]) {
    for (slot, value) in record[offset..].chunks_mut(2).zip(values) {
        slot.copy_from_slice(&value.to_le_bytes());
    }
}

fn catalog(magic: [u8; 4], records: &[Vec<u8>]) -> Vec<u8> {
    let count = u32::try_from(records.len()).unwrap_or(u32::MAX);
    let mut table = magic.to_vec();
    table.extend(count.to_le_bytes());
    table.extend(records.concat());
    table
}

fn skill_tables() -> [Vec<u8>; 2] {
    let mut damage = [UNSUPPORTED_FORMULA, 0, 0, 0, 0, 0, 0, 0].repeat(SKILLS);
    let mut tokugi = vec![0; SKILLS * 40];
    for skill in SUPPORTED {
        damage[skill.id * 8] = skill.formula;
        let record = &mut tokugi[skill.id * 40..][..40];
        record[5] = skill.side;
        halves(record, 2, &[skill.cost.cast_unsigned()]);
        halves(record, 8, &skill.power.map(i16::cast_unsigned));
        halves(record, 16, &skill.wisdom.map(i16::cast_unsigned));
        record[22] = skill.element;
        record[28..32].copy_from_slice(&skill.flags.to_le_bytes());
        halves(record, 32, &[skill.cap, skill.tension, 0, skill.weapon]);
    }
    [damage, tokugi]
}

fn species(library_number: u8) -> Vec<u8> {
    let mut record = vec![0; 136];
    record[0] = library_number;
    record[4] = 1 << 4;
    halves(&mut record, 0x1C, &CEILINGS);
    record[0x40] = OWN_GROUP;
    record[0x44..0x53].fill(0x11);
    record
}

fn recruit(species: u8) -> Vec<u8> {
    let mut record = vec![0; 88];
    record[0] = species;
    record[0x30] = 1;
    record[0x34] = 1;
    record[0x54] = OWN_GROUP;
    record
}

fn skill_group(max_points: u16, taught: u16) -> Vec<u8> {
    let mut record = vec![0; 240];
    halves(&mut record, 2, &[max_points]);
    for tier in 0..10 {
        halves(&mut record, 6 + 4 * tier, &[max_points]);
    }
    halves(&mut record, 0x2C, &[taught]);
    record
}

fn herb() -> Vec<u8> {
    let mut record = vec![0; 92];
    record[1] = 100;
    record[5..7].copy_from_slice(&[30, 40]);
    record
}

fn aims(columns: usize) -> Vec<u8> {
    let mut table = vec![0; SKILLS * columns];
    for skill in SUPPORTED {
        table[skill.id * columns..][..columns].copy_from_slice(&skill.aims[..columns]);
    }
    table
}

pub fn synthetic() -> [Vec<u8>; 16] {
    let [damage, tokugi] = skill_tables();
    let mut damage_items = vec![0; 2 * 8];
    damage_items[usize::from(HERB) * 8] = HEALING_FORMULA;
    let groups = [
        skill_group(0, 0),
        skill_group(GROUP_POINTS, u16::from(FIREBALL)),
    ];
    [
        damage,
        tokugi,
        damage_items,
        catalog(*b"ITEM", &[vec![0; 92], herb()]),
        catalog(*b"EKT\0", &SPECIES.map(species)),
        catalog(*b"BEPT", &SPECIES.map(recruit)),
        vec![0; 32 * 99],
        catalog(*b"SKIL", &groups),
        vec![0; 24],
        vec![0; SKILLS],
        vec![0; SKILLS * 8],
        vec![0; 2_560],
        vec![0xFF; PATTERN_GROUPS * 240],
        aims(WITS),
        aims(INSTINCTS),
        vec![0; 32],
    ]
}
