use std::sync::Arc;
use std::time::Instant;

use arc_swap::ArcSwap;
use rusqlite::Connection;
use tokio::sync::watch;

use crate::error::ServerError;
use crate::storage::snapshots::{LeagueTotals, load_snapshots};
use crate::storage::{Health, LeaderboardSnapshots, StorageCommand};

pub(super) struct Publisher {
    pub(super) snapshots: Arc<ArcSwap<LeaderboardSnapshots>>,
    pub(super) health: Arc<Health>,
    pub(super) totals: LeagueTotals,
    pub(super) generation: watch::Sender<u64>,
}

impl Publisher {
    pub(super) fn count(&mut self, batch: &[StorageCommand]) {
        for entry in batch {
            if let StorageCommand::RecordMatch {
                record,
                confirmed: Some(recorded),
                ..
            } = entry
            {
                let drawn = record.winner_side > 1;
                self.totals
                    .record(record.league, recorded.new_players, drawn);
            }
        }
    }

    pub(super) fn publish(&self, conn: &Connection, before: u64) -> Result<(), ServerError> {
        let started = Instant::now();
        let generation = self.snapshots.load().generation.wrapping_add(1);
        let next = load_snapshots(conn, generation, &self.totals)?;
        self.snapshots.store(Arc::new(next));
        self.health.refreshed(before);
        self.generation.send_replace(generation);
        self.health.durations.publish.observe(started.elapsed());
        Ok(())
    }
}
