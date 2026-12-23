use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use arc_swap::ArcSwap;
use rusqlite::{Connection, TransactionBehavior};
use tokio::sync::{mpsc, watch};

use crate::config::StorageLocation;
use crate::error::ServerError;
use crate::storage::batch::apply_batch;
use crate::storage::days;
use crate::storage::expiry::{Expiry, Step};
use crate::storage::inbox::{Arrival, Inbox};
use crate::storage::prune::{ScanPosition, prune_if_near_cap};
use crate::storage::publisher::Publisher;
use crate::storage::retention::Retention;
use crate::storage::schema::configure_and_migrate;
use crate::storage::seeds::{
    MAX_SEEDS, SEEDS_BETWEEN_COUNTS, SeedQuery, ServiceClock, WAITING_QUERIES, bound_seeds,
    published_seed, release_seeds_of_former_rooms,
};
use crate::storage::service::{close_service, open_service};
use crate::storage::snapshots::{LeagueTotals, load_snapshots};
use crate::storage::{Health, StorageCommand, StorageHandle};

const LOCK_WAIT: Duration = Duration::from_secs(1);
pub const RETRY_BUDGET: Duration = Duration::from_secs(3);
const FIRST_RETRY_PAUSE: Duration = Duration::from_millis(50);

#[derive(Debug, Clone, Copy)]
pub struct WriterTiming {
    pub batch: Duration,
    pub recovery: Duration,
    pub retention: Duration,
}

pub fn spawn_writer(
    location: &StorageLocation,
    max_page_count: u32,
    timing: WriterTiming,
    queue_capacity: usize,
) -> Result<StorageHandle, ServerError> {
    let mut conn = open_connection(location)?;
    configure_and_migrate(&conn, max_page_count)?;
    conn.busy_timeout(LOCK_WAIT)?;
    let initial_next_match_id = open_service(&mut conn)?;
    release_seeds_of_former_rooms(&conn)?;
    let (tx, rx) = mpsc::channel(queue_capacity);
    let (queries, asked) = mpsc::channel(WAITING_QUERIES);
    let health = Arc::new(Health::default());
    let retention = Arc::new(Retention::default());
    let (publisher, generations) = open_publisher(&conn, Arc::clone(&health))?;
    let snapshots = Arc::clone(&publisher.snapshots);
    let writer = Writer {
        database: Database {
            conn,
            max_page_count,
            retention: Arc::clone(&retention),
            pruned_up_to: ScanPosition::default(),
            uncounted_seeds: SEEDS_BETWEEN_COUNTS,
        },
        inbox: Inbox::new(rx, asked)?,
        publisher,
        health: Arc::clone(&health),
        timing,
        refused_since: None,
        unpublished: None,
        publish_due: Instant::now(),
        expiry: Expiry::new(timing.retention, timing.recovery, Instant::now()),
    };
    let handle = thread::Builder::new()
        .name("playdqmj1-db-writer".to_string())
        .spawn(move || writer.run())
        .map_err(ServerError::Io)?;
    Ok(StorageHandle {
        tx,
        queries,
        health,
        retention,
        snapshots,
        generations,
        initial_next_match_id,
        join_handle: Arc::new(Mutex::new(Some(handle))),
    })
}

fn open_publisher(
    conn: &Connection,
    health: Arc<Health>,
) -> Result<(Publisher, watch::Receiver<u64>), ServerError> {
    let totals = LeagueTotals::load(conn)?;
    let mut seed = [0u8; 8];
    crate::auth::fill_random_bytes(&mut seed)?;
    let initial = load_snapshots(conn, u64::from_le_bytes(seed), &totals)?;
    let (generation, generations) = watch::channel(initial.generation);
    let publisher = Publisher {
        snapshots: Arc::new(ArcSwap::from_pointee(initial)),
        health,
        totals,
        generation,
    };
    Ok((publisher, generations))
}

fn open_connection(location: &StorageLocation) -> Result<Connection, ServerError> {
    match location {
        StorageLocation::File(path) => Ok(Connection::open(path)?),
        StorageLocation::InMemory => Ok(Connection::open_in_memory()?),
    }
}

struct Database {
    conn: Connection,
    max_page_count: u32,
    retention: Arc<Retention>,
    pruned_up_to: ScanPosition,
    uncounted_seeds: usize,
}

impl Database {
    fn prune(&mut self, totals: &mut LeagueTotals) -> Result<bool, ServerError> {
        prune_if_near_cap(
            &mut self.conn,
            self.max_page_count,
            &self.retention,
            &mut self.pruned_up_to,
            totals,
        )
    }

    fn apply(
        &mut self,
        writes: &mut [StorageCommand],
        health: &Health,
        totals: &mut LeagueTotals,
        clock: &ServiceClock,
        last_try: bool,
    ) -> Result<bool, ServerError> {
        let now = Instant::now();
        let unranked = self.prune(totals)?;
        if self.uncounted_seeds >= SEEDS_BETWEEN_COUNTS {
            bound_seeds(&self.conn, MAX_SEEDS, clock.date(now))?;
            self.uncounted_seeds = 0;
        }
        let dates = clock.dates(now);
        let changed = apply_batch(&mut self.conn, writes, health, dates, last_try)?;
        self.uncounted_seeds += writes.len();
        Ok(unranked || changed)
    }

    fn check(&mut self, totals: &mut LeagueTotals) -> Result<(), ServerError> {
        self.prune(totals)?;
        self.conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?
            .commit()?;
        Ok(())
    }
}

struct Writer {
    database: Database,
    inbox: Inbox,
    publisher: Publisher,
    health: Arc<Health>,
    timing: WriterTiming,
    refused_since: Option<Instant>,
    unpublished: Option<u64>,
    publish_due: Instant,
    expiry: Expiry,
}

impl Writer {
    fn run(mut self) {
        let mut due = Instant::now();
        while let Some(first) = self.next_command() {
            let mut batch = self.inbox.collect(first, due);
            self.store(std::mem::take(&mut batch.writes));
            due = Instant::now() + self.timing.batch;
            if batch.is_awaited() || self.publish_due <= Instant::now() {
                self.publish();
            }
            let closing = batch.closing;
            batch.release();
            if closing {
                return self.close();
            }
        }
    }

    fn close(&self) {
        if let Err(err) = close_service(&self.database.conn) {
            tracing::error!(error = %err, "the end of the service is not recorded");
        }
    }

    fn next_command(&mut self) -> Option<StorageCommand> {
        for _ in 0..WAITING_QUERIES {
            let Some(query) = self.inbox.waiting_query() else {
                break;
            };
            self.answer(query);
        }
        loop {
            self.erase_absent_players();
            let limit = match self.unpublished {
                Some(_) => self.publish_due,
                None => Instant::now() + self.timing.recovery,
            };
            match self.inbox.wait_until(limit.min(self.expiry.due())) {
                Ok(Arrival::Command(command)) => return command,
                Ok(Arrival::Query(query)) => {
                    self.answer(query);
                    continue;
                }
                Err(_) => {}
            }
            if Instant::now() < limit {
                continue;
            }
            if self.unpublished.is_some() {
                self.publish();
            } else {
                self.recover();
            }
        }
    }

    fn answer(&self, SeedQuery { match_id, reply }: SeedQuery) {
        let date = self.expiry.service_clock().date(Instant::now());
        let found = date.map_or(Ok(None), |date| {
            published_seed(&self.database.conn, match_id, date)
        });
        match found {
            Ok(seed) => {
                if reply.send(seed).is_err() {
                    tracing::debug!("seed receiver dropped");
                }
            }
            Err(err) => tracing::warn!(error = %err, "seed of a match not read"),
        }
    }

    fn erase_absent_players(&mut self) {
        let now = Instant::now();
        if now < self.expiry.due() {
            return;
        }
        let Database {
            conn, retention, ..
        } = &mut self.database;
        if !retention.sees_connections() {
            return self.expiry.retry_later(now);
        }
        let totals = &mut self.publisher.totals;
        match self
            .expiry
            .advance(conn, retention, totals, (now, days::today()))
        {
            Ok(Step::Kept) => {}
            Ok(Step::Erased) => {
                self.unpublished
                    .get_or_insert_with(|| self.health.error_count());
            }
            Ok(Step::Refused) => self.health.postponed.clock.increment(),
            Err(err) => {
                self.health.postponed.storage.increment();
                tracing::warn!(error = %err, "absent players not erased");
                self.expiry.retry_later(now);
            }
        }
    }

    fn recover(&mut self) {
        if !self.health.is_stale() {
            return;
        }
        let before = self.health.error_count();
        let checked = self
            .database
            .check(&mut self.publisher.totals)
            .and_then(|()| self.publisher.publish(&self.database.conn, before));
        match checked {
            Ok(()) => {
                self.refused_since = None;
                tracing::info!("sqlite storage recovered");
            }
            Err(err) => tracing::warn!(error = %err, "sqlite recovery check failed"),
        }
    }

    fn store(&mut self, mut writes: Vec<StorageCommand>) {
        if writes.is_empty() {
            return;
        }
        let started = Instant::now();
        let Some((refresh, before)) = self.commit(&mut writes) else {
            return;
        };
        self.health.durations.commit.observe(started.elapsed());
        self.publisher.count(&writes);
        confirm(writes);
        let recovered = self.health.is_stale() && before == self.health.error_count();
        if refresh || recovered {
            self.unpublished = Some(before);
        }
    }

    fn publish(&mut self) {
        let Some(before) = self.unpublished.take() else {
            return;
        };
        if let Err(err) = self.publisher.publish(&self.database.conn, before) {
            self.health.fail();
            tracing::error!(error = %err, "failed to refresh leaderboard snapshots");
        }
        self.publish_due = Instant::now() + self.timing.batch;
    }

    fn commit(&mut self, writes: &mut [StorageCommand]) -> Option<(bool, u64)> {
        let mut pause = FIRST_RETRY_PAUSE;
        loop {
            let before = self.health.error_count();
            let since = self.refused_since.unwrap_or_else(Instant::now);
            let last_try = since.elapsed() >= RETRY_BUDGET;
            let totals = &mut self.publisher.totals;
            let clock = self.expiry.service_clock();
            let err = match self
                .database
                .apply(writes, &self.health, totals, clock, last_try)
            {
                Ok(refresh) => {
                    self.refused_since = None;
                    return Some((refresh, before));
                }
                Err(err) => err,
            };
            self.health.fail();
            self.refused_since = Some(since);
            if last_try {
                let matches: Vec<u64> = writes.iter().flat_map(StorageCommand::matches).collect();
                tracing::error!(error = %err, writes = writes.len(), ?matches, "sqlite batch dropped");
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
        let received = match entry {
            StorageCommand::RecordMatch {
                reply,
                confirmed: Some(recorded),
                ..
            } => reply.send(recorded.elo).is_ok(),
            StorageCommand::UpsertPlayer {
                reply,
                ratings: Some(ratings),
                ..
            } => reply.send(ratings).is_ok(),
            _ => true,
        };
        if !received {
            tracing::debug!("rating receiver dropped");
        }
    }
}
