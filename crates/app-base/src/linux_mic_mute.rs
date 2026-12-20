//! The mute switch of the system's default microphone, as PulseAudio or PipeWire report it.
//! The desktop flips it for the keyboard's mic-mute key and its own volume controls, and a
//! call follows it.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use libpulse_binding::callbacks::ListResult;
use libpulse_binding::context::subscribe::InterestMaskSet;
use libpulse_binding::context::{Context, FlagSet, State};
use libpulse_binding::mainloop::standard::Mainloop;
use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender, unbounded_channel};

/// The server resolves this to whatever the default source is at the time of the call.
const DEFAULT_SOURCE: &str = "@DEFAULT_SOURCE@";
const POLL: Duration = Duration::from_millis(50);
const CONNECT_TIMEOUT: Duration = Duration::from_secs(2);
const RECONNECT_DELAY: Duration = Duration::from_secs(5);

/// Stops the watcher when dropped.
pub struct MicMuteWatch {
    stop: Arc<AtomicBool>,
}

impl Drop for MicMuteWatch {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
    }
}

/// One reading of the switch.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Reading {
    pub muted: bool,
    /// The switch of the same microphone was flipped. False for the first reading and when
    /// another microphone became the default: nobody flipped anything then.
    pub flipped: bool,
}

/// Sends the switch as it is now, then again each time it changes. Nothing is sent while no
/// sound server answers.
pub fn watch() -> (MicMuteWatch, UnboundedReceiver<Reading>) {
    let (sender, receiver) = unbounded_channel();
    let stop = Arc::new(AtomicBool::new(false));
    let thread_stop = Arc::clone(&stop);
    let spawned = std::thread::Builder::new()
        .name("mic-mute-watch".into())
        .spawn(move || {
            let mut last = None;
            while !stopped(&thread_stop, &sender) {
                // The sound server restarts on some logins and device changes.
                follow(&thread_stop, &sender, &mut last);
                wait(&thread_stop, &sender, RECONNECT_DELAY);
            }
        });
    if let Err(error) = spawned {
        log::warn!("the call does not follow the system microphone switch: {error}");
    }
    (MicMuteWatch { stop }, receiver)
}

fn stopped(stop: &AtomicBool, sender: &UnboundedSender<Reading>) -> bool {
    stop.load(Ordering::Relaxed) || sender.is_closed()
}

fn wait(stop: &AtomicBool, sender: &UnboundedSender<Reading>, duration: Duration) {
    let until = std::time::Instant::now() + duration;
    while std::time::Instant::now() < until && !stopped(stop, sender) {
        std::thread::sleep(POLL);
    }
}

/// One connection to the sound server, until it ends or the watch stops.
fn follow(stop: &AtomicBool, sender: &UnboundedSender<Reading>, last: &mut Option<(String, bool)>) {
    let Some(mut mainloop) = Mainloop::new() else {
        return;
    };
    let Some(mut context) = Context::new(&mainloop, "rusty-teams-mic-mute") else {
        return;
    };
    if context.connect(None, FlagSet::NOAUTOSPAWN, None).is_err() {
        return;
    }
    let deadline = std::time::Instant::now() + CONNECT_TIMEOUT;
    loop {
        let _ = mainloop.iterate(false);
        match context.get_state() {
            State::Ready => break,
            State::Failed | State::Terminated => return,
            _ if std::time::Instant::now() > deadline || stopped(stop, sender) => return,
            _ => std::thread::sleep(POLL),
        }
    }

    // A source changed (its mute switch) or the server did (another default source).
    let changed = Arc::new(AtomicBool::new(true));
    let on_event = Arc::clone(&changed);
    context.set_subscribe_callback(Some(Box::new(move |_, _, _| {
        on_event.store(true, Ordering::Relaxed);
    })));
    let subscription = context.subscribe(InterestMaskSet::SOURCE | InterestMaskSet::SERVER, |_| {});

    let muted = Arc::new(std::sync::Mutex::new(None::<(String, bool)>));
    let mut query = None;
    while !stopped(stop, sender) {
        let _ = mainloop.iterate(false);
        if !matches!(context.get_state(), State::Ready) {
            break;
        }
        if changed.swap(false, Ordering::Relaxed) {
            let answer = Arc::clone(&muted);
            // An earlier answer still on its way arrives too; the later one wins.
            query = Some(context.introspect().get_source_info_by_name(
                DEFAULT_SOURCE,
                move |item| {
                    if let ListResult::Item(source) = item {
                        *answer
                            .lock()
                            .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some((
                            source.name.as_deref().unwrap_or_default().to_owned(),
                            source.mute,
                        ));
                    }
                },
            ));
        }
        let now = muted
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .take();
        if let Some((source, now)) = now
            && let Some(reading) = next_report(last, source, now)
            && sender.send(reading).is_err()
        {
            break;
        }
        std::thread::sleep(POLL);
    }
    drop(query);
    drop(subscription);
    context.set_subscribe_callback(None);
    context.disconnect();
}

/// The reading to send when `muted` is news: the first one, another default microphone, or a
/// flip of the same one.
fn next_report(last: &mut Option<(String, bool)>, source: String, muted: bool) -> Option<Reading> {
    let reading = match last.as_ref() {
        Some((known, was)) if *known == source => (*was != muted).then_some(Reading {
            muted,
            flipped: true,
        }),
        _ => Some(Reading {
            muted,
            flipped: false,
        }),
    };
    *last = Some((source, muted));
    reading
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_first_reading_and_every_change_are_reported_once() {
        let mut last = None;
        let mut next = |source: &str, muted| next_report(&mut last, source.to_owned(), muted);
        let reading = |muted, flipped| Some(Reading { muted, flipped });
        assert_eq!(next("laptop", false), reading(false, false));
        assert_eq!(next("laptop", false), None);
        assert_eq!(next("laptop", true), reading(true, true));
        assert_eq!(next("laptop", true), None);
        // Another default microphone is a fresh reading, not a flip.
        assert_eq!(next("headset", false), reading(false, false));
        assert_eq!(next("headset", true), reading(true, true));
        assert_eq!(next("laptop", true), reading(true, false));
    }

    /// Needs a running sound server and `pactl`, and flips the default microphone's switch
    /// for a moment: `cargo test -p app-base linux_mic_mute -- --ignored`.
    #[test]
    #[ignore]
    fn the_watch_reports_the_default_source_switch_live() {
        let pactl = |arguments: &[&str]| {
            let output = std::process::Command::new("pactl")
                .args(arguments)
                .output()
                .expect("pactl");
            String::from_utf8_lossy(&output.stdout).into_owned()
        };
        let read = || pactl(&["get-source-mute", DEFAULT_SOURCE]).contains("yes");
        let set = |muted: bool| {
            pactl(&[
                "set-source-mute",
                DEFAULT_SOURCE,
                if muted { "1" } else { "0" },
            ]);
        };
        let before = read();
        let (_watch, mut readings) = watch();
        let mut next = || {
            let until = std::time::Instant::now() + Duration::from_secs(3);
            loop {
                if let Ok(reading) = readings.try_recv() {
                    return Some((reading.muted, reading.flipped));
                }
                if std::time::Instant::now() > until {
                    return None;
                }
                std::thread::sleep(POLL);
            }
        };
        assert_eq!(next(), Some((before, false)));
        set(!before);
        let flipped = next();
        set(before);
        let restored = next();
        assert_eq!(
            (flipped, restored),
            (Some((!before, true)), Some((before, true)))
        );
        assert_eq!(read(), before);
    }
}
