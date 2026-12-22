use std::collections::{BTreeMap, BTreeSet};
use std::net::IpAddr;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use axum::http::header::{InvalidHeaderValue, RETRY_AFTER};
use axum::http::{HeaderMap, HeaderValue};
use tokio::sync::{OwnedSemaphorePermit, Semaphore, TryAcquireError};

use crate::net::peer::quota_key;

const LIMIT: u16 = 120;
const WINDOW: Duration = Duration::from_secs(60);
const MAX_ADDRESSES: usize = 65_536;
const MAX_IN_FLIGHT: usize = 256;

#[derive(Debug, Clone)]
pub struct HttpQuota {
    windows: Arc<Mutex<Windows>>,
    slots: Arc<Semaphore>,
}

#[derive(Debug, Default)]
struct Windows {
    counters: BTreeMap<IpAddr, Counter>,
    by_start: BTreeSet<(Instant, IpAddr)>,
}

#[derive(Debug)]
struct Counter {
    start: Instant,
    remaining: u16,
}

#[derive(Debug)]
pub struct Permit {
    _slot: OwnedSemaphorePermit,
    remaining: u16,
    window_secs: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum QuotaError {
    Limited { retry_after: u64 },
    Saturated,
    Unavailable,
}

impl Default for HttpQuota {
    fn default() -> Self {
        Self {
            windows: Arc::default(),
            slots: Arc::new(Semaphore::new(MAX_IN_FLIGHT)),
        }
    }
}

impl HttpQuota {
    pub fn acquire(&self, ip: IpAddr) -> Result<Permit, QuotaError> {
        let slot = Arc::clone(&self.slots)
            .try_acquire_owned()
            .map_err(|e| match e {
                TryAcquireError::NoPermits => QuotaError::Saturated,
                TryAcquireError::Closed => QuotaError::Unavailable,
            })?;
        let mut windows = self.windows.lock().map_err(|_| QuotaError::Unavailable)?;
        let (remaining, window_secs) =
            windows.charge(quota_key(ip), Instant::now(), MAX_ADDRESSES)?;
        Ok(Permit {
            _slot: slot,
            remaining,
            window_secs,
        })
    }
}

impl Windows {
    fn charge(
        &mut self,
        ip: IpAddr,
        now: Instant,
        capacity: usize,
    ) -> Result<(u16, u64), QuotaError> {
        if let Some(&(start, oldest)) = self.by_start.first()
            && now.saturating_duration_since(start) >= WINDOW
        {
            self.by_start.pop_first();
            self.counters.remove(&oldest);
        }
        if let Some(counter) = self.counters.get_mut(&ip) {
            let age = now.saturating_duration_since(counter.start);
            if age < WINDOW {
                let window_secs = WINDOW.as_secs() - age.as_secs();
                let exhausted = QuotaError::Limited {
                    retry_after: window_secs,
                };
                counter.remaining = counter.remaining.checked_sub(1).ok_or(exhausted)?;
                return Ok((counter.remaining, window_secs));
            }
            self.by_start.remove(&(counter.start, ip));
        } else if self.counters.len() >= capacity {
            return Err(QuotaError::Saturated);
        }
        let remaining = LIMIT - 1;
        self.by_start.insert((now, ip));
        self.counters.insert(
            ip,
            Counter {
                start: now,
                remaining,
            },
        );
        Ok((remaining, WINDOW.as_secs()))
    }
}

pub fn write_policy(headers: &mut HeaderMap) {
    headers.insert(
        "ratelimit-policy",
        HeaderValue::from_static("\"api\";q=120;w=60"),
    );
    headers.remove("ratelimit");
}

fn write_remaining(
    headers: &mut HeaderMap,
    remaining: u16,
    window_secs: u64,
) -> Result<(), InvalidHeaderValue> {
    let value = format!("\"api\";a={remaining};w={window_secs}");
    headers.insert("ratelimit", HeaderValue::from_str(&value)?);
    Ok(())
}

impl Permit {
    pub fn write_headers(
        &self,
        headers: &mut HeaderMap,
        shared: bool,
    ) -> Result<(), InvalidHeaderValue> {
        write_policy(headers);
        if !shared {
            write_remaining(headers, self.remaining, self.window_secs)?;
        }
        Ok(())
    }
}

impl QuotaError {
    pub fn write_headers(&self, headers: &mut HeaderMap) -> Result<(), InvalidHeaderValue> {
        write_policy(headers);
        let seconds = match *self {
            Self::Limited { retry_after } => {
                write_remaining(headers, 0, retry_after)?;
                retry_after
            }
            Self::Saturated | Self::Unavailable => 1,
        };
        headers.insert(RETRY_AFTER, HeaderValue::from(seconds));
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use std::net::Ipv4Addr;

    use super::*;

    const A: IpAddr = IpAddr::V4(Ipv4Addr::new(192, 0, 2, 1));
    const B: IpAddr = IpAddr::V4(Ipv4Addr::new(192, 0, 2, 2));
    const C: IpAddr = IpAddr::V4(Ipv4Addr::new(192, 0, 2, 3));

    #[test]
    fn exhaustion_rounds_up_and_never_extends_a_window() {
        let now = Instant::now();
        let mut windows = Windows::default();
        for left in (0..LIMIT).rev() {
            assert_eq!(windows.charge(A, now, 2), Ok((left, 60)));
        }
        let end = now + WINDOW;
        for (elapsed, retry_after) in [(0, 60), (1, 60), (1_000, 59), (59_999, 1)] {
            assert_eq!(
                windows.charge(A, now + Duration::from_millis(elapsed), 2),
                Err(QuotaError::Limited { retry_after })
            );
        }
        assert_eq!(windows.charge(B, end, 2), Ok((119, 60)));
        assert_eq!(windows.charge(A, end, 2), Ok((119, 60)));
    }

    #[test]
    fn occupied_slots_are_reclaimed_without_displacing_active_clients() {
        let now = Instant::now();
        let mut windows = Windows::default();
        assert_eq!(windows.charge(A, now, 2), Ok((119, 60)));
        assert_eq!(
            windows.charge(B, now + Duration::from_secs(1), 2),
            Ok((119, 60))
        );
        assert_eq!(
            windows.charge(C, now + Duration::from_secs(59), 2),
            Err(QuotaError::Saturated)
        );
        assert_eq!(windows.charge(C, now + WINDOW, 2), Ok((119, 60)));
        assert_eq!(windows.charge(B, now + WINDOW, 2), Ok((118, 1)));
        assert_eq!(
            windows.charge(A, now + WINDOW, 2),
            Err(QuotaError::Saturated)
        );
    }

    #[test]
    fn renewing_a_non_oldest_expired_address_keeps_the_index_bounded() {
        let mut now = Instant::now();
        let mut windows = Windows::default();
        for _ in 0..8 {
            for ip in [C, B, A] {
                assert_eq!(windows.charge(ip, now, 3), Ok((119, 60)));
                assert_eq!(windows.counters.len(), windows.by_start.len());
                assert!(windows.counters.len() <= 3);
            }
            now += WINDOW;
        }
    }

    #[test]
    fn in_flight_bound_is_shared_and_permits_release_on_drop() -> Result<(), QuotaError> {
        let quota = HttpQuota::default();
        let other = quota.clone();
        let permits = (0..MAX_IN_FLIGHT)
            .map(|n| quota.acquire([A, B, C][n % 3]))
            .collect::<Result<Vec<_>, _>>()?;
        assert_eq!(other.acquire(A).err(), Some(QuotaError::Saturated));
        drop(permits);
        let _permit = other.acquire(A)?;
        Ok(())
    }

    #[test]
    fn mapped_ips_share_a_budget_and_limited_requests_release_slots()
    -> Result<(), std::net::AddrParseError> {
        let quota = HttpQuota::default();
        let mapped = "::ffff:192.0.2.1".parse()?;
        for _ in 0..LIMIT {
            assert!(quota.acquire(A).is_ok());
        }
        for _ in 0..=MAX_IN_FLIGHT {
            assert!(matches!(
                quota.acquire(mapped),
                Err(QuotaError::Limited { .. })
            ));
        }
        assert!(quota.acquire(B).is_ok());
        Ok(())
    }

    #[test]
    fn one_ipv6_prefix_spends_one_budget_and_one_table_entry() -> Result<(), QuotaError> {
        let quota = HttpQuota::default();
        let host = |suffix: u16| IpAddr::from([0x2001, 0xdb8, 0, 1, 0, 0, 0, suffix]);
        for suffix in 0..LIMIT {
            quota.acquire(host(suffix))?;
        }
        assert!(matches!(
            quota.acquire(host(LIMIT)),
            Err(QuotaError::Limited { .. })
        ));
        let windows = quota.windows.lock().map_err(|_| QuotaError::Unavailable)?;
        assert_eq!(windows.counters.len(), 1);
        Ok(())
    }

    #[test]
    fn only_private_responses_expose_remaining_units() -> Result<(), Box<dyn std::error::Error>> {
        let quota = HttpQuota::default();
        let permit = quota.acquire(A).map_err(|err| format!("{err:?}"))?;
        let mut headers = HeaderMap::new();
        permit.write_headers(&mut headers, false)?;
        assert_eq!(
            headers["ratelimit-policy"],
            format!("\"api\";q={LIMIT};w={}", WINDOW.as_secs())
        );
        assert_eq!(headers["ratelimit"], "\"api\";a=119;w=60");
        permit.write_headers(&mut headers, true)?;
        assert_eq!(headers["ratelimit-policy"], "\"api\";q=120;w=60");
        assert!(!headers.contains_key("ratelimit"));
        assert!(!headers.contains_key(RETRY_AFTER));
        Ok(())
    }

    #[test]
    fn retry_after_matches_the_effective_window() -> Result<(), InvalidHeaderValue> {
        let mut headers = HeaderMap::new();
        QuotaError::Limited { retry_after: 37 }.write_headers(&mut headers)?;
        assert_eq!(headers["ratelimit-policy"], "\"api\";q=120;w=60");
        assert_eq!(headers["ratelimit"], "\"api\";a=0;w=37");
        assert_eq!(headers[RETRY_AFTER], "37");
        for err in [QuotaError::Saturated, QuotaError::Unavailable] {
            err.write_headers(&mut headers)?;
            assert_eq!(headers[RETRY_AFTER], "1");
            assert!(!headers.contains_key("ratelimit"));
        }
        Ok(())
    }
}
