use std::sync::Arc;

use tokio::sync::Mutex;

use super::followed_streams::follow_streams;
use super::setup::{DriveState, DriveStep};
use super::*;

// Direct calls may spend five seconds gathering ICE candidates before the signaling POST.
const ICE_RESTART_OFFER_LIMIT: Duration = Duration::from_secs(7);
/// A restart answer that has not come this soon is lost with the old route: offer again.
const ICE_RESTART_ANSWER_LIMIT: Duration = Duration::from_secs(8);
const RESTART_RETRY_AFTER: Duration = Duration::from_secs(5);
const FOLLOW_RETRY_TICKS: u32 = 10;

/// Drains queued GPU compositor lifecycle transitions into the call timeline.
pub(crate) fn record_compositor_events(local_video: &LocalVideo, timeline: &Timeline) {
    for event in local_video.drain_compositor_events() {
        timeline.record("camera compositor", event);
    }
}

#[allow(unused_variables, unreachable_code, clippy::too_many_arguments)]
pub(super) async fn on_stats(
    s: &mut DriveState,
    inner: &Inner,
    options: &CallOptions,
    timeline: &Timeline,
    recording: &Arc<Mutex<Recording>>,
    live: &mut Live,
    control: &mut CallControl,
    state: &mut CallState,
    report: &mut CallReport,
) -> Result<DriveStep> {
    if s.local_video.take_effects_failure() {
        timeline.record("camera effects failed", "segmentation model did not load");
        control.send(CallUpdate::Notice(CAMERA_EFFECTS_FAILED_NOTICE.into()));
    }
    commands::retry_share_continue(s, options, live, control, timeline);
    s.local_video.repeat_frozen_share();
    let stats_started = std::time::Instant::now();
    let speaking =
        active_speakers::speaking_sources(&active_speakers::audio_sources(&s.current.peer));
    if speaking != s.speaking_sources {
        if s.speaking_sources.is_empty() && !s.speaker_sources_seen {
            s.speaker_sources_seen = true;
            timeline.record(
                "active speakers",
                format!("{} source(s) from RTP", speaking.len()),
            );
        }
        s.speaking_sources = speaking;
        let mut speakers = s.roster.mris_for_sources(&s.speaking_sources);
        if speakers.is_empty() && !s.speaking_sources.is_empty() && s.layout == Layout::OneToOne {
            speakers = s
                .roster
                .entries()
                .into_iter()
                .map(|entry| entry.mri)
                .filter(|mri| *mri != s.own_mri)
                .collect();
        }
        if s.video.note_speakers(&speakers) {
            send_receive_change(control, s.video.reselect(&s.roster));
        }
        control.send(CallUpdate::Speakers(speakers));
    }
    let snapshot = collect_stats(&s.current.peer, &s.layout_plan.screen_share_mids).await;
    if stats_started.elapsed() >= SLOW_STEP {
        timeline.record(
            "slow stats",
            format!(
                "WebRTC answered after {} ms",
                stats_started.elapsed().as_millis()
            ),
        );
    }
    s.ticks += 1;
    if s.video.retry_failed(std::time::Instant::now()) {
        send_receive_change(control, s.video.reselect(&s.roster));
    }
    if s.layout == Layout::OneToOne
        && s.negotiator.path() == MediaPath::Direct
        && s.ticks >= s.follow_streams_from_tick
    {
        match follow_streams(&s.current.peer, &snapshot.inbound_video).await {
            Ok(moves) => {
                for (mid, named, arriving) in moves {
                    timeline.record(
                        "video stream",
                        format!(
                            "mid {mid} arrives {} off the announced id",
                            i64::from(arriving) - i64::from(named)
                        ),
                    );
                }
            }
            Err(error) => {
                s.follow_streams_from_tick = s.ticks + FOLLOW_RETRY_TICKS;
                timeline.record("video stream not followed", error.to_string());
            }
        }
    }
    if !s.remote_audio_received && snapshot.inbound_packets > 0 {
        s.remote_audio_received = true;
        timeline.record(
            "first remote audio",
            format!("received, {} packet(s) in", snapshot.inbound_packets),
        );
    }
    if (s.group_request.as_ref())
        .is_some_and(|request| request.is_overdue(std::time::Instant::now()))
    {
        timeline.record("language group failed", "no answer");
        super::signaling_loop::take_language_back(s, control);
    }
    if s.green_room.take_overdue(std::time::Instant::now()) {
        timeline.record("meeting start failed", "no answer");
        control.send(CallUpdate::GreenRoom(s.green_room.clone()));
        control.send(CallUpdate::Notice(START_MEETING_FAILED_NOTICE.into()));
    }
    if let Some(request) = s
        .rename_request
        .take_if(|request| request.is_overdue(std::time::Instant::now()))
        && s.roster.chosen_name(&s.own_mri) != request.name
    {
        timeline.record("rename failed", "no answer");
        control.send(CallUpdate::Notice(RENAME_FAILED_NOTICE.into()));
    }
    if s.caption_deadline
        .is_some_and(|deadline| Instant::now() >= deadline)
    {
        s.caption_deadline = None;
        s.caption_flow.failed();
        timeline.record("captions", "did not start in time");
        control.send(CallUpdate::Captions(CaptionState::Failed(
            "Captions did not start".into(),
        )));
    }
    if let Some(start) = s.capture_notice.due(
        &s.recording_status,
        s.roster.caption_bot(),
        std::time::Instant::now(),
    ) {
        control.send(CallUpdate::CaptureStarted(start));
    }
    if s.recording_deadline
        .is_some_and(|deadline| Instant::now() >= deadline)
    {
        s.recording_deadline = None;
        s.recording_flow.failed();
        timeline.record("recording", "did not start in time");
        control.send(CallUpdate::RecordingPending(false));
        control.send(CallUpdate::Notice(RECORDING_NOT_STARTED_NOTICE.into()));
    }
    if s.layout == Layout::Conference
        && let Some(size) = s.local_video.camera_size()
        && let Some(url) = s.media_links.get("applyChannelParameters").cloned()
        && let Some(body) = s.send_capabilities.body_for_mid(
            s.local_video.camera_mid().as_deref().unwrap_or(CAMERA_MID),
            size,
            s.local_video.video_quality(),
        )
    {
        let signaling = s.signaling.clone();
        let timeline = timeline.clone();
        tokio::spawn(async move {
            match signaling
                .post_json(SEND_CAPABILITIES_LABEL, &url, body)
                .await
            {
                Ok(()) => timeline.record(
                    "send capabilities",
                    format!("{}x{} accepted", size.0, size.1),
                ),
                Err(error) => timeline.record("send capabilities failed", error.to_string()),
            }
        });
    }
    for (source, refreshed) in s.local_video.refresh_send_limits() {
        match refreshed {
            Ok(Some(plans)) => timeline.record(
                "send limits",
                format!("{source:?} {plans:?} after a frame size change"),
            ),
            Ok(None) => {}
            Err(error) => timeline.record("send limits failed", error.to_string()),
        }
    }
    if s.ticks.is_multiple_of(BLUR_TIMING_EVERY_TICKS)
        && let Some(average_ms) = s.local_video.blur_average_ms()
    {
        control.send(CallUpdate::BlurTiming(average_ms));
        if let Some(model) = s
            .local_video
            .blur_model()
            .filter(|model| Some(*model) != s.segmentation_model)
        {
            timeline.record(
                "segmentation model",
                format!("{model}, effects {average_ms:.1} ms per frame"),
            );
            s.segmentation_model = Some(model);
        }
    }
    if crate::host_load::recorded_on_this_platform() && s.ticks.is_multiple_of(HEALTH_EVERY_TICKS) {
        let current = crate::host_load::thread_cpu();
        let deltas = crate::host_load::cpu_deltas(&current, &mut s.host_cpu);
        timeline.record(
            "host load",
            crate::host_load::host_load_line(
                &deltas,
                &s.local_video.effects_label(),
                crate::host_load::thermal_state(),
            ),
        );
    }
    if s.ticks
        .is_multiple_of(TICKS_PER_SECOND * VIDEO_RECEIVE_LOG_SECONDS)
    {
        let router = s.video.router();
        if let Some(line) = s
            .video_receive_log
            .missing(&router.used_mids(), &snapshot.video_decodes)
        {
            timeline.record("video missing", line);
        }
        if let Some(line) = s.video_receive_log.line(
            &snapshot.video_decodes,
            f64::from(VIDEO_RECEIVE_LOG_SECONDS),
            |mid| router.key_for(mid).map(|key| router.width_for(&key)),
        ) {
            timeline.record("video receive", line);
        }
    }
    if s.ticks.is_multiple_of(HEALTH_EVERY_TICKS) {
        control.send(CallUpdate::Sample(StatsSample {
            audio_in_packets: snapshot.inbound_packets,
            audio_out_packets: snapshot.outbound_packets,
            audio_in_level: s
                .in_level
                .level(&snapshot.inbound_energy, snapshot.audio_level),
            audio_out_level: s
                .out_level
                .level(&snapshot.local_energy, snapshot.local_level),
            video: VideoReport {
                frames_received: live.video_counters.received.load(Ordering::Relaxed),
                frames_published: live.video_counters.published.load(Ordering::Relaxed),
                ..snapshot.video.clone()
            },
            share_in_packets: snapshot.share_inbound_packets,
            share_out_packets: snapshot.share_outbound_packets,
            audio: crate::diagnostics::AudioCounters {
                collected_ms: snapshot.collected.then(|| timeline.elapsed_ms()),
                in_voice: crate::voice_meter::text(crate::voice_meter::RECEIVED.read()),
                out_voice: crate::voice_meter::text(crate::voice_meter::SENT.read()),
                ..snapshot.audio.clone()
            },
        }));
    }
    if s.ticks.is_multiple_of(HEALTH_EVERY_TICKS)
        && snapshot.selected_pair.is_some()
        && let Some(sample) = s
            .health_sampler
            .sample(std::time::Instant::now(), snapshot.health)
    {
        let quality = s
            .quality_tracker
            .observe(std::time::Instant::now(), &sample);
        s.voice_bitrate
            .observe(std::time::Instant::now(), &snapshot.health);
        s.voice_bitrate.apply(&s.current.peer, timeline);
        if !s.local_video.camera_on() {
            s.bitrate_governor.reset();
            s.last_bitrate_cap_error = None;
            let _ = s.local_video.cap_camera_bitrate(None);
        } else if snapshot.camera_target_bitrate > 0 {
            let changed = s.bitrate_governor.observe(
                std::time::Instant::now(),
                snapshot.video.remote_round_trip_ms,
                sample.loss_percent,
                snapshot.camera_target_bitrate,
            );
            let cap = s.bitrate_governor.cap_bps();
            if changed || s.local_video.camera_bitrate_cap() != cap {
                record_bitrate_cap_result(
                    s.local_video.cap_camera_bitrate(cap),
                    cap,
                    &mut s.last_bitrate_cap_error,
                    timeline,
                );
            }
        }
        control.send(CallUpdate::Health(CallHealth {
            level: quality.level,
            cpu_limited: quality.cpu_limited,
            sample,
            transport: snapshot.transport.clone(),
            path: s.negotiator.path(),
        }));
    }
    // Advance both 200 ms interval RMS trackers unconditionally so muting does
    // not leave stale energy baselines that would spike on unmute.
    let local_rms = s
        .tick_out_level
        .level(&snapshot.local_energy, snapshot.local_level);
    let remote_rms = s
        .tick_in_level
        .level(&snapshot.inbound_energy, snapshot.audio_level);
    let live_microphone = !s.audio_disabled && !s.local_hold && s.software_audio.is_none();
    if s.speaking_while_muted
        .starts(s.muted && live_microphone, snapshot.local_level)
    {
        control.send(CallUpdate::Notice(SPEAKING_WHILE_MUTED_NOTICE.into()));
    }
    let local_level = if s.muted && s.software_audio.is_none() {
        0.0
    } else {
        local_rms as f32
    };
    control.send(CallUpdate::Levels {
        local: local_level,
        remote: remote_rms as f32,
    });
    if snapshot.selected_pair.is_some() {
        report.selected_pair = snapshot.selected_pair.clone();
        report.tls_version = snapshot.tls_version.clone();
        report.dtls_cipher = snapshot.dtls_cipher.clone();
        report.srtp_cipher = snapshot.srtp_cipher.clone();
    }
    report.inbound_packets = snapshot.inbound_packets;
    report.inbound_bytes = snapshot.inbound_bytes;
    report.outbound_packets = snapshot.outbound_packets;
    report.video = VideoReport {
        frames_received: live.video_counters.received.load(Ordering::Relaxed),
        frames_published: live.video_counters.published.load(Ordering::Relaxed),
        ..snapshot.video.clone()
    };
    if s.ticks.is_multiple_of(TICKS_PER_SECOND) {
        s.second += 1;
        let (decoded_rms, ratio) = {
            let recording = recording.lock().await;
            recording.per_second.last().copied().unwrap_or_default()
        };
        if snapshot.inbound_packets > s.previous_packets {
            report.seconds_with_inbound_audio += 1;
        }
        s.previous_packets = snapshot.inbound_packets;
        report.seconds.push(AudioSecond {
            second: s.second,
            packets: snapshot.inbound_packets,
            bytes: snapshot.inbound_bytes,
            audio_level: snapshot.audio_level,
            decoded_rms,
            tone_ratio: ratio,
        });
        control.send(CallUpdate::Stats {
            inbound_packets: snapshot.inbound_packets,
            outbound_packets: snapshot.outbound_packets,
        });
        record_compositor_events(&s.local_video, timeline);
        timeline.record(
                        "stats",
                        format!(
                            "in packets={} bytes={} level={:.3} rms={decoded_rms:.3} tone={ratio:.2} out packets={} mic={:.3} erle={:.1} dtls={} video in packets={} decoded={} {}x{} out packets={} encoded={} {}x{} mixer reports {} (rtt {:.0} ms) out bytes={} sources={:?} video senders={:?}{}{}{}",
                            snapshot.inbound_packets, snapshot.inbound_bytes, snapshot.audio_level, snapshot.outbound_packets, snapshot.local_level, snapshot.echo_return_loss_enhancement, snapshot.dtls_state,
                            snapshot.video.inbound_packets, snapshot.video.inbound_frames_decoded, snapshot.video.inbound_width, snapshot.video.inbound_height,
                            snapshot.video.outbound_packets, snapshot.video.outbound_frames_encoded, snapshot.video.outbound_width, snapshot.video.outbound_height,
                            snapshot.video.remote_reports, snapshot.video.remote_round_trip_ms, snapshot.outbound_bytes, snapshot.source_levels, snapshot.video_senders,
                            snapshot.share_receive.as_ref().filter(|_| snapshot.share_inbound_packets > 0).map(ShareReceive::summary).unwrap_or_default(),
                            s.local_video.camera_capture_summary().unwrap_or_default(),
                            snapshot.audio_receive_summary()
                        ),
                    );
        #[cfg(not(windows))]
        if live
            .audio
            .as_ref()
            .is_some_and(AudioSetup::uses_platform_playout)
        {
            let listed = devices::list_devices(&s.factory);
            let previous_ids: Vec<String> = s
                .device_lists
                .inputs
                .iter()
                .chain(s.device_lists.outputs.iter())
                .map(|device| device.key())
                .collect();
            let current_ids: Vec<String> = listed
                .inputs
                .iter()
                .chain(listed.outputs.iter())
                .map(|device| device.key())
                .collect();
            for id in device_watch::endpoint_delta(&previous_ids, &current_ids) {
                s.device_debounce.signal_device(Instant::now(), Some(id));
            }
        }
        super::mic_start::take_up_new_microphone(s, live, control, timeline).await;
    }

    Ok(DriveStep::Stay)
}

#[allow(unused_variables, unreachable_code, clippy::too_many_arguments)]
pub(super) async fn on_device(
    s: &mut DriveState,
    inner: &Inner,
    options: &CallOptions,
    timeline: &Timeline,
    recording: &Arc<Mutex<Recording>>,
    live: &mut Live,
    control: &mut CallControl,
    state: &mut CallState,
    report: &mut CallReport,
    device_id: Option<String>,
) -> Result<DriveStep> {
    s.device_debounce.signal_device(Instant::now(), device_id);

    Ok(DriveStep::Stay)
}

#[allow(unused_variables, unreachable_code, clippy::too_many_arguments)]
pub(super) async fn on_device_settle(
    s: &mut DriveState,
    inner: &Inner,
    options: &CallOptions,
    timeline: &Timeline,
    recording: &Arc<Mutex<Recording>>,
    live: &mut Live,
    control: &mut CallControl,
    state: &mut CallState,
    report: &mut CallReport,
) -> Result<DriveStep> {
    if let Some(touched_ids) = s.device_debounce.take_due_devices(Instant::now()) {
        refresh_devices(s, options, live, control, timeline, Some(&touched_ids));
    }

    Ok(DriveStep::Stay)
}

// Device lists are per call, but the actual selection is shared. Force a
// fresh selection on Resume even when the device list did not change.
fn prepare_device_refresh(
    owns_devices: bool,
    resuming: bool,
    input: &mut Option<AppliedDevice>,
    output: &mut Option<AppliedDevice>,
) -> bool {
    if !owns_devices {
        return false;
    }
    if resuming {
        *input = None;
        *output = None;
    }
    true
}

/// False only when Resume needs platform playout and could not start it.
pub(super) fn refresh_devices(
    s: &mut DriveState,
    options: &CallOptions,
    live: &Live,
    control: &mut CallControl,
    timeline: &Timeline,
    notification: Option<&[String]>,
) -> bool {
    use libwebrtc::peer_connection_factory::native::PeerConnectionFactoryExt;
    let resuming = notification.is_none();
    let touched_ids = notification.unwrap_or_default();
    let previous = std::mem::replace(&mut s.device_lists, devices::list_devices(&s.factory));
    control.send(CallUpdate::Devices(s.device_lists.clone()));
    let Some(audio) = live.audio.as_ref() else {
        return true;
    };
    if !prepare_device_refresh(
        (resuming || s.playout_enabled()) && audio.uses_platform_playout(),
        resuming,
        &mut s.applied_input,
        &mut s.applied_output,
    ) {
        return true;
    }
    // Resume is still parked. Do not open capture if the speaker cannot start.
    let output_changed = follow_device_change(
        Flow::Render,
        (&previous.outputs, &s.device_lists.outputs),
        &s.output,
        &mut s.applied_output,
        touched_ids,
        |index| devices::select_output_index(&s.factory, index),
        timeline,
        control,
    );
    if resuming && !output_changed {
        return false;
    }
    let input_before = s.applied_input.clone();
    // Do not start a closed microphone here. The normal warm-up opens it
    // with this call's choice when the user is ready to be heard.
    let restore_capture = resuming && audio.uses_devices() && s.factory.adm_recording_enabled();
    let input_started = std::cell::Cell::new(!restore_capture);
    let input_changed = (restore_capture || (!resuming && audio.uses_devices()))
        && follow_device_change(
            Flow::Capture,
            (&previous.inputs, &s.device_lists.inputs),
            &s.input,
            &mut s.applied_input,
            touched_ids,
            |index| {
                let started = devices::select_input_index(&s.factory, index);
                input_started.set(started);
                started
            },
            timeline,
            control,
        );
    super::mic_start::note_input_switch(s, input_started.get());
    // Opening a Bluetooth microphone can itself touch the endpoint. While it opens, only
    // another device starts a new open, or the open would never finish.
    if s.applied_input != input_before {
        s.mic.reopen_changed(&s.input);
    } else if input_changed {
        s.mic.retry_failed(&s.input);
    }
    if input_changed || output_changed {
        record_audio_devices(
            timeline,
            &s.device_lists,
            s.applied_input.as_ref(),
            s.applied_output.as_ref(),
        );
    }
    let wanted = software_wanted(
        s.mic_settings,
        s.share_sound_wanted,
        &s.local_video,
        live.audio.as_ref(),
    );
    // Hold dropped the computer-sound bridge, which may also have run music mode.
    // WebRTC selects nothing when it cannot record, so then the list says whether to start over.
    let own_input_changed = audio.device_track_failed() && previous.inputs != s.device_lists.inputs;
    if ((resuming || input_changed || own_input_changed) && s.software_audio.is_some())
        || (resuming && wanted.is_some() && !s.mic.pending())
    {
        let on_hold = s.direct_hold(control);
        sync_software_audio(
            &s.factory,
            options,
            &s.input,
            resuming || s.muted || s.local_hold,
            on_hold,
            s.remote_audio.clone(),
            &s.current.peer,
            &s.track,
            wanted,
            true,
            &mut s.software_audio,
            control,
            timeline,
        );
    }
    true
}

#[allow(unused_variables, unreachable_code, clippy::too_many_arguments)]
pub(super) async fn on_reconnect_timeout(
    s: &mut DriveState,
    inner: &Inner,
    options: &CallOptions,
    timeline: &Timeline,
    recording: &Arc<Mutex<Recording>>,
    live: &mut Live,
    control: &mut CallControl,
    state: &mut CallState,
    report: &mut CallReport,
) -> Result<DriveStep> {
    advance(state, CallSignal::ReconnectTimedOut, control);
    return Ok(DriveStep::Stop);

    Ok(DriveStep::Stay)
}

#[allow(unused_variables, unreachable_code, clippy::too_many_arguments)]
pub(super) async fn on_leave(
    s: &mut DriveState,
    inner: &Inner,
    options: &CallOptions,
    timeline: &Timeline,
    recording: &Arc<Mutex<Recording>>,
    live: &mut Live,
    control: &mut CallControl,
    state: &mut CallState,
    report: &mut CallReport,
) -> Result<DriveStep> {
    advance(state, CallSignal::LocalLeave, control);
    return Ok(DriveStep::Stop);

    Ok(DriveStep::Stay)
}

#[allow(unused_variables, unreachable_code, clippy::too_many_arguments)]
pub(super) async fn on_next_peer_timeout(
    s: &mut DriveState,
    inner: &Inner,
    options: &CallOptions,
    timeline: &Timeline,
    recording: &Arc<Mutex<Recording>>,
    live: &mut Live,
    control: &mut CallControl,
    state: &mut CallState,
    report: &mut CallReport,
) -> Result<DriveStep> {
    if let Some(pending) = s
        .next
        .as_mut()
        .filter(|pending| pending.connected && pending.offered.is_none())
    {
        pending.retargeted = true;
        timeline.record("escalation", "no retargetCompletion, switching anyway");
    } else if let Some(pending) = s.next.take() {
        close_failed_peer(s, &pending);
        s.negotiator.escalation_failed();
        if pending.recovery {
            timeline.record(
                "ICE restart",
                "replacement timed out, keeping the original peer",
            );
            return Ok(DriveStep::Stay);
        }
        s.start_camera_pending = false;
        if s.local_video.camera_previewing() {
            s.local_video.stop_camera();
            control.send(CallUpdate::Camera(false));
        }
        if s.share_pending.take().is_some() && s.local_video.drop_unstarted_portal() {
            sync_share_software_audio(s, options, live, control, timeline);
        }
        s.portal_pending = None;
        super::signaling_loop::settle_failed_drive_escalation(
            s,
            options,
            live,
            control,
            timeline,
            pending.offered.is_none(),
        );
        timeline.record(
            "escalation failed",
            "no answer for the new peer connection in time",
        );
        if !share_carry_failed(s, options, live, control, timeline) {
            control.send(CallUpdate::Notice(VIDEO_FAILED_NOTICE.into()));
        }
    }

    Ok(DriveStep::Stay)
}

#[allow(unused_variables, unreachable_code, clippy::too_many_arguments)]
pub(super) async fn on_glare(
    s: &mut DriveState,
    inner: &Inner,
    options: &CallOptions,
    timeline: &Timeline,
    recording: &Arc<Mutex<Recording>>,
    live: &mut Live,
    control: &mut CallControl,
    state: &mut CallState,
    report: &mut CallReport,
) -> Result<DriveStep> {
    if s.negotiator.path() == MediaPath::Direct
        && defer_share_stop_resend(&mut s.glare_resend, &mut s.deferred_changes)
    {
        return Ok(DriveStep::Next);
    }
    let Some(resend) = s.glare_resend.take() else {
        return Ok(DriveStep::Stay);
    };
    if resend.change == Change::IceRestart {
        // Only retry glare on the failed leg, within its original recovery window.
        if s.restart_attempted && s.reconnect_deadline.is_some() {
            s.restart_requested = true;
        }
        return Ok(DriveStep::Stay);
    }
    if s.same_peer.is_some() || s.next.is_some() {
        timeline.record("glare", "another change took over, ours is dropped");
        super::signaling_loop::undo_drive_change(
            s,
            options,
            live,
            control,
            timeline,
            resend.change,
        );
    } else if s.is_meeting
        && s.meeting_hold.requested.is_some()
        && matches!(resend.change, Change::Hold { .. } | Change::Resume)
    {
        // The drive loop will negotiate the latest request instead.
        return Ok(DriveStep::Stay);
    } else if s.is_meeting && !s.meeting_hold.retry_glare(&resend.change) {
        timeline.record("glare", "meeting hold retry limit reached");
        undo_change(resend.change, &mut s.local_video, control);
    } else if s.layout == Layout::OneToOne
        && s.negotiator.path() == MediaPath::Mixer
        && matches!(resend.change, Change::Camera(_) | Change::Share(_))
    {
        if s.negotiator.begin_conference_upgrade() {
            let pending = escalate(
                &s.factory,
                &s.grant,
                options,
                outgoing_track(s.software_audio.as_ref(), &s.track),
                &s.remote,
                &s.links,
                &s.media_leg_id,
                &s.media_links,
                &mut s.negotiator,
                live,
                timeline,
            )
            .await;
            if pending.is_none() {
                s.start_camera_pending = false;
                super::signaling_loop::drop_drive_local_media(s, options, live, control, timeline);
            }
            s.next = pending.or(s.next.take());
        } else {
            super::signaling_loop::undo_drive_change(
                s,
                options,
                live,
                control,
                timeline,
                resend.change,
            );
        }
    } else {
        let (hold, camera) = match resend.change {
            Change::Hold { .. } => (true, false),
            Change::Resume => (false, s.local_video.camera_on()),
            _ => (s.signaling_hold(), s.local_video.camera_on()),
        };
        match offer_same_peer(
            &s.current,
            s.local_video.share_mid(),
            &s.layout_plan,
            s.layout,
            s.direct_video_mid.as_deref().unwrap_or(CAMERA_MID),
            hold,
            camera,
            s.local_video.share_live(),
            &s.remote,
            &s.links,
            &s.media_leg_id,
            &s.media_links,
            &mut s.negotiator,
            matches!(resend.change, Change::Hold { .. } | Change::Resume)
                .then(|| hold_offer(s.is_meeting, control)),
        )
        .await
        {
            Ok((browser_offer, signaled, reply_tags)) => {
                timeline.record_sdp("local offer", &signaled.sdp);
                if let Err(error) = s.local_video.apply_pending_share_parameters() {
                    timeline.record("share parameters failed", error.to_string());
                }
                s.same_peer = Some(SamePeerOffer {
                    browser_offer,
                    signaled,
                    change: resend.change,
                    reply_tags,
                });
                s.same_peer_deadline = Some(Instant::now() + SAME_PEER_ANSWER_LIMIT);
                s.same_peer_grace_until = None;
            }
            Err(Error::Cancelled) if control.end_meeting_next() => return Ok(DriveStep::Stay),
            Err(Error::Cancelled) => {
                return Ok(commands::hangup(s, live, control, timeline, state).await);
            }
            Err(error) => {
                timeline.record("offer after glare failed", error.to_string());
                super::signaling_loop::undo_drive_change(
                    s,
                    options,
                    live,
                    control,
                    timeline,
                    resend.change,
                );
            }
        }
    }

    Ok(DriveStep::Stay)
}

#[allow(unused_variables, unreachable_code, clippy::too_many_arguments)]
pub(super) async fn on_same_peer_timeout(
    s: &mut DriveState,
    inner: &Inner,
    options: &CallOptions,
    timeline: &Timeline,
    recording: &Arc<Mutex<Recording>>,
    live: &mut Live,
    control: &mut CallControl,
    state: &mut CallState,
    report: &mut CallReport,
) -> Result<DriveStep> {
    s.same_peer_deadline = None;
    if s.same_peer
        .as_ref()
        .is_some_and(|pending| pending.change == Change::IceRestart)
    {
        s.same_peer = None;
        timeline.record("ICE restart", "no answer in time");
        discard_restart_offer(&s.current.peer, &mut s.negotiator).await;
        s.restart_at = retry_restart_at(s.reconnect_deadline, Instant::now());
    } else if s.same_peer.is_some() {
        s.same_peer_grace_until = Some(Instant::now() + SAME_PEER_LATE_GRACE);
        timeline.record("same-peer offer", "no answer yet, waiting a little longer");
    }

    Ok(DriveStep::Stay)
}

#[allow(unused_variables, unreachable_code, clippy::too_many_arguments)]
pub(super) async fn on_same_peer_grace(
    s: &mut DriveState,
    inner: &Inner,
    options: &CallOptions,
    timeline: &Timeline,
    recording: &Arc<Mutex<Recording>>,
    live: &mut Live,
    control: &mut CallControl,
    state: &mut CallState,
    report: &mut CallReport,
) -> Result<DriveStep> {
    s.same_peer_grace_until = None;
    if let Some(pending) = s.same_peer.take() {
        timeline.record("same-peer offer", "no answer in time");
        s.negotiator.same_peer_offer_failed();
        rollback_offer(&s.current.peer).await;
        if !s.is_meeting || !s.meeting_hold.answer_missing(&pending.change) {
            super::signaling_loop::undo_drive_change(
                s,
                options,
                live,
                control,
                timeline,
                pending.change,
            );
        }
    }

    Ok(DriveStep::Stay)
}

#[allow(unused_variables, unreachable_code, clippy::too_many_arguments)]
pub(super) async fn on_outgoing_timeout(
    s: &mut DriveState,
    inner: &Inner,
    options: &CallOptions,
    timeline: &Timeline,
    recording: &Arc<Mutex<Recording>>,
    live: &mut Live,
    control: &mut CallControl,
    state: &mut CallState,
    report: &mut CallReport,
) -> Result<DriveStep> {
    timeline.record("no answer", "outgoing call timed out");
    live.cancel_leave = true;
    advance(state, CallSignal::RemoteEnd(EndKind::NoAnswer), control);
    return Ok(DriveStep::Stop);

    Ok(DriveStep::Stay)
}

async fn send_restart_offer(
    s: &mut DriveState,
    options: &CallOptions,
    live: &mut Live,
    timeline: &Timeline,
    replace: bool,
) -> Result<()> {
    if replace {
        // Teams web resetReconnectSession creates a second media session and
        // sends newOffer on the existing meeting leg. Promote only on Connected.
        let mut pending = start_escalation(
            &s.factory,
            &s.grant,
            options,
            outgoing_track(s.software_audio.as_ref(), &s.track),
            &s.remote,
            &s.links,
            &s.media_leg_id,
            &s.media_links,
            s.current.data_channel.is_some(),
        )
        .await?;
        pending.recovery = true;
        pending.deadline = Some(Instant::now() + ICE_RESTART_ANSWER_LIMIT);
        if let Some(media) = &pending.offered {
            timeline.record_sdp("recovery offer", &media.signaled.sdp);
        }
        live.peers.push(pending.session.peer.clone());
        s.next = Some(pending);
        return Ok(());
    }
    s.current.gathered.restart(&s.current.peer);
    // The new route has to show first that it carries more.
    s.voice_bitrate = Default::default();
    let (browser_offer, signaled, reply_tags) = offer_same_peer(
        &s.current,
        s.local_video.share_mid(),
        &s.layout_plan,
        s.layout,
        s.direct_video_mid.as_deref().unwrap_or(CAMERA_MID),
        s.signaling_hold(),
        s.local_video.camera_on(),
        s.local_video.sharing(),
        &s.remote,
        &s.links,
        &s.media_leg_id,
        &s.media_links,
        &mut s.negotiator,
        None,
    )
    .await?;
    s.same_peer = Some(SamePeerOffer {
        browser_offer,
        signaled,
        change: Change::IceRestart,
        reply_tags,
    });
    s.same_peer_deadline = Some(Instant::now() + ICE_RESTART_ANSWER_LIMIT);
    s.same_peer_grace_until = None;
    Ok(())
}

fn begin_replacement(
    negotiator: &mut MediaNegotiator,
    meeting: bool,
    layout: Layout,
    held: bool,
) -> bool {
    // A fresh conference offer sends audio. Held meetings must keep their
    // inactive directions, and direct calls must keep their direct layout.
    meeting && layout == Layout::Conference && !held && negotiator.begin_conference_upgrade()
}

pub(super) async fn restart_ice(
    s: &mut DriveState,
    options: &CallOptions,
    inner: &Inner,
    live: &mut Live,
    state: &mut CallState,
    control: &mut CallControl,
    timeline: &Timeline,
) -> DriveStep {
    s.restart_requested = false;
    s.restart_attempted = true;
    s.restart_at = None;
    let replace = begin_replacement(&mut s.negotiator, s.is_meeting, s.layout, s.local_hold);
    let detail = if replace {
        "replacing media connection inside meeting"
    } else {
        "attempting ICE restart"
    };
    inner.record_recovery(detail);
    timeline.record("ICE restart", detail);
    let deadline = s
        .reconnect_deadline
        .expect("reconnecting call has a deadline");
    let offer_deadline = deadline.min(Instant::now() + ICE_RESTART_OFFER_LIMIT);
    let restart = send_restart_offer(s, options, live, timeline, replace);
    match control
        .until_hangup(tokio::time::timeout_at(offer_deadline, restart))
        .await
    {
        Err(_) => {
            timeline.record("ICE restart", "cancelled by hangup");
            silence_for_hold(
                true,
                s.muted,
                live.audio.as_ref(),
                s.software_audio.as_ref(),
            );
            // Nothing is sent any more; a second call need not stay silent for the rest.
            control.finish();
            let control = &*control;
            leave_then(
                state,
                control,
                timeline,
                stop_local_publish(
                    &mut s.local_video,
                    &s.remote,
                    &s.media_links,
                    &mut s.media_description_request,
                    control,
                    timeline,
                ),
            )
            .await;
            return DriveStep::Stop;
        }
        Ok(Err(_)) if Instant::now() >= deadline => {
            advance(state, CallSignal::ReconnectTimedOut, control);
            return DriveStep::Stop;
        }
        Ok(Err(_)) => {
            if replace {
                s.negotiator.escalation_failed();
            } else {
                discard_restart_offer(&s.current.peer, &mut s.negotiator).await;
            }
            timeline.record(
                "ICE restart offer timed out",
                "waiting for transport recovery",
            );
            s.restart_at = retry_restart_at(s.reconnect_deadline, Instant::now());
        }
        Ok(Ok(Ok(()))) => {}
        Ok(Ok(Err(error))) => {
            if replace {
                s.negotiator.escalation_failed();
            }
            timeline.record("ICE restart offer failed", error.to_string());
            s.restart_at = retry_restart_at(s.reconnect_deadline, Instant::now());
        }
    }
    DriveStep::Stay
}

/// Only a replacement initiated by this recovery can trigger a retry. A planned
/// mixer switch keeps its own failure handling and timeout.
pub(super) fn close_failed_peer(s: &mut DriveState, pending: &NextPeer) {
    close_pending_peer(&pending.session.peer);
    if pending.recovery {
        s.restart_at = retry_restart_at(s.reconnect_deadline, Instant::now());
    }
}

/// A restart that could not be offered or got no answer, as while the network is still changing,
/// is asked for again as long as the reconnect window leaves room for it.
fn retry_restart_at(reconnect_deadline: Option<Instant>, now: Instant) -> Option<Instant> {
    let retry_at = now + RESTART_RETRY_AFTER;
    reconnect_deadline
        .is_some_and(|deadline| retry_at < deadline)
        .then_some(retry_at)
}

fn record_bitrate_cap_result(
    result: Result<()>,
    cap: Option<u64>,
    last_error: &mut Option<String>,
    timeline: &Timeline,
) {
    match result {
        Err(error) => {
            let detail = error.to_string();
            if last_error.as_deref() != Some(detail.as_str()) {
                *last_error = Some(detail.clone());
                timeline.record("bitrate cap failed", detail);
            }
        }
        Ok(()) => {
            *last_error = None;
            timeline.record(
                "bitrate cap",
                match cap {
                    Some(bps) => format!("{} kbit/s", bps / 1000),
                    None => "cleared".into(),
                },
            );
        }
    }
}

async fn discard_restart_offer(peer: &PeerConnection, negotiator: &mut MediaNegotiator) {
    negotiator.same_peer_offer_failed();
    if peer.signaling_state() == SignalingState::HaveLocalOffer {
        rollback_offer(peer).await;
    }
}

#[cfg(test)]
mod device_refresh_tests {
    use super::*;

    #[test]
    fn parked_watchers_leave_the_adm_alone_and_resume_reselects_both_devices() {
        let mic = AudioDevice {
            index: 2,
            guid: "mic".into(),
            name: "Mic".into(),
        };
        let speaker = AudioDevice {
            index: 3,
            guid: "speaker".into(),
            name: "Speaker".into(),
        };
        let cached = |device: &AudioDevice| {
            Some(AppliedDevice {
                index: device.index,
                key: device.key(),
            })
        };
        let (mut input, mut output) = (cached(&mic), cached(&speaker));
        assert!(!prepare_device_refresh(
            false,
            false,
            &mut input,
            &mut output
        ));
        assert!(!prepare_device_refresh(
            false,
            true,
            &mut input,
            &mut output
        ));
        assert!(prepare_device_refresh(true, false, &mut input, &mut output));
        assert_eq!(input, cached(&mic));
        assert_eq!(output, cached(&speaker));
        assert!(prepare_device_refresh(true, true, &mut input, &mut output));
        for (applied, device) in [(input, mic), (output, speaker)] {
            let choice = DeviceChoice::Device(device.key());
            assert_eq!(
                devices::reselect(
                    applied.as_ref(),
                    std::slice::from_ref(&device),
                    &choice,
                    None,
                ),
                Reselect::Select(device.index)
            );
        }
    }
}

#[cfg(test)]
mod restart_timeout_tests {
    use super::*;

    #[test]
    fn meeting_recovery_routes_the_answer_to_the_replacement_only() {
        let mut negotiation = MediaNegotiator::default();
        negotiation.on_acceptance(true, false);
        let replace =
            |neg: &mut MediaNegotiator| begin_replacement(neg, true, Layout::Conference, false);
        assert!(replace(&mut negotiation));
        assert!(!negotiation.begin_same_peer_offer());
        negotiation.escalation_failed();
        assert!(replace(&mut negotiation));
        assert_eq!(negotiation.on_media_answer(), MediaAction::ApplyOnNewPeer);
        assert_eq!(negotiation.on_media_answer(), MediaAction::Ignore);
        assert!(negotiation.begin_same_peer_offer());
    }

    #[test]
    fn held_and_direct_calls_keep_their_original_media_session() {
        for (meeting, layout, held) in [
            (true, Layout::Conference, true),
            (false, Layout::Conference, false),
            (false, Layout::OneToOne, false),
        ] {
            let mut negotiation = MediaNegotiator::default();
            negotiation.on_acceptance(layout == Layout::Conference, false);
            assert!(!begin_replacement(&mut negotiation, meeting, layout, held));
            assert!(negotiation.begin_same_peer_offer());
            assert_eq!(negotiation.on_media_answer(), MediaAction::ApplyOnSamePeer);
        }
    }

    #[test]
    fn a_restart_is_retried_only_while_the_reconnect_window_leaves_room() {
        let now = Instant::now();
        assert_eq!(retry_restart_at(None, now), None);
        assert_eq!(
            retry_restart_at(Some(now + Duration::from_secs(20)), now),
            Some(now + RESTART_RETRY_AFTER)
        );
        assert_eq!(retry_restart_at(Some(now + RESTART_RETRY_AFTER), now), None);
    }

    #[tokio::test]
    async fn a_timed_out_restart_releases_the_peer_for_another_offer() {
        let factory = devices::shared_factory();
        let peer = factory
            .create_peer_connection(RtcConfiguration::default())
            .unwrap();
        let mut negotiator = MediaNegotiator::default();
        assert!(negotiator.begin_same_peer_offer());
        let _channel = peer
            .create_data_channel("synthetic", DataChannelInit::default())
            .unwrap();
        let offer = peer.create_offer(OfferOptions::default()).await.unwrap();
        peer.set_local_description(offer).await.unwrap();
        assert_eq!(peer.signaling_state(), SignalingState::HaveLocalOffer);

        discard_restart_offer(&peer, &mut negotiator).await;

        assert_eq!(peer.signaling_state(), SignalingState::Stable);
        assert_eq!(negotiator.on_media_answer(), MediaAction::Ignore);
        assert!(negotiator.begin_same_peer_offer());
        peer.close();
    }

    #[test]
    fn repeated_bitrate_cap_failures_only_record_when_error_changes_or_after_recovery() {
        let timeline = Timeline::new(false);
        let mut last_error = None;

        record_bitrate_cap_result(
            Err(Error::Webrtc("set_parameters rejected".into())),
            Some(500_000),
            &mut last_error,
            &timeline,
        );
        record_bitrate_cap_result(
            Err(Error::Webrtc("set_parameters rejected".into())),
            Some(500_000),
            &mut last_error,
            &timeline,
        );
        record_bitrate_cap_result(
            Err(Error::Webrtc("sender closed".into())),
            Some(500_000),
            &mut last_error,
            &timeline,
        );
        record_bitrate_cap_result(Ok(()), Some(500_000), &mut last_error, &timeline);
        record_bitrate_cap_result(
            Err(Error::Webrtc("sender closed".into())),
            None,
            &mut last_error,
            &timeline,
        );

        let entries = timeline.entries();
        let recorded: Vec<(&str, &str)> = entries
            .iter()
            .map(|e| (e.label.as_str(), e.detail.as_str()))
            .collect();
        let rejected = Error::Webrtc("set_parameters rejected".into()).to_string();
        let closed = Error::Webrtc("sender closed".into()).to_string();
        assert_eq!(
            recorded,
            vec![
                ("bitrate cap failed", rejected.as_str()),
                ("bitrate cap failed", closed.as_str()),
                ("bitrate cap", "500 kbit/s"),
                ("bitrate cap failed", closed.as_str()),
            ]
        );
    }
}
