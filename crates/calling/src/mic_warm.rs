//! Opens the microphone's endpoint on its own thread before WebRTC records from it.
//!
//! WebRTC opens the capture device on its worker thread, the thread that also applies SDP and
//! starts the playout. A USB headset can take seconds to open, so the call would wait for it.
//! While this stream is held, Windows already has the endpoint set up, which should make the
//! open on the worker thread short. The stream is only initialised, never started: it captures
//! nothing.

use std::sync::mpsc;

use tokio::sync::oneshot;

use crate::devices::DeviceChoice;
use crate::error::{Error, Result};

/// Dropping it lets the endpoint go. That never waits, not even while the open still runs: its
/// thread then closes the stream as soon as Windows hands it over.
pub struct WarmMicrophone {
    answer: oneshot::Receiver<Result<()>>,
    _hold: mpsc::Sender<()>,
}

impl WarmMicrophone {
    pub fn start(choice: &DeviceChoice) -> Self {
        let choice = choice.clone();
        Self::start_with(move || open_endpoint(&choice))
    }

    fn start_with<T>(open: impl FnOnce() -> Result<T> + Send + 'static) -> Self {
        let (answer_sender, answer) = oneshot::channel();
        let (hold, released) = mpsc::channel::<()>();
        // A thread that does not start drops the sender, which `opened` reports as an error.
        let _ = std::thread::Builder::new()
            .name("mic-warm-up".into())
            .spawn(move || {
                if answer_sender.is_closed() {
                    return;
                }
                let (held, answer) = match open() {
                    Ok(held) => (Some(held), Ok(())),
                    Err(error) => (None, Err(error)),
                };
                if answer_sender.send(answer).is_ok() && held.is_some() {
                    // Ends when the handle is dropped; nothing is ever sent.
                    let _ = released.recv();
                }
                drop(held);
            });
        WarmMicrophone {
            answer,
            _hold: hold,
        }
    }

    /// Waits until the endpoint is open or failed to open. Cancel safe. Ask once.
    pub async fn opened(&mut self) -> Result<()> {
        (&mut self.answer)
            .await
            .unwrap_or_else(|_| Err(Error::Audio("microphone thread ended".into())))
    }
}

#[cfg(all(windows, not(test)))]
fn open_endpoint(choice: &DeviceChoice) -> Result<crate::mic_windows::HeldEndpoint> {
    use crate::mic_windows::hold_endpoint;
    hold_endpoint(choice).or_else(|_| {
        // A Bluetooth headset that switches its profile can refuse the first open.
        std::thread::sleep(std::time::Duration::from_millis(150));
        hold_endpoint(choice)
    })
}

/// Only WASAPI is known to block here, so elsewhere WebRTC opens the device right away. Tests
/// never open a real microphone.
#[cfg(any(not(windows), test))]
fn open_endpoint(_choice: &DeviceChoice) -> Result<()> {
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, Instant};

    use super::*;

    struct Endpoint(mpsc::Sender<&'static str>);

    impl Drop for Endpoint {
        fn drop(&mut self) {
            let _ = self.0.send("closed");
        }
    }

    const LIMIT: Duration = Duration::from_secs(5);

    #[tokio::test]
    async fn the_endpoint_stays_open_until_the_handle_is_dropped() {
        let (events, seen) = mpsc::channel();
        let mut warm = WarmMicrophone::start_with(move || Ok(Endpoint(events)));
        assert!(warm.opened().await.is_ok());
        assert!(seen.recv_timeout(Duration::from_millis(50)).is_err());
        drop(warm);
        assert_eq!(seen.recv_timeout(LIMIT), Ok("closed"));
    }

    #[tokio::test]
    async fn a_failed_open_is_reported() {
        let mut warm =
            WarmMicrophone::start_with(|| Err::<(), _>(Error::Audio("access denied".into())));
        assert!(warm.opened().await.is_err());
    }

    #[test]
    fn a_call_that_ends_while_the_endpoint_opens_does_not_wait_and_closes_it() {
        let (events, seen) = mpsc::channel();
        let (opening, is_opening) = mpsc::channel();
        let (finish, finished) = mpsc::channel::<()>();
        let warm = WarmMicrophone::start_with(move || {
            opening.send(()).unwrap();
            let _ = finished.recv();
            Ok(Endpoint(events))
        });
        is_opening.recv_timeout(LIMIT).unwrap();
        let dropped = Instant::now();
        drop(warm);
        assert!(dropped.elapsed() < Duration::from_secs(1));
        finish.send(()).unwrap();
        assert_eq!(seen.recv_timeout(LIMIT), Ok("closed"));
    }
}
