use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use arc_swap::ArcSwap;
use rusqlite::Connection;
use tokio::sync::{mpsc, watch};

use crate::config::StorageLocation;
use crate::error::ServerError;
use crate::storage::batch::apply_batch;
use crate::storage::inbox::Inbox;
use crate::storage::publisher::Publisher;
use crate::storage::results::next_match_id;
use crate::storage::schema::configure_and_migrate;
use crate::storage::snapshots::{LeagueTotals, load_snapshots};
use crate::storage::{Health, StorageCommand, StorageHandle};

const LOCK_WAIT: Duration = Duration::from_secs(1);
const RETRY_BUDGET: Duration = Duration::from_secs(3);
const FIRST_RETRY_PAUSE: Duration = Duration::from_millis(50);

#[derive(Debug, Clone, Copy)]
pub struct WriterTiming {
    pub batch: Duration,
    pub recovery: Duration,
}

pub fn spawn_writer(
    location: &StorageLocation,
    max_page_count: u32,
    timing: WriterTiming,
    queue_capacity: usize,
) -> Result<StorageHandle, ServerError> {
    let conn = open_connection(location)?;
    configure_and_migrate(&conn, max_page_count)?;
    conn.busy_timeout(LOCK_WAIT)?;
    let initial_next_match_id = next_match_id(&conn)?;
    let totals = LeagueTotals::load(&conn)?;
    let mut seed = [0u8; 8];
    crate::auth::fill_random_bytes(&mut seed)?;
    let initial = load_snapshots(&conn, u64::from_le_bytes(seed), &totals)?;
    let (generation, generations) = watch::channel(initial.generation);
    let snapshots = Arc::new(ArcSwap::from_pointee(initial));
    let (tx, rx) = mpsc::channel(queue_capacity);
    let health = Arc::new(Health::default());
    let writer = Writer {
        conn,
        inbox: Inbox::new(rx, timing.recovery)?,
        publisher: Publisher {
            snapshots: Arc::clone(&snapshots),
            health: Arc::clone(&health),
            totals,
            generation,
        },
        health: Arc::clone(&health),
        max_page_count,
        batch_interval: timing.batch,
        refused_since: None,
    };
    let handle = thread::Builder::new()
        .name("playdqmj1-db-writer".to_string())
        .spawn(move || writer.run())
        .map_err(ServerError::Io)?;
    Ok(StorageHandle {
        tx,
        health,
        snapshots,
        generations,
        initial_next_match_id,
        join_handle: Arc::new(Mutex::new(Some(handle))),
    })
}

fn open_connection(location: &StorageLocation) -> Result<Connection, ServerError> {
    match location {
        StorageLocation::File(path) => Ok(Connection::open(path)?),
        StorageLocation::InMemory => Ok(Connection::open_in_memory()?),
    }
}

struct Writer {
    conn: Connection,
    inbox: Inbox,
    publisher: Publisher,
    health: Arc<Health>,
    max_page_count: u32,
    batch_interval: Duration,
    refused_since: Option<Instant>,
}

impl Writer {
    fn run(mut self) {
        let mut due = Instant::now();
        while let Some(first) = self
            .inbox
            .wait(|| self.publisher.recover(&mut self.conn, self.max_page_count))
        {
            let mut batch = self.inbox.collect(first, due);
            let closing = batch.closing;
            self.store(std::mem::take(&mut batch.writes));
            due = Instant::now() + self.batch_interval;
            batch.release();
            if closing {
                break;
            }
        }
    }

    fn store(&mut self, mut writes: Vec<StorageCommand>) {
        if writes.is_empty() {
            return;
        }
        let Some((refresh, before)) = self.commit(&mut writes) else {
            return;
        };
        self.publisher.count(&writes);
        confirm(writes);
        let recovered = self.health.is_stale() && before == self.health.error_count();
        if (refresh || recovered)
            && let Err(err) = self.publisher.publish(&self.conn, before)
        {
            self.health.fail();
            tracing::error!(error = %err, "failed to refresh leaderboard snapshots");
        }
    }

    fn commit(&mut self, writes: &mut [StorageCommand]) -> Option<(bool, u64)> {
        let mut pause = FIRST_RETRY_PAUSE;
        loop {
            let before = self.health.error_count();
            let since = self.refused_since.unwrap_or_else(Instant::now);
            let last_try = since.elapsed() >= RETRY_BUDGET;
            let applied = apply_batch(
                &mut self.conn,
                writes,
                self.max_page_count,
                &self.health,
                last_try,
            );
            let err = match applied {
                Ok(refresh) => {
                    self.refused_since = None;
                    return Some((refresh, before));
                }
                Err(err) => err,
            };
            self.health.fail();
            self.refused_since = Some(since);
            if last_try {
                tracing::error!(error = %err, writes = writes.len(), "sqlite batch dropped");
                return None;
            }
            tracing::warn!(error = %err, writes = writes.len(), "sqlite batch refused");
            thread::sleep(pause);
            pause = (pause * 2).min(LOCK_WAIT);
        }
    }
}

fn confirm(writes: Vec<StorageCommand>) {
    for entry in writes {
        if let StorageCommand::RecordMatch {
            reply,
            confirmed: Some(recorded),
            ..
        } = entry
            && reply.send(recorded.elo).is_err()
        {
            tracing::debug!("rating receiver dropped");
        }
    }
}
