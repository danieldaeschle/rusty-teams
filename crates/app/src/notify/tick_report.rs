//! Counts the notification center's wakeups for a once-a-minute diagnostics line.

use std::time::{Duration, Instant};

const REPORT_EVERY: Duration = Duration::from_secs(60);

pub struct TickReport {
    since: Instant,
    idle: u32,
    busy: u32,
    last_logged: Option<(u32, u32)>,
}

impl TickReport {
    pub fn new(now: Instant) -> Self {
        TickReport {
            since: now,
            idle: 0,
            busy: 0,
            last_logged: None,
        }
    }

    /// `busy`: toasts, rings or reminders keep the fast tick. Once a minute, returns the
    /// line when the counts differ from the last line logged.
    pub fn note(&mut self, busy: bool, now: Instant) -> Option<String> {
        if busy {
            self.busy += 1;
        } else {
            self.idle += 1;
        }
        let elapsed = now.duration_since(self.since);
        if elapsed < REPORT_EVERY {
            return None;
        }
        let counts = (self.idle, self.busy);
        self.since = now;
        self.idle = 0;
        self.busy = 0;
        if self.last_logged == Some(counts) {
            return None;
        }
        self.last_logged = Some(counts);
        Some(format!(
            "notify: {} idle and {} busy wakeups in {} s",
            counts.0,
            counts.1,
            elapsed.as_secs()
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn minute(report: &mut TickReport, start: Instant, minutes: u64, idle: u32) -> Option<String> {
        let end = start + Duration::from_secs(60 * minutes);
        for _ in 1..idle {
            assert_eq!(report.note(false, end - Duration::from_secs(1)), None);
        }
        report.note(false, end)
    }

    #[test]
    fn reports_once_a_minute_and_starts_over() {
        let start = Instant::now();
        let mut report = TickReport::new(start);
        assert_eq!(report.note(false, start + Duration::from_secs(10)), None);
        assert_eq!(report.note(true, start + Duration::from_secs(20)), None);
        assert_eq!(
            report
                .note(false, start + Duration::from_secs(60))
                .as_deref(),
            Some("notify: 2 idle and 1 busy wakeups in 60 s")
        );
        assert_eq!(report.note(false, start + Duration::from_secs(61)), None);
        assert_eq!(
            report
                .note(true, start + Duration::from_secs(125))
                .as_deref(),
            Some("notify: 1 idle and 1 busy wakeups in 65 s")
        );
    }

    #[test]
    fn an_unchanged_minute_is_not_logged_again() {
        let start = Instant::now();
        let mut report = TickReport::new(start);
        assert!(minute(&mut report, start, 1, 4).is_some());
        assert_eq!(minute(&mut report, start, 2, 4), None);
        assert_eq!(minute(&mut report, start, 3, 4), None);
        assert_eq!(
            minute(&mut report, start, 4, 5).as_deref(),
            Some("notify: 5 idle and 0 busy wakeups in 60 s")
        );
    }
}
