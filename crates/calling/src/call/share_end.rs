//! The one way a screen share ends, whoever ended it. Detecting the end differs between a
//! meeting and a direct call; what has to be cleaned up does not.

use super::setup::DriveState;
use super::*;

/// Why a live share ended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum ShareEnd {
    /// Somebody else presents now.
    Takeover(ShareStolenReason),
    /// The user stopped it.
    Stop,
    /// The call went on hold.
    Held,
    /// The other side or the server did not take the share; the text tells the user.
    Refusal(String),
}

/// Cleans up after a share whose capture has stopped. The caller tells the other side.
pub(super) fn end_share(
    s: &mut DriveState,
    options: &CallOptions,
    live: &Live,
    control: &mut CallControl,
    timeline: &Timeline,
    end: ShareEnd,
) {
    if let ShareEnd::Takeover(reason) = &end {
        timeline.record("screen share", reason.summary());
    }
    // A queued pick must not take the presentation back by itself. After a refusal it is the
    // user's next attempt.
    if !matches!(end, ShareEnd::Refusal(_)) {
        s.share_pending = None;
        s.portal_pending = None;
        control.forget_deferred_share();
    }
    settle_ended_share(s, options, live, control, timeline);
    clear_share(control);
    if let ShareEnd::Refusal(notice) = end {
        control.send(CallUpdate::Notice(notice));
    }
}

/// The part of [`end_share`] for a share that an undone change already took off the screen.
pub(super) fn settle_ended_share(
    s: &mut DriveState,
    options: &CallOptions,
    live: &Live,
    control: &mut CallControl,
    timeline: &Timeline,
) {
    s.share_takeover.on_local_share_stopped();
    s.share_carry = ShareCarry::Idle;
    sync_share_software_audio(s, options, live, control, timeline);
}

/// Starts or stops the computer sound of the share and leaves the microphone as the user, a hold
/// or a listen-only call has it.
pub(super) fn sync_share_software_audio(
    s: &mut DriveState,
    options: &CallOptions,
    live: &Live,
    control: &mut CallControl,
    timeline: &Timeline,
) {
    if s.audio_disabled {
        if s.software_audio.take().is_some() {
            control.send(CallUpdate::ShareSound(false));
            if let Err(error) = swap_audio_track(&s.current.peer, &s.track) {
                timeline.record("microphone track not swapped", error.to_string());
            }
        }
        return;
    }
    let wanted = share_software_wanted_for(
        s.audio_disabled,
        s.mic_settings,
        s.share_sound_wanted && s.local_video.share_live(),
        live.audio.as_ref().is_some_and(AudioSetup::uses_devices),
    );
    // `settle_microphone` opens the microphone, after Resume or once the device is ready.
    // Opening it here as well would record during a hold or block on the device.
    if (s.local_hold || s.mic.pending()) && !wanted.is_some_and(|plan| plan.computer_sound) {
        park_share_audio(
            &mut s.software_audio,
            &s.current.peer,
            &s.track,
            control,
            timeline,
        );
        return;
    }
    let muted = share_software_muted(
        s.muted,
        s.local_hold,
        s.hold_asked(),
        control.silence_waits(s.muted),
    );
    if muted {
        // Before the device track goes back on the line, so nobody hears a moment of it.
        silence_for_hold(
            true,
            s.muted,
            live.audio.as_ref(),
            s.software_audio.as_ref(),
        );
    }
    sync_software_audio(
        &s.factory,
        options,
        &s.input,
        muted,
        s.remote_audio.clone(),
        &s.current.peer,
        &s.track,
        wanted,
        false,
        &mut s.software_audio,
        control,
        timeline,
    );
    if s.direct_hold(control) {
        // Switched on during the hold.
        hold_computer_sound(true, s.software_audio.as_ref());
    }
}

fn share_software_muted(
    muted: bool,
    local_hold: bool,
    hold_asked: bool,
    silence_waits: bool,
) -> bool {
    muted || local_hold || hold_asked || silence_waits
}

fn share_software_wanted_for(
    audio_disabled: bool,
    mic_settings: MicSettings,
    sharing_sound: bool,
    uses_devices: bool,
) -> Option<SoftwareAudioPlan> {
    (!audio_disabled)
        .then(|| SoftwareAudioPlan::wanted(mic_settings, sharing_sound, uses_devices))
        .flatten()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn share_software_muted_preserves_pending_hold_and_queued_silence() {
        assert!(!share_software_muted(false, false, false, false));
        assert!(share_software_muted(true, false, false, false));
        assert!(share_software_muted(false, true, false, false));
        assert!(share_software_muted(false, false, true, false));
        assert!(share_software_muted(false, false, false, true));

        let (handle, mut control) = crate::control::call_channel();
        assert!(!control.silence_waits(false));
        handle
            .commands
            .send(CallCommand::Mute(MuteCommand::Mute))
            .unwrap();
        assert!(share_software_muted(
            false,
            false,
            false,
            control.silence_waits(false),
        ));
    }

    #[test]
    fn share_software_wanted_stays_none_when_audio_is_disabled() {
        let music_mode = MicSettings {
            music_mode: true,
            ..Default::default()
        };
        assert!(
            share_software_wanted_for(false, music_mode, false, true).is_some(),
            "music mode with devices normally requests software audio"
        );
        assert!(
            share_software_wanted_for(true, music_mode, false, true).is_none(),
            "listen-only calls must never restart music-mode microphone capture"
        );
        assert!(
            share_software_wanted_for(true, music_mode, true, true).is_none(),
            "listen-only calls must keep software audio disabled"
        );
    }
}
