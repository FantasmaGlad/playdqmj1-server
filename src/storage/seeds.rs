use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::fmt;
use std::sync::{Mutex, MutexGuard};
use std::time::{Duration, Instant};

use playdqmj1_core::proto::SEED_LEN;
use sha2::{Digest, Sha256};

use crate::auth::{fill_random_bytes, unix_timestamp_secs};
use crate::error::ServerError;
use crate::integrity::Integrity;

const LABEL: &[u8; 28] = b"playdqmj1-server match seed ";
const KEY_LEN: usize = 32;
const HOUR: Duration = Duration::from_hours(1);
const KEPT_SECRET: Duration = Duration::from_hours(24);
const NUMBERS_EPOCH_S: u64 = 1_767_225_600;
const SLOT_BITS: u32 = 31;
const DATED_SLOTS: u32 = (1 << SLOT_BITS) - (1 << 24);
const COUNT_BITS: u32 = 21;
const COUNT_LIMIT: u32 = 1 << COUNT_BITS;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MatchOrigin {
    Queue,
    Room,
}

#[derive(Debug, Clone, Copy)]
pub struct LongestPlay {
    pub queue: Duration,
    pub room: Duration,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) struct SeedKey {
    pub secret: [u8; KEY_LEN],
    pub public_from_s: u64,
}

pub(super) type KeyPair = [SeedKey; 2];
pub(super) type SlotKeys = (u32, KeyPair);

pub(super) struct FormerService {
    pub served_s: u64,
    pub keys: BTreeMap<u32, KeyPair>,
}

pub struct SeedKeys {
    integrity: Integrity,
    ring: Mutex<Ring>,
}

struct Ring {
    opened: Instant,
    served_s: u64,
    longest: LongestPlay,
    keys: BTreeMap<u32, KeyPair>,
    unwritten: BTreeSet<u32>,
    hours: VecDeque<Hour>,
}

#[derive(Clone, Copy)]
struct Hour {
    slot: u32,
    pair: KeyPair,
    last_start: Instant,
    started: [u32; 2],
}

impl fmt::Debug for SeedKeys {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("SeedKeys(..)")
    }
}

impl SeedKeys {
    pub(super) fn open(
        former: FormerService,
        longest: LongestPlay,
        now: Instant,
    ) -> Result<Self, ServerError> {
        let ring = Ring {
            opened: now,
            served_s: former.served_s,
            longest,
            keys: former.keys,
            unwritten: BTreeSet::new(),
            hours: VecDeque::new(),
        };
        let keys = Self {
            integrity: Integrity::default(),
            ring: Mutex::new(ring),
        };
        keys.prepare(now)?;
        Ok(keys)
    }

    pub fn start_match(
        &self,
        origin: MatchOrigin,
        now: Instant,
    ) -> Result<(u64, [u8; SEED_LEN]), ServerError> {
        let mut ring = self.ring()?;
        let hour = ring.current_hour(now)?;
        let kind = usize::from(origin == MatchOrigin::Room);
        let count = &mut hour.started[kind];
        let below = u64::from(*count) << 1 | u64::from(origin == MatchOrigin::Room);
        let match_id = first_match_of(hour.slot) | below;
        *count += 1;
        Ok((match_id, seed_of(&hour.pair[kind].secret, match_id)))
    }

    pub fn published(
        &self,
        match_id: u64,
        now: Instant,
    ) -> Result<Option<[u8; SEED_LEN]>, ServerError> {
        let Ok(slot) = u32::try_from(match_id >> (COUNT_BITS + 1)) else {
            return Ok(None);
        };
        let ring = self.ring()?;
        let key = ring
            .keys
            .get(&slot)
            .map(|pair| pair[usize::from(match_id % 2 == 1)]);
        let public = key.filter(|key| key.public_from_s <= ring.served(now).as_secs());
        Ok(public.map(|key| seed_of(&key.secret, match_id)))
    }

    pub(super) fn prepare(&self, now: Instant) -> Result<(), ServerError> {
        let mut ring = self.ring()?;
        let last_start = ring.current_hour(now)?.last_start;
        if ring.hours.len() < 2 {
            ring.draw(last_start + HOUR)?;
        }
        Ok(())
    }

    pub(super) fn served_s(&self, now: Instant) -> Result<u64, ServerError> {
        Ok(self.ring()?.served(now).as_secs())
    }

    pub(super) fn unwritten(&self) -> Result<Vec<SlotKeys>, ServerError> {
        let ring = self.ring()?;
        let slots = ring.unwritten.iter();
        let pairs = slots.filter_map(|&slot| Some((slot, *ring.keys.get(&slot)?)));
        Ok(pairs.collect())
    }

    pub(super) fn confirm_written(&self, pairs: &[SlotKeys]) -> Result<(), ServerError> {
        let mut ring = self.ring()?;
        for (slot, _) in pairs {
            ring.unwritten.remove(slot);
        }
        Ok(())
    }

    fn ring(&self) -> Result<MutexGuard<'_, Ring>, ServerError> {
        self.integrity.lock(&self.ring)
    }
}

impl Ring {
    fn served(&self, now: Instant) -> Duration {
        let elapsed = now.saturating_duration_since(self.opened);
        Duration::from_secs(self.served_s).saturating_add(elapsed)
    }

    fn current_hour(&mut self, now: Instant) -> Result<&mut Hour, ServerError> {
        let over = |hour: &mut Hour| hour.last_start < now || hour.started.contains(&COUNT_LIMIT);
        while self.hours.pop_front_if(over).is_some() {}
        if self.hours.is_empty() {
            self.draw(now + HOUR)?;
        }
        Ok(&mut self.hours[0])
    }

    fn draw(&mut self, last_start: Instant) -> Result<(), ServerError> {
        let slot = self.next_slot()?;
        let mut pair = [self.longest.queue, self.longest.room].map(|play| SeedKey {
            secret: [0; KEY_LEN],
            public_from_s: whole_secs_above(self.served(last_start) + play + KEPT_SECRET),
        });
        for key in &mut pair {
            fill_random_bytes(&mut key.secret)?;
        }
        self.keys.insert(slot, pair);
        self.unwritten.insert(slot);
        self.hours.push_back(Hour {
            slot,
            pair,
            last_start,
            started: [0; 2],
        });
        Ok(())
    }

    fn next_slot(&self) -> Result<u32, ServerError> {
        let after_last = self.keys.last_key_value().map_or(1, |(slot, _)| slot + 1);
        let dated = unix_timestamp_secs().checked_sub(NUMBERS_EPOCH_S);
        let dated = dated.and_then(|seconds| u32::try_from(seconds).ok());
        let dated = dated.filter(|&slot| slot < DATED_SLOTS).unwrap_or(0);
        let slot = after_last.max(dated);
        if slot >> SLOT_BITS != 0 {
            return Err(ServerError::Config("no match number left".to_owned()));
        }
        Ok(slot)
    }
}

#[cfg(test)]
impl SeedKeys {
    pub(super) fn numbered(longest: LongestPlay, now: Instant) -> Result<Self, ServerError> {
        let spent = SeedKey {
            secret: [0; KEY_LEN],
            public_from_s: u64::MAX,
        };
        let former = FormerService {
            served_s: 0,
            keys: BTreeMap::from([(DATED_SLOTS, [spent; 2])]),
        };
        Self::open(former, longest, now)
    }
}

pub(super) fn first_match_of(slot: u32) -> u64 {
    u64::from(slot) << (COUNT_BITS + 1)
}

fn whole_secs_above(served: Duration) -> u64 {
    served.as_secs() + u64::from(served.subsec_nanos() > 0)
}

fn seed_of(secret: &[u8; KEY_LEN], match_id: u64) -> [u8; SEED_LEN] {
    let mut hash = Sha256::new();
    hash.update(LABEL);
    hash.update(secret);
    hash.update(match_id.to_le_bytes());
    hash.finalize().into()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::integrity::{abandon, journal_of};

    const ALMOST_A_DAY: Duration = Duration::from_secs(86_399);
    const DAY: Duration = Duration::from_hours(24);
    const SECOND: Duration = Duration::from_secs(1);
    const LONGEST: LongestPlay = LongestPlay {
        queue: Duration::from_mins(150),
        room: Duration::from_mins(2_416),
    };
    const ORIGINS: [(MatchOrigin, Duration); 2] = [
        (MatchOrigin::Queue, LONGEST.queue),
        (MatchOrigin::Room, LONGEST.room),
    ];

    fn after(served_s: u64) -> FormerService {
        FormerService {
            served_s,
            keys: BTreeMap::new(),
        }
    }

    const fn slot_of(match_id: u64) -> u64 {
        match_id >> 22
    }

    #[test]
    fn a_seed_is_public_a_day_after_the_longest_match_and_not_before() -> Result<(), ServerError> {
        for delay in [Duration::ZERO, Duration::from_millis(1), HOUR / 2, HOUR] {
            let opened = Instant::now();
            let keys = SeedKeys::open(after(1_000), LONGEST, opened)?;
            for (origin, longest) in ORIGINS {
                let (match_id, seed) = keys.start_match(origin, opened + delay)?;
                let public = opened + HOUR + longest + DAY;
                for wait in [delay, HOUR + longest + ALMOST_A_DAY] {
                    let early = keys.published(match_id, opened + wait)?;
                    assert_eq!(early, None, "{origin:?} {wait:?}");
                }
                assert_eq!(keys.published(match_id, public)?, Some(seed));
            }
        }
        Ok(())
    }

    #[test]
    fn a_key_drawn_within_a_second_is_dated_after_it() -> Result<(), ServerError> {
        let opened = Instant::now();
        let keys = SeedKeys::open(after(0), LONGEST, opened)?;
        let drawn = 6 * HOUR + Duration::from_millis(1);
        let (match_id, seed) = keys.start_match(MatchOrigin::Queue, opened + drawn)?;
        let public = drawn + HOUR + LONGEST.queue + DAY;
        assert_eq!(keys.published(match_id, opened + public)?, None);
        let whole = opened + 7 * HOUR + LONGEST.queue + DAY + SECOND;
        assert_eq!(keys.published(match_id, whole)?, Some(seed));
        Ok(())
    }

    #[test]
    fn no_key_serves_after_its_hour() -> Result<(), ServerError> {
        let opened = Instant::now();
        let keys = SeedKeys::open(after(0), LONGEST, opened)?;
        let start = |wait| -> Result<u64, ServerError> {
            let (match_id, _) = keys.start_match(MatchOrigin::Queue, opened + wait)?;
            Ok(slot_of(match_id))
        };
        let instant = Duration::from_nanos(1);
        let first = start(Duration::ZERO)?;
        assert_eq!(start(HOUR)?, first);
        assert_eq!(start(HOUR + instant)?, first + 1);
        assert_eq!(start(2 * HOUR)?, first + 1);
        let late = start(7 * HOUR)?;
        assert!(late > first + 1);
        assert_eq!(start(8 * HOUR)?, late);
        assert!(start(8 * HOUR + instant)? > late);
        Ok(())
    }

    #[test]
    fn a_full_hour_leaves_its_place_to_the_next_one() -> Result<(), ServerError> {
        for (kind, (origin, longest)) in ORIGINS.into_iter().enumerate() {
            let opened = Instant::now();
            let keys = SeedKeys::open(after(0), LONGEST, opened)?;
            let (first, _) = keys.start_match(origin, opened)?;
            keys.ring()?.hours[0].started[kind] = COUNT_LIMIT - 1;
            let (last, _) = keys.start_match(origin, opened)?;
            assert_eq!(slot_of(last), slot_of(first));
            let (next, seed) = keys.start_match(origin, opened)?;
            assert_eq!(slot_of(next), slot_of(last) + 1);
            keys.prepare(opened)?;
            assert_eq!(keys.ring()?.hours.len(), 2);
            let early = 2 * HOUR + longest + ALMOST_A_DAY;
            assert_eq!(keys.published(next, opened + early)?, None);
            assert_eq!(keys.published(next, opened + early + SECOND)?, Some(seed));
        }
        Ok(())
    }

    #[test]
    fn a_number_tells_the_time_of_its_key_and_stays_exact_in_json() -> Result<(), ServerError> {
        let opened = Instant::now();
        let before = unix_timestamp_secs();
        let keys = SeedKeys::open(after(0), LONGEST, opened)?;
        let mut numbers = BTreeSet::new();
        for _ in 0..3 {
            for (origin, _) in ORIGINS {
                let (match_id, _) = keys.start_match(origin, opened)?;
                let drawn_at = slot_of(match_id) + 1_767_225_600;
                assert!((before..=unix_timestamp_secs()).contains(&drawn_at));
                assert!(numbers.insert(match_id));
            }
        }
        let largest = u64::from(u32::MAX >> 1) << 22 | u64::from(COUNT_LIMIT - 1) << 1 | 1;
        assert_eq!(largest, (1 << 53) - 1);
        Ok(())
    }

    #[test]
    fn a_service_never_takes_the_keys_or_the_numbers_of_a_former_one() -> Result<(), ServerError> {
        let opened = Instant::now();
        let mut slots = BTreeSet::new();
        let mut secrets = BTreeSet::new();
        let mut kept = BTreeMap::new();
        for _ in 0..3 {
            let former = FormerService {
                served_s: 5,
                keys: kept,
            };
            let keys = SeedKeys::open(former, LONGEST, opened)?;
            let (match_id, _) = keys.start_match(MatchOrigin::Queue, opened)?;
            assert!(slots.insert(slot_of(match_id)));
            for (_, pair) in keys.unwritten()? {
                assert!(pair.iter().all(|key| secrets.insert(key.secret)));
            }
            kept = keys.ring()?.keys.clone();
        }
        assert_eq!((kept.len(), secrets.len()), (6, 12));
        for _ in 0..2 {
            for (_, pair) in SeedKeys::open(after(0), LONGEST, opened)?.unwritten()? {
                assert!(pair.iter().all(|key| secrets.insert(key.secret)));
            }
        }
        Ok(())
    }

    #[test]
    fn other_settings_leave_the_dates_of_the_former_keys() -> Result<(), ServerError> {
        let opened = Instant::now();
        let former = SeedKeys::open(after(0), LONGEST, opened)?;
        let (match_id, seed) = former.start_match(MatchOrigin::Room, opened + HOUR)?;
        let stop = 2 * HOUR;
        let kept = FormerService {
            served_s: former.served_s(opened + stop)?,
            keys: former.ring()?.keys.clone(),
        };
        let shorter = LongestPlay {
            queue: SECOND,
            room: SECOND,
        };
        let reopened = SeedKeys::open(kept, shorter, opened + stop)?;
        let early = HOUR + LONGEST.room + ALMOST_A_DAY;
        assert_eq!(reopened.published(match_id, opened + early)?, None);
        assert_eq!(
            reopened.published(match_id, opened + early + SECOND)?,
            Some(seed)
        );
        Ok(())
    }

    #[test]
    fn numbers_run_out_rather_than_come_back() -> Result<(), ServerError> {
        let key = SeedKey {
            secret: [1; KEY_LEN],
            public_from_s: 0,
        };
        let open_after = |last| {
            let former = FormerService {
                served_s: 0,
                keys: BTreeMap::from([(last, [key; 2])]),
            };
            SeedKeys::open(former, LONGEST, Instant::now())
        };
        let drawn = open_after(DATED_SLOTS + 5)?.unwritten()?;
        assert_eq!(drawn[0].0, DATED_SLOTS + 6);
        assert!(open_after(u32::MAX >> 1).is_err());
        Ok(())
    }

    #[test]
    fn the_derivation_of_a_seed_is_fixed() {
        let secret = std::array::from_fn(|at| at.to_le_bytes()[0]);
        let expected = [
            0x88, 0x7D, 0xEC, 0xC7, 0x1F, 0x5C, 0x79, 0x5D, 0x99, 0x92, 0xDD, 0x05, 0xA2, 0x98,
            0xF8, 0x5D, 0xEB, 0xF4, 0x66, 0xEF, 0x00, 0xFF, 0x0E, 0x36, 0xD2, 0x61, 0xB9, 0x34,
            0x6B, 0x2D, 0xBE, 0x53,
        ];
        assert_eq!(seed_of(&secret, 0x0010_2030_4050_6071), expected);
    }

    #[test]
    fn keys_abandoned_by_a_panic_are_refused_and_reported_once() -> Result<(), ServerError> {
        let opened = Instant::now();
        let keys = SeedKeys::open(after(0), LONGEST, opened)?;
        let (match_id, _) = keys.start_match(MatchOrigin::Queue, opened)?;
        abandon(&keys.ring);
        let text = journal_of(|| {
            for _ in 0..3 {
                let refused = keys.published(match_id, opened);
                assert!(matches!(refused, Err(ServerError::LockPoisoned)));
            }
        });
        assert_eq!(text.matches("abandoned by a panic").count(), 1, "{text}");
        Ok(())
    }

    #[test]
    fn the_keys_are_never_described() -> Result<(), ServerError> {
        let keys = SeedKeys::open(after(0), LONGEST, Instant::now())?;
        assert_eq!(format!("{keys:?}"), "SeedKeys(..)");
        Ok(())
    }
}
