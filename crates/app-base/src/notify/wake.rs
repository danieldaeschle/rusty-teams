//! Wakes a notification center's tick loop early. The loop sleeps while nothing is on
//! screen; tray clicks, a second instance and new toasts wake it through a [`Waker`].
//!
//! Each center makes its own pair with [`channel`], so a wake reaches only the loop of
//! that app. Code with access to the center wakes through the center's waker; threads
//! that wake from outside get a clone when they are set up.

use std::future::Future;
use std::pin::pin;
use std::sync::Mutex;

use futures_channel::mpsc::{self, Receiver, Sender};
use futures_util::StreamExt;
use futures_util::future::{Either, select};

/// The sending end for one loop. Each clone holds one pending wake at most, so wakes
/// before the loop runs again collapse.
pub struct Waker(Mutex<Sender<()>>);

impl Waker {
    /// Wakes the loop now, from any thread. Does nothing once the loop has ended.
    pub fn wake(&self) {
        let _ = self
            .0
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
            .try_send(());
    }

    /// True once the loop's receiving end is gone.
    pub fn is_closed(&self) -> bool {
        self.0
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
            .is_closed()
    }
}

impl Clone for Waker {
    fn clone(&self) -> Self {
        Waker(Mutex::new(
            self.0
                .lock()
                .unwrap_or_else(|poison| poison.into_inner())
                .clone(),
        ))
    }
}

/// The receiving end, owned by the loop.
pub struct Wakes(Receiver<()>);

/// A waker and the receiving end of its loop.
pub fn channel() -> (Waker, Wakes) {
    let (sender, receiver) = mpsc::channel(0);
    (Waker(Mutex::new(sender)), Wakes(receiver))
}

impl Wakes {
    /// Waits for `timer` or a wake, whichever comes first. A wake that came while the
    /// loop was running ends the next wait at once.
    pub async fn sleep_or_wake(&mut self, timer: impl Future<Output = ()>) {
        let timer = pin!(timer);
        match select(self.0.next(), timer).await {
            // Every waker is gone: only the timer is left.
            Either::Left((None, timer)) => timer.await,
            // Wakes from other clones that came with this one need no tick of their own.
            Either::Left((Some(()), _)) => while self.0.try_recv().is_ok() {},
            Either::Right(_) => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use futures_util::FutureExt;

    use super::*;

    fn woken(wakes: &mut Wakes) -> bool {
        wakes
            .sleep_or_wake(std::future::pending())
            .now_or_never()
            .is_some()
    }

    #[test]
    fn a_wake_ends_the_sleep_before_the_timer() {
        let (waker, mut wakes) = channel();
        waker.wake();
        assert!(woken(&mut wakes));
    }

    #[test]
    fn wakes_while_awake_collapse_into_one() {
        let (waker, mut wakes) = channel();
        let other = waker.clone();
        waker.wake();
        waker.wake();
        other.wake();
        other.wake();
        assert!(woken(&mut wakes));
        assert!(!woken(&mut wakes));
    }

    #[test]
    fn a_waker_wakes_again_after_the_loop_ran() {
        let (waker, mut wakes) = channel();
        waker.wake();
        assert!(woken(&mut wakes));
        waker.wake();
        assert!(woken(&mut wakes));
    }

    #[test]
    fn without_a_wake_the_timer_decides() {
        let (_waker, mut wakes) = channel();
        assert!(!woken(&mut wakes));
        assert!(
            wakes
                .sleep_or_wake(std::future::ready(()))
                .now_or_never()
                .is_some()
        );
    }

    #[test]
    fn a_wake_reaches_only_its_own_loop() {
        let (first, mut first_wakes) = channel();
        let (_second, mut second_wakes) = channel();
        first.wake();
        assert!(!woken(&mut second_wakes));
        assert!(woken(&mut first_wakes));
    }

    #[test]
    fn without_wakers_the_timer_decides() {
        let (waker, mut wakes) = channel();
        drop(waker);
        assert!(!woken(&mut wakes));
    }
}
