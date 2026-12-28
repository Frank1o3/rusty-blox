use std::time::{Duration, Instant};

const REPORT_INTERVAL: Duration = Duration::from_secs(30);

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum JoinWatchEvent {
    ExperienceStarted { count: u32 },
    GameLoaded { count: u32 },
    StillWaiting { seconds: u64 },
}

#[derive(Debug, Default)]
pub(crate) struct JoinWatchdog {
    starts_seen: u32,
    loads_seen: u32,
    pending_since: Option<Instant>,
    report_at: Option<Instant>,
}

impl JoinWatchdog {
    pub(crate) fn observe(&mut self, starts: u32, loads: u32, now: Instant) -> Vec<JoinWatchEvent> {
        let start_changed = starts != self.starts_seen;
        let load_changed = loads != self.loads_seen;
        self.starts_seen = starts;
        self.loads_seen = loads;
        let mut events = Vec::new();

        if start_changed {
            events.push(JoinWatchEvent::ExperienceStarted { count: starts });
        }
        if load_changed {
            self.pending_since = None;
            self.report_at = None;
            events.push(JoinWatchEvent::GameLoaded { count: loads });
        }
        if start_changed && !load_changed {
            self.pending_since = Some(now);
            self.report_at = Some(now + REPORT_INTERVAL);
        }
        if let (Some(started), Some(report_at)) = (self.pending_since, self.report_at)
            && now >= report_at
        {
            events.push(JoinWatchEvent::StillWaiting {
                seconds: now.duration_since(started).as_secs(),
            });
            self.report_at = Some(now + REPORT_INTERVAL);
        }
        events
    }
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, Instant};

    use super::{JoinWatchEvent, JoinWatchdog};

    #[test]
    fn reports_start_then_load_without_a_timeout() {
        let start = Instant::now();
        let mut watchdog = JoinWatchdog::default();
        assert_eq!(
            watchdog.observe(1, 0, start),
            [JoinWatchEvent::ExperienceStarted { count: 1 }]
        );
        assert_eq!(
            watchdog.observe(1, 1, start + Duration::from_secs(2)),
            [JoinWatchEvent::GameLoaded { count: 1 }]
        );
        assert!(
            watchdog
                .observe(1, 1, start + Duration::from_secs(40))
                .is_empty()
        );
    }

    #[test]
    fn reports_a_stall_every_thirty_seconds_until_a_load_callback_arrives() {
        let start = Instant::now();
        let mut watchdog = JoinWatchdog::default();
        watchdog.observe(1, 0, start);
        assert_eq!(watchdog.observe(1, 0, start + Duration::from_secs(29)), []);
        assert_eq!(
            watchdog.observe(1, 0, start + Duration::from_secs(30)),
            [JoinWatchEvent::StillWaiting { seconds: 30 }]
        );
        assert_eq!(
            watchdog.observe(1, 0, start + Duration::from_secs(61)),
            [JoinWatchEvent::StillWaiting { seconds: 61 }]
        );
        assert_eq!(
            watchdog.observe(1, 1, start + Duration::from_secs(62)),
            [JoinWatchEvent::GameLoaded { count: 1 }]
        );
    }

    #[test]
    fn a_second_join_restarts_the_pending_timer() {
        let start = Instant::now();
        let mut watchdog = JoinWatchdog::default();
        watchdog.observe(1, 0, start);
        assert_eq!(
            watchdog.observe(2, 0, start + Duration::from_secs(20)),
            [JoinWatchEvent::ExperienceStarted { count: 2 }]
        );
        assert!(
            watchdog
                .observe(2, 0, start + Duration::from_secs(49))
                .is_empty()
        );
        assert_eq!(
            watchdog.observe(2, 0, start + Duration::from_secs(50)),
            [JoinWatchEvent::StillWaiting { seconds: 30 }]
        );
    }
}
