use std::time::Instant;

use tokio::runtime::Runtime;
use tokio::sync::{mpsc, oneshot};
use tokio::time::error::Elapsed;
use tokio::time::timeout_at;

use crate::error::ServerError;
use crate::storage::StorageCommand;

const MAX_BATCH: usize = 128;

pub(super) struct Inbox {
    runtime: Runtime,
    commands: mpsc::Receiver<StorageCommand>,
}

#[derive(Debug, Default)]
pub(super) struct Batch {
    pub(super) writes: Vec<StorageCommand>,
    waiters: Vec<oneshot::Sender<()>>,
    urgent: bool,
    pub(super) closing: bool,
}

impl Inbox {
    pub(super) fn new(commands: mpsc::Receiver<StorageCommand>) -> Result<Self, ServerError> {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_time()
            .build()
            .map_err(ServerError::Io)?;
        Ok(Self { runtime, commands })
    }

    pub(super) fn receive_before(
        &mut self,
        limit: Instant,
    ) -> Result<Option<StorageCommand>, Elapsed> {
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
