//! Process-wide system sleep/wake notification source.
//!
//! Combines OS power notifications (Linux logind `PrepareForSleep(false)` via `zbus`, Windows
//! `PowerRegisterSuspendResumeNotification`) with a cross-platform wall-clock-vs-timer watcher so
//! platforms without an OS hook (macOS, Linux without logind) still recover promptly after suspend.
//!
//! Constant choices and tradeoffs:
//! - `WATCH_SLICE = 15s`: bounds worst-case clock-watcher latency to 15 s after resume with
//!   negligible wakeups (one timer tick every 15 s, no I/O).
//! - `RESUME_GAP = 45s`: catches sleeps longer than ~45 s on the clock watcher alone while
//!   avoiding false positives from small NTP steps (up to 30 s), backwards clock adjustments,
//!   and scheduler stalls. Shorter sleeps are caught immediately by the OS hooks on Linux and
//!   Windows.
//! - `OS_DEBOUNCE = 5s`: coalesces duplicate OS bursts (e.g. `PBT_APMRESUMEAUTOMATIC` followed by
//!   `PBT_APMRESUMESUSPEND`) while keeping back-to-back real sleeps responsive.
//! - `CLOCK_DEBOUNCE = 20s`: slightly exceeds `WATCH_SLICE` so a trailing clock-watcher tick from
//!   a sleep already reported by an OS hook does not emit a second wake event (especially on Linux
//!   and macOS where the monotonic timer pauses during suspend and finishes its slice after wake).

use std::fmt;
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, SystemTime};

use tokio::sync::broadcast;
use tokio::time::Instant;

/// Poll slice for the cross-platform wall-clock resume watcher.
pub const WATCH_SLICE: Duration = Duration::from_secs(15);
/// How far the wall clock must jump ahead of a timer slice to count as a resume from sleep.
pub const RESUME_GAP: Duration = Duration::from_secs(45);
/// Coalesces duplicate OS resume notifications fired together.
pub const OS_DEBOUNCE: Duration = Duration::from_secs(5);
/// Suppresses a clock-watcher wakeup trailing an OS wakeup from the same sleep.
pub const CLOCK_DEBOUNCE: Duration = Duration::from_secs(20);
/// Budget for probing a live socket after wake: covers `PROOF_WAIT` (4 s), socket close (2 s),
/// and an immediate reconnect/registration handshake.
pub const CONFIRM_WAIT: Duration = Duration::from_secs(15);

const CHANNEL_CAPACITY: usize = 16;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WakeSource {
    Clock,
    Logind,
    Win32,
}

impl fmt::Display for WakeSource {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            WakeSource::Clock => "clock",
            WakeSource::Logind => "logind",
            WakeSource::Win32 => "win32",
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WakeEvent {
    pub source: WakeSource,
    /// Estimated time spent asleep when detected via the wall clock.
    pub gap: Option<Duration>,
}

/// Returns the estimated sleep duration when `wall` runs more than `RESUME_GAP` ahead of `slept`.
pub fn estimated_sleep_gap(slept: Duration, wall: Duration) -> Option<Duration> {
    let gap = wall.saturating_sub(slept);
    (gap > RESUME_GAP).then_some(gap)
}

/// Aborts the wrapped task when dropped, preventing detached probes after loop cancellation.
pub struct AbortOnDrop(pub tokio::task::JoinHandle<()>);

impl AbortOnDrop {
    pub fn is_finished(&self) -> bool {
        self.0.is_finished()
    }
}

impl Drop for AbortOnDrop {
    fn drop(&mut self) {
        self.0.abort();
    }
}

#[derive(Debug, Default)]
struct WakeGate {
    last_emitted_mono: Option<Instant>,
    last_emitted_wall: Option<SystemTime>,
    /// Set when the OS signals sleep entry (`PrepareForSleep(true)`), so back-to-back sleeps
    /// shorter than `OS_DEBOUNCE` are still treated as separate resumes.
    saw_sleep_entry: bool,
}

impl WakeGate {
    fn mark_sleep_entry(&mut self) {
        self.saw_sleep_entry = true;
    }

    fn allow(&mut self, source: WakeSource, now_mono: Instant, now_wall: SystemTime) -> bool {
        let window = match source {
            WakeSource::Clock => CLOCK_DEBOUNCE,
            WakeSource::Logind | WakeSource::Win32 => OS_DEBOUNCE,
        };
        let elapsed_enough = match (self.last_emitted_mono, self.last_emitted_wall) {
            (Some(last_mono), Some(last_wall)) => {
                // Check both clocks: `Instant` pauses during sleep on Linux/macOS (use wall time
                // so a second sleep seconds after wake is not dropped), while wall time can step
                // backward under NTP (use monotonic time so wakes do not get stuck suppressed).
                let mono_elapsed = now_mono.saturating_duration_since(last_mono);
                let wall_elapsed = now_wall.duration_since(last_wall).unwrap_or_default();
                self.saw_sleep_entry || wall_elapsed >= window || mono_elapsed >= window
            }
            _ => true,
        };
        if !elapsed_enough {
            return false;
        }
        self.last_emitted_mono = Some(now_mono);
        self.last_emitted_wall = Some(now_wall);
        self.saw_sleep_entry = false;
        true
    }
}

/// Debouncing broadcast hub for wake events; instantiable directly for tests.
pub struct WakeHub {
    sender: broadcast::Sender<WakeEvent>,
    gate: Mutex<WakeGate>,
}

impl WakeHub {
    pub fn new() -> Self {
        let (sender, _) = broadcast::channel(CHANNEL_CAPACITY);
        WakeHub {
            sender,
            gate: Mutex::new(WakeGate::default()),
        }
    }

    pub fn subscribe(&self) -> broadcast::Receiver<WakeEvent> {
        self.sender.subscribe()
    }

    /// Records entry into sleep so the matching resume is never coalesced with an earlier wake.
    pub fn note_sleep_entry(&self) {
        if let Ok(mut gate) = self.gate.lock() {
            gate.mark_sleep_entry();
        }
    }

    /// Emits `event` if it passes debounce; returns `true` when emitted.
    pub fn emit(&self, event: WakeEvent) -> bool {
        self.emit_at(event, Instant::now(), SystemTime::now())
    }

    fn emit_at(&self, event: WakeEvent, now_mono: Instant, now_wall: SystemTime) -> bool {
        let allowed = match self.gate.lock() {
            Ok(mut gate) => gate.allow(event.source, now_mono, now_wall),
            Err(_) => return false,
        };
        if !allowed {
            return false;
        }
        match event.gap {
            Some(gap) => crate::diagnostics::record(format!(
                "wake: detected (source={}, gap={}s)",
                event.source,
                gap.as_secs()
            )),
            None => crate::diagnostics::record(format!("wake: detected (source={})", event.source)),
        }
        let _ = self.sender.send(event);
        true
    }
}

impl Default for WakeHub {
    fn default() -> Self {
        Self::new()
    }
}

/// Subscribes to the process-wide wake broadcaster, starting background watchers once.
pub fn subscribe() -> broadcast::Receiver<WakeEvent> {
    global_hub().subscribe()
}

/// Waits for the next wake event. Lagged receivers collapse missed events into one clock wake;
/// returns `None` only when the sender is dropped so callers can disable the branch without spinning.
pub async fn next(receiver: &mut broadcast::Receiver<WakeEvent>) -> Option<WakeEvent> {
    match receiver.recv().await {
        Ok(event) => Some(event),
        Err(broadcast::error::RecvError::Lagged(_)) => Some(WakeEvent {
            source: WakeSource::Clock,
            gap: None,
        }),
        Err(broadcast::error::RecvError::Closed) => None,
    }
}

fn global_hub() -> &'static WakeHub {
    static HUB: OnceLock<WakeHub> = OnceLock::new();
    HUB.get_or_init(|| {
        let hub = WakeHub::new();
        let handle = crate::runtime::handle();
        handle.spawn(watch_clock(hub_emitter()));
        #[cfg(target_os = "linux")]
        handle.spawn(watch_logind(hub_emitter()));
        #[cfg(windows)]
        start_win32_power_watch(&handle);
        hub
    })
}

fn hub_emitter() -> impl Fn(WakeEvent) + Send + 'static {
    |event| {
        global_hub().emit(event);
    }
}

async fn watch_clock(emit: impl Fn(WakeEvent) + Send + 'static) {
    watch_clock_by(WATCH_SLICE, SystemTime::now, emit).await;
}

/// Compares wall-clock progress against fixed timer slices: works both where `Instant` pauses
/// during sleep (Linux, macOS) and where it keeps counting (Windows).
async fn watch_clock_by(
    slice: Duration,
    wall_now: impl Fn() -> SystemTime,
    emit: impl Fn(WakeEvent),
) {
    loop {
        let wall_before = wall_now();
        tokio::time::sleep(slice).await;
        let wall = wall_now().duration_since(wall_before).unwrap_or_default();
        if let Some(gap) = estimated_sleep_gap(slice, wall) {
            emit(WakeEvent {
                source: WakeSource::Clock,
                gap: Some(gap),
            });
        }
    }
}

#[cfg(target_os = "linux")]
async fn watch_logind(emit: impl Fn(WakeEvent) + Send + 'static) {
    use futures_util::StreamExt;
    let connection = match zbus::Connection::system().await {
        Ok(connection) => connection,
        Err(error) => {
            crate::diagnostics::record(format!("wake: logind system bus unavailable: {error}"));
            return;
        }
    };
    let rule = match zbus::MatchRule::builder()
        .msg_type(zbus::message::Type::Signal)
        .sender("org.freedesktop.login1")
        .and_then(|builder| builder.interface("org.freedesktop.login1.Manager"))
        .and_then(|builder| builder.member("PrepareForSleep"))
        .and_then(|builder| builder.path("/org/freedesktop/login1"))
        .map(|builder| builder.build())
    {
        Ok(rule) => rule,
        Err(error) => {
            crate::diagnostics::record(format!("wake: logind match rule failed: {error}"));
            return;
        }
    };
    let mut stream = match zbus::MessageStream::for_match_rule(rule, &connection, Some(4)).await {
        Ok(stream) => stream,
        Err(error) => {
            crate::diagnostics::record(format!("wake: logind stream failed: {error}"));
            return;
        }
    };
    while let Some(item) = stream.next().await {
        let message = match item {
            Ok(message) => message,
            Err(error) => {
                crate::diagnostics::record(format!("wake: logind signal error: {error}"));
                continue;
            }
        };
        // `PrepareForSleep(false)` marks resume; `true` marks entry to sleep.
        if let Ok(going_to_sleep) = message.body().deserialize::<bool>() {
            if going_to_sleep {
                global_hub().note_sleep_entry();
            } else {
                emit(WakeEvent {
                    source: WakeSource::Logind,
                    gap: None,
                });
            }
        }
    }
}

#[cfg(windows)]
fn start_win32_power_watch(handle: &tokio::runtime::Handle) {
    use std::ffi::c_void;
    use tokio::sync::mpsc;
    use windows::Win32::Foundation::HANDLE;
    use windows::Win32::System::Power::{
        DEVICE_NOTIFY_SUBSCRIBE_PARAMETERS, PowerRegisterSuspendResumeNotification,
    };
    use windows::Win32::UI::WindowsAndMessaging::{
        DEVICE_NOTIFY_CALLBACK, PBT_APMRESUMEAUTOMATIC, PBT_APMRESUMESUSPEND,
    };

    static WIN32_TX: OnceLock<mpsc::UnboundedSender<()>> = OnceLock::new();

    unsafe extern "system" fn power_callback(
        _context: *const c_void,
        event_type: u32,
        _setting: *const c_void,
    ) -> u32 {
        if matches!(event_type, PBT_APMRESUMEAUTOMATIC | PBT_APMRESUMESUSPEND)
            && let Some(tx) = WIN32_TX.get()
        {
            let _ = tx.send(());
        }
        0
    }

    let (tx, mut rx) = mpsc::unbounded_channel();
    if WIN32_TX.set(tx).is_err() {
        return;
    }

    // Keep parameters alive for the lifetime of the process registration.
    let parameters = Box::leak(Box::new(DEVICE_NOTIFY_SUBSCRIBE_PARAMETERS {
        Callback: Some(power_callback),
        Context: std::ptr::null_mut(),
    }));
    let mut registration: *mut c_void = std::ptr::null_mut();
    let status = unsafe {
        PowerRegisterSuspendResumeNotification(
            DEVICE_NOTIFY_CALLBACK,
            HANDLE(parameters as *mut DEVICE_NOTIFY_SUBSCRIBE_PARAMETERS as *mut c_void),
            &mut registration,
        )
    };
    if status.0 != 0 {
        unsafe {
            drop(Box::from_raw(parameters));
        }
        crate::diagnostics::record(format!(
            "wake: win32 power notify registration failed (error={})",
            status.0
        ));
        return;
    }
    // `registration` stays registered for the life of the process.
    let _ = registration;
    handle.spawn(async move {
        while rx.recv().await.is_some() {
            global_hub().emit(WakeEvent {
                source: WakeSource::Win32,
                gap: None,
            });
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    #[test]
    fn forward_jump_over_threshold_reports_gap_and_small_or_backward_jumps_do_not() {
        assert_eq!(estimated_sleep_gap(WATCH_SLICE, WATCH_SLICE), None);
        assert_eq!(
            estimated_sleep_gap(WATCH_SLICE, WATCH_SLICE + Duration::from_secs(30)),
            None,
            "small NTP adjustment"
        );
        assert_eq!(
            estimated_sleep_gap(WATCH_SLICE, WATCH_SLICE + RESUME_GAP),
            None,
            "boundary is exclusive"
        );
        assert_eq!(
            estimated_sleep_gap(WATCH_SLICE, Duration::ZERO),
            None,
            "backward clock jump"
        );
        assert_eq!(
            estimated_sleep_gap(WATCH_SLICE, WATCH_SLICE + Duration::from_secs(120)),
            Some(Duration::from_secs(120))
        );
    }

    #[tokio::test(start_paused = true)]
    async fn duplicate_wake_signals_within_debounce_window_coalesce() {
        let hub = WakeHub::new();
        let mut rx = hub.subscribe();
        let t0 = Instant::now();
        let w0 = SystemTime::UNIX_EPOCH + Duration::from_secs(1_000_000);

        assert!(hub.emit_at(
            WakeEvent {
                source: WakeSource::Logind,
                gap: None,
            },
            t0,
            w0,
        ));
        // Rapid duplicate OS event within OS_DEBOUNCE (5 s).
        assert!(!hub.emit_at(
            WakeEvent {
                source: WakeSource::Logind,
                gap: None,
            },
            t0 + Duration::from_secs(2),
            w0 + Duration::from_secs(2),
        ));
        // Trailing clock tick within CLOCK_DEBOUNCE (20 s).
        assert!(!hub.emit_at(
            WakeEvent {
                source: WakeSource::Clock,
                gap: Some(Duration::from_secs(300)),
            },
            t0 + Duration::from_secs(14),
            w0 + Duration::from_secs(14),
        ));
        assert!(rx.try_recv().is_ok());
        assert!(rx.try_recv().is_err());

        // Past OS_DEBOUNCE, a real new OS wake emits again.
        assert!(hub.emit_at(
            WakeEvent {
                source: WakeSource::Logind,
                gap: None,
            },
            t0 + OS_DEBOUNCE,
            w0 + OS_DEBOUNCE,
        ));
        assert!(rx.try_recv().is_ok());

        // Past CLOCK_DEBOUNCE, a clock wake emits again.
        assert!(hub.emit_at(
            WakeEvent {
                source: WakeSource::Clock,
                gap: Some(Duration::from_secs(90)),
            },
            t0 + OS_DEBOUNCE + CLOCK_DEBOUNCE,
            w0 + OS_DEBOUNCE + CLOCK_DEBOUNCE,
        ));
        let event = rx.try_recv().expect("clock wake after window");
        assert_eq!(event.source, WakeSource::Clock);
        assert_eq!(event.gap, Some(Duration::from_secs(90)));
    }

    #[tokio::test(start_paused = true)]
    async fn back_to_back_sleeps_are_not_dropped_when_monotonic_clock_pauses_or_ntp_steps_back() {
        let hub = WakeHub::new();
        let mut rx = hub.subscribe();
        let t0 = Instant::now();
        let w0 = SystemTime::UNIX_EPOCH + Duration::from_secs(2_000_000);

        // Sleep #1 resumes.
        assert!(hub.emit_at(
            WakeEvent {
                source: WakeSource::Logind,
                gap: None,
            },
            t0,
            w0,
        ));

        // User sleeps again after 2 s for 3 hours on Linux (`Instant` paused at t0 + 2 s).
        assert!(hub.emit_at(
            WakeEvent {
                source: WakeSource::Logind,
                gap: None,
            },
            t0 + Duration::from_secs(2),
            w0 + Duration::from_secs(3 * 3600 + 2),
        ));

        // Explicit sleep entry allows even a 2 s sleep/resume cycle while suppressing the trailing
        // clock tick from that same resume.
        hub.note_sleep_entry();
        assert!(hub.emit_at(
            WakeEvent {
                source: WakeSource::Logind,
                gap: None,
            },
            t0 + Duration::from_secs(4),
            w0 + Duration::from_secs(3 * 3600 + 4),
        ));
        assert!(!hub.emit_at(
            WakeEvent {
                source: WakeSource::Clock,
                gap: Some(Duration::from_secs(60)),
            },
            t0 + Duration::from_secs(10),
            w0 + Duration::from_secs(3 * 3600 + 10),
        ));

        // Backward NTP jump does not suppress wakes once monotonic time passes the window.
        assert!(hub.emit_at(
            WakeEvent {
                source: WakeSource::Win32,
                gap: None,
            },
            t0 + Duration::from_secs(4) + OS_DEBOUNCE,
            w0 - Duration::from_secs(600),
        ));
        assert_eq!(rx.try_recv().unwrap().source, WakeSource::Logind);
        assert_eq!(rx.try_recv().unwrap().source, WakeSource::Logind);
        assert_eq!(rx.try_recv().unwrap().source, WakeSource::Logind);
        assert_eq!(rx.try_recv().unwrap().source, WakeSource::Win32);
        assert!(rx.try_recv().is_err());
    }

    #[tokio::test(start_paused = true)]
    async fn clock_watcher_emits_once_for_forward_jump_and_ignores_ntp_and_backward_steps() {
        let offset_secs = std::sync::atomic::AtomicI64::new(0);
        let emitted = AtomicUsize::new(0);
        let started = Instant::now();
        let epoch = SystemTime::UNIX_EPOCH + Duration::from_secs(1_000_000);

        let wall_now = || {
            let up = started.elapsed();
            let offset = offset_secs.load(Ordering::Relaxed);
            if offset < 0 {
                epoch + up - Duration::from_secs(offset.unsigned_abs())
            } else {
                epoch + up + Duration::from_secs(offset as u64)
            }
        };

        let watcher = watch_clock_by(WATCH_SLICE, wall_now, |event| {
            assert_eq!(event.source, WakeSource::Clock);
            emitted.fetch_add(1, Ordering::Relaxed);
        });
        tokio::pin!(watcher);

        // Normal slice: no wake.
        let _ = tokio::time::timeout(WATCH_SLICE, &mut watcher).await;
        assert_eq!(emitted.load(Ordering::Relaxed), 0);

        // Small forward adjustment (+30 s): no wake.
        offset_secs.store(30, Ordering::Relaxed);
        let _ = tokio::time::timeout(WATCH_SLICE, &mut watcher).await;
        assert_eq!(emitted.load(Ordering::Relaxed), 0);

        // Backward NTP step (-3600 s): no wake.
        offset_secs.store(-3600, Ordering::Relaxed);
        let _ = tokio::time::timeout(WATCH_SLICE, &mut watcher).await;
        assert_eq!(emitted.load(Ordering::Relaxed), 0);

        // Forward sleep jump (+600 s): emits once.
        offset_secs.store(600, Ordering::Relaxed);
        let _ = tokio::time::timeout(WATCH_SLICE, &mut watcher).await;
        assert_eq!(emitted.load(Ordering::Relaxed), 1);

        // Following steady slice: no second wake.
        let _ = tokio::time::timeout(WATCH_SLICE, &mut watcher).await;
        assert_eq!(emitted.load(Ordering::Relaxed), 1);
    }

    #[tokio::test]
    async fn next_returns_none_when_sender_drops_and_collapses_lagged() {
        let (tx, mut rx) = broadcast::channel::<WakeEvent>(1);
        tx.send(WakeEvent {
            source: WakeSource::Logind,
            gap: None,
        })
        .unwrap();
        tx.send(WakeEvent {
            source: WakeSource::Clock,
            gap: Some(Duration::from_secs(120)),
        })
        .unwrap();
        let event = next(&mut rx).await.expect("collapsed lagged wake");
        assert_eq!(event.source, WakeSource::Clock);
        assert_eq!(event.gap, None);
        // Drain the queued second item, then drop sender.
        let _ = next(&mut rx).await;
        drop(tx);
        assert_eq!(next(&mut rx).await, None);
    }
}
