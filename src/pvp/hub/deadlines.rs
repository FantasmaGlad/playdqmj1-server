use std::cmp::Reverse;
use std::collections::BinaryHeap;
use std::sync::Mutex;
use std::time::Instant;

use tokio::sync::Notify;

use super::lock;
use crate::error::ServerError;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(super) struct TurnDeadline {
    pub at: Instant,
    pub match_id: u64,
    pub turn: u16,
}

#[derive(Debug, Default)]
pub(super) struct Deadlines {
    queue: Mutex<BinaryHeap<Reverse<TurnDeadline>>>,
    changed: Notify,
}

impl Deadlines {
    pub fn schedule(&self, deadline: TurnDeadline) -> Result<(), ServerError> {
        let mut queue = lock(&self.queue)?;
        let earliest = queue
            .peek()
            .is_none_or(|Reverse(next)| deadline.at < next.at);
        queue.push(Reverse(deadline));
        drop(queue);
        if earliest {
            self.changed.notify_one();
        }
        Ok(())
    }

    pub fn take_due(&self, now: Instant) -> Result<Vec<TurnDeadline>, ServerError> {
        let mut queue = lock(&self.queue)?;
        let mut due = Vec::new();
        while queue.peek().is_some_and(|Reverse(next)| next.at <= now) {
            if let Some(Reverse(deadline)) = queue.pop() {
                due.push(deadline);
            }
        }
        Ok(due)
    }

    pub async fn wait(&self) {
        let changed = self.changed.notified();
        let next = lock(&self.queue)
            .ok()
            .and_then(|queue| queue.peek().map(|Reverse(next)| next.at));
        match next {
            Some(at) => {
                tokio::select! {
                    () = tokio::time::sleep_until(at.into()) => {}
                    () = changed => {}
                }
            }
            None => changed.await,
        }
    }
}
