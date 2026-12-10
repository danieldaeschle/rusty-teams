//! A call follows the mute switch of the system microphone: the keyboard's mic-mute key and
//! the desktop's volume controls flip it. Linux only; the other systems have no watcher here.

use calling::MuteCommand;
use gpui_kit::*;

use crate::app_state::AppState;

/// The watcher, running while a call is, and what it last saw.
#[derive(Default)]
pub struct SystemMic {
    #[cfg(target_os = "linux")]
    watch: Option<app_base::linux_mic_mute::MicMuteWatch>,
    /// The switch as last read; a call that starts later mutes when it is on.
    #[cfg_attr(not(target_os = "linux"), allow(dead_code))]
    system_muted: bool,
    /// The switch muted the call, so the switch may unmute it. A mute the user chose in the
    /// call stays theirs.
    by_switch: bool,
}

/// What the call does with a reading of the switch. `flipped` is false for the first reading
/// and for another default microphone; those only mute.
pub fn follow(
    system_muted: bool,
    flipped: bool,
    call_muted: bool,
    can_unmute: bool,
    by_switch: &mut bool,
) -> Option<MuteCommand> {
    if system_muted {
        // Sent even when the call looks muted: its own state may be a command behind.
        *by_switch = !call_muted;
        return Some(MuteCommand::Mute);
    }
    let unmute = flipped && can_unmute && std::mem::take(by_switch);
    unmute.then_some(MuteCommand::Unmute)
}

impl AppState {
    /// Starts following the switch with this call. A watcher already running for a held call
    /// stays, and the new call takes the switch as it stands.
    pub(super) fn follow_system_mic(&mut self, cx: &mut Context<Self>) {
        // A demo call has no microphone, and a test must not depend on the host's.
        if self.mode.demo || cfg!(test) {
            return;
        }
        #[cfg(target_os = "linux")]
        {
            if self.system_mic.watch.is_some() {
                if self.system_mic.system_muted {
                    self.apply_system_mic(true, false);
                }
                return;
            }
            let (watch, mut readings) = app_base::linux_mic_mute::watch();
            self.system_mic.watch = Some(watch);
            cx.spawn(async move |this, cx| {
                while let Some(reading) = readings.recv().await {
                    let alive = this.update(cx, |state, _| {
                        state.apply_system_mic(reading.muted, reading.flipped);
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
        if self.call.is_none() {
            self.system_mic = SystemMic::default();
        }
    }

    /// The call was unmuted, by the user or by the switch: the next mute is not the switch's
    /// until the switch mutes again.
    pub(super) fn system_mic_saw_unmute(&mut self) {
        self.system_mic.by_switch = false;
    }

    #[cfg(target_os = "linux")]
    fn apply_system_mic(&mut self, system_muted: bool, flipped: bool) {
        // A reading that was queued when the watcher ended.
        if self.system_mic.watch.is_none() {
            return;
        }
        self.system_mic.system_muted = system_muted;
        let Some(call) = self.call.as_ref() else {
            return;
        };
        let command = follow(
            system_muted,
            flipped,
            call.model.muted,
            call.model.can_unmute(),
            &mut self.system_mic.by_switch,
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

    use super::follow;

    #[test]
    fn the_switch_mutes_the_call_and_unmutes_only_what_it_muted() {
        let (mute, unmute) = (Some(MuteCommand::Mute), Some(MuteCommand::Unmute));
        let mut by_switch = false;

        // The key mutes an open call and opens it again.
        assert_eq!(follow(true, true, false, true, &mut by_switch), mute);
        assert!(by_switch);
        assert_eq!(follow(false, true, true, true, &mut by_switch), unmute);
        assert!(!by_switch);

        // A call the user muted stays muted when the switch goes on and off.
        assert_eq!(follow(true, true, true, true, &mut by_switch), mute);
        assert_eq!(follow(false, true, true, true, &mut by_switch), None);

        // The first reading and another default microphone never unmute.
        by_switch = true;
        assert_eq!(follow(false, false, true, true, &mut by_switch), None);

        // Listen-only and audio-off calls are not unmuted.
        by_switch = true;
        assert_eq!(follow(false, true, true, false, &mut by_switch), None);
    }
}
