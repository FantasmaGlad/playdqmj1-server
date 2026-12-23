use std::collections::BTreeMap;

use playdqmj1_core::proto::{KeyId, SignatureAlgorithm};

use super::*;
use crate::net::limits::ConnectionLimiter;
use crate::storage::PlayerUpsert;
use crate::storage::players::record_login;
use crate::storage::schema::configure_and_migrate;

const RETENTION_DAYS: i64 = 5;
const HOUR_SECS: i64 = 3_600;
const EPOCH: i64 = 1_800_000_000;
const PLAYERS: u8 = 40;
const WRONG_CLOCKS: [i64; 6] = [0, 366, -400, 14_600, -3, 3];

struct World {
    conn: Connection,
    retention: Retention,
    totals: LeagueTotals,
    expiry: Expiry,
    start: Instant,
    hour: i64,
    wrong_by_days: i64,
    refused: u32,
    logins: BTreeMap<u8, i64>,
}

impl World {
    fn new() -> Result<Self, ServerError> {
        let conn = Connection::open_in_memory()?;
        configure_and_migrate(&conn, 4_096)?;
        let retention = Retention::default();
        retention.track(ConnectionLimiter::new(1, 1, 1));
        let start = Instant::now();
        Ok(Self {
            totals: LeagueTotals::load(&conn)?,
            conn,
            retention,
            expiry: new_expiry(start),
            start,
            hour: 0,
            wrong_by_days: 0,
            refused: 0,
            logins: BTreeMap::new(),
        })
    }

    fn now(&self) -> Instant {
        self.start + Duration::from_secs((self.hour * HOUR_SECS).unsigned_abs())
    }

    fn date(&self) -> i64 {
        EPOCH + self.hour * HOUR_SECS + self.wrong_by_days * DAY_SECS
    }

    fn restart(&mut self) {
        self.expiry = new_expiry(self.now());
    }

    fn log_in(&mut self, player: u8) -> Result<(), ServerError> {
        let login = PlayerUpsert {
            key_id: KeyId([player; KEY_ID_LEN]),
            public_key: [player; 32],
            alg: SignatureAlgorithm::Ed25519,
            nickname: "P".into(),
            seen_at_s: self.date().unsigned_abs(),
        };
        let mut tx = self.conn.transaction()?;
        let sp = tx.savepoint()?;
        record_login(&sp, &login)?;
        sp.commit()?;
        tx.commit()?;
        self.logins.insert(player, self.hour);
        Ok(())
    }

    fn pass(&mut self) -> Result<(), ServerError> {
        let clock = (self.now(), self.date());
        while self.expiry.due() <= clock.0 {
            let (conn, totals) = (&mut self.conn, &mut self.totals);
            let step = self.expiry.advance(conn, &self.retention, totals, clock)?;
            self.refused += u32::from(step == Step::Refused);
        }
        self.hour += 1;
        Ok(())
    }

    fn remaining(&self) -> Result<Vec<u8>, ServerError> {
        Ok(self
            .conn
            .prepare("SELECT key_id FROM players ORDER BY key_id")?
            .query_map([], |row| Ok(row.get::<_, [u8; KEY_ID_LEN]>(0)?[0]))?
            .collect::<Result<_, _>>()?)
    }

    fn assert_no_early_erasure(&self) -> Result<(), ServerError> {
        let remaining = self.remaining()?;
        for (player, login) in &self.logins {
            let absent_for = self.hour - login;
            assert!(
                remaining.contains(player) || absent_for >= RETENTION_DAYS * 24,
                "player {player} erased after {absent_for} hours, hour {}",
                self.hour
            );
        }
        Ok(())
    }
}

fn new_expiry(now: Instant) -> Expiry {
    let days = Duration::from_hours(24 * RETENTION_DAYS.unsigned_abs());
    Expiry::new(days, Duration::from_secs(1), now)
}

fn draws(mut state: u64) -> impl FnMut(u64) -> u64 {
    move |bound| {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        state % bound
    }
}

#[test]
fn no_clock_erases_a_player_early_nor_keeps_it_forever() -> Result<(), ServerError> {
    let (mut erased, mut refused) = (0, 0);
    for seed in 1..=20_u64 {
        let mut draw = draws(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15));
        let mut world = World::new()?;
        for _ in 0..90 * 24 {
            if draw(60) == 0 {
                let clock = usize::try_from(draw(WRONG_CLOCKS.len() as u64)).unwrap_or(0);
                world.wrong_by_days = WRONG_CLOCKS[clock];
            }
            if draw(40) == 0 {
                world.hour += i64::try_from(draw(4 * 24)).unwrap_or(0);
                world.restart();
            }
            let active = u8::try_from(draw(u64::from(PLAYERS))).unwrap_or(0);
            if u64::from(active) % 4 == world.hour.unsigned_abs() / 200 % 4 {
                world.log_in(active)?;
            }
            world.pass()?;
            world.assert_no_early_erasure()?;
        }
        world.wrong_by_days = 0;
        world.log_in(0)?;
        for _ in 0..(2 * RETENTION_DAYS + 5) * 24 {
            world.pass()?;
            world.assert_no_early_erasure()?;
        }
        assert_eq!(world.remaining()?, Vec::<u8>::new());
        erased += world.logins.len();
        refused += world.refused;
    }
    assert!(erased > 0 && refused > 0);
    Ok(())
}

#[test]
fn a_server_off_for_months_starts_again_by_itself() -> Result<(), ServerError> {
    let mut world = World::new()?;
    world.log_in(1)?;
    for _ in 0..4 * 24 {
        world.pass()?;
    }
    world.log_in(2)?;
    world.hour += 100 * 24;
    world.restart();
    for _ in 0..24 {
        world.pass()?;
        assert_eq!(world.remaining()?, [1, 2]);
    }
    assert_eq!(world.refused, 24);
    for _ in 0..=RETENTION_DAYS * 24 {
        world.pass()?;
    }
    assert_eq!(world.refused, 24);
    assert_eq!(world.remaining()?, Vec::<u8>::new());
    Ok(())
}
