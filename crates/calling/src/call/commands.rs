use std::sync::Arc;

use libwebrtc::peer_connection_factory::native::PeerConnectionFactoryExt as _;
use tokio::sync::Mutex;

use super::own_board::OnStage;
use super::setup::{DriveState, DriveStep};
use super::*;
use crate::RecordingKind;

async fn start_recording_bot(
    s: &mut DriveState,
    kind: RecordingKind,
    title: String,
    language: String,
    control: &CallControl,
    timeline: &Timeline,
) {
    s.recording_plan = RecordingPlan {
        title,
        kind,
        language,
        ..RecordingPlan::default()
    };
    s.recording_flow.start_anew();
    s.recording_deadline = Some(Instant::now() + RECORDING_START_LIMIT);
    control.send(CallUpdate::RecordingPending(true));
    on_heap(|| {
        run_bot_steps(
            BotJob::Recording,
            &mut s.recording_flow,
            &s.roster,
            &s.remote,
            &s.links,
            s.meeting_chat.as_deref(),
            &s.recording_plan,
            &mut s.bot_pending,
            control,
            timeline,
        )
    })
    .await;
}

pub(super) fn tell_mixer_share(s: &mut DriveState, timeline: &Timeline) {
    let replace_existing = s.share_takeover.should_replace(
        &s.roster,
        &s.own_mri,
        &s.participant.endpoint_id,
        &s.participant.participant_id,
        s.content_share.as_ref(),
    );
    let request_id = tell_share_update(
        &s.remote,
        &s.media_links,
        &s.local_video,
        replace_existing,
        &mut s.media_description_request,
        timeline,
    );
    if s.local_video.share_live() {
        if let Some(request_id) = request_id {
            s.share_takeover.note_share_request(request_id);
        }
    } else {
        s.share_takeover.on_local_share_stopped();
    }
}

pub(super) fn tell_bound_mixer_share(s: &mut DriveState, timeline: &Timeline) {
    if !s.local_video.share_live() {
        return;
    }
    tell_mixer_share(s, timeline);
}

fn stop_mixer_camera(s: &mut DriveState, control: &CallControl, timeline: &Timeline) {
    s.local_video.stop_camera();
    control.send(CallUpdate::Camera(false));
    tell_media_descriptions(
        &s.remote,
        &s.media_links,
        MediaDescription::camera_line(
            s.local_video
                .camera_mid()
                .unwrap_or_else(|| CAMERA_MID.to_owned()),
            false,
        ),
        &mut s.media_description_request,
        timeline,
    );
}

fn stop_direct_camera_for_hold(s: &mut DriveState, control: &CallControl) {
    if s.local_video.camera_on() {
        s.local_video.stop_camera();
        s.camera_stop_untold = true;
        control.send(CallUpdate::Camera(false));
    } else {
        drop_camera_preview(&mut s.local_video, control);
    }
}

pub(super) fn stop_mixer_share(
    s: &mut DriveState,
    options: &CallOptions,
    live: &Live,
    control: &mut CallControl,
    timeline: &Timeline,
    end: ShareEnd,
) {
    let share_mid = s.local_video.share_mid();
    s.local_video.stop_share();
    end_share(s, options, live, control, timeline, end);
    let request_id = tell_share_update(
        &s.remote,
        &s.media_links,
        &s.local_video,
        false,
        &mut s.media_description_request,
        timeline,
    );
    if request_id.is_none()
        && let Some(mid) = share_mid
    {
        s.media_description_request.cancel_mid(&mid);
    }
}

pub(super) fn set_meeting_media_hold(
    s: &mut DriveState,
    hold: bool,
    options: &CallOptions,
    live: &mut Live,
    control: &mut CallControl,
    timeline: &Timeline,
) {
    if !hold
        && !s.audio_disabled
        && !super::media_ticks::refresh_devices(s, options, live, control, timeline, None)
    {
        timeline.record("resume failed", "speaker unavailable after device refresh");
        s.meeting_hold.resume_failed();
        control.send(CallUpdate::Notice(RESUME_FAILED_NOTICE.into()));
        control.send(CallUpdate::Hold(HoldState::from_flags(true, false)));
        return;
    }
    // The user's mute (including a server mute) survives Resume.
    s.local_hold = hold;
    meeting_audio(
        hold,
        s.muted,
        s.audio_disabled,
        live.audio.as_ref(),
        s.software_audio.as_ref(),
        s.audio_receivers(),
    );
    mic_start::silence_sent_audio(s, live, control);
    if hold {
        s.share_pending = None;
        s.portal_pending = None;
        s.meeting_hold
            .park_camera(s.local_video.camera_on(), &mut s.start_camera_pending);
        if s.local_video.sharing() || s.local_video.portal_awaiting_start() {
            stop_mixer_share(s, options, live, control, timeline, ShareEnd::Held);
        }
        if s.local_video.camera_on() {
            stop_mixer_camera(s, control, timeline);
        } else {
            drop_camera_preview(&mut s.local_video, control);
        }
    } else if std::mem::take(&mut s.meeting_hold.resume_camera) {
        control.defer(CallCommand::SetCamera(true));
    }
    s.video.set_meeting_held(hold);
    send_receive_change(control, s.video.reselect(&s.roster));
    control.send(CallUpdate::Hold(HoldState::from_flags(hold, false)));
}

pub(super) async fn sync_meeting_hold(
    s: &mut DriveState,
    options: &CallOptions,
    live: &mut Live,
    control: &mut CallControl,
    timeline: &Timeline,
    state: &mut CallState,
) -> DriveStep {
    let requested = s.meeting_hold.requested;
    if let Some(hold) = s.meeting_hold.take_offer() {
        return offer_hold(s, hold, live, control, timeline, state).await;
    } else if requested == Some(false) && s.local_hold && !control.switch_hold_waits() {
        // A rejected or superseded hold only silenced local tracks.
        set_meeting_media_hold(s, false, options, live, control, timeline);
    }
    DriveStep::Stay
}

/// Shows our own hold of a direct call and silences the other side, from the click on. Otherwise
/// the user looks at an active call while nobody hears them. A meeting does both in
/// `set_meeting_media_hold`.
pub(super) fn settle_direct_hold(s: &mut DriveState, control: &mut CallControl) {
    if s.is_meeting {
        return;
    }
    let audible = s.hears_others(control);
    for track in s.audio_receivers() {
        track.set_enabled(audible);
    }
    let shown = HoldState::from_flags(s.direct_hold(control), s.remote_hold);
    if shown != s.shown_hold {
        s.shown_hold = shown;
        control.send(CallUpdate::Hold(shown));
    }
}

/// Keeps the screen from leaving during our own hold of a direct call, also while the hold is only
/// asked for. Every way out of the hold lets the share continue. A meeting ends the share instead.
pub(super) fn settle_share_pause(
    s: &mut DriveState,
    control: &mut CallControl,
    timeline: &Timeline,
) {
    let frozen = s.local_video.share_frozen();
    if frozen != s.shown_share_paused {
        s.shown_share_paused = frozen;
        control.send(CallUpdate::SharePaused(frozen));
    }
    let paused = s.direct_hold(control);
    pause_share(s, paused, timeline);
    if paused && let Some(next) = &s.next {
        // An answer before the hold put the screen there. `set_lines` brings it back when this
        // peer takes over.
        take_screen_off(&next.session.peer, &s.local_video.share_track(), timeline);
    }
}

fn take_screen_off(peer: &PeerConnection, screen: &RtcVideoTrack, timeline: &Timeline) {
    for sender in peer.senders() {
        if matches!(sender.track(), Some(MediaStreamTrack::Video(track)) if track.id() == screen.id())
            && let Err(error) = sender.set_track(None)
        {
            timeline.record("share pause failed", error.to_string());
        }
    }
}

fn pause_share(s: &mut DriveState, paused: bool, timeline: &Timeline) {
    match s.local_video.set_share_paused(paused) {
        Ok(true) => timeline.record(
            "screen share",
            if paused {
                "paused for our hold"
            } else {
                "continues after our hold"
            },
        ),
        Ok(false) => {}
        Err(error) => timeline.record("share pause failed", error.to_string()),
    }
}

/// Tries once more to continue a share that libwebrtc kept paused after our hold. The next offer
/// would bring it back, but maybe none comes. If it still fails, the share ends with a notice.
pub(super) fn retry_share_continue(
    s: &mut DriveState,
    options: &CallOptions,
    live: &Live,
    control: &mut CallControl,
    timeline: &Timeline,
) {
    if s.negotiation_busy() || s.direct_hold(control) {
        return;
    }
    let error = match s.local_video.retry_share_continue() {
        Ok(true) => return timeline.record("screen share", "continues after a second try"),
        Ok(false) => return,
        Err(error) => error,
    };
    timeline.record("share continue failed", error.to_string());
    let end = ShareEnd::Refusal(notice_with_detail(SHARING_START_NOTICE, error));
    if s.layout == Layout::OneToOne && s.negotiator.path() == MediaPath::Direct {
        s.local_video.stop_share();
        end_share(s, options, live, control, timeline, end);
        // `promote_escalation` offers the stop in the next pass, where a hangup can interrupt it.
        s.deferred_changes.push(Change::Share(false));
    } else {
        stop_mixer_share(s, options, live, control, timeline, end);
    }
}

/// Sends the Hold or Resume a direct call still owes the user, once no other negotiation runs.
pub(super) async fn sync_direct_hold(
    s: &mut DriveState,
    live: &mut Live,
    control: &mut CallControl,
    timeline: &Timeline,
    state: &mut CallState,
) -> DriveStep {
    // A reconnect goes first: an unanswered hold would block the ICE restart until the call ends.
    if !s.remote_set || s.negotiation_busy() {
        return DriveStep::Stay;
    }
    if let Some(hold) = s.hold_requested.take()
        && hold != s.local_hold
    {
        return offer_hold(s, hold, live, control, timeline, state).await;
    }
    // Resume took the hold back or the hold failed, but the camera stays off. A preview means that
    // the user has turned it on again and it waits for a new peer. Clicks on Hold or on the camera
    // that already wait go first.
    if !s.local_hold
        && !control.hold_waits()
        && !control.camera_start_waits()
        && std::mem::take(&mut s.camera_stop_untold)
        && !s.local_video.camera_on()
        && !s.local_video.camera_previewing()
    {
        control.defer(CallCommand::SetCamera(false));
    }
    DriveStep::Stay
}

async fn offer_hold(
    s: &mut DriveState,
    hold: bool,
    live: &mut Live,
    control: &mut CallControl,
    timeline: &Timeline,
    state: &mut CallState,
) -> DriveStep {
    match offer_same_peer(
        &s.current,
        s.local_video.share_mid(),
        &s.layout_plan,
        s.layout,
        s.direct_video_mid.as_deref().unwrap_or(CAMERA_MID),
        hold,
        !hold && s.local_video.camera_on(),
        s.local_video.share_live(),
        &s.remote,
        &s.links,
        &s.media_leg_id,
        &s.media_links,
        &mut s.negotiator,
        Some(hold_offer(s.is_meeting, control)),
    )
    .await
    {
        Ok((browser_offer, signaled, reply_tags)) => {
            timeline.record_sdp("local offer", &signaled.sdp);
            // A pause that libwebrtc refused before this offer.
            if !s.is_meeting
                && let Err(error) = s.local_video.apply_pending_share_parameters()
            {
                timeline.record("share parameters failed", error.to_string());
            }
            s.same_peer = Some(SamePeerOffer {
                browser_offer,
                signaled,
                change: if hold { Change::hold() } else { Change::Resume },
                reply_tags,
            });
            s.same_peer_deadline = Some(Instant::now() + SAME_PEER_ANSWER_LIMIT);
            s.same_peer_grace_until = None;
        }
        // EndMeeting is first in the queue for the normal end-for-all handler.
        Err(Error::Cancelled) if control.end_meeting_next() => return DriveStep::Stay,
        Err(Error::Cancelled) => return hangup(s, live, control, timeline, state).await,
        Err(error) => {
            timeline.record("hold failed", error.to_string());
            control.send(CallUpdate::Notice(if hold {
                HOLD_FAILED_NOTICE.into()
            } else {
                RESUME_FAILED_NOTICE.into()
            }));
        }
    }
    DriveStep::Stay
}

/// The capture is gone, so the share ends here at once. The drive loop tells the other side as soon
/// as the running change is through.
fn lose_share_during_change(
    s: &mut DriveState,
    options: &CallOptions,
    live: &Live,
    control: &mut CallControl,
    timeline: &Timeline,
) {
    s.local_video.stop_share();
    // The start that is still open must neither go out again nor count as refused.
    s.glare_resend
        .take_if(|retry| retry.change == Change::Share(true));
    if let Some(start) = s
        .same_peer
        .as_mut()
        .filter(|offer| offer.change == Change::Share(true))
    {
        start.change = Change::Share(false);
    }
    end_share(s, options, live, control, timeline, ShareEnd::Stop);
    s.deferred_changes.push(Change::Share(false));
}

pub(super) async fn offer_share_stop(s: &mut DriveState, timeline: &Timeline) {
    if let Err(error) = on_heap(|| try_offer_share_stop(s, timeline, None)).await {
        timeline.record("share offer failed", error.to_string());
        if s.negotiator.path() == MediaPath::Direct {
            s.share_stop_dispatch_retry = Some(Instant::now() + SHARE_STOP_RETRY_DELAY);
        }
    }
}

pub(super) async fn try_offer_share_stop(
    s: &mut DriveState,
    timeline: &Timeline,
    recovery_control: Option<&mut CallControl>,
) -> Result<()> {
    let direct = s.layout == Layout::OneToOne && s.negotiator.path() == MediaPath::Direct;
    let share_mid = if direct {
        let camera_mid = s.direct_video_mid.as_deref().unwrap_or(CAMERA_MID);
        stop_direct_share_line(
            &s.current.peer,
            camera_mid,
            s.current.held_camera_mid.as_deref(),
            &mut s.layout_plan,
            &mut s.local_video,
        )
    } else {
        s.local_video.share_mid()
    };
    let hold = s.signaling_hold();
    let camera_on = s.local_video.camera_on();
    let (browser_offer, signaled, reply_tags) = on_heap(|| {
        let camera_mid = s.direct_video_mid.as_deref().unwrap_or(CAMERA_MID);
        offer_same_peer(
            &s.current,
            share_mid,
            &s.layout_plan,
            s.layout,
            camera_mid,
            hold,
            camera_on,
            false,
            &s.remote,
            &s.links,
            &s.media_leg_id,
            &s.media_links,
            &mut s.negotiator,
            recovery_control.map(CancellableOffer::UntilHangup),
        )
    })
    .await?;
    timeline.record_sdp("local offer", &signaled.sdp);
    s.same_peer = Some(SamePeerOffer {
        browser_offer,
        signaled,
        change: Change::Share(false),
        reply_tags,
    });
    s.same_peer_deadline = Some(Instant::now() + SAME_PEER_ANSWER_LIMIT);
    s.same_peer_grace_until = None;
    Ok(())
}

fn tell_together_bot(s: &mut DriveState, message: &serde_json::Value) -> bool {
    let bot = (s.roster.together_bot()).and_then(|bot| bot.data_source);
    let (Some(bot), Some(channel)) = (bot, &s.current.data_channel) else {
        return false;
    };
    let sequence = s.together_messages as u16;
    s.together_messages += 1;
    let bytes = packetize(
        TOGETHER_DATA_ID,
        sequence,
        bot,
        message.to_string().as_bytes(),
    );
    channel.send(&bytes, true).is_ok()
}

pub(super) fn ask_for_seats(s: &mut DriveState) {
    let now = Instant::now().into_std();
    if s.seat_plan.may_ask(now) && tell_together_bot(s, &seat_mapping_message()) {
        s.seat_plan.note_asked(now);
    }
}

#[allow(unused_variables, unreachable_code, clippy::too_many_arguments)]
pub(super) async fn on_command(
    s: &mut DriveState,
    inner: &Inner,
    options: &CallOptions,
    timeline: &Timeline,
    recording: &Arc<Mutex<Recording>>,
    live: &mut Live,
    control: &mut CallControl,
    state: &mut CallState,
    report: &mut CallReport,
    command: Option<CallCommand>,
) -> Result<DriveStep> {
    match command {
        Some(
            CallCommand::SelectInput(_)
            | CallCommand::SelectOutput(_)
            | CallCommand::SetMicSettings(_)
            | CallCommand::SetShareSound(_),
        ) if s.is_meeting && s.local_hold => {
            // Queued device or share-sound changes must not reconfigure the active meeting's ADM.
            control.send(CallUpdate::Notice(ON_HOLD_NOTICE.into()));
        }
        Some(CallCommand::Mute(mute)) if s.is_meeting && s.local_hold && !mute.target(s.muted) => {
            control.send(CallUpdate::Notice(ON_HOLD_NOTICE.into()));
        }
        Some(CallCommand::Mute(mute)) => {
            let own_server_muted = s
                .roster
                .members()
                .iter()
                .any(|member| member.mri == s.own_mri && member.server_muted);
            let mic_wanted = !mute.target(s.muted);
            let must_accept_first = s.consent.is_pending() && mic_wanted;
            s.consent.choose(mic_wanted);
            if mic_wanted && own_server_muted && !must_accept_first {
                s.server_mute_cleared = true;
            }
            if must_accept_first {
                control.send(CallUpdate::Notice(CONSENT_FIRST_NOTICE.into()));
            } else {
                s.muted = apply_mute(
                    mute,
                    s.muted,
                    live.audio.as_ref().expect("audio set above"),
                    s.software_audio.as_ref(),
                    &s.remote,
                    control,
                );
                mic_start::silence_sent_audio(s, live, control);
            }
        }
        Some(CallCommand::DisableAudio) => {
            let audio = live.audio.as_ref().expect("audio set above");
            s.muted = apply_mute(
                MuteCommand::Mute,
                s.muted,
                audio,
                s.software_audio.as_ref(),
                &s.remote,
                control,
            );
            s.audio_disabled = true;
            for track in s.audio_receivers() {
                track.set_enabled(false);
            }
            s.mic.cancel();
            let on_hold = s.direct_hold(control);
            sync_software_audio(
                &s.factory,
                options,
                &s.input,
                s.muted || s.local_hold,
                on_hold,
                s.remote_audio.clone(),
                &s.current.peer,
                &s.track,
                None,
                false,
                &mut s.software_audio,
                control,
                timeline,
            );
            if audio.uses_devices() {
                use libwebrtc::peer_connection_factory::native::PeerConnectionFactoryExt;
                if s.factory.platform_adm_ref_count() <= 1 {
                    s.factory.set_adm_recording_enabled(false);
                    s.factory.set_adm_playout_enabled(false);
                }
            }
            control.send(CallUpdate::ListenOnly(true));
        }
        Some(CallCommand::SelectInput(choice)) => {
            if live.audio.as_ref().is_some_and(AudioSetup::uses_devices) {
                if devices::unknown_device(&s.device_lists.inputs, &choice) {
                    s.device_lists = devices::list_devices(&s.factory);
                    control.send(CallUpdate::Devices(s.device_lists.clone()));
                }
                record_missing_input(timeline, &s.device_lists.inputs, &s.input, &choice);
                if let Some(target) =
                    devices::input_switch(&s.device_lists.inputs, &s.input, &choice)
                {
                    let applied = devices::select_input(&s.factory, &target);
                    timeline.record("input device", format!("{choice:?} applied={applied}"));
                    super::mic_start::note_input_switch(s, applied);
                    s.applied_input = devices::applied_device(
                        &s.device_lists.inputs,
                        &target,
                        devices::system_default_id(Flow::Capture).as_deref(),
                    );
                    record_audio_devices(
                        timeline,
                        &s.device_lists,
                        s.applied_input.as_ref(),
                        s.applied_output.as_ref(),
                    );
                }
            }
            s.input = choice;
            s.mic.reopen(&s.input);
            control.send(CallUpdate::Selected {
                input: s.input.clone(),
                output: s.output.clone(),
            });
            if s.software_audio.is_some() {
                let on_hold = s.direct_hold(control);
                sync_software_audio(
                    &s.factory,
                    options,
                    &s.input,
                    s.muted || s.local_hold,
                    on_hold,
                    s.remote_audio.clone(),
                    &s.current.peer,
                    &s.track,
                    software_wanted(
                        s.mic_settings,
                        s.share_sound_wanted,
                        &s.local_video,
                        live.audio.as_ref(),
                    ),
                    true,
                    &mut s.software_audio,
                    control,
                    timeline,
                );
            }
        }
        Some(CallCommand::SetMicSettings(settings)) => {
            s.mic_settings = settings;
            if let Some(audio) = live.audio.as_ref() {
                audio.set_mic_settings(settings);
            }
            if s.audio_disabled || (s.mic.pending() && s.software_audio.is_none()) {
                // The call below would open the microphone now. A listen-only call never opens it,
                // and for a pending one `settle_microphone` does it later with these settings.
                return Ok(DriveStep::Stay);
            }
            let on_hold = s.direct_hold(control);
            sync_software_audio(
                &s.factory,
                options,
                &s.input,
                s.muted || s.local_hold,
                on_hold,
                s.remote_audio.clone(),
                &s.current.peer,
                &s.track,
                software_wanted(
                    s.mic_settings,
                    s.share_sound_wanted,
                    &s.local_video,
                    live.audio.as_ref(),
                ),
                false,
                &mut s.software_audio,
                control,
                timeline,
            );
        }
        Some(CallCommand::SetSpeakerVolume(percent)) => {
            s.factory.set_adm_playout_gain(f32::from(percent) / 100.0);
            timeline.record("speaker volume", format!("{percent} %"));
        }
        Some(CallCommand::SelectOutput(choice)) => {
            if live.audio.as_ref().is_some_and(AudioSetup::uses_devices) {
                let applied = devices::select_output(&s.factory, &choice);
                timeline.record("output device", format!("{choice:?} applied={applied}"));
                s.applied_output = if applied {
                    devices::applied_device(
                        &s.device_lists.outputs,
                        &choice,
                        devices::system_default_id(Flow::Render).as_deref(),
                    )
                } else {
                    None
                };
                record_audio_devices(
                    timeline,
                    &s.device_lists,
                    s.applied_input.as_ref(),
                    s.applied_output.as_ref(),
                );
            }
            s.output = choice;
            control.send(CallUpdate::Selected {
                input: s.input.clone(),
                output: s.output.clone(),
            });
        }
        Some(CallCommand::RefreshDevices) => {
            s.device_lists = devices::list_devices(&s.factory);
            control.send(CallUpdate::Devices(s.device_lists.clone()));
        }
        Some(CallCommand::SetCamera(true))
            if s.is_meeting && s.local_hold
                || !s.is_meeting && (s.local_hold || s.switch_held || s.hold_asked()) =>
        {
            control.send(CallUpdate::Notice(ON_HOLD_NOTICE.into()));
        }
        Some(CallCommand::SetCamera(false)) if s.local_video.camera_previewing() => {
            s.start_camera_pending = false;
            s.local_video.stop_camera();
            control.send(CallUpdate::Camera(false));
        }
        Some(CallCommand::SetCamera(true)) if s.consent.is_pending() => {
            s.start_camera_pending = false;
            drop_camera_preview(&mut s.local_video, control);
            control.send(CallUpdate::Notice(CONSENT_FIRST_NOTICE.into()));
        }
        Some(CallCommand::SetCamera(on)) => {
            let direct = s.layout == Layout::OneToOne && s.negotiator.path() != MediaPath::Mixer;
            let waits = camera_waits(on, s.remote_set, s.next.is_some());
            let capture_ready =
                waits && preview_waiting_camera(&mut s.local_video, &s.camera_choice, control);
            s.start_camera_pending = camera_pending_after(on, waits, capture_ready);
            if let Some(shown) = waiting_camera_button(waits, capture_ready) {
                control.send(CallUpdate::Camera(shown));
            } else if !s.remote_set {
                control.send(CallUpdate::Camera(false));
            } else if on && !video_possible(s.remote_set, s.layout, s.negotiator.path()) {
                if s.next.is_none() && s.negotiator.begin_conference_upgrade() {
                    let pending = on_heap(|| {
                        escalate(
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
                    })
                    .await;
                    s.next = pending.or(s.next.take());
                }
                // The upgrade queues the camera like a call still connecting: preview and
                // button on, so the user can still turn it off before it sends.
                if s.next.is_some() {
                    let capture_ready =
                        preview_waiting_camera(&mut s.local_video, &s.camera_choice, control);
                    s.start_camera_pending = camera_pending_after(on, true, capture_ready);
                    if let Some(shown) = waiting_camera_button(true, capture_ready) {
                        control.send(CallUpdate::Camera(shown));
                    }
                }
                control.send(CallUpdate::Notice(NOT_CONNECTED_FOR_VIDEO.into()));
            // After a failed direct switch-hold offer, `sync_direct_hold` defers `SetCamera(false)`
            // so the remote still drops the camera line even though `switch_held` keeps local isolation.
            } else if (s.local_hold || s.direct_hold(control))
                && (on
                    || s.local_hold
                    || s.hold_asked()
                    || control.hold_waits()
                    || s.local_video.camera_on()
                    || s.local_video.camera_previewing())
            {
                drop_camera_preview(&mut s.local_video, control);
                control.send(CallUpdate::Notice(ON_HOLD_NOTICE.into()));
            } else if on && direct && (s.same_peer.is_some() || s.glare_resend.is_some()) {
                drop_camera_preview(&mut s.local_video, control);
                control.send(CallUpdate::Notice(CHANGE_RUNNING_NOTICE.into()));
            } else if on {
                let started = start_camera_line(
                    &mut s.local_video,
                    &s.current.peer,
                    direct.then_some(s.direct_video_mid.as_deref()).flatten(),
                    &s.camera_choice,
                );
                match started {
                    Ok(()) if direct => {
                        match on_heap(|| {
                            offer_same_peer(
                                &s.current,
                                s.local_video.share_mid(),
                                &s.layout_plan,
                                s.layout,
                                s.direct_video_mid.as_deref().unwrap_or(CAMERA_MID),
                                false,
                                true,
                                s.local_video.share_live(),
                                &s.remote,
                                &s.links,
                                &s.media_leg_id,
                                &s.media_links,
                                &mut s.negotiator,
                                None,
                            )
                        })
                        .await
                        {
                            Ok((browser_offer, signaled, reply_tags)) => {
                                timeline.record_sdp("local offer", &signaled.sdp);
                                s.same_peer = Some(SamePeerOffer {
                                    browser_offer,
                                    signaled,
                                    change: Change::Camera(true),
                                    reply_tags,
                                });
                                s.same_peer_deadline =
                                    Some(Instant::now() + SAME_PEER_ANSWER_LIMIT);
                                s.same_peer_grace_until = None;
                            }
                            Err(error) => {
                                timeline.record("camera offer failed", error.to_string());
                                undo_change(Change::Camera(true), &mut s.local_video, control);
                            }
                        }
                    }
                    Ok(()) => {
                        control.send(CallUpdate::Camera(true));
                        tell_media_descriptions(
                            &s.remote,
                            &s.media_links,
                            MediaDescription::camera_line(
                                s.local_video
                                    .camera_mid()
                                    .unwrap_or_else(|| CAMERA_MID.to_owned()),
                                true,
                            ),
                            &mut s.media_description_request,
                            timeline,
                        );
                    }
                    Err(error) => {
                        drop_camera_preview(&mut s.local_video, control);
                        control.send(CallUpdate::Notice(notice_with_detail(
                            CAMERA_START_NOTICE,
                            error,
                        )));
                    }
                }
            } else if direct && (s.same_peer.is_some() || s.glare_resend.is_some()) {
                // Off is off at once; the offer that says so waits for the running change.
                s.camera_stop_untold = true;
                s.local_video.stop_camera();
                control.send(CallUpdate::Camera(false));
            } else if direct {
                s.local_video.stop_camera();
                match on_heap(|| {
                    offer_same_peer(
                        &s.current,
                        s.local_video.share_mid(),
                        &s.layout_plan,
                        s.layout,
                        s.direct_video_mid.as_deref().unwrap_or(CAMERA_MID),
                        false,
                        false,
                        s.local_video.share_live(),
                        &s.remote,
                        &s.links,
                        &s.media_leg_id,
                        &s.media_links,
                        &mut s.negotiator,
                        None,
                    )
                })
                .await
                {
                    Ok((browser_offer, signaled, reply_tags)) => {
                        timeline.record_sdp("local offer", &signaled.sdp);
                        s.same_peer = Some(SamePeerOffer {
                            browser_offer,
                            signaled,
                            change: Change::Camera(false),
                            reply_tags,
                        });
                        s.same_peer_deadline = Some(Instant::now() + SAME_PEER_ANSWER_LIMIT);
                        s.same_peer_grace_until = None;
                    }
                    Err(error) => {
                        timeline.record("camera offer failed", error.to_string());
                        control.send(CallUpdate::Camera(false));
                    }
                }
            } else {
                stop_mixer_camera(s, control, timeline);
            }
        }
        Some(CallCommand::SelectCamera(choice)) => {
            s.local_video.release_preview_camera();
            s.camera_choice = choice;
            select_camera(&mut s.local_video, &s.camera_choice, control).await;
            control.video.finish_camera_pick();
        }
        Some(CallCommand::SetVideoQuality(quality)) => {
            if let Err(error) = s
                .local_video
                .change_video_quality(quality, &s.camera_choice)
            {
                control.send(CallUpdate::Notice(notice_with_detail(
                    CAMERA_RESTART_NOTICE,
                    error,
                )));
            }
            if s.video.set_video_quality(quality) {
                send_receive_change(control, s.video.reselect(&s.roster));
            }
        }
        Some(CallCommand::StartPortalShare(kind)) => {
            super::own_board::stop(s);
            let direct = s.layout == Layout::OneToOne && s.negotiator.path() == MediaPath::Direct;
            if !s.remote_set {
                control.send(CallUpdate::Notice(NOT_CONNECTED_FOR_VIDEO.into()));
            } else if s.local_hold || s.direct_hold(control) {
                control.send(CallUpdate::Notice(ON_HOLD_NOTICE.into()));
            } else if portal_share_busy(
                s.share_pending.is_some(),
                s.local_video.pick_waiting_for_line(),
            ) {
                control.send(CallUpdate::Notice(SHARE_QUEUED_NOTICE.into()));
            } else if !s.local_video.sharing() && s.next.is_some() {
                s.portal_pending = Some(kind);
                control.send(CallUpdate::Notice(SHARE_QUEUED_NOTICE.into()));
            } else if direct
                && !s.local_video.sharing()
                && (s.same_peer.is_some() || s.glare_resend.is_some())
            {
                control.send(CallUpdate::Notice(CHANGE_RUNNING_NOTICE.into()));
            } else if direct
                && !s.local_video.sharing()
                && !s.local_video.has_share_line()
                && let Err(error) = attach_share_line(
                    &s.current.peer,
                    &s.factory,
                    &mut s.local_video,
                    &s.layout_plan,
                    s.direct_video_mid.as_deref(),
                )
            {
                control.send(CallUpdate::Notice(notice_with_detail(
                    SHARING_START_NOTICE,
                    error,
                )));
            } else if portal_share_needs_upgrade(
                direct,
                s.local_video.sharing(),
                video_possible(s.remote_set, s.layout, s.negotiator.path()),
                s.local_video.share_sending(),
            ) {
                if s.next.is_none() && s.negotiator.begin_conference_upgrade() {
                    let pending = on_heap(|| {
                        escalate(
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
                    })
                    .await;
                    s.next = pending.or(s.next.take());
                }
                if s.next.is_some() {
                    s.portal_pending = Some(kind);
                    control.send(CallUpdate::Notice(SHARE_QUEUED_NOTICE.into()));
                } else {
                    control.send(CallUpdate::Notice(NOT_CONNECTED_FOR_VIDEO.into()));
                }
            } else if let Err(error) = s.local_video.open_portal(kind, control.command_sender()) {
                control.send(CallUpdate::Notice(notice_with_detail(
                    SHARING_START_NOTICE,
                    error,
                )));
            }
        }
        Some(CallCommand::FinishPortalShare { source, generation }) => {
            if s.local_video.accept_portal(generation) {
                control.defer(CallCommand::StartShare(source));
            }
        }
        Some(CallCommand::AbandonPortalShare { generation }) => {
            if s.local_video.portal_is_open_for(generation) {
                s.local_video.stop_share();
                sync_share_software_audio(s, options, live, control, timeline);
            }
        }
        Some(CallCommand::StartShare(source)) => {
            super::own_board::stop(s);
            let direct = s.layout == Layout::OneToOne && s.negotiator.path() == MediaPath::Direct;
            if !s.remote_set {
                control.send(CallUpdate::Notice(NOT_CONNECTED_FOR_VIDEO.into()));
            } else if s.local_hold || s.direct_hold(control) {
                // A pick that never reached the line must not keep
                // capturing through the hold.
                if s.local_video.drop_unstarted_portal() {
                    s.share_pending = None;
                    sync_share_software_audio(s, options, live, control, timeline);
                }
                control.send(CallUpdate::Notice(ON_HOLD_NOTICE.into()));
            } else if s.next.is_some() {
                s.share_pending = Some(source);
                control.send(CallUpdate::Notice(SHARE_QUEUED_NOTICE.into()));
            } else if direct
                && s.local_video.share_sending()
                && !s.deferred_changes.contains(&Change::Share(false))
            {
                // While a stop waits, the running change may already withdraw this line.
                match s.local_video.start_share(&source) {
                    Ok(()) => announce_share(control, &source),
                    Err(error) => control.send(CallUpdate::Notice(notice_with_detail(
                        SHARING_START_NOTICE,
                        error,
                    ))),
                }
            } else if direct && (s.same_peer.is_some() || s.glare_resend.is_some()) {
                // The own camera is just going off for a share that needs it.
                if s.local_video.portal_awaiting_start() || source.camera.is_some() {
                    // The picked capture is already bound: keep the
                    // pick and start it once the change settles.
                    s.share_pending = Some(source);
                    control.send(CallUpdate::Notice(SHARE_QUEUED_NOTICE.into()));
                } else {
                    control.send(CallUpdate::Notice(CHANGE_RUNNING_NOTICE.into()));
                }
            } else if direct
                && !s.local_video.has_share_line()
                && let Err(error) = attach_share_line(
                    &s.current.peer,
                    &s.factory,
                    &mut s.local_video,
                    &s.layout_plan,
                    s.direct_video_mid.as_deref(),
                )
            {
                control.send(CallUpdate::Notice(notice_with_detail(
                    SHARING_START_NOTICE,
                    error,
                )));
            } else if direct {
                match s.local_video.start_share(&source) {
                    Ok(()) => {
                        announce_share(control, &source);
                        sync_share_software_audio(s, options, live, control, timeline);
                        match on_heap(|| {
                            offer_same_peer(
                                &s.current,
                                s.local_video.share_mid(),
                                &s.layout_plan,
                                s.layout,
                                s.direct_video_mid.as_deref().unwrap_or(CAMERA_MID),
                                false,
                                s.local_video.camera_on(),
                                true,
                                &s.remote,
                                &s.links,
                                &s.media_leg_id,
                                &s.media_links,
                                &mut s.negotiator,
                                None,
                            )
                        })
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
                                    change: Change::Share(true),
                                    reply_tags,
                                });
                                s.same_peer_deadline =
                                    Some(Instant::now() + SAME_PEER_ANSWER_LIMIT);
                                s.same_peer_grace_until = None;
                            }
                            Err(error) => {
                                timeline.record("share offer failed", error.to_string());
                                super::signaling_loop::undo_drive_change(
                                    s,
                                    options,
                                    live,
                                    control,
                                    timeline,
                                    Change::Share(true),
                                );
                            }
                        }
                    }
                    Err(error) => control.send(CallUpdate::Notice(notice_with_detail(
                        SHARING_START_NOTICE,
                        error,
                    ))),
                }
            } else if !video_possible(s.remote_set, s.layout, s.negotiator.path())
                || !s.local_video.share_sending()
            {
                if s.next.is_none() && s.negotiator.begin_conference_upgrade() {
                    let pending = on_heap(|| {
                        escalate(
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
                    })
                    .await;
                    s.next = pending.or(s.next.take());
                }
                if s.next.is_some() {
                    s.share_pending = Some(source);
                    control.send(CallUpdate::Notice(SHARE_QUEUED_NOTICE.into()));
                } else {
                    control.send(CallUpdate::Notice(NOT_CONNECTED_FOR_VIDEO.into()));
                }
            } else {
                let was_sharing = s.local_video.share_live();
                match s.local_video.start_share(&source) {
                    Ok(()) => {
                        if !was_sharing {
                            s.share_takeover.on_local_share_started(
                                s.roster.other_screen_sharers(
                                    &s.own_mri,
                                    &s.participant.endpoint_id,
                                    &s.participant.participant_id,
                                ),
                                s.content_share.as_ref(),
                                &s.own_mri,
                            );
                        }
                        announce_share(control, &source);
                        tell_mixer_share(s, timeline);
                        sync_share_software_audio(s, options, live, control, timeline);
                    }
                    Err(error) => control.send(CallUpdate::Notice(notice_with_detail(
                        SHARING_START_NOTICE,
                        error,
                    ))),
                }
            }
            // A pick that neither started nor waits in the queue has no
            // Stop button: stop its capture so share works again.
            if s.share_pending.is_none() && s.local_video.pick_waiting_for_line() {
                s.local_video.stop_share();
                sync_share_software_audio(s, options, live, control, timeline);
            }
        }
        Some(CallCommand::ShareLost(generation))
            if generation != s.local_video.share_generation() => {}
        Some(command @ (CallCommand::StopShare | CallCommand::ShareLost(_))) => {
            let lost = matches!(command, CallCommand::ShareLost(_));
            let direct = s.layout == Layout::OneToOne && s.negotiator.path() == MediaPath::Direct;
            s.share_pending = None;
            s.portal_pending = None;
            if s.local_video.drop_unstarted_portal() {
                sync_share_software_audio(s, options, live, control, timeline);
            } else if direct
                && s.same_peer.is_none()
                && s.local_video.share_live()
                && !s.local_video.share_sending()
                && s.glare_resend
                    .take_if(|retry| retry.change == Change::Share(true))
                    .is_some()
            {
                // The other side never took this start, so there is nothing to withdraw.
                stop_unanswered_share(&mut s.local_video);
                end_share(s, options, live, control, timeline, ShareEnd::Stop);
            } else if direct
                && s.local_video.sharing()
                && (s.same_peer.is_some() || s.glare_resend.is_some())
            {
                if lost {
                    lose_share_during_change(s, options, live, control, timeline);
                } else {
                    control.send(CallUpdate::Notice(CHANGE_RUNNING_NOTICE.into()));
                }
            } else if direct && s.local_video.sharing() {
                s.local_video.stop_share();
                end_share(s, options, live, control, timeline, ShareEnd::Stop);
                on_heap(|| offer_share_stop(s, timeline)).await;
            } else if s.local_video.sharing() {
                stop_mixer_share(s, options, live, control, timeline, ShareEnd::Stop);
                // The server moves this call to the mixer. If that fails, the direct peer still
                // has our line; a move that works clears this again.
                if s.layout == Layout::OneToOne
                    && s.next
                        .as_ref()
                        .is_some_and(|next| next.offered.is_none() && !next.recovery)
                {
                    s.deferred_changes.push(Change::Share(false));
                }
            }
        }
        Some(CallCommand::SetShareSound(on)) => {
            s.share_sound_wanted = on;
            sync_share_software_audio(s, options, live, control, timeline);
        }
        Some(CallCommand::PauseShare(paused)) => {
            if s.local_video.freeze_share(paused) {
                let detail = if paused { "paused" } else { "resumed" };
                timeline.record("screen share", detail);
                sync_share_software_audio(s, options, live, control, timeline);
            }
        }
        Some(CallCommand::RefreshShareSources) => {
            refresh_share_sources(control.updates(), options.video, true)
        }
        Some(CallCommand::ListShareSources) => {
            refresh_share_sources(control.updates(), options.video, false)
        }
        Some(CallCommand::RaiseHand(skin_tone)) => match on_heap(|| {
            s.remote
                .signaling
                .raise_hand(&s.remote.conversation, &s.remote.participant, skin_tone)
        })
        .await
        {
            Ok(receipt) => {
                s.own_hand = receipt.state_id;
                control.send(CallUpdate::OwnHand(Some(receipt.rank)));
            }
            Err(error) => {
                timeline.record("raise hand failed", error.to_string());
                control.send(CallUpdate::OwnHand(None));
                control.send(CallUpdate::Notice(RAISE_HAND_FAILED_NOTICE.into()));
            }
        },
        Some(CallCommand::LowerOwnHand) => {
            let state_ids: Vec<String> = s
                .roster
                .hand_of(&s.own_mri)
                .map(|hand| hand.state_id.clone())
                .or(s.own_hand.take())
                .into_iter()
                .collect();
            s.own_hand = None;
            control.send(CallUpdate::OwnHand(None));
            if !state_ids.is_empty()
                && let Err(error) = on_heap(|| {
                    s.remote.signaling.lower_hands(
                        &s.remote.conversation,
                        &s.remote.participant,
                        &state_ids,
                    )
                })
                .await
            {
                timeline.record("lower hand failed", error.to_string());
                control.send(CallUpdate::Notice(LOWER_HAND_FAILED_NOTICE.into()));
            }
        }
        Some(CallCommand::LowerHand { mri }) => {
            let state_ids: Vec<String> = s
                .roster
                .hand_of(&mri)
                .map(|hand| hand.state_id.clone())
                .into_iter()
                .collect();
            if !state_ids.is_empty()
                && let Err(error) = on_heap(|| {
                    s.remote.signaling.lower_hands(
                        &s.remote.conversation,
                        &s.remote.participant,
                        &state_ids,
                    )
                })
                .await
            {
                timeline.record("lower hand failed", error.to_string());
                control.send(CallUpdate::Notice(LOWER_THAT_HAND_FAILED_NOTICE.into()));
            }
        }
        Some(CallCommand::LowerAllHands) => {
            if let Err(error) = on_heap(|| {
                s.remote
                    .signaling
                    .lower_all_hands(&s.remote.conversation, &s.remote.participant)
            })
            .await
            {
                timeline.record("lower all hands failed", error.to_string());
                control.send(CallUpdate::Notice(LOWER_ALL_HANDS_FAILED_NOTICE.into()));
            }
        }
        Some(CallCommand::Admit { mri }) => {
            let result = on_heap(|| {
                s.remote.signaling.admit(
                    &s.remote.conversation,
                    &s.remote.participant,
                    target_of(&s.roster, &mri),
                    &s.links,
                )
            })
            .await;
            s.admit_notices.clicked(AdmitAsk::One);
            if result.is_err() {
                s.admit_notices.shown(Instant::now());
            }
            report_organizer_result(result, "admit", ADMIT_FAILED_NOTICE, control, timeline);
        }
        Some(CallCommand::AdmitAll) => {
            let mut result = Ok(202);
            for mri in s.roster.lobby_mris() {
                result = on_heap(|| {
                    s.remote.signaling.admit(
                        &s.remote.conversation,
                        &s.remote.participant,
                        target_of(&s.roster, &mri),
                        &s.links,
                    )
                })
                .await;
                if result.is_err() {
                    break;
                }
            }
            s.admit_notices.clicked(AdmitAsk::All);
            if result.is_err() {
                s.admit_notices.shown(Instant::now());
            }
            report_organizer_result(
                result,
                "admit all",
                ADMIT_ALL_FAILED_NOTICE,
                control,
                timeline,
            );
        }
        Some(CallCommand::Deny { mri }) => {
            let result = on_heap(|| {
                s.remote.signaling.remove_participant(
                    &s.remote.conversation,
                    &s.remote.participant,
                    target_of(&s.roster, &mri),
                    &s.links,
                )
            })
            .await;
            report_organizer_result(result, "deny", DENY_FAILED_NOTICE, control, timeline);
        }
        Some(CallCommand::RemoveParticipant { mri }) => {
            let result = on_heap(|| {
                s.remote.signaling.remove_participant(
                    &s.remote.conversation,
                    &s.remote.participant,
                    target_of(&s.roster, &mri),
                    &s.links,
                )
            })
            .await;
            report_organizer_result(
                result,
                "remove participant",
                REMOVE_PARTICIPANT_FAILED_NOTICE,
                control,
                timeline,
            );
        }
        Some(CallCommand::MuteParticipant { mri }) => {
            let result = on_heap(|| {
                s.remote.signaling.mute_participant(
                    &s.remote.conversation,
                    &s.remote.participant,
                    &mri,
                )
            })
            .await;
            report_organizer_result(
                result,
                "mute participant",
                MUTE_PARTICIPANT_FAILED_NOTICE,
                control,
                timeline,
            );
        }
        Some(CallCommand::RenameSelf(name)) => {
            let sequence_number = s.roster.name_sequence(&s.own_mri);
            let result = on_heap(|| {
                s.remote.signaling.rename_self(
                    &s.remote.conversation,
                    &s.remote.participant,
                    &name,
                    sequence_number,
                    &s.links,
                )
            })
            .await;
            s.rename_request = result.is_ok().then(|| RenameRequest {
                name,
                sent: std::time::Instant::now(),
            });
            report_organizer_result(result, "rename", RENAME_FAILED_NOTICE, control, timeline);
        }
        Some(CallCommand::StartMeeting) => {
            if !s.green_room.is_waiting() || s.green_room.is_starting() {
                return Ok(DriveStep::Stay);
            }
            let sequence = s.green_room.sequence();
            match on_heap(|| {
                s.remote.signaling.start_meeting(
                    &s.remote.conversation,
                    &s.remote.participant,
                    sequence,
                    &s.links,
                )
            })
            .await
            {
                Ok(operation) => {
                    s.green_room.start(operation, std::time::Instant::now());
                    control.send(CallUpdate::GreenRoom(s.green_room.clone()));
                }
                Err(error) => {
                    timeline.record("meeting start failed", error.to_string());
                    control.send(CallUpdate::Notice(START_MEETING_FAILED_NOTICE.into()));
                }
            }
        }
        Some(CallCommand::MuteAll) => {
            let others: Vec<String> = s
                .roster
                .members()
                .iter()
                .filter(|member| {
                    member.mri != s.own_mri
                        && !member.in_lobby
                        && !member.mri.starts_with(BOT_PREFIX)
                })
                .map(|member| member.mri.clone())
                .collect();
            let result = on_heap(|| {
                s.remote.signaling.mute_everyone(
                    &s.remote.conversation,
                    &s.remote.participant,
                    &others,
                )
            })
            .await;
            report_organizer_result(
                result,
                "mute all",
                MUTE_ALL_FAILED_NOTICE,
                control,
                timeline,
            );
        }
        Some(CallCommand::SetLock(locked)) => {
            let result = on_heap(|| {
                s.remote
                    .signaling
                    .set_lock(&s.remote.conversation, &s.remote.participant, locked)
            })
            .await;
            if result.is_ok() {
                s.capability.locked = locked;
                control.send(CallUpdate::Capability(s.capability));
            }
            report_organizer_result(
                result,
                "lock meeting",
                MEETING_LOCK_FAILED_NOTICE,
                control,
                timeline,
            );
        }
        Some(CallCommand::SetRole { mri, role }) => {
            let result = on_heap(|| {
                s.remote.signaling.change_role(
                    &s.remote.conversation,
                    &s.remote.participant,
                    &mri,
                    role,
                )
            })
            .await;
            report_organizer_result(
                result,
                "change role",
                CHANGE_ROLE_FAILED_NOTICE,
                control,
                timeline,
            );
        }
        Some(CallCommand::SetAttendeeModality {
            mri,
            modality,
            allowed,
        }) => {
            let limits = s
                .roster
                .entries()
                .into_iter()
                .find(|entry| entry.mri == mri)
                .map(|entry| entry.limits)
                .unwrap_or_default();
            let mut result = Ok(200);
            for step in modality_steps(modality, allowed, s.capability, &limits) {
                result = match step {
                    StateStep::Publish(state_type) => {
                        on_heap(|| {
                            s.remote.signaling.publish_attendee_state(
                                &s.remote.conversation,
                                &s.remote.participant,
                                state_type,
                                &mri,
                            )
                        })
                        .await
                    }
                    StateStep::Remove(state_id) => s
                        .remote
                        .signaling
                        .lower_hands(&s.remote.conversation, &s.remote.participant, &[state_id])
                        .await
                        .map(|()| 200),
                };
                if result.is_err() {
                    break;
                }
            }
            let notice = if modality == Modality::Mic {
                MIC_SETTING_FAILED_NOTICE
            } else {
                CAMERA_SETTING_FAILED_NOTICE
            };
            report_organizer_result(result, "attendee modality", notice, control, timeline);
        }
        Some(CallCommand::SetAttendeeRestrictions {
            mic_off,
            camera_off,
        }) => {
            let result = match &s.meeting_target {
                Some(target) => meeting_options::write(
                    &inner.session,
                    target,
                    &OptionWrite::restrictions(mic_off, camera_off),
                )
                .await
                .map(|()| 200),
                None => Err(Error::Signaling(
                    "no meeting coordinates for the options".into(),
                )),
            };
            if result.is_ok() {
                s.capability.attendee_mic_off = mic_off;
                s.capability.attendee_camera_off = camera_off;
                control.send(CallUpdate::Capability(s.capability));
            }
            report_organizer_result(
                result,
                "attendee restrictions",
                ATTENDEE_SETTINGS_FAILED_NOTICE,
                control,
                timeline,
            );
        }
        Some(CallCommand::Invite {
            callees,
            group_thread,
            room_code,
        }) => {
            let only_bot = callees.iter().all(|callee| callee.mri == TOGETHER_BOT_MRI);
            let thread = group_thread.or_else(|| s.meeting_chat.clone());
            let result = on_heap(|| {
                s.remote.signaling.add_participants(
                    &s.remote.conversation,
                    &s.remote.participant,
                    &callees,
                    thread.as_deref(),
                    s.meeting_target.as_ref(),
                    room_code,
                    &s.links,
                )
            })
            .await;
            if result.is_err() {
                let mris = callees.into_iter().map(|callee| callee.mri).collect();
                control.send(CallUpdate::InviteFailed(mris));
            }
            if only_bot && let Err(error) = &result {
                timeline.record("together mode bot", error.to_string());
                return Ok(DriveStep::Next);
            }
            report_organizer_result(
                result,
                "invite",
                INVITE_PERSON_FAILED_NOTICE,
                control,
                timeline,
            );
        }
        Some(CallCommand::Merge {
            callee,
            replaces,
            group_thread,
        }) => {
            let thread = group_thread.or_else(|| s.meeting_chat.clone());
            let invitee = Invitee {
                callee,
                participant_id: uuid::Uuid::new_v4().to_string(),
                replaces: Some(replaces),
            };
            let result = s
                .remote
                .signaling
                .add_invitees(
                    &s.remote.conversation,
                    &s.remote.participant,
                    &[invitee],
                    thread.as_deref(),
                    s.meeting_target.as_ref(),
                    None,
                    &s.links,
                )
                .await;
            match result {
                Ok(status) => {
                    timeline.record("merge calls", format!("status {status}"));
                    s.merge_pending = true;
                }
                Err(error) => {
                    timeline.record("merge calls failed", error.to_string());
                    control.send(CallUpdate::MergeResult { succeeded: false });
                }
            }
        }
        Some(CallCommand::BreakoutRooms(request)) => {
            let Some(target) = s.meeting_target.clone() else {
                control.send(CallUpdate::BreakoutRooms(Err(
                    "Only a meeting has breakout rooms".to_owned(),
                )));
                return Ok(DriveStep::Next);
            };
            let session = inner.session.clone();
            let updates = control.updates();
            tokio::spawn(async move {
                let rooms = breakout_rooms::run(&session, &target, &request).await;
                let rooms = rooms.map_err(|error| error.to_string());
                let _ = updates.send(CallUpdate::BreakoutRooms(rooms));
            });
        }
        Some(CallCommand::ManageBreakoutRooms) => {
            let (conversation, own) = (&s.remote.conversation, &s.remote.participant);
            let result = on_heap(|| s.remote.signaling.manage_rooms(conversation, own)).await;
            report_organizer_result(
                result,
                "manage breakout rooms",
                MANAGE_ROOMS_FAILED_NOTICE,
                control,
                timeline,
            );
        }
        Some(CallCommand::LoadMeetingOptions) => {
            let update = match &s.meeting_target {
                Some(target) => on_heap(|| meeting_options::fetch(&inner.session, target))
                    .await
                    .map_err(|error| error.to_string()),
                None => Err("This meeting has no options page".to_owned()),
            };
            control.send(CallUpdate::MeetingOptions(update));
        }
        Some(CallCommand::SaveMeetingOptions(writes)) => {
            let update = match &s.meeting_target {
                Some(target) => save_meeting_options(&inner.session, target, &writes).await,
                None => Err("This meeting has no options page".to_owned()),
            };
            if let Ok(options) = &update {
                let (mic_off, camera_off) = options.attendees_off();
                s.capability.attendee_mic_off = mic_off;
                s.capability.attendee_camera_off = camera_off;
                control.send(CallUpdate::Capability(s.capability));
            }
            control.send(CallUpdate::MeetingOptionsSaved(update));
        }
        Some(CallCommand::SetFacilitator {
            enabled,
            title,
            language,
        }) => {
            let outcome = match &s.meeting_target {
                Some(target) => {
                    on_heap(|| meeting_options::set_facilitator(&inner.session, target, enabled))
                        .await
                        .map_err(|error| error.to_string())
                }
                None => Err("This meeting has no Facilitator option".to_owned()),
            };
            match outcome {
                Ok(state) => {
                    control.send(CallUpdate::Facilitator(state));
                    if state
                        && !s.is_echo
                        && !s.recording_flow.wanted()
                        && !s.recording_status.transcribing()
                        && let Some(language) = language
                    {
                        start_recording_bot(
                            s,
                            RecordingKind::TranscriptOnly,
                            title,
                            language,
                            control,
                            timeline,
                        )
                        .await;
                    }
                }
                Err(error) => {
                    timeline.record("facilitator toggle failed", error);
                    control.send(CallUpdate::Notice(FACILITATOR_FAILED_NOTICE.into()));
                }
            }
        }
        Some(CallCommand::ChooseTogetherScene(url)) => {
            let message = select_scene_message(&url, s.together_messages + 1);
            let sent = tell_together_bot(s, &message);
            timeline.record("together mode scene", format!("sent {sent}"));
            if !sent {
                control.send(CallUpdate::TogetherScene(TogetherNews::SceneRefused));
            }
        }
        Some(CallCommand::TogetherForAll(on)) => {
            let (signaling, conversation, own) = (
                &s.remote.signaling,
                &s.remote.conversation,
                &s.remote.participant,
            );
            let (result, notice) = if on {
                (
                    on_heap(|| signaling.together_for_all(conversation, own)).await,
                    TOGETHER_FOR_ALL_FAILED_NOTICE,
                )
            } else {
                let stopped = on_heap(|| signaling.stop_together_for_all(conversation, own)).await;
                (stopped.map(|()| 200), STOP_TOGETHER_FOR_ALL_FAILED_NOTICE)
            };
            report_organizer_result(
                result,
                "together mode for everyone",
                notice,
                control,
                timeline,
            );
        }
        Some(CallCommand::Spotlight { mri }) => {
            let result = on_heap(|| {
                s.remote
                    .signaling
                    .spotlight(&s.remote.conversation, &s.remote.participant, &mri)
            })
            .await;
            report_organizer_result(
                result,
                "spotlight",
                SPOTLIGHT_FAILED_NOTICE,
                control,
                timeline,
            );
        }
        Some(CallCommand::StopSpotlight { mri }) => {
            let state_ids: Vec<String> = s
                .roster
                .spotlight_of(&mri)
                .map(|spotlight| spotlight.state_id.clone())
                .into_iter()
                .collect();
            if !state_ids.is_empty() {
                let result = on_heap(|| {
                    s.remote.signaling.lower_hands(
                        &s.remote.conversation,
                        &s.remote.participant,
                        &state_ids,
                    )
                })
                .await
                .map(|()| 200);
                report_organizer_result(
                    result,
                    "stop spotlight",
                    STOP_SPOTLIGHT_FAILED_NOTICE,
                    control,
                    timeline,
                );
            }
        }
        Some(CallCommand::SetCaptions(on)) => {
            s.caption_flow.want(on);
            if on {
                s.caption_deadline = Some(Instant::now() + CAPTION_START_LIMIT);
                control.send(CallUpdate::Captions(CaptionState::Starting));
            } else {
                s.caption_deadline = None;
                control.send(CallUpdate::Captions(CaptionState::Off));
            }
            run_bot_steps(
                BotJob::Captions,
                &mut s.caption_flow,
                &s.roster,
                &s.remote,
                &s.links,
                s.meeting_chat.as_deref(),
                &RecordingPlan::default(),
                &mut s.bot_pending,
                control,
                timeline,
            )
            .await;
            if s.caption_flow.on() {
                s.caption_deadline = None;
            }
        }
        Some(CallCommand::StartRecording {
            kind,
            title,
            language,
        }) => {
            if !s.is_echo {
                start_recording_bot(s, kind, title, language, control, timeline).await;
            }
        }
        Some(CallCommand::StopRecording { scope }) => {
            if !s.is_echo {
                s.recording_plan.scope = scope;
                s.recording_flow.stop();
                s.recording_deadline = None;
                on_heap(|| {
                    run_bot_steps(
                        BotJob::Recording,
                        &mut s.recording_flow,
                        &s.roster,
                        &s.remote,
                        &s.links,
                        s.meeting_chat.as_deref(),
                        &s.recording_plan,
                        &mut s.bot_pending,
                        control,
                        timeline,
                    )
                })
                .await;
            }
        }
        Some(CallCommand::SetCaptionLanguage(language)) => {
            if let Some(url) = s
                .roster
                .caption_bot()
                .and_then(|bot| bot.command_url.clone())
                && let Err(error) = on_heap(|| {
                    s.remote.signaling.caption_language_command(
                        &url,
                        &s.remote.participant,
                        &language,
                    )
                })
                .await
            {
                timeline.record("caption language failed", error.to_string());
                control.send(CallUpdate::Notice(CAPTION_LANGUAGE_FAILED_NOTICE.into()));
            }
        }
        // The second click of a double click, or Teams stopped asking before the click got here. A
        // consent sent now would cover the next recording without a question.
        Some(CallCommand::ConsentToRecording) if !s.consent.is_pending() => {}
        Some(CallCommand::ConsentToRecording) => {
            match on_heap(|| {
                s.remote.signaling.consent_to_recording(
                    &s.remote.conversation,
                    &s.remote.participant,
                    Consent::Give,
                )
            })
            .await
            {
                Ok(_) => {
                    s.recording_status.give_consent();
                    consent::accept(s, control, timeline);
                }
                Err(error) => {
                    timeline.record("recording consent failed", error.to_string());
                    control.send(CallUpdate::Notice(CONFIRM_RECORDING_FAILED_NOTICE.into()));
                }
            }
        }
        Some(CallCommand::HoldForSwitch) => {
            if s.is_meeting {
                s.meeting_hold.request(true);
                set_meeting_media_hold(s, true, options, live, control, timeline);
            } else {
                // `sync_direct_hold` sends the hold offer once `remote_set` and signaling is free.
                // `switch_held` keeps local isolation if that offer fails, is rejected, or times out.
                s.switch_held = true;
                s.hold_requested = Some(true);
                stop_direct_camera_for_hold(s, control);
                mic_start::silence_sent_audio(s, live, control);
                settle_direct_hold(s, control);
                settle_share_pause(s, control, timeline);
            }
            control.send(CallUpdate::HeldForSwitch);
        }
        Some(CallCommand::Hold(hold)) if s.is_meeting => {
            s.meeting_hold.request(hold);
            if hold {
                // Silence first. Resume waits for the corresponding mixer answer.
                set_meeting_media_hold(s, true, options, live, control, timeline);
            }
        }
        Some(CallCommand::Hold(hold)) => {
            let cleared_switch = !hold && s.switch_held;
            if cleared_switch {
                s.switch_held = false;
            }
            // A hold asked for this early stays requested until the other side has answered.
            if !s.remote_set && !hold {
                if cleared_switch || s.hold_requested == Some(true) {
                    s.hold_requested = None;
                    mic_start::silence_sent_audio(s, live, control);
                    settle_direct_hold(s, control);
                    settle_share_pause(s, control, timeline);
                }
                return Ok(DriveStep::Next);
            }
            if cleared_switch && !s.local_hold && !s.hold_asked() {
                s.hold_requested = None;
                mic_start::silence_sent_audio(s, live, control);
                settle_direct_hold(s, control);
                settle_share_pause(s, control, timeline);
                return Ok(DriveStep::Next);
            }
            // `sync_direct_hold` sends it. Before that the call loop silences sound and screen.
            s.hold_requested = Some(hold);
            if hold {
                stop_direct_camera_for_hold(s, control);
            }
        }
        Some(CallCommand::Transfer { target, replaces }) => {
            let Some(url) = s.media_links.get("transfer").cloned() else {
                control.send(CallUpdate::TransferResult { succeeded: false });
                control.send(CallUpdate::Notice(TRANSFER_NOT_ALLOWED_NOTICE.into()));
                return Ok(DriveStep::Next);
            };
            let transfer_target = TransferTarget {
                mri: &target.mri,
                replaces: replaces.as_ref(),
            };
            match on_heap(|| {
                s.remote
                    .signaling
                    .transfer(&url, &s.remote.participant, transfer_target, &s.links)
            })
            .await
            {
                Ok(()) => control.send(CallUpdate::Notice(notice_with_detail(
                    TRANSFERRING_NOTICE,
                    target.display_name,
                ))),
                Err(error) => {
                    timeline.record("transfer failed", error.to_string());
                    control.send(CallUpdate::TransferResult { succeeded: false });
                    control.send(CallUpdate::Notice(TRANSFER_CALL_FAILED_NOTICE.into()));
                }
            }
        }
        Some(CallCommand::OpenWhiteboard { title }) => {
            let Some(target) = s.meeting_target.clone() else {
                control.send(CallUpdate::Notice(WHITEBOARDS_MEETINGS_ONLY_NOTICE.into()));
                return Ok(DriveStep::Next);
            };
            let session = inner.session.clone();
            let updates = control.updates();
            tokio::spawn(async move {
                let update = match whiteboard::fetch_board(&session, &target, &title).await {
                    Ok(board) => CallUpdate::WhiteboardUrl(board.url),
                    Err(_) => CallUpdate::Notice(WHITEBOARD_OPEN_FAILED_NOTICE.into()),
                };
                let _ = updates.send(update);
            });
        }
        Some(CallCommand::ShareBoard { title }) => {
            if s.local_video.share_live() {
                stop_mixer_share(s, options, live, control, timeline, ShareEnd::Stop);
            }
            let board = OnStage::Board { title };
            super::own_board::start(s, inner.session.clone(), board, control);
        }
        Some(CallCommand::ShareApp(app)) => {
            if s.local_video.share_live() {
                stop_mixer_share(s, options, live, control, timeline, ShareEnd::Stop);
            }
            super::own_board::start(s, inner.session.clone(), OnStage::App(app), control);
        }
        Some(CallCommand::BoardAddress(address)) => super::own_board::change_address(s, address),
        Some(CallCommand::StopBoard) => super::own_board::stop(s),
        Some(CallCommand::SetBackground(choice)) => {
            apply_background(choice, &s.local_video, control, timeline)
        }
        Some(CallCommand::SetIncomingVideo(enabled)) => {
            s.video.set_incoming_enabled(enabled);
            if let (Some(mid), Some(mri)) = (&s.direct_video_mid, &s.peer_mri) {
                let key = VideoKey::Person(mri.clone());
                control.video.forget(&key);
                s.video.router().set(mid, enabled.then_some(key));
            }
            send_receive_change(control, s.video.reselect(&s.roster));
            control.send(CallUpdate::IncomingVideo(enabled));
        }
        Some(CallCommand::SetVideoWants(wants)) => {
            let sees_scene = (wants.iter())
                .any(|want| [TOGETHER_BOT_MRI, TOGETHER_PANORAMA].contains(&want.mri.as_str()));
            if s.video.set_wants(wants) {
                send_receive_change(control, s.video.reselect(&s.roster));
            }
            if sees_scene && s.seat_plan.is_empty() {
                ask_for_seats(s);
            }
        }
        Some(CallCommand::SetShareMotion(on)) => s.local_video.set_motion(on),
        Some(CallCommand::SetPresenterMode(mode)) => s.local_video.set_presenter_mode(mode),
        Some(CallCommand::SetCameraEffects(effects)) => s.local_video.set_effects(effects),
        Some(CallCommand::SendReaction(reaction, skin_tone)) => {
            if let Err(error) = on_heap(|| {
                s.remote.signaling.send_reaction(
                    &s.remote.conversation,
                    &s.remote.participant,
                    reaction,
                    skin_tone,
                )
            })
            .await
            {
                timeline.record("reaction failed", error.to_string());
                control.send(CallUpdate::Notice(REACTION_FAILED_NOTICE.into()));
            }
        }
        Some(CallCommand::MeetingTimer(action)) => {
            if !s.is_meeting {
                return Ok(DriveStep::Stay);
            }
            let Some(next) = meeting_timer::apply_action(
                s.meeting_timer.current(),
                action,
                s.meeting_timer.next_sequence(),
                meeting_timer::now_epoch_ms(),
            ) else {
                return Ok(DriveStep::Stay);
            };
            match on_heap(|| {
                s.remote.signaling.update_meeting_timer(
                    &s.remote.conversation,
                    &s.remote.participant,
                    &next,
                    &s.links,
                )
            })
            .await
            {
                Ok(operation_id) => {
                    s.meeting_timer.record_local(operation_id, next.clone());
                    control.send(CallUpdate::MeetingTimer(next));
                }
                Err(error) => {
                    timeline.record("meeting timer failed", error.to_string());
                    control.send(CallUpdate::Notice(MEETING_TIMER_FAILED_NOTICE.into()));
                }
            }
        }
        Some(CallCommand::ListenTo(group)) => {
            let before = s.interpretation.chosen().map(|group| group.id.clone());
            let Some(target) = group.as_ref().or(before.as_ref()).cloned() else {
                return Ok(DriveStep::Stay);
            };
            if group == before {
                return Ok(DriveStep::Stay);
            }
            match on_heap(|| {
                s.remote.signaling.change_language_group(
                    &s.remote.conversation,
                    &s.remote.participant,
                    &target,
                    group.is_none(),
                    &s.links,
                )
            })
            .await
            {
                Ok(operation) => {
                    s.group_request = Some(GroupRequest {
                        operation,
                        before,
                        sent: std::time::Instant::now(),
                    });
                    s.interpretation.choose(group);
                    control.send(CallUpdate::Interpretation(s.interpretation.clone()));
                }
                Err(error) => {
                    timeline.record("language group failed", error.to_string());
                    control.send(CallUpdate::Notice(LISTEN_TO_FAILED_NOTICE.into()));
                }
            }
        }
        Some(CallCommand::EndMeeting) => {
            silence_for_hold(true, true, live.audio.as_ref(), s.software_audio.as_ref());
            control.command_done();
            on_heap(|| {
                stop_local_publish(
                    &mut s.local_video,
                    &s.remote,
                    &s.media_links,
                    &mut s.media_description_request,
                    control,
                    timeline,
                )
            })
            .await;
            if s.is_meeting {
                match on_heap(|| {
                    s.remote
                        .signaling
                        .end_for_all(&s.remote.conversation, &s.remote.participant)
                })
                .await
                {
                    Ok(()) => {
                        live.skip_leave = true;
                        report.left_cleanly = true;
                    }
                    Err(error) => timeline.record("end meeting failed", error.to_string()),
                }
            }
            advance(state, CallSignal::LocalLeave, control);
            return Ok(DriveStep::Stop);
        }
        Some(CallCommand::Hangup) | None => {
            return Ok(hangup(s, live, control, timeline, state).await);
        }
    }

    Ok(DriveStep::Stay)
}

pub(super) async fn hangup(
    s: &mut DriveState,
    live: &mut Live,
    control: &mut CallControl,
    timeline: &Timeline,
    state: &mut CallState,
) -> DriveStep {
    // The window closes now, so nobody may hear the user during the steps below.
    silence_for_hold(true, true, live.audio.as_ref(), s.software_audio.as_ref());
    control.command_done();
    // Stop publishing before leave so remotes do not keep a frozen camera tile.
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
    DriveStep::Stop
}
