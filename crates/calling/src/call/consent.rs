//! The microphone while Teams asks the user to accept a recording.
use super::setup::DriveState;
use super::*;
use crate::organizer::modality_allowed;
use crate::roster::{MeetingRole, Member};

const TIMELINE_LABEL: &str = "recording consent";

/// Keeps the microphone off until the user accepts, and remembers whether it comes back then.
#[derive(Debug, Default, PartialEq)]
pub(super) enum ConsentGate {
    #[default]
    Clear,
    Asked {
        mic_wanted: bool,
    },
    /// Accepted. `settle` turns the microphone on unless something came in between.
    Restoring,
}

impl ConsentGate {
    pub(super) fn is_pending(&self) -> bool {
        matches!(self, ConsentGate::Asked { .. })
    }

    /// Teams can ask again before the last notice gave the microphone back.
    fn require(&mut self, muted: bool) {
        let mic_wanted = match self {
            ConsentGate::Clear => !muted,
            ConsentGate::Asked { mic_wanted } => *mic_wanted,
            ConsentGate::Restoring => true,
        };
        *self = ConsentGate::Asked { mic_wanted };
    }

    /// The last mute or unmute counts: one during the notice takes effect once it is accepted.
    pub(super) fn choose(&mut self, wanted: bool) {
        match self {
            ConsentGate::Asked { mic_wanted } => *mic_wanted = wanted,
            _ => *self = ConsentGate::Clear,
        }
    }

    /// The call may have missed a mute, so only the user turns the microphone on again.
    pub(super) fn forget_microphone(&mut self) {
        self.choose(false);
    }

    /// Returns whether the microphone comes back on.
    fn accept(&mut self) -> bool {
        let restores = *self == ConsentGate::Asked { mic_wanted: true };
        *self = if restores {
            ConsentGate::Restoring
        } else {
            ConsentGate::Clear
        };
        restores
    }

    /// The accepted notice goes away at Teams too, which must not cancel the microphone.
    fn withdraw(&mut self) {
        if self.is_pending() {
            *self = ConsentGate::Clear;
        }
    }
}

/// Shows the recording notice and turns the microphone and camera off.
pub(super) fn ask(s: &mut DriveState, live: &Live, control: &CallControl, timeline: &Timeline) {
    let detail = if s.muted {
        "required, microphone already muted"
    } else {
        "required, microphone muted until accepted"
    };
    timeline.record(TIMELINE_LABEL, detail);
    s.consent.require(s.muted);
    control.send(CallUpdate::ConsentRequired(true));
    // A camera queued to start once media connects would only be refused later.
    s.start_camera_pending = false;
    withhold_media(
        &mut s.muted,
        live.audio.as_ref().expect("audio set in prepare"),
        s.software_audio.as_ref(),
        &s.remote,
        &mut s.local_video,
        control,
    );
}

/// Closes the notice the user accepted.
pub(super) fn accept(s: &mut DriveState, control: &CallControl, timeline: &Timeline) {
    let detail = if s.consent.accept() {
        "accepted, microphone comes back"
    } else {
        "accepted, microphone stays muted"
    };
    timeline.record(TIMELINE_LABEL, detail);
    control.send(CallUpdate::ConsentRequired(false));
}

/// Teams no longer asks. The user did not accept, so the microphone does not open by itself.
pub(super) fn withdraw(s: &mut DriveState, control: &CallControl, timeline: &Timeline) {
    if s.consent.is_pending() {
        timeline.record(TIMELINE_LABEL, "no longer required, microphone stays muted");
    }
    s.consent.withdraw();
    control.send(CallUpdate::ConsentRequired(false));
}

/// Turns the microphone back on after the accepted notice, once everything that arrived
/// meanwhile is handled.
pub(super) fn settle(
    s: &mut DriveState,
    live: &Live,
    control: &mut CallControl,
    timeline: &Timeline,
    reconnecting: bool,
) {
    let something_waits = !s.callbacks.is_empty() || control.has_waiting();
    if s.consent != ConsentGate::Restoring || something_waits {
        return;
    }
    s.consent = ConsentGate::Clear;
    if reconnecting
        || s.audio_disabled
        || on_hold(s)
        || organizer_mute_stands(s)
        || own_mic_restricted(s)
    {
        timeline.record(TIMELINE_LABEL, "microphone stays muted after all");
        return;
    }
    timeline.record(TIMELINE_LABEL, "microphone unmuted");
    s.muted = apply_mute(
        MuteCommand::Unmute,
        s.muted,
        live.audio.as_ref().expect("audio set in prepare"),
        s.software_audio.as_ref(),
        &s.remote,
        control,
    );
}

fn on_hold(s: &DriveState) -> bool {
    s.local_hold || s.switch_held || s.hold_asked()
}

fn own_member(s: &DriveState) -> Option<&Member> {
    s.roster
        .members()
        .iter()
        .find(|member| member.mri == s.own_mri)
}

fn organizer_mute_stands(s: &DriveState) -> bool {
    !s.server_mute_cleared && own_member(s).is_some_and(|member| member.server_muted)
}

/// The organizer turned the microphones of attendees off, or only the own one. An unknown role
/// counts as an attendee.
fn own_mic_restricted(s: &DriveState) -> bool {
    let (role, limits) = own_member(s)
        .map(|member| (member.role, member.limits.clone()))
        .unwrap_or_default();
    let speaks_by_role = matches!(role, Some(MeetingRole::Organizer | MeetingRole::Presenter));
    !speaks_by_role && !modality_allowed(Modality::Mic, s.capability, &limits)
}

#[cfg(test)]
mod tests {
    use super::ConsentGate;

    fn asked(muted: bool) -> ConsentGate {
        let mut gate = ConsentGate::default();
        gate.require(muted);
        gate
    }

    fn accepted(mut gate: ConsentGate) -> ConsentGate {
        gate.accept();
        gate
    }

    #[test]
    fn the_microphone_comes_back_as_it_was() {
        assert_eq!(accepted(asked(false)), ConsentGate::Restoring);
        assert_eq!(accepted(asked(true)), ConsentGate::Clear);
        assert_eq!(accepted(ConsentGate::Clear), ConsentGate::Clear);
    }

    #[test]
    fn the_last_choice_during_the_notice_counts() {
        for muted in [true, false] {
            let mut gate = asked(muted);
            gate.choose(true);
            assert!(gate.is_pending(), "unmute waits for the answer");
            gate.choose(false);
            assert_eq!(accepted(gate), ConsentGate::Clear);

            let mut gate = asked(muted);
            gate.choose(false);
            gate.choose(true);
            assert_eq!(accepted(gate), ConsentGate::Restoring);
        }
    }

    #[test]
    fn a_choice_or_a_reconnect_after_accepting_ends_the_restore() {
        let mut gate = accepted(asked(false));
        gate.choose(true);
        assert_eq!(gate, ConsentGate::Clear, "the unmute itself opens it");
        let mut gate = accepted(asked(false));
        gate.forget_microphone();
        assert_eq!(gate, ConsentGate::Clear);
    }

    #[test]
    fn a_repeated_notice_keeps_the_choice() {
        let mut gate = asked(false);
        gate.require(true);
        assert_eq!(accepted(gate), ConsentGate::Restoring);
        let mut gate = accepted(asked(false));
        gate.require(true);
        assert_eq!(accepted(gate), ConsentGate::Restoring);
    }

    #[test]
    fn teams_closing_the_accepted_notice_does_not_end_the_restore() {
        let mut gate = accepted(asked(false));
        gate.withdraw();
        assert_eq!(gate, ConsentGate::Restoring);
        let mut gate = asked(false);
        gate.withdraw();
        assert_eq!(gate, ConsentGate::Clear);
    }
}
