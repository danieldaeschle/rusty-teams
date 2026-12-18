//! A call follows the mute switch of the system microphone: the keyboard's mic-mute key and
//! the desktop's volume controls flip it. Linux only; the other systems have no watcher here.

use std::collections::HashMap;

use calling::MuteCommand;
use gpui_kit::*;

use crate::app_state::AppState;

/// The watcher, running while a call is, and what it last saw.
#[derive(Default)]
pub struct SystemMic {
    #[cfg(target_os = "linux")]
    watch: Option<app_base::linux_mic_mute::MicMuteWatch>,
    /// The switch as last read; a call that starts later mutes when it is on.
    system_muted: bool,
    /// Calls muted by this switch, with the number of outstanding Mute acknowledgements.
    /// A parked meeting keeps its entry until the switch goes off.
    by_switch: HashMap<u64, usize>,
}

impl SystemMic {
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
        can_unmute: bool,
    ) -> Option<MuteCommand> {
        self.system_muted = system_muted;
        if system_muted {
            // Sent even when the call looks muted: its own state may be a command behind.
            if !call_muted || self.by_switch.contains_key(&id) {
                *self.by_switch.entry(id).or_default() += 1;
            }
            return Some(MuteCommand::Mute);
        }
        let unmute = flipped && can_unmute && self.by_switch.contains_key(&id);
        self.by_switch.clear();
        unmute.then_some(MuteCommand::Unmute)
    }
}

impl AppState {
    /// Starts following the switch with this call. A watcher already running for a held call
    /// stays, and the new call takes the switch as it stands.
    pub(super) fn follow_system_mic(&mut self, cx: &mut Context<Self>) {
        if self.system_mic.system_muted {
            self.system_mic.by_switch.retain(|id, _| {
                self.call
                    .iter()
                    .chain(&self.held_call)
                    .any(|call| call.id == *id)
            });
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
        let command = self.system_mic.follow(
            call.id,
            system_muted,
            flipped,
            call.model.muted,
            call.model.can_unmute(),
        );
        if let Some(command) = command {
            crate::diagnostics::record(format!("calls: system microphone switch -> {command:?}"));
            self.send_call_command(calling::CallCommand::Mute(command));
        }
    }
}

#[cfg(test)]
mod tests {
    use calling::MuteCommand;

    use super::SystemMic;

    #[test]
    fn the_switch_mutes_the_call_and_unmutes_only_what_it_muted() {
        let (mute, unmute) = (Some(MuteCommand::Mute), Some(MuteCommand::Unmute));
        let mut mic = SystemMic::default();

        // The key mutes an open call and opens it again.
        assert_eq!(mic.follow(1, true, true, false, true), mute);
        assert_eq!(mic.follow(1, false, true, true, true), unmute);
        assert_eq!(mic.follow(1, false, true, true, true), None);

        // A call the user muted stays muted when the switch goes on and off.
        assert_eq!(mic.follow(1, true, true, true, true), mute);
        assert_eq!(mic.follow(1, false, true, true, true), None);

        // The first reading and another default microphone never unmute.
        assert_eq!(mic.follow(1, true, false, false, true), mute);
        assert_eq!(mic.follow(1, false, false, true, true), None);

        // Listen-only and audio-off calls are not unmuted.
        assert_eq!(mic.follow(1, true, true, false, true), mute);
        assert_eq!(mic.follow(1, false, true, true, false), None);
    }

    #[test]
    fn an_independent_mute_while_parked_overrides_the_switch() {
        let mut mic = SystemMic::default();
        mic.follow(1, true, true, false, true);
        mic.saw_mute(1, true);
        mic.follow(2, true, false, false, true);
        mic.saw_mute(1, true);
        mic.follow(1, true, false, true, true);
        mic.saw_mute(1, true);
        assert_eq!(mic.follow(1, false, true, true, true), None);
        // A later switch cycle cannot unmute the parked call either.
        mic.follow(2, true, false, true, true);
        assert_eq!(mic.follow(2, false, true, true, true), None);
    }
}
