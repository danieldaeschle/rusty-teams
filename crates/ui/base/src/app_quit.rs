//! Whether the app itself asked to quit or restart.
//!
//! On macOS a quit can also start outside the app: the Dock menu, an Apple Event, or a
//! log out, restart or shutdown. The app tells them apart by this mark, which the
//! platform wrapper in [`crate::zoom`] sets on every quit and restart the app requests.
//!
//! It also holds the one answer AppKit may wait for: `applicationShouldTerminate:`
//! said "later" (`NSTerminateLater`) and AppKit runs a modal loop until
//! `replyToApplicationShouldTerminate:`. Every quit path answers through
//! [`take_reply`], so the answer goes out once, and a quit the app asks for while
//! AppKit waits answers yes instead of starting a second `terminate:`.

use std::cell::Cell;
use std::sync::Mutex;
use std::time::{Duration, Instant};

/// How long a mark counts. The quit it stands for reaches AppKit within milliseconds;
/// a restart whose script fails to start never quits (GPUI only logs it), and its
/// mark must not make a later quit from the Dock skip the question.
const MARK_LIFETIME: Duration = Duration::from_secs(10);

static MARKED_AT: Mutex<Option<Instant>> = Mutex::new(None);

thread_local! {
    /// AppKit waits for `replyToApplicationShouldTerminate:`.
    static WAITING: Cell<bool> = const { Cell::new(false) };
    /// Sends `replyToApplicationShouldTerminate:`; set on macOS only.
    static REPLIER: Cell<Option<fn(bool)>> = const { Cell::new(None) };
}

/// Sets how the answer reaches AppKit. Main thread.
pub fn set_replier(reply: fn(bool)) {
    REPLIER.set(Some(reply));
}

/// Notes that AppKit waits for an answer. Main thread.
pub fn wait() {
    WAITING.set(true);
}

/// True while AppKit waits for an answer.
pub fn waiting() -> bool {
    WAITING.get()
}

/// The answer AppKit waits for, at most once: `None` when it waits for none or the
/// answer was already taken. The caller sends it outside any borrow of the app: a yes
/// ends in `applicationWillTerminate:`.
pub fn take_reply() -> Option<fn(bool)> {
    if WAITING.replace(false) {
        REPLIER.get()
    } else {
        None
    }
}

/// Answers a waiting `applicationShouldTerminate:`; false when none waits.
///
/// A no goes out at once: AppKit then only stops waiting, without ending the app or
/// calling back into it. Sent later, it could answer a log out that arrived in the
/// meantime (`take_reply` already cleared the wait, so the log out waits anew) and
/// refuse it. A yes goes to `later`, which sends it outside any borrow of the app:
/// it ends in `applicationWillTerminate:`. A log out arriving before that yes waits
/// anew, and the yes, whichever `terminate:` AppKit takes it for, quits the app.
pub fn answer(quit: bool, later: impl FnOnce(fn(bool))) -> bool {
    let Some(reply) = take_reply() else {
        return false;
    };
    if quit {
        later(reply);
    } else {
        reply(false);
    }
    true
}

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

    use std::cell::RefCell;

    use super::{MARK_LIFETIME, answer, counts, set_replier, take_reply, wait, waiting};

    fn reply(_: bool) {}

    thread_local! {
        static SENT: RefCell<Vec<bool>> = const { RefCell::new(Vec::new()) };
    }

    fn record(quit: bool) {
        SENT.with(|sent| sent.borrow_mut().push(quit));
    }

    fn sent() -> Vec<bool> {
        SENT.with(|sent| sent.borrow_mut().drain(..).collect())
    }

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

    #[test]
    fn without_a_waiting_quit_there_is_nothing_to_answer() {
        set_replier(reply);
        assert!(!waiting());
        assert!(take_reply().is_none());
    }

    #[test]
    fn a_waiting_quit_is_answered_once() {
        set_replier(reply);
        wait();
        assert!(waiting());
        assert!(take_reply().is_some());
        assert!(!waiting());
        assert!(
            take_reply().is_none(),
            "a second answer would be a stray reply"
        );
    }

    #[test]
    fn a_second_quit_while_one_waits_still_gets_one_answer() {
        set_replier(reply);
        wait();
        wait();
        assert!(take_reply().is_some());
        assert!(take_reply().is_none());
    }

    #[test]
    fn without_appkit_nothing_is_answered() {
        wait();
        assert!(take_reply().is_none());
        assert!(!waiting());
    }

    #[test]
    fn a_no_is_sent_at_once() {
        set_replier(record);
        wait();
        assert!(answer(false, |_| panic!("a no must not wait")));
        assert_eq!(sent(), [false]);
        // A log out arriving right after waits anew; no stray no is left to refuse it.
        wait();
        assert!(waiting());
        assert_eq!(sent(), Vec::<bool>::new());
        assert!(take_reply().is_some());
    }

    #[test]
    fn a_yes_is_handed_on_to_be_sent_later() {
        set_replier(record);
        wait();
        let mut later = None;
        assert!(answer(true, |reply| later = Some(reply)));
        assert_eq!(sent(), Vec::<bool>::new());
        assert!(!waiting());
        later.expect("the yes")(true);
        assert_eq!(sent(), [true]);
    }

    #[test]
    fn without_a_waiting_quit_no_answer_is_sent() {
        set_replier(record);
        assert!(!answer(false, |_| panic!("nothing waits")));
        assert!(!answer(true, |_| panic!("nothing waits")));
        assert_eq!(sent(), Vec::<bool>::new());
    }
}
