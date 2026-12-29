use std::sync::Weak;

use super::setup::DriveState;
use super::*;
use crate::control::MicStatus;
use crate::mic_warm::WarmMicrophone;
use crate::notices::{MIC_START_FAILED_NOTICE, MIC_STARTING_NOTICE};

enum Phase {
    /// Records, or there is nothing to start (no microphone, synthetic audio, audio off).
    Settled,
    Opening(WarmMicrophone),
    /// Only held: dropping it lets the device go.
    Opened(#[allow(dead_code)] WarmMicrophone),
    /// No device is open. It is opened when the user wants to be heard.
    Released,
    Failed,
}

#[derive(Debug, PartialEq, Eq)]
enum Step {
    Wait,
    GoLive,
    Release,
    Reopen,
    /// Our own capture already records the microphone.
    TakenOver,
}

/// How long an unmuted user of a connected call waits before a notice says so. The dimmed
/// microphone button says it at once.
const STARTING_NOTICE_AFTER: Duration = Duration::from_secs(1);

/// A driver can hang in the open. Its thread closes the device itself if it ever gets it.
const OPEN_LIMIT: Duration = Duration::from_secs(10);

/// A busy device can become free while the user stays unmuted.
const RETRY_EVERY: Duration = Duration::from_secs(5);
const RETRIES: u8 = 5;

/// A headset that comes and goes starts a new round of retries each time, and opening a Bluetooth
/// microphone can itself make it do so. After this many opens nobody asked for, the user has to
/// unmute again or pick a device. A device change after a quiet minute also counts as new.
const OPENS_BY_ITSELF: u8 = 10;
const QUIET_AFTER: Duration = Duration::from_secs(60);

const RECHECK_EVERY: Duration = Duration::from_secs(1);

/// The microphone's way into a call that does not wait for it. The audio track is negotiated
/// from the start and stays silent; WebRTC's recording is switched on when the device is open.
pub(super) struct MicStart {
    phase: Phase,
    since: Instant,
    reported: MicStatus,
    told_starting: bool,
    seen: Option<(bool, Option<bool>)>,
    checked: Instant,
    retried: bool,
    failed_at: Instant,
    retries_left: u8,
    opens_by_itself: u8,
    last_by_itself: Instant,
    /// This open is an automatic retry: the user still sees the failure until it records.
    quiet: bool,
    /// The thread of the open that failed. While a hung one lives, a retry would only add another.
    last_open: Weak<()>,
    warm_up: Duration,
}

impl MicStart {
    pub(super) fn settled() -> Self {
        Self::new(Phase::Settled)
    }

    pub(super) fn released() -> Self {
        Self::new(Phase::Released)
    }

    pub(super) fn opening(warm: WarmMicrophone) -> Self {
        Self::new(Phase::Opening(warm))
    }

    fn new(phase: Phase) -> Self {
        MicStart {
            phase,
            since: Instant::now(),
            reported: MicStatus::Ready,
            told_starting: false,
            seen: None,
            checked: Instant::now(),
            retried: false,
            failed_at: Instant::now(),
            retries_left: RETRIES,
            opens_by_itself: 0,
            last_by_itself: Instant::now(),
            quiet: false,
            last_open: Weak::new(),
            warm_up: Duration::ZERO,
        }
    }

    /// WebRTC does not record yet, and nothing else may open the device on its worker thread.
    pub(super) fn pending(&self) -> bool {
        !matches!(self.phase, Phase::Settled)
    }

    /// The same device came back. Tried once per failure: a failed open can itself touch the
    /// device and would go on forever.
    pub(super) fn retry_failed(&mut self, choice: &DeviceChoice) {
        if matches!(self.phase, Phase::Failed)
            && !self.retried
            && self.last_open.strong_count() == 0
            && self.may_open_by_itself()
        {
            self.open_quietly(choice, self.retries_left);
            self.retried = true;
        }
    }

    /// Whether to look at WebRTC's recording, which a held call and a consult call share: at
    /// once when the user wants to be heard again or our own capture came or went, and now and
    /// then because the other call can switch it off at any time.
    fn recheck(&mut self, silent: bool, own_capture: Option<bool>) -> bool {
        let seen = Some((silent, own_capture));
        let changed = std::mem::replace(&mut self.seen, seen) != seen;
        let due = !silent && (changed || self.checked.elapsed() >= RECHECK_EVERY);
        if due {
            self.checked = Instant::now();
        }
        due
    }

    /// A device switch of a running microphone did not start the new one.
    fn note_switch(&mut self, started: bool) {
        if !started && matches!(self.phase, Phase::Settled) {
            self.fail(RETRIES);
        }
    }

    /// Counts an open the user did not ask for. After too many the microphone counts as failed.
    fn may_open_by_itself(&mut self) -> bool {
        if self.last_by_itself.elapsed() >= QUIET_AFTER {
            self.opens_by_itself = 0;
        }
        self.last_by_itself = Instant::now();
        if self.opens_by_itself >= OPENS_BY_ITSELF {
            self.fail(0);
            return false;
        }
        self.opens_by_itself += 1;
        true
    }

    fn fail(&mut self, retries_left: u8) {
        self.phase = Phase::Failed;
        self.failed_at = Instant::now();
        self.retries_left = retries_left;
    }

    fn retry_due(&self, silent: bool, own_capture: Option<bool>, connected: bool) -> bool {
        matches!(self.phase, Phase::Failed)
            && !silent
            && own_capture.is_none()
            && connected
            && self.retries_left > 0
            && self.last_open.strong_count() == 0
            && self.failed_at.elapsed() >= RETRY_EVERY
    }

    fn retry(&mut self, choice: &DeviceChoice) {
        if self.may_open_by_itself() {
            self.open_quietly(choice, self.retries_left.saturating_sub(1));
        }
    }

    fn open_quietly(&mut self, choice: &DeviceChoice, retries_left: u8) {
        self.open(choice);
        self.retries_left = retries_left;
        self.quiet = true;
    }

    /// The user picked another device.
    pub(super) fn reopen(&mut self, choice: &DeviceChoice) {
        self.opens_by_itself = 0;
        if self.not_live_yet() {
            self.open(choice);
        }
    }

    /// The device changed while the old one still opened or after it failed.
    pub(super) fn reopen_changed(&mut self, choice: &DeviceChoice) {
        if self.not_live_yet() && self.may_open_by_itself() {
            self.open(choice);
        }
    }

    fn not_live_yet(&self) -> bool {
        matches!(
            self.phase,
            Phase::Opening(_) | Phase::Opened(_) | Phase::Failed
        )
    }

    fn open(&mut self, choice: &DeviceChoice) {
        self.phase = Phase::Opening(WarmMicrophone::start(choice));
        self.since = Instant::now();
        self.retries_left = RETRIES;
        self.quiet = false;
    }

    /// Nothing to start any more: the user switched the call's audio off.
    pub(super) fn cancel(&mut self) {
        self.phase = Phase::Settled;
    }

    /// Resolves once when the endpoint answered or took too long; never while nothing opens.
    pub(super) async fn opened(&mut self) -> Result<Duration> {
        let limit = self.since + OPEN_LIMIT;
        match &mut self.phase {
            Phase::Opening(warm) => tokio::time::timeout_at(limit, warm.opened())
                .await
                .unwrap_or_else(|_| Err(Error::Audio("the device does not answer".into()))),
            _ => std::future::pending().await,
        }
    }

    pub(super) fn note_opened(&mut self, opened: &Result<Duration>, timeline: &Timeline) {
        timeline.record(
            "microphone device",
            match opened {
                Ok(took) => format!("warm-up took {} ms", took.as_millis()),
                Err(error) => {
                    let waited = self.since.elapsed().as_millis();
                    format!("failed, waited {waited} ms: {error}")
                }
            },
        );
        // WebRTC would fail the same way, but on its worker thread and in the way of the voice.
        match (std::mem::replace(&mut self.phase, Phase::Settled), opened) {
            (Phase::Opening(warm), Ok(took)) => {
                self.phase = Phase::Opened(warm);
                self.warm_up = *took;
            }
            (Phase::Opening(warm), Err(error)) => {
                self.last_open = warm.running();
                self.fail(match error {
                    Error::MicrophoneDenied => 0,
                    _ => self.retries_left,
                });
            }
            (other, _) => self.phase = other,
        }
    }

    /// `own_capture` says whether our own capture runs, and then whether it has a microphone.
    fn step(&self, silent: bool, own_capture: Option<bool>) -> Step {
        match (&self.phase, own_capture) {
            // Muting ends the automatic retries.
            (Phase::Opening(_) | Phase::Opened(_), _) if silent && self.quiet => Step::Release,
            (Phase::Settled, _) | (_, Some(false)) => Step::Wait,
            (_, Some(true)) => Step::TakenOver,
            (Phase::Opened(_), None) if !silent => Step::GoLive,
            // So the next unmute tries again.
            (Phase::Failed, None) if silent => Step::Release,
            (Phase::Released, None) if !silent => Step::Reopen,
            _ => Step::Wait,
        }
    }

    fn status(&self) -> MicStatus {
        match self.phase {
            Phase::Settled => MicStatus::Ready,
            Phase::Failed => MicStatus::Failed,
            Phase::Opening(_) | Phase::Opened(_) if self.quiet => MicStatus::Failed,
            Phase::Opening(_) | Phase::Opened(_) | Phase::Released => MicStatus::Starting,
        }
    }

    fn report(
        &mut self,
        silent: bool,
        own_capture: Option<bool>,
        connected: bool,
        control: &CallControl,
    ) {
        // Sharing sound without a microphone has its own notice.
        let shares_without_microphone = own_capture == Some(false);
        let status = if shares_without_microphone {
            MicStatus::FailedWhileSharing
        } else {
            self.status()
        };
        if status != self.reported {
            self.reported = status;
            control.send(CallUpdate::Microphone(status));
            if status == MicStatus::Failed && !silent {
                control.send(CallUpdate::Notice(MIC_START_FAILED_NOTICE.into()));
            }
        }
        if status == MicStatus::Starting
            && connected
            && !silent
            && !self.told_starting
            && self.since.elapsed() >= STARTING_NOTICE_AFTER
        {
            self.told_starting = true;
            control.send(CallUpdate::Notice(MIC_STARTING_NOTICE.into()));
        }
    }
}

/// Call it with the result of every switch of WebRTC's microphone during the call.
pub(super) fn note_input_switch(s: &mut DriveState, started: bool) {
    use libwebrtc::peer_connection_factory::native::PeerConnectionFactoryExt;
    if !started {
        // Initialised but not started would look like recording later.
        s.factory.stop_recording();
        s.factory.set_adm_recording_enabled(false);
    }
    s.mic.note_switch(started);
}

/// Runs before every wait of the call loop, so a mute, an unmute, a hold or the opened device
/// takes effect whichever came first.
pub(super) fn settle_microphone(
    s: &mut DriveState,
    options: &CallOptions,
    live: &Live,
    control: &mut CallControl,
    state: &CallState,
    timeline: &Timeline,
) {
    use libwebrtc::peer_connection_factory::native::PeerConnectionFactoryExt;
    let silent = silence_sent_audio(s, live, control);
    let own_capture = own_capture_state(s);
    if own_capture.is_some()
        && live.audio.as_ref().is_some_and(AudioSetup::uses_devices)
        && s.factory.platform_adm_ref_count() <= 1
        && s.factory.adm_recording_enabled()
    {
        // A consult call that ended left it on, or our own capture found no microphone. It would
        // be sent next to our own capture, whose mute does not reach it. While another call holds
        // the devices it stays on, because that call may need it.
        s.factory.set_adm_recording_enabled(false);
    }
    if s.mic.recheck(silent, own_capture)
        && !s.mic.pending()
        && !s.audio_disabled
        && live.audio.as_ref().is_some_and(AudioSetup::uses_devices)
    {
        // Another call switched it off, or it did not start after our own capture ended.
        if own_capture.is_none() && !s.factory.adm_recording_enabled() {
            if s.mic.may_open_by_itself() {
                s.mic.phase = Phase::Released;
                timeline.record("microphone lost", "opening it again");
            } else {
                timeline.record("microphone lost", "opened too often, waiting for the user");
            }
        }
    }
    if matches!(s.mic.phase, Phase::Released | Phase::Failed)
        && own_capture.is_none()
        && s.factory.adm_recording_enabled()
        && s.factory.recording_is_initialized()
    {
        // Another call, or the end of shared computer sound, started the recording.
        s.mic.phase = Phase::Settled;
        timeline.record("microphone ready", "already recording");
    }
    let connected = matches!(state, CallState::Connected { .. });
    if s.mic.retry_due(silent, own_capture, connected) {
        s.mic.retry(&s.input);
    }
    match s.mic.step(silent, own_capture) {
        Step::Wait => {}
        Step::Release => {
            s.mic.phase = Phase::Released;
            s.mic.opens_by_itself = 0;
        }
        Step::Reopen => {
            s.mic.retried = false;
            s.mic.open(&s.input);
        }
        Step::TakenOver => {
            s.mic.phase = Phase::Settled;
            timeline.record("microphone ready", "recorded by our own capture");
        }
        // Our own capture starts over when the remote voice arrives, so it waits for it.
        Step::GoLive if !connected && s.remote_audio.is_none() && music_wanted(s, live) => {}
        Step::GoLive => {
            let music = music_wanted(s, live);
            let started = Instant::now();
            // The open can take a while. A mute from that time is applied before anybody hears.
            silence_for_hold(
                true,
                s.muted,
                live.audio.as_ref(),
                s.software_audio.as_ref(),
            );
            let records = go_live(s, options, live, control, timeline);
            silence_sent_audio(s, live, control);
            let took = started.elapsed().as_millis();
            let opener = match (music, s.software_audio.is_some()) {
                (false, _) => "go-live on WebRTC's thread",
                (true, true) => "our own capture",
                (true, false) => "our own capture and the fallback to WebRTC",
            };
            // Replacing the phase lets the held endpoint go, after WebRTC has its own stream.
            if records {
                s.mic.phase = Phase::Settled;
                s.mic.retried = false;
                s.applied_input = devices::applied_device(
                    &s.device_lists.inputs,
                    &devices::present_or_default(&s.device_lists.inputs, &s.input),
                    devices::system_default_id(Flow::Capture).as_deref(),
                );
                timeline.record(
                    "microphone ready",
                    format!(
                        "recording, warm-up {} ms, then {opener} {took} ms",
                        s.mic.warm_up.as_millis()
                    ),
                );
            } else {
                s.factory.stop_recording();
                s.factory.set_adm_recording_enabled(false);
                // This open blocks WebRTC's worker thread and so the remote voice: no retry.
                s.mic.fail(0);
                timeline.record(
                    "microphone failed",
                    format!(
                        "not recording, warm-up {} ms, then {opener} {took} ms",
                        s.mic.warm_up.as_millis()
                    ),
                );
            }
        }
    }
    let own_capture = own_capture_state(s);
    s.mic.report(silent, own_capture, connected, control);
}

/// Brings the sent audio in line with mute and hold, and says whether it is silent. Commands that
/// still wait and a hold the other side has not answered yet count too.
pub(super) fn silence_sent_audio(s: &DriveState, live: &Live, control: &mut CallControl) -> bool {
    let remote_silent = s.remote_audio_inactive || (!s.is_meeting && s.remote_hold);
    let silent = s.muted
        || s.local_hold
        || remote_silent
        || s.switch_held
        || s.hold_asked()
        || control.silence_waits(s.muted);
    silence_for_hold(
        silent,
        s.muted,
        live.audio.as_ref(),
        s.software_audio.as_ref(),
    );
    if s.is_meeting {
        hold_computer_sound(
            s.local_hold || s.audio_disabled || s.remote_audio_inactive,
            s.software_audio.as_ref(),
        );
    } else {
        hold_computer_sound(
            s.direct_hold(control) || remote_silent,
            s.software_audio.as_ref(),
        );
    }
    silent
}

/// Whether our own capture runs, and then whether it has a microphone.
fn own_capture_state(s: &DriveState) -> Option<bool> {
    s.software_audio
        .as_ref()
        .map(|audio| audio.microphone_source.is_some())
}

fn music_wanted(s: &DriveState, live: &Live) -> bool {
    software_wanted(
        s.mic_settings,
        s.share_sound_wanted,
        &s.local_video,
        live.audio.as_ref(),
    )
    .is_some()
}

fn go_live(
    s: &mut DriveState,
    options: &CallOptions,
    live: &Live,
    control: &mut CallControl,
    timeline: &Timeline,
) -> bool {
    use libwebrtc::peer_connection_factory::native::PeerConnectionFactoryExt;
    let software = software_wanted(
        s.mic_settings,
        s.share_sound_wanted,
        &s.local_video,
        live.audio.as_ref(),
    );
    if software.is_none() {
        s.factory.set_adm_recording_enabled(true);
        let records =
            devices::select_input(&s.factory, &s.input) && s.factory.recording_is_initialized();
        if records || !cfg!(windows) {
            return records;
        }
        return record_without_webrtc(s, options, live, control, timeline);
    }
    // Music mode. When our capture fails, this falls back to the device track by itself.
    let on_hold = s.direct_hold(control);
    sync_software_audio(
        &s.factory,
        options,
        &s.input,
        true,
        on_hold,
        s.remote_audio.clone(),
        &s.current.peer,
        &s.track,
        software,
        false,
        &mut s.software_audio,
        control,
        timeline,
    );
    match &s.software_audio {
        Some(audio) => audio.microphone_source.is_some(),
        None => s.factory.adm_recording_enabled() && s.factory.recording_is_initialized(),
    }
}

/// A call that began without a microphone gets one as soon as it is plugged in. It stays muted
/// until the user unmutes: nobody expects to be heard at that moment.
pub(super) async fn take_up_new_microphone(
    s: &mut DriveState,
    live: &mut Live,
    control: &CallControl,
    timeline: &Timeline,
) {
    let on_hold = s.local_hold || s.switch_held || s.hold_asked();
    // The shared computer sound has the sender's track; this comes back once it has ended.
    if s.audio_disabled || on_hold || s.software_audio.is_some() || s.device_lists.inputs.is_empty()
    {
        return;
    }
    let Some(audio) =
        (live.audio.as_ref()).and_then(|audio| audio.with_new_microphone(s.mic_settings))
    else {
        return;
    };
    s.muted = apply_mute(MuteCommand::Mute, s.muted, &audio, None, &s.remote, control);
    if let Err(error) = swap_audio_track(&s.current.peer, &audio.track) {
        timeline.record("new microphone not used", error.to_string());
        audio.stop().await;
        return;
    }
    s.track = audio.track.clone();
    if let Some(silent) = live.audio.replace(audio) {
        silent.stop().await;
    }
    s.applied_input = devices::applied_device(
        &s.device_lists.inputs,
        &devices::present_or_default(&s.device_lists.inputs, &s.input),
        devices::system_default_id(Flow::Capture).as_deref(),
    );
    s.mic = MicStart::released();
    timeline.record("new microphone", "taken up, muted");
    control.send(CallUpdate::ListenOnly(false));
}

/// Some Windows drivers refuse the format WebRTC asks for (#558). Our own capture lets Windows
/// convert, so it can still work, with our own echo cancellation.
fn record_without_webrtc(
    s: &mut DriveState,
    options: &CallOptions,
    live: &Live,
    control: &mut CallControl,
    timeline: &Timeline,
) -> bool {
    use libwebrtc::peer_connection_factory::native::PeerConnectionFactoryExt;
    let Some(audio) = live.audio.as_ref().filter(|audio| audio.uses_devices()) else {
        return false;
    };
    s.factory.stop_recording();
    s.factory.set_adm_recording_enabled(false);
    timeline.record(
        "microphone fallback",
        "WebRTC cannot record, our own capture tries",
    );
    // Before it can send a frame, so a hang-up meanwhile ends it too.
    let running = Arc::new(AtomicBool::new(true));
    control.urgent().sound_started(running.clone());
    let started = SoftwareAudio::start(
        &s.factory,
        options.audio,
        options.tone_hz,
        &s.input,
        SoftwareAudioPlan::microphone(s.mic_settings),
        true,
        s.remote_audio.clone(),
        running,
    )
    .and_then(|software| {
        let remote_silent = s.remote_audio_inactive || (!s.is_meeting && s.remote_hold);
        let held = if s.is_meeting {
            s.local_hold || s.audio_disabled || s.remote_audio_inactive
        } else {
            s.direct_hold(control) || remote_silent
        };
        hold_computer_sound(held, Some(&software));
        swap_audio_track(&s.current.peer, &software.track).map(|()| software)
    });
    match started {
        Ok(software) => {
            if let Some(source) = &software.microphone_source {
                timeline.record("mic capture", source.clone());
            }
            audio.set_device_track_failed();
            s.software_audio = Some(software);
            true
        }
        Err(error) => {
            timeline.record("microphone fallback failed", error.to_string());
            false
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::control::call_channel;

    fn opened() -> MicStart {
        let mut mic = MicStart::opening(WarmMicrophone::start(&DeviceChoice::SystemDefault));
        mic.note_opened(&Ok(Duration::ZERO), &Timeline::new(false));
        mic
    }

    fn opening() -> MicStart {
        MicStart::opening(WarmMicrophone::start(&DeviceChoice::SystemDefault))
    }

    #[test]
    fn the_microphone_goes_live_only_when_open_and_not_muted() {
        assert_eq!(opening().step(false, None), Step::Wait);
        assert_eq!(opening().step(true, None), Step::Wait);
        assert_eq!(opened().step(false, None), Step::GoLive);
    }

    #[test]
    fn a_call_that_starts_muted_opens_nothing_until_the_first_unmute() {
        let mut mic = MicStart::released();
        assert_eq!(mic.step(true, None), Step::Wait);
        mic.reopen(&DeviceChoice::SystemDefault);
        assert!(
            matches!(mic.phase, Phase::Released),
            "picking a device while muted opens nothing"
        );
        assert_eq!(mic.step(false, None), Step::Reopen);
        mic.open(&DeviceChoice::SystemDefault);
        assert_eq!(mic.step(false, None), Step::Wait);
    }

    #[test]
    fn a_short_unmute_does_not_lose_the_opened_device() {
        assert_eq!(opened().step(true, None), Step::Wait);
        assert_eq!(opened().step(false, None), Step::GoLive);
    }

    #[test]
    fn a_failed_microphone_is_tried_again_on_the_next_unmute() {
        let mut mic = opening();
        mic.note_opened(
            &Err(Error::Audio("access denied".into())),
            &Timeline::new(false),
        );
        assert_eq!(mic.step(false, None), Step::Wait);
        assert_eq!(mic.step(true, None), Step::Release);
        mic.phase = Phase::Released;
        assert_eq!(mic.step(false, None), Step::Reopen);
    }

    #[test]
    fn shared_recording_is_checked_when_the_call_is_heard_again() {
        let mut mic = MicStart::settled();
        assert!(mic.recheck(false, None));
        assert!(!mic.recheck(false, None), "nothing changed");
        assert!(!mic.recheck(true, None), "held for a consult call");
        assert!(mic.recheck(false, None), "resumed");
        assert!(mic.recheck(false, Some(true)));
        assert!(mic.recheck(false, None), "our own capture ended");
        mic.checked -= RECHECK_EVERY;
        assert!(mic.recheck(false, None), "another call can switch it off");
        mic.checked -= RECHECK_EVERY;
        assert!(!mic.recheck(true, None));
    }

    #[test]
    fn a_device_that_keeps_failing_is_not_opened_forever() {
        let fail = |mic: &mut MicStart| {
            mic.note_opened(&Err(Error::Audio("busy".into())), &Timeline::new(false));
            // The open has ended, whether or not its thread is gone yet.
            mic.last_open = Weak::new();
        };
        let mut mic = opening();
        fail(&mut mic);
        let still_open = std::sync::Arc::new(());
        mic.last_open = std::sync::Arc::downgrade(&still_open);
        mic.retry_failed(&DeviceChoice::SystemDefault);
        assert!(
            matches!(mic.phase, Phase::Failed),
            "not while the last open still runs"
        );
        drop(still_open);
        mic.retry_failed(&DeviceChoice::SystemDefault);
        assert!(matches!(mic.phase, Phase::Opening(_)));
        assert_eq!(mic.status(), MicStatus::Failed, "no second notice");
        fail(&mut mic);
        mic.retry_failed(&DeviceChoice::SystemDefault);
        assert!(matches!(mic.phase, Phase::Failed));
    }

    fn failed(error: Error) -> MicStart {
        let mut mic = opening();
        mic.note_opened(&Err(error), &Timeline::new(false));
        ready_to_retry(&mut mic);
        mic
    }

    fn ready_to_retry(mic: &mut MicStart) {
        mic.failed_at -= RETRY_EVERY;
        mic.last_open = Weak::new();
    }

    #[test]
    fn a_busy_microphone_is_retried_quietly_and_not_forever() {
        let mut mic = failed(Error::Audio("busy".into()));
        for _ in 0..RETRIES {
            assert!(mic.retry_due(false, None, true));
            mic.retry(&DeviceChoice::SystemDefault);
            assert_eq!(mic.status(), MicStatus::Failed, "no second notice");
            mic.note_opened(&Err(Error::Audio("busy".into())), &Timeline::new(false));
            assert!(!mic.retry_due(false, None, true), "not at once");
            ready_to_retry(&mut mic);
        }
        assert!(!mic.retry_due(false, None, true));
    }

    #[test]
    fn a_headset_that_comes_and_goes_is_not_opened_forever() {
        let mut mic = failed(Error::Audio("gone".into()));
        let mut opens = 0;
        for _ in 0..50 {
            mic.reopen_changed(&DeviceChoice::SystemDefault);
            if !matches!(mic.phase, Phase::Opening(_)) {
                break;
            }
            opens += 1;
            mic.note_opened(&Err(Error::Audio("gone".into())), &Timeline::new(false));
            ready_to_retry(&mut mic);
        }
        assert_eq!(opens, OPENS_BY_ITSELF);
        assert!(!mic.retry_due(false, None, true));
        assert_eq!(mic.status(), MicStatus::Failed);
        mic.last_by_itself -= QUIET_AFTER;
        mic.reopen_changed(&DeviceChoice::SystemDefault);
        assert!(matches!(mic.phase, Phase::Opening(_)), "quiet for a while");
        mic.opens_by_itself = OPENS_BY_ITSELF;
        mic.reopen(&DeviceChoice::SystemDefault);
        assert!(matches!(mic.phase, Phase::Opening(_)), "the user picked it");
    }

    #[test]
    fn nothing_is_retried_while_muted_not_connected_or_denied() {
        let mic = failed(Error::Audio("busy".into()));
        assert!(!mic.retry_due(true, None, true));
        assert!(!mic.retry_due(false, None, false));
        assert!(!failed(Error::MicrophoneDenied).retry_due(false, None, true));
    }

    #[test]
    fn muting_ends_a_running_retry() {
        let mut mic = failed(Error::Audio("busy".into()));
        mic.retry(&DeviceChoice::SystemDefault);
        assert_eq!(mic.step(true, None), Step::Release);
        mic.note_opened(&Ok(Duration::ZERO), &Timeline::new(false));
        assert_eq!(mic.step(true, None), Step::Release);
        assert_eq!(mic.step(false, None), Step::GoLive);
    }

    #[tokio::test]
    async fn a_hung_open_fails_and_its_late_device_closes_itself() {
        struct Device(std::sync::mpsc::Sender<()>);
        impl Drop for Device {
            fn drop(&mut self) {
                let _ = self.0.send(());
            }
        }
        let (closed, is_closed) = std::sync::mpsc::channel();
        let (answer, hung) = std::sync::mpsc::channel::<()>();
        let (started, has_started) = std::sync::mpsc::channel();
        let mut mic = MicStart::opening(WarmMicrophone::start_with(move || {
            let device = Device(closed);
            started.send(()).unwrap();
            let _ = hung.recv();
            Ok(device)
        }));
        has_started.recv_timeout(Duration::from_secs(5)).unwrap();
        mic.since -= OPEN_LIMIT;
        let opened = mic.opened().await;
        assert!(opened.is_err());
        mic.note_opened(&opened, &Timeline::new(false));
        assert_eq!(mic.status(), MicStatus::Failed);
        mic.failed_at -= RETRY_EVERY;
        assert!(
            !mic.retry_due(false, None, true),
            "not while the hung open still runs"
        );
        answer.send(()).unwrap();
        assert!(is_closed.recv_timeout(Duration::from_secs(5)).is_ok());
        assert_eq!(mic.step(false, None), Step::Wait);
    }

    #[test]
    fn a_failed_device_switch_is_not_shown_as_ready() {
        let mut mic = MicStart::settled();
        mic.note_switch(true);
        assert_eq!(mic.status(), MicStatus::Ready);
        mic.note_switch(false);
        assert_eq!(mic.status(), MicStatus::Failed);
    }

    #[test]
    fn our_own_capture_replaces_the_pending_start_only_with_a_microphone() {
        assert_eq!(opening().step(false, Some(true)), Step::TakenOver);
        assert_eq!(opened().step(true, Some(true)), Step::TakenOver);
        assert_eq!(opened().step(false, Some(false)), Step::Wait);
        assert_eq!(MicStart::settled().step(false, Some(true)), Step::Wait);
    }

    #[test]
    fn audio_switched_off_while_opening_never_goes_live() {
        let mut mic = opening();
        mic.cancel();
        mic.note_opened(&Ok(Duration::ZERO), &Timeline::new(false));
        assert_eq!(mic.step(false, None), Step::Wait);
        assert!(!mic.pending());
    }

    #[test]
    fn a_device_change_while_opening_waits_for_the_new_device() {
        let mut mic = opened();
        mic.reopen(&DeviceChoice::SystemDefault);
        assert_eq!(mic.step(false, None), Step::Wait);
        let mut live = MicStart::settled();
        live.reopen(&DeviceChoice::SystemDefault);
        assert!(!live.pending(), "a running microphone is not reopened here");
    }

    #[tokio::test]
    async fn nothing_resolves_while_no_device_opens() {
        let mut mic = MicStart::settled();
        assert!(
            timeout(Duration::from_millis(20), mic.opened())
                .await
                .is_err()
        );
    }

    #[test]
    fn the_user_is_told_until_the_microphone_records() {
        let (mut handle, control) = call_channel();
        let mut sent = || {
            let mut updates = Vec::new();
            while let Ok(update) = handle.updates.try_recv() {
                updates.push(update);
            }
            updates
        };
        let starting = CallUpdate::Microphone(MicStatus::Starting);
        let mut mic = opening();
        mic.report(false, None, false, &control);
        assert_eq!(sent(), [starting]);
        mic.report(true, None, true, &control);
        mic.report(false, None, true, &control);
        assert_eq!(
            sent(),
            [],
            "neither a muted user nor a short start gets a notice"
        );
        mic.since -= STARTING_NOTICE_AFTER;
        mic.report(true, None, true, &control);
        assert_eq!(sent(), []);
        mic.report(false, None, true, &control);
        mic.report(false, None, true, &control);
        assert_eq!(sent(), [CallUpdate::Notice(MIC_STARTING_NOTICE.into())]);
        mic.phase = Phase::Failed;
        mic.report(false, None, true, &control);
        assert_eq!(
            sent(),
            [
                CallUpdate::Microphone(MicStatus::Failed),
                CallUpdate::Notice(MIC_START_FAILED_NOTICE.into())
            ]
        );
        mic.phase = Phase::Settled;
        mic.report(false, None, true, &control);
        assert_eq!(sent(), [CallUpdate::Microphone(MicStatus::Ready)]);
        mic.report(false, Some(false), true, &control);
        assert_eq!(
            sent(),
            [CallUpdate::Microphone(MicStatus::FailedWhileSharing)]
        );
    }
}
