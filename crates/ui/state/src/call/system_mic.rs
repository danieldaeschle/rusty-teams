//! A call follows the mute switch of the system microphone: the keyboard's mic-mute key and
//! the desktop's volume controls flip it. Linux only; the other systems have no watcher here.
//! On Windows the Phone Mute button of the call microphone's USB headset toggles the call's mute.

use std::collections::HashMap;

use calling::MuteCommand;
use gpui_kit::*;

use crate::app_state::AppState;

/// The watcher, running while a call is, and what it last saw.
#[derive(Default)]
pub struct SystemMic {
    #[cfg(target_os = "linux")]
    watch: Option<app_base::linux_mic_mute::MicMuteWatch>,
    /// With the call it was started for: a press must never reach another call.
    #[cfg(windows)]
    headset: Option<(u64, app_desktop::windows_headset::HeadsetWatch)>,
    /// The switch as last read; a call that starts later mutes when it is on.
    system_muted: bool,
    /// Calls muted by this switch, with the number of outstanding Mute acknowledgements.
    /// With the switch off, remaining entries await media resume.
    by_switch: HashMap<u64, usize>,
}

enum Restore {
    OnResume,
    Now,
    Never,
}

impl SystemMic {
    /// Shows the active call's mute state on the headset.
    pub(super) fn show_mute(&self, muted: bool) {
        #[cfg(windows)]
        if let Some((_, headset)) = &self.headset {
            headset.set_muted(muted);
        }
        #[cfg(not(windows))]
        let _ = muted;
    }

    /// The call switched microphones: follow the headset that holds the new one.
    pub(super) fn follow_microphone(&self, choice: &calling::DeviceChoice) {
        #[cfg(windows)]
        if let Some((_, headset)) = &self.headset {
            headset.set_microphone(endpoint(choice));
        }
        #[cfg(not(windows))]
        let _ = choice;
    }

    pub(super) fn saw_mute(&mut self, id: u64, muted: bool) {
        if let Some(pending) = self.by_switch.get_mut(&id) {
            if muted && *pending > 0 {
                *pending -= 1;
            } else {
                // An unmute or an independent mute supersedes the switch, even on hold.
                self.by_switch.remove(&id);
            }
        }
    }

    fn follow(
        &mut self,
        id: u64,
        system_muted: bool,
        flipped: bool,
        call_muted: bool,
        restore: Restore,
    ) -> Option<MuteCommand> {
        self.system_muted = system_muted;
        if system_muted {
            // Sent even when the call looks muted: its own state may be a command behind.
            if !call_muted || self.by_switch.contains_key(&id) {
                *self.by_switch.entry(id).or_default() += 1;
            }
            return Some(MuteCommand::Mute);
        }
        if !flipped {
            // A new default microphone is not a request to unmute any call.
            self.by_switch.clear();
        }
        match restore {
            Restore::OnResume => None,
            Restore::Now => self.restore(id, true),
            Restore::Never => self.restore(id, false),
        }
    }

    fn restore(&mut self, id: u64, can_unmute: bool) -> Option<MuteCommand> {
        (!self.system_muted && self.by_switch.remove(&id).is_some() && can_unmute)
            .then_some(MuteCommand::Unmute)
    }
}

impl AppState {
    /// Starts following the switch with this call. A watcher already running for a held call
    /// stays, and the new call takes the switch as it stands.
    pub(super) fn follow_system_mic(&mut self, cx: &mut Context<Self>) {
        self.system_mic.by_switch.retain(|id, _| {
            self.call
                .iter()
                .chain(&self.held_call)
                .any(|call| call.id == *id)
        });
        self.follow_headset(cx);
        if self.system_mic.system_muted {
            self.apply_system_mic(true, false);
            return;
        }
        // A demo call has no microphone, and a test must not depend on the host's.
        if self.mode.demo || cfg!(test) {
            return;
        }
        #[cfg(target_os = "linux")]
        {
            if self.system_mic.watch.is_some() {
                return;
            }
            let (watch, mut readings) = app_base::linux_mic_mute::watch();
            self.system_mic.watch = Some(watch);
            cx.spawn(async move |this, cx| {
                while let Some(reading) = readings.recv().await {
                    let alive = this.update(cx, |state, _| {
                        if state.system_mic.watch.is_some() {
                            state.apply_system_mic(reading.muted, reading.flipped);
                        }
                    });
                    if alive.is_err() {
                        return;
                    }
                }
            })
            .detach();
        }
        #[cfg(not(target_os = "linux"))]
        let _ = cx;
    }

    /// Starts following the buttons of the call microphone's headset. Each call gets a watch of
    /// its own, so a press that is still on its way cannot unmute the call that comes back.
    pub(super) fn follow_headset(&mut self, cx: &mut Context<Self>) {
        // A demo call has no microphone, and a test must not depend on the host's.
        if self.mode.demo || cfg!(test) {
            return;
        }
        #[cfg(windows)]
        {
            if !self.headset_buttons {
                // Dropping the watch also turns the lights of the headset off.
                self.system_mic.headset = None;
                return;
            }
            let Some((call_id, muted)) = self.call.as_ref().map(|call| (call.id, call.model.muted))
            else {
                return;
            };
            if let Some((_, headset)) = self
                .system_mic
                .headset
                .as_ref()
                .filter(|(watched, _)| *watched == call_id)
            {
                headset.set_microphone(endpoint(&self.call_input));
                headset.set_muted(muted);
                return;
            }
            let (headset, mut events) =
                app_desktop::windows_headset::watch(endpoint(&self.call_input), muted);
            let id = headset.id();
            self.system_mic.headset = Some((call_id, headset));
            cx.spawn(async move |this, cx| {
                while events.recv().await.is_some() {
                    let alive = this.update(cx, |state, cx| {
                        let watched = state.system_mic.headset.as_ref();
                        if watched.is_some_and(|(_, headset)| headset.id() == id)
                            && state.call.as_ref().is_some_and(|call| call.id == call_id)
                        {
                            state
                                .diagnostics
                                .record("calls: headset mute button".to_owned());
                            state.toggle_call_mute(cx);
                        }
                    });
                    if alive.is_err() {
                        return;
                    }
                }
            })
            .detach();
        }
        #[cfg(not(windows))]
        let _ = cx;
    }

    /// Ends the watcher once no call is left.
    pub(super) fn stop_system_mic(&mut self) {
        if self.call.is_none() && self.held_call.is_none() {
            self.system_mic = SystemMic::default();
        }
    }

    pub(super) fn apply_system_mic(&mut self, system_muted: bool, flipped: bool) {
        let Some(call) = self.call.as_ref() else {
            return;
        };
        let restore = if !call.model.can_unmute() {
            Restore::Never
        } else if call.model.hold != calling::HoldState::Active || self.meeting_switch.is_some() {
            Restore::OnResume
        } else {
            Restore::Now
        };
        let command =
            self.system_mic
                .follow(call.id, system_muted, flipped, call.model.muted, restore);
        self.send_system_mic_command(command);
    }

    pub(super) fn restore_system_mic_on_resume(&mut self) {
        let Some(call) = self.call.as_ref().filter(|_| self.meeting_switch.is_none()) else {
            return;
        };
        let command = self.system_mic.restore(call.id, call.model.can_unmute());
        self.send_system_mic_command(command);
    }

    fn send_system_mic_command(&self, command: Option<MuteCommand>) {
        if let Some(command) = command {
            self.diagnostics
                .record(format!("calls: system microphone switch -> {command:?}"));
            self.send_call_command(calling::CallCommand::Mute(command));
        }
    }
}

/// The endpoint id of a chosen microphone, None for the system default.
#[cfg(windows)]
fn endpoint(choice: &calling::DeviceChoice) -> Option<String> {
    match choice {
        calling::DeviceChoice::SystemDefault => None,
        calling::DeviceChoice::Device(id) => Some(id.clone()),
    }
}

#[cfg(test)]
mod tests {
    use calling::MuteCommand;

    use super::{Restore::*, SystemMic};

    #[test]
    fn the_switch_mutes_the_call_and_unmutes_only_what_it_muted() {
        let (mute, unmute) = (Some(MuteCommand::Mute), Some(MuteCommand::Unmute));
        let mut mic = SystemMic::default();

        // The key mutes an open call and opens it again.
        assert_eq!(mic.follow(1, true, true, false, Now), mute);
        assert_eq!(mic.follow(1, false, true, true, Now), unmute);
        assert_eq!(mic.follow(1, false, true, true, Now), None);

        // A call the user muted stays muted when the switch goes on and off.
        assert_eq!(mic.follow(1, true, true, true, Now), mute);
        assert_eq!(mic.follow(1, false, true, true, Now), None);

        // The first reading and another default microphone never unmute.
        assert_eq!(mic.follow(1, true, false, false, Now), mute);
        assert_eq!(mic.follow(1, false, false, true, Now), None);

        // Listen-only and audio-off calls are not unmuted.
        assert_eq!(mic.follow(1, true, true, false, Now), mute);
        assert_eq!(mic.follow(1, false, true, true, Never), None);
    }

    #[test]
    fn a_late_switch_ack_is_not_an_independent_mute() {
        let mut mic = SystemMic::default();
        mic.follow(1, true, true, false, Now);
        assert_eq!(mic.follow(1, false, true, false, OnResume), None);
        mic.saw_mute(1, true);
        assert_eq!(mic.restore(1, true), Some(MuteCommand::Unmute));
        assert_eq!(mic.restore(1, true), None);
    }

    #[test]
    fn an_independent_mute_after_switch_off_cancels_restoration() {
        let mut mic = SystemMic::default();
        mic.follow(1, true, true, false, Now);
        mic.saw_mute(1, true);
        mic.follow(2, false, true, true, Now);
        mic.saw_mute(1, true);
        assert_eq!(mic.restore(1, true), None);
    }

    #[test]
    fn an_independent_mute_while_parked_overrides_the_switch() {
        let mut mic = SystemMic::default();
        mic.follow(1, true, true, false, Now);
        mic.saw_mute(1, true);
        mic.follow(2, true, false, false, Now);
        mic.saw_mute(1, true);
        mic.follow(1, true, false, true, Now);
        mic.saw_mute(1, true);
        assert_eq!(mic.follow(1, false, true, true, Now), None);
        // The independent mute of call 1 does not cancel call 2's restoration.
        assert_eq!(mic.restore(2, true), Some(MuteCommand::Unmute));
    }
}
