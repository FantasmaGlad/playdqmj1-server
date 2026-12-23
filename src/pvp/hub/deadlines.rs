use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;
use std::time::Instant;

use playdqmj1_core::proto::RoomCode;
use tokio::sync::Notify;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(super) enum Subject {
    Match(u64),
    Room(RoomCode),
}

#[derive(Debug)]
pub(super) struct Deadlines {
    subjects: BTreeMap<Subject, Instant>,
    order: BTreeSet<(Instant, Subject)>,
    sooner: Arc<Notify>,
}

impl Deadlines {
    pub const fn new(sooner: Arc<Notify>) -> Self {
        Self {
            subjects: BTreeMap::new(),
            order: BTreeSet::new(),
            sooner,
        }
    }

    pub fn next(&self) -> Option<Instant> {
        self.order.first().map(|&(at, _)| at)
    }

    pub fn set(&mut self, subject: Subject, at: Instant) {
        self.clear(subject);
        let sooner = self.next().is_none_or(|next| at < next);
        self.subjects.insert(subject, at);
        self.order.insert((at, subject));
        if sooner {
            self.sooner.notify_one();
        }
    }

    pub fn bring_forward(&mut self, subject: Subject, at: Instant) {
        if self.subjects.get(&subject).is_none_or(|&set| at < set) {
            self.set(subject, at);
        }
    }

    pub fn clear(&mut self, subject: Subject) {
        if let Some(at) = self.subjects.remove(&subject) {
            self.order.remove(&(at, subject));
        }
    }

    pub fn take_due(&mut self, now: Instant) -> Option<Subject> {
        let &(_, due) = self.order.first().filter(|(at, _)| *at <= now)?;
        self.clear(due);
        Some(due)
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use futures_util::FutureExt;

    use super::*;

    const FIRST: Subject = Subject::Match(1);
    const SECOND: Subject = Subject::Match(2);

    #[test]
    fn deadlines_are_taken_in_order_and_a_subject_has_only_one() {
        let mut deadlines = Deadlines::new(Arc::default());
        let now = Instant::now();
        let later = now + Duration::from_secs(60);
        deadlines.set(FIRST, now);
        deadlines.set(SECOND, later);
        deadlines.set(FIRST, later);
        assert_eq!(deadlines.take_due(now), None);
        deadlines.bring_forward(SECOND, now);
        deadlines.bring_forward(SECOND, later);
        assert_eq!(deadlines.next(), Some(now));
        assert_eq!(deadlines.take_due(now), Some(SECOND));
        assert_eq!(deadlines.take_due(now), None);
        assert_eq!(deadlines.take_due(later), Some(FIRST));
        deadlines.set(FIRST, now);
        deadlines.clear(FIRST);
        assert_eq!(deadlines.take_due(later), None);
        assert_eq!(deadlines.next(), None);
    }

    #[test]
    fn only_a_sooner_deadline_wakes_the_waiter() {
        let sooner = Arc::new(Notify::new());
        let mut deadlines = Deadlines::new(Arc::clone(&sooner));
        let woken = || sooner.notified().now_or_never().is_some();
        let now = Instant::now();
        let second = Duration::from_secs(1);
        deadlines.set(FIRST, now + second);
        assert!(woken());
        deadlines.set(SECOND, now + second * 2);
        assert!(!woken());
        deadlines.set(SECOND, now);
        assert!(woken());
    }
}
