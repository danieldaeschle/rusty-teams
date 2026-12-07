//! System-wide idle time on a Wayland session via `ext-idle-notify-v1`.
//!
//! Wayland idle follows <https://github.com/danieldaeschle/rusty-teams/pull/96>
//! by Lukas Grundtner. This product line ships only that Wayland slice because
//! it does not run X11 sessions. Without `WAYLAND_DISPLAY`, or when the
//! compositor does not offer the protocol, this returns `None` and presence
//! stays based on input inside the app window.
//!
//! GNOME's Mutter does not offer `ext-idle-notify-v1`; there the idle time comes from
//! its `org.gnome.Mutter.IdleMonitor` D-Bus service instead.

use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use wayland_client::globals::{GlobalListContents, registry_queue_init};
use wayland_client::protocol::{wl_registry, wl_seat};
use wayland_client::{Connection, Dispatch, Proxy, QueueHandle};
use wayland_protocols::ext::idle_notify::v1::client::ext_idle_notification_v1::{
    self, ExtIdleNotificationV1,
};
use wayland_protocols::ext::idle_notify::v1::client::ext_idle_notifier_v1::ExtIdleNotifierV1;

/// The compositor reports idle only after this much quiet, so it is added back on.
const NOTIFY_AFTER: Duration = Duration::from_secs(5);
const INPUT_IDLE_VERSION: u32 = 2;

#[derive(Default)]
struct WaylandIdle {
    available: bool,
    idle_since: Option<Instant>,
}

pub fn system_idle() -> Option<Duration> {
    if std::env::var_os("WAYLAND_DISPLAY").is_some() {
        wayland_idle().or_else(mutter_idle)
    } else {
        None
    }
}

/// As often as presence reads the idle time (`user_activity`), so no answer goes unread.
const MUTTER_SAMPLE: Duration = Duration::from_secs(15);
/// A busy gnome-shell must not stall the loop: a later answer counts as a failure.
const MUTTER_TIMEOUT: Duration = Duration::from_secs(5);
/// Calls in a row that may fail (a minute) before Mutter counts as gone: before its first answer
/// asking stops, so a gnome-shell still busy at login does not turn the idle time off; after it
/// the last answer is dropped. Until then the last answer stands.
const MUTTER_TRIES: u32 = 4;

#[derive(Default)]
struct MutterIdle {
    /// The idle time Mutter last reported.
    sample: Option<Duration>,
    answered: bool,
    /// Failed calls in a row.
    failures: u32,
}

fn mutter_idle() -> Option<Duration> {
    static STATE: OnceLock<Arc<Mutex<MutterIdle>>> = OnceLock::new();
    let state = STATE.get_or_init(|| {
        let state = Arc::new(Mutex::new(MutterIdle::default()));
        crate::runtime::handle().spawn(watch_mutter(state.clone()));
        state
    });
    // The sample as Mutter gave it, not counted on between calls: Away may come up to one
    // sample late, but a user who came back in another app is never shown Away for a moment.
    // Mutter resets it on resume from suspend.
    state.lock().ok()?.sample
}

async fn watch_mutter(state: Arc<Mutex<MutterIdle>>) {
    let Ok(connection) = zbus::Connection::session().await else {
        return;
    };
    let mut interval = tokio::time::interval(MUTTER_SAMPLE);
    interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    loop {
        interval.tick().await;
        let call = connection.call_method(
            Some("org.gnome.Mutter.IdleMonitor"),
            "/org/gnome/Mutter/IdleMonitor/Core",
            Some("org.gnome.Mutter.IdleMonitor"),
            "GetIdletime",
            &(),
        );
        let idle = tokio::time::timeout(MUTTER_TIMEOUT, call)
            .await
            .ok()
            .and_then(|reply| reply.ok())
            .and_then(|reply| reply.body().deserialize::<u64>().ok())
            .map(Duration::from_millis);
        let Ok(mut state) = state.lock() else {
            return;
        };
        state.answered |= idle.is_some();
        state.failures = if idle.is_some() {
            0
        } else {
            state.failures + 1
        };
        match next_sample(state.answered, state.failures, idle) {
            MutterStep::Set(idle) => state.sample = Some(idle),
            MutterStep::KeepLast => {}
            MutterStep::Drop => state.sample = None,
            MutterStep::Stop => return,
        }
    }
}

#[derive(Debug, PartialEq)]
enum MutterStep {
    Set(Duration),
    KeepLast,
    Drop,
    Stop,
}

/// A short failure keeps the last answer, so one slow reply does not hand presence back to input
/// in the window alone. After [`MUTTER_TRIES`] failures in a row the answer is dropped and asking
/// goes on; without any answer yet (another compositor) asking stops.
fn next_sample(answered: bool, failures: u32, idle: Option<Duration>) -> MutterStep {
    match idle {
        Some(idle) => MutterStep::Set(idle),
        None if failures < MUTTER_TRIES => MutterStep::KeepLast,
        None if answered => MutterStep::Drop,
        None => MutterStep::Stop,
    }
}

fn wayland_idle() -> Option<Duration> {
    static STATE: OnceLock<Arc<Mutex<WaylandIdle>>> = OnceLock::new();
    let state = STATE.get_or_init(|| {
        let state = Arc::new(Mutex::new(WaylandIdle::default()));
        let watched = state.clone();
        let _ = std::thread::Builder::new()
            .name("wayland-idle".into())
            .spawn(move || watch_wayland(watched));
        state
    });
    let state = state.lock().ok()?;
    state
        .available
        .then(|| idle_duration(state.idle_since, Instant::now()))
}

pub fn idle_duration(idle_since: Option<Instant>, now: Instant) -> Duration {
    idle_since.map_or(Duration::ZERO, |since| now.saturating_duration_since(since))
}

struct Watcher {
    state: Arc<Mutex<WaylandIdle>>,
}

fn watch_wayland(state: Arc<Mutex<WaylandIdle>>) -> Option<()> {
    let connection = Connection::connect_to_env().ok()?;
    let (globals, mut queue) = registry_queue_init::<Watcher>(&connection).ok()?;
    let handle = queue.handle();
    let seat: wl_seat::WlSeat = globals.bind(&handle, 1..=1, ()).ok()?;
    let notifier: ExtIdleNotifierV1 = globals.bind(&handle, 1..=INPUT_IDLE_VERSION, ()).ok()?;
    let timeout = u32::try_from(NOTIFY_AFTER.as_millis()).ok()?;
    // Version 2 counts input only, like Windows' last-input time. Version 1 also
    // honours idle inhibitors such as a playing video.
    let _notification = if notifier.version() >= INPUT_IDLE_VERSION {
        notifier.get_input_idle_notification(timeout, &seat, &handle, ())
    } else {
        notifier.get_idle_notification(timeout, &seat, &handle, ())
    };
    state.lock().ok()?.available = true;
    let mut watcher = Watcher { state };
    loop {
        queue.blocking_dispatch(&mut watcher).ok()?;
    }
}

impl Dispatch<ExtIdleNotificationV1, ()> for Watcher {
    fn event(
        watcher: &mut Self,
        _: &ExtIdleNotificationV1,
        event: ext_idle_notification_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        let Ok(mut state) = watcher.state.lock() else {
            return;
        };
        match event {
            ext_idle_notification_v1::Event::Idled => {
                state.idle_since = Instant::now().checked_sub(NOTIFY_AFTER);
            }
            ext_idle_notification_v1::Event::Resumed => state.idle_since = None,
            _ => {}
        }
    }
}

impl Dispatch<wl_registry::WlRegistry, GlobalListContents> for Watcher {
    fn event(
        _: &mut Self,
        _: &wl_registry::WlRegistry,
        _: wl_registry::Event,
        _: &GlobalListContents,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<wl_seat::WlSeat, ()> for Watcher {
    fn event(
        _: &mut Self,
        _: &wl_seat::WlSeat,
        _: wl_seat::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<ExtIdleNotifierV1, ()> for Watcher {
    fn event(
        _: &mut Self,
        _: &ExtIdleNotifierV1,
        _: <ExtIdleNotifierV1 as Proxy>::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn idle_counts_from_the_reported_start_and_is_zero_while_active() {
        let now = Instant::now();
        assert_eq!(idle_duration(None, now), Duration::ZERO);
        let since = now.checked_sub(Duration::from_secs(400)).unwrap();
        assert_eq!(idle_duration(Some(since), now), Duration::from_secs(400));
    }

    #[test]
    fn a_short_mutter_failure_keeps_the_last_answer() {
        let idle = Duration::from_secs(3);
        assert_eq!(next_sample(true, 0, Some(idle)), MutterStep::Set(idle));
        assert_eq!(next_sample(true, 1, None), MutterStep::KeepLast);
        assert_eq!(
            next_sample(true, MUTTER_TRIES - 1, None),
            MutterStep::KeepLast
        );
        assert_eq!(next_sample(true, MUTTER_TRIES, None), MutterStep::Drop);
    }

    #[test]
    fn without_mutter_asking_stops_after_the_first_tries() {
        assert_eq!(next_sample(false, 1, None), MutterStep::KeepLast);
        assert_eq!(next_sample(false, MUTTER_TRIES, None), MutterStep::Stop);
    }
}
