use std::cmp::Reverse;
use std::collections::BinaryHeap;
use std::sync::Mutex;
use std::time::Instant;

use playdqmj1_core::proto::RoomCode;
use tokio::sync::Notify;

use super::lock;
use crate::error::ServerError;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(super) enum Subject {
    Match(u64),
    Room(RoomCode),
}

#[derive(Debug, Default)]
pub(super) struct Deadlines {
    queue: Mutex<BinaryHeap<Reverse<(Instant, Subject)>>>,
    changed: Notify,
}

impl Deadlines {
    pub fn schedule(&self, at: Instant, subject: Subject) -> Result<(), ServerError> {
        let mut queue = lock(&self.queue)?;
        let earliest = queue.peek().is_none_or(|Reverse((next, _))| at < *next);
        queue.push(Reverse((at, subject)));
        drop(queue);
        if earliest {
            self.changed.notify_one();
        }
        Ok(())
    }

    pub fn take_due(&self, now: Instant) -> Result<Vec<Subject>, ServerError> {
        let mut queue = lock(&self.queue)?;
        let mut due = Vec::new();
        while queue.peek().is_some_and(|Reverse((at, _))| *at <= now) {
            due.extend(queue.pop().map(|Reverse((_, subject))| subject));
        }
        Ok(due)
    }

    pub async fn wait(&self) {
        let changed = self.changed.notified();
        let next = lock(&self.queue)
            .ok()
            .and_then(|queue| queue.peek().map(|Reverse((at, _))| *at));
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
