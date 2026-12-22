use std::sync::Arc;

use arc_swap::ArcSwap;
use rusqlite::{Connection, TransactionBehavior};
use tokio::sync::watch;

use crate::error::ServerError;
use crate::storage::batch::prune_if_near_cap;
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
                self.totals.record(record.league, recorded.new_players);
            }
        }
    }

    pub(super) fn publish(&self, conn: &Connection, before: u64) -> Result<(), ServerError> {
        let generation = self.snapshots.load().generation.wrapping_add(1);
        let next = load_snapshots(conn, generation, &self.totals)?;
        self.snapshots.store(Arc::new(next));
        self.health.refreshed(before);
        self.generation.send_replace(generation);
        Ok(())
    }

    pub(super) fn recover(&self, conn: &mut Connection, max_page_count: u32) {
        if !self.health.is_stale() {
            return;
        }
        let before = self.health.error_count();
        let checked = prune_if_near_cap(conn, max_page_count).and_then(|()| {
            conn.transaction_with_behavior(TransactionBehavior::Immediate)?
                .commit()?;
            self.publish(conn, before)
        });
        match checked {
            Ok(()) => tracing::info!("sqlite storage recovered"),
            Err(err) => tracing::warn!(error = %err, "sqlite recovery check failed"),
        }
    }
}
