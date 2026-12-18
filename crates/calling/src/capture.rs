use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use tokio::task::JoinHandle as TaskHandle;

const STOP_WAIT: Duration = Duration::from_secs(2);
const STOP_POLL: Duration = Duration::from_millis(5);

static STOPPING: Mutex<Vec<(Instant, JoinHandle<()>)>> = Mutex::new(Vec::new());

fn wait_for_stopping_captures() {
    wait_for_stopping_in(&STOPPING, STOP_WAIT, STOP_POLL);
}

fn wait_for_stopping_in(
    queue: &Mutex<Vec<(Instant, JoinHandle<()>)>>,
    wait: Duration,
    poll: Duration,
) {
    let started = Instant::now();
    loop {
        let now = Instant::now();
        let mut finished = Vec::new();
        let mut evicted = 0usize;
        let idle = {
            let mut stopping = queue
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            let mut running = Vec::new();
            for (pushed_at, thread) in std::mem::take(&mut *stopping) {
                if thread.is_finished() {
                    finished.push(thread);
                } else if now.saturating_duration_since(pushed_at) >= wait {
                    // Detach the wedged thread so it cannot stall every future capture forever.
                    evicted += 1;
                    drop(thread);
                } else {
                    running.push((pushed_at, thread));
                }
            }
            *stopping = running;
            stopping.is_empty()
        };
        for thread in finished {
            let _ = thread.join();
        }
        if evicted > 0 {
            eprintln!(
                "calls: detached {evicted} wedged capture thread(s) after {} ms",
                wait.as_millis()
            );
        }
        if idle || started.elapsed() >= wait {
            return;
        }
        std::thread::sleep(poll);
    }
}

/// Callbacks a capture thread uses until it is stopped. Stopping drops them,
/// so a thread that hangs in a driver call no longer holds what they own,
/// such as a video sink with its hub and the call's update channel.
/// Releasing never waits: a callback that runs right then drops its value
/// itself when it returns.
pub struct StopSlot<T>(Arc<SlotState<T>>);

struct SlotState<T> {
    released: AtomicBool,
    value: Mutex<Option<T>>,
}

impl<T> Clone for StopSlot<T> {
    fn clone(&self) -> Self {
        StopSlot(self.0.clone())
    }
}

impl<T> StopSlot<T> {
    pub fn new(value: T) -> Self {
        StopSlot(Arc::new(SlotState {
            released: AtomicBool::new(false),
            value: Mutex::new(Some(value)),
        }))
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Option<T>> {
        self.0
            .value
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    fn released(&self) -> bool {
        self.0.released.load(Ordering::SeqCst)
    }

    /// Runs `use_it` unless the slot was released.
    pub fn with<R>(&self, use_it: impl FnOnce(&mut T) -> R) -> Option<R> {
        if self.released() {
            drop(self.take());
            return None;
        }
        let result = self.lock().as_mut().map(use_it);
        // `release` sets the flag before it tries the lock, so either it
        // took the value or this check sees the flag.
        if self.released() {
            drop(self.take());
        }
        result
    }

    pub fn take(&self) -> Option<T> {
        self.lock().take()
    }

    /// Drops the value now, or right after the callback that holds it.
    pub fn release(&self) {
        self.0.released.store(true, Ordering::SeqCst);
        let taken = match self.0.value.try_lock() {
            Ok(mut value) => value.take(),
            Err(std::sync::TryLockError::Poisoned(poisoned)) => poisoned.into_inner().take(),
            Err(std::sync::TryLockError::WouldBlock) => None,
        };
        drop(taken);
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
                        .push((Instant::now(), thread));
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
    fn stopping_does_not_wait_for_a_running_callback() {
        let hub = Arc::new(());
        let slot = StopSlot::new(hub.clone());
        let (entered_tx, entered_rx) = std::sync::mpsc::channel();
        let worker_slot = slot.clone();
        let worker = std::thread::spawn(move || {
            worker_slot.with(|_| {
                entered_tx.send(()).unwrap();
                std::thread::sleep(Duration::from_millis(400));
            });
        });
        entered_rx.recv().unwrap();
        let started = Instant::now();
        slot.release();
        assert!(started.elapsed() < Duration::from_millis(100));
        worker.join().unwrap();
        assert_eq!(
            Arc::strong_count(&hub),
            1,
            "the callback drops it after its run"
        );
        assert_eq!(slot.with(|_| ()), None);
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

    #[test]
    fn a_wedged_thread_is_evicted_after_wait_so_subsequent_captures_do_not_stall() {
        use std::sync::Mutex;

        use super::wait_for_stopping_in;

        let queue = Mutex::new(Vec::new());
        let (release_tx, release_rx) = std::sync::mpsc::channel::<()>();
        let wedged = std::thread::spawn(move || {
            let _ = release_rx.recv();
        });
        let enqueued_at = Instant::now();
        queue.lock().unwrap().push((enqueued_at, wedged));

        let wait = Duration::from_millis(40);
        let poll = Duration::from_millis(2);
        wait_for_stopping_in(&queue, wait, poll);
        assert!(
            enqueued_at.elapsed() >= wait,
            "the stopping thread may be evicted only after its enqueue age reaches `wait`"
        );
        assert!(
            queue.lock().unwrap().is_empty(),
            "wedged thread should be evicted once it exceeds `wait`"
        );

        let second_start = Instant::now();
        wait_for_stopping_in(&queue, wait, poll);
        assert!(
            second_start.elapsed() < Duration::from_millis(20),
            "subsequent captures must not stall after the wedged thread was evicted"
        );

        // Allow the background thread to exit cleanly.
        let _ = release_tx.send(());
    }
}
