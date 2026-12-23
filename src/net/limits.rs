use std::collections::BTreeMap;
use std::net::IpAddr;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Instant;

use playdqmj1_core::proto::KeyId;

use crate::ServerError;
use crate::integrity::Integrity;
use crate::metrics::Counter;
use crate::net::peer::{quota_key, site_of};

pub(crate) const SITE_SHARE: usize = 16;

#[derive(Debug)]
struct LimiterInner {
    total: usize,
    per_ip: BTreeMap<IpAddr, usize>,
    per_key: BTreeMap<KeyId, usize>,
    max_total: usize,
    max_per_ip: usize,
    max_per_key: usize,
}

#[derive(Debug, Clone)]
pub struct ConnectionLimiter {
    inner: Arc<Mutex<LimiterInner>>,
    refusals: Arc<Refusals>,
    integrity: Arc<Integrity>,
}

#[derive(Debug, Default)]
pub(crate) struct Refusals {
    pub(crate) capacity: Counter,
    pub(crate) client: Counter,
    pub(crate) player: Counter,
    pub(crate) address: Counter,
}

impl ConnectionLimiter {
    pub fn new(max_total: usize, max_per_ip: usize, max_per_key: usize) -> Self {
        Self {
            inner: Arc::new(Mutex::new(LimiterInner {
                total: 0,
                per_ip: BTreeMap::new(),
                per_key: BTreeMap::new(),
                max_total,
                max_per_ip,
                max_per_key,
            })),
            refusals: Arc::default(),
            integrity: Arc::default(),
        }
    }

    fn lock(&self) -> Result<MutexGuard<'_, LimiterInner>, ServerError> {
        self.integrity.lock(&self.inner)
    }

    pub(crate) fn is_lost(&self) -> bool {
        self.integrity.is_lost()
    }

    pub fn try_acquire_ip(&self, ip: IpAddr) -> Option<IpLease> {
        let ip = quota_key(ip);
        let mut guard = self.lock().ok()?;
        let current_ip = guard.per_ip.get(&ip).copied().unwrap_or(0);
        let current_site = site_of(ip).map_or(0, |site| {
            guard
                .per_ip
                .range(site)
                .map(|(_, open)| open)
                .sum::<usize>()
        });
        if guard.total >= guard.max_total {
            self.refusals.capacity.increment();
            return None;
        }
        let max_per_site = guard.max_per_ip.saturating_mul(SITE_SHARE);
        if current_ip >= guard.max_per_ip || current_site >= max_per_site {
            self.refusals.client.increment();
            return None;
        }
        guard.total += 1;
        guard.per_ip.insert(ip, current_ip + 1);
        Some(IpLease {
            limiter: Arc::clone(&self.inner),
            ip,
        })
    }

    pub fn try_acquire_key(&self, key_id: KeyId) -> Option<KeyLease> {
        let mut guard = self.lock().ok()?;
        let current = guard.per_key.get(&key_id).copied().unwrap_or(0);
        if current >= guard.max_per_key {
            self.refusals.player.increment();
            return None;
        }
        guard.per_key.insert(key_id, current + 1);
        Some(KeyLease {
            limiter: Arc::clone(&self.inner),
            key_id,
        })
    }

    pub(crate) fn refusals(&self) -> &Refusals {
        &self.refusals
    }

    pub fn active_players(&self) -> usize {
        self.lock().map_or(0, |g| g.per_key.len())
    }

    pub fn active_connections(&self) -> usize {
        self.lock().map_or(0, |g| g.total)
    }

    pub(crate) fn is_connected(&self, key_id: KeyId) -> bool {
        self.lock()
            .map_or(true, |g| g.per_key.contains_key(&key_id))
    }

    pub fn active_for_key(&self, key_id: KeyId) -> usize {
        self.lock()
            .ok()
            .and_then(|g| g.per_key.get(&key_id).copied())
            .unwrap_or(0)
    }
}

#[derive(Debug)]
pub struct IpLease {
    limiter: Arc<Mutex<LimiterInner>>,
    ip: IpAddr,
}

impl Drop for IpLease {
    fn drop(&mut self) {
        if let Ok(mut guard) = self.limiter.lock() {
            guard.total = guard.total.saturating_sub(1);
            if let Some(count) = guard.per_ip.get_mut(&self.ip) {
                *count = count.saturating_sub(1);
                if *count == 0 {
                    guard.per_ip.remove(&self.ip);
                }
            }
        }
    }
}

#[derive(Debug)]
pub struct KeyLease {
    limiter: Arc<Mutex<LimiterInner>>,
    key_id: KeyId,
}

impl Drop for KeyLease {
    fn drop(&mut self) {
        if let Ok(mut guard) = self.limiter.lock()
            && let Some(count) = guard.per_key.get_mut(&self.key_id)
        {
            *count = count.saturating_sub(1);
            if *count == 0 {
                guard.per_key.remove(&self.key_id);
            }
        }
    }
}

#[derive(Debug)]
pub struct FrameRateLimiter {
    tokens_millis: u64,
    burst_millis: u64,
    rate_per_sec: u64,
    last_refill: Instant,
}

impl FrameRateLimiter {
    pub fn new(rate_per_sec: u32, burst: u32) -> Self {
        let burst_millis = u64::from(burst).saturating_mul(1_000);
        Self {
            tokens_millis: burst_millis,
            burst_millis,
            rate_per_sec: u64::from(rate_per_sec),
            last_refill: Instant::now(),
        }
    }

    pub fn allow(&mut self, now: Instant) -> bool {
        let elapsed_ms = u64::try_from(now.saturating_duration_since(self.last_refill).as_millis())
            .unwrap_or(u64::MAX);
        if elapsed_ms > 0 {
            let added = elapsed_ms.saturating_mul(self.rate_per_sec);
            self.tokens_millis = self
                .tokens_millis
                .saturating_add(added)
                .min(self.burst_millis);
            self.last_refill = now;
        }
        if self.tokens_millis < 1_000 {
            return false;
        }
        self.tokens_millis -= 1_000;
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_panic_inside_the_limiter_is_noticed_by_its_readers() {
        let limiter = ConnectionLimiter::new(4, 2, 1);
        assert_eq!(limiter.active_players(), 0);
        assert!(!limiter.is_lost());
        crate::integrity::abandon(&limiter.inner);
        assert_eq!(limiter.active_players(), 0);
        assert!(limiter.is_lost());
        assert!(
            limiter
                .try_acquire_ip(IpAddr::from([192, 0, 2, 1]))
                .is_none()
        );
    }

    #[test]
    fn one_ipv6_site_leaves_sessions_to_other_clients() {
        let limiter = ConnectionLimiter::new(1_000, 2, 1);
        let mut leases = Vec::new();
        for subnet in 0..100 {
            for _ in 0..2 {
                let address = IpAddr::from([0x2001, 0xdb8, 1, subnet, 0, 0, 0, 1]);
                leases.extend(limiter.try_acquire_ip(address));
            }
        }
        assert_eq!(leases.len(), 32);
        assert_eq!(limiter.refusals().client.value(), 168);
        for other in [
            IpAddr::from([0x2001, 0xdb8, 2, 0, 0, 0, 0, 1]),
            IpAddr::from([192, 0, 2, 1]),
        ] {
            leases.extend(limiter.try_acquire_ip(other));
        }
        assert_eq!(leases.len(), 34);
        leases.truncate(31);
        assert!(
            limiter
                .try_acquire_ip(IpAddr::from([0x2001, 0xdb8, 1, 99, 0, 0, 0, 1]))
                .is_some()
        );
    }
}
