use super::*;

pub(super) struct NextPeer {
    pub(super) session: PeerSession,
    pub(super) offered: Option<OfferedMedia>,
    pub(super) answered: Option<AnsweredMedia>,
    pub(super) leg_links: BTreeMap<String, String>,
    pub(super) remote_audio: Option<RtcAudioTrack>,
    pub(super) reply_tags: Vec<String>,
    pub(super) deadline: Option<Instant>,
    pub(super) recovery: bool,
    pub(super) recovery_answer: Option<String>,
    pub(super) connected: bool,
    pub(super) retargeted: bool,
    pub(super) remote_audio_inactive: bool,
}

pub(super) async fn next_peer_event(next: &mut Option<NextPeer>) -> Option<PeerEvent> {
    match next {
        Some(next) => next.session.events.recv().await,
        None => std::future::pending().await,
    }
}

pub(super) fn video_possible(remote_set: bool, layout: Layout, path: MediaPath) -> bool {
    remote_set && !(layout == Layout::OneToOne && path == MediaPath::Mixer)
}

/// Whether a system-picker share has to wait for a conference upgrade before
/// the picker opens. A direct 1:1 call never does: its fresh share line gets a
/// direction only once the far side answers the same-peer offer that
/// `StartShare` sends after the pick.
pub(super) fn portal_share_needs_upgrade(
    direct: bool,
    sharing: bool,
    possible: bool,
    share_sending: bool,
) -> bool {
    !direct && !sharing && (!possible || !share_sending)
}

/// A queued share starts only once no peer escalation and no same-peer change
/// runs; starting it earlier hits "change running" and loses the source.
pub(super) fn share_may_start(
    pending: bool,
    next_is_some: bool,
    change_running: bool,
    possible: bool,
) -> bool {
    camera_may_start(pending, next_is_some || change_running, possible)
}

/// A second share click while a pick waits in the share queue would reopen
/// the picker and drop the capture that the queue is about to start, so it is
/// refused. A bound pick without a queue entry is orphaned (an escalation or
/// a failed start dropped its entry) and must not block: a new click reopens
/// the picker, and `open_portal` drops the old capture. An open picker without
/// a pick is reopened the same way.
pub(super) fn portal_share_busy(share_pending: bool, _pick_waiting: bool) -> bool {
    share_pending
}

/// Re-queuing while `next` is set spins the call task (defer -> pending -> defer...).
pub(super) fn camera_may_start(pending: bool, next_is_some: bool, possible: bool) -> bool {
    pending && !next_is_some && possible
}

/// A queued camera start holds only while its preview runs. When the button went off
/// (preview failed or stopped), nothing may start later.
pub(super) fn queued_camera_holds(pending: bool, previewing: bool) -> bool {
    pending && previewing
}

/// A camera turned on before media is connected, or while a peer escalation runs,
/// waits in `start_camera_pending` like a video call's start camera.
pub(super) fn camera_waits(on: bool, remote_set: bool, next_is_some: bool) -> bool {
    on && (!remote_set || next_is_some)
}

/// What `start_camera_pending` holds after a camera toggle. `waits` is `camera_waits`,
/// `capture_ready` says the camera already previews or sends. Off always clears it.
pub(super) fn camera_pending_after(on: bool, waits: bool, capture_ready: bool) -> bool {
    on && waits && capture_ready
}

/// What the camera button shows after a toggle that waits for media: what the capture does.
/// `None` when the toggle does not wait and the camera line branches set the button.
pub(super) fn waiting_camera_button(waits: bool, capture_ready: bool) -> Option<bool> {
    waits.then_some(capture_ready)
}

/// Starts the local preview for a camera that waits for media. Returns whether the camera
/// shows a picture; only then may the start wait.
pub(super) fn preview_waiting_camera(
    local_video: &mut LocalVideo,
    choice: &DeviceChoice,
    control: &CallControl,
) -> bool {
    if local_video.camera_on() || local_video.camera_previewing() {
        return true;
    }
    if !local_video.is_available() {
        return false;
    }
    match local_video.preview_camera(choice) {
        Ok(()) => true,
        Err(error) => {
            control.send(CallUpdate::Notice(notice_with_detail(
                CAMERA_START_NOTICE,
                error,
            )));
            false
        }
    }
}

#[allow(clippy::too_many_arguments)]
pub(super) async fn start_escalation(
    factory: &PeerConnectionFactory,
    grant: &RelayGrant,
    options: &CallOptions,
    track: &RtcAudioTrack,
    remote: &RemoteCall,
    links: &CallbackLinks,
    media_leg_id: &str,
    acceptance_links: &BTreeMap<String, String>,
    with_data_channel: bool,
) -> Result<NextPeer> {
    let url = acceptance_links
        .get("mediaRenegotiation")
        .ok_or_else(|| Error::Signaling("acceptance without a mediaRenegotiation link".into()))?;
    let session = open_peer(factory, grant, &options.relay_host, with_data_channel)?;
    let media = create_offer(&session.peer, factory, track, Layout::Conference, None)
        .await
        .inspect_err(|_| session.peer.close())?;
    let body = renegotiation_body(
        &remote.participant,
        links,
        &media.signaled.sdp,
        media_leg_id,
        &media.modalities,
        true,
        false,
    );
    let reply_tags = offer_reply_tags(&body);
    remote
        .signaling
        .post_json("POST mediaRenegotiation", url, body)
        .await
        .inspect_err(|_| session.peer.close())?;
    Ok(NextPeer {
        session,
        offered: Some(media),
        answered: None,
        // Promotion overlays only links assigned to this peer. The live leg
        // may receive newer controls while the replacement negotiates.
        leg_links: BTreeMap::new(),
        remote_audio: None,
        reply_tags,
        deadline: Some(Instant::now() + NEXT_PEER_LIMIT),
        recovery: false,
        recovery_answer: None,
        connected: false,
        retargeted: false,
        remote_audio_inactive: false,
    })
}

#[allow(clippy::too_many_arguments)]
pub(super) async fn escalate(
    factory: &PeerConnectionFactory,
    grant: &RelayGrant,
    options: &CallOptions,
    track: &RtcAudioTrack,
    remote: &RemoteCall,
    links: &CallbackLinks,
    media_leg_id: &str,
    acceptance_links: &BTreeMap<String, String>,
    negotiator: &mut MediaNegotiator,
    live: &mut Live,
    timeline: &Timeline,
) -> Option<NextPeer> {
    match start_escalation(
        factory,
        grant,
        options,
        track,
        remote,
        links,
        media_leg_id,
        acceptance_links,
        options.data_channel,
    )
    .await
    {
        Ok(mut pending) => {
            // The mixer may assign callLeg only in its acceptance. Recovery
            // calls start_escalation directly with the original leg's links.
            pending.leg_links.clone_from(acceptance_links);
            timeline.record("escalation", "new peer connection, new offer sent");
            if let Some(media) = &pending.offered {
                timeline.record_sdp("local offer", &media.signaled.sdp);
            }
            live.peers.push(pending.session.peer.clone());
            Some(pending)
        }
        Err(error) => {
            negotiator.escalation_failed();
            timeline.record("escalation failed", error.to_string());
            None
        }
    }
}

/// A pending peer can already be sending local video before it is promoted.
/// Detach its own senders without disturbing the current (or other pending) peer.
pub(super) fn close_pending_peer(peer: &PeerConnection) {
    for transceiver in peer.transceivers() {
        if transceiver.direction() != RtpTransceiverDirection::Stopped
            && matches!(
                transceiver.receiver().track(),
                Some(MediaStreamTrack::Video(_))
            )
        {
            LocalVideo::clear_line(&transceiver);
        }
    }
    peer.close();
}

#[allow(clippy::too_many_arguments)]
pub(super) async fn answer_on_new_peer(
    factory: &PeerConnectionFactory,
    grant: &RelayGrant,
    options: &CallOptions,
    track: &RtcAudioTrack,
    teams_offer: &str,
    hold: bool,
    camera_on: bool,
    camera: Option<&RtcVideoTrack>,
) -> Result<(PeerSession, AnsweredMedia)> {
    let data_channel = options.data_channel && offers_data(teams_offer);
    let session = open_peer(factory, grant, &options.relay_host, data_channel)?;
    // Keep every video mid from the mixer offer (camera, gallery, share).
    // Reject would stop them and leave set_track InvalidState after the new
    // peer replaces the old one. When the camera is already on, answer sendrecv
    // so the remote keeps receiving across the escalation.
    let video = match (camera_on, camera) {
        (true, Some(camera)) => AnswerVideo::Send(camera),
        _ => AnswerVideo::Receive,
    };
    let answered = answer_offer_with(
        &session.peer,
        Some(track),
        teams_offer,
        None,
        video,
        None,
        // The screen follows once this peer has a line for it.
        None,
        camera_on,
        None,
        true,
        true,
        hold,
    )
    .await
    .inspect_err(|_| close_pending_peer(&session.peer))?;
    Ok((session, answered))
}

#[cfg(test)]
#[tokio::test]
async fn first_replacement_answer_preserves_meeting_hold_only_on_the_wire() {
    use libwebrtc::audio_source::native::NativeAudioSource;
    use libwebrtc::peer_connection_factory::native::PeerConnectionFactoryExt;

    let factory = devices::shared_factory();
    let source = NativeAudioSource::new(AudioSourceOptions::default(), SAMPLE_RATE, 1, 100);
    let microphone = factory.create_audio_track("microphone", source);
    let options = CallOptions {
        relay_host: "127.0.0.1".into(),
        ..Default::default()
    };
    let grant = RelayGrant {
        credentials: crate::relay::RelayCredentials {
            realm: String::new(),
            username: "test".into(),
            password: "test".into(),
        },
        expires_in_seconds: 60,
        tunnel: None,
    };
    for held in [true, false] {
        let (session, answered) = answer_on_new_peer(
            &factory,
            &grant,
            &options,
            &microphone,
            include_str!("../../tests/fixtures/teams_p2p_offer.sdp"),
            held,
            false,
            None,
        )
        .await
        .unwrap();
        let local = session
            .peer
            .current_local_description()
            .unwrap()
            .to_string();
        session.peer.close();
        assert_eq!(is_hold(&answered.answer_sdp).unwrap(), held);
        assert!(!is_hold(&local).unwrap());
    }
}

pub(super) fn video_lines_from_answer(
    peer: &PeerConnection,
    answered: &AnsweredMedia,
) -> Option<VideoLines> {
    let camera_mid = answered.camera_mid.as_deref()?;
    let camera = peer_transceiver(peer, camera_mid)?;
    let share = share_carrier_mid(&answered.remote).and_then(|mid| peer_transceiver(peer, &mid));
    Some(VideoLines { camera, share })
}

#[allow(clippy::too_many_arguments)]
pub(super) async fn send_media_answer(
    session: &mut PeerSession,
    remote: &RemoteCall,
    links: &CallbackLinks,
    reply_links: &BTreeMap<String, String>,
    answered: &AnsweredMedia,
    media_leg_id: &str,
    sharing: ShareModality,
    direct_share: Option<String>,
) -> Result<(BTreeMap<String, String>, String)> {
    let url = reply_links
        .get("mediaAnswer")
        .ok_or_else(|| Error::Signaling("renegotiation without a mediaAnswer link".into()))?;
    let body = escalation_answer_body(
        &remote.participant,
        links,
        &answered.answer_sdp,
        media_leg_id,
        sharing,
    );
    let tag = body["mediaAnswer"]["links"]["mediaAcknowledgement"]
        .as_str()
        .and_then(callback_tag);
    let response = remote
        .signaling
        .post_json_body("POST mediaAnswer", url, body)
        .await;
    session.note_answer(tag, direct_share, &response);
    let response = response?;
    Ok((nested_links(&response), object_keys(&response)))
}

pub(super) fn absorb_answered_links(
    into: &mut BTreeMap<String, String>,
    extra: &BTreeMap<String, String>,
    timeline: &Timeline,
    response_keys: &str,
) {
    if extra.is_empty() {
        if !response_keys.is_empty() {
            timeline.record(
                "media answer links",
                format!("none, body keys {response_keys}"),
            );
        }
        return;
    }
    let names = extra.keys().cloned().collect::<Vec<_>>().join(",");
    timeline.record("media answer links", names);
    into.extend(extra.clone());
}

#[allow(clippy::too_many_arguments)]
pub(super) fn negotiate_video(
    video: &mut VideoReceive,
    signaling: &Arc<Signaling>,
    control: &CallControl,
    timeline: &Timeline,
    answer_sdp: &str,
    media: &OfferedMedia,
    from_mixer: bool,
    links: &BTreeMap<String, String>,
    roster: &Roster,
) {
    negotiate_video_lines(
        video,
        signaling,
        control,
        timeline,
        answer_sdp,
        &media.signaled.lines,
        from_mixer,
        links,
        roster,
    );
}

#[allow(clippy::too_many_arguments)]
pub(super) fn negotiate_video_lines(
    video: &mut VideoReceive,
    signaling: &Arc<Signaling>,
    control: &CallControl,
    timeline: &Timeline,
    teams_sdp: &str,
    lines: &[crate::sdp::SignaledLine],
    from_mixer: bool,
    links: &BTreeMap<String, String>,
    roster: &Roster,
) {
    let streams = match stream_lines(teams_sdp, lines) {
        Ok(streams) => streams,
        Err(error) => {
            timeline.record("video slots unknown", error.to_string());
            return;
        }
    };
    let table = SlotTable::from_streams(&streams);
    let link = links
        .get("applyChannelParameters")
        .or_else(|| links.get("controlVideoStreaming"));
    timeline.record(
        "video slots",
        format!(
            "{} receive slot(s), screen {}, fromMixer={from_mixer}, request link {}",
            table.people.len(),
            table.screen.is_some(),
            link.is_some()
        ),
    );
    let requester = link.filter(|_| from_mixer).map(|url| {
        SourceRequester::start(
            signaling.clone(),
            url.clone(),
            video.router().clone(),
            control.video.clone(),
            timeline.clone(),
        )
    });
    video.negotiated(table, requester);
    send_receive_change(control, video.reselect(roster));
}

pub(super) fn tell_bound_camera(
    remote: &RemoteCall,
    links: &BTreeMap<String, String>,
    local_video: &LocalVideo,
    requests: &mut DescriptionRequests,
    timeline: &Timeline,
) {
    let mid = local_video
        .camera_mid()
        .unwrap_or_else(|| CAMERA_MID.to_owned());
    tell_media_descriptions(
        remote,
        links,
        MediaDescription::camera_line(mid, local_video.camera_on()),
        requests,
        timeline,
    );
}

/// Only a line we send on: Teams ends the call for a receive-only one.
pub(super) fn tell_share_update(
    remote: &RemoteCall,
    links: &BTreeMap<String, String>,
    local_video: &LocalVideo,
    replace_existing: bool,
    requests: &mut DescriptionRequests,
    timeline: &Timeline,
) -> Option<u32> {
    match mixer_share_update(local_video, replace_existing) {
        Some(description) => {
            tell_media_descriptions(remote, links, description, requests, timeline)
        }
        None => {
            timeline.record(
                "updateMediaDescriptions skipped",
                "the share line only receives",
            );
            None
        }
    }
}

pub(super) fn mixer_share_update(
    video: &LocalVideo,
    replace_existing: bool,
) -> Option<MediaDescription> {
    video
        .share_sending()
        .then(|| mixer_share_description(video, replace_existing))
}

pub(super) fn mixer_share_description(
    video: &LocalVideo,
    replace_existing: bool,
) -> MediaDescription {
    let mid = video.share_mid().unwrap_or_else(|| SHARE_MID.to_owned());
    let description = MediaDescription::share_line(mid, video.share_live());
    if replace_existing {
        description.with_replacement()
    } else {
        description
    }
}

pub(super) async fn camera_devices(mode: VideoMode) -> Vec<CameraDevice> {
    match mode {
        VideoMode::Pattern => vec![CameraDevice {
            key: "pattern".into(),
            name: "Test pattern".into(),
            dshow_alias: None,
        }],
        VideoMode::Off => Vec::new(),
        VideoMode::Platform => tokio::task::spawn_blocking(list_cameras)
            .await
            .unwrap_or_default(),
    }
}

pub(super) fn refresh_cameras(
    updates: mpsc::UnboundedSender<CallUpdate>,
    mode: VideoMode,
    timeline: Timeline,
) {
    tokio::spawn(async move { send_cameras(&updates, mode, &timeline).await });
}

async fn send_cameras(
    updates: &mpsc::UnboundedSender<CallUpdate>,
    mode: VideoMode,
    timeline: &Timeline,
) {
    let started = Instant::now();
    let cameras = camera_devices(mode).await;
    timeline.record(
        "camera list",
        format!(
            "{} camera(s) in {} ms",
            cameras.len(),
            started.elapsed().as_millis()
        ),
    );
    let _ = updates.send(CallUpdate::Cameras(cameras));
}

/// Lists the cameras again when one is plugged in or out during the call.
/// Teardown aborts the task with the other video tasks.
pub(super) fn watch_cameras(
    updates: mpsc::UnboundedSender<CallUpdate>,
    mode: VideoMode,
    timeline: Timeline,
) -> Option<JoinHandle<()>> {
    if mode != VideoMode::Platform {
        return None;
    }
    let mut hotplug = CameraHotplug::new()?;
    Some(tokio::spawn(async move {
        while !updates.is_closed() {
            tokio::time::sleep(CAMERA_WATCH_PERIOD).await;
            if !hotplug.poll() {
                continue;
            }
            timeline.record("camera list", "a camera was plugged in or out");
            // Each listing finishes before the next starts, so an older list
            // never replaces a newer one. Another change restarts the waits.
            let mut step = 0;
            while let Some(wait) = CAMERA_SETTLE.get(step) {
                tokio::time::sleep(*wait).await;
                step = if hotplug.poll() { 0 } else { step + 1 };
                send_cameras(&updates, mode, &timeline).await;
            }
        }
    }))
}

/// Previews are taken at the same time by this many threads.
const SHARE_THUMBNAIL_THREADS: usize = 4;

pub(super) const SHARE_THUMBNAIL_WIDTH: u32 = 640;

pub(super) const SHARE_THUMBNAIL_HEIGHT: u32 = 360;

pub(super) fn announce_share(control: &CallControl, source: &ShareSource) {
    control.send(CallUpdate::LocalShare(Some(source.clone())));
}

pub(super) fn clear_share(control: &CallControl) {
    control.send(CallUpdate::LocalShare(None));
}

/// Counts the refreshes. A newer one, which also comes when the menu closes, ends the previews of
/// the one before: on Windows 10 every preview draws a border around its window (#361).
static SHARE_REFRESH: AtomicU64 = AtomicU64::new(0);

pub(super) fn refresh_share_sources(
    updates: mpsc::UnboundedSender<CallUpdate>,
    mode: VideoMode,
    with_thumbnails: bool,
) {
    let refresh = SHARE_REFRESH.fetch_add(1, Ordering::SeqCst) + 1;
    tokio::spawn(async move {
        let picker = current_share_picker();
        let sources = match mode {
            VideoMode::Pattern => vec![
                ShareSource {
                    id: 1,
                    kind: ShareKind::Screen,
                    title: "Test screen".into(),
                    camera: None,
                },
                ShareSource {
                    id: 2,
                    kind: ShareKind::Window,
                    title: "Test window".into(),
                    camera: None,
                },
            ],
            VideoMode::Off => Vec::new(),
            VideoMode::Platform if picker == SharePicker::Portal => Vec::new(),
            VideoMode::Platform => tokio::task::spawn_blocking(list_share_sources)
                .await
                .unwrap_or_default(),
        };
        let sources = share_sources_for_menu(picker, sources);
        let _ = updates.send(CallUpdate::ShareSources(sources.clone()));
        if picker == SharePicker::Portal || !with_thumbnails {
            return;
        }
        if mode == VideoMode::Pattern {
            for source in sources {
                let picture = Arc::new(VideoPicture::solid(
                    SHARE_THUMBNAIL_WIDTH,
                    SHARE_THUMBNAIL_HEIGHT,
                    120,
                    80,
                    40,
                ));
                let _ = updates.send(CallUpdate::ShareThumbnail { source, picture });
            }
            return;
        }
        let windows: Vec<u64> = sources
            .iter()
            .filter(|source| source.kind == ShareKind::Window)
            .map(|source| source.id)
            .collect();
        let app_updates = updates.clone();
        tokio::task::spawn_blocking(move || {
            let apps = crate::share_app::share_apps(&windows);
            let _ = app_updates.send(CallUpdate::ShareApps(apps));
        });
        // Screens come first in the list, then the windows from front to back.
        let waiting = Arc::new(std::sync::Mutex::new(std::collections::VecDeque::from(
            sources,
        )));
        for _ in 0..SHARE_THUMBNAIL_THREADS {
            let (waiting, updates) = (waiting.clone(), updates.clone());
            tokio::task::spawn_blocking(move || {
                let next = || {
                    let current = SHARE_REFRESH.load(Ordering::SeqCst) == refresh;
                    current.then(|| waiting.lock().ok()?.pop_front()).flatten()
                };
                share_thumbnails(
                    next,
                    SHARE_THUMBNAIL_WIDTH,
                    SHARE_THUMBNAIL_HEIGHT,
                    |source, picture| {
                        let picture = Arc::new(picture);
                        let _ = updates.send(CallUpdate::ShareThumbnail { source, picture });
                    },
                );
            });
        }
    });
}

pub(super) fn tell_media_descriptions(
    remote: &RemoteCall,
    links: &BTreeMap<String, String>,
    description: MediaDescription,
    requests: &mut DescriptionRequests,
    timeline: &Timeline,
) -> Option<u32> {
    send_media_descriptions(remote, links, description, 0, requests, timeline)
}

pub(super) fn send_media_descriptions(
    remote: &RemoteCall,
    links: &BTreeMap<String, String>,
    description: MediaDescription,
    resends: u8,
    requests: &mut DescriptionRequests,
    timeline: &Timeline,
) -> Option<u32> {
    let Some(url) = links.get("updateMediaDescriptions").cloned() else {
        timeline.record("updateMediaDescriptions skipped", "no link from the mixer");
        return None;
    };
    Some(requests.enqueue(
        remote.signaling.clone(),
        url,
        description,
        resends,
        timeline.clone(),
    ))
}

pub(super) fn attach_share_line(
    peer: &PeerConnection,
    factory: &PeerConnectionFactory,
    local_video: &mut LocalVideo,
    plan: &OfferPlan,
    camera_mid: Option<&str>,
) -> Result<()> {
    let camera = camera_mid.and_then(|mid| peer_transceiver(peer, mid));
    if !local_video.has_lines() && camera.is_none() {
        return Err(Error::Webrtc("no video line negotiated".into()));
    }
    let local_camera_mid = local_video.camera_mid();
    if let Some(share) =
        reusable_presentation_line(peer, plan, camera_mid, local_camera_mid.as_deref())
    {
        prefer_h264_share_codecs(&share, factory)?;
        return local_video.add_share_line(share, camera);
    }
    let share = add_share_line(peer, factory)?;
    local_video
        .add_share_line(share.clone(), camera)
        .inspect_err(|_| {
            let _ = share.stop();
        })
}

fn reusable_presentation_line(
    peer: &PeerConnection,
    plan: &OfferPlan,
    direct_camera_mid: Option<&str>,
    local_camera_mid: Option<&str>,
) -> Option<RtpTransceiver> {
    let remote_description = peer.current_remote_description()?;
    let remote = crate::sdp::parse(&remote_description.to_string()).ok()?;
    // The plan also remembers earlier mids that Teams has since retired.
    let mut shares = remote.media.iter().filter(|media| {
        media.kind == "video"
            && media.port != "0"
            && media
                .mid()
                .is_some_and(|mid| plan.screen_share_mids.iter().any(|known| known == mid))
    });
    let media = shares.next()?;
    let mid = media.mid()?;
    if shares.next().is_some()
        || direct_camera_mid == Some(mid)
        || local_camera_mid == Some(mid)
        || plan
            .fold_groups
            .iter()
            .any(|group| group.iter().any(|folded| folded == mid))
    {
        return None;
    }
    let transceiver = peer_transceiver(peer, mid)?;
    use RtpTransceiverDirection::{Inactive, RecvOnly};
    matches!(
        (
            media.direction(),
            transceiver.direction(),
            transceiver.current_direction()
        ),
        (Some("inactive"), Inactive | RecvOnly, Some(Inactive))
            | (Some("sendonly"), RecvOnly, Some(RecvOnly))
    )
    .then_some(transceiver)
}

pub(super) fn start_camera_line(
    local_video: &mut LocalVideo,
    peer: &PeerConnection,
    direct_mid: Option<&str>,
    choice: &DeviceChoice,
) -> Result<()> {
    if !local_video.has_lines() {
        let mid = direct_mid.ok_or_else(|| Error::Webrtc("no video line negotiated".into()))?;
        let camera = peer_transceiver(peer, mid)
            .ok_or_else(|| Error::Webrtc("no transceiver for the camera line".into()))?;
        if !matches!(
            camera.direction(),
            RtpTransceiverDirection::SendRecv | RtpTransceiverDirection::SendOnly
        ) {
            peer.add_track(
                MediaStreamTrack::Video(local_video.camera_track()),
                &[CAMERA_STREAM],
            )
            .map_err(|error| Error::Webrtc(error.to_string()))?;
        }
        local_video.set_lines(VideoLines {
            camera,
            share: None,
        })?;
    }
    local_video.start_camera(choice)
}

pub(super) fn defer_to_new_peer(
    change: Change,
    meeting_hold: Option<&mut super::setup::MeetingHold>,
    deferred: &mut Vec<Change>,
    local_video: &mut LocalVideo,
    control: &CallControl,
) {
    if meeting_hold.is_some_and(|hold| hold.superseded(&change)) {
        return;
    }
    match change {
        Change::Camera(true) => {
            // A hold may have stopped the camera since the offer.
            control.send(CallUpdate::Camera(local_video.camera_on()));
            deferred.push(change);
        }
        Change::Share(_) => deferred.push(change),
        change => undo_change(change, local_video, control),
    }
}

/// A server escalation that fails leaves the call direct, so only what waited for the new peer is undone.
pub(super) fn settle_failed_escalation(
    server: bool,
    layout: Layout,
    negotiator: &mut MediaNegotiator,
    deferred: &mut Vec<Change>,
    local_video: &mut LocalVideo,
    control: &CallControl,
) {
    if server {
        negotiator.server_escalation_failed();
        undo_deferred_changes(deferred, local_video, control);
    } else if layout == Layout::OneToOne && negotiator.path() != MediaPath::Direct {
        drop_local_media(local_video, control);
    }
}

pub(super) fn undo_deferred_changes(
    deferred: &mut Vec<Change>,
    local_video: &mut LocalVideo,
    control: &CallControl,
) {
    // The direct peer still needs the explicit share stop after a failed upgrade.
    for change in deferred.extract_if(.., |change| *change != Change::Share(false)) {
        undo_change(change, local_video, control);
    }
}

pub(super) fn drop_local_media(local_video: &mut LocalVideo, control: &CallControl) {
    if local_video.sharing() {
        local_video.stop_share();
        clear_share(control);
    }
    if local_video.camera_on() || local_video.camera_previewing() {
        local_video.stop_camera();
        control.send(CallUpdate::Camera(false));
    }
}

/// A queued camera start that the loop refuses must not leave the preview and the camera light on.
pub(super) fn drop_camera_preview(local_video: &mut LocalVideo, control: &CallControl) {
    if local_video.camera_previewing() {
        local_video.stop_camera();
        control.send(CallUpdate::Camera(false));
    }
}

/// How long a camera pick waits for the camera list before it restarts
/// the capture. The call loop waits that long at most.
pub(super) const CAMERA_PICK_LIST_LIMIT: Duration = Duration::from_secs(1);

/// The camera inventory from `list`, run off the call loop's thread. `None` if
/// it takes longer than `limit`, as with a driver that hangs, or fails.
async fn camera_inventory_within(
    list: impl FnOnce() -> crate::camera::CameraInventory + Send + 'static,
    limit: Duration,
) -> Option<crate::camera::CameraInventory> {
    timeout(limit, tokio::task::spawn_blocking(list))
        .await
        .ok()?
        .ok()
}

/// Whether a pick of `choice` keeps the running camera. Without a camera
/// inventory in time it does not: the capture restarts, which lists the cameras
/// on its own thread.
pub(super) async fn camera_kept_for_inventory(
    local_video: &LocalVideo,
    choice: &DeviceChoice,
    list: impl FnOnce() -> crate::camera::CameraInventory + Send + 'static,
    limit: Duration,
) -> bool {
    let inventory = if local_video.camera_list_needed_for(choice) {
        match camera_inventory_within(list, limit).await {
            Some(inventory) => inventory,
            None => return false,
        }
    } else {
        crate::camera::CameraInventory::from_cameras(Vec::new())
    };
    local_video.keeps_camera_for_inventory(choice, inventory)
}

#[cfg(test)]
pub(super) async fn camera_kept_for(
    local_video: &LocalVideo,
    choice: &DeviceChoice,
    list: impl FnOnce() -> Vec<CameraDevice> + Send + 'static,
    limit: Duration,
) -> bool {
    camera_kept_for_inventory(
        local_video,
        choice,
        move || crate::camera::CameraInventory::from_cameras(list()),
        limit,
    )
    .await
}

/// Switch a running camera or preview to `choice`. If that fails at once,
/// the camera goes off like an undone change, with the reason in the report.
pub(super) async fn select_camera(
    local_video: &mut LocalVideo,
    choice: &DeviceChoice,
    control: &CallControl,
) {
    if camera_kept_for_inventory(
        local_video,
        choice,
        crate::camera::list_camera_inventory,
        CAMERA_PICK_LIST_LIMIT,
    )
    .await
    {
        return;
    }
    let was_sending = local_video.camera_on();
    let switched = if local_video.camera_previewing() {
        local_video.preview_camera(choice)
    } else if local_video.camera_on() {
        local_video.start_camera(choice)
    } else {
        return;
    };
    let Err(error) = switched else {
        return;
    };
    if local_video.camera_on() || local_video.camera_previewing() {
        // Nothing was replaced, e.g. while a peer escalation holds no video
        // lines: the running camera stays, as before.
        control.send(CallUpdate::Notice(notice_with_detail(
            CAMERA_START_NOTICE,
            error,
        )));
    } else {
        camera_switch_failed(local_video, control, &error.to_string(), was_sending);
    }
}

/// Stop the camera at once and show it off. A camera that was being sent
/// (`was_sending`) also takes the normal off path through the call loop, so
/// the server or the peer learns that the camera line is off, as when a
/// capture fails later.
pub(super) fn camera_switch_failed(
    local_video: &mut LocalVideo,
    control: &CallControl,
    reason: &str,
    was_sending: bool,
) {
    local_video.camera_failed(reason);
    control.send(CallUpdate::Notice(notice_with_detail(
        CAMERA_START_NOTICE,
        reason,
    )));
    control.send(CallUpdate::Camera(false));
    if was_sending {
        let _ = control.command_sender().send(CallCommand::SetCamera(false));
    }
}

pub(super) fn stop_unanswered_share(local_video: &mut LocalVideo) {
    local_video.stop_share();
    local_video.forget_stopped_share_line();
    local_video.align_non_sending_share_line();
}

pub(super) fn stop_removed_share(video: &mut LocalVideo) -> Option<String> {
    if video.share_live() && !video.has_share_line() {
        stop_unanswered_share(video);
        return Some(SHARE_REFUSED_NOTICE.into());
    }
    None
}

/// Stops a direct 1:1 local share when a remote re-offer stops the share line
/// (`port 0`) or flips an active sending share line to `recvonly`/`inactive`.
pub(super) fn stop_direct_share_after_offer(
    video: &mut LocalVideo,
    was_sending: bool,
    remote_took_over: bool,
    remote_held: bool,
) -> Option<ShareEnd> {
    if !video.share_live() {
        return None;
    }
    let line_gone = !video.has_share_line();
    if !line_gone && (!was_sending || video.share_sending()) {
        return None;
    }
    stop_unanswered_share(video);
    // A hold also turns our line around, so it is not a takeover.
    Some(if remote_held {
        ShareEnd::Held
    } else if was_sending && remote_took_over {
        ShareEnd::Takeover(ShareStolenReason::RemotePresenter)
    } else {
        ShareEnd::Refusal(SHARE_REFUSED_NOTICE.into())
    })
}

pub(super) fn finish_share_answer(
    video: &mut LocalVideo,
    change: &Change,
    from_mixer: bool,
    timeline: &Timeline,
) -> Option<String> {
    if !from_mixer && let Some(notice) = stop_removed_share(video) {
        return Some(notice);
    }
    // Resume offers a kept share again, and the answer can refuse it as well.
    let offered = *change == Change::Share(true) || *change == Change::Resume && video.share_live();
    let notice = if offered && !from_mixer && !video.share_sending() {
        SHARE_REFUSED_NOTICE.into()
    } else if let Err(error) = video.apply_pending_share_parameters() {
        timeline.record("share parameters failed", error.to_string());
        if !video.share_live() {
            return None;
        }
        // The answer was the retry. Meeting shares need not negotiate another offer.
        notice_with_detail(SHARING_START_NOTICE, error)
    } else {
        return None;
    };
    stop_unanswered_share(video);
    Some(notice)
}

pub(super) fn undo_change(change: Change, local_video: &mut LocalVideo, control: &CallControl) {
    match change {
        Change::Camera(true) => {
            local_video.stop_camera();
            control.send(CallUpdate::Camera(false));
        }
        Change::Camera(false) => control.send(CallUpdate::Camera(false)),
        Change::Share(true) => {
            stop_unanswered_share(local_video);
            clear_share(control);
            control.send(CallUpdate::Notice(SHARE_REFUSED_NOTICE.into()));
        }
        Change::Share(false) | Change::IceRestart => {}
        Change::Hold { .. } | Change::Resume => {
            control.send(CallUpdate::Notice(HOLD_CHANGE_FAILED_NOTICE.into()))
        }
    }
}

pub(super) fn apply_background(
    choice: BackgroundChoice,
    local_video: &LocalVideo,
    control: &CallControl,
    timeline: &Timeline,
) {
    match choice {
        BackgroundChoice::None => local_video.set_background(false, None),
        BackgroundChoice::Pending => local_video.wait_for_background(),
        BackgroundChoice::Blur | BackgroundChoice::PortraitBlur => {
            local_video.set_light_blur(choice == BackgroundChoice::PortraitBlur);
            local_video.set_background(true, None);
        }
        BackgroundChoice::Image(path) => {
            let request = local_video.begin_picture_load();
            let updates = control.updates().downgrade();
            let timeline = timeline.clone();
            tokio::spawn(async move {
                let loaded = tokio::task::spawn_blocking(move || BackgroundPicture::load(&path))
                    .await
                    .map_err(|error| Error::Webrtc(error.to_string()))
                    .and_then(|picture| picture);
                if let Err(error) = request.finish(loaded)
                    && let Some(updates) = updates.upgrade()
                {
                    timeline.record("background image failed", error.to_string());
                    let _ = updates.send(CallUpdate::Notice(BACKGROUND_IMAGE_FAILED_NOTICE.into()));
                }
            });
        }
    }
}

pub(super) fn send_receive_change(control: &CallControl, change: ReceiveChange) {
    if let Some(sharer) = change.screen_sharer {
        control.send(CallUpdate::ScreenShare(sharer));
    }
}
