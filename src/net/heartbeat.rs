use std::time::{Duration, Instant};

#[derive(Debug, Clone, Copy)]
pub struct Rhythm {
    pub ping_interval: Duration,
    pub idle_timeout: Duration,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Beat {
    Wait,
    Ping,
    Dead,
}

#[derive(Debug)]
pub(super) struct Heartbeat {
    rhythm: Rhythm,
    next_ping: Instant,
    last_frame: Instant,
}

impl Heartbeat {
    pub fn new(rhythm: Rhythm, now: Instant) -> Self {
        Self {
            rhythm,
            next_ping: now + rhythm.ping_interval,
            last_frame: now,
        }
    }

    pub const fn frame_received(&mut self, now: Instant) {
        self.last_frame = now;
    }

    fn death(&self) -> Instant {
        self.last_frame + self.rhythm.idle_timeout
    }

    pub fn next(&self) -> Instant {
        self.next_ping.min(self.death())
    }

    pub fn beat(&mut self, now: Instant) -> Beat {
        if now >= self.death() {
            return Beat::Dead;
        }
        if now < self.next_ping {
            return Beat::Wait;
        }
        self.next_ping = now + self.rhythm.ping_interval;
        Beat::Ping
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const RHYTHM: Rhythm = Rhythm {
        ping_interval: Duration::from_secs(20),
        idle_timeout: Duration::from_secs(45),
    };

    #[test]
    fn a_silent_peer_is_pinged_twice_then_declared_dead() {
        let start = Instant::now();
        let at = |secs| start + Duration::from_secs(secs);
        let mut heartbeat = Heartbeat::new(RHYTHM, start);
        for (secs, beat) in [(20, Beat::Ping), (40, Beat::Ping), (45, Beat::Dead)] {
            assert_eq!(heartbeat.next(), at(secs));
            assert_eq!(heartbeat.beat(at(secs)), beat, "{secs}");
        }
    }

    #[test]
    fn a_frame_postpones_the_death_and_not_the_ping() {
        let start = Instant::now();
        let at = |secs| start + Duration::from_secs(secs);
        let mut heartbeat = Heartbeat::new(RHYTHM, start);
        assert_eq!(heartbeat.beat(at(20)), Beat::Ping);
        heartbeat.frame_received(at(21));
        assert_eq!(heartbeat.next(), at(40));
        assert_eq!(heartbeat.beat(at(39)), Beat::Wait);
        assert_eq!(heartbeat.beat(at(41)), Beat::Ping);
        assert_eq!(heartbeat.beat(at(61)), Beat::Ping);
        assert_eq!(heartbeat.next(), at(66));
        assert_eq!(heartbeat.beat(at(66)), Beat::Dead);
    }
}
