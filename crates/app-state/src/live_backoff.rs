//! Waits between failed starts of live updates: doubling from a base up to a cap, with jitter so
//! several sockets that failed together do not retry in step.
use std::collections::hash_map::RandomState;
use std::hash::{BuildHasher, Hasher};
use std::time::{Duration, SystemTime};

/// Long waits are slept in slices of this, so a resume from system sleep is seen soon after.
const SLICE: Duration = Duration::from_secs(30);
/// The wall clock running ahead of the timer by more than this means the machine was asleep.
const RESUME_GAP: Duration = Duration::from_secs(60);

/// The wait after `failures` failed starts in a row: `base`, then doubled each time, at most `cap`.
pub(crate) fn doubling(base: Duration, cap: Duration, failures: u32) -> Duration {
    let doublings = failures.saturating_sub(1).min(16);
    base.saturating_mul(1u32 << doublings).min(cap)
}

/// `wait` moved by up to a tenth either way.
pub(crate) fn jittered(wait: Duration) -> Duration {
    let unit = RandomState::new().build_hasher().finish() as f64 / u64::MAX as f64;
    wait.mul_f64(0.9 + 0.2 * unit)
}

/// Sleeps `wait`; true when it ended early because the machine woke from system sleep, where
/// the network has likely changed and the failures counted before say little.
pub(crate) async fn sleep_noticing_resume(wait: Duration) -> bool {
    let deadline = tokio::time::Instant::now() + wait;
    loop {
        let left = deadline.saturating_duration_since(tokio::time::Instant::now());
        if left.is_zero() {
            return false;
        }
        let slice = left.min(SLICE);
        let wall_before = SystemTime::now();
        tokio::time::sleep(slice).await;
        let wall = SystemTime::now()
            .duration_since(wall_before)
            .unwrap_or_default();
        if resumed(slice, wall) {
            return true;
        }
    }
}

fn resumed(slept: Duration, wall: Duration) -> bool {
    wall > slept + RESUME_GAP
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn waits_double_up_to_the_cap() {
        let base = Duration::from_secs(15);
        let cap = Duration::from_secs(300);
        let waits: Vec<u64> = (1..=8)
            .map(|failures| doubling(base, cap, failures).as_secs())
            .collect();
        assert_eq!(waits, [15, 30, 60, 120, 240, 300, 300, 300]);
        assert_eq!(doubling(base, cap, 0), base);
        assert_eq!(doubling(base, cap, u32::MAX), cap);
    }

    #[test]
    fn a_wall_clock_far_ahead_of_the_timer_is_a_resume() {
        let slice = Duration::from_secs(30);
        assert!(!resumed(slice, Duration::from_secs(31)));
        assert!(!resumed(slice, slice + RESUME_GAP));
        assert!(resumed(slice, Duration::from_secs(20 * 60)));
    }

    #[tokio::test(start_paused = true)]
    async fn a_plain_wait_runs_to_its_end() {
        let started = tokio::time::Instant::now();
        assert!(!sleep_noticing_resume(Duration::from_secs(95)).await);
        assert_eq!(started.elapsed(), Duration::from_secs(95));
    }

    #[test]
    fn jitter_stays_within_a_tenth() {
        let wait = Duration::from_secs(100);
        for _ in 0..200 {
            let moved = jittered(wait);
            assert!(
                (Duration::from_secs(90)..=Duration::from_secs(110)).contains(&moved),
                "{moved:?}"
            );
        }
    }
}
