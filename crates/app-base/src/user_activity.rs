use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{Duration, Instant};

use gpui_kit::{
    DispatchPhase, IntoElement, KeyDownEvent, MouseDownEvent, MouseMoveEvent, ScrollWheelEvent,
    canvas,
};
use tokio::sync::watch;

pub const IDLE_AFTER: Duration = Duration::from_secs(5 * 60);
const SAMPLE_INTERVAL: Duration = Duration::from_secs(15);

static KEEP_ACTIVE: AtomicBool = AtomicBool::new(false);

/// Keeps the status Available (reports activity) without any input, and on macOS keeps the Mac
/// from idle-sleeping so the app stays connected while the user is away. A local setting.
pub fn set_keep_active(enabled: bool) {
    KEEP_ACTIVE.store(enabled, Ordering::Relaxed);
    keep_awake::set(enabled);
}

pub fn keep_active() -> bool {
    KEEP_ACTIVE.load(Ordering::Relaxed)
}

#[cfg(target_os = "macos")]
mod keep_awake {
    use std::process::{Child, Command, Stdio};
    use std::sync::Mutex;

    static HOLD: Mutex<Option<Child>> = Mutex::new(None);

    /// `caffeinate -i` blocks idle sleep and `-w` ends it with this process.
    pub fn set(enabled: bool) {
        let mut hold = HOLD.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        if enabled && hold.is_none() {
            *hold = Command::new("/usr/bin/caffeinate")
                .args(["-i", "-w", &std::process::id().to_string()])
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
                .ok();
        } else if !enabled && let Some(mut child) = hold.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

#[cfg(not(target_os = "macos"))]
mod keep_awake {
    pub fn set(_enabled: bool) {}
}

pub struct UserInput {
    origin: Instant,
    last_input_millis: AtomicU64,
}

const NO_INPUT: u64 = u64::MAX;

impl UserInput {
    pub fn new() -> Arc<Self> {
        Arc::new(UserInput {
            origin: Instant::now(),
            last_input_millis: AtomicU64::new(NO_INPUT),
        })
    }

    pub fn touch(&self) {
        let elapsed = self.origin.elapsed().as_millis() as u64;
        self.last_input_millis.store(elapsed, Ordering::Relaxed);
    }

    fn last_input(&self) -> Option<Instant> {
        match self.last_input_millis.load(Ordering::Relaxed) {
            NO_INPUT => None,
            millis => Some(self.origin + Duration::from_millis(millis)),
        }
    }

    pub fn active_now(&self) -> bool {
        if keep_active() {
            return true;
        }
        let now = Instant::now();
        // Without a system idle time, input in the app's other windows goes unseen: never idle.
        system_idle().is_none_or(|idle| {
            is_active(
                latest_input(self.last_input(), Some(idle), now),
                now,
                IDLE_AFTER,
            )
        })
    }
}

pub fn input_probe(input: Arc<UserInput>) -> impl IntoElement {
    canvas(
        |_, _, _| {},
        move |_, _, window, _| {
            let moved = input.clone();
            window.on_mouse_event(move |_: &MouseMoveEvent, phase, _, _| {
                if phase == DispatchPhase::Capture {
                    moved.touch();
                }
            });
            let pressed = input.clone();
            window.on_mouse_event(move |_: &MouseDownEvent, phase, _, _| {
                if phase == DispatchPhase::Capture {
                    pressed.touch();
                }
            });
            let scrolled = input.clone();
            window.on_mouse_event(move |_: &ScrollWheelEvent, phase, _, _| {
                if phase == DispatchPhase::Capture {
                    scrolled.touch();
                }
            });
            let typed = input.clone();
            window.on_key_event(move |_: &KeyDownEvent, phase, _, _| {
                if phase == DispatchPhase::Capture {
                    typed.touch();
                }
            });
        },
    )
}

pub fn latest_input(
    app_input: Option<Instant>,
    system_idle: Option<Duration>,
    now: Instant,
) -> Option<Instant> {
    let system_input = system_idle.and_then(|idle| now.checked_sub(idle));
    app_input.max(system_input)
}

pub fn is_active(last_input: Option<Instant>, now: Instant, idle_after: Duration) -> bool {
    last_input.is_some_and(|last_input| now.saturating_duration_since(last_input) < idle_after)
}

pub fn activity_change(
    previous: bool,
    last_input: Option<Instant>,
    now: Instant,
    idle_after: Duration,
) -> Option<bool> {
    let current = is_active(last_input, now, idle_after);
    (current != previous).then_some(current)
}

pub fn track(input: Arc<UserInput>) -> watch::Receiver<bool> {
    let (sender, receiver) = watch::channel(false);
    crate::runtime::handle().spawn(async move {
        let mut interval = tokio::time::interval(SAMPLE_INTERVAL);
        interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            interval.tick().await;
            let now = Instant::now();
            let last_input = if keep_active() {
                Some(now)
            } else {
                latest_input(input.last_input(), system_idle(), now)
            };
            let previous = *sender.borrow();
            if let Some(current) = activity_change(previous, last_input, now, IDLE_AFTER) {
                sender.send_replace(current);
            }
        }
    });
    receiver
}

#[cfg(windows)]
fn system_idle() -> Option<Duration> {
    use windows::Win32::System::SystemInformation::GetTickCount;
    use windows::Win32::UI::Input::KeyboardAndMouse::{GetLastInputInfo, LASTINPUTINFO};

    let mut info = LASTINPUTINFO {
        cbSize: std::mem::size_of::<LASTINPUTINFO>() as u32,
        dwTime: 0,
    };
    unsafe { GetLastInputInfo(&mut info) }.as_bool().then(|| {
        let idle_millis = unsafe { GetTickCount() }.wrapping_sub(info.dwTime);
        Duration::from_millis(u64::from(idle_millis))
    })
}

#[cfg(target_os = "linux")]
fn system_idle() -> Option<Duration> {
    crate::linux_idle::system_idle()
}

#[cfg(target_os = "macos")]
fn system_idle() -> Option<Duration> {
    idle_from_seconds(macos_idle::seconds_since_last_input())
}

#[cfg(target_os = "macos")]
mod macos_idle {
    const COMBINED_SESSION_STATE: i32 = 0;
    const ANY_INPUT_EVENT_TYPE: u32 = u32::MAX;

    #[link(name = "CoreGraphics", kind = "framework")]
    unsafe extern "C" {
        fn CGEventSourceSecondsSinceLastEventType(source_state: i32, event_type: u32) -> f64;
    }

    pub fn seconds_since_last_input() -> f64 {
        // SAFETY: plain value arguments, no pointers; the call only reads session state.
        unsafe {
            CGEventSourceSecondsSinceLastEventType(COMBINED_SESSION_STATE, ANY_INPUT_EVENT_TYPE)
        }
    }
}

#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
fn idle_from_seconds(seconds: f64) -> Option<Duration> {
    Duration::try_from_secs_f64(seconds).ok()
}

#[cfg(not(any(windows, target_os = "linux", target_os = "macos")))]
fn system_idle() -> Option<Duration> {
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    fn seconds(count: u64) -> Duration {
        Duration::from_secs(count)
    }

    #[test]
    fn active_until_the_idle_threshold() {
        let last_input = Instant::now();
        assert!(is_active(
            Some(last_input),
            last_input + seconds(299),
            IDLE_AFTER
        ));
        assert!(!is_active(
            Some(last_input),
            last_input + seconds(300),
            IDLE_AFTER
        ));
        assert!(is_active(
            Some(last_input + seconds(10)),
            last_input,
            IDLE_AFTER
        ));
    }

    #[test]
    fn without_any_input_the_user_is_inactive() {
        assert!(!is_active(None, Instant::now(), IDLE_AFTER));
        assert_eq!(
            activity_change(false, None, Instant::now(), IDLE_AFTER),
            None
        );
    }

    #[test]
    fn only_a_change_of_state_is_reported() {
        let last_input = Some(Instant::now());
        let at = |offset: u64| last_input.unwrap() + seconds(offset);
        assert_eq!(activity_change(true, last_input, at(10), IDLE_AFTER), None);
        assert_eq!(
            activity_change(true, last_input, at(301), IDLE_AFTER),
            Some(false)
        );
        assert_eq!(
            activity_change(false, last_input, at(301), IDLE_AFTER),
            None
        );
        assert_eq!(
            activity_change(false, Some(at(400)), at(401), IDLE_AFTER),
            Some(true)
        );
        assert_eq!(
            activity_change(false, last_input, at(10), IDLE_AFTER),
            Some(true)
        );
    }

    #[test]
    fn system_input_counts_when_newer_than_app_input() {
        let now = Instant::now() + seconds(1000);
        let app_input = Some(now - seconds(900));
        assert_eq!(
            latest_input(app_input, Some(seconds(20)), now),
            Some(now - seconds(20))
        );
        assert_eq!(latest_input(app_input, Some(seconds(2000)), now), app_input);
        assert_eq!(latest_input(app_input, None, now), app_input);
        assert_eq!(
            latest_input(None, Some(seconds(20)), now),
            Some(now - seconds(20))
        );
        assert_eq!(latest_input(None, None, now), None);
    }

    #[test]
    fn idle_seconds_convert_only_when_valid() {
        assert_eq!(idle_from_seconds(42.5), Some(Duration::from_millis(42_500)));
        assert_eq!(idle_from_seconds(0.0), Some(Duration::ZERO));
        assert_eq!(idle_from_seconds(-1.0), None);
        assert_eq!(idle_from_seconds(f64::NAN), None);
        assert_eq!(idle_from_seconds(f64::INFINITY), None);
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn macos_reports_a_system_idle_time() {
        assert!(system_idle().is_some());
    }

    #[test]
    fn touch_sets_and_moves_the_last_input_forward() {
        let input = UserInput::new();
        assert_eq!(input.last_input(), None);
        input.touch();
        let first = input.last_input().unwrap();
        std::thread::sleep(Duration::from_millis(5));
        input.touch();
        assert!(input.last_input().unwrap() > first);
    }
}
