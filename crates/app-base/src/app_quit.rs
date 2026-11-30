//! Whether the app itself asked to quit or restart.
//!
//! On macOS a quit can also start outside the app: the Dock menu, an Apple Event, or a
//! log out, restart or shutdown. The app tells them apart by this mark, which the
//! platform wrapper in [`crate::zoom`] sets on every quit and restart the app requests.

use std::sync::Mutex;
use std::time::{Duration, Instant};

/// How long a mark counts. The quit it stands for reaches AppKit within milliseconds;
/// a restart whose script fails to start never quits (GPUI only logs it), and its
/// mark must not make a later quit from the Dock skip the question.
const MARK_LIFETIME: Duration = Duration::from_secs(10);

static MARKED_AT: Mutex<Option<Instant>> = Mutex::new(None);

/// Notes that the app asked to quit or restart.
pub fn mark() {
    *MARKED_AT.lock().unwrap_or_else(|error| error.into_inner()) = Some(Instant::now());
}

/// True while the app's own quit or restart is on its way (see [`MARK_LIFETIME`]).
pub fn requested() -> bool {
    let marked_at = *MARKED_AT.lock().unwrap_or_else(|error| error.into_inner());
    counts(marked_at, Instant::now())
}

fn counts(marked_at: Option<Instant>, now: Instant) -> bool {
    marked_at.is_some_and(|marked_at| now.saturating_duration_since(marked_at) < MARK_LIFETIME)
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, Instant};

    use super::{MARK_LIFETIME, counts};

    #[test]
    fn without_a_mark_the_app_did_not_ask_to_quit() {
        assert!(!counts(None, Instant::now()));
    }

    #[test]
    fn a_mark_counts_for_the_quit_that_follows_it() {
        let marked_at = Instant::now();
        assert!(counts(Some(marked_at), marked_at));
        assert!(counts(
            Some(marked_at),
            marked_at + MARK_LIFETIME - Duration::from_millis(1)
        ));
    }

    #[test]
    fn a_mark_without_a_quit_runs_out() {
        let marked_at = Instant::now();
        assert!(!counts(Some(marked_at), marked_at + MARK_LIFETIME));
        assert!(!counts(
            Some(marked_at),
            marked_at + MARK_LIFETIME + Duration::from_secs(60)
        ));
    }
}
