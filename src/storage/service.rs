use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

use rusqlite::{Connection, Row, Transaction, TransactionBehavior};

use crate::error::ServerError;
use crate::storage::Health;
use crate::storage::results::sql_integer;
use crate::storage::seeds::{FormerService, KeyPair, SeedKey, SeedKeys, SlotKeys, first_match_of};

const TIME_SAVED_EVERY: Duration = Duration::from_secs(60);
const REFUSED: &str =
    "seed keys not written: their matches lose their proof unless a later write succeeds";

pub(super) struct KeyKeeper {
    keys: Arc<SeedKeys>,
    retry: Duration,
    refused: bool,
    due: Instant,
    time_due: Instant,
}

impl KeyKeeper {
    pub fn new(keys: Arc<SeedKeys>, retry: Duration, now: Instant) -> Self {
        Self {
            keys,
            retry: retry.min(TIME_SAVED_EVERY),
            refused: false,
            due: now,
            time_due: now + TIME_SAVED_EVERY,
        }
    }

    pub const fn due(&self) -> Instant {
        self.due
    }

    pub fn keep(&mut self, conn: &mut Connection, health: &Health, now: Instant) {
        if now < self.due {
            return;
        }
        self.due = now + self.retry;
        let drawn = self.keys.prepare(now);
        let unwritten = match drawn.and_then(|()| self.keys.unwritten()) {
            Ok(unwritten) => unwritten,
            Err(err) => {
                health.fail();
                tracing::error!(error = %err, "seed keys not drawn");
                return;
            }
        };
        if unwritten.is_empty() && now < self.time_due {
            return;
        }
        match self.write(conn, &unwritten, now) {
            Ok(()) if self.refused => {
                self.refused = false;
                tracing::info!("seed keys written at last");
            }
            Ok(()) => {}
            Err(err) if unwritten.is_empty() => {
                tracing::warn!(error = %err, "service time not written");
            }
            Err(err) if self.refused => {
                tracing::debug!(error = %err, "seed keys refused again");
            }
            Err(err) => {
                self.refused = true;
                health.fail();
                let from = first_matches(&unwritten);
                tracing::error!(error = %err, ?from, "{REFUSED}");
            }
        }
    }

    pub fn close(&mut self, conn: &mut Connection, health: &Health) {
        let now = Instant::now();
        (self.due, self.time_due) = (now, now);
        self.keep(conn, health, now);
        match self.keys.unwritten() {
            Ok(lost) if lost.is_empty() => {}
            Ok(lost) => {
                let from = first_matches(&lost);
                tracing::error!(
                    ?from,
                    "seed keys never written: their matches have no proof"
                );
            }
            Err(err) => tracing::error!(error = %err, "seed keys lost"),
        }
    }

    fn write(
        &mut self,
        conn: &mut Connection,
        pairs: &[SlotKeys],
        now: Instant,
    ) -> Result<(), ServerError> {
        save(conn, pairs, self.keys.served_s(now)?)?;
        self.time_due = now + TIME_SAVED_EVERY;
        self.keys.confirm_written(pairs)
    }
}

fn first_matches(pairs: &[SlotKeys]) -> Vec<u64> {
    pairs
        .iter()
        .map(|(slot, _)| first_match_of(*slot))
        .collect()
}

pub(super) fn load(conn: &Connection) -> Result<FormerService, ServerError> {
    let served_s = conn.query_row("SELECT served_s FROM service_time", [], |row| {
        seconds(row, 0)
    })?;
    let mut rows = conn.prepare(
        "SELECT slot, queue_key, queue_public_from_s, room_key, room_public_from_s
         FROM seed_keys",
    )?;
    let keys = rows
        .query_map([], |row| {
            let key = |at: usize| -> rusqlite::Result<SeedKey> {
                Ok(SeedKey {
                    secret: row.get(at)?,
                    public_from_s: seconds(row, at + 1)?,
                })
            };
            Ok((row.get(0)?, [key(1)?, key(3)?]))
        })?
        .collect::<Result<BTreeMap<_, _>, _>>()?;
    Ok(FormerService { served_s, keys })
}

fn seconds(row: &Row<'_>, at: usize) -> rusqlite::Result<u64> {
    let stored: i64 = row.get(at)?;
    u64::try_from(stored).map_err(|_| rusqlite::Error::IntegralValueOutOfRange(at, stored))
}

fn save(conn: &mut Connection, pairs: &[SlotKeys], served_s: u64) -> Result<(), ServerError> {
    synchronized(conn, |conn| write(conn, pairs, served_s))
}

fn synchronized<T>(
    conn: &mut Connection,
    action: impl FnOnce(&mut Connection) -> Result<T, ServerError>,
) -> Result<T, ServerError> {
    conn.pragma_update(None, "synchronous", "FULL")?;
    let done = action(conn);
    conn.pragma_update(None, "synchronous", "NORMAL")?;
    done
}

fn write(conn: &mut Connection, pairs: &[SlotKeys], served_s: u64) -> Result<(), ServerError> {
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    for (slot, pair) in pairs {
        write_pair(&tx, *slot, pair)?;
    }
    tx.execute(
        "UPDATE service_time SET served_s = MAX(served_s, ?1)",
        [sql_integer(served_s)?],
    )?;
    Ok(tx.commit()?)
}

fn write_pair(tx: &Transaction<'_>, slot: u32, [queue, room]: &KeyPair) -> Result<(), ServerError> {
    tx.execute(
        "INSERT OR REPLACE INTO seed_keys
         (slot, queue_key, queue_public_from_s, room_key, room_public_from_s)
         VALUES (?1, ?2, ?3, ?4, ?5)",
        (
            slot,
            queue.secret,
            sql_integer(queue.public_from_s)?,
            room.secret,
            sql_integer(room.public_from_s)?,
        ),
    )?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::storage::schema::configure_and_migrate;
    use crate::storage::seeds::LongestPlay;

    fn database() -> Result<Connection, ServerError> {
        let conn = Connection::open_in_memory()?;
        configure_and_migrate(&conn, 4_096)?;
        Ok(conn)
    }

    fn pair(byte: u8, public_from_s: u64) -> KeyPair {
        [byte, byte + 1].map(|byte| SeedKey {
            secret: [byte; 32],
            public_from_s: public_from_s + u64::from(byte),
        })
    }

    #[test]
    fn the_keys_and_the_time_of_a_service_come_back_as_they_were() -> Result<(), ServerError> {
        let mut conn = database()?;
        let pairs = [(7, pair(1, 100)), (9, pair(3, 200))];
        save(&mut conn, &pairs, 50)?;
        save(&mut conn, &pairs[1..], 60)?;
        save(&mut conn, &[], 40)?;
        let former = load(&conn)?;
        assert_eq!(former.served_s, 60);
        assert!(former.keys == BTreeMap::from(pairs));
        Ok(())
    }

    #[test]
    fn keys_are_written_together_and_down_to_the_disk() -> Result<(), ServerError> {
        const FULL: i64 = 2;
        const NORMAL: i64 = 1;
        let level = |conn: &Connection| -> Result<i64, ServerError> {
            Ok(conn.pragma_query_value(None, "synchronous", |row| row.get(0))?)
        };
        let mut conn = database()?;
        assert_eq!(synchronized(&mut conn, |conn| level(conn))?, FULL);
        assert_eq!(level(&conn)?, NORMAL);
        conn.execute_batch(
            "CREATE TABLE levels (level INTEGER NOT NULL);
             CREATE TRIGGER watch BEFORE UPDATE ON service_time
             BEGIN INSERT INTO levels SELECT synchronous FROM pragma_synchronous; END;",
        )?;
        let pairs = [(7, pair(1, 100)), (9, pair(3, 200))];
        save(&mut conn, &[], 20)?;
        let written = conn.query_row("SELECT level FROM levels", [], |row| row.get::<_, i64>(0))?;
        assert_eq!(written, FULL);
        conn.execute_batch(
            "CREATE TRIGGER refuse BEFORE INSERT ON seed_keys WHEN NEW.slot = 9
             BEGIN SELECT RAISE(ABORT, 'refused'); END;",
        )?;
        assert!(save(&mut conn, &pairs, 50).is_err());
        assert_eq!(level(&conn)?, NORMAL);
        let former = load(&conn)?;
        assert_eq!((former.served_s, former.keys.len()), (20, 0));
        Ok(())
    }

    #[test]
    fn the_time_of_a_service_is_saved_each_minute() -> Result<(), ServerError> {
        let mut conn = database()?;
        let opened = Instant::now();
        let longest = LongestPlay {
            queue: Duration::ZERO,
            room: Duration::ZERO,
        };
        let keys = Arc::new(SeedKeys::open(load(&conn)?, longest, opened)?);
        let mut keeper = KeyKeeper::new(keys, Duration::from_hours(1), opened);
        let health = Health::default();
        for (waited_s, saved) in [(0, 0), (59, 0), (60, 60), (90, 60), (125, 125)] {
            let now = opened + Duration::from_secs(waited_s);
            keeper.keep(&mut conn, &health, now);
            assert!(keeper.due() <= now + TIME_SAVED_EVERY);
            assert_eq!(load(&conn)?.served_s, saved, "{waited_s}");
        }
        assert_eq!(load(&conn)?.keys.len(), 2);
        keeper.keep(&mut conn, &health, opened + Duration::from_hours(1));
        assert_eq!(load(&conn)?.keys.len(), 2);
        keeper.keep(&mut conn, &health, opened + Duration::from_secs(3_661));
        assert_eq!(load(&conn)?.keys.len(), 3);
        assert_eq!(health.error_count(), 0);
        Ok(())
    }

    #[test]
    fn a_damaged_time_stops_the_start() -> Result<(), ServerError> {
        let conn = database()?;
        conn.execute_batch("UPDATE service_time SET served_s = -1")?;
        assert!(load(&conn).is_err());
        Ok(())
    }
}
