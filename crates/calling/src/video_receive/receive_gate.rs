use std::time::{Duration, Instant};

/// Limits a video source to a frame rate and keeps its average there, whatever the source sends.
pub struct ReceiveGate {
    period: Duration,
    next: Option<Instant>,
}

impl ReceiveGate {
    pub fn new(fps: u32) -> Self {
        Self {
            period: Duration::from_secs(1) / fps.max(1),
            next: None,
        }
    }

    pub fn admit(&mut self, now: Instant) -> bool {
        // Keep the cadence through jitter, but never bank unused slots during a pause.
        let due = self.next.unwrap_or(now);
        if due.saturating_duration_since(now) > self.period / 3 {
            return false;
        }
        let anchor = if now.saturating_duration_since(due) > self.period / 3 {
            now
        } else {
            due
        };
        self.next = Some(anchor + self.period);
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn late_frames_do_not_displace_the_next_camera_or_share_frame() {
        for fps in [15, 30] {
            let mut gate = ReceiveGate::new(fps);
            let start = Instant::now();
            let period = Duration::from_secs(1) / fps;
            for i in 0..60 {
                let jitter = if i % 2 == 1 {
                    period / 4
                } else {
                    Duration::ZERO
                };
                assert!(gate.admit(start + period * i + jitter));
            }
        }
    }

    #[test]
    fn a_source_a_little_faster_than_the_limit_is_shown_at_the_limit() {
        for source_fps in [36, 40, 50] {
            let mut gate = ReceiveGate::new(30);
            let start = Instant::now();
            let shown = (0..source_fps * 10)
                .filter(|frame| gate.admit(start + Duration::from_secs(1) / source_fps * *frame))
                .count();
            assert!((290..=301).contains(&shown), "{source_fps} fps: {shown}");
        }
    }

    #[test]
    fn no_catch_up_burst_after_a_pause() {
        let mut gate = ReceiveGate::new(30);
        let start = Instant::now();
        assert!(gate.admit(start));
        let resume = start + Duration::from_secs(5);
        assert!(gate.admit(resume));
        assert!(!gate.admit(resume + Duration::from_millis(5)));
        assert!(gate.admit(resume + Duration::from_millis(33)));
    }

    #[test]
    fn fast_sources_remain_rate_limited() {
        for fps in [15, 30] {
            let mut gate = ReceiveGate::new(fps);
            let start = Instant::now();
            let count = (0..1000)
                .filter(|i| gate.admit(start + Duration::from_millis(*i)))
                .count();
            assert!((fps as usize..=fps as usize + 1).contains(&count));
        }
    }
}
