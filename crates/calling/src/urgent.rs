//! Mute, hold, camera off and hanging up take effect when the user asks, not when the call loop gets
//! to them: a video encoder being set up can hold libwebrtc's threads, and with them the call
//! loop, for seconds. Nothing in here calls into libwebrtc's threads.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender, unbounded_channel};

use crate::control::{CallCommand, CallUpdate};
use crate::mute::MuteCommand;
use crate::noise_stage::MicrophoneSilence;
use crate::state::{CallSignal, CallState};

/// Closes one frame source: its sink takes no more frames and its thread ends.
#[derive(Clone)]
pub(crate) struct FrameStop {
    pub(crate) sink_closed: Arc<AtomicBool>,
    pub(crate) thread_stop: Option<Arc<AtomicBool>>,
}

impl FrameStop {
    fn stop(&self) {
        self.sink_closed.store(true, Ordering::SeqCst);
        if let Some(stop) = &self.thread_stop {
            stop.store(true, Ordering::SeqCst);
        }
    }
}

struct Shared {
    state: CallState,
    hung_up: bool,
    /// What the call loop last reported, and what the app was last told.
    muted: bool,
    shown_muted: bool,
    /// What `muted` becomes once the mute commands on their way are done.
    expected_muted: bool,
    mutes_waiting: usize,
    /// The call loop carries out a mute the app has heard of, and has not reported it yet.
    repeats_mute: bool,
    /// The app has heard of a mute that came before the call started.
    told_early: bool,
    camera_offs_waiting: usize,
    camera: Option<FrameStop>,
    screen: Option<FrameStop>,
    /// Runs while microphone and computer sound are mixed for this call.
    sound_running: Option<Arc<AtomicBool>>,
}

pub(crate) struct Urgent {
    updates: UnboundedSender<CallUpdate>,
    shared: Mutex<Shared>,
}

/// Lives until the call loop has carried out the command it came with.
pub(crate) struct Hold {
    urgent: Arc<Urgent>,
    mute: bool,
    camera_off: bool,
    silence: Option<MicrophoneSilence>,
}

impl Hold {
    /// The call loop starts to carry out the command.
    pub(crate) fn begin(&self) {
        if self.mute {
            self.urgent.lock().repeats_mute = true;
        }
    }

    #[cfg(test)]
    fn silent(&self) -> bool {
        self.silence.is_some()
    }
}

impl Drop for Hold {
    fn drop(&mut self) {
        let mut shared = self.urgent.lock();
        if self.mute {
            shared.mutes_waiting -= 1;
            shared.repeats_mute = false;
            if shared.mutes_waiting == 0 {
                shared.expected_muted = shared.muted;
                // The call loop may have refused, or an organizer changed it meanwhile.
                if shared.shown_muted != shared.muted {
                    shared.shown_muted = shared.muted;
                    let _ = self.urgent.updates.send(CallUpdate::Muted(shared.muted));
                }
            }
        }
        if self.camera_off {
            shared.camera_offs_waiting -= 1;
        }
        drop(self.silence.take());
    }
}

pub(crate) struct Queued {
    pub(crate) command: CallCommand,
    pub(crate) hold: Option<Hold>,
}

impl From<CallCommand> for Queued {
    fn from(command: CallCommand) -> Self {
        Queued {
            command,
            hold: None,
        }
    }
}

impl Urgent {
    pub(crate) fn new(updates: UnboundedSender<CallUpdate>) -> Arc<Self> {
        Arc::new(Urgent {
            updates,
            shared: Mutex::new(Shared {
                state: CallState::Idle,
                hung_up: false,
                muted: false,
                shown_muted: false,
                expected_muted: false,
                mutes_waiting: 0,
                repeats_mute: false,
                told_early: false,
                camera_offs_waiting: 0,
                camera: None,
                screen: None,
                sound_running: None,
            }),
        })
    }

    fn lock(&self) -> MutexGuard<'_, Shared> {
        self.shared.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Passes an update of the call loop on, unless the user has asked for something newer: a
    /// state after a hang-up, or an unmute or camera-on while a mute or camera-off waits.
    pub(crate) fn report(&self, update: CallUpdate) {
        let mut shared = self.lock();
        match &update {
            CallUpdate::State(_) if shared.hung_up => return,
            CallUpdate::State(state) => shared.state = state.clone(),
            CallUpdate::Muted(muted) => {
                shared.muted = *muted;
                if shared.mutes_waiting == 0 {
                    shared.expected_muted = *muted;
                } else if shared.expected_muted != *muted {
                    return;
                } else if shared.shown_muted == *muted && std::mem::take(&mut shared.repeats_mute) {
                    // `take` has told the app, which counts one report per mute. A mute by the
                    // organizer meanwhile is another one.
                    return;
                }
                shared.shown_muted = *muted;
            }
            CallUpdate::Camera(true) if shared.camera_offs_waiting > 0 => return,
            _ => {}
        }
        let _ = self.updates.send(update);
    }

    /// A capture that starts while a camera-off or a hang-up waits is stopped at once.
    pub(crate) fn camera_started(&self, stop: FrameStop) {
        let mut shared = self.lock();
        if shared.hung_up || shared.camera_offs_waiting > 0 {
            stop.stop();
        }
        shared.camera = Some(stop);
    }

    pub(crate) fn screen_started(&self, stop: FrameStop) {
        let mut shared = self.lock();
        if shared.hung_up {
            stop.stop();
        }
        shared.screen = Some(stop);
    }

    pub(crate) fn sound_started(&self, running: Arc<AtomicBool>) {
        let mut shared = self.lock();
        if shared.hung_up {
            running.store(false, Ordering::SeqCst);
        }
        shared.sound_running = Some(running);
    }

    /// Carries out what cannot wait and returns the command for the call loop.
    pub(crate) fn take(self: &Arc<Self>, mut command: CallCommand) -> Queued {
        let mut shared = self.lock();
        // A meeting still being joined is ended for everyone after the join, as the call loop
        // does it.
        let joining = matches!(shared.state, CallState::Idle | CallState::Connecting);
        if command == CallCommand::EndMeeting && joining {
            return command.into();
        }
        let mut hold = Hold {
            urgent: self.clone(),
            mute: false,
            camera_off: false,
            silence: None,
        };
        match &command {
            CallCommand::Mute(_) | CallCommand::DisableAudio => {
                let muted = match &command {
                    CallCommand::Mute(mute) => mute.target(shared.expected_muted),
                    _ => true,
                };
                hold.mute = true;
                shared.mutes_waiting += 1;
                shared.expected_muted = muted;
                // A toggle is fixed here, whatever changes before the loop reads it.
                if matches!(command, CallCommand::Mute(_)) {
                    command = CallCommand::Mute(if muted {
                        MuteCommand::Mute
                    } else {
                        MuteCommand::Unmute
                    });
                }
                if muted {
                    hold.silence = Some(MicrophoneSilence::start());
                    shared.shown_muted = true;
                    shared.told_early = true;
                    let _ = self.updates.send(CallUpdate::Muted(true));
                } else if joining && shared.shown_muted {
                    // The call loop gets to it only after the join, and until then a click has to
                    // mean what the button shows.
                    shared.shown_muted = false;
                    let _ = self.updates.send(CallUpdate::Muted(false));
                }
            }
            // The app hears about the hold itself from the call loop. Its silence ends once the call
            // loop has silenced the call or refused the hold.
            CallCommand::Hold(true) | CallCommand::HoldForSwitch => {
                hold.silence = Some(MicrophoneSilence::start());
            }
            CallCommand::SetCamera(false) => {
                hold.camera_off = true;
                shared.camera_offs_waiting += 1;
                if let Some(camera) = &shared.camera {
                    camera.stop();
                }
                let _ = self.updates.send(CallUpdate::Camera(false));
            }
            CallCommand::Hangup | CallCommand::EndMeeting => {
                hold.silence = Some(MicrophoneSilence::start());
                for stop in [&shared.camera, &shared.screen].into_iter().flatten() {
                    stop.stop();
                }
                if let Some(running) = &shared.sound_running {
                    running.store(false, Ordering::SeqCst);
                }
                if !shared.hung_up {
                    shared.hung_up = true;
                    if !matches!(shared.state, CallState::Ended { .. }) {
                        let state = match &shared.state {
                            CallState::Idle => CallState::Connecting,
                            state => state.clone(),
                        };
                        shared.state =
                            state.next(CallSignal::LocalLeave, std::time::Instant::now());
                        let _ = self.updates.send(CallUpdate::State(shared.state.clone()));
                    }
                }
            }
            _ => {
                // `hold` locks `shared` when it is dropped.
                drop(shared);
                return command.into();
            }
        }
        Queued {
            command,
            hold: Some(hold),
        }
    }

    /// `muted` is how the call starts.
    pub(crate) fn start(&self, muted: bool) {
        let mut shared = self.lock();
        shared.muted = muted;
        shared.shown_muted = muted;
        shared.expected_muted = muted;
    }

    /// The app shows a new call as unmuted until it hears otherwise.
    pub(crate) fn show_expected_mute(&self) {
        let mut shared = self.lock();
        shared.shown_muted = shared.expected_muted;
        if shared.shown_muted && !shared.told_early {
            let _ = self.updates.send(CallUpdate::Muted(true));
        }
    }

    /// Reads the commands on a thread of its own, so it runs even if every runtime thread waits
    /// for libwebrtc. Ends with the call.
    pub(crate) fn watch(
        self: &Arc<Self>,
        mut commands: UnboundedReceiver<CallCommand>,
    ) -> std::io::Result<UnboundedReceiver<Queued>> {
        let (queue, queued) = unbounded_channel();
        let urgent = self.clone();
        let runtime = tokio::runtime::Handle::current();
        std::thread::Builder::new()
            .name("call-commands".into())
            .spawn(move || {
                runtime.block_on(async move {
                    loop {
                        let command = tokio::select! {
                            command = commands.recv() => command,
                            _ = queue.closed() => None,
                        };
                        let Some(command) = command else { return };
                        if queue.send(urgent.take(command)).is_err() {
                            return;
                        }
                    }
                });
            })?;
        Ok(queued)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::state::EndReason;
    use std::time::Instant;

    fn urgent() -> (Arc<Urgent>, UnboundedReceiver<CallUpdate>) {
        let (updates, received) = unbounded_channel();
        (Urgent::new(updates), received)
    }

    fn frames() -> FrameStop {
        FrameStop {
            sink_closed: Arc::default(),
            thread_stop: Some(Arc::default()),
        }
    }

    fn stopped(stop: &FrameStop) -> bool {
        stop.sink_closed.load(Ordering::SeqCst)
            && stop.thread_stop.as_ref().unwrap().load(Ordering::SeqCst)
    }

    fn silent(queued: &Queued) -> bool {
        queued.hold.as_ref().unwrap().silent()
    }

    #[test]
    fn a_hang_up_ends_the_call_for_the_app_and_stops_every_source_at_once() {
        let (urgent, mut updates) = urgent();
        let (camera, screen) = (frames(), frames());
        let sound = Arc::new(AtomicBool::new(true));
        urgent.sound_started(sound.clone());
        urgent.camera_started(camera.clone());
        urgent.screen_started(screen.clone());
        urgent.report(CallUpdate::State(CallState::Connected {
            since: Instant::now(),
        }));
        let _ = updates.try_recv();
        let queued = urgent.take(CallCommand::Hangup);
        assert!(silent(&queued));
        assert!(stopped(&camera) && stopped(&screen));
        assert!(!sound.load(Ordering::SeqCst));
        assert!(matches!(
            updates.try_recv(),
            Ok(CallUpdate::State(CallState::Ended {
                reason: EndReason::LocalHangup
            }))
        ));
        urgent.report(CallUpdate::State(CallState::Ended {
            reason: EndReason::Dropped,
        }));
        assert!(updates.try_recv().is_err(), "the app hears one end only");
        let late = frames();
        urgent.camera_started(late.clone());
        assert!(stopped(&late), "no camera starts after the hang-up");
    }

    #[test]
    fn hanging_up_before_the_call_connected_is_a_cancel() {
        let (urgent, mut updates) = urgent();
        let _queued = urgent.take(CallCommand::Hangup);
        assert!(matches!(
            updates.try_recv(),
            Ok(CallUpdate::State(CallState::Ended {
                reason: EndReason::Cancelled
            }))
        ));
    }

    #[test]
    fn ending_a_meeting_that_is_still_joining_waits_for_the_call_loop() {
        let (urgent, mut updates) = urgent();
        assert!(urgent.take(CallCommand::EndMeeting).hold.is_none());
        assert!(updates.try_recv().is_err());
        urgent.report(CallUpdate::State(CallState::Connected {
            since: Instant::now(),
        }));
        assert!(silent(&urgent.take(CallCommand::EndMeeting)));
    }

    #[test]
    fn toggles_silence_only_when_they_mute_and_until_the_loop_is_done() {
        let (urgent, mut updates) = urgent();
        urgent.report(CallUpdate::State(CallState::Connected {
            since: Instant::now(),
        }));
        let _ = updates.try_recv();
        let toggle = || CallCommand::Mute(MuteCommand::Toggle);
        let first = urgent.take(toggle());
        assert!(silent(&first));
        assert_eq!(first.command, CallCommand::Mute(MuteCommand::Mute));
        assert!(matches!(updates.try_recv(), Ok(CallUpdate::Muted(true))));
        let second = urgent.take(toggle());
        assert!(!silent(&second), "unmuting waits for the call loop");
        assert!(updates.try_recv().is_err());
        let third = urgent.take(toggle());
        assert!(silent(&third));
        let _ = updates.try_recv();
        urgent.report(CallUpdate::Muted(false));
        assert!(updates.try_recv().is_err(), "a mute still waits");
        drop((first, second, third));
        // The loop left the call unmuted, so the app hears it.
        assert!(matches!(updates.try_recv(), Ok(CallUpdate::Muted(false))));
        assert!(!urgent.lock().expected_muted);
        urgent.report(CallUpdate::Muted(true));
        assert!(!silent(&urgent.take(toggle())));
    }

    #[test]
    fn a_mute_before_the_call_starts_is_told_once() {
        for starts_muted in [false, true] {
            let (urgent, mut updates) = urgent();
            urgent.start(starts_muted);
            let _waiting = urgent.take(CallCommand::Mute(MuteCommand::Mute));
            urgent.show_expected_mute();
            assert!(matches!(updates.try_recv(), Ok(CallUpdate::Muted(true))));
            assert!(updates.try_recv().is_err());
        }
    }

    #[test]
    fn the_app_hears_once_of_every_mute() {
        let (urgent, mut updates) = urgent();
        urgent.report(CallUpdate::State(CallState::Connected {
            since: Instant::now(),
        }));
        let _ = updates.try_recv();
        let mut heard = || {
            std::iter::from_fn(|| updates.try_recv().ok())
                .map(|update| match update {
                    CallUpdate::Muted(muted) => muted,
                    other => panic!("not a mute: {other:?}"),
                })
                .collect::<Vec<_>>()
        };
        let mute = || CallCommand::Mute(MuteCommand::Mute);
        let (first, second) = (urgent.take(mute()), urgent.take(mute()));
        for waiting in [first, second] {
            waiting.hold.as_ref().unwrap().begin();
            urgent.report(CallUpdate::Muted(true));
            drop(waiting);
        }
        assert_eq!(heard(), [true, true]);

        // The organizer mutes before the call loop gets to the mute of the user.
        let waiting = urgent.take(mute());
        urgent.report(CallUpdate::Muted(true));
        waiting.hold.as_ref().unwrap().begin();
        urgent.report(CallUpdate::Muted(true));
        drop(waiting);
        assert_eq!(heard(), [true, true]);

        let unmute = urgent.take(CallCommand::Mute(MuteCommand::Unmute));
        urgent.report(CallUpdate::Muted(false));
        drop(unmute);
        assert_eq!(heard(), [false]);

        // A mute by the organizer waits for nothing.
        urgent.report(CallUpdate::Muted(true));
        assert_eq!(heard(), [true]);
    }

    #[test]
    fn an_unmute_that_comes_with_the_join_shows_before_the_call_loop_runs_it() {
        let (urgent, mut updates) = urgent();
        urgent.start(true);
        urgent.show_expected_mute();
        assert!(matches!(updates.try_recv(), Ok(CallUpdate::Muted(true))));
        let _join = urgent.take(CallCommand::Mute(MuteCommand::Unmute));
        assert!(matches!(updates.try_recv(), Ok(CallUpdate::Muted(false))));
        let click = urgent.take(CallCommand::Mute(MuteCommand::Toggle));
        assert_eq!(click.command, CallCommand::Mute(MuteCommand::Mute));
    }

    #[test]
    fn a_hold_silences_at_once_and_a_resume_waits_for_the_call_loop() {
        let (urgent, mut updates) = urgent();
        assert!(silent(&urgent.take(CallCommand::Hold(true))));
        assert!(silent(&urgent.take(CallCommand::HoldForSwitch)));
        assert!(urgent.take(CallCommand::Hold(false)).hold.is_none());
        assert!(updates.try_recv().is_err());
    }

    #[test]
    fn a_camera_that_starts_while_camera_off_waits_is_stopped() {
        let (urgent, mut updates) = urgent();
        let off = urgent.take(CallCommand::SetCamera(false));
        while updates.try_recv().is_ok() {}
        urgent.report(CallUpdate::Camera(true));
        assert!(updates.try_recv().is_err(), "the app keeps showing off");
        let early = frames();
        urgent.camera_started(early.clone());
        assert!(stopped(&early));
        drop(off);
        let later = frames();
        urgent.camera_started(later.clone());
        assert!(!stopped(&later));
    }
}
