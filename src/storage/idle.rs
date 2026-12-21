use std::time::Duration;

use tokio::runtime::Runtime;
use tokio::sync::mpsc;

use crate::error::ServerError;
use crate::storage::StorageCommand;

pub(super) struct Idle {
    runtime: Runtime,
    recovery: Duration,
}

impl Idle {
    pub(super) fn new(recovery: Duration) -> Result<Self, ServerError> {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_time()
            .build()
            .map_err(ServerError::Io)?;
        Ok(Self { runtime, recovery })
    }

    pub(super) fn wait(
        &self,
        rx: &mut mpsc::Receiver<StorageCommand>,
        mut on_idle: impl FnMut(),
    ) -> Option<StorageCommand> {
        loop {
            let received = self
                .runtime
                .block_on(async { tokio::time::timeout(self.recovery, rx.recv()).await });
            match received {
                Ok(command) => return command,
                Err(_) => on_idle(),
            }
        }
    }
}
