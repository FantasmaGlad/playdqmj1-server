use std::time::{Duration, Instant};

use tokio::runtime::Runtime;
use tokio::sync::{mpsc, oneshot};
use tokio::time::{timeout, timeout_at};

use crate::error::ServerError;
use crate::storage::StorageCommand;

const MAX_BATCH: usize = 128;

pub(super) struct Inbox {
    runtime: Runtime,
    commands: mpsc::Receiver<StorageCommand>,
    recovery: Duration,
}

#[derive(Debug, Default)]
pub(super) struct Batch {
    pub(super) writes: Vec<StorageCommand>,
    waiters: Vec<oneshot::Sender<()>>,
    pub(super) closing: bool,
}

impl Inbox {
    pub(super) fn new(
        commands: mpsc::Receiver<StorageCommand>,
        recovery: Duration,
    ) -> Result<Self, ServerError> {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_time()
            .build()
            .map_err(ServerError::Io)?;
        Ok(Self {
            runtime,
            commands,
            recovery,
        })
    }

    pub(super) fn wait(&mut self, mut on_idle: impl FnMut()) -> Option<StorageCommand> {
        loop {
            let received = self
                .runtime
                .block_on(async { timeout(self.recovery, self.commands.recv()).await });
            match received {
                Ok(command) => return command,
                Err(_) => on_idle(),
            }
        }
    }

    pub(super) fn collect(&mut self, first: StorageCommand, due: Instant) -> Batch {
        let mut batch = Batch::default();
        batch.push(first);
        while !batch.is_complete() {
            let received = self
                .runtime
                .block_on(async { timeout_at(due.into(), self.commands.recv()).await });
            let Ok(Some(command)) = received else {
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
            write => self.writes.push(write),
        }
    }

    fn is_complete(&self) -> bool {
        !self.waiters.is_empty() || self.writes.len() >= MAX_BATCH
    }

    pub(super) fn release(self) {
        for reply in self.waiters {
            if reply.send(()).is_err() {
                tracing::debug!("storage waiter dropped");
            }
        }
    }
}
