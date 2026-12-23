use std::sync::Arc;

use tokio::sync::Mutex;

use super::setup::{DriveState, DriveStep};
use super::*;

pub(super) fn reconcile_share_takeover(
    s: &mut DriveState,
    options: &CallOptions,
    live: &Live,
    control: &mut CallControl,
    timeline: &Timeline,
) {
    let conference_share_live = s.layout == Layout::Conference && s.local_video.share_live();
    let held = s.local_hold || s.hold_asked();
    if let Some(reason) = s.share_takeover.on_roster_update(
        &s.roster,
        &s.own_mri,
        &s.participant.endpoint_id,
        &s.participant.participant_id,
        conference_share_live,
        held,
    ) {
        timeline.record("screen share", reason.summary());
        commands::stop_mixer_share(s, options, live, control, timeline);
        send_receive_change(control, s.video.reselect(&s.roster));
        return;
    }
    if !held
        && let Some(deferred_content) = s.share_takeover.take_deferred_content_share()
        && conference_share_live
        && s.share_takeover.on_content_share_update(
            Some(&deferred_content),
            &s.own_mri,
            true,
            false,
        )
    {
        timeline.record(
            "screen share",
            ShareStolenReason::RemoteContentShare.summary(),
        );
        commands::stop_mixer_share(s, options, live, control, timeline);
    }
}

pub(super) fn report_stopped_share(
    s: &mut DriveState,
    options: &CallOptions,
    live: &Live,
    control: &CallControl,
    timeline: &Timeline,
    notice: String,
) {
    sync_software_audio(
        &s.factory,
        options,
        &s.input,
        s.muted || s.local_hold,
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
    clear_share(control);
    control.send(CallUpdate::Notice(notice));
}

#[allow(unused_variables, unreachable_code, clippy::too_many_arguments)]
pub(super) async fn promote_escalation(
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
    let possible = video_possible(s.remote_set, s.layout, s.negotiator.path());
    // Whatever stopped the preview also turned the button off: drop the queued start.
    s.start_camera_pending =
        queued_camera_holds(s.start_camera_pending, s.local_video.camera_previewing());
    let start_camera = camera_may_start(s.start_camera_pending, s.next.is_some(), possible);
    // A successful escalation clears deferred changes. On failure the direct peer still needs the stop.
    let another_offer_pending =
        s.next.is_some() || s.same_peer.is_some() || s.glare_resend.is_some();
    let retry_dispatch = s
        .share_stop_dispatch_retry
        .is_some_and(|at| at <= Instant::now());
    if s.local_video.sharing() {
        s.deferred_changes
            .retain(|change| *change != Change::Share(false));
        s.share_stop_dispatch_retry = None;
    } else if s.negotiator.path() == MediaPath::Direct
        && !start_camera
        && !another_offer_pending
        && (retry_dispatch || s.deferred_changes.contains(&Change::Share(false)))
        && !control.camera_start_waits()
    {
        take_share_stop_retry(&mut s.deferred_changes, false);
        s.share_stop_dispatch_retry = None;
        match commands::try_offer_share_stop(s, timeline, Some(control)).await {
            Ok(()) => {}
            Err(Error::Cancelled) if control.end_meeting_next() => return Ok(DriveStep::Stay),
            Err(Error::Cancelled) => {
                return Ok(commands::hangup(s, live, control, timeline, state).await);
            }
            Err(error) => {
                timeline.record("share offer failed", error.to_string());
                if !retry_dispatch {
                    // Only a failed dispatch gets a second attempt.
                    s.share_stop_dispatch_retry = Some(Instant::now() + SHARE_STOP_RETRY_DELAY);
                }
            }
        }
    }
    if start_camera {
        s.start_camera_pending = false;
        control.defer(CallCommand::SetCamera(true));
    }
    if share_may_start(
        s.share_pending.is_some(),
        s.next.is_some(),
        s.same_peer.is_some() || s.glare_resend.is_some(),
        possible,
    ) && let Some(source) = s.share_pending.take()
    {
        control.defer(CallCommand::StartShare(source));
    }
    if camera_may_start(s.portal_pending.is_some(), s.next.is_some(), possible)
        && let Some(kind) = s.portal_pending.take()
    {
        control.defer(CallCommand::StartPortalShare(kind));
    }
    if let Some(pending) = &s.next
        && pending.connected
        && (pending.offered.is_some() || pending.retargeted)
        && (!pending.recovery || pending.session.connected())
    {
        // Both event queues can be ready in the same select! turn. The original's
        // Connected notification may still be queued when the replacement wins.
        if pending.recovery {
            if s.current.connected() {
                original_recovered(s, timeline, control, state);
                return Ok(DriveStep::Next);
            }
            if s.reconnect_deadline.is_some_and(|at| at <= Instant::now()) {
                let detail = "media recovery timed out";
                timeline.record("callback recovery", detail);
                inner.record_recovery(detail);
                return media_ticks::on_reconnect_timeout(
                    s, inner, options, timeline, recording, live, control, state, report,
                )
                .await;
            }
        }
        let pending = s.next.take().expect("connected peer ready for promotion");
        timeline.record(
            "escalation",
            "new peer connection connected, old one dropped",
        );
        s.deferred_changes.clear();
        s.share_stop_dispatch_retry = None;
        s.negotiator.escalation_done();
        if s.is_meeting && s.local_hold {
            // Confirm the latest request on the replacement leg.
            s.meeting_hold.on_new_peer();
        }
        // New mixer leg starts sequence numbers from 1 and has not heard our send capabilities yet.
        s.send_requests = RequestFilter::default();
        s.send_capabilities = SendCapabilityReporter::default();
        if let Some(mid) = s.remote_direct_share.take() {
            s.video.router().set(&mid, None);
            control.send(CallUpdate::ScreenShare(None));
        }
        // Detach local senders before closing: otherwise peer.close can hang
        // while the camera/share capture threads still feed the old track.
        s.local_video.clear_lines();
        s.media_description_request.reset_leg();
        replace_leg_media_links(&mut s.media_links, &pending.leg_links);
        if let (Some(sdp), Some(media)) = (&pending.recovery_answer, &pending.offered) {
            negotiate_video(
                &mut s.video,
                &s.signaling,
                control,
                timeline,
                sdp,
                media,
                true,
                &s.media_links,
                &s.roster,
            );
        }
        let leg_names = pending
            .leg_links
            .keys()
            .cloned()
            .collect::<Vec<_>>()
            .join(",");
        timeline.record(
            "leg links",
            if leg_names.is_empty() {
                "none".to_owned()
            } else {
                leg_names
            },
        );
        if let Some(url) = s.media_links.get("callLeg").cloned()
            && s.keep_alive_link.as_deref() != Some(url.as_str())
        {
            s.keep_alive_link = Some(url.clone());
            remember_call_leg(live, Some(&url));
        }
        if let Some(track) = pending.remote_audio {
            track.set_enabled(s.playout_enabled());
            s.remote_audio = Some(track.clone());
            if options.record_remote {
                live.record_tasks.push(tokio::spawn(record_track(
                    track,
                    recording.clone(),
                    options.tone_hz,
                )));
            }
        }
        let old = std::mem::replace(&mut s.current, pending.session);
        old.peer.close();
        s.restart_requested = false;
        s.restart_attempted = false;
        s.restart_at = None;
        s.reconnect_deadline = None;
        if s.callee_gate.media_connected() {
            advance(state, CallSignal::MediaConnected, control);
        }
        if let Some(audio) = &s.software_audio
            && let Err(error) = swap_audio_track(&s.current.peer, &audio.track)
        {
            timeline.record("computer sound not carried over", error.to_string());
        }
        // A microphone that is not live yet starts in `settle_microphone`, with this new peer.
        if s.remote_audio.is_some()
            && s.playout_enabled()
            && (s.software_audio.is_some() || !s.mic.pending())
        {
            sync_software_audio(
                &s.factory,
                options,
                &s.input,
                s.muted || s.local_hold,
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
        } else if s.software_audio.is_none()
            && let Err(error) = swap_audio_track(&s.current.peer, &s.track)
        {
            timeline.record("microphone track not carried over", error.to_string());
        }
        s.offered = pending.offered;
        let answered = pending.answered;
        if let Some(mid) = s.direct_video_mid.take() {
            s.video.router().set(&mid, None);
        }
        let was_conference = s.layout == Layout::Conference;
        if let Some(media) = &s.offered {
            s.layout = Layout::Conference;
            s.layout_plan = media.plan.clone();
            if let Err(error) = s.local_video.set_lines(media.video.clone()) {
                timeline.record("video lines not attached", error.to_string());
            }
            if s.share_carry != ShareCarry::Idle {
                stop_carried_share(s, options, live, control, timeline);
            }
            tell_bound_camera(
                &s.remote,
                &s.media_links,
                &s.local_video,
                &mut s.media_description_request,
                timeline,
            );
            if !was_conference && s.local_video.share_live() {
                s.share_takeover.on_local_share_started(
                    s.roster.other_screen_sharers(
                        &s.own_mri,
                        &s.participant.endpoint_id,
                        &s.participant.participant_id,
                    ),
                    s.content_share.as_ref(),
                    &s.own_mri,
                );
            } else {
                s.share_takeover.on_new_media_leg();
            }
            commands::tell_bound_mixer_share(s, timeline);
        } else if let Some(answered) = answered {
            // Server escalation answered on a new peer: drop the old peer's
            // senders and bind the camera/share lines that stayed alive there.
            s.layout = Layout::Conference;
            s.layout_plan = answered.remote.plan();
            match video_lines_from_answer(&s.current.peer, &answered) {
                Some(mut lines) => {
                    s.share_carry = if s.local_video.share_live()
                        && !lines.share.as_ref().is_some_and(line_sends)
                    {
                        lines.share = None;
                        s.share_carry.lost_line(Instant::now())
                    } else {
                        ShareCarry::Idle
                    };
                    if let Err(error) = s.local_video.set_lines(lines) {
                        timeline.record("video lines not attached", error.to_string());
                    }
                }
                None => {
                    s.local_video.clear_lines();
                    timeline.record(
                        "video lines not attached",
                        "no transceiver for the answered camera line",
                    );
                    if s.local_video.share_live() {
                        s.share_carry = s.share_carry.lost_line(Instant::now());
                    }
                }
            }
            negotiate_video_lines(
                &mut s.video,
                &s.signaling,
                control,
                timeline,
                &answered.offer_sdp,
                &answered.remote.lines,
                true,
                &s.media_links,
                &s.roster,
            );
            tell_bound_camera(
                &s.remote,
                &s.media_links,
                &s.local_video,
                &mut s.media_description_request,
                timeline,
            );
            if !was_conference && s.local_video.share_live() {
                s.share_takeover.on_local_share_started(
                    s.roster.other_screen_sharers(
                        &s.own_mri,
                        &s.participant.endpoint_id,
                        &s.participant.participant_id,
                    ),
                    s.content_share.as_ref(),
                    &s.own_mri,
                );
            } else {
                s.share_takeover.on_new_media_leg();
            }
            commands::tell_bound_mixer_share(s, timeline);
        } else {
            s.local_video.clear_lines();
        }
        s.remote_set = true;
        if s.layout == Layout::OneToOne && s.negotiator.begin_conference_upgrade() {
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
                drop_local_media(&mut s.local_video, control);
            }
            s.next = pending.or(s.next.take());
        }
    }

    Ok(DriveStep::Stay)
}

#[allow(unused_variables, unreachable_code, clippy::too_many_arguments)]
pub(super) async fn on_callback(
    s: &mut DriveState,
    inner: &Inner,
    options: &CallOptions,
    timeline: &Timeline,
    recording: &Arc<Mutex<Recording>>,
    live: &mut Live,
    control: &mut CallControl,
    state: &mut CallState,
    report: &mut CallReport,
    incoming: Incoming,
    recovery: &mut recovery::Recovery,
) -> Result<DriveStep> {
    let (event, path, snapshot) = match incoming {
        Incoming::Push(callback) => (handle_callback(&callback, timeline), callback.path, false),
        Incoming::Snapshot(body) => (Ok(CallEvent::RosterUpdate(body)), String::new(), true),
    };
    match event {
        Ok(CallEvent::Acceptance(acceptance)) => {
            if !acceptance.from_mixer
                && let Some(accepted_by) = &acceptance.accepted_by
                && s.roster.apply(&direct_roster(&[
                    (s.own_mri.as_str(), s.participant.display_name.as_str()),
                    (accepted_by.mri.as_str(), accepted_by.display_name.as_str()),
                ]))
            {
                control.send(CallUpdate::Roster(s.roster.entries()));
            }
            if !acceptance.from_mixer && s.callee_gate.callee_joined() {
                advance(state, CallSignal::MediaConnected, control);
            }
            let action = s
                .negotiator
                .on_acceptance(acceptance.from_mixer, s.layout == Layout::OneToOne);
            match action {
                MediaAction::ApplyAnswer | MediaAction::ApplyAnswerThenEscalate => {
                    let Some(media) = s.offered.as_ref() else {
                        return Ok(DriveStep::Next);
                    };
                    dump_sdp(options, "3-teams-answer.sdp", &acceptance.sdp);
                    if let Ok(answer) =
                        to_browser_answer(&acceptance.sdp, &media.signaled, &media.browser_offer)
                    {
                        dump_sdp(options, "4-browser-answer.sdp", &answer);
                    }
                    apply_answer(
                        &s.current.peer,
                        &acceptance.sdp,
                        &media.signaled,
                        &media.browser_offer,
                    )
                    .await
                    .inspect_err(|error| timeline.record("answer rejected", error.to_string()))?;
                    s.remote_set = true;
                    s.media_links.extend(acceptance.links.clone());
                    if s.layout == Layout::Conference {
                        negotiate_video(
                            &mut s.video,
                            &s.signaling,
                            control,
                            timeline,
                            &acceptance.sdp,
                            media,
                            acceptance.from_mixer,
                            &s.media_links,
                            &s.roster,
                        );
                    }
                    if let Some(link) = acceptance.links.get("replacement")
                        && s.sent_replacement
                            .as_ref()
                            .is_none_or(|sent| sent.participant_id.is_none())
                    {
                        let replacement = Replacement::of_call(link.clone());
                        s.sent_replacement = Some(replacement.clone());
                        control.send(CallUpdate::ReplacementLink(replacement));
                    }
                    if !s.callee_gate.is_waiting() {
                        s.outgoing_deadline = None;
                    }
                    let directions: Vec<String> = s
                        .current
                        .peer
                        .transceivers()
                        .iter()
                        .map(|transceiver| format!("{:?}", transceiver.current_direction()))
                        .collect();
                    timeline.record(
                        "setRemoteDescription",
                        format!("answer applied, directions {}", directions.join(",")),
                    );
                    if acceptance.in_lobby() {
                        s.lobby = true;
                        control.send(CallUpdate::Lobby(true));
                    }
                    s.keep_alive_link = acceptance.links.get("callLeg").cloned();
                    remember_call_leg(live, s.keep_alive_link.as_deref());
                    s.keep_alive_seconds = acceptance.keep_alive_seconds;
                    s.keep_alive_at =
                        Some(Instant::now() + keep_alive_period(s.keep_alive_seconds));
                    if action == MediaAction::ApplyAnswerThenEscalate {
                        let pending = escalate(
                            &s.factory,
                            &s.grant,
                            options,
                            outgoing_track(s.software_audio.as_ref(), &s.track),
                            &s.remote,
                            &s.links,
                            &s.media_leg_id,
                            &acceptance.links,
                            &mut s.negotiator,
                            live,
                            timeline,
                        )
                        .await;
                        s.next = pending.or(s.next.take());
                    }
                    let remote = s.remote.clone();
                    let links = s.links.clone();
                    let thread_id = s.echo_thread.clone();
                    let echo_add_tx = s.echo_add_tx.clone();
                    if s.is_echo {
                        s.echo_add_pending = true;
                    }
                    let is_echo = s.is_echo;
                    tokio::spawn(async move {
                        if is_echo {
                            let result = remote
                                .signaling
                                .add_echo_bot(
                                    &remote.conversation,
                                    &remote.participant,
                                    thread_id.as_deref(),
                                    &links,
                                )
                                .await;
                            let ok = result.is_ok();
                            let _ = echo_add_tx.send(result);
                            if !ok {
                                return;
                            }
                        }
                        let _ = remote
                            .signaling
                            .update_endpoint_metadata(&remote.conversation, &remote.participant)
                            .await;
                    });
                }
                MediaAction::Escalate => {
                    defer_share_stop_resend(&mut s.glare_resend, &mut s.deferred_changes);
                    if !s.local_video.has_share_line()
                        && s.same_peer
                            .take_if(|offer| offer.change == Change::Share(false))
                            .is_some()
                    {
                        // The share line has ended here. Hold the stop back during the
                        // upgrade: the direct peer needs it only when the upgrade fails.
                        s.same_peer_deadline = None;
                        s.same_peer_grace_until = None;
                        s.negotiator.same_peer_offer_failed();
                        rollback_offer(&s.current.peer).await;
                        s.deferred_changes.push(Change::Share(false));
                    }
                    let pending = escalate(
                        &s.factory,
                        &s.grant,
                        options,
                        outgoing_track(s.software_audio.as_ref(), &s.track),
                        &s.remote,
                        &s.links,
                        &s.media_leg_id,
                        &acceptance.links,
                        &mut s.negotiator,
                        live,
                        timeline,
                    )
                    .await;
                    s.next = pending.or(s.next.take());
                }
                _ => {}
            }
        }
        Ok(CallEvent::MediaAnswer(answer))
            if !s.remote_set
                && !answer.from_mixer
                && s.same_peer.is_none()
                && s.next.is_none()
                && s.outgoing_deadline.is_some() =>
        {
            timeline.record(
                "provisional answer",
                if answer.no_ring_back {
                    "no ringback"
                } else {
                    "ringing"
                },
            );
            s.outgoing_deadline = Some(Instant::now() + OUTGOING_TIMEOUT);
            if !answer.no_ring_back {
                control.send(CallUpdate::Progress(Progress::Ringing));
            }
        }
        Ok(CallEvent::MediaAnswer(answer))
            if s.glare_resend.as_ref().is_some_and(|resend| {
                !resend.reply_tags.is_empty() && answers_offer(&path, &resend.reply_tags)
            }) =>
        {
            if let Some(url) = answer.links.get("mediaAcknowledgement") {
                let _ = s
                    .remote
                    .signaling
                    .post_empty("POST mediaAcknowledgement", url)
                    .await;
            }
            if answer.from_mixer {
                s.negotiator.note_mixer_path();
            }
            if let Some(resend) = s.glare_resend.as_mut() {
                resend.at = Instant::now();
            }
        }
        Ok(CallEvent::MediaAnswer(answer)) => {
            let belongs = s
                .same_peer
                .as_ref()
                .is_some_and(|pending| answers_offer(&path, &pending.reply_tags))
                || s.next
                    .as_ref()
                    .is_some_and(|pending| answers_offer(&path, &pending.reply_tags));
            if (s.same_peer.is_some() || s.next.is_some()) && !belongs {
                timeline.record(
                    "media answer ignored",
                    "it answers an offer that is no longer pending",
                );
                if let Some(url) = answer.links.get("mediaAcknowledgement") {
                    let _ = s
                        .remote
                        .signaling
                        .post_empty("POST mediaAcknowledgement", url)
                        .await;
                }
                return Ok(DriveStep::Next);
            }
            let action = s.negotiator.on_media_answer();
            if action == MediaAction::Ignore
                && let Some(url) = answer.links.get("mediaAcknowledgement")
            {
                let _ = s
                    .remote
                    .signaling
                    .post_empty("POST mediaAcknowledgement", url)
                    .await;
            }
            if action == MediaAction::ApplyOnSamePeer
                && let Some(pending) = s.same_peer.take()
            {
                s.same_peer_deadline = None;
                s.same_peer_grace_until = None;
                let applied = if matches!(pending.change, Change::Hold { .. } | Change::Resume)
                    || (matches!(pending.change, Change::IceRestart | Change::Share(false))
                        && s.signaling_hold())
                {
                    apply_hold_answer(
                        &s.current.peer,
                        &answer.sdp,
                        &pending.signaled,
                        &pending.browser_offer,
                        &pending.change,
                        (s.layout == Layout::OneToOne)
                            .then_some(s.direct_video_mid.as_deref().unwrap_or(CAMERA_MID)),
                        &mut s.current.held_camera_mid,
                    )
                    .await
                } else {
                    apply_answer(
                        &s.current.peer,
                        &answer.sdp,
                        &pending.signaled,
                        &pending.browser_offer,
                    )
                    .await
                };
                match applied {
                    Ok(()) => {
                        let share_error = finish_share_answer(
                            &mut s.local_video,
                            &pending.change,
                            answer.from_mixer,
                            timeline,
                        );
                        let share_stopped = share_error.is_some();
                        if let Some(notice) = share_error {
                            report_stopped_share(s, options, live, control, timeline, notice);
                        }
                        if let Some(url) = answer.links.get("mediaAcknowledgement") {
                            let _ = s
                                .remote
                                .signaling
                                .post_empty("POST mediaAcknowledgement", url)
                                .await;
                        }
                        for line in &pending.signaled.lines {
                            if line.role == LineRole::ScreenShare {
                                for mid in &line.browser_mids {
                                    remember_share_mid(&mut s.layout_plan, mid);
                                }
                            }
                        }
                        if !answer.from_mixer {
                            s.local_video.forget_stopped_share_line();
                        }
                        match pending.change {
                            Change::Hold { .. } | Change::Resume if s.is_meeting => {
                                let held = matches!(pending.change, Change::Hold { .. });
                                if s.meeting_hold.answered(held) && !control.switch_hold_waits() {
                                    commands::set_meeting_media_hold(
                                        s, false, options, live, control, timeline,
                                    );
                                }
                            }
                            Change::Hold { .. } | Change::Resume => {
                                s.local_hold = matches!(pending.change, Change::Hold { .. });
                                // A mute that came while the answer was on its way counts.
                                mic_start::silence_sent_audio(s, live, control);
                                control.send(CallUpdate::Hold(HoldState::from_flags(
                                    s.local_hold,
                                    s.remote_hold,
                                )));
                            }
                            Change::Camera(on) => control.send(CallUpdate::Camera(on)),
                            Change::Share(_) | Change::IceRestart => {}
                        }
                        if share_stopped && !answer.from_mixer && s.local_video.share_sending() {
                            commands::offer_share_stop(s, timeline).await;
                        }
                        if answer.from_mixer {
                            s.media_links.extend(answer.links.clone());
                            if share_stopped {
                                commands::tell_mixer_share(s, timeline);
                            }
                            if pending.change == Change::IceRestart {
                                return Ok(DriveStep::Stay);
                            }
                            let wants_video = !s.local_hold
                                && (s.local_video.camera_on() || s.local_video.share_live());
                            let upgrade = wants_video
                                && (s.negotiator.escalate_after_mixer_answer()
                                    || (s.layout == Layout::OneToOne
                                        && s.next.is_none()
                                        && s.negotiator.begin_conference_upgrade()));
                            if !wants_video {
                                s.negotiator.note_mixer_path();
                            } else if upgrade {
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
                                    drop_local_media(&mut s.local_video, control);
                                }
                                s.next = pending.or(s.next.take());
                            }
                        }
                    }
                    Err(error) => {
                        timeline.record("same-peer answer rejected", error.to_string());
                        rollback_offer(&s.current.peer).await;
                        if !s.is_meeting || !s.meeting_hold.answer_missing(&pending.change) {
                            undo_change(pending.change, &mut s.local_video, control);
                        }
                    }
                }
            }
            if action == MediaAction::ApplyOnNewPeer {
                let applied = match s
                    .next
                    .as_ref()
                    .and_then(|pending| Some((pending, pending.offered.as_ref()?)))
                {
                    Some((pending, media)) => {
                        apply_answer(
                            &pending.session.peer,
                            &answer.sdp,
                            &media.signaled,
                            &media.browser_offer,
                        )
                        .await
                    }
                    None => Err(Error::Webrtc(
                        "no pending peer connection for the answer".into(),
                    )),
                };
                match applied {
                    Ok(()) => {
                        if let Some(pending) = s.next.as_mut() {
                            pending.leg_links.extend(answer.links.clone());
                            // Until promotion the original can still recover. Keep its
                            // video subscriptions and renegotiation URL intact.
                            if pending.recovery {
                                pending.recovery_answer = Some(answer.sdp.clone());
                            }
                        }
                        if let Some(media) = s
                            .next
                            .as_ref()
                            .filter(|pending| !pending.recovery)
                            .and_then(|pending| pending.offered.as_ref())
                        {
                            s.media_links.extend(answer.links.clone());
                            negotiate_video(
                                &mut s.video,
                                &s.signaling,
                                control,
                                timeline,
                                &answer.sdp,
                                media,
                                true,
                                &s.media_links,
                                &s.roster,
                            );
                        }
                        if let Some(url) = answer.links.get("mediaAcknowledgement") {
                            let _ = s
                                .remote
                                .signaling
                                .post_empty("POST mediaAcknowledgement", url)
                                .await;
                        }
                    }
                    Err(error) => {
                        s.negotiator.escalation_failed();
                        if let Some(pending) = s.next.take() {
                            media_ticks::close_failed_peer(s, &pending);
                            if pending.recovery {
                                timeline.record("replacement answer rejected", error.to_string());
                                return Ok(DriveStep::Next);
                            }
                        }
                        share_carry_failed(s, options, live, control, timeline);
                        if s.layout == Layout::OneToOne && s.negotiator.path() != MediaPath::Direct
                        {
                            s.start_camera_pending = false;
                            drop_local_media(&mut s.local_video, control);
                            // Its capture is gone: starting it later would capture
                            // without the picker.
                            s.share_pending = None;
                        }
                        timeline.record("escalation answer rejected", error.to_string());
                    }
                }
            }
        }
        Ok(CallEvent::MediaRenegotiation(renegotiation)) => {
            if matches!(s.share_carry, ShareCarry::Offered { .. })
                && (renegotiation.new_offer || renegotiation.escalation)
                && let Some(ours) = s.next.take_if(|pending| pending.offered.is_some())
            {
                close_pending_peer(&ours.session.peer);
                s.negotiator.escalation_failed();
                share_carry_failed(s, options, live, control, timeline);
                timeline.record(
                    "share carry",
                    "Teams offers a new peer, ours gives way and goes out after",
                );
            }
            if !renegotiation.escalation
                && !renegotiation.new_offer
                && let Some(pending) = s.same_peer.take()
            {
                s.same_peer_deadline = None;
                s.same_peer_grace_until = None;
                s.negotiator.same_peer_offer_failed();
                if s.is_meeting {
                    // A late answer can arrive even after the resend timer fires.
                    // Rejecting the resend says nothing about the original offer.
                    s.meeting_hold.rolled_back_for_glare(&pending.change);
                }
                s.glare_resend = Some(
                    pending
                        .rollback_for_glare(
                            &s.current.peer,
                            s.direct_video_mid.as_deref().unwrap_or(CAMERA_MID),
                        )
                        .await,
                );
                s.local_video.share_offer_rolled_back();
                timeline.record(
                    "glare",
                    "the remote offer is answered first, ours goes out again after",
                );
            }
            let action = s
                .negotiator
                .on_renegotiation(renegotiation.new_offer, renegotiation.escalation);
            let rejection_link = renegotiation.links.get("rejection").cloned();
            let result = match action {
                MediaAction::AnswerOnNewPeer => {
                    if let Some(pending) = s.same_peer.take() {
                        s.same_peer_deadline = None;
                        s.same_peer_grace_until = None;
                        timeline.record("same-peer offer", "superseded by the escalation offer");
                        rollback_offer(&s.current.peer).await;
                        defer_to_new_peer(
                            pending.change,
                            s.is_meeting.then_some(&mut s.meeting_hold),
                            &mut s.deferred_changes,
                            &mut s.local_video,
                            control,
                        );
                    }
                    if let Some(resend) = s.glare_resend.take() {
                        defer_to_new_peer(
                            resend.change,
                            s.is_meeting.then_some(&mut s.meeting_hold),
                            &mut s.deferred_changes,
                            &mut s.local_video,
                            control,
                        );
                    }
                    let camera_track = s.local_video.camera_track();
                    let share_track = s.local_video.share_track();
                    match answer_on_new_peer(
                        &s.factory,
                        &s.grant,
                        options,
                        outgoing_track(s.software_audio.as_ref(), &s.track),
                        &renegotiation.sdp,
                        s.is_meeting && s.signaling_hold(),
                        s.local_video.camera_on(),
                        s.local_video.camera_on().then_some(&camera_track),
                        s.local_video.share_live().then_some(&share_track),
                    )
                    .await
                    {
                        Ok((mut session, answered)) => {
                            timeline.record_sdp("local answer", &answered.answer_sdp);
                            match send_media_answer(
                                &mut session,
                                &s.remote,
                                &s.links,
                                &renegotiation.links,
                                &answered,
                                &s.media_leg_id,
                                s.local_video.share_live() && !s.local_hold,
                            )
                            .await
                            {
                                Ok((extra, keys)) => {
                                    live.peers.push(session.peer.clone());
                                    if let Some(replaced) = s.next.take() {
                                        close_pending_peer(&replaced.session.peer);
                                    }
                                    let mut leg_links = renegotiation.links.clone();
                                    absorb_answered_links(&mut leg_links, &extra, timeline, &keys);
                                    s.next = Some(NextPeer {
                                        session,
                                        offered: None,
                                        answered: Some(answered),
                                        leg_links,
                                        remote_audio: None,
                                        reply_tags: Vec::new(),
                                        deadline: Some(Instant::now() + NEXT_PEER_LIMIT),
                                        recovery: false,
                                        recovery_answer: None,
                                        connected: false,
                                        retargeted: false,
                                    });
                                    Ok(())
                                }
                                Err(error) => {
                                    close_pending_peer(&session.peer);
                                    if s.next.is_none() {
                                        s.negotiator.server_escalation_failed();
                                        undo_deferred_changes(
                                            &mut s.deferred_changes,
                                            &mut s.local_video,
                                            control,
                                        );
                                    }
                                    // The server may have applied the answer: tell it this peer
                                    // is gone, as when the answer could not be built.
                                    if let Some(url) = &rejection_link {
                                        let _ = s
                                            .remote
                                            .signaling
                                            .reject_renegotiation(
                                                url,
                                                &s.remote.participant,
                                                s.links.call_id(),
                                                NegotiationFailure::AnswerError,
                                            )
                                            .await;
                                    }
                                    Err(error)
                                }
                            }
                        }
                        Err(error) => {
                            if s.next.is_none() {
                                s.negotiator.server_escalation_failed();
                                undo_deferred_changes(
                                    &mut s.deferred_changes,
                                    &mut s.local_video,
                                    control,
                                );
                            }
                            if let Some(url) = &rejection_link {
                                let _ = s
                                    .remote
                                    .signaling
                                    .reject_renegotiation(
                                        url,
                                        &s.remote.participant,
                                        s.links.call_id(),
                                        NegotiationFailure::AnswerError,
                                    )
                                    .await;
                            }
                            Err(error)
                        }
                    }
                }
                MediaAction::AnswerOnSamePeer => {
                    // After a server escalation the follow-up offer matches the
                    // pending peer's m-line order: never answer it on the old peer.
                    let on_pending = s
                        .next
                        .as_ref()
                        .is_some_and(|pending| pending.answered.is_some());
                    let peer = if on_pending {
                        &s.next.as_ref().unwrap().session.peer
                    } else {
                        &s.current.peer
                    };
                    let camera_track = s.local_video.camera_track();
                    let share_track = s.local_video.share_track();
                    let video_answer = if s.local_video.camera_on() {
                        AnswerVideo::Send(&camera_track)
                    } else {
                        AnswerVideo::Receive
                    };
                    let keep_slots = on_pending || s.layout == Layout::Conference;
                    let gathered = (!on_pending
                        && s.layout == Layout::OneToOne
                        && s.negotiator.path() == MediaPath::Direct)
                        .then_some(&s.current.gathered);
                    let pending_plan = s
                        .next
                        .as_ref()
                        .and_then(|pending| pending.answered.as_ref())
                        .map(|answered| answered.remote.plan());
                    match answer_offer_with(
                        peer,
                        None,
                        &renegotiation.sdp,
                        Some(pending_plan.as_ref().unwrap_or(&s.layout_plan)),
                        video_answer,
                        s.local_video
                            .share_live()
                            .then(|| s.local_video.share_mid())
                            .flatten(),
                        s.local_video.share_live().then_some(&share_track),
                        s.local_video.camera_on(),
                        gathered,
                        keep_slots,
                        keep_slots,
                        s.signaling_hold(),
                    )
                    .await
                    {
                        Ok(answered) => {
                            timeline.record_sdp("local answer", &answered.answer_sdp);
                            let (session, leg_links) =
                                if let Some(pending) = s.next.as_mut().filter(|_| on_pending) {
                                    (&mut pending.session, &mut pending.leg_links)
                                } else {
                                    (&mut s.current, &mut s.media_links)
                                };
                            leg_links.extend(renegotiation.links.clone());
                            let sent = send_media_answer(
                                session,
                                &s.remote,
                                &s.links,
                                &renegotiation.links,
                                &answered,
                                &s.media_leg_id,
                                s.local_video.share_live() && !s.local_hold,
                            )
                            .await;
                            if let Ok((extra, keys)) = &sent {
                                absorb_answered_links(leg_links, extra, timeline, keys);
                            }
                            if !on_pending {
                                remember_share_mids(&mut s.layout_plan, &answered.remote);
                            }
                            if on_pending {
                                if let Some(pending) = s.next.as_mut() {
                                    pending.answered = Some(answered);
                                }
                            } else if s.layout == Layout::Conference {
                                negotiate_video_lines(
                                    &mut s.video,
                                    &s.signaling,
                                    control,
                                    timeline,
                                    &answered.offer_sdp,
                                    &answered.remote.lines,
                                    true,
                                    &s.media_links,
                                    &s.roster,
                                );
                            } else if s.layout == Layout::OneToOne {
                                let mut stopped = stop_removed_share(&mut s.local_video);
                                s.local_video.forget_stopped_share_line();
                                if s.glare_resend
                                    .as_ref()
                                    .is_some_and(|retry| retry.change == Change::Share(false))
                                    && !s.local_video.has_share_line()
                                    && !s.local_video.share_sending()
                                    && sent.is_ok()
                                {
                                    s.glare_resend = None;
                                }
                                if let Err(error) = adopt_negotiated_share(
                                    &s.current.peer,
                                    &answered.remote,
                                    &mut s.local_video,
                                ) {
                                    timeline.record("sharing line not attached", error.to_string());
                                    if s.local_video.share_live() {
                                        stop_unanswered_share(&mut s.local_video);
                                        stopped =
                                            Some(notice_with_detail(SHARING_START_NOTICE, error));
                                    }
                                }
                                if let Some(notice) = stopped {
                                    if s.glare_resend
                                        .as_ref()
                                        .is_some_and(|retry| retry.change == Change::Share(true))
                                    {
                                        s.glare_resend = None;
                                    }
                                    report_stopped_share(
                                        s, options, live, control, timeline, notice,
                                    );
                                }
                                if let Some((mid, camera)) = moved_camera_line(
                                    &s.current.peer,
                                    s.direct_video_mid.as_deref(),
                                    answered.camera_mid.as_deref(),
                                ) {
                                    let share = s.local_video.share_line();
                                    if let Some(old) = &s.direct_video_mid {
                                        let key = s.video.router().key_for(old);
                                        s.video.router().set(old, None);
                                        s.video.router().set(&mid, key);
                                    }
                                    s.direct_video_mid = Some(mid);
                                    if let Err(error) =
                                        s.local_video.set_lines(VideoLines { camera, share })
                                    {
                                        timeline
                                            .record("video lines not attached", error.to_string());
                                    }
                                }
                                if let Some(resend) = &mut s.glare_resend {
                                    resend.change.remember_hold_camera(
                                        &s.current.peer,
                                        s.direct_video_mid.as_deref().unwrap_or(CAMERA_MID),
                                    );
                                }
                                if answered.receiving_share_mid != s.remote_direct_share {
                                    if let Some(mid) = &s.remote_direct_share {
                                        s.video.router().set(mid, None);
                                    }
                                    if let Some(mid) = &answered.receiving_share_mid {
                                        s.video.router().set(mid, Some(VideoKey::Screen));
                                    }
                                    s.remote_direct_share = answered.receiving_share_mid.clone();
                                    control.send(CallUpdate::ScreenShare(
                                        s.remote_direct_share.as_ref().and(s.peer_mri.clone()),
                                    ));
                                }
                                if !offer_sends_video(&renegotiation.sdp)
                                    && let Some(key) = main_video_mid(&answered.remote)
                                        .and_then(|mid| s.video.router().key_for(&mid))
                                {
                                    control.video.forget(&key);
                                    control.send(CallUpdate::VideoStopped(key));
                                }
                            }
                            let held = is_hold(&renegotiation.sdp).unwrap_or(false);
                            if !s.is_meeting && held != s.remote_hold {
                                s.remote_hold = held;
                                control.send(CallUpdate::Hold(HoldState::from_flags(
                                    s.local_hold,
                                    s.remote_hold,
                                )));
                            }
                            sent.map(|_| ())
                        }
                        Err(error) => {
                            if on_pending {
                                if let Some(pending) = s.next.as_ref()
                                    && pending.session.peer.signaling_state()
                                        == SignalingState::HaveRemoteOffer
                                {
                                    rollback_remote_offer(&pending.session.peer).await;
                                }
                            } else if s.current.peer.signaling_state()
                                == SignalingState::HaveRemoteOffer
                            {
                                rollback_remote_offer(&s.current.peer).await;
                            }
                            if let Some(url) = &rejection_link {
                                let _ = s
                                    .remote
                                    .signaling
                                    .reject_renegotiation(
                                        url,
                                        &s.remote.participant,
                                        s.links.call_id(),
                                        NegotiationFailure::AnswerError,
                                    )
                                    .await;
                            }
                            Err(error)
                        }
                    }
                }
                MediaAction::RejectGlare => {
                    if let Some(url) = &rejection_link {
                        let _ = s
                            .remote
                            .signaling
                            .reject_renegotiation(
                                url,
                                &s.remote.participant,
                                s.links.call_id(),
                                NegotiationFailure::InProgress,
                            )
                            .await;
                    }
                    Ok(())
                }
                _ => Ok(()),
            };
            if let Err(error) = result {
                timeline.record("renegotiation failed", error.to_string());
            }
        }
        Ok(CallEvent::RosterUpdate(body)) => {
            let server_muted_before = s.muted
                && s.roster
                    .members()
                    .iter()
                    .any(|member| member.mri == s.own_mri && member.server_muted);
            if !snapshot && let Some(detail) = recovery.roster_push(&s.roster, &body) {
                timeline.record("callback recovery", detail);
                inner.record_recovery(detail);
            }
            let changed = if snapshot {
                s.roster.apply_snapshot(&body)
            } else {
                s.roster.apply(&body)
            };
            if changed {
                let entries = s.roster.entries();
                if let Some(line) = s.roster_report.line(&s.roster, &s.own_mri) {
                    timeline.record("roster", line);
                }
                control.send(CallUpdate::Roster(entries));
                let own_server_muted = s
                    .roster
                    .members()
                    .iter()
                    .any(|member| member.mri == s.own_mri && member.server_muted);
                let decision = sync_server_mute(own_server_muted, s.muted, s.server_mute_cleared);
                s.server_mute_cleared = decision.cleared;
                if decision.silence_without_signal
                    && let Some(audio) = live.audio.as_ref()
                {
                    silence_for_server_mute(audio, s.software_audio.as_ref(), control);
                    s.muted = true;
                } else if s.muted && own_server_muted && !server_muted_before {
                    // An organizer mute supersedes the system switch even if
                    // the microphone is already silent in a parked meeting.
                    control.send(CallUpdate::Muted(true));
                }
                if s.is_echo
                    && s.echo_watch
                        .bot_left(s.roster.members().iter().map(|member| member.mri.as_str()))
                {
                    timeline.record("echo bot left", "test call ends like in Teams");
                    advance(state, CallSignal::RemoteEnd(EndKind::Normal), control);
                    return Ok(DriveStep::Stop);
                }
                if s.callee_gate.is_waiting()
                    && roster_has_callee(
                        s.roster.members().iter().map(|member| member.mri.as_str()),
                        &s.own_mri,
                    )
                {
                    s.outgoing_deadline = None;
                    if s.callee_gate.callee_joined() {
                        advance(state, CallSignal::MediaConnected, control);
                    }
                }
                let own_streams = s.roster.stream_summaries(&s.own_mri);
                if own_streams != report.own_streams {
                    timeline.record("own media streams", own_streams.join("; "));
                    report.own_streams = own_streams;
                }
                let conference_share_live =
                    s.layout == Layout::Conference && s.local_video.share_live();
                if let Some(reason) = s.share_takeover.on_roster_update(
                    &s.roster,
                    &s.own_mri,
                    &s.participant.endpoint_id,
                    &s.participant.participant_id,
                    conference_share_live,
                    s.local_hold || s.hold_asked(),
                ) {
                    timeline.record("screen share", reason.summary());
                    commands::stop_mixer_share(s, options, live, control, timeline);
                }
                send_receive_change(control, s.video.reselect(&s.roster));
                if let Some(replacement) = s.roster.transfer_replacement(&s.own_mri)
                    && s.sent_replacement.as_ref() != Some(&replacement)
                {
                    s.sent_replacement = Some(replacement.clone());
                    control.send(CallUpdate::ReplacementLink(replacement));
                }
                if let Some(in_lobby) = s.roster.is_in_lobby(&s.own_mri)
                    && in_lobby != s.lobby
                {
                    s.lobby = in_lobby;
                    control.send(CallUpdate::Lobby(s.lobby));
                }
                if s.roster.caption_bot().is_some() {
                    s.bot_pending = false;
                }
                let audio_only = s
                    .roster
                    .caption_bot()
                    .is_some_and(|bot| bot.recording && bot.audio_only);
                if audio_only != s.recording_audio_only {
                    s.recording_audio_only = audio_only;
                    control.send(CallUpdate::RecordingAudioOnly(audio_only));
                }
                if s.caption_flow.wanted() {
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
                if s.recording_flow.wanted() {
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
                    .await;
                }
            }
        }
        Ok(CallEvent::AddParticipantFailure(body)) => {
            let bot_add = s.bot_pending;
            s.bot_pending = false;
            if !bot_add
                && s.callee_gate
                    .callees_failed(failed_participant_count(&body))
            {
                let end = embedded_end(&body);
                let kind = end.as_ref().map_or(EndKind::Unavailable, setup_end_kind);
                report.end = end;
                advance(state, CallSignal::RemoteEnd(kind), control);
                return Ok(DriveStep::Stop);
            }
            if s.recording_flow.wanted() && s.roster.caption_bot().is_none() {
                timeline.record("recorder bot failed", "addParticipantFailure");
                s.recording_flow.failed();
                s.recording_deadline = None;
                control.send(CallUpdate::RecordingPending(false));
                control.send(CallUpdate::Notice(RECORDING_JOIN_FAILED_NOTICE.into()));
            }
            if s.caption_flow.wanted() && s.roster.caption_bot().is_none() {
                timeline.record("caption bot failed", "addParticipantFailure");
                s.caption_flow.failed();
                s.caption_deadline = None;
                control.send(CallUpdate::Captions(CaptionState::Failed(
                    CAPTIONS_JOIN_FAILED_NOTICE.into(),
                )));
            }
        }
        Ok(CallEvent::ConversationUpdate(body)) => {
            apply_conversation_update(s, live, control, &body);
        }
        Ok(CallEvent::LocalParticipantUpdate(body)) => {
            let moved = s
                .room_watcher
                .apply(breakout::room_assignment(&body))
                .filter(|moved| !is_own_meeting(s.meeting_target.as_ref(), &moved.target));
            if let Some(moved) = moved {
                timeline.record("breakout", format!("moved to {}", moved.room_name));
                control.send(CallUpdate::BreakoutMove(moved));
            }
        }
        Ok(CallEvent::Replacement(body)) => {
            let invited = breakout::invite_move(&body)
                .filter(|moved| !is_own_meeting(s.meeting_target.as_ref(), &moved.target));
            if let Some(moved) = invited {
                timeline.record("breakout", format!("invited to {}", moved.room_name));
                control.send(CallUpdate::BreakoutMove(moved));
            }
        }
        Ok(CallEvent::ContentShareUpdate(body)) => {
            let parsed = whiteboard::content_share(&body);
            let conference_share_live =
                s.layout == Layout::Conference && s.local_video.share_live();
            if s.share_takeover.on_content_share_update(
                parsed.as_ref(),
                &s.own_mri,
                conference_share_live,
                s.local_hold || s.hold_asked(),
            ) {
                timeline.record(
                    "screen share",
                    ShareStolenReason::RemoteContentShare.summary(),
                );
                commands::stop_mixer_share(s, options, live, control, timeline);
            }
            if whiteboard::apply_content_share_update(&mut s.content_share, &body) {
                control.send(CallUpdate::Whiteboard(s.content_share.clone()));
            }
        }
        Ok(CallEvent::ContentShareEnd(body)) => {
            s.share_takeover.on_content_share_ended(&body);
            if whiteboard::apply_content_share_end(&mut s.content_share, &body) {
                control.send(CallUpdate::Whiteboard(None));
            }
        }
        Ok(CallEvent::Transfer(event)) => match event {
            TransferEvent::Accepted => timeline.record("transfer accepted", "by the target"),
            completed if completed.succeeded() => {
                timeline.record("transfer", "completed");
                control.send(CallUpdate::TransferResult { succeeded: true });
                control.send(CallUpdate::Notice(CALL_TRANSFERRED_NOTICE.into()));
                advance(state, CallSignal::LocalLeave, control);
                return Ok(DriveStep::Stop);
            }
            TransferEvent::Completed { code, sub_code } => {
                timeline.record("transfer failed", format!("code {code} subCode {sub_code}"));
                control.send(CallUpdate::TransferResult { succeeded: false });
                control.send(CallUpdate::Notice(TRANSFER_FAILED_NOTICE.into()));
            }
        },
        Ok(CallEvent::Reactions(events)) => {
            for event in events {
                control.send(CallUpdate::Reaction {
                    mri: event.mri,
                    reaction: event.reaction,
                });
            }
        }
        Ok(CallEvent::Progress(status)) => {
            if status == ProgressStatus::Ringing {
                control.send(CallUpdate::Progress(Progress::Ringing));
                if s.outgoing_deadline.is_some() {
                    s.outgoing_deadline = Some(Instant::now() + OUTGOING_TIMEOUT);
                }
            }
        }
        Ok(CallEvent::ControlVideoStreaming(body)) => {
            let Some(request) = parse_request(&body) else {
                return Ok(DriveStep::Next);
            };
            let Some(limits) = s.send_requests.admit(&request) else {
                return Ok(DriveStep::Next);
            };
            let own_screen = s.roster.screen_source_of(&s.own_mri).map(i64::from);
            let source = if request.source_id.is_some() && request.source_id == own_screen {
                SendSource::Screen
            } else {
                SendSource::Camera
            };
            match s.local_video.apply_send_limit(source, &limits) {
                Ok(Some(plans)) => timeline.record("send limits", format!("{source:?} {plans:?}")),
                Ok(None) => {}
                Err(error) => timeline.record("send limits failed", error.to_string()),
            }
        }
        Ok(CallEvent::Speakers(sources)) => {
            let speakers = s.roster.mris_for_sources(&sources);
            if s.video.note_speakers(&speakers) {
                send_receive_change(control, s.video.reselect(&s.roster));
            }
            control.send(CallUpdate::Speakers(speakers));
        }
        Ok(CallEvent::ConversationEnd(body)) if s.callee_gate.is_waiting() => {
            live.skip_leave = true;
            let end = embedded_end(&body);
            let kind = end.as_ref().map_or(EndKind::Unavailable, setup_end_kind);
            report.end = end;
            advance(state, CallSignal::RemoteEnd(kind), control);
            return Ok(DriveStep::Stop);
        }
        Ok(CallEvent::Rejection(_))
            if s.glare_resend.as_ref().is_some_and(|resend| {
                !resend.reply_tags.is_empty() && answers_offer(&path, &resend.reply_tags)
            }) =>
        {
            if let Some(resend) = s.glare_resend.as_mut() {
                resend.at = Instant::now();
            }
        }
        Ok(CallEvent::Rejection(body)) => match reject_matching_offer(
            &mut s.negotiator,
            &path,
            s.same_peer
                .as_ref()
                .map(|pending| pending.reply_tags.as_slice()),
            s.next.as_ref().map(|pending| pending.reply_tags.as_slice()),
        ) {
            RejectedOffer::SamePeer => {
                s.same_peer_deadline = None;
                s.same_peer_grace_until = None;
                if let Some(pending) = s.same_peer.take() {
                    if is_glare_rejection(&body) {
                        let mut resend = pending
                            .rollback_for_glare(
                                &s.current.peer,
                                s.direct_video_mid.as_deref().unwrap_or(CAMERA_MID),
                            )
                            .await;
                        resend.reply_tags.clear();
                        s.glare_resend = Some(resend);
                        s.local_video.share_offer_rolled_back();
                        timeline.record("glare", "our offer met theirs, it goes out again");
                    } else {
                        rollback_offer(&s.current.peer).await;
                        undo_change(pending.change, &mut s.local_video, control);
                    }
                }
            }
            RejectedOffer::NewPeer => {
                if let Some(pending) = s.next.take() {
                    media_ticks::close_failed_peer(s, &pending);
                    if pending.recovery {
                        timeline.record("ICE restart", "replacement offer rejected");
                        return Ok(DriveStep::Next);
                    }
                }
                share_carry_failed(s, options, live, control, timeline);
                if s.layout == Layout::OneToOne && s.negotiator.path() != MediaPath::Direct {
                    s.start_camera_pending = false;
                    drop_local_media(&mut s.local_video, control);
                    // Its capture is gone: starting it later would capture
                    // without the picker.
                    s.share_pending = None;
                }
                timeline.record(
                    "escalation failed",
                    "offer rejected, staying on the old peer connection",
                );
            }
            RejectedOffer::None => timeline.record(
                "rejection ignored",
                "it names an offer that is no longer pending",
            ),
        },
        Ok(CallEvent::MediaAcknowledgement(ack)) => {
            let tag = callback_tag(&path).unwrap_or_default();
            if let Some(pending) = &mut s.next
                && pending.session.acknowledge(&tag)
            {
                pending.leg_links.extend(ack.links);
                pending.retargeted = true;
            } else if s.current.acknowledge(&tag) && !ack.links.is_empty() {
                let old_request = s
                    .media_links
                    .get("applyChannelParameters")
                    .or_else(|| s.media_links.get("controlVideoStreaming"))
                    .cloned();
                let old_update = s.media_links.get("updateMediaDescriptions").cloned();
                replace_leg_media_links(&mut s.media_links, &ack.links);
                if let Some(url) = s.media_links.get("callLeg").cloned()
                    && s.keep_alive_link.as_deref() != Some(url.as_str())
                {
                    s.keep_alive_link = Some(url.clone());
                    remember_call_leg(live, Some(&url));
                }
                let new_request = s
                    .media_links
                    .get("applyChannelParameters")
                    .or_else(|| s.media_links.get("controlVideoStreaming"))
                    .cloned();
                if s.layout == Layout::Conference
                    && new_request != old_request
                    && let Some(url) = new_request
                {
                    s.video.replace_requester(SourceRequester::start(
                        s.signaling.clone(),
                        url,
                        s.video.router().clone(),
                        control.video.clone(),
                        timeline.clone(),
                    ));
                    send_receive_change(control, s.video.reselect(&s.roster));
                }
                if s.media_links.get("updateMediaDescriptions") != old_update.as_ref() {
                    s.media_description_request.reset_leg();
                    if s.layout == Layout::Conference && s.local_video.has_lines() {
                        s.send_capabilities = SendCapabilityReporter::default();
                        if s.local_video.camera_on() {
                            tell_bound_camera(
                                &s.remote,
                                &s.media_links,
                                &s.local_video,
                                &mut s.media_description_request,
                                timeline,
                            );
                        }
                        if s.local_video.share_live() {
                            s.share_takeover.on_new_media_leg();
                            commands::tell_bound_mixer_share(s, timeline);
                        }
                    }
                }
            }
        }
        Ok(CallEvent::RetargetCompletion(body))
            if body["retargetCompleted"]["code"].as_i64() == Some(0) =>
        {
            s.media_description_request.retarget_completed();
            if let Some(pending) = s.next.as_mut() {
                pending.retargeted = true;
            } else {
                resend_refused_descriptions(s, timeline);
                if s.share_carry.may_offer_early() {
                    carry_share_to_own_line(s, options, live, control, timeline).await;
                }
            }
        }
        Ok(CallEvent::RetargetCompletion(body)) => {
            if body["retargetCompleted"]["code"].as_i64().is_some()
                && let Some(pending) = s.next.take()
            {
                media_ticks::close_failed_peer(s, &pending);
                s.negotiator.escalation_failed();
                if pending.recovery {
                    timeline.record("ICE restart", "replacement retarget rejected");
                    return Ok(DriveStep::Next);
                }
                if s.share_pending.take().is_some() && s.local_video.drop_unstarted_portal() {
                    sync_software_audio(
                        &s.factory,
                        options,
                        &s.input,
                        s.muted || s.local_hold,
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
                settle_failed_escalation(
                    pending.offered.is_none(),
                    s.layout,
                    &mut s.negotiator,
                    &mut s.deferred_changes,
                    &mut s.local_video,
                    control,
                );
                share_carry_failed(s, options, live, control, timeline);
                timeline.record(
                    "escalation failed",
                    "retarget rejected, staying on the old peer connection",
                );
            }
        }
        Ok(CallEvent::End(end)) => {
            let kind = end.kind();
            report.end = Some(end);
            advance(state, CallSignal::RemoteEnd(kind), control);
            return Ok(DriveStep::Stop);
        }
        // The admit request was accepted and the server refused it later, for example a
        // presenter where only organizers may admit. Without a word the guest would just wait.
        Ok(CallEvent::AdmitFailure(_)) => {
            if let Some(notice) = s.admit_notices.refused(Instant::now()) {
                control.send(CallUpdate::Notice(notice.to_owned()));
            }
        }
        Ok(_) => {}
        Err(error) => {
            timeline.record("callback not understood", error.to_string());
        }
    }

    Ok(DriveStep::Stay)
}

/// Meeting state from a conversationUpdate, or from the conversation answer at join: Teams runs
/// both through one handler, so a consent that is already required stops media from the start.
pub(super) fn apply_conversation_update(
    s: &mut DriveState,
    live: &Live,
    control: &CallControl,
    body: &serde_json::Value,
) {
    if let Some(thread) = chat_thread_id(body)
        && s.meeting_chat.as_ref() != Some(&thread)
    {
        control.send(CallUpdate::MeetingChat(thread.clone()));
        s.meeting_chat = Some(thread);
    }
    if s.capability.apply(body) {
        control.send(CallUpdate::Capability(s.capability));
    }
    let change = s.recording_status.apply(body);
    if let Some(on) = change.recording {
        control.send(CallUpdate::Recording(on));
        if on {
            s.recording_deadline = None;
            control.send(CallUpdate::RecordingPending(false));
        }
    }
    if let Some(on) = change.transcription {
        control.send(CallUpdate::Transcribing(on));
        if on {
            s.recording_deadline = None;
            control.send(CallUpdate::RecordingPending(false));
        }
    }
    if let Some(required) = change.consent_required {
        s.consent_pending = required;
        control.send(CallUpdate::ConsentRequired(required));
        if required {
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
    }
    if !s.main_meeting_sent
        && let Some(main) = breakout::main_meeting_target(body)
    {
        s.main_meeting_sent = true;
        control.send(CallUpdate::BreakoutRoom { main });
    }
}

#[allow(unused_variables, unreachable_code, clippy::too_many_arguments)]
pub(super) async fn on_echo_add(
    s: &mut DriveState,
    inner: &Inner,
    options: &CallOptions,
    timeline: &Timeline,
    recording: &Arc<Mutex<Recording>>,
    live: &mut Live,
    control: &mut CallControl,
    state: &mut CallState,
    report: &mut CallReport,
    result: Result<()>,
) -> Result<DriveStep> {
    s.echo_add_pending = false;
    if let Err(error) = result {
        timeline.record("echo bot add failed", error.to_string());
        control.send(CallUpdate::Notice(ECHO_TEST_FAILED_NOTICE.into()));
        live.cancel_leave = true;
        advance(state, CallSignal::RemoteEnd(EndKind::Unavailable), control);
        return Ok(DriveStep::Stop);
    }

    Ok(DriveStep::Stay)
}

#[allow(unused_variables, unreachable_code, clippy::too_many_arguments)]
pub(super) async fn on_peer_event(
    s: &mut DriveState,
    inner: &Inner,
    options: &CallOptions,
    timeline: &Timeline,
    recording: &Arc<Mutex<Recording>>,
    live: &mut Live,
    control: &mut CallControl,
    state: &mut CallState,
    report: &mut CallReport,
    event: PeerEvent,
) -> Result<DriveStep> {
    match event {
        PeerEvent::Ice(ice_state) => {
            timeline.record("ICE state", format!("{ice_state:?}"));
            if ice_state == IceConnectionState::Connected && report.ice_connected_ms.is_none() {
                report.ice_connected_ms = Some(timeline.elapsed_ms());
            }
        }
        PeerEvent::Connection(connection) => {
            timeline.record("PeerConnection state", format!("{connection:?}"));
            match connection {
                PeerConnectionState::Connected => {
                    if s.current.connected() {
                        original_recovered(s, timeline, control, state);
                    } else if s.callee_gate.media_connected()
                        && matches!(state, CallState::Connecting)
                    {
                        // Record a short-lived first connection, but don't announce
                        // a stale reconnect to the UI during an ongoing outage.
                        advance(state, CallSignal::MediaConnected, control);
                    }
                    if report.peer_connected_ms.is_none() {
                        report.peer_connected_ms = Some(timeline.elapsed_ms());
                        if let Some(hold) = options.hold_after_connected {
                            let hold_until = Instant::now() + hold;
                            s.leave_at = Some(
                                s.hard_deadline
                                    .map_or(hold_until, |deadline| deadline.min(hold_until)),
                            );
                        }
                    }
                }
                // Planned mixer escalation: ignore old-peer death while the new peer is pending.
                PeerConnectionState::Disconnected if s.next.is_some() => {}
                PeerConnectionState::Failed if s.next.is_some() && state.started_at().is_none() => {
                }
                PeerConnectionState::Disconnected => {
                    if advance(state, CallSignal::MediaDisconnected, control) {
                        s.reconnect_deadline = Some(Instant::now() + options.reconnect_window);
                    }
                }
                PeerConnectionState::Failed => {
                    return Ok(on_peer_failed(
                        &mut s.restart_requested,
                        s.restart_attempted,
                        &mut s.reconnect_deadline,
                        options.reconnect_window,
                        state,
                        control,
                        Instant::now(),
                    ));
                }
                _ => {}
            }
        }
        PeerEvent::Track(remote_track) => {
            timeline.record("remote audio track", "receiving");
            remote_track.set_enabled(s.playout_enabled());
            let had_far_end = s.remote_audio.replace(remote_track.clone()).is_some();
            if !had_far_end && s.software_audio.is_some() && s.playout_enabled() {
                sync_software_audio(
                    &s.factory,
                    options,
                    &s.input,
                    s.muted || s.local_hold,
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
            if options.record_remote {
                live.record_tasks.push(tokio::spawn(record_track(
                    remote_track,
                    recording.clone(),
                    options.tone_hz,
                )));
            }
        }
        PeerEvent::VideoTrack { mid, track } => {
            timeline.record("remote video track", format!("mid {mid}"));
            live.video_tasks.push(spawn_video_pump(
                track,
                mid,
                s.video.router().clone(),
                control.video.clone(),
                live.video_counters.clone(),
            ));
        }
        PeerEvent::Data(frame) => {
            if let Some(message) = s.depacketizer.push(&frame)
                && message.data_id == CAPTIONS_DATA_ID
            {
                for entry in parse_caption_message(&message.payload) {
                    if s.caption_flow.text_arrived() {
                        s.caption_deadline = None;
                        control.send(CallUpdate::Captions(CaptionState::On));
                    }
                    control.send(CallUpdate::Caption(named_caption(entry, &s.roster)));
                }
            }
        }
    }

    Ok(DriveStep::Stay)
}

pub(super) fn original_recovered(
    s: &mut DriveState,
    timeline: &Timeline,
    control: &CallControl,
    state: &mut CallState,
) {
    // A planned mixer switch is independent of the route change.
    if let Some(pending) = s.next.take_if(|pending| pending.recovery) {
        cancel_replacement(pending, &mut s.negotiator, timeline);
    }
    if clear_restart_after_connected(
        &mut s.restart_requested,
        &mut s.restart_attempted,
        &mut s.reconnect_deadline,
    ) {
        timeline.record("ICE restart", "peer reconnected");
    }
    s.restart_at = None;
    if s.callee_gate.media_connected() {
        advance(state, CallSignal::MediaConnected, control);
    }
}

fn on_peer_failed(
    restart_requested: &mut bool,
    restart_attempted: bool,
    reconnect_deadline: &mut Option<Instant>,
    reconnect_window: Duration,
    state: &mut CallState,
    control: &CallControl,
    now: Instant,
) -> DriveStep {
    if state.started_at().is_some() {
        advance(state, CallSignal::MediaDisconnected, control);
        reconnect_deadline.get_or_insert(now + reconnect_window);
        *restart_requested |= !restart_attempted;
        DriveStep::Stay
    } else {
        advance(state, CallSignal::MediaFailed, control);
        DriveStep::Stop
    }
}

fn clear_restart_after_connected(
    restart_requested: &mut bool,
    restart_attempted: &mut bool,
    reconnect_deadline: &mut Option<Instant>,
) -> bool {
    let attempted = *restart_attempted;
    *restart_requested = false;
    *restart_attempted = false;
    *reconnect_deadline = None;
    attempted
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn on_peer_event_failure_requests_once_and_keeps_the_first_deadline() {
        let (handle, control) = crate::control::call_channel();
        drop(handle);
        let started_at = Instant::now();
        let reconnect_window = Duration::from_secs(30);
        let first_failure = started_at + Duration::from_secs(2);
        let mut state = CallState::Connected {
            since: started_at.into_std(),
        };
        let mut restart_requested = false;
        let mut restart_attempted = false;
        let mut reconnect_deadline = None;

        assert!(matches!(
            on_peer_failed(
                &mut restart_requested,
                restart_attempted,
                &mut reconnect_deadline,
                reconnect_window,
                &mut state,
                &control,
                first_failure,
            ),
            DriveStep::Stay
        ));
        assert!(matches!(state, CallState::Reconnecting { .. }));
        assert!(restart_requested);
        let first_deadline = reconnect_deadline.expect("first failure starts reconnect window");
        assert_eq!(first_deadline, first_failure + reconnect_window);

        // restart_ice consumes the request and marks the attempt before a later failure.
        restart_requested = false;
        restart_attempted = true;
        let second_failure = first_failure + Duration::from_secs(5);
        assert!(matches!(
            on_peer_failed(
                &mut restart_requested,
                restart_attempted,
                &mut reconnect_deadline,
                reconnect_window,
                &mut state,
                &control,
                second_failure,
            ),
            DriveStep::Stay
        ));
        assert!(!restart_requested);
        assert_eq!(reconnect_deadline, Some(first_deadline));
    }

    #[test]
    fn on_peer_event_connected_clears_restart_state_and_deadline() {
        let mut restart_requested = true;
        let mut restart_attempted = true;
        let mut reconnect_deadline = Some(Instant::now() + Duration::from_secs(30));

        assert!(clear_restart_after_connected(
            &mut restart_requested,
            &mut restart_attempted,
            &mut reconnect_deadline,
        ));
        assert!(!restart_requested);
        assert!(!restart_attempted);
        assert_eq!(reconnect_deadline, None);
    }

    #[test]
    fn on_peer_event_failure_before_start_stops_the_call() {
        let (handle, control) = crate::control::call_channel();
        drop(handle);
        let mut state = CallState::Connecting;
        let mut restart_requested = false;
        let restart_attempted = false;
        let mut reconnect_deadline = None;

        assert!(matches!(
            on_peer_failed(
                &mut restart_requested,
                restart_attempted,
                &mut reconnect_deadline,
                Duration::from_secs(30),
                &mut state,
                &control,
                Instant::now(),
            ),
            DriveStep::Stop
        ));
        assert!(matches!(state, CallState::Ended { .. }));
        assert!(!restart_requested);
        assert_eq!(reconnect_deadline, None);
    }
}

#[allow(unused_variables, unreachable_code, clippy::too_many_arguments)]
pub(super) async fn on_next_peer(
    s: &mut DriveState,
    inner: &Inner,
    options: &CallOptions,
    timeline: &Timeline,
    recording: &Arc<Mutex<Recording>>,
    live: &mut Live,
    control: &mut CallControl,
    state: &mut CallState,
    report: &mut CallReport,
    event: PeerEvent,
) -> Result<DriveStep> {
    match event {
        PeerEvent::Connection(PeerConnectionState::Connected) => {
            if let Some(pending) = s.next.as_mut() {
                pending.connected = true;
                if pending.offered.is_none() && !pending.retargeted {
                    pending.deadline = Some(Instant::now() + RETARGET_WAIT);
                    timeline.record(
                        "escalation",
                        "new peer connection up, waiting for retargetCompletion",
                    );
                }
            }
        }
        PeerEvent::VideoTrack { mid, track } => {
            timeline.record("remote video track", format!("mid {mid} (new peer)"));
            live.video_tasks.push(spawn_video_pump(
                track,
                mid,
                s.video.router().clone(),
                control.video.clone(),
                live.video_counters.clone(),
            ));
        }
        PeerEvent::Track(remote_track) => {
            timeline.record("remote audio track", "receiving (new peer)");
            remote_track.set_enabled(s.playout_enabled());
            if let Some(pending) = s.next.as_mut() {
                pending.remote_audio = Some(remote_track);
            }
        }
        PeerEvent::Connection(PeerConnectionState::Failed) => {
            s.negotiator.escalation_failed();
            if let Some(pending) = s.next.take() {
                media_ticks::close_failed_peer(s, &pending);
                if pending.recovery {
                    timeline.record("ICE restart", "replacement connection failed");
                    return Ok(DriveStep::Next);
                }
                if s.share_pending.take().is_some() && s.local_video.drop_unstarted_portal() {
                    sync_software_audio(
                        &s.factory,
                        options,
                        &s.input,
                        s.muted || s.local_hold,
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
                settle_failed_escalation(
                    pending.offered.is_none(),
                    s.layout,
                    &mut s.negotiator,
                    &mut s.deferred_changes,
                    &mut s.local_video,
                    control,
                );
                share_carry_failed(s, options, live, control, timeline);
            }
            timeline.record(
                "escalation failed",
                "new peer connection failed, staying on the old one",
            );
        }
        _ => {}
    }

    Ok(DriveStep::Stay)
}

fn cancel_replacement(pending: NextPeer, negotiator: &mut MediaNegotiator, timeline: &Timeline) {
    close_pending_peer(&pending.session.peer);
    negotiator.escalation_failed();
    timeline.record(
        "ICE restart",
        "original peer recovered, replacement cancelled",
    );
}
