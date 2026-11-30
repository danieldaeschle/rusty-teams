use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use tokio::task::JoinHandle as TaskHandle;

const STOP_WAIT: Duration = Duration::from_secs(2);
const STOP_POLL: Duration = Duration::from_millis(5);

static STOPPING: Mutex<Vec<JoinHandle<()>>> = Mutex::new(Vec::new());

fn wait_for_stopping_captures() {
    let started = Instant::now();
    loop {
        let mut stopping = STOPPING
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let (finished, running): (Vec<_>, Vec<_>) = std::mem::take(&mut *stopping)
            .into_iter()
            .partition(|thread| thread.is_finished());
        *stopping = running;
        let idle = stopping.is_empty();
        drop(stopping);
        for thread in finished {
            let _ = thread.join();
        }
        if idle || started.elapsed() >= STOP_WAIT {
            return;
        }
        std::thread::sleep(STOP_POLL);
    }
}

/// Callbacks a capture thread uses until it is stopped. Stopping drops them,
/// so a thread that hangs in a driver call no longer holds what they own,
/// such as a video sink with its hub and the call's update channel.
pub struct StopSlot<T>(Arc<Mutex<Option<T>>>);

impl<T> Clone for StopSlot<T> {
    fn clone(&self) -> Self {
        StopSlot(self.0.clone())
    }
}

impl<T> StopSlot<T> {
    pub fn new(value: T) -> Self {
        StopSlot(Arc::new(Mutex::new(Some(value))))
    }

    /// Runs `use_it` unless the slot was released.
    pub fn with<R>(&self, use_it: impl FnOnce(&mut T) -> R) -> Option<R> {
        let mut slot = self
            .0
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        slot.as_mut().map(use_it)
    }

    pub fn take(&self) -> Option<T> {
        self.0
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .take()
    }
}

type Release = Box<dyn FnOnce() + Send + Sync>;

/// A running frame source; dropping it stops the capture.
pub enum Capture {
    Thread {
        stop: Arc<AtomicBool>,
        thread: Option<JoinHandle<()>>,
        release: Option<Release>,
    },
    Task(TaskHandle<()>),
}

impl Capture {
    pub fn spawn_thread(
        name: &str,
        body: impl FnOnce(Arc<AtomicBool>) + Send + 'static,
    ) -> std::io::Result<Self> {
        let stop = Arc::new(AtomicBool::new(false));
        let thread_stop = stop.clone();
        let thread = std::thread::Builder::new()
            .name(name.to_owned())
            .spawn(move || {
                wait_for_stopping_captures();
                body(thread_stop)
            })?;
        Ok(Capture::Thread {
            stop,
            thread: Some(thread),
            release: None,
        })
    }

    /// `release` runs when the capture is stopped, even if its thread hangs.
    pub fn on_stop(mut self, run: impl FnOnce() + Send + Sync + 'static) -> Self {
        if let Capture::Thread { release, .. } = &mut self {
            *release = Some(Box::new(run));
        }
        self
    }
}

impl Drop for Capture {
    fn drop(&mut self) {
        match self {
            Capture::Thread {
                stop,
                thread,
                release,
            } => {
                stop.store(true, Ordering::SeqCst);
                if let Some(release) = release.take() {
                    release();
                }
                if let Some(thread) = thread.take() {
                    STOPPING
                        .lock()
                        .unwrap_or_else(|poisoned| poisoned.into_inner())
                        .push(thread);
                }
            }
            Capture::Task(task) => task.abort(),
        }
    }
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, Instant};

    use std::sync::Arc;

    use super::{Capture, StopSlot};

    #[test]
    fn stopping_a_hanging_capture_releases_its_callbacks() {
        let hub = Arc::new(());
        let slot = StopSlot::new(hub.clone());
        let thread_slot = slot.clone();
        let capture = Capture::spawn_thread("hanging", move |_| {
            let _ = thread_slot.with(|_| ());
            loop {
                std::thread::sleep(Duration::from_secs(60));
            }
        })
        .unwrap()
        .on_stop(move || drop(slot.take()));
        assert_eq!(Arc::strong_count(&hub), 2);
        let started = Instant::now();
        drop(capture);
        assert!(started.elapsed() < Duration::from_secs(1));
        assert_eq!(Arc::strong_count(&hub), 1, "the hub is free after stop");
    }

    #[test]
    fn a_released_slot_skips_its_callback() {
        let slot = StopSlot::new(5);
        assert_eq!(slot.with(|value| *value), Some(5));
        assert_eq!(slot.take(), Some(5));
        assert_eq!(slot.with(|value| *value), None);
    }

    #[test]
    fn a_stuck_capture_thread_does_not_hold_up_the_caller() {
        let capture = Capture::spawn_thread("stuck", |_| {
            loop {
                std::thread::sleep(Duration::from_secs(60));
            }
        })
        .unwrap();
        let started = Instant::now();
        drop(capture);
        assert!(started.elapsed() < Duration::from_secs(5));
    }

    #[test]
    fn a_stopped_capture_thread_is_joined() {
        let capture = Capture::spawn_thread("quick", |stop| {
            while !stop.load(std::sync::atomic::Ordering::SeqCst) {
                std::thread::sleep(Duration::from_millis(5));
            }
        })
        .unwrap();
        let started = Instant::now();
        drop(capture);
        assert!(started.elapsed() < Duration::from_secs(1));
    }
}
