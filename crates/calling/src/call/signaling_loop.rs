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
        commands::stop_mixer_share(
            s,
            options,
            live,
            control,
            timeline,
            ShareEnd::Takeover(reason),
        );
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
        commands::stop_mixer_share(
            s,
            options,
            live,
            control,
            timeline,
            ShareEnd::Takeover(ShareStolenReason::RemoteContentShare),
        );
    }
}

fn answer_share_modality(
    direct: bool,
    share_live: bool,
    share_sending: bool,
    receiving_share: bool,
    local_hold: bool,
) -> ShareModality {
    if !direct {
        return if share_live && !local_hold {
            ShareModality::Sharer
        } else {
            ShareModality::Viewer
        };
    }
    if local_hold {
        ShareModality::None
    } else if share_live && share_sending {
        ShareModality::Sharer
    } else if receiving_share {
        ShareModality::Viewer
    } else {
        ShareModality::None
    }
}

fn peer_receives_on(peer: &PeerConnection, mid: &str) -> bool {
    peer_transceiver(peer, mid).is_some_and(|line| {
        line.direction() != RtpTransceiverDirection::Stopped
            && matches!(
                line.current_direction(),
                Some(RtpTransceiverDirection::RecvOnly | RtpTransceiverDirection::SendRecv)
            )
    })
}

fn peer_receives_share_on(
    peer: &PeerConnection,
    mid: &str,
    camera_mid: Option<&str>,
    plan: &OfferPlan,
) -> bool {
    camera_mid != Some(mid)
        && plan.screen_share_mids.iter().any(|known| known == mid)
        && peer_receives_on(peer, mid)
}

fn confirms_same_peer_direct_share(
    from_mixer: bool,
    change: &Change,
    signaling_hold: bool,
) -> bool {
    let held_after_answer = match change {
        Change::Hold { .. } => true,
        Change::Resume => false,
        _ => signaling_hold,
    };
    !from_mixer && !held_after_answer
}

fn prune_non_share_direct_mids(
    session: &mut PeerSession,
    plan: &mut OfferPlan,
    remote: &RemoteOffer,
) {
    let non_share = |mid: &str| {
        remote.lines.iter().any(|line| {
            line.role != LineRole::ScreenShare && line.browser_mids.iter().any(|known| known == mid)
        })
    };
    plan.screen_share_mids.retain(|mid| !non_share(mid));
    for ack in &mut session.pending_acks {
        let _ = ack.direct_share.take_if(|mid| non_share(mid));
    }
}

fn reconciled_remote_direct_share(
    current: Option<&str>,
    answered: Option<&str>,
    answer_sent: bool,
) -> Option<String> {
    if answer_sent {
        answered.map(str::to_owned)
    } else {
        answered
            .filter(|mid| current == Some(*mid))
            .map(str::to_owned)
    }
}

fn sync_remote_direct_share(
    remote_direct_share: &mut Option<String>,
    answered_receiving_share_mid: Option<&str>,
    answer_sent: bool,
    peer_mri: Option<&str>,
    router: &VideoRouter,
    control: &CallControl,
) {
    let next = reconciled_remote_direct_share(
        remote_direct_share.as_deref(),
        answered_receiving_share_mid,
        answer_sent,
    );
    if next != *remote_direct_share {
        if let Some(mid) = remote_direct_share.as_deref() {
            if router.key_for(mid) == Some(VideoKey::Screen) {
                router.set(mid, None);
            }
            control.video.forget(&VideoKey::Screen);
        }
        if let Some(mid) = next.as_deref() {
            router.set(mid, Some(VideoKey::Screen));
        }
        *remote_direct_share = next;
        control.send(CallUpdate::ScreenShare(
            remote_direct_share
                .as_ref()
                .and_then(|_| peer_mri.map(str::to_owned)),
        ));
    }
}

#[allow(clippy::too_many_arguments)]
fn reconcile_same_peer_direct_share(
    session: &mut PeerSession,
    layout: Layout,
    confirm_remote_share: bool,
    camera_mid: Option<&str>,
    plan: &OfferPlan,
    remote_direct_share: &mut Option<String>,
    peer_mri: Option<&str>,
    router: &VideoRouter,
    control: &CallControl,
) {
    if layout != Layout::OneToOne {
        for ack in &mut session.pending_acks {
            ack.direct_share = None;
        }
        return;
    }
    if confirm_remote_share
        && let Some(mid) = session
            .pending_acks
            .iter()
            .rev()
            .filter_map(|ack| ack.direct_share.as_deref())
            .find(|mid| peer_receives_share_on(&session.peer, mid, camera_mid, plan))
            .map(str::to_owned)
    {
        sync_remote_direct_share(
            remote_direct_share,
            Some(&mid),
            true,
            peer_mri,
            router,
            control,
        );
    }
    for ack in &mut session.pending_acks {
        let _ = ack.direct_share.take_if(|mid| {
            remote_direct_share.as_deref() == Some(mid.as_str())
                || !peer_receives_share_on(&session.peer, mid, camera_mid, plan)
        });
    }
    if let Some(mid) = remote_direct_share
        .take_if(|mid| !peer_receives_share_on(&session.peer, mid, camera_mid, plan))
    {
        if router.key_for(&mid) == Some(VideoKey::Screen) {
            router.set(&mid, None);
        }
        control.video.forget(&VideoKey::Screen);
        control.send(CallUpdate::ScreenShare(None));
    }
}

#[allow(clippy::too_many_arguments)]
fn apply_acked_direct_share(
    peer: &PeerConnection,
    pending_direct_share: Option<String>,
    layout: Layout,
    camera_mid: Option<&str>,
    plan: &OfferPlan,
    remote_direct_share: &mut Option<String>,
    peer_mri: Option<&str>,
    router: &VideoRouter,
    control: &CallControl,
) {
    if let Some(mid) = pending_direct_share
        && layout == Layout::OneToOne
        && remote_direct_share.as_deref() != Some(mid.as_str())
        && peer_receives_share_on(peer, &mid, camera_mid, plan)
    {
        sync_remote_direct_share(
            remote_direct_share,
            Some(&mid),
            true,
            peer_mri,
            router,
            control,
        );
    }
}

pub(super) fn undo_deferred_drive_changes(
    s: &mut DriveState,
    options: &CallOptions,
    live: &Live,
    control: &mut CallControl,
    timeline: &Timeline,
) {
    let was_sharing = s.local_video.share_live();
    undo_deferred_changes(&mut s.deferred_changes, &mut s.local_video, control);
    if was_sharing && !s.local_video.share_live() {
        settle_ended_share(s, options, live, control, timeline);
    }
}

pub(super) fn settle_failed_drive_escalation(
    s: &mut DriveState,
    options: &CallOptions,
    live: &Live,
    control: &mut CallControl,
    timeline: &Timeline,
    server: bool,
) {
    let was_sharing = s.local_video.share_live();
    settle_failed_escalation(
        server,
        s.layout,
        &mut s.negotiator,
        &mut s.deferred_changes,
        &mut s.local_video,
        control,
    );
    if was_sharing && !s.local_video.share_live() {
        settle_ended_share(s, options, live, control, timeline);
    }
}

pub(super) fn drop_drive_local_media(
    s: &mut DriveState,
    options: &CallOptions,
    live: &Live,
    control: &mut CallControl,
    timeline: &Timeline,
) {
    let was_sharing = s.local_video.share_live();
    drop_local_media(&mut s.local_video, control);
    if was_sharing && !s.local_video.share_live() {
        settle_ended_share(s, options, live, control, timeline);
    }
}

pub(super) fn undo_drive_change(
    s: &mut DriveState,
    options: &CallOptions,
    live: &Live,
    control: &mut CallControl,
    timeline: &Timeline,
    change: Change,
) {
    let was_share = change == Change::Share(true);
    undo_change(change, &mut s.local_video, control);
    if was_share {
        settle_ended_share(s, options, live, control, timeline);
    }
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
    // The mixer answered the offer the stop waited for. It takes a description, not an offer.
    if !s.local_video.sharing()
        && s.negotiator.path() == MediaPath::Mixer
        && take_share_stop_retry(&mut s.deferred_changes, another_offer_pending)
    {
        commands::tell_mixer_share(s, timeline);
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
            track.set_enabled(s.hears_others(control));
            s.remote_audio = Some(track.clone());
            live.record_tasks
                .push(tokio::spawn(crate::voice_meter::listen(track.clone())));
            if options.record_remote {
                live.record_tasks.push(tokio::spawn(record_track(
                    track,
                    recording.clone(),
                    options.tone_hz,
                )));
            }
        }
        let old = std::mem::replace(&mut s.current, pending.session);
        s.voice_bitrate = Default::default();
        s.out_level = Default::default();
        s.in_level = Default::default();
        s.tick_out_level = Default::default();
        s.tick_in_level = Default::default();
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
        s.remote_audio_inactive = pending.remote_audio_inactive;
        if pending.offered.is_some() || pending.answered.is_some() {
            // Escalating a 1:1 call to a conference mixer drops any prior direct remote hold.
            s.remote_hold = false;
            commands::settle_direct_hold(s, control);
        }
        // A microphone that is not live yet starts in `settle_microphone`, with this new peer.
        if s.remote_audio.is_some()
            && s.playout_enabled()
            && (s.software_audio.is_some() || !s.mic.pending())
        {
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
        } else if s.software_audio.is_none()
            && let Err(error) = swap_audio_track(&s.current.peer, &s.track)
        {
            timeline.record("microphone track not carried over", error.to_string());
        }
        mic_start::silence_sent_audio(s, live, control);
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
                drop_drive_local_media(s, options, live, control, timeline);
            }
            s.next = pending.or(s.next.take());
        }
    }

    Ok(DriveStep::Stay)
}

/// The ids of the pictures come with the roster, the seats over the data channel, in any order.
fn send_seats(s: &DriveState, control: &CallControl) {
    if let Some(bot) = s.roster.together_bot() {
        control.send(CallUpdate::TogetherSeats(
            s.seat_plan.seats(bot.compositions),
        ));
    }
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
                    s.remote_audio_inactive = is_audio_inactive(&acceptance.sdp);
                    mic_start::silence_sent_audio(s, live, control);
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
                            end_share(
                                s,
                                options,
                                live,
                                control,
                                timeline,
                                ShareEnd::Refusal(notice),
                            );
                        }
                        for line in &pending.signaled.lines {
                            if line.role == LineRole::ScreenShare {
                                for mid in &line.browser_mids {
                                    remember_share_mid(&mut s.layout_plan, mid);
                                }
                            }
                        }
                        let local_camera_mid = s.local_video.camera_mid();
                        let camera_mid = s
                            .direct_video_mid
                            .as_deref()
                            .or(local_camera_mid.as_deref());
                        let confirm_remote_share = confirms_same_peer_direct_share(
                            answer.from_mixer,
                            &pending.change,
                            s.signaling_hold(),
                        );
                        reconcile_same_peer_direct_share(
                            &mut s.current,
                            s.layout,
                            confirm_remote_share,
                            camera_mid,
                            &s.layout_plan,
                            &mut s.remote_direct_share,
                            s.peer_mri.as_deref(),
                            s.video.router(),
                            control,
                        );
                        if let Some(url) = answer.links.get("mediaAcknowledgement") {
                            let _ = s
                                .remote
                                .signaling
                                .post_empty("POST mediaAcknowledgement", url)
                                .await;
                        }
                        if !answer.from_mixer {
                            s.local_video.forget_stopped_share_line();
                        }
                        s.remote_audio_inactive = is_audio_inactive(&answer.sdp);
                        match pending.change {
                            Change::Hold { .. } | Change::Resume if s.is_meeting => {
                                let held = matches!(pending.change, Change::Hold { .. });
                                if s.meeting_hold.answered(held) && !control.switch_hold_waits() {
                                    commands::set_meeting_media_hold(
                                        s, false, options, live, control, timeline,
                                    );
                                } else {
                                    mic_start::silence_sent_audio(s, live, control);
                                }
                            }
                            Change::Hold { .. } | Change::Resume => {
                                s.direct_hold_answered(matches!(
                                    pending.change,
                                    Change::Hold { .. }
                                ));
                                if !s.local_hold {
                                    // An inactive offer during our hold may only have mirrored it.
                                    s.remote_hold = is_hold(&answer.sdp).unwrap_or(false);
                                }
                                // The accepted offer had the camera off.
                                s.camera_stop_untold &= !s.local_hold;
                                // A mute that came while the answer was on its way counts.
                                mic_start::silence_sent_audio(s, live, control);
                                // Before the requests below, which can take a while.
                                commands::settle_direct_hold(s, control);
                            }
                            // A hold may have stopped the camera since the offer.
                            Change::Camera(on) => {
                                control.send(CallUpdate::Camera(on && s.local_video.camera_on()));
                                mic_start::silence_sent_audio(s, live, control);
                            }
                            Change::Share(_) | Change::IceRestart => {
                                mic_start::silence_sent_audio(s, live, control);
                            }
                        }
                        if share_stopped && !answer.from_mixer && s.local_video.share_sending() {
                            commands::offer_share_stop(s, timeline).await;
                        }
                        if answer.from_mixer {
                            let old = s.media_links.get("updateMediaDescriptions").cloned();
                            s.media_links.extend(answer.links.clone());
                            follow_description_link(s, old.as_ref(), false, timeline);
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
                                    drop_drive_local_media(s, options, live, control, timeline);
                                }
                                s.next = pending.or(s.next.take());
                            }
                        }
                    }
                    Err(error) => {
                        timeline.record("same-peer answer rejected", error.to_string());
                        rollback_offer(&s.current.peer).await;
                        if !s.is_meeting || !s.meeting_hold.answer_missing(&pending.change) {
                            undo_drive_change(s, options, live, control, timeline, pending.change);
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
                            pending.remote_audio_inactive = is_audio_inactive(&answer.sdp);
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
                            drop_drive_local_media(s, options, live, control, timeline);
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
                    match answer_on_new_peer(
                        &s.factory,
                        &s.grant,
                        options,
                        outgoing_track(s.software_audio.as_ref(), &s.track),
                        &renegotiation.sdp,
                        s.is_meeting && s.signaling_hold(),
                        s.local_video.camera_on(),
                        s.local_video.camera_on().then_some(&camera_track),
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
                                answer_share_modality(
                                    false,
                                    s.local_video.share_live(),
                                    false,
                                    false,
                                    s.local_hold,
                                ),
                                None,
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
                                        remote_audio_inactive: is_audio_inactive(
                                            &renegotiation.sdp,
                                        ),
                                    });
                                    Ok(())
                                }
                                Err(error) => {
                                    close_pending_peer(&session.peer);
                                    if s.next.is_none() {
                                        s.negotiator.server_escalation_failed();
                                        undo_deferred_drive_changes(
                                            s, options, live, control, timeline,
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
                                undo_deferred_drive_changes(s, options, live, control, timeline);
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
                    // The new peer gets the screen from `set_lines` when it takes over.
                    let keep_screen_off = on_pending && s.direct_hold(control);
                    let was_sending_share = !on_pending
                        && s.layout == Layout::OneToOne
                        && s.local_video.share_sending();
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
                        (s.local_video.share_live() && !keep_screen_off).then_some(&share_track),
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
                            let held = is_hold(&renegotiation.sdp).unwrap_or(false);
                            let incoming_audio_inactive = is_audio_inactive(&renegotiation.sdp);
                            if !on_pending && incoming_audio_inactive {
                                // Silence before awaiting the answer POST so no RTP leaks while
                                // libwebrtc keeps the send stream locally `sendrecv`.
                                s.remote_audio_inactive = true;
                                mic_start::silence_sent_audio(s, live, control);
                            }
                            let remote_shares = answered.receiving_share_mid.is_some();
                            let our_start_waits = s
                                .glare_resend
                                .as_ref()
                                .is_some_and(|retry| retry.change == Change::Share(true));
                            let end = if on_pending || s.layout != Layout::OneToOne {
                                None
                            } else if (our_start_waits || s.local_hold)
                                && remote_shares
                                && s.remote_direct_share.is_none()
                                && s.local_video.share_live()
                            {
                                // Both started at once and Teams took theirs, or they start while
                                // our hold keeps the line from sending. Somebody who presented
                                // before our start is one we meant to replace.
                                stop_unanswered_share(&mut s.local_video);
                                Some(ShareEnd::Takeover(ShareStolenReason::RemotePresenter))
                            } else if s.local_hold
                                && !remote_shares
                                && s.local_video.has_share_line()
                            {
                                // The offer only mirrors our hold. Resume offers the share again.
                                None
                            } else {
                                stop_direct_share_after_offer(
                                    &mut s.local_video,
                                    was_sending_share,
                                    remote_shares,
                                    held,
                                )
                            };
                            if let Some(end) = end {
                                if s.glare_resend
                                    .as_ref()
                                    .is_some_and(|retry| retry.change == Change::Share(true))
                                {
                                    s.glare_resend = None;
                                }
                                end_share(s, options, live, control, timeline, end);
                            }
                            let old_link = s.media_links.get("updateMediaDescriptions").cloned();
                            if !on_pending {
                                s.media_links.extend(renegotiation.links.clone());
                            }
                            let (session, leg_links) =
                                if let Some(pending) = s.next.as_mut().filter(|_| on_pending) {
                                    pending.leg_links.extend(renegotiation.links.clone());
                                    (&mut pending.session, &mut pending.leg_links)
                                } else {
                                    (&mut s.current, &mut s.media_links)
                                };
                            let direct_answer = !on_pending
                                && s.layout == Layout::OneToOne
                                && s.negotiator.path() == MediaPath::Direct;
                            let answer_sharing = answer_share_modality(
                                direct_answer,
                                s.local_video.share_live(),
                                s.local_video.share_sending(),
                                answered.receiving_share_mid.is_some(),
                                s.local_hold,
                            );
                            let direct_share = (!on_pending && s.layout == Layout::OneToOne)
                                .then(|| answered.receiving_share_mid.clone())
                                .flatten();
                            let sent = send_media_answer(
                                session,
                                &s.remote,
                                &s.links,
                                &renegotiation.links,
                                &answered,
                                &s.media_leg_id,
                                answer_sharing,
                                direct_share,
                            )
                            .await;
                            if let Ok((extra, keys)) = &sent {
                                absorb_answered_links(leg_links, extra, timeline, keys);
                            }
                            if !on_pending {
                                // The answer's response can name a newer link than the offer.
                                follow_description_link(s, old_link.as_ref(), false, timeline);
                                remember_share_mids(&mut s.layout_plan, &answered.remote);
                                if s.layout == Layout::OneToOne {
                                    prune_non_share_direct_mids(
                                        &mut s.current,
                                        &mut s.layout_plan,
                                        &answered.remote,
                                    );
                                }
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
                                s.local_video.forget_stopped_share_line();
                                if !s.local_video.has_share_line()
                                    && !s.local_video.share_sending()
                                    && sent.is_ok()
                                {
                                    // Our answer already told them that we do not present.
                                    s.glare_resend
                                        .take_if(|retry| retry.change == Change::Share(false));
                                    s.deferred_changes
                                        .retain(|change| *change != Change::Share(false));
                                }
                                if let Err(error) = adopt_negotiated_share(
                                    &s.current.peer,
                                    &s.factory,
                                    &answered.remote,
                                    &mut s.local_video,
                                ) {
                                    timeline.record("sharing line not attached", error.to_string());
                                    if s.local_video.share_live() {
                                        stop_unanswered_share(&mut s.local_video);
                                        if s.glare_resend.as_ref().is_some_and(|retry| {
                                            retry.change == Change::Share(true)
                                        }) {
                                            s.glare_resend = None;
                                        }
                                        end_share(
                                            s,
                                            options,
                                            live,
                                            control,
                                            timeline,
                                            ShareEnd::Refusal(notice_with_detail(
                                                SHARING_START_NOTICE,
                                                error,
                                            )),
                                        );
                                    }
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
                                sync_remote_direct_share(
                                    &mut s.remote_direct_share,
                                    answered.receiving_share_mid.as_deref(),
                                    sent.is_ok(),
                                    s.peer_mri.as_deref(),
                                    s.video.router(),
                                    control,
                                );
                                if !offer_sends_video(&renegotiation.sdp)
                                    && let Some(key) = main_video_mid(&answered.remote)
                                        .and_then(|mid| s.video.router().key_for(&mid))
                                {
                                    control.video.forget(&key);
                                    control.send(CallUpdate::VideoStopped(key));
                                }
                            }
                            if on_pending {
                                if sent.is_ok()
                                    && let Some(pending) = s.next.as_mut()
                                {
                                    pending.remote_audio_inactive = incoming_audio_inactive;
                                }
                            } else {
                                if !s.is_meeting {
                                    s.remote_hold = held;
                                }
                                if sent.is_ok() || incoming_audio_inactive {
                                    s.remote_audio_inactive = incoming_audio_inactive;
                                    mic_start::silence_sent_audio(s, live, control);
                                }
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
            let in_roster_before =
                (s.roster.members().iter()).any(|member| member.mri == s.own_mri);
            let server_muted_before = s.muted
                && s.roster
                    .members()
                    .iter()
                    .any(|member| member.mri == s.own_mri && member.server_muted);
            if !snapshot && let Some(detail) = recovery.roster_push(&s.roster, &body) {
                timeline.record("callback recovery", detail);
                inner.record_recovery(detail);
            }
            follow_interpretation(s, control, &body);
            follow_green_room(s, control, &body);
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
                match s.roster.together_bot() {
                    Some(_) if !s.seat_plan.is_empty() => send_seats(s, control),
                    Some(_) => commands::ask_for_seats(s),
                    None => s.seat_plan = SeatPlan::default(),
                }
                follow_roster_consent(s, live, control, timeline);
                let own_server_muted = s
                    .roster
                    .members()
                    .iter()
                    .any(|member| member.mri == s.own_mri && member.server_muted);
                let decision = sync_server_mute(own_server_muted, s.muted, s.server_mute_cleared);
                s.server_mute_cleared = decision.cleared;
                if own_server_muted && !server_muted_before {
                    s.consent.forget_microphone();
                }
                if decision.silence_without_signal
                    && let Some(audio) = live.audio.as_ref()
                {
                    silence_for_server_mute(audio, s.software_audio.as_ref(), control);
                    s.muted = true;
                    if in_roster_before {
                        control.send(CallUpdate::Notice(MUTED_BY_SOMEONE_NOTICE.into()));
                    }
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
                    commands::stop_mixer_share(
                        s,
                        options,
                        live,
                        control,
                        timeline,
                        ShareEnd::Takeover(reason),
                    );
                }
                announced_shares::follow(s, options, live, control, timeline);
                own_board::follow_roster(s);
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
                let spoken_language = s
                    .roster
                    .caption_bot()
                    .and_then(|bot| bot.spoken_language.clone());
                if let Some(language) =
                    spoken_language.filter(|language| s.spoken_language.as_ref() != Some(language))
                {
                    s.spoken_language = Some(language.clone());
                    control.send(CallUpdate::SpokenLanguage(language));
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
        Ok(CallEvent::AddParticipantSuccess(_)) if s.merge_pending && !s.bot_pending => {
            s.merge_pending = false;
            timeline.record("merge calls", "done");
            control.send(CallUpdate::MergeResult { succeeded: true });
        }
        Ok(CallEvent::AddParticipantFailure(body)) => {
            let bot_add = s.bot_pending;
            s.bot_pending = false;
            if !bot_add && std::mem::take(&mut s.merge_pending) {
                timeline.record("merge calls failed", outcome_summary(&body));
                control.send(CallUpdate::MergeResult { succeeded: false });
                return Ok(DriveStep::Next);
            }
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
            apply_conversation_update(s, live, control, timeline, &body);
        }
        Ok(CallEvent::LocalParticipantUpdate(body)) => {
            if let Some(open) = breakout::open_rooms(&body) {
                control.send(CallUpdate::OpenBreakoutRooms(open));
            }
            if let Some(managers) = breakout::managers(&body) {
                control.send(CallUpdate::BreakoutManagers(managers));
            }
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
            announced_shares::on_update(s, options, live, control, timeline, &body);
        }
        Ok(CallEvent::AddModalitySuccess(body)) => own_board::on_started(s, body),
        Ok(CallEvent::AddModalityFailure(body)) => own_board::on_refused(s, body),
        Ok(CallEvent::ContentShareEnd(body)) => {
            own_board::on_ended(s, &body);
            announced_shares::on_end(s, options, live, control, timeline, &body);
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
                        undo_drive_change(s, options, live, control, timeline, pending.change);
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
                    drop_drive_local_media(s, options, live, control, timeline);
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
                && pending.session.acknowledge(&tag).is_some()
            {
                pending.leg_links.extend(ack.links);
                pending.retargeted = true;
            } else if let Some(acked) = s.current.acknowledge(&tag) {
                let local_camera_mid = s.local_video.camera_mid();
                let camera_mid = s
                    .direct_video_mid
                    .as_deref()
                    .or(local_camera_mid.as_deref());
                apply_acked_direct_share(
                    &s.current.peer,
                    acked.direct_share,
                    s.layout,
                    camera_mid,
                    &s.layout_plan,
                    &mut s.remote_direct_share,
                    s.peer_mri.as_deref(),
                    s.video.router(),
                    control,
                );
                if !ack.links.is_empty() {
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
                    follow_description_link(s, old_update.as_ref(), true, timeline);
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
                    sync_share_software_audio(s, options, live, control, timeline);
                }
                settle_failed_drive_escalation(
                    s,
                    options,
                    live,
                    control,
                    timeline,
                    pending.offered.is_none(),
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
        Ok(CallEvent::UpdateMeetingStatesStatus(body)) => {
            match s.meeting_timer.handle_status_response(&body) {
                TimerStatusOutcome::Ignored | TimerStatusOutcome::Confirmed(None) => {}
                TimerStatusOutcome::Confirmed(Some(state)) => {
                    control.send(CallUpdate::MeetingTimer(state));
                }
                TimerStatusOutcome::Failed { rolled_back } => {
                    timeline.record("meeting timer rejected", body.to_string());
                    control.send(CallUpdate::MeetingTimer(rolled_back));
                    control.send(CallUpdate::Notice(MEETING_TIMER_FAILED_NOTICE.into()));
                }
            }
        }
        Ok(CallEvent::MeetingGroupStatus(body)) => {
            let refused = (s.group_request.as_ref()).and_then(|request| request.refused(&body));
            match refused {
                Some(true) => {
                    timeline.record("language group refused", body.to_string());
                    take_language_back(s, control);
                }
                Some(false) => s.group_request = None,
                None => {}
            }
        }
        Ok(CallEvent::MeetingLiveStateStatus(body)) => {
            if s.green_room.answered(&body) {
                timeline.record("meeting start refused", body.to_string());
                control.send(CallUpdate::Notice(START_MEETING_FAILED_NOTICE.into()));
            }
            control.send(CallUpdate::GreenRoom(s.green_room.clone()));
        }
        Ok(CallEvent::ParticipantPropertiesStatus(body)) => {
            s.rename_request = None;
            if rename_refused(&body) {
                timeline.record("rename refused", "");
                control.send(CallUpdate::Notice(RENAME_FAILED_NOTICE.into()));
            }
        }
        Ok(_) => {}
        Err(error) => {
            timeline.record("callback not understood", error.to_string());
        }
    }

    Ok(DriveStep::Stay)
}

pub(super) fn take_language_back(s: &mut DriveState, control: &CallControl) {
    if let Some(request) = s.group_request.take() {
        s.interpretation.choose(request.before);
        control.send(CallUpdate::Interpretation(s.interpretation.clone()));
        control.send(CallUpdate::Notice(LISTEN_TO_FAILED_NOTICE.into()));
    }
}

pub(super) fn follow_interpretation(
    s: &mut DriveState,
    control: &CallControl,
    body: &serde_json::Value,
) {
    // A roster sent before the server knows the new group would turn the choice back.
    let chosen = (s.group_request.is_some()).then(|| s.interpretation.clone());
    let own_endpoint = &s.participant.endpoint_id;
    let changed = s.interpretation.apply(body, &s.own_mri, own_endpoint);
    if let Some(before) = chosen {
        s.interpretation
            .choose(before.chosen().map(|group| group.id.clone()));
    }
    if changed {
        control.send(CallUpdate::Interpretation(s.interpretation.clone()));
    }
}

pub(super) fn follow_green_room(
    s: &mut DriveState,
    control: &CallControl,
    body: &serde_json::Value,
) {
    let own_endpoint = &s.participant.endpoint_id;
    if s.green_room.apply(body, &s.own_mri, own_endpoint) {
        control.send(CallUpdate::GreenRoom(s.green_room.clone()));
    }
}

/// The user can have consented before a rejoin or on another device.
fn follow_roster_consent(
    s: &mut DriveState,
    live: &Live,
    control: &CallControl,
    timeline: &Timeline,
) {
    let consented = s.roster.consented_to_recording(&s.own_mri);
    if let Some(required) = s.recording_status.follow_roster_consent(consented) {
        require_consent(s, live, control, timeline, required);
    }
}

fn require_consent(
    s: &mut DriveState,
    live: &Live,
    control: &CallControl,
    timeline: &Timeline,
    required: bool,
) {
    if required {
        consent::ask(s, live, control, timeline);
    } else {
        consent::withdraw(s, control, timeline);
    }
}

/// Meeting state from a conversationUpdate, or from the conversation answer at join: Teams runs
/// both through one handler, so a consent that is already required stops media from the start.
pub(super) fn apply_conversation_update(
    s: &mut DriveState,
    live: &Live,
    control: &CallControl,
    timeline: &Timeline,
    body: &serde_json::Value,
) {
    if let Some((thread, message_id)) = chat_group(body) {
        if s.meeting_chat.as_ref() != Some(&thread) {
            control.send(CallUpdate::MeetingChat(thread.clone()));
            s.meeting_chat = Some(thread.clone());
            s.meeting_chat_post = None;
        }
        if let Some(message_id) = message_id {
            let next_post = (thread.clone(), message_id.clone());
            if s.meeting_chat_post.as_ref() != Some(&next_post) {
                control.send(CallUpdate::MeetingChatPost {
                    thread_id: thread,
                    message_id,
                });
                s.meeting_chat_post = Some(next_post);
            }
        }
    }
    follow_interpretation(s, control, body);
    follow_green_room(s, control, body);
    if s.capability.apply(body) {
        control.send(CallUpdate::Capability(s.capability));
    }
    follow_roster_consent(s, live, control, timeline);
    let change = s.recording_status.apply(body);
    s.capture_notice.observe(change, std::time::Instant::now());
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
        require_consent(s, live, control, timeline, required);
    }
    if let Some(timer) = s.meeting_timer.apply(body) {
        control.send(CallUpdate::MeetingTimer(timer));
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
        PeerEvent::RelayError(error) => timeline.record("relay not usable", error),
        PeerEvent::Ice(ice_state) => {
            timeline.record("ICE state", format!("{ice_state:?}"));
            if ice_state == IceConnectionState::Checking {
                record_slow_connection(s.current.peer.clone(), timeline.clone());
            }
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
            remote_track.set_enabled(s.hears_others(control));
            let had_far_end = s.remote_audio.replace(remote_track.clone()).is_some();
            live.record_tasks
                .push(tokio::spawn(crate::voice_meter::listen(
                    remote_track.clone(),
                )));
            if !had_far_end && s.software_audio.is_some() && s.playout_enabled() {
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
            let message = s.depacketizer.push(&frame);
            if let Some(message) = &message
                && message.data_id == TOGETHER_DATA_ID
            {
                if let Some(news) = parse_together_message(&message.payload) {
                    control.send(CallUpdate::TogetherScene(news));
                }
                match s.seat_plan.read(&message.payload) {
                    SeatChange::Changed => send_seats(s, control),
                    SeatChange::Missed => {
                        send_seats(s, control);
                        commands::ask_for_seats(s);
                    }
                    SeatChange::None => {}
                }
            }
            if let Some(message) = message
                && message.data_id == CAPTIONS_DATA_ID
            {
                for entry in parse_caption_message(&message.payload) {
                    if s.caption_flow.text_arrived() {
                        s.caption_deadline = None;
                        control.send(CallUpdate::Captions(CaptionState::On));
                    }
                    control.send(CallUpdate::Caption(named_caption(entry, &s.roster)));
                }
                for detection in parse_language_detections(&message.payload) {
                    let started_by = s
                        .roster
                        .caption_bot()
                        .and_then(|bot| bot.transcript_by.as_deref());
                    control.send(CallUpdate::LanguageDetected {
                        detection,
                        transcript_is_mine: started_by == Some(s.own_mri.as_str()),
                    });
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
            remote_track.set_enabled(s.hears_others(control));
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
                    sync_share_software_audio(s, options, live, control, timeline);
                }
                settle_failed_drive_escalation(
                    s,
                    options,
                    live,
                    control,
                    timeline,
                    pending.offered.is_none(),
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

#[cfg(test)]
mod share_sync_tests {
    use super::super::peer_sdp::re_offer_tests::REMOTE_SHARE;
    use super::*;
    use libwebrtc::audio_source::native::NativeAudioSource;
    use libwebrtc::peer_connection_factory::native::PeerConnectionFactoryExt;

    const OFFER: &str = include_str!("../../tests/fixtures/teams_p2p_offer.sdp");

    async fn answered_direct_share_session() -> (PeerSession, String, OfferPlan) {
        let factory = devices::shared_factory();
        let peer = factory
            .create_peer_connection(RtcConfiguration::default())
            .unwrap();
        let source = NativeAudioSource::new(AudioSourceOptions::default(), SAMPLE_RATE, 1, 100);
        let microphone = factory.create_audio_track("microphone", source);
        let offer = format!(
            "{}\r\n{REMOTE_SHARE}",
            OFFER
                .replace(
                    "a=group:BUNDLE audio_0 video_1",
                    "a=group:BUNDLE audio_0 video_1 video_2",
                )
                .trim_end()
        );
        let answered = answer_offer_with(
            &peer,
            Some(&microphone),
            &offer,
            None,
            AnswerVideo::Receive,
            None,
            None,
            false,
            None,
            false,
            false,
            false,
        )
        .await
        .unwrap();
        let plan = answered.remote.plan();
        let share_mid = answered
            .receiving_share_mid
            .expect("answered direct offer must report receiving_share_mid");
        let (_sender, events) = mpsc::unbounded_channel();
        let session = PeerSession {
            peer,
            pending_acks: Vec::new(),
            scripted_state: None,
            held_camera_mid: None,
            events,
            data_channel: None,
            gathered: Gathered::default(),
        };
        (session, share_mid, plan)
    }

    #[test]
    fn failed_media_answer_does_not_publish_new_remote_share_but_clears_stale_one() {
        let (mut handle, control) = crate::control::call_channel();
        let router = VideoRouter::default();
        let peer_mri = Some("8:orgid:peer");

        // Failed answer to a takeover re-offer must not install or announce a new remote share.
        let mut remote_direct_share = None;
        sync_remote_direct_share(
            &mut remote_direct_share,
            Some("0"),
            false,
            peer_mri,
            &router,
            &control,
        );
        assert_eq!(remote_direct_share, None);
        assert_eq!(router.key_for("0"), None);
        assert!(handle.updates.try_recv().is_err());

        // Successful answer installs the route and announces the presenter.
        sync_remote_direct_share(
            &mut remote_direct_share,
            Some("0"),
            true,
            peer_mri,
            &router,
            &control,
        );
        assert_eq!(remote_direct_share.as_deref(), Some("0"));
        assert_eq!(router.key_for("0"), Some(VideoKey::Screen));
        assert!(matches!(
            handle.updates.try_recv().ok(),
            Some(CallUpdate::ScreenShare(Some(mri))) if mri == "8:orgid:peer"
        ));

        // Failed answer to an unrelated re-offer keeping the same share mid leaves it alone.
        sync_remote_direct_share(
            &mut remote_direct_share,
            Some("0"),
            false,
            peer_mri,
            &router,
            &control,
        );
        assert_eq!(remote_direct_share.as_deref(), Some("0"));
        assert_eq!(router.key_for("0"), Some(VideoKey::Screen));
        assert!(handle.updates.try_recv().is_err());

        // Failed answer when the old incoming share is replaced by a different mid clears the stale
        // route without publishing the unacknowledged replacement.
        sync_remote_direct_share(
            &mut remote_direct_share,
            Some("2"),
            false,
            peer_mri,
            &router,
            &control,
        );
        assert_eq!(remote_direct_share, None);
        assert_eq!(router.key_for("0"), None);
        assert_eq!(router.key_for("2"), None);
        assert!(matches!(
            handle.updates.try_recv().ok(),
            Some(CallUpdate::ScreenShare(None))
        ));

        // Re-install and verify failed answer when peer stops sharing still clears stale route.
        sync_remote_direct_share(
            &mut remote_direct_share,
            Some("2"),
            true,
            peer_mri,
            &router,
            &control,
        );
        let _ = handle.updates.try_recv();
        sync_remote_direct_share(
            &mut remote_direct_share,
            None,
            false,
            peer_mri,
            &router,
            &control,
        );
        assert_eq!(remote_direct_share, None);
        assert_eq!(router.key_for("2"), None);
        assert!(matches!(
            handle.updates.try_recv().ok(),
            Some(CallUpdate::ScreenShare(None))
        ));
    }

    #[tokio::test]
    async fn uncertain_media_answer_failure_installs_pending_direct_share_on_empty_links_ack() {
        let cases: [(&str, fn() -> Error); 4] = [
            ("HTTP 0", || {
                crate::signaling::signaling_response_error("POST mediaAnswer", 0, "")
            }),
            ("HTTP 408", || {
                crate::signaling::signaling_response_error("POST mediaAnswer", 408, "timeout")
            }),
            ("HTTP 503", || {
                crate::signaling::signaling_response_error("POST mediaAnswer", 503, "unavailable")
            }),
            ("WriteInterrupted", || {
                Error::Session(session::Error::WriteInterrupted("connection lost".into()))
            }),
        ];
        for (label, make_error) in cases {
            let (mut session, share_mid, plan) = answered_direct_share_session().await;
            let (mut handle, control) = crate::control::call_channel();
            let router = VideoRouter::default();
            let peer_mri = Some("8:orgid:peer");
            let mut remote_direct_share = None;

            let lost_response: Result<serde_json::Value> = Err(make_error());
            session.note_answer(Some("ack1".into()), Some(share_mid.clone()), &lost_response);
            sync_remote_direct_share(
                &mut remote_direct_share,
                Some(&share_mid),
                false,
                peer_mri,
                &router,
                &control,
            );
            assert_eq!(remote_direct_share, None, "{label}");
            assert_eq!(router.key_for(&share_mid), None, "{label}");
            assert!(handle.updates.try_recv().is_err(), "{label}");
            assert_eq!(
                session.pending_acks,
                vec![PendingAnswerAck {
                    tag: "ack1".into(),
                    direct_share: Some(share_mid.clone()),
                }],
                "{label}: pending direct_share must be retained with pending_acks"
            );

            // Direct 1:1 MediaAcknowledgement carries empty links, yet acknowledging the retained
            // tag must still install the pending direct share route.
            let acked = session
                .acknowledge("ack1")
                .expect("pending ack must be retained");
            apply_acked_direct_share(
                &session.peer,
                acked.direct_share,
                Layout::OneToOne,
                Some("video_1"),
                &plan,
                &mut remote_direct_share,
                peer_mri,
                &router,
                &control,
            );
            assert!(session.pending_acks.is_empty(), "{label}");
            assert_eq!(
                remote_direct_share.as_deref(),
                Some(share_mid.as_str()),
                "{label}"
            );
            assert_eq!(
                router.key_for(&share_mid),
                Some(VideoKey::Screen),
                "{label}"
            );
            assert!(
                matches!(
                    handle.updates.try_recv().ok(),
                    Some(CallUpdate::ScreenShare(Some(mri))) if mri == "8:orgid:peer"
                ),
                "{label}: ScreenShare(Some) announced on ack"
            );
            session.peer.close();
        }
    }

    #[tokio::test]
    async fn back_to_back_uncertain_answers_retain_earlier_ack_until_newer_confirms() {
        let (mut session, share_mid, plan) = answered_direct_share_session().await;
        let (mut handle, control) = crate::control::call_channel();
        let router = VideoRouter::default();
        let peer_mri = Some("8:orgid:peer");
        let mut remote_direct_share = None;

        let lost: Result<serde_json::Value> = Err(crate::signaling::signaling_response_error(
            "POST mediaAnswer",
            503,
            "",
        ));
        // Answer A is uncertain (delivered to Teams, HTTP response lost) and Answer B is also
        // uncertain (actually lost on the wire). Teams acknowledges A.
        session.note_answer(Some("ack-a".into()), Some(share_mid.clone()), &lost);
        session.note_answer(Some("ack-b".into()), None, &lost);
        let acked = session
            .acknowledge("ack-a")
            .expect("earlier uncertain ack-a must remain matchable");
        apply_acked_direct_share(
            &session.peer,
            acked.direct_share,
            Layout::OneToOne,
            Some("video_1"),
            &plan,
            &mut remote_direct_share,
            peer_mri,
            &router,
            &control,
        );
        assert_eq!(remote_direct_share.as_deref(), Some(share_mid.as_str()));
        assert_eq!(router.key_for(&share_mid), Some(VideoKey::Screen));
        assert!(matches!(
            handle.updates.try_recv().ok(),
            Some(CallUpdate::ScreenShare(Some(mri))) if mri == "8:orgid:peer"
        ));

        // Conversely, when Teams acknowledges newer uncertain Answer B, older Answer A is drained
        // so a late ack for A is ignored.
        session.pending_acks.clear();
        session.note_answer(Some("ack-a".into()), Some(share_mid.clone()), &lost);
        session.note_answer(Some("ack-b".into()), None, &lost);
        assert!(session.acknowledge("ack-b").is_some());
        assert!(session.acknowledge("ack-a").is_none());
        session.peer.close();
    }

    #[tokio::test]
    async fn definite_signaling_rejection_preserves_earlier_uncertain_answer_and_rejects_standalone()
     {
        let cases: [(&str, fn() -> Error); 4] = [
            ("HTTP 400", || {
                crate::signaling::signaling_response_error("POST mediaAnswer", 400, "bad request")
            }),
            ("HTTP 403", || {
                crate::signaling::signaling_response_error("POST mediaAnswer", 403, "forbidden")
            }),
            ("HTTP 415", || {
                crate::signaling::signaling_response_error(
                    "POST mediaAnswer",
                    415,
                    "NotAcceptableLocally",
                )
            }),
            ("pre-dispatch Cdp", || {
                Error::Session(session::Error::Cdp("websocket connect failed".into()))
            }),
        ];
        for (label, make_error) in cases {
            // Standalone definite rejection retains no pending ack and installs nothing.
            let (mut session, share_mid, plan) = answered_direct_share_session().await;
            let (mut handle, control) = crate::control::call_channel();
            let router = VideoRouter::default();
            let peer_mri = Some("8:orgid:peer");
            let mut remote_direct_share = None;

            let rejected: Result<serde_json::Value> = Err(make_error());
            session.note_answer(Some("rejected".into()), Some(share_mid.clone()), &rejected);
            sync_remote_direct_share(
                &mut remote_direct_share,
                Some(&share_mid),
                false,
                peer_mri,
                &router,
                &control,
            );
            assert!(session.pending_acks.is_empty(), "{label}: standalone");
            assert_eq!(remote_direct_share, None, "{label}: standalone rejection");
            assert!(
                session.acknowledge("rejected").is_none(),
                "{label}: standalone rejection"
            );
            assert!(handle.updates.try_recv().is_err(), "{label}: standalone");

            // Answer 1 has an uncertain result (retaining tag 1 + share MID). Answer 2 is
            // definitely rejected and must leave BOTH tag 1 and its pending share MID intact so a
            // late MediaAcknowledgement for tag 1 still installs the remote share cleanly.
            let lost: Result<serde_json::Value> = Err(crate::signaling::signaling_response_error(
                "POST mediaAnswer",
                503,
                "",
            ));
            session.note_answer(Some("earlier".into()), Some(share_mid.clone()), &lost);
            sync_remote_direct_share(
                &mut remote_direct_share,
                Some(&share_mid),
                false,
                peer_mri,
                &router,
                &control,
            );
            assert_eq!(
                session.pending_acks,
                vec![PendingAnswerAck {
                    tag: "earlier".into(),
                    direct_share: Some(share_mid.clone()),
                }],
                "{label}: answer 1 retained"
            );

            let rejected: Result<serde_json::Value> = Err(make_error());
            session.note_answer(Some("rejected".into()), Some("video_99".into()), &rejected);
            sync_remote_direct_share(
                &mut remote_direct_share,
                Some("video_99"),
                false,
                peer_mri,
                &router,
                &control,
            );
            assert_eq!(
                session.pending_acks,
                vec![PendingAnswerAck {
                    tag: "earlier".into(),
                    direct_share: Some(share_mid.clone()),
                }],
                "{label}: definite rejection must keep earlier tag and pending share intact"
            );
            assert_eq!(remote_direct_share, None, "{label}");
            assert!(session.acknowledge("rejected").is_none(), "{label}");

            let acked = session
                .acknowledge("earlier")
                .expect("earlier pending ack must still match");
            apply_acked_direct_share(
                &session.peer,
                acked.direct_share,
                Layout::OneToOne,
                Some("video_1"),
                &plan,
                &mut remote_direct_share,
                peer_mri,
                &router,
                &control,
            );
            assert_eq!(
                remote_direct_share.as_deref(),
                Some(share_mid.as_str()),
                "{label}: ack for answer 1 installs its pending share"
            );
            assert_eq!(
                router.key_for(&share_mid),
                Some(VideoKey::Screen),
                "{label}"
            );
            assert!(
                matches!(
                    handle.updates.try_recv().ok(),
                    Some(CallUpdate::ScreenShare(Some(mri))) if mri == "8:orgid:peer"
                ),
                "{label}: ScreenShare(Some) emitted on ack for answer 1"
            );
            session.peer.close();
        }
    }

    #[tokio::test]
    async fn subsequent_answer_or_offer_clears_stale_pending_direct_share() {
        let (mut session, share_mid, plan) = answered_direct_share_session().await;
        let (mut handle, control) = crate::control::call_channel();
        let router = VideoRouter::default();
        let peer_mri = Some("8:orgid:peer");
        let mut remote_direct_share = None;

        let lost: Result<serde_json::Value> = Err(crate::signaling::signaling_response_error(
            "POST mediaAnswer",
            503,
            "",
        ));
        session.note_answer(Some("stale".into()), Some(share_mid.clone()), &lost);
        sync_remote_direct_share(
            &mut remote_direct_share,
            Some(&share_mid),
            false,
            peer_mri,
            &router,
            &control,
        );
        assert_eq!(
            session.pending_acks,
            vec![PendingAnswerAck {
                tag: "stale".into(),
                direct_share: Some(share_mid.clone()),
            }]
        );

        // A subsequent successful answer with no remote share replaces pending_acks and clears the
        // stale pending direct share atomically.
        session.note_answer(Some("newer".into()), None, &Ok(serde_json::json!({})));
        sync_remote_direct_share(
            &mut remote_direct_share,
            None,
            true,
            peer_mri,
            &router,
            &control,
        );
        assert_eq!(session.pending_acks, vec![PendingAnswerAck::new("newer")]);
        assert!(session.acknowledge("stale").is_none());
        let acked = session
            .acknowledge("newer")
            .expect("newer pending ack must match");
        apply_acked_direct_share(
            &session.peer,
            acked.direct_share,
            Layout::OneToOne,
            Some("video_1"),
            &plan,
            &mut remote_direct_share,
            peer_mri,
            &router,
            &control,
        );
        assert_eq!(remote_direct_share, None);
        assert_eq!(router.key_for(&share_mid), None);
        assert!(handle.updates.try_recv().is_err());
        session.peer.close();
    }

    #[tokio::test]
    async fn same_peer_answer_promotes_confirmed_share_keeps_during_hold_and_clears_on_takeover() {
        let (mut session, share_mid, plan) = answered_direct_share_session().await;
        let (mut handle, control) = crate::control::call_channel();
        let router = VideoRouter::default();
        let peer_mri = Some("8:orgid:peer");
        let mut remote_direct_share = None;

        let lost: Result<serde_json::Value> = Err(crate::signaling::signaling_response_error(
            "POST mediaAnswer",
            408,
            "",
        ));
        session.note_answer(Some("share-ack".into()), Some(share_mid.clone()), &lost);
        sync_remote_direct_share(
            &mut remote_direct_share,
            Some(&share_mid),
            false,
            peer_mri,
            &router,
            &control,
        );

        // During a hold answer (confirm_remote_share=false), keep pending direct_share without
        // falsely promoting it while held.
        assert!(!confirms_same_peer_direct_share(
            false,
            &Change::hold(),
            false
        ));
        reconcile_same_peer_direct_share(
            &mut session,
            Layout::OneToOne,
            confirms_same_peer_direct_share(false, &Change::hold(), false),
            Some("video_1"),
            &plan,
            &mut remote_direct_share,
            peer_mri,
            &router,
            &control,
        );
        assert_eq!(remote_direct_share, None);
        assert_eq!(
            session.pending_acks[0].direct_share.as_deref(),
            Some(share_mid.as_str())
        );

        // A confirmed Resume answer clears hold even though s.signaling_hold() is still true
        // before s.local_hold updates, so it promotes the pending direct share immediately.
        assert!(confirms_same_peer_direct_share(
            false,
            &Change::Resume,
            true
        ));
        assert!(!confirms_same_peer_direct_share(
            true,
            &Change::Resume,
            true
        ));
        assert!(!confirms_same_peer_direct_share(
            false,
            &Change::Camera(true),
            true
        ));
        assert!(confirms_same_peer_direct_share(
            false,
            &Change::Camera(true),
            false
        ));
        reconcile_same_peer_direct_share(
            &mut session,
            Layout::OneToOne,
            confirms_same_peer_direct_share(false, &Change::Resume, true),
            Some("video_1"),
            &plan,
            &mut remote_direct_share,
            peer_mri,
            &router,
            &control,
        );
        assert_eq!(remote_direct_share.as_deref(), Some(share_mid.as_str()));
        assert_eq!(router.key_for(&share_mid), Some(VideoKey::Screen));
        assert_eq!(session.pending_acks[0].direct_share, None);
        assert!(matches!(
            handle.updates.try_recv().ok(),
            Some(CallUpdate::ScreenShare(Some(mri))) if mri == "8:orgid:peer"
        ));

        // If the share line is no longer receiving (e.g. a same-peer takeover offer flipped it to
        // SendOnly), reconcile_same_peer_direct_share clears both pending and active state.
        session.pending_acks = vec![PendingAnswerAck {
            tag: "stale-share".into(),
            direct_share: Some(share_mid.clone()),
        }];
        let line = peer_transceiver(&session.peer, &share_mid).unwrap();
        // As `LocalVideo::ensure_send_direction` does. `SendOnly` would offer every H264 profile WebRTC can send,
        // but the local offer also receives during a takeover, and macOS cannot decode them all.
        line.set_direction(RtpTransceiverDirection::SendRecv)
            .unwrap();
        let (browser_offer, signaled) = build_same_peer_offer(
            &session.peer,
            &plan,
            Layout::OneToOne,
            false,
            false,
            true,
            "video_1",
            None,
            Some(share_mid.clone()),
            None,
        )
        .await
        .unwrap();
        let mut answer = crate::sdp::parse(&signaled.sdp).unwrap();
        for media in &mut answer.media {
            for attribute in &mut media.attributes {
                match attribute.name.as_str() {
                    "setup" => attribute.value = Some("passive".into()),
                    "recvonly" => attribute.name = "sendonly".into(),
                    "sendonly" => attribute.name = "recvonly".into(),
                    _ => {}
                }
            }
        }
        apply_answer(
            &session.peer,
            &crate::sdp::write(&answer),
            &signaled,
            &browser_offer,
        )
        .await
        .unwrap();
        assert_eq!(
            peer_transceiver(&session.peer, &share_mid)
                .unwrap()
                .current_direction(),
            Some(RtpTransceiverDirection::SendOnly)
        );
        reconcile_same_peer_direct_share(
            &mut session,
            Layout::OneToOne,
            true,
            Some("video_1"),
            &plan,
            &mut remote_direct_share,
            peer_mri,
            &router,
            &control,
        );
        assert_eq!(session.pending_acks[0].direct_share, None);
        assert_eq!(remote_direct_share, None);
        assert_eq!(router.key_for(&share_mid), None);
        assert!(matches!(
            handle.updates.try_recv().ok(),
            Some(CallUpdate::ScreenShare(None))
        ));
        session.peer.close();
    }

    #[tokio::test]
    async fn delayed_ack_and_reconcile_do_not_bind_mid_reassigned_to_camera() {
        let (mut session, share_mid, mut plan) = answered_direct_share_session().await;
        let (mut handle, control) = crate::control::call_channel();
        let router = VideoRouter::default();
        let peer_mri = Some("8:orgid:peer");
        let peer_camera = VideoKey::Person("8:orgid:peer".into());
        let mut remote_direct_share = None;

        let lost: Result<serde_json::Value> = Err(crate::signaling::signaling_response_error(
            "POST mediaAnswer",
            503,
            "",
        ));
        session.note_answer(Some("stale-ack".into()), Some(share_mid.clone()), &lost);

        // Suppose the active camera moved onto `share_mid` (`video_2`) while `video_2` is still
        // receiving (`RecvOnly`). Neither a late MediaAcknowledgement nor same-peer reconciliation
        // may overwrite the camera's router entry with `VideoKey::Screen`.
        router.set(&share_mid, Some(peer_camera.clone()));
        apply_acked_direct_share(
            &session.peer,
            Some(share_mid.clone()),
            Layout::OneToOne,
            Some(&share_mid),
            &plan,
            &mut remote_direct_share,
            peer_mri,
            &router,
            &control,
        );
        assert_eq!(remote_direct_share, None);
        assert_eq!(router.key_for(&share_mid), Some(peer_camera.clone()));
        assert!(handle.updates.try_recv().is_err());

        reconcile_same_peer_direct_share(
            &mut session,
            Layout::OneToOne,
            true,
            Some(&share_mid),
            &plan,
            &mut remote_direct_share,
            peer_mri,
            &router,
            &control,
        );
        assert_eq!(remote_direct_share, None);
        assert_eq!(session.pending_acks[0].direct_share, None);
        assert_eq!(router.key_for(&share_mid), Some(peer_camera.clone()));
        assert!(handle.updates.try_recv().is_err());

        // Pruning after a re-offer reassigns `share_mid` to MainVideo removes it from `plan` and
        // clears pending acks, and clearing a stale `remote_direct_share` preserves the camera key.
        session.pending_acks = vec![PendingAnswerAck {
            tag: "older-ack".into(),
            direct_share: Some(share_mid.clone()),
        }];
        let reassigned_offer = crate::sdp::RemoteOffer {
            browser_sdp: String::new(),
            lines: vec![
                crate::sdp::SignaledLine {
                    browser_mids: vec!["audio_0".into()],
                    role: LineRole::MainAudio,
                },
                crate::sdp::SignaledLine {
                    browser_mids: vec![share_mid.clone()],
                    role: LineRole::MainVideo,
                },
            ],
        };
        prune_non_share_direct_mids(&mut session, &mut plan, &reassigned_offer);
        assert!(!plan.screen_share_mids.contains(&share_mid));
        assert_eq!(session.pending_acks[0].direct_share, None);

        remote_direct_share = Some(share_mid.clone());
        sync_remote_direct_share(
            &mut remote_direct_share,
            None,
            true,
            peer_mri,
            &router,
            &control,
        );
        assert_eq!(remote_direct_share, None);
        assert_eq!(router.key_for(&share_mid), Some(peer_camera));
        assert!(matches!(
            handle.updates.try_recv().ok(),
            Some(CallUpdate::ScreenShare(None))
        ));
        session.peer.close();
    }

    #[test]
    fn answer_share_modality_omits_screen_viewer_on_idle_direct_answers() {
        // Direct 1:1 answers match Teams TsCalling: Sharer when sending,
        // Viewer only when receiving a remote share, None when neither side shares.
        assert_eq!(
            answer_share_modality(true, false, false, false, false),
            ShareModality::None
        );
        assert_eq!(
            answer_share_modality(true, false, false, true, false),
            ShareModality::Viewer
        );
        assert_eq!(
            answer_share_modality(true, true, true, false, false),
            ShareModality::Sharer
        );
        assert_eq!(
            answer_share_modality(true, true, false, false, false),
            ShareModality::None
        );
        assert_eq!(
            answer_share_modality(true, true, true, true, true),
            ShareModality::None
        );

        // Conference, mixer, and pending escalation answers always keep
        // ScreenViewer when not locally sharing so the mixer forwards shares.
        assert_eq!(
            answer_share_modality(false, false, false, false, false),
            ShareModality::Viewer
        );
        assert_eq!(
            answer_share_modality(false, true, false, false, false),
            ShareModality::Sharer
        );
        assert_eq!(
            answer_share_modality(false, true, true, false, true),
            ShareModality::Viewer
        );
    }
}
