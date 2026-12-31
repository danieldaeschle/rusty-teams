//! Whether a navigation to the park page got there.

use std::future::Future;
use std::time::{Duration, Instant};

use session::ParkClock;

/// How long the navigation to the park page may take before it counts as not landed.
const PARK_SETTLE: Duration = Duration::from_secs(10);
const PARK_CHECK: Duration = Duration::from_secs(1);

/// How long and how often `landed` looks at the tab, small in tests.
#[derive(Clone, Copy)]
pub struct Wait {
    settle: Duration,
    check: Duration,
}

pub const PARK_WAIT: Wait = Wait {
    settle: PARK_SETTLE,
    check: PARK_CHECK,
};
/// What one park attempt says about the park page.
#[derive(Debug, PartialEq, Eq)]
pub enum Attempt {
    Landed,
    /// The tab stayed on Teams and did not reach the park page in time.
    Failed,
    /// Nothing to learn: no tab to park, a tab on MCAS, a browser we could not reach or lost,
    /// a tab that went away, or a wake or call during the attempt. Not a failure.
    Inconclusive,
}

/// Waits up to `wait.settle` for the page to be the park page. `read_page` gives `None` when it
/// could not be read, `Some(None)` without a page, else whether it is the park page.
pub async fn landed<F, Fut>(read_page: F, clock: &ParkClock, attempt: u64, wait: Wait) -> Attempt
where
    F: Fn() -> Fut,
    Fut: Future<Output = Option<Option<bool>>>,
{
    let deadline = Instant::now() + wait.settle;
    let mut seen_unparked = false;
    while Instant::now() < deadline {
        tokio::time::sleep(wait.check).await;
        if clock.used_since(attempt) {
            return Attempt::Inconclusive;
        }
        match read_page().await {
            // the tab went away, also when we saw it on Teams before, that is no failed park
            Some(None) => return Attempt::Inconclusive,
            Some(Some(true)) => return Attempt::Landed,
            Some(Some(false)) => seen_unparked = true,
            None => {}
        }
    }
    match seen_unparked {
        true => Attempt::Failed,
        false => Attempt::Inconclusive,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const FAST: Wait = Wait {
        settle: Duration::from_millis(60),
        check: Duration::from_millis(5),
    };

    #[tokio::test]
    async fn a_tab_on_the_park_page_has_landed() {
        let clock = ParkClock::new();
        let attempt = clock.mark_use();
        let read = || async { Some(Some(true)) };
        assert_eq!(landed(read, &clock, attempt, FAST).await, Attempt::Landed);
    }

    #[tokio::test]
    async fn a_tab_that_stays_on_teams_has_failed() {
        let clock = ParkClock::new();
        let attempt = clock.mark_use();
        let read = || async { Some(Some(false)) };
        assert_eq!(landed(read, &clock, attempt, FAST).await, Attempt::Failed);
    }

    #[tokio::test]
    async fn an_unreadable_tab_list_says_nothing() {
        let clock = ParkClock::new();
        let attempt = clock.mark_use();
        let read = || async { None };
        assert_eq!(
            landed(read, &clock, attempt, FAST).await,
            Attempt::Inconclusive
        );
    }

    #[tokio::test]
    async fn a_tab_that_went_away_says_nothing() {
        let clock = ParkClock::new();
        let attempt = clock.mark_use();
        let read = || async { Some(None) };
        assert_eq!(
            landed(read, &clock, attempt, FAST).await,
            Attempt::Inconclusive
        );
    }

    #[tokio::test]
    async fn a_tab_seen_on_teams_that_then_went_away_says_nothing() {
        let clock = ParkClock::new();
        let attempt = clock.mark_use();
        let reads = std::cell::Cell::new(0);
        let read = || {
            reads.set(reads.get() + 1);
            let first = reads.get() == 1;
            async move { Some(first.then_some(false)) }
        };
        assert_eq!(
            landed(read, &clock, attempt, FAST).await,
            Attempt::Inconclusive
        );
    }

    #[tokio::test]
    async fn a_wake_during_the_wait_says_nothing() {
        let clock = ParkClock::new();
        let attempt = clock.mark_use();
        let read = || async {
            clock.touch();
            Some(Some(false))
        };
        assert_eq!(
            landed(read, &clock, attempt, FAST).await,
            Attempt::Inconclusive
        );
    }
}
