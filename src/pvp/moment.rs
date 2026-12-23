use std::time::{Duration, Instant};

use crate::auth::unix_timestamp_ms;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Moment {
    pub instant: Instant,
    pub unix_ms: u64,
}

impl Moment {
    pub fn now() -> Self {
        Self {
            instant: Instant::now(),
            unix_ms: unix_timestamp_ms(),
        }
    }

    #[must_use]
    pub fn after(self, delay: Duration) -> Self {
        let delay_ms = u64::try_from(delay.as_millis()).unwrap_or(u64::MAX);
        Self {
            instant: self.instant + delay,
            unix_ms: self.unix_ms.saturating_add(delay_ms),
        }
    }
}
