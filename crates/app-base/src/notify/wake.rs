//! Wakes the notification center's tick loop early. The loop sleeps while nothing is on
//! screen; tray clicks, a second instance and new toasts call [`wake`] from any thread.

use std::future::Future;
use std::pin::pin;
use std::sync::Mutex;

use futures_channel::mpsc::{Receiver, Sender, channel};
use futures_util::StreamExt;
use futures_util::future::{Either, select};

static WAKER: Mutex<Option<Sender<()>>> = Mutex::new(None);

/// Wakes the listening loop now. Wakes before the loop sleeps again collapse into one.
pub fn wake() {
    if let Some(sender) = WAKER
        .lock()
        .unwrap_or_else(|poison| poison.into_inner())
        .as_mut()
    {
        let _ = sender.try_send(());
    }
}

/// The receiving end for one loop; a later call takes over from an earlier one.
pub fn listen() -> Receiver<()> {
    let (sender, receiver) = channel(0);
    *WAKER.lock().unwrap_or_else(|poison| poison.into_inner()) = Some(sender);
    receiver
}

/// Waits for `timer` or a [`wake`], whichever comes first.
pub async fn sleep_or_wake(receiver: &mut Receiver<()>, timer: impl Future<Output = ()>) {
    let timer = pin!(timer);
    if let Either::Left((None, timer)) = select(receiver.next(), timer).await {
        // A newer loop took the sender over: only the timer is left.
        timer.await;
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex as TestLock;

    use futures_util::FutureExt;

    use super::*;

    static SERIAL: TestLock<()> = TestLock::new(());

    #[test]
    fn a_wake_ends_the_sleep_before_the_timer() {
        let _serial = SERIAL.lock().unwrap();
        let mut receiver = listen();
        wake();
        let finished = sleep_or_wake(&mut receiver, std::future::pending()).now_or_never();
        assert!(finished.is_some());
    }

    #[test]
    fn wakes_while_awake_collapse_into_one() {
        let _serial = SERIAL.lock().unwrap();
        let mut receiver = listen();
        wake();
        wake();
        wake();
        assert!(
            sleep_or_wake(&mut receiver, std::future::pending())
                .now_or_never()
                .is_some()
        );
        assert!(
            sleep_or_wake(&mut receiver, std::future::pending())
                .now_or_never()
                .is_none()
        );
    }

    #[test]
    fn without_a_wake_the_timer_decides() {
        let _serial = SERIAL.lock().unwrap();
        let mut receiver = listen();
        assert!(
            sleep_or_wake(&mut receiver, std::future::pending())
                .now_or_never()
                .is_none()
        );
        assert!(
            sleep_or_wake(&mut receiver, std::future::ready(()))
                .now_or_never()
                .is_some()
        );
    }

    #[test]
    fn a_replaced_listener_falls_back_to_its_timer() {
        let _serial = SERIAL.lock().unwrap();
        let mut old = listen();
        let _new = listen();
        assert!(
            sleep_or_wake(&mut old, std::future::pending())
                .now_or_never()
                .is_none()
        );
    }
}
