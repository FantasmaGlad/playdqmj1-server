use std::fmt::{Display, Result, Write};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

const BOUNDS: [Duration; 19] = [
    Duration::from_micros(10),
    Duration::from_micros(25),
    Duration::from_micros(50),
    Duration::from_micros(100),
    Duration::from_micros(250),
    Duration::from_micros(500),
    Duration::from_millis(1),
    Duration::from_micros(2_500),
    Duration::from_millis(5),
    Duration::from_millis(10),
    Duration::from_millis(25),
    Duration::from_millis(50),
    Duration::from_millis(100),
    Duration::from_millis(250),
    Duration::from_millis(500),
    Duration::from_secs(1),
    Duration::from_millis(2_500),
    Duration::from_secs(5),
    Duration::from_secs(10),
];

#[derive(Debug, Default)]
pub(crate) struct Counter(AtomicU64);

impl Counter {
    pub(crate) fn increment(&self) {
        self.0.fetch_add(1, Ordering::Relaxed);
    }

    pub(crate) fn value(&self) -> u64 {
        self.0.load(Ordering::Relaxed)
    }
}

#[derive(Debug, Default)]
pub(crate) struct Histogram {
    buckets: [AtomicU64; BOUNDS.len() + 1],
    nanos: AtomicU64,
}

impl Histogram {
    pub(crate) fn observe(&self, elapsed: Duration) {
        let bucket = BOUNDS.partition_point(|&bound| bound < elapsed);
        self.buckets[bucket].fetch_add(1, Ordering::Relaxed);
        let nanos = u64::try_from(elapsed.as_nanos()).unwrap_or(u64::MAX);
        self.nanos.fetch_add(nanos, Ordering::Relaxed);
    }
}

#[derive(Debug, Default)]
pub(crate) struct Exposition(String);

impl Exposition {
    pub(crate) fn build(&mut self, version: &str, revision: &str) -> Result {
        writeln!(
            self.0,
            "# TYPE playdqmj1_build info\nplaydqmj1_build_info{{version=\"{version}\",revision=\"{revision}\"}} 1"
        )
    }

    pub(crate) fn gauge(&mut self, name: &str, value: impl Display) -> Result {
        writeln!(self.0, "# TYPE {name} gauge\n{name} {value}")
    }

    pub(crate) fn counter(&mut self, name: &str, value: u64) -> Result {
        writeln!(self.0, "# TYPE {name} counter\n{name}_total {value}")
    }

    pub(crate) fn causes(&mut self, name: &str, causes: &[(&str, u64)]) -> Result {
        writeln!(self.0, "# TYPE {name} counter")?;
        causes.iter().try_for_each(|(cause, value)| {
            writeln!(self.0, "{name}_total{{cause=\"{cause}\"}} {value}")
        })
    }

    pub(crate) fn histogram(&mut self, name: &str, histogram: &Histogram) -> Result {
        writeln!(self.0, "# TYPE {name} histogram")?;
        let mut count = 0;
        for (index, bucket) in histogram.buckets.iter().enumerate() {
            count += bucket.load(Ordering::Relaxed);
            match BOUNDS.get(index).map(Duration::as_secs_f64) {
                Some(bound) => writeln!(self.0, "{name}_bucket{{le=\"{bound:?}\"}} {count}")?,
                None => writeln!(self.0, "{name}_bucket{{le=\"+Inf\"}} {count}")?,
            }
        }
        let seconds = Duration::from_nanos(histogram.nanos.load(Ordering::Relaxed)).as_secs_f64();
        writeln!(self.0, "{name}_sum {seconds:?}\n{name}_count {count}")
    }

    pub(crate) fn finish(mut self) -> String {
        self.0.push_str("# EOF\n");
        self.0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn histogram_buckets_are_cumulative_and_include_their_bound() -> Result {
        let histogram = Histogram::default();
        for micros in [10, 11, 5_000, 20_000_000] {
            histogram.observe(Duration::from_micros(micros));
        }
        let mut page = Exposition::default();
        page.histogram("wait_seconds", &histogram)?;
        let text = page.finish();
        for line in [
            "# TYPE wait_seconds histogram",
            "wait_seconds_bucket{le=\"1e-5\"} 1",
            "wait_seconds_bucket{le=\"2.5e-5\"} 2",
            "wait_seconds_bucket{le=\"0.0025\"} 2",
            "wait_seconds_bucket{le=\"0.005\"} 3",
            "wait_seconds_bucket{le=\"10.0\"} 3",
            "wait_seconds_bucket{le=\"+Inf\"} 4",
            "wait_seconds_sum 20.005021",
            "wait_seconds_count 4",
        ] {
            assert!(text.lines().any(|found| found == line), "{line}\n{text}");
        }
        assert!(text.ends_with("\n# EOF\n"));
        Ok(())
    }
}
