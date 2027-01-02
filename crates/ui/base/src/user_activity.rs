use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use gpui_kit::{
    DispatchPhase, IntoElement, KeyDownEvent, MouseDownEvent, MouseMoveEvent, ScrollWheelEvent,
    canvas,
};
use tokio::sync::watch;

pub const IDLE_AFTER: Duration = Duration::from_secs(5 * 60);
const SAMPLE_INTERVAL: Duration = Duration::from_secs(15);
/// The choices for "Show me as Away after", in minutes (#774). Five is Teams' fixed time.
pub const AWAY_AFTER_MINUTES: [u64; 5] = [5, 15, 30, 60, 120];
const AWAY_AFTER_KEY: &str = "away_after_minutes";
const NEVER: &str = "never";

pub struct UserInput {
    origin: Instant,
    last_input_millis: AtomicU64,
    away_after_secs: AtomicU64,
}

const NO_INPUT: u64 = u64::MAX;
const NEVER_AWAY: u64 = 0;

impl UserInput {
    pub fn new() -> Arc<Self> {
        Arc::new(UserInput {
            origin: Instant::now(),
            last_input_millis: AtomicU64::new(NO_INPUT),
            away_after_secs: AtomicU64::new(IDLE_AFTER.as_secs()),
        })
    }

    /// `None` never shows the user as Away for lack of input. Takes effect at the next sample.
    pub fn set_away_after(&self, away_after: Option<Duration>) {
        let secs = away_after.map_or(NEVER_AWAY, |after| after.as_secs().max(1));
        self.away_after_secs.store(secs, Ordering::Relaxed);
    }

    pub fn away_after(&self) -> Option<Duration> {
        match self.away_after_secs.load(Ordering::Relaxed) {
            NEVER_AWAY => None,
            secs => Some(Duration::from_secs(secs)),
        }
    }

    pub fn touch(&self) {
        let elapsed = self.origin.elapsed().as_millis() as u64;
        self.last_input_millis.store(elapsed, Ordering::Relaxed);
        crate::graphics_wake::note_input();
    }

    fn last_input(&self) -> Option<Instant> {
        match self.last_input_millis.load(Ordering::Relaxed) {
            NO_INPUT => None,
            millis => Some(self.origin + Duration::from_millis(millis)),
        }
    }

    pub fn active_now(&self) -> bool {
        let now = Instant::now();
        // Without a system idle time, input in the app's other windows goes unseen: never idle.
        system_idle().is_none_or(|idle| {
            is_active(
                latest_input(self.last_input(), Some(idle), now),
                now,
                Some(IDLE_AFTER),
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

/// `idle_after` is `None` when the user never counts as away.
pub fn is_active(last_input: Option<Instant>, now: Instant, idle_after: Option<Duration>) -> bool {
    idle_after.is_none_or(|idle_after| {
        last_input.is_some_and(|last_input| now.saturating_duration_since(last_input) < idle_after)
    })
}

pub fn activity_change(
    previous: bool,
    last_input: Option<Instant>,
    now: Instant,
    idle_after: Option<Duration>,
) -> Option<bool> {
    let current = is_active(last_input, now, idle_after);
    (current != previous).then_some(current)
}

/// For a start without a window: never active, and never a change.
pub fn nobody_there() -> watch::Receiver<bool> {
    static NEVER: std::sync::OnceLock<watch::Sender<bool>> = std::sync::OnceLock::new();
    NEVER.get_or_init(|| watch::channel(false).0).subscribe()
}

/// Whether the user is here, for the presence: waits as long as the user chose, and `Never` counts
/// as here even before any input.
pub fn track_presence(input: Arc<UserInput>) -> watch::Receiver<bool> {
    track_with(input, UserInput::away_after)
}

/// Whether the user is here, for everything else, such as marking messages as read.
pub fn track(input: Arc<UserInput>) -> watch::Receiver<bool> {
    track_with(input, |_| Some(IDLE_AFTER))
}

fn track_with(
    input: Arc<UserInput>,
    idle_after: fn(&UserInput) -> Option<Duration>,
) -> watch::Receiver<bool> {
    let (sender, receiver) = watch::channel(false);
    crate::runtime::handle().spawn(async move {
        let mut interval = tokio::time::interval(SAMPLE_INTERVAL);
        interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            interval.tick().await;
            let now = Instant::now();
            let last_input = latest_input(input.last_input(), system_idle(), now);
            let previous = *sender.borrow();
            let idle_after = idle_after(&input);
            if let Some(current) = activity_change(previous, last_input, now, idle_after) {
                sender.send_replace(current);
            }
        }
    });
    receiver
}

/// Local database, one value per account for every org: there is one input tracker per app.
/// Teams has no such setting; its time is the default (ADR 0066).
pub fn load_away_after(store: &store::Store) -> Option<Duration> {
    let value = store.meta(AWAY_AFTER_KEY).ok().flatten();
    parse_away_after(value.as_deref())
}

pub fn save_away_after(store: &store::Store, away_after: Option<Duration>) {
    let value = away_after.map_or_else(
        || NEVER.to_owned(),
        |after| (after.as_secs() / 60).to_string(),
    );
    if let Err(error) = store.set_meta(AWAY_AFTER_KEY, &value) {
        log::warn!("saving {AWAY_AFTER_KEY} failed: {error}");
    }
}

fn parse_away_after(value: Option<&str>) -> Option<Duration> {
    match value {
        Some(NEVER) => None,
        Some(minutes) => match minutes.parse::<u64>() {
            Ok(minutes) if AWAY_AFTER_MINUTES.contains(&minutes) => {
                Some(Duration::from_secs(minutes * 60))
            }
            _ => Some(IDLE_AFTER),
        },
        None => Some(IDLE_AFTER),
    }
}

/// Whether nobody touched the computer for `quiet`. True as well when the system does not say.
pub fn untouched_for(quiet: Duration) -> bool {
    system_idle().is_none_or(|idle| idle >= quiet)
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
            Some(IDLE_AFTER)
        ));
        assert!(!is_active(
            Some(last_input),
            last_input + seconds(300),
            Some(IDLE_AFTER)
        ));
        assert!(is_active(
            Some(last_input + seconds(10)),
            last_input,
            Some(IDLE_AFTER)
        ));
    }

    #[test]
    fn without_any_input_the_user_is_inactive() {
        assert!(!is_active(None, Instant::now(), Some(IDLE_AFTER)));
        assert_eq!(
            activity_change(false, None, Instant::now(), Some(IDLE_AFTER)),
            None
        );
    }

    #[test]
    fn only_a_change_of_state_is_reported() {
        let last_input = Some(Instant::now());
        let at = |offset: u64| last_input.unwrap() + seconds(offset);
        assert_eq!(
            activity_change(true, last_input, at(10), Some(IDLE_AFTER)),
            None
        );
        assert_eq!(
            activity_change(true, last_input, at(301), Some(IDLE_AFTER)),
            Some(false)
        );
        assert_eq!(
            activity_change(false, last_input, at(301), Some(IDLE_AFTER)),
            None
        );
        assert_eq!(
            activity_change(false, Some(at(400)), at(401), Some(IDLE_AFTER)),
            Some(true)
        );
        assert_eq!(
            activity_change(false, last_input, at(10), Some(IDLE_AFTER)),
            Some(true)
        );
    }

    #[test]
    fn never_away_keeps_the_user_active() {
        let last_input = Instant::now();
        let later = last_input + seconds(24 * 60 * 60);
        assert!(is_active(Some(last_input), later, None));
        assert!(is_active(None, later, None), "no input since the start");
    }

    #[test]
    fn the_away_time_is_shared_and_never_is_kept_apart() {
        let input = UserInput::new();
        assert_eq!(input.away_after(), Some(IDLE_AFTER));
        input.set_away_after(Some(seconds(30 * 60)));
        assert_eq!(input.away_after(), Some(seconds(30 * 60)));
        input.set_away_after(None);
        assert_eq!(input.away_after(), None);
    }

    #[test]
    fn a_saved_away_time_reads_back_and_odd_values_fall_back() {
        assert_eq!(parse_away_after(None), Some(IDLE_AFTER));
        assert_eq!(parse_away_after(Some("never")), None);
        assert_eq!(parse_away_after(Some("60")), Some(seconds(60 * 60)));
        assert_eq!(parse_away_after(Some("7")), Some(IDLE_AFTER));
        assert_eq!(parse_away_after(Some("soon")), Some(IDLE_AFTER));
        let store = store::Store::open_in_memory().unwrap();
        assert_eq!(load_away_after(&store), Some(IDLE_AFTER));
        save_away_after(&store, Some(seconds(120 * 60)));
        assert_eq!(load_away_after(&store), Some(seconds(120 * 60)));
        save_away_after(&store, None);
        assert_eq!(load_away_after(&store), None);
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
