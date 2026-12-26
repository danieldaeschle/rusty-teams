use super::*;

#[derive(Default)]
pub(super) struct Recording {
    pub(super) samples: Vec<i16>,
    pub(super) current_second: Vec<i16>,
    pub(super) per_second: Vec<(f32, f32)>,
}

pub(super) fn withhold_media(
    muted: &mut bool,
    audio: &AudioSetup,
    software_audio: Option<&SoftwareAudio>,
    remote: &RemoteCall,
    local_video: &mut LocalVideo,
    control: &CallControl,
) {
    *muted = apply_mute(
        MuteCommand::Mute,
        *muted,
        audio,
        software_audio,
        remote,
        control,
    );
    if local_video.camera_on() || local_video.camera_previewing() {
        local_video.stop_camera();
        control.send(CallUpdate::Camera(false));
    }
}

pub(super) fn record_audio_devices(
    timeline: &Timeline,
    lists: &devices::DeviceLists,
    input: Option<&AppliedDevice>,
    output: Option<&AppliedDevice>,
) {
    let name = |devices: &[AudioDevice], applied: Option<&AppliedDevice>| {
        applied
            .and_then(|applied| devices.iter().find(|device| device.index == applied.index))
            .map_or("none", |device| device.name.as_str())
            .to_owned()
    };
    timeline.record(
        "audio devices",
        format!(
            "input={} output={}",
            name(&lists.inputs, input),
            name(&lists.outputs, output)
        ),
    );
}

#[allow(clippy::too_many_arguments)]
pub(super) fn follow_device_change(
    flow: Flow,
    (previous, current): (&[AudioDevice], &[AudioDevice]),
    choice: &DeviceChoice,
    applied: &mut Option<AppliedDevice>,
    touched_ids: &[String],
    select: impl Fn(u16) -> bool,
    timeline: &Timeline,
    control: &CallControl,
) -> bool {
    let system_default = devices::system_default_id(flow);
    let (index, fell_back, recovery) =
        match devices::reselect(applied.as_ref(), current, choice, system_default.as_deref()) {
            Reselect::Keep => {
                // On Windows, a Bluetooth headset profile switch or brief disconnect+reconnect
                // within the debounce window can leave the same endpoint index while the legacy
                // WASAPI render/capture thread has already died on timeout/invalidation.
                let Some(active) = applied.as_ref() else {
                    return false;
                };
                let active_touched = touched_ids
                    .iter()
                    .any(|id| id.eq_ignore_ascii_case(&active.key));
                if !active_touched {
                    return false;
                }
                let Some(still_present) = current
                    .iter()
                    .find(|device| device.key().eq_ignore_ascii_case(&active.key))
                else {
                    return false;
                };
                (still_present.index, false, true)
            }
            Reselect::Select(index) => (index, false, false),
            Reselect::FallBack(index) => (index, true, false),
        };
    let selected = select(index);
    timeline.record(
        if recovery {
            "device recovery"
        } else {
            "device change"
        },
        format!("{flow:?} {choice:?} -> index {index} fallback={fell_back} applied={selected}"),
    );
    if selected {
        *applied = current
            .iter()
            .find(|device| device.index == index)
            .map(|device| AppliedDevice {
                index,
                key: device.key(),
            });
    } else if flow == Flow::Render {
        // Selection stopped the previous speaker, even if startup failed.
        *applied = None;
    }
    if fell_back && selected {
        let fallback = current.iter().find(|device| device.index == index);
        if let Some(notice) = devices::disconnect_notice(previous, choice, fallback) {
            control.send(CallUpdate::Notice(notice));
        }
    }
    selected
}

/// A saved microphone that is not present is the system default, silently as in Teams. The
/// call report still shows it once per change, without the device name.
pub(super) fn record_missing_input(
    timeline: &Timeline,
    inputs: &[AudioDevice],
    previous: &DeviceChoice,
    choice: &DeviceChoice,
) {
    if devices::missing_input_reported(inputs, previous, choice) {
        timeline.record(
            "input device",
            "saved microphone not present, using the system default",
        );
    }
}

pub(super) fn apply_mute(
    command: MuteCommand,
    currently_muted: bool,
    audio: &AudioSetup,
    software_audio: Option<&SoftwareAudio>,
    remote: &RemoteCall,
    control: &CallControl,
) -> bool {
    let effect = MuteEffect::for_muted(command.target(currently_muted));
    audio.set_track_enabled(effect.track_enabled);
    if let Some(software_audio) = software_audio {
        software_audio.set_microphone_muted(effect.muted);
    }
    control.send(CallUpdate::Muted(effect.muted));
    let remote = remote.clone();
    tokio::spawn(async move {
        let _ = remote
            .signaling
            .update_endpoint_state(
                &remote.conversation,
                &remote.participant,
                effect.endpoint_is_muted,
            )
            .await;
    });
    effect.muted
}

pub(super) fn silence_for_server_mute(
    audio: &AudioSetup,
    software_audio: Option<&SoftwareAudio>,
    control: &CallControl,
) {
    let effect = MuteEffect::for_muted(true);
    audio.set_track_enabled(effect.track_enabled);
    if let Some(software_audio) = software_audio {
        software_audio.set_microphone_muted(true);
    }
    control.send(CallUpdate::Muted(true));
}

pub(super) fn silence_for_hold(
    on_hold: bool,
    muted: bool,
    audio: Option<&AudioSetup>,
    software_audio: Option<&SoftwareAudio>,
) {
    let silent = on_hold || muted;
    if let Some(audio) = audio {
        audio.set_track_enabled(MuteEffect::for_muted(silent).track_enabled);
    }
    if let Some(software_audio) = software_audio {
        software_audio.set_microphone_muted(silent);
    }
}

/// Computer sound goes out in the same track as the microphone, but the mute covers only the
/// microphone samples. A hold switches the whole track off.
pub(super) fn hold_computer_sound(held: bool, software: Option<&SoftwareAudio>) {
    if let Some(software) = software {
        software.track.set_enabled(!held);
    }
}

pub(super) fn meeting_audio<'a>(
    held: bool,
    muted: bool,
    no_audio: bool,
    audio: Option<&AudioSetup>,
    software: Option<&SoftwareAudio>,
    receivers: impl Iterator<Item = &'a RtcAudioTrack>,
) {
    let silent = held || no_audio;
    silence_for_hold(silent, muted, audio, software);
    hold_computer_sound(silent, software);
    for track in receivers {
        track.set_enabled(!silent);
    }
}

pub(super) fn swap_audio_track(peer: &PeerConnection, track: &RtcAudioTrack) -> Result<()> {
    let sender = peer
        .senders()
        .into_iter()
        .find(|sender| matches!(sender.track(), Some(MediaStreamTrack::Audio(_))))
        .ok_or_else(|| Error::Webrtc("no audio sender".into()))?;
    sender
        .set_track(Some(MediaStreamTrack::Audio(track.clone())))
        .map_err(|error| Error::Webrtc(error.to_string()))
}

pub(super) fn outgoing_track<'a>(
    software_audio: Option<&'a SoftwareAudio>,
    device_track: &'a RtcAudioTrack,
) -> &'a RtcAudioTrack {
    pick_track(software_audio.map(|audio| &audio.track), device_track)
}

pub(super) fn pick_track<'a, T>(software: Option<&'a T>, device: &'a T) -> &'a T {
    software.unwrap_or(device)
}

pub(super) fn software_wanted(
    mic_settings: MicSettings,
    share_sound_wanted: bool,
    local_video: &LocalVideo,
    audio: Option<&AudioSetup>,
) -> Option<SoftwareAudioPlan> {
    let sharing_sound = share_sound_wanted && local_video.share_live();
    SoftwareAudioPlan::wanted(
        mic_settings,
        sharing_sound,
        audio.is_some_and(AudioSetup::uses_devices),
    )
    .or_else(|| {
        audio
            .is_some_and(AudioSetup::device_track_failed)
            .then(|| SoftwareAudioPlan::microphone(mic_settings))
    })
}

/// Hold has already disabled both tracks. Replace the stopped bridge without
/// enabling shared ADM recording; `settle_microphone` opens it after Resume.
pub(super) fn park_share_audio(
    software_audio: &mut Option<SoftwareAudio>,
    peer: &PeerConnection,
    device_track: &RtcAudioTrack,
    control: &CallControl,
    timeline: &Timeline,
) {
    if software_audio
        .take_if(|audio| audio.plan.computer_sound)
        .is_some()
    {
        control.send(CallUpdate::ShareSound(false));
        if let Err(error) = swap_audio_track(peer, device_track) {
            timeline.record("microphone track not swapped", error.to_string());
        }
    }
}

pub(super) fn restore_device_track(
    factory: &PeerConnectionFactory,
    input: &DeviceChoice,
    peer: &PeerConnection,
    device_track: &RtcAudioTrack,
    timeline: &Timeline,
) {
    use libwebrtc::peer_connection_factory::native::PeerConnectionFactoryExt;
    if !factory.adm_recording_enabled() {
        factory.set_adm_recording_enabled(true);
        if !devices::select_input(factory, input) {
            // `settle_microphone` sees the flag, tries again and tells the user.
            factory.stop_recording();
            factory.set_adm_recording_enabled(false);
        }
    }
    if let Err(error) = swap_audio_track(peer, device_track) {
        timeline.record("microphone track not restored", error.to_string());
    }
}

#[allow(clippy::too_many_arguments)]
pub(super) fn sync_software_audio(
    factory: &PeerConnectionFactory,
    options: &CallOptions,
    input: &DeviceChoice,
    muted: bool,
    on_hold: bool,
    remote_audio: Option<RtcAudioTrack>,
    peer: &PeerConnection,
    device_track: &RtcAudioTrack,
    wanted: Option<SoftwareAudioPlan>,
    restart: bool,
    software_audio: &mut Option<SoftwareAudio>,
    control: &CallControl,
    timeline: &Timeline,
) {
    let running = software_audio.as_ref().map(|audio| audio.plan);
    if running == wanted && !restart {
        return;
    }
    if running.is_some() {
        timeline.record("software audio", "stopping");
    }
    // A start or restart during a hold, for example for another microphone, stays silent.
    let held = on_hold
        || software_audio
            .as_ref()
            .is_some_and(|audio| !audio.track.enabled());
    *software_audio = None;
    let was_sharing_sound = running.is_some_and(|plan| plan.computer_sound);
    let Some(plan) = wanted else {
        restore_device_track(factory, input, peer, device_track, timeline);
        control.send(CallUpdate::ShareSound(false));
        return;
    };
    // Before the mix can send a frame, so a hang-up meanwhile ends it too.
    let running = Arc::new(AtomicBool::new(true));
    control.urgent().sound_started(running.clone());
    let started = SoftwareAudio::start(
        factory,
        options.audio,
        options.tone_hz,
        input,
        plan,
        muted || on_hold,
        remote_audio,
        running,
    )
    .and_then(|audio| {
        hold_computer_sound(held, Some(&audio));
        swap_audio_track(peer, &audio.track).map(|()| audio)
    });
    match started {
        Ok(audio) => {
            timeline.record(
                "software audio",
                format!("{:?}, computer sound {:?}", plan.processing, audio.loopback),
            );
            if let Some(source) = &audio.microphone_source {
                timeline.record("mic capture", source.clone());
            }
            if audio.microphone_source.is_some() {
                use libwebrtc::peer_connection_factory::native::PeerConnectionFactoryExt;
                factory.set_adm_recording_enabled(false);
            }
            if let Some(warning) = &audio.warning {
                timeline.record("computer sound warning", warning.clone());
            }
            control.send(CallUpdate::ShareSound(plan.computer_sound));
            if let Some(notice) = audio.microphone_notice {
                control.send(CallUpdate::Notice(notice.into()));
            }
            *software_audio = Some(audio);
        }
        Err(error) => {
            timeline.record("software audio failed", error.to_string());
            restore_device_track(factory, input, peer, device_track, timeline);
            if was_sharing_sound || plan.computer_sound {
                control.send(CallUpdate::ShareSound(false));
            }
            let notice = if plan.computer_sound {
                crate::notices::COMPUTER_SOUND_FAILED_NOTICE
            } else {
                crate::notices::MIC_PROCESSING_FAILED_NOTICE
            };
            control.send(CallUpdate::Notice(notice.into()));
        }
    }
}

pub(super) async fn record_track(
    track: RtcAudioTrack,
    recording: Arc<Mutex<Recording>>,
    tone_hz: f32,
) {
    let mut stream = NativeAudioStream::new(track, SAMPLE_RATE as i32, 1);
    let mut started: Option<(std::time::Instant, usize)> = None;
    while let Some(frame) = stream.next().await {
        let arrived = std::time::Instant::now();
        let mut recording = recording.lock().await;
        let (start, start_length) = *started.get_or_insert((arrived, recording.samples.len()));
        let written = recording.samples.len() - start_length;
        let missing = missing_samples(arrived.saturating_duration_since(start), written);
        let new_length = recording.samples.len() + missing;
        recording.samples.resize(new_length, 0);
        recording.samples.extend_from_slice(&frame.data);
        recording.current_second.extend_from_slice(&frame.data);
        if recording.current_second.len() >= SAMPLE_RATE as usize {
            let second: Vec<i16> = std::mem::take(&mut recording.current_second);
            let summary = (rms(&second), tone_ratio(&second, tone_hz));
            recording.per_second.push(summary);
        }
    }
}

/// Above the ten frames `NativeAudioStream` queues, so a late recorder task never counts audio
/// that is still waiting in the queue as missing.
const RECORDING_GAP_TOLERANCE: Duration = Duration::from_millis(200);

/// The remote track delivers nothing while no packets arrive (DTX). Against the wall clock since
/// the first frame, the WAV gets that time as silence and keeps the call's timeline.
fn missing_samples(since_start: Duration, written: usize) -> usize {
    let expected = (since_start.as_secs_f64() * f64::from(SAMPLE_RATE)) as usize;
    let tolerance = (RECORDING_GAP_TOLERANCE.as_secs_f64() * f64::from(SAMPLE_RATE)) as usize;
    if expected > written + tolerance {
        expected - written
    } else {
        0
    }
}

#[cfg(test)]
mod recording_tests {
    use super::*;

    #[tokio::test]
    async fn parking_shared_sound_drops_the_bridge_and_leaves_the_sender_silent_until_resume() {
        use libwebrtc::audio_source::native::NativeAudioSource;
        use libwebrtc::peer_connection_factory::native::PeerConnectionFactoryExt;

        let factory = devices::shared_factory();
        let peer = factory
            .create_peer_connection(RtcConfiguration::default())
            .unwrap();
        let source = NativeAudioSource::new(AudioSourceOptions::default(), SAMPLE_RATE, 1, 100);
        let mic = factory.create_audio_track("parked-mic", source);
        mic.set_enabled(false);
        let plan = SoftwareAudioPlan::wanted(MicSettings::default(), true, true).unwrap();
        let mut bridge = Some(
            SoftwareAudio::start(
                &factory,
                AudioMode::Silence,
                0.,
                &DeviceChoice::SystemDefault,
                plan,
                true,
                None,
                Arc::new(AtomicBool::new(true)),
            )
            .unwrap(),
        );
        let shared = bridge.as_ref().unwrap().track.clone();
        shared.set_enabled(false);
        let sender = peer
            .add_track(MediaStreamTrack::Audio(shared.clone()), &["microphone"])
            .unwrap();
        let (mut handle, control) = crate::control::call_channel();
        park_share_audio(&mut bridge, &peer, &mic, &control, &Timeline::new(false));
        assert!(bridge.is_none());
        assert_eq!(
            handle.updates.try_recv().unwrap(),
            CallUpdate::ShareSound(false)
        );
        let Some(MediaStreamTrack::Audio(outgoing)) = sender.track() else {
            panic!("missing audio sender");
        };
        assert!(!outgoing.enabled());
        mic.set_enabled(true);
        assert!(outgoing.enabled());
        assert!(!shared.enabled());
        peer.close();
    }

    #[test]
    fn a_failed_speaker_restart_is_not_cached_or_announced_as_a_fallback() {
        let (mut handle, control) = crate::control::call_channel();
        let old = AudioDevice {
            index: 0,
            guid: "old".into(),
            name: "Old".into(),
        };
        let speaker = AudioDevice {
            index: 0,
            guid: "speaker".into(),
            name: "Speaker".into(),
        };
        let mut applied = Some(AppliedDevice {
            index: old.index,
            key: old.key(),
        });
        let switch = |applied: &mut Option<AppliedDevice>, started| {
            follow_device_change(
                Flow::Render,
                (std::slice::from_ref(&old), std::slice::from_ref(&speaker)),
                &DeviceChoice::Device(old.key()),
                applied,
                &[],
                |_| started,
                &Timeline::new(false),
                &control,
            )
        };
        assert!(!switch(&mut applied, false));
        assert!(applied.is_none());
        assert!(handle.updates.try_recv().is_err());
        assert!(switch(&mut applied, true));
        assert_eq!(applied.unwrap().key, speaker.key());
        assert!(matches!(
            handle.updates.try_recv(),
            Ok(CallUpdate::Notice(_))
        ));
    }

    #[tokio::test]
    async fn meeting_hold_isolates_both_directions_and_restores_only_allowed_audio() {
        let factory = devices::shared_factory();
        let device = DeviceChoice::SystemDefault;
        let track = || {
            AudioSetup::start(
                &factory,
                AudioMode::Silence,
                0.,
                &device,
                &device,
                Default::default(),
            )
        };
        let (mic, speaker, replacement, other) = (track(), track(), track(), track());
        let apply = |held, muted, no_audio| {
            meeting_audio(
                held,
                muted,
                no_audio,
                Some(&mic),
                None,
                [&speaker.track, &replacement.track].into_iter(),
            );
        };
        apply(true, false, false);
        assert!(!mic.track.enabled());
        assert!(!speaker.track.enabled() && !replacement.track.enabled());
        assert!(other.track.enabled());
        apply(false, true, false);
        assert!(!mic.track.enabled());
        assert!(speaker.track.enabled() && replacement.track.enabled());
        apply(false, false, true);
        assert!(!mic.track.enabled() && !speaker.track.enabled());
        apply(false, false, false);
        assert!(mic.track.enabled() && speaker.track.enabled());
        for audio in [mic, speaker, replacement, other] {
            audio.stop().await;
        }
    }

    #[test]
    fn a_late_queue_adds_nothing_and_a_gap_becomes_silence() {
        assert_eq!(missing_samples(Duration::from_millis(150), 0), 0);
        assert_eq!(missing_samples(Duration::from_secs(1), 48_000 - 9_000), 0);
        assert_eq!(missing_samples(Duration::from_secs(3), 48_000), 96_000);
    }

    #[tokio::test]
    async fn swap_audio_track_skips_trackless_video_sender_from_video_first_offer() {
        use libwebrtc::audio_source::native::NativeAudioSource;
        use libwebrtc::peer_connection_factory::native::PeerConnectionFactoryExt;

        let offer = include_str!("../../tests/fixtures/teams_p2p_offer.sdp").replace("\r\n", "\n");
        let (header, rest) = offer.split_once("\nm=audio ").expect("audio m-line");
        let (audio_body, video_body) = rest.split_once("\nm=video ").expect("video m-line");
        let header = header.replace(
            "a=group:BUNDLE audio_0 video_1",
            "a=group:BUNDLE video_1 audio_0",
        );
        let video_first_offer = format!("{header}\nm=video {video_body}\nm=audio {audio_body}");

        let factory = devices::shared_factory();
        let peer = factory
            .create_peer_connection(RtcConfiguration::default())
            .expect("peer");
        let mic_source = NativeAudioSource::new(AudioSourceOptions::default(), SAMPLE_RATE, 1, 100);
        let mic = factory.create_audio_track("initial-mic", mic_source);
        let alt_source = NativeAudioSource::new(AudioSourceOptions::default(), SAMPLE_RATE, 1, 100);
        let replacement = factory.create_audio_track("replacement-mic", alt_source);
        let replacement_id = replacement.id();

        super::super::peer_sdp::answer_offer_with(
            &peer,
            Some(&mic),
            &video_first_offer,
            None,
            super::super::peer_sdp::AnswerVideo::Receive,
            None,
            None,
            false,
            None,
            false,
            false,
            false,
        )
        .await
        .expect("answer_offer_with should succeed");

        let video_transceiver = peer
            .transceivers()
            .into_iter()
            .find(|t| t.mid().as_deref() == Some("video_1"))
            .expect("video transceiver");
        let audio_transceiver = peer
            .transceivers()
            .into_iter()
            .find(|t| t.mid().as_deref() == Some("audio_0"))
            .expect("audio transceiver");
        assert!(video_transceiver.sender().track().is_none());

        swap_audio_track(&peer, &replacement).expect("swap_audio_track should skip video sender");

        assert!(video_transceiver.sender().track().is_none());
        let Some(MediaStreamTrack::Audio(outgoing)) = audio_transceiver.sender().track() else {
            panic!("audio sender should hold replacement track");
        };
        assert_eq!(outgoing.id(), replacement_id);
        peer.close();
    }

    #[tokio::test]
    async fn swap_audio_track_skips_detached_video_sender_after_clear_line() {
        use crate::VideoHub;
        use libwebrtc::audio_source::native::NativeAudioSource;
        use libwebrtc::peer_connection_factory::native::PeerConnectionFactoryExt;

        let factory = devices::shared_factory();
        let peer = factory
            .create_peer_connection(RtcConfiguration::default())
            .expect("peer");
        let video_transceiver = peer
            .add_transceiver_for_media(
                MediaType::Video,
                RtpTransceiverInit {
                    direction: RtpTransceiverDirection::SendRecv,
                    stream_ids: vec!["camera".into()],
                    send_encodings: Vec::new(),
                },
            )
            .expect("video transceiver");
        let (updates, _) = tokio::sync::mpsc::unbounded_channel();
        let local_video = LocalVideo::new(
            &factory,
            VideoMode::Pattern,
            VideoHub::new(updates.clone()),
            updates,
        );
        video_transceiver
            .sender()
            .set_track(Some(MediaStreamTrack::Video(local_video.camera_track())))
            .expect("attach camera track");

        let mic_source = NativeAudioSource::new(AudioSourceOptions::default(), SAMPLE_RATE, 1, 100);
        let mic = factory.create_audio_track("initial-mic", mic_source);
        let audio_sender = peer
            .add_track(MediaStreamTrack::Audio(mic), &["microphone"])
            .expect("audio sender");
        let alt_source = NativeAudioSource::new(AudioSourceOptions::default(), SAMPLE_RATE, 1, 100);
        let replacement = factory.create_audio_track("replacement-mic", alt_source);
        let replacement_id = replacement.id();

        LocalVideo::clear_line(&video_transceiver);
        assert!(video_transceiver.sender().track().is_none());

        swap_audio_track(&peer, &replacement).expect("swap_audio_track should skip video sender");

        assert!(video_transceiver.sender().track().is_none());
        let Some(MediaStreamTrack::Audio(outgoing)) = audio_sender.track() else {
            panic!("audio sender should hold replacement track");
        };
        assert_eq!(outgoing.id(), replacement_id);
        peer.close();
    }
}
