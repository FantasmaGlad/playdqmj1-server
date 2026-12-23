use std::time::Instant;

use tokio::runtime::Runtime;
use tokio::sync::{mpsc, oneshot};
use tokio::time::error::Elapsed;
use tokio::time::timeout_at;

use crate::error::ServerError;
use crate::storage::StorageCommand;
use crate::storage::seeds::SeedQuery;

const MAX_BATCH: usize = 128;

pub(super) struct Inbox {
    runtime: Runtime,
    commands: mpsc::Receiver<StorageCommand>,
    queries: mpsc::Receiver<SeedQuery>,
}

pub(super) enum Arrival {
    Command(Option<StorageCommand>),
    Query(SeedQuery),
}

#[derive(Debug, Default)]
pub(super) struct Batch {
    pub(super) writes: Vec<StorageCommand>,
    waiters: Vec<oneshot::Sender<()>>,
    urgent: bool,
    pub(super) closing: bool,
}

impl Inbox {
    pub(super) fn new(
        commands: mpsc::Receiver<StorageCommand>,
        queries: mpsc::Receiver<SeedQuery>,
    ) -> Result<Self, ServerError> {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_time()
            .build()
            .map_err(ServerError::Io)?;
        Ok(Self {
            runtime,
            commands,
            queries,
        })
    }

    pub(super) fn wait_until(&mut self, limit: Instant) -> Result<Arrival, Elapsed> {
        let Self {
            runtime,
            commands,
            queries,
        } = self;
        runtime.block_on(async {
            timeout_at(limit.into(), async {
                tokio::select! {
                    command = commands.recv() => Arrival::Command(command),
                    Some(query) = queries.recv() => Arrival::Query(query),
                }
            })
            .await
        })
    }

    pub(super) fn waiting_query(&mut self) -> Option<SeedQuery> {
        self.queries.try_recv().ok()
    }

    fn receive_before(&mut self, limit: Instant) -> Result<Option<StorageCommand>, Elapsed> {
        self.runtime
            .block_on(async { timeout_at(limit.into(), self.commands.recv()).await })
    }

    pub(super) fn collect(&mut self, first: StorageCommand, due: Instant) -> Batch {
        let mut batch = Batch::default();
        batch.push(first);
        while !batch.is_complete() {
            let limit = if batch.urgent { Instant::now() } else { due };
            let Ok(Some(command)) = self.receive_before(limit) else {
                break;
            };
            batch.push(command);
        }
        batch
    }
}

impl Batch {
    fn push(&mut self, command: StorageCommand) {
        match command {
            StorageCommand::Flush(reply) => self.waiters.push(reply),
            StorageCommand::Shutdown(reply) => {
                self.waiters.push(reply);
                self.closing = true;
            }
            write => {
                self.urgent |= matches!(write, StorageCommand::RecordMatch { .. });
                self.writes.push(write);
            }
        }
    }

    fn is_complete(&self) -> bool {
        self.is_awaited() || self.writes.len() >= MAX_BATCH
    }

    pub(super) fn is_awaited(&self) -> bool {
        !self.waiters.is_empty()
    }

    pub(super) fn release(self) {
        for reply in self.waiters {
            if reply.send(()).is_err() {
                tracing::debug!("storage waiter dropped");
            }
        }
    }
}
