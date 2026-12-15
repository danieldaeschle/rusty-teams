//! Waits between failed starts of live updates: doubling from a base up to a cap, with jitter so
//! several sockets that failed together do not retry in step.
use std::collections::hash_map::RandomState;
use std::future::Future;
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

/// Runs `work` to its end; the flag is true when the machine woke from system sleep meanwhile.
pub(crate) async fn noticing_resume<T>(work: impl Future<Output = T>) -> (T, bool) {
    noticing_resume_by(work, SystemTime::now).await
}

/// Compares the wall clock with timer slices, not with the time `work` took: `Instant` counts
/// system sleep on Windows but not on Linux, and slow work must not look like a sleep.
async fn noticing_resume_by<T>(
    work: impl Future<Output = T>,
    wall_now: impl Fn() -> SystemTime,
) -> (T, bool) {
    let mut work = std::pin::pin!(work);
    let mut woke = false;
    loop {
        let wall_before = wall_now();
        let done = tokio::time::timeout(SLICE, work.as_mut()).await;
        let wall = wall_now().duration_since(wall_before).unwrap_or_default();
        woke |= resumed(SLICE, wall);
        if let Ok(output) = done {
            return (output, woke);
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

    /// Work of `takes` on the timer, with the wall clock moved by `jump` seconds after `jump_at`.
    async fn noticed(takes: u64, jump_at: u64, jump: i64) -> bool {
        let started = tokio::time::Instant::now();
        let epoch = SystemTime::UNIX_EPOCH + Duration::from_secs(1_000_000);
        let wall_now = || {
            let up = started.elapsed();
            let jumped = up >= Duration::from_secs(jump_at);
            let moved = Duration::from_secs(if jumped { jump.unsigned_abs() } else { 0 });
            if jump < 0 {
                epoch + up - moved
            } else {
                epoch + up + moved
            }
        };
        let work = async {
            tokio::time::sleep(Duration::from_secs(takes)).await;
            "done"
        };
        let (output, woke) = noticing_resume_by(work, wall_now).await;
        assert_eq!(output, "done");
        assert_eq!(started.elapsed(), Duration::from_secs(takes));
        woke
    }

    #[tokio::test(start_paused = true)]
    async fn a_sleep_during_the_work_is_a_resume() {
        assert!(noticed(10, 5, 20 * 60).await, "in the last, partial slice");
        assert!(noticed(100, 40, 20 * 60).await, "in an earlier slice");
    }

    #[tokio::test(start_paused = true)]
    async fn slow_work_or_a_small_clock_change_is_not_a_resume() {
        assert!(!noticed(1, 0, 0).await);
        assert!(!noticed(20 * 60, 0, 0).await, "slow work");
        assert!(!noticed(100, 40, 30).await, "clock set forward a little");
        assert!(!noticed(100, 40, -60 * 60).await, "clock set back");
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
