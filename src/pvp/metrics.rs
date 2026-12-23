use crate::metrics::Counter;
use crate::pvp::session::Eviction;

#[derive(Debug, Default)]
pub(crate) struct PvpMetrics {
    evictions: [Counter; Eviction::ALL.len()],
}

impl PvpMetrics {
    pub fn count_eviction(&self, cause: Eviction) {
        self.evictions[cause as usize].increment();
    }

    pub fn evictions(&self) -> [(&'static str, u64); Eviction::ALL.len()] {
        Eviction::ALL.map(|cause| (cause.label(), self.evictions[cause as usize].value()))
    }
}
