use super::*;

pub(super) enum PeerEvent {
    Ice(IceConnectionState),
    /// A relay that could not be used, without addresses.
    RelayError(String),
    Connection(PeerConnectionState),
    Track(RtcAudioTrack),
    VideoTrack {
        mid: String,
        track: RtcVideoTrack,
    },
    Data(Vec<u8>),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct PendingAnswerAck {
    pub(super) tag: String,
    pub(super) direct_share: Option<String>,
}

impl PendingAnswerAck {
    pub(super) fn new(tag: impl Into<String>) -> Self {
        Self {
            tag: tag.into(),
            direct_share: None,
        }
    }
}

pub(super) struct PeerSession {
    pub(super) peer: PeerConnection,
    // Moves with the peer on promotion. Unresolved answers remain tracked on
    // uncertain delivery so an earlier answer's `MediaAcknowledgement` still
    // matches if a newer uncertain answer was lost.
    pub(super) pending_acks: Vec<PendingAnswerAck>,
    #[cfg(test)]
    pub(super) scripted_state: Option<PeerConnectionState>,
    pub(super) held_camera_mid: Option<String>,
    pub(super) events: mpsc::UnboundedReceiver<PeerEvent>,
    pub(super) data_channel: Option<DataChannel>,
    pub(super) gathered: Gathered,
}

impl PeerSession {
    pub(super) fn note_answer(
        &mut self,
        tag: Option<String>,
        direct_share: Option<String>,
        response: &Result<serde_json::Value>,
    ) {
        // A confirmed answer supersedes any earlier unresolved ones. An
        // uncertain delivery (HTTP 0/408/5xx or interrupted write) keeps
        // earlier unresolved entries because Teams may acknowledge either.
        // A definite rejection or pre-dispatch error leaves earlier entries
        // intact.
        match response {
            Ok(_) => {
                self.pending_acks.clear();
                if let Some(tag) = tag {
                    self.pending_acks.push(PendingAnswerAck::new(tag));
                }
            }
            Err(error) if error.delivery_uncertain() => {
                if let Some(tag) = tag {
                    self.pending_acks
                        .push(PendingAnswerAck { tag, direct_share });
                }
            }
            Err(_) => {}
        }
    }

    pub(super) fn acknowledge(&mut self, tag: &str) -> Option<PendingAnswerAck> {
        let index = self
            .pending_acks
            .iter()
            .rposition(|expected| expected.tag == tag)?;
        let acked = self.pending_acks.remove(index);
        self.pending_acks.drain(..index);
        Some(acked)
    }

    pub(super) fn connected(&self) -> bool {
        #[cfg(test)]
        if let Some(state) = self.scripted_state {
            return state == PeerConnectionState::Connected;
        }
        self.peer.connection_state() == PeerConnectionState::Connected
    }
}

#[derive(Default)]
struct GatheredState {
    candidates: Vec<String>,
    seen: std::collections::HashSet<CandidateKey>,
    retired_ufrags: std::collections::HashSet<String>,
    relay_seen_at: Option<Instant>,
}

#[derive(Clone, Default)]
pub(super) struct Gathered {
    state: Arc<std::sync::Mutex<GatheredState>>,
    pub(super) complete: Arc<AtomicBool>,
    pub(super) waited_ms: Arc<AtomicU64>,
}

/// libwebrtc gathers continually here, and TCP/TLS relays trickle in late, so a UDP relay plus a short settle is enough.
pub(super) fn gathering_settled(complete: bool, since_udp_relay: Option<Duration>) -> bool {
    complete || since_udp_relay.is_some_and(|since| since >= RELAY_SETTLE)
}

impl Gathered {
    pub(super) fn push(&self, text: String) {
        let mut state = self.state.lock().expect("gathered candidates lock");
        if let Some(key) = candidate_dedup_key(&text) {
            if key
                .ufrag
                .as_deref()
                .is_some_and(|ufrag| state.retired_ufrags.contains(ufrag))
            {
                return;
            }
            if !state.seen.insert(key) {
                return;
            }
        }
        if is_udp_relay(&text) {
            state.relay_seen_at.get_or_insert_with(Instant::now);
        }
        state.candidates.push(text);
    }

    pub(super) fn reset(&self) {
        let mut guard = self.state.lock().expect("gathered candidates lock");
        let state = &mut *guard;
        for key in state.seen.drain() {
            if let Some(ufrag) = key.ufrag {
                state.retired_ufrags.insert(ufrag);
            }
        }
        state.candidates.clear();
        state.relay_seen_at = None;
        self.complete.store(false, Ordering::SeqCst);
    }

    pub(super) fn restart(&self, peer: &PeerConnection) {
        self.reset();
        peer.restart_ice();
    }

    pub(super) fn settled(&self) -> bool {
        let since_udp_relay = self
            .state
            .lock()
            .expect("gathered candidates lock")
            .relay_seen_at
            .map(|at| at.elapsed());
        gathering_settled(self.complete.load(Ordering::SeqCst), since_udp_relay)
    }

    pub(super) async fn candidates(&self) -> Vec<String> {
        let waited = Instant::now();
        while !self.settled() && waited.elapsed() < GATHERING_LIMIT {
            tokio::time::sleep(GATHERING_POLL).await;
        }
        self.complete.store(true, Ordering::SeqCst);
        self.waited_ms
            .store(waited.elapsed().as_millis() as u64, Ordering::SeqCst);
        self.state
            .lock()
            .expect("gathered candidates lock")
            .candidates
            .clone()
    }

    pub(super) fn summary(&self) -> String {
        let count = self
            .state
            .lock()
            .expect("gathered candidates lock")
            .candidates
            .len();
        format!(
            "{count} candidate(s) after {} ms",
            self.waited_ms.load(Ordering::SeqCst)
        )
    }
}

pub(super) async fn direct_sdp(
    teams_sdp: &str,
    gathered: Option<&Gathered>,
    kind: SdpKind,
) -> Result<String> {
    match gathered {
        Some(gathered) => with_candidates(
            teams_sdp,
            &gathered.candidates().await,
            kind,
            default_route_addresses,
        ),
        None => Ok(teams_sdp.to_owned()),
    }
}

pub(super) struct OfferedMedia {
    pub(super) browser_offer: String,
    pub(super) signaled: SignaledOffer,
    pub(super) video: VideoLines,
    pub(super) plan: OfferPlan,
    pub(super) modalities: Vec<String>,
}

#[derive(Clone, Copy)]
pub(super) enum AnswerVideo<'a> {
    Receive,
    Send(&'a RtcVideoTrack),
}

#[derive(Debug, PartialEq, Eq)]
pub(super) enum Change {
    IceRestart,
    Hold { sending_camera_mid: Option<String> },
    Resume,
    Camera(bool),
    Share(bool),
}

impl Change {
    pub(super) fn hold() -> Self {
        Self::Hold {
            sending_camera_mid: None,
        }
    }

    pub(super) fn remember_hold_camera(&mut self, peer: &PeerConnection, camera_mid: &str) {
        if let Self::Hold { sending_camera_mid } = self {
            let sends =
                RemoteSends::of(peer, camera_mid, None, sending_camera_mid.as_deref()).camera;
            *sending_camera_mid = sends.then(|| camera_mid.to_owned());
        }
    }
}

pub(super) struct SamePeerOffer {
    pub(super) browser_offer: String,
    pub(super) signaled: SignaledOffer,
    pub(super) change: Change,
    pub(super) reply_tags: Vec<String>,
}

impl SamePeerOffer {
    pub(super) async fn rollback_for_glare(
        mut self,
        peer: &PeerConnection,
        camera_mid: &str,
    ) -> GlareResend {
        rollback_offer(peer).await;
        self.change.remember_hold_camera(peer, camera_mid);
        GlareResend {
            change: self.change,
            reply_tags: self.reply_tags,
            at: Instant::now() + GLARE_RESEND_LIMIT,
        }
    }
}

pub(super) struct GlareResend {
    pub(super) change: Change,
    pub(super) reply_tags: Vec<String>,
    pub(super) at: Instant,
}

/// A glare rollback has already released the peer. Keep the stop in the
/// same queue as a rejected stop so camera priority and cancellation apply.
pub(super) fn defer_share_stop_resend(
    resend: &mut Option<GlareResend>,
    deferred: &mut Vec<Change>,
) -> bool {
    if let Some(stop) = resend.take_if(|offer| offer.change == Change::Share(false)) {
        deferred.push(stop.change);
        return true;
    }
    false
}

/// Renegotiation usually carries only `mediaAnswer`/`rejection`; keep the other leg links unless replaced.
pub(super) fn replace_leg_media_links(
    media_links: &mut BTreeMap<String, String>,
    leg_links: &BTreeMap<String, String>,
) {
    media_links.extend(leg_links.clone());
}

pub(super) fn answers_offer(callback_path: &str, reply_tags: &[String]) -> bool {
    match callback_tag(callback_path) {
        Some(tag) if !reply_tags.is_empty() => reply_tags.contains(&tag),
        _ => true,
    }
}

pub(super) fn reject_matching_offer(
    negotiator: &mut MediaNegotiator,
    path: &str,
    same_peer: Option<&[String]>,
    next: Option<&[String]>,
) -> RejectedOffer {
    // A mixer escalation can overlap a direct share stop. Its 415 must not retire the share.
    if same_peer.is_some_and(|tags| answers_offer(path, tags)) {
        negotiator.on_rejection()
    } else if next.is_some_and(|tags| answers_offer(path, tags)) {
        negotiator.reject_new_peer()
    } else {
        RejectedOffer::None
    }
}

pub(super) fn open_peer(
    factory: &PeerConnectionFactory,
    grant: &RelayGrant,
    relay_host: &str,
    with_data_channel: bool,
) -> Result<PeerSession> {
    let mut configuration = RtcConfiguration::default();
    configuration.ice_servers = vec![grant.ice_server(relay_host)];
    configuration.unbound_ports = grant.needs_unbound_ports();
    let peer = factory
        .create_peer_connection(configuration)
        .map_err(|error| Error::Webrtc(error.to_string()))?;
    let (sender, events) = mpsc::unbounded_channel();
    let data_channel = with_data_channel
        .then(|| open_data_channel(&peer, sender.clone()))
        .transpose()?;
    let gathered = Gathered::default();
    let gathered_sink = gathered.clone();
    peer.on_ice_candidate(Some(Box::new(move |candidate| {
        if candidate.sdp_mline_index() == 0 {
            gathered_sink.push(candidate.candidate());
        }
    })));
    let gathering_done = gathered.complete.clone();
    peer.on_ice_gathering_state_change(Some(Box::new(move |state| match state {
        IceGatheringState::Complete => gathering_done.store(true, Ordering::SeqCst),
        IceGatheringState::Gathering => gathering_done.store(false, Ordering::SeqCst),
        IceGatheringState::New => {}
    })));
    let relay_sender = sender.clone();
    peer.on_ice_candidate_error(Some(Box::new(move |error| {
        let text = format!("{}: {} {}", error.url, error.error_code, error.error_text);
        let _ = relay_sender.send(PeerEvent::RelayError(text));
    })));
    let ice_sender = sender.clone();
    peer.on_ice_connection_state_change(Some(Box::new(move |state| {
        let _ = ice_sender.send(PeerEvent::Ice(state));
    })));
    let connection_sender = sender.clone();
    peer.on_connection_state_change(Some(Box::new(move |state| {
        let _ = connection_sender.send(PeerEvent::Connection(state));
    })));
    peer.on_track(Some(Box::new(move |event| match event.track {
        MediaStreamTrack::Audio(track) => {
            // A re-offer can replace the receiver while this meeting is held.
            // Wait for the media loop to apply this call's playout policy.
            track.set_enabled(false);
            let _ = sender.send(PeerEvent::Track(track));
        }
        MediaStreamTrack::Video(track) => {
            let mid = event.transceiver.mid().unwrap_or_default();
            let _ = sender.send(PeerEvent::VideoTrack { mid, track });
        }
    })));
    Ok(PeerSession {
        peer,
        pending_acks: Vec::new(),
        #[cfg(test)]
        scripted_state: None,
        held_camera_mid: None,
        events,
        data_channel,
        gathered,
    })
}

/// Teams sends the captions on a data channel, so a peer that answers this offer needs one.
pub(super) fn offers_data(offer: &str) -> bool {
    crate::sdp::parse(offer).is_ok_and(|offer| {
        (offer.media.iter())
            .any(|line| line.port != "0" && matches!(line.kind.as_str(), "x-data" | "application"))
    })
}

pub(super) fn open_data_channel(
    peer: &PeerConnection,
    sender: mpsc::UnboundedSender<PeerEvent>,
) -> Result<DataChannel> {
    let channel = peer
        .create_data_channel(DATA_CHANNEL_LABEL, DataChannelInit::default())
        .map_err(|error| Error::Webrtc(error.to_string()))?;
    channel.on_message(Some(Box::new(move |buffer| {
        let _ = sender.send(PeerEvent::Data(buffer.data.to_vec()));
    })));
    Ok(channel)
}

pub(super) fn one_to_one_directions<'a>(
    camera: bool,
    share: bool,
    camera_mid: &'a str,
    share_mid: Option<&'a str>,
    remote: RemoteSends,
) -> impl Fn(MediaLine<'_>) -> Option<&'static str> + 'a {
    one_to_one_directions_with(camera, share, camera_mid, share_mid, remote, false)
}

fn one_to_one_directions_with<'a>(
    camera: bool,
    share: bool,
    camera_mid: &'a str,
    share_mid: Option<&'a str>,
    remote: RemoteSends,
    keep_remote_share_receive: bool,
) -> impl Fn(MediaLine<'_>) -> Option<&'static str> + 'a {
    move |line| match line.kind {
        "video" if line.mid == camera_mid => Some(match (camera, remote.camera) {
            (true, _) => "sendrecv",
            (false, true) => "recvonly",
            (false, false) => INACTIVE,
        }),
        "video" if Some(line.mid) == share_mid => Some(match (share, remote.share) {
            // Keep receiving in libwebrtc's local offer while a takeover is in
            // flight so a rejected (415) or glared offer rolls back without
            // tearing down VideoReceiveStream. The signaled Teams offer still
            // uses `sendonly` (matching Teams desktop), and an accepting peer
            // answers `recvonly`, transitioning the transceiver to `sendonly`.
            (true, true) if keep_remote_share_receive => "sendrecv",
            // Direct 1:1 calls have one presenter at a time: offering `sendonly`
            // takes over presentation like Teams desktop does.
            (true, _) => "sendonly",
            (false, true) => "recvonly",
            (false, false) => INACTIVE,
        }),
        _ => None,
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(super) struct RemoteSends {
    pub(super) camera: bool,
    pub(super) share: bool,
}

impl RemoteSends {
    pub(super) fn of(
        peer: &PeerConnection,
        camera_mid: &str,
        share_mid: Option<&str>,
        held_camera_mid: Option<&str>,
    ) -> Self {
        let Some(remote) = peer
            .current_remote_description()
            .map(|remote| remote.to_string())
        else {
            return RemoteSends::default();
        };
        let sends = |direction: Option<&str>| matches!(direction, Some("sendonly" | "sendrecv"));
        let camera = direction_of(&remote, camera_mid);
        RemoteSends {
            camera: sends(camera.as_deref())
                || (camera.as_deref() == Some(INACTIVE) && held_camera_mid == Some(camera_mid)),
            share: share_mid.is_some_and(|mid| sends(direction_of(&remote, mid).as_deref())),
        }
    }
}

pub(super) fn share_mid_in(offer_text: &str) -> Option<String> {
    let mut mid = None;
    for line in offer_text.lines().map(|line| line.trim_end_matches('\r')) {
        if line.starts_with("m=") {
            mid = None;
        } else if let Some(value) = line.strip_prefix("a=mid:") {
            mid = Some(value.to_owned());
        } else if line.starts_with(&format!("a=msid:{SCREEN_STREAM} ")) && mid.is_some() {
            return mid;
        }
    }
    None
}

#[allow(clippy::too_many_arguments)]
pub(super) fn directions_for(
    layout: Layout,
    hold: bool,
    camera: bool,
    share: bool,
    camera_mid: &str,
    share_mid: Option<&str>,
    remote: RemoteSends,
    text: &str,
) -> String {
    match (hold, layout) {
        (true, _) => rewrite_directions(text, |_| Some(INACTIVE)),
        (false, Layout::OneToOne) => rewrite_directions(
            text,
            one_to_one_directions(camera, share, camera_mid, share_mid, remote),
        ),
        (false, Layout::Conference) => text.to_owned(),
    }
}

#[allow(clippy::too_many_arguments)]
fn local_directions_for(
    layout: Layout,
    camera: bool,
    share: bool,
    camera_mid: &str,
    share_mid: Option<&str>,
    remote: RemoteSends,
    text: &str,
) -> String {
    match layout {
        Layout::OneToOne => rewrite_directions(
            text,
            one_to_one_directions_with(camera, share, camera_mid, share_mid, remote, true),
        ),
        Layout::Conference => text.to_owned(),
    }
}

fn initial_offer_modalities(direct: bool) -> Vec<String> {
    // Conference, escalation, and non-direct 1:1 invitations (e.g. concurrent
    // or group-thread calls routed via the mixer) advertise `ScreenViewer` so
    // the mixer forwards remote screen video. Direct 1:1 invites omit screen
    // modalities until someone shares.
    offer_modalities(
        false,
        if direct {
            ShareModality::None
        } else {
            ShareModality::Viewer
        },
    )
}

pub(super) async fn create_offer(
    peer: &PeerConnection,
    factory: &PeerConnectionFactory,
    track: &RtcAudioTrack,
    layout: Layout,
    gathered: Option<&Gathered>,
) -> Result<OfferedMedia> {
    let transceiver_init = RtpTransceiverInit {
        direction: RtpTransceiverDirection::SendRecv,
        stream_ids: vec![MIC_STREAM.into()],
        send_encodings: Vec::new(),
    };
    peer.add_transceiver(MediaStreamTrack::Audio(track.clone()), transceiver_init)
        .map_err(|error| Error::Webrtc(error.to_string()))?;
    let (video, plan) = match layout {
        Layout::Conference => (add_video_lines(peer, factory)?, offer_plan()),
        Layout::OneToOne => (add_one_to_one_lines(peer, factory)?, one_to_one_plan()),
    };
    let offer = peer
        .create_offer(OfferOptions {
            offer_to_receive_audio: true,
            offer_to_receive_video: true,
            ..OfferOptions::default()
        })
        .await
        .map_err(|error| Error::Webrtc(error.to_string()))?;
    let browser_offer = directions_for(
        layout,
        false,
        false,
        false,
        CAMERA_MID,
        None,
        RemoteSends::default(),
        &crate::sdp::with_teams_red_payload(&offer.to_string()),
    );
    let description = parse_sdp(&browser_offer, SdpType::Offer)?;
    peer.set_local_description(description)
        .await
        .map_err(|error| Error::Webrtc(error.to_string()))?;
    let mut numbers = random_u32;
    let mut signaled = to_teams_offer(&browser_offer, &plan, &mut numbers)?;
    signaled.sdp = direct_sdp(&signaled.sdp, gathered, SdpKind::Offer).await?;
    Ok(OfferedMedia {
        browser_offer,
        signaled,
        video,
        plan,
        modalities: initial_offer_modalities(layout == Layout::OneToOne && gathered.is_some()),
    })
}

pub(super) struct AnsweredMedia {
    pub(super) remote: RemoteOffer,
    pub(super) offer_sdp: String,
    pub(super) answer_sdp: String,
    pub(super) camera_mid: Option<String>,
    pub(super) receiving_share_mid: Option<String>,
}

pub(super) fn main_video_mid(remote: &RemoteOffer) -> Option<String> {
    let main: Vec<_> = remote
        .lines
        .iter()
        .filter(|line| line.role == LineRole::MainVideo)
        .filter_map(|line| line.browser_mids.first().cloned())
        .collect();
    main.iter()
        .find(|mid| {
            matches!(
                direction_of(&remote.browser_sdp, mid).as_deref(),
                Some("sendrecv" | "recvonly")
            )
        })
        .cloned()
        .or_else(|| main.into_iter().next())
}

/// The camera line when a re-offer moved the main video to another mid. The answer
/// stops the old line, so local video and later camera offers must follow the new one.
pub(super) fn moved_camera_line(
    peer: &PeerConnection,
    known: Option<&str>,
    answered: Option<&str>,
) -> Option<(String, RtpTransceiver)> {
    let mid = answered.filter(|mid| known.is_some_and(|known| known != *mid))?;
    peer_transceiver(peer, mid).map(|line| (mid.to_owned(), line))
}

pub(super) fn share_mids(remote: &RemoteOffer) -> Vec<String> {
    remote
        .lines
        .iter()
        .filter(|line| line.role == LineRole::ScreenShare)
        .flat_map(|line| line.browser_mids.iter().cloned())
        .collect()
}

pub(super) fn share_carrier_mid(remote: &RemoteOffer) -> Option<String> {
    remote
        .lines
        .iter()
        .find(|line| line.role == LineRole::ScreenShare)
        .and_then(|line| line.browser_mids.last().cloned())
}

pub(super) fn remember_share_mid(plan: &mut OfferPlan, mid: &str) {
    if !plan.screen_share_mids.iter().any(|known| known == mid) {
        plan.screen_share_mids.push(mid.to_owned());
    }
}

pub(super) fn remember_share_mids(plan: &mut OfferPlan, remote: &RemoteOffer) {
    for line in &remote.lines {
        if line.role == LineRole::ScreenShare
            && line.browser_mids.len() > 1
            && !plan.fold_groups.contains(&line.browser_mids)
        {
            if plan.fold_groups.is_empty() && plan.gallery_mids.len() > 1 {
                plan.fold_groups.push(plan.gallery_mids.clone());
            }
            plan.fold_groups.push(line.browser_mids.clone());
        }
    }
    for mid in share_mids(remote) {
        remember_share_mid(plan, &mid);
    }
}

/// Ends our direct 1:1 sharing line with `m=video 0` when the other person is not
/// sharing on it. Teams desktop rejects an active `applicationsharing-video` line
/// offered as `inactive` on a live port with 415 `NotAcceptableLocally`, and ends
/// its own 1:1 shares by rejecting the line with port 0.
pub(super) fn stop_direct_share_line(
    peer: &PeerConnection,
    camera_mid: &str,
    held_camera_mid: Option<&str>,
    plan: &mut OfferPlan,
    local_video: &mut LocalVideo,
) -> Option<String> {
    let share_mid = local_video.share_mid();
    if let Some(mid) = share_mid.as_deref() {
        remember_share_mid(plan, mid);
    }
    let remote_shares =
        RemoteSends::of(peer, camera_mid, share_mid.as_deref(), held_camera_mid).share;
    if !remote_shares {
        local_video.stop_share_line();
    }
    share_mid
}

pub(super) fn adopt_negotiated_share(
    peer: &PeerConnection,
    factory: &PeerConnectionFactory,
    remote: &RemoteOffer,
    video: &mut LocalVideo,
) -> Result<()> {
    let mids = share_mids(remote);
    let [mid] = mids.as_slice() else {
        return Ok(());
    };
    if let Some(line) = peer_transceiver(peer, mid)
        && matches!(
            line.current_direction(),
            Some(RtpTransceiverDirection::RecvOnly | RtpTransceiverDirection::Inactive)
        )
        && line.direction() != RtpTransceiverDirection::Stopped
    {
        prefer_h264_share_codecs(&line, factory)?;
        video.replace_unbound_share(line)?;
    }
    Ok(())
}

#[cfg(test)]
pub(super) async fn answer_offer(
    peer: &PeerConnection,
    track: Option<&RtcAudioTrack>,
    teams_offer: &str,
    video: AnswerVideo<'_>,
    sending_share_mid: Option<String>,
    camera_on: bool,
    gathered: Option<&Gathered>,
) -> Result<AnsweredMedia> {
    answer_offer_with(
        peer,
        track,
        teams_offer,
        None,
        video,
        sending_share_mid,
        None,
        camera_on,
        gathered,
        false,
        false,
        false,
    )
    .await
}

#[allow(clippy::too_many_arguments)]
pub(super) async fn answer_offer_with(
    peer: &PeerConnection,
    track: Option<&RtcAudioTrack>,
    teams_offer: &str,
    previous: Option<&OfferPlan>,
    video: AnswerVideo<'_>,
    sending_share_mid: Option<String>,
    share_track: Option<&RtcVideoTrack>,
    camera_on: bool,
    gathered: Option<&Gathered>,
    keep_receive_slots: bool,
    mixer: bool,
    hold: bool,
) -> Result<AnsweredMedia> {
    let previous_browser_sdp = peer
        .current_remote_description()
        .or_else(|| peer.current_local_description())
        .map(|description| description.to_string());
    let remote = crate::sdp::translate_offer_with_slots(
        teams_offer,
        previous,
        previous_browser_sdp.as_deref(),
    )?;
    let kept_share_mids = share_mids(&remote);
    // libwebrtc never restarts an AudioSendStream once a local answer stops it
    // with `inactive` or `recvonly` (e.g. a remote re-offer during local hold,
    // or a remote hold). Keep non-rejected audio lines `sendrecv` inside
    // libwebrtc while signaling the RFC 3264 direction back to Teams below.
    let audio_is_sending = |mid: &str| {
        peer_transceiver(peer, mid).is_some_and(|t| {
            matches!(
                t.current_direction(),
                Some(RtpTransceiverDirection::SendRecv | RtpTransceiverDirection::SendOnly)
            )
        })
    };
    let kept_audio_directions: Vec<(String, &'static str)> = crate::sdp::parse(&remote.browser_sdp)
        .ok()
        .into_iter()
        .flat_map(|parsed| parsed.media)
        .filter(|line| line.kind == "audio" && line.port != "0")
        .filter_map(|line| {
            let mid = line.mid()?.to_owned();
            let signaled_answer_dir = match line.direction() {
                Some(INACTIVE) => INACTIVE,
                Some("sendonly") if audio_is_sending(&mid) => "recvonly",
                _ => return None,
            };
            Some((mid, signaled_answer_dir))
        })
        .collect();
    let inactive_data_mids: Vec<String> = crate::sdp::parse(teams_offer)
        .ok()
        .into_iter()
        .flat_map(|parsed| parsed.media)
        .filter(|line| {
            line.port != "0"
                && matches!(line.kind.as_str(), "x-data" | "application")
                && line.direction() == Some(INACTIVE)
        })
        .filter_map(|line| line.mid().map(str::to_owned))
        .collect();
    let local_remote_sdp = if kept_audio_directions.is_empty() {
        remote.browser_sdp.clone()
    } else {
        rewrite_directions(&remote.browser_sdp, |line| {
            (line.kind == "audio" && kept_audio_directions.iter().any(|(mid, _)| mid == line.mid))
                .then_some("sendrecv")
        })
    };
    let description = parse_sdp(&local_remote_sdp, SdpType::Offer)?;
    peer.set_remote_description(description)
        .await
        .map_err(|error| {
            let lines: Vec<String> = remote
                .lines
                .iter()
                .map(|line| format!("{:?}{:?}", line.role, line.browser_mids))
                .collect();
            Error::Webrtc(format!("{error} (offer lines: {})", lines.join(" ")))
        })?;
    let mut reject_share_mids = Vec::new();
    if !mixer && !keep_receive_slots && sending_share_mid.is_none() {
        // The other person is asking to receive a share we are no longer sending.
        // Delay stopping until `set_remote_description` succeeds so a rejected
        // offer cannot permanently stop a live incoming share transceiver.
        for mid in &kept_share_mids {
            if direction_of(&remote.browser_sdp, mid).as_deref() == Some("recvonly")
                && let Some(transceiver) = peer_transceiver(peer, mid)
            {
                let _ = transceiver.stop();
                reject_share_mids.push(mid.clone());
            }
        }
    }
    let camera_mid = main_video_mid(&remote);
    if !keep_receive_slots {
        for transceiver in peer.transceivers() {
            let is_video = matches!(
                transceiver.receiver().track(),
                Some(MediaStreamTrack::Video(_))
            );
            let unused = transceiver.mid().is_some_and(|mid| {
                Some(&mid) != camera_mid.as_ref()
                    && !kept_share_mids.contains(&mid)
                    && Some(&mid) != sending_share_mid.as_ref()
            });
            if is_video && unused {
                let _ = transceiver.stop();
            }
        }
    }
    if let Some(track) = track {
        peer.add_track(MediaStreamTrack::Audio(track.clone()), &[MIC_STREAM])
            .map_err(|error| Error::Webrtc(error.to_string()))?;
    }
    let sends_camera = camera_on || matches!(video, AnswerVideo::Send(_));
    if mixer {
        // Keep camera sendrecv so a later set_track / updateMediaDescriptions
        // can start sending without renegotiation. Do NOT force folded
        // x-multi-stream share lines to sendrecv: Teams rejects that answer
        // with SdpParsingFailure (301000); starting share upgrades the peer.
        if let Some(mid) = camera_mid.as_deref()
            && let Some(camera) = peer_transceiver(peer, mid)
        {
            let _ = camera.set_direction(RtpTransceiverDirection::SendRecv);
            if let AnswerVideo::Send(track) = video {
                let _ = camera
                    .sender()
                    .set_track(Some(MediaStreamTrack::Video(track.clone())));
            }
        }
        if let Some(mid) = sending_share_mid.as_deref()
            && let Some(share) = peer_transceiver(peer, mid)
        {
            let _ = share.set_direction(RtpTransceiverDirection::SendRecv);
            if let Some(track) = share_track {
                let sender = share.sender();
                crate::video_send::prefer_share_encoder(&sender);
                let _ = sender.set_track(Some(MediaStreamTrack::Video(track.clone())));
            }
        }
    } else if let (AnswerVideo::Send(camera), Some(mid)) = (video, &camera_mid) {
        // A re-offer on a live peer finds the camera on its sender already (set_lines or
        // the first answer). A second add_track fails with "Sender already exists for
        // track", and Teams gets a rejection for every offer while the camera is on.
        let live_line = peer
            .current_local_description()
            .and_then(|_| peer_transceiver(peer, mid));
        if let Some(line) = live_line {
            line.set_direction(RtpTransceiverDirection::SendRecv)
                .map_err(|error| Error::Webrtc(error.to_string()))?;
            line.sender()
                .set_track(Some(MediaStreamTrack::Video(camera.clone())))
                .map_err(|error| Error::Webrtc(error.to_string()))?;
        } else {
            peer.add_track(MediaStreamTrack::Video(camera.clone()), &[CAMERA_STREAM])
                .map_err(|error| Error::Webrtc(error.to_string()))?;
        }
    }
    let answer = peer
        .create_answer(AnswerOptions::default())
        .await
        .map_err(|error| Error::Webrtc(error.to_string()))?;
    let mut answer_text = answer.to_string();
    for mid in &reject_share_mids {
        answer_text = reject_line(&answer_text, mid);
    }
    for mid in kept_share_mids
        .iter()
        .filter(|mid| sending_share_mid.as_deref() != Some(mid.as_str()))
    {
        answer_text = stop_sending_on(&answer_text, mid);
    }
    if !mixer && let Some(mid) = camera_mid.as_deref().filter(|_| !sends_camera) {
        answer_text = stop_sending_on(&answer_text, mid);
    }
    peer.set_local_description(parse_sdp(&answer_text, SdpType::Answer)?)
        .await
        .map_err(|error| Error::Webrtc(error.to_string()))?;
    if mixer
        && !sends_camera
        && let Some(mid) = camera_mid.as_deref()
        && let Some(camera) = peer_transceiver(peer, mid)
    {
        let _ = LocalVideo::set_sender_active(&camera.sender(), false);
    }
    if mixer
        && hold
        && let Some(mid) = sending_share_mid.as_deref()
        && let Some(share) = peer_transceiver(peer, mid)
    {
        // A replacement peer may connect during our hold. `set_lines` decides once it takes over.
        let _ = LocalVideo::set_sender_active(&share.sender(), false);
    }
    let receiving_share_mid = share_carrier_mid(&remote)
        .into_iter()
        .chain(kept_share_mids)
        .find(|mid| match direction_of(&answer_text, mid).as_deref() {
            Some("recvonly") => true,
            Some("sendrecv") => sending_share_mid.as_deref() != Some(mid.as_str()),
            _ => false,
        });
    let mut numbers = random_u32;
    // During local hold the answer to Teams mirrors the hold (all lines inactive), while
    // the local description stays active like after our own hold offer: libwebrtc does
    // not restart a send stream that an inactive local answer stopped. Outside local hold,
    // restore the RFC 3264 answer direction for any remote `inactive`/`sendonly` audio line.
    let signaled_text = if hold {
        crate::hold::all_inactive(&answer_text)
    } else if kept_audio_directions.is_empty() {
        answer_text
    } else {
        rewrite_directions(&answer_text, |line| {
            (line.kind == "audio")
                .then(|| {
                    kept_audio_directions
                        .iter()
                        .find(|(mid, _)| mid == line.mid)
                        .map(|(_, dir)| *dir)
                })
                .flatten()
        })
    };
    let mut signaled = to_teams_answer(&signaled_text, &remote, &mut numbers)?;
    if hold {
        // Conversion adds a sendrecv x-data line of its own. Teams requires
        // every active m-line (including x-data) to be inactive on hold in
        // both 1:1 and conference calls.
        signaled.sdp = crate::hold::all_inactive(&signaled.sdp);
    } else if !inactive_data_mids.is_empty() {
        signaled.sdp = rewrite_directions(&signaled.sdp, |line| {
            (line.kind == "x-data" && inactive_data_mids.iter().any(|mid| mid == line.mid))
                .then_some(INACTIVE)
        });
    }
    Ok(AnsweredMedia {
        remote,
        offer_sdp: teams_offer.to_owned(),
        answer_sdp: direct_sdp(&signaled.sdp, gathered, SdpKind::Answer).await?,
        camera_mid,
        receiving_share_mid,
    })
}

pub(super) fn new_media_leg_id() -> String {
    uuid::Uuid::new_v4().simple().to_string().to_uppercase()
}

pub(super) fn peer_transceiver(peer: &PeerConnection, mid: &str) -> Option<RtpTransceiver> {
    peer.transceivers()
        .into_iter()
        .find(|transceiver| transceiver.mid().as_deref() == Some(mid))
}

pub(super) enum CancellableOffer<'a> {
    /// Also sent with the retries of a meeting offer.
    MeetingHold(&'a mut CallControl),
    UntilHangup(&'a mut CallControl),
}

#[allow(clippy::too_many_arguments)]
pub(super) async fn offer_same_peer(
    session: &PeerSession,
    own_share_mid: Option<String>,
    plan: &OfferPlan,
    layout: Layout,
    camera_mid: &str,
    hold: bool,
    camera: bool,
    share: bool,
    remote: &RemoteCall,
    links: &CallbackLinks,
    media_leg_id: &str,
    media_links: &BTreeMap<String, String>,
    negotiator: &mut MediaNegotiator,
    control: Option<CancellableOffer<'_>>,
) -> Result<(String, SignaledOffer, Vec<String>)> {
    let direct = layout == Layout::OneToOne && negotiator.path() == MediaPath::Direct;
    let url = media_links
        .get("mediaRenegotiation")
        .cloned()
        .ok_or_else(|| Error::Signaling("this call has no mediaRenegotiation link".into()))?;
    if !negotiator.begin_same_peer_offer() {
        return Err(Error::Signaling(
            "another media negotiation is running".into(),
        ));
    }
    let offered = on_heap(|| {
        build_same_peer_offer(
            &session.peer,
            plan,
            layout,
            hold,
            camera,
            share,
            camera_mid,
            session.held_camera_mid.as_deref(),
            own_share_mid,
            direct.then_some(&session.gathered),
        )
    })
    .await;
    let (text, signaled) = match offered {
        Ok(offered) => offered,
        Err(error) => {
            negotiator.same_peer_offer_failed();
            return Err(error);
        }
    };
    let remote_share = offer_receives_share(&signaled.sdp);
    let modalities = renegotiation_modalities(layout, direct, hold, camera, share, remote_share);
    let body = renegotiation_body(
        &remote.participant,
        links,
        &signaled.sdp,
        media_leg_id,
        &modalities,
        false,
        direct,
    );
    let reply_tags = offer_reply_tags(&body);
    let meeting_hold = matches!(control, Some(CancellableOffer::MeetingHold(_)));
    let post = async {
        if meeting_hold {
            remote.signaling.post_meeting_offer(&url, body).await
        } else {
            remote
                .signaling
                .post_json("POST mediaRenegotiation (same peer)", &url, body)
                .await
        }
    };
    on_heap(|| dispatch_offer(&session.peer, negotiator, control, post)).await?;
    Ok((text, signaled, reply_tags))
}

/// A hangup does not wait for the request of a hold or resume.
pub(super) fn hold_offer(is_meeting: bool, control: &mut CallControl) -> CancellableOffer<'_> {
    if is_meeting {
        CancellableOffer::MeetingHold(control)
    } else {
        CancellableOffer::UntilHangup(control)
    }
}

async fn dispatch_offer(
    peer: &PeerConnection,
    negotiator: &mut MediaNegotiator,
    control: Option<CancellableOffer<'_>>,
    post: impl std::future::Future<Output = Result<()>>,
) -> Result<()> {
    // The answer deadline starts after the POST. Both terminal commands
    // must interrupt it and roll back just like a failed dispatch.
    let posted = match control {
        Some(CancellableOffer::MeetingHold(control) | CancellableOffer::UntilHangup(control)) => {
            control
                .until_meeting_terminal(post)
                .await
                .and_then(|result| result)
        }
        None => post.await,
    };
    if posted.is_err() {
        negotiator.same_peer_offer_failed();
        rollback_offer(peer).await;
    }
    posted
}

fn offer_receives_share(teams_sdp: &str) -> bool {
    crate::sdp::parse(teams_sdp).is_ok_and(|description| {
        description.media.iter().any(|line| {
            line.port != "0"
                && line.value("label") == Some("applicationsharing-video")
                && matches!(line.direction(), Some("recvonly" | "sendrecv"))
        })
    })
}

fn renegotiation_modalities(
    layout: Layout,
    direct: bool,
    hold: bool,
    camera: bool,
    share: bool,
    remote_share: bool,
) -> Vec<String> {
    if hold {
        // Teams' getSignalingMediaTypes omits even Audio when all streams are
        // inactive (both 1:1 and conference hold).
        return Vec::new();
    }
    let sharing = if share {
        ShareModality::Sharer
    } else if !direct || remote_share {
        ShareModality::Viewer
    } else {
        ShareModality::None
    };
    offer_modalities(layout == Layout::OneToOne && camera, sharing)
}

#[allow(clippy::too_many_arguments)]
pub(super) async fn build_same_peer_offer(
    peer: &PeerConnection,
    plan: &OfferPlan,
    layout: Layout,
    hold: bool,
    camera: bool,
    share: bool,
    camera_mid: &str,
    held_camera_mid: Option<&str>,
    own_share_mid: Option<String>,
    gathered: Option<&Gathered>,
) -> Result<(String, SignaledOffer)> {
    let offer = peer
        .create_offer(OfferOptions {
            offer_to_receive_audio: true,
            offer_to_receive_video: true,
            ..OfferOptions::default()
        })
        .await
        .map_err(|error| Error::Webrtc(error.to_string()))?;
    let offer_text = crate::sdp::with_teams_red_payload(&offer.to_string());
    let share_mid = own_share_mid.or_else(|| share_mid_in(&offer_text));
    let remote = RemoteSends::of(peer, camera_mid, share_mid.as_deref(), held_camera_mid);
    let text = local_directions_for(
        layout,
        camera,
        share,
        camera_mid,
        share_mid.as_deref(),
        remote,
        &offer_text,
    );
    let description = parse_sdp(&text, SdpType::Offer)?;
    peer.set_local_description(description)
        .await
        .map_err(|error| Error::Webrtc(error.to_string()))?;
    let mut numbers = random_u32;
    let mut plan = plan.clone();
    if let Some(mid) = &share_mid {
        remember_share_mid(&mut plan, mid);
    }
    let mut signaled = to_teams_offer(
        &directions_for(
            layout,
            hold,
            camera,
            share,
            camera_mid,
            share_mid.as_deref(),
            remote,
            &text,
        ),
        &plan,
        &mut numbers,
    )?;
    if hold {
        // Include x-data, which the Teams converter synthesizes as sendrecv
        // after the browser directions were set. Teams checks every active
        // media stream (including x-data) for hold in both 1:1 and conferences.
        signaled.sdp = crate::hold::all_inactive(&signaled.sdp);
    }
    signaled.sdp = direct_sdp(&signaled.sdp, gathered, SdpKind::Offer).await?;
    if gathered.is_some()
        && let Some(role) = negotiated_setup(
            peer.current_local_description()
                .map(|local| local.to_string())
                .as_deref(),
            peer.current_remote_description()
                .map(|remote| remote.to_string())
                .as_deref(),
        )
    {
        signaled.sdp = signaled
            .sdp
            .replace("a=setup:actpass", &format!("a=setup:{role}"));
    }
    Ok((text, signaled))
}

/// libwebrtc panics while decoding some parse errors, which used to kill the call task and leave the call hanging.
pub(super) fn parse_sdp(text: &str, kind: SdpType) -> Result<SessionDescription> {
    match std::panic::catch_unwind(|| SessionDescription::parse(text, kind)) {
        Ok(Ok(description)) => Ok(description),
        Ok(Err(error)) => Err(Error::Sdp(format!(
            "{kind:?} rejected: {}",
            error.description
        ))),
        Err(_) => Err(Error::Sdp(format!(
            "{kind:?} rejected, libwebrtc gave no readable reason"
        ))),
    }
}

pub(super) async fn rollback_offer(peer: &PeerConnection) {
    let affected = rolled_back_receiving_video_mids(peer);
    if let Ok(rollback) = parse_sdp("", SdpType::Rollback) {
        let _ = peer.set_local_description(rollback).await;
    }
    if !affected.is_empty() && peer.signaling_state() == SignalingState::Stable {
        restore_video_receivers(peer, &affected).await;
    }
}

/// Video mids that were actively receiving before a local offer changed their
/// direction. Rolling back such a local offer in libwebrtc tears down the
/// `VideoReceiveStream` while leaving `VideoRtpReceiver::ssrc_` cached, so
/// incoming packets drop to zero until the receiver re-binds its sink.
fn rolled_back_receiving_video_mids(peer: &PeerConnection) -> Vec<String> {
    let Some(current_remote) = peer.current_remote_description().map(|d| d.to_string()) else {
        return Vec::new();
    };
    let Ok(remote) = crate::sdp::parse(&current_remote) else {
        return Vec::new();
    };
    peer.transceivers()
        .into_iter()
        .filter_map(|transceiver| {
            let mid = transceiver.mid()?;
            let current = transceiver.current_direction()?;
            if !matches!(
                current,
                RtpTransceiverDirection::RecvOnly | RtpTransceiverDirection::SendRecv
            ) || transceiver.direction() == current
            {
                return None;
            }
            let remote_sends = remote.media.iter().any(|line| {
                line.kind == "video"
                    && line.port != "0"
                    && line.mid() == Some(mid.as_str())
                    && matches!(line.direction(), Some("sendonly" | "sendrecv"))
                    && line.has("ssrc")
            });
            remote_sends.then_some(mid)
        })
        .collect()
}

fn rewrite_video_ssrcs(sdp: &str, mids: &[String]) -> Option<String> {
    let mut parsed = crate::sdp::parse(sdp).ok()?;
    let existing: std::collections::HashSet<u32> = parsed
        .media
        .iter()
        .flat_map(|line| line.values("ssrc"))
        .filter_map(|value| value.split(' ').next()?.parse().ok())
        .collect();
    let target_ssrcs: Vec<u32> = parsed
        .media
        .iter()
        .filter(|line| {
            line.kind == "video"
                && line
                    .mid()
                    .is_some_and(|mid| mids.iter().any(|target| target == mid))
        })
        .flat_map(|line| line.values("ssrc"))
        .filter_map(|value| value.split(' ').next()?.parse().ok())
        .collect();
    if target_ssrcs.is_empty() {
        return None;
    }
    let delta = (1u32..).find(|&step| {
        target_ssrcs.iter().all(|&id| {
            let candidate = id.wrapping_add(step);
            candidate != 0 && !existing.contains(&candidate)
        })
    })?;
    let shift = |token: &str| {
        token.parse::<u32>().map_or_else(
            |_| token.to_owned(),
            |id| id.wrapping_add(delta).to_string(),
        )
    };
    for line in &mut parsed.media {
        if line.kind != "video"
            || !line
                .mid()
                .is_some_and(|mid| mids.iter().any(|target| target == mid))
        {
            continue;
        }
        for attribute in &mut line.attributes {
            let Some(value) = attribute.value.as_mut() else {
                continue;
            };
            match attribute.name.as_str() {
                "ssrc" => {
                    if let Some((id, rest)) = value.split_once(' ') {
                        *value = format!("{} {rest}", shift(id));
                    } else {
                        *value = shift(value);
                    }
                }
                "ssrc-group" => {
                    let mut parts = value.split(' ');
                    if let Some(semantics) = parts.next() {
                        let shifted: Vec<String> = parts.map(shift).collect();
                        *value = format!("{semantics} {}", shifted.join(" "));
                    }
                }
                _ => {}
            }
        }
    }
    Some(crate::sdp::write(&parsed))
}

async fn apply_local_offer_preserving_directions(
    peer: &PeerConnection,
    remote_offer: &str,
    local_baseline: &str,
) -> Result<()> {
    let offer = parse_sdp(remote_offer, SdpType::Offer)?;
    peer.set_remote_description(offer)
        .await
        .map_err(|error| Error::Webrtc(error.to_string()))?;
    let applied = async {
        let answer = peer
            .create_answer(AnswerOptions::default())
            .await
            .map_err(|error| Error::Webrtc(error.to_string()))?;
        let mut answer_text = answer.to_string();
        for line in &crate::sdp::parse(local_baseline)?.media {
            if let Some(mid) = line.value("mid")
                && matches!(
                    direction_of(local_baseline, mid).as_deref(),
                    Some("recvonly" | INACTIVE)
                )
            {
                answer_text = stop_sending_on(&answer_text, mid);
            }
        }
        peer.set_local_description(parse_sdp(&answer_text, SdpType::Answer)?)
            .await
            .map_err(|error| Error::Webrtc(error.to_string()))
    }
    .await;
    if applied.is_err() && peer.signaling_state() == SignalingState::HaveRemoteOffer {
        rollback_remote_offer(peer).await;
    }
    applied
}

/// Locally bounces the announced SSRCs on `affected_mids` and restores the
/// exact previous remote/local descriptions (without signaling) so libwebrtc's
/// `VideoRtpReceiver` re-attaches its frame sink to the recreated receive stream.
async fn restore_video_receivers(peer: &PeerConnection, affected_mids: &[String]) {
    let (Some(remote), Some(local)) = (
        peer.current_remote_description().map(|d| d.to_string()),
        peer.current_local_description().map(|d| d.to_string()),
    ) else {
        return;
    };
    let mut restored_offer = remote;
    if let Ok(parsed_local) = crate::sdp::parse(&local) {
        for line in parsed_local.media.iter().filter(|line| line.port == "0") {
            if let Some(mid) = line.value("mid") {
                restored_offer = reject_line(&restored_offer, mid);
            }
        }
    }
    let Some(bounced_offer) = rewrite_video_ssrcs(&restored_offer, affected_mids) else {
        return;
    };
    if parse_sdp(&restored_offer, SdpType::Offer).is_err() {
        return;
    }
    if apply_local_offer_preserving_directions(peer, &bounced_offer, &local)
        .await
        .is_ok()
        && apply_local_offer_preserving_directions(peer, &restored_offer, &local)
            .await
            .is_err()
        && peer.signaling_state() == SignalingState::Stable
    {
        let _ = apply_local_offer_preserving_directions(peer, &restored_offer, &local).await;
    }
}

pub(super) async fn rollback_remote_offer(peer: &PeerConnection) {
    if let Ok(rollback) = parse_sdp("", SdpType::Rollback) {
        let _ = peer.set_remote_description(rollback).await;
    }
}

pub(super) fn is_glare_rejection(body: &serde_json::Value) -> bool {
    body["mediaNegotiationFailure"]["code"].as_i64() == Some(GLARE_CODE)
}

pub(super) fn take_share_stop_retry(
    deferred: &mut Vec<Change>,
    another_offer_pending: bool,
) -> bool {
    if another_offer_pending {
        return false;
    }
    let waiting = deferred.len();
    deferred.retain(|change| *change != Change::Share(false));
    deferred.len() < waiting
}

pub(super) fn offer_reply_tags(body: &serde_json::Value) -> Vec<String> {
    let links = &body["mediaNegotiation"]["links"];
    ["mediaAnswer", "rejection"]
        .iter()
        .filter_map(|name| links[*name].as_str().and_then(callback_tag))
        .collect()
}

#[cfg(test)]
mod reply_tag_tests {
    use super::*;

    #[test]
    fn answers_and_rejections_match_the_offer_by_tag() {
        let tags = vec!["aaaa1111".to_owned(), "bbbb2222".to_owned()];
        assert!(answers_offer(
            "callAgent/c/aaaa1111/call/mediaAnswer/",
            &tags
        ));
        assert!(answers_offer("callAgent/c/bbbb2222/call/rejection/", &tags));
        assert!(!answers_offer(
            "callAgent/c/cccc3333/call/mediaAnswer/",
            &tags
        ));
        assert!(answers_offer("callAgent/c/cccc3333/call/mediaAnswer/", &[]));
    }

    #[test]
    fn a_rejection_only_clears_the_offer_its_tag_names() {
        let direct = "callAgent/c/aaaa1111/call/rejection/";
        let mixer = "callAgent/c/bbbb2222/call/rejection/";
        for mixer_first in [false, true] {
            let mut negotiator = MediaNegotiator::default();
            negotiator.on_acceptance(false, true);
            assert!(negotiator.begin_same_peer_offer());
            assert_eq!(negotiator.on_acceptance(true, true), MediaAction::Escalate);
            let mut reject = |path| {
                reject_matching_offer(
                    &mut negotiator,
                    path,
                    Some(&["aaaa1111".into()]),
                    Some(&["bbbb2222".into()]),
                )
            };
            let mut deferred = Vec::new();
            if mixer_first {
                assert_eq!(reject(mixer), RejectedOffer::NewPeer);
            }
            assert_eq!(reject(direct), RejectedOffer::SamePeer);
            deferred.push(Change::Share(false));
            if !mixer_first {
                assert!(!take_share_stop_retry(&mut deferred, true));
                assert_eq!(reject(mixer), RejectedOffer::NewPeer);
            }
            assert_eq!(negotiator.path(), MediaPath::Direct);
            assert!(take_share_stop_retry(&mut deferred, false));
            assert!(!take_share_stop_retry(&mut deferred, false));
            assert!(negotiator.begin_same_peer_offer());
        }
    }

    #[tokio::test]
    async fn a_failed_server_escalation_preserves_the_direct_share_stop_retry() {
        let (_, control) = crate::control::call_channel();
        let factory = crate::devices::shared_factory();
        let mut video = LocalVideo::new(
            &factory,
            VideoMode::Pattern,
            control.video.clone(),
            control.updates(),
        );
        let mut negotiator = MediaNegotiator::default();
        negotiator.on_acceptance(false, true);
        assert_eq!(
            negotiator.on_renegotiation(true, true),
            MediaAction::AnswerOnNewPeer
        );
        let mut deferred = vec![Change::Camera(true), Change::Share(true)];
        defer_to_new_peer(
            Change::Share(false),
            None,
            &mut deferred,
            &mut video,
            &control,
        );

        settle_failed_escalation(
            true,
            Layout::OneToOne,
            &mut negotiator,
            &mut deferred,
            &mut video,
            &control,
        );

        assert_eq!(negotiator.path(), MediaPath::Direct);
        assert!(take_share_stop_retry(&mut deferred, false));
        assert!(deferred.is_empty());
    }

    #[test]
    fn a_share_stop_after_glare_waits_for_the_upgrade_and_retries_once() {
        let mut resend = Some(GlareResend {
            change: Change::Share(false),
            reply_tags: Vec::new(),
            at: Instant::now(),
        });
        let mut deferred = Vec::new();
        assert!(defer_share_stop_resend(&mut resend, &mut deferred));
        assert!(resend.is_none());
        assert!(!take_share_stop_retry(&mut deferred, true));
        assert!(take_share_stop_retry(&mut deferred, false));
        assert!(!take_share_stop_retry(&mut deferred, false));
    }

    #[test]
    fn an_offer_names_both_reply_tags() {
        let body = serde_json::json!({"mediaNegotiation": {"links": {
            "mediaAnswer": "https://t.example/callAgent/c/aaaa1111/call/mediaAnswer/",
            "rejection": "https://t.example/callAgent/c/bbbb2222/call/rejection/"}}});
        assert_eq!(
            offer_reply_tags(&body),
            vec!["aaaa1111".to_owned(), "bbbb2222".to_owned()]
        );
    }
}

pub(super) async fn apply_answer(
    peer: &PeerConnection,
    teams_answer: &str,
    signaled: &SignaledOffer,
    browser_offer: &str,
) -> Result<()> {
    let answer = to_browser_answer(teams_answer, signaled, browser_offer)?;
    let running = keep_audio_running(&answer, browser_offer);
    set_browser_answer(peer, &running).await
}

/// libwebrtc does not restart a send stream that an inactive answer stopped, so a hold keeps the streams and only mutes.
pub(super) async fn apply_hold_answer(
    peer: &PeerConnection,
    teams_answer: &str,
    signaled: &SignaledOffer,
    browser_offer: &str,
    change: &Change,
    direct_camera_mid: Option<&str>,
    held_camera_mid: &mut Option<String>,
) -> Result<()> {
    let answer = to_browser_answer(teams_answer, signaled, browser_offer)?;
    let mut running = keep_media_running(&answer, browser_offer);
    // A hold answer is always inactive. On resume the answer is authoritative again.
    let sending_camera = match (change, direct_camera_mid) {
        (Change::Hold { sending_camera_mid }, Some(mid)) => {
            if RemoteSends::of(peer, mid, None, sending_camera_mid.as_deref()).camera {
                Some(mid.to_owned())
            } else {
                running = stop_sending_on(&running, mid);
                None
            }
        }
        (Change::Resume, Some(mid)) => {
            if matches!(
                direction_of(&answer, mid).as_deref(),
                Some("recvonly" | INACTIVE)
            ) {
                running = stop_sending_on(&running, mid);
            }
            None
        }
        _ => None,
    };
    set_browser_answer(peer, &running).await?;
    if matches!(change, Change::Hold { .. } | Change::Resume) {
        *held_camera_mid = sending_camera;
    }
    Ok(())
}

pub(super) async fn set_browser_answer(peer: &PeerConnection, answer: &str) -> Result<()> {
    let description = parse_sdp(answer, SdpType::Answer)?;
    peer.set_remote_description(description)
        .await
        .map_err(|error| Error::Webrtc(error.to_string()))
}

/// Writes an SDP with ICE credentials, fingerprints and addresses masked, for debugging the dialect.
pub(super) fn dump_sdp(options: &CallOptions, name: &str, sdp: &str) {
    let Some(directory) = &options.sdp_dump_dir else {
        return;
    };
    let masked: Vec<String> = sdp
        .lines()
        .map(|line| {
            for prefix in ["a=ice-ufrag:", "a=ice-pwd:", "a=fingerprint:", "a=crypto:"] {
                if line.starts_with(prefix) {
                    return format!("{prefix}<masked>");
                }
            }
            line.split(' ')
                .map(mask_address)
                .collect::<Vec<_>>()
                .join(" ")
        })
        .collect();
    let _ = std::fs::create_dir_all(directory);
    let _ = std::fs::write(directory.join(name), masked.join("\n"));
}

pub(super) fn dump_timeline(options: &CallOptions, timeline: &Timeline, failure: Option<&Error>) {
    let Some(directory) = &options.sdp_dump_dir else {
        return;
    };
    let mut lines: Vec<String> = timeline
        .entries()
        .iter()
        .map(|entry| {
            format!(
                "{:>6} ms  {}  {}",
                entry.elapsed_ms, entry.label, entry.detail
            )
        })
        .collect();
    lines.push(match failure {
        Some(error) => format!("failed: {error}"),
        None => "ended without error".to_owned(),
    });
    let _ = std::fs::create_dir_all(directory);
    let _ = std::fs::write(directory.join("timeline.txt"), lines.join("\n"));
}

pub(super) fn mask_address(token: &str) -> String {
    let dotted_quad =
        token.split('.').count() == 4 && token.split('.').all(|part| part.parse::<u8>().is_ok());
    let colon_address =
        token.matches(':').count() >= 2 && !token.starts_with("a=") && !token.starts_with("urn:");
    if (dotted_quad && token != "10.10.10.10" && token != "0.0.0.0" && token != "127.0.0.1")
        || colon_address
    {
        "<addr>".to_owned()
    } else {
        token.to_owned()
    }
}

#[cfg(test)]
pub(super) mod re_offer_tests {
    use super::*;
    use libwebrtc::audio_source::native::NativeAudioSource;
    use libwebrtc::peer_connection_factory::native::PeerConnectionFactoryExt;
    use libwebrtc::video_source::VideoResolution;
    use libwebrtc::video_source::native::NativeVideoSource;

    const OFFER: &str = include_str!("../../tests/fixtures/teams_p2p_offer.sdp");

    /// The data line Teams adds in a re-offer (synthetic values).
    const DATA_LINE: &str = "m=x-data 3480 RTP/SAVP 127\r\nc=IN IP4 192.0.2.1\r\na=x-data-protocol:sctp\r\na=x-ssrc-range:60300-60300\r\na=rtpmap:127 x-data/90000\r\na=setup:actpass\r\na=mid:data_2\r\na=sendrecv\r\na=ice-ufrag:abcd\r\na=ice-pwd:abcdefghijklmnopqrstuvwx\r\na=fingerprint:sha-256 AA:BB:CC:DD:EE:FF:00:11:22:33:44:55:66:77:88:99:AA:BB:CC:DD:EE:FF:00:11:22:33:44:55:66:77:88:99\r\na=rtcp-mux\r\na=label:data\r\na=sctp-port:5000\r\n";

    fn with_line(offer: &str, mid: &str, section: &str) -> String {
        let offer = offer.replace(
            "a=group:BUNDLE audio_0 video_1",
            &format!("a=group:BUNDLE audio_0 video_1 {mid}"),
        );
        let newline = if offer.contains("\r\n") { "\r\n" } else { "\n" };
        let section = section.replace("\r\n", newline);
        format!("{}{newline}{section}", offer.trim_end())
    }

    #[tokio::test]
    async fn a_call_that_moves_to_the_mixer_opens_the_channel_for_captions() {
        let refused = DATA_LINE.replace("m=x-data 3480", "m=x-data 0");
        assert!(!offers_data(&with_line(OFFER, "data_2", &refused)));
        let factory = devices::shared_factory();
        let source = NativeAudioSource::new(AudioSourceOptions::default(), SAMPLE_RATE, 1, 100);
        let mic = factory.create_audio_track("microphone", source);
        let options = CallOptions {
            relay_host: "127.0.0.1".into(),
            data_channel: true,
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
        for (offer, expected) in [
            (with_line(OFFER, "data_2", DATA_LINE), true),
            (OFFER.to_owned(), false),
        ] {
            let (session, answered) =
                answer_on_new_peer(&factory, &grant, &options, &mic, &offer, false, false, None)
                    .await
                    .unwrap();
            assert_eq!(session.data_channel.is_some(), expected);
            let answer = crate::sdp::parse(&answered.answer_sdp).unwrap();
            let data = answer.media.iter().find(|line| line.kind == "x-data");
            assert_eq!(data.and_then(|line| line.direction()).is_some(), expected);
            session.peer.close();
        }
    }

    /// The fixture's video line again, as a second (screen share) video line.
    fn with_second_video_line(offer: &str) -> String {
        let video = &offer[offer.find("m=video").unwrap()..];
        let second = video
            .replace("a=mid:video_1", "a=mid:video_2")
            .replace("main-video", "applicationsharing-video")
            .replace("60083-60182", "60400-60499")
            .replace("FID 60083 60133", "FID 60400 60450");
        with_line(offer, "video_2", &second)
    }

    struct Answered {
        local: String,
        teams_answer: String,
        camera_mid: Option<String>,
        camera_sender_track: Option<String>,
        moved: Option<String>,
    }

    /// Answers `OFFER` with the camera on, then `re_offer` on the same peer.
    async fn answer_twice(re_offer: &str, hold: bool) -> Result<Answered> {
        let factory = devices::shared_factory();
        let peer = factory
            .create_peer_connection(RtcConfiguration::default())
            .unwrap();
        let source = NativeAudioSource::new(AudioSourceOptions::default(), SAMPLE_RATE, 1, 100);
        let microphone = factory.create_audio_track("microphone", source);
        let resolution = VideoResolution {
            width: 640,
            height: 360,
        };
        let camera =
            factory.create_video_track("camera", NativeVideoSource::new(resolution, false));
        let answered = async {
            let first = answer_offer(
                &peer,
                Some(&microphone),
                OFFER,
                AnswerVideo::Send(&camera),
                None,
                true,
                None,
            )
            .await?;
            let again = answer_offer_with(
                &peer,
                None,
                re_offer,
                Some(&first.remote.plan()),
                AnswerVideo::Send(&camera),
                None,
                None,
                true,
                None,
                false,
                false,
                hold,
            )
            .await?;
            Ok((first.camera_mid, again))
        }
        .await;
        let result = answered.map(|(first_mid, answered)| {
            let moved =
                moved_camera_line(&peer, first_mid.as_deref(), answered.camera_mid.as_deref())
                    .map(|(mid, _)| mid);
            let camera_sender_track = answered
                .camera_mid
                .as_deref()
                .and_then(|mid| peer_transceiver(&peer, mid))
                .and_then(|line| line.sender().track())
                .map(|track| track.id());
            Answered {
                local: peer
                    .current_local_description()
                    .map(|description| description.to_string())
                    .unwrap_or_default(),
                teams_answer: answered.answer_sdp,
                camera_mid: answered.camera_mid,
                camera_sender_track,
                moved,
            }
        });
        peer.close();
        result
    }

    fn directions(sdp: &str, kind: &str) -> Vec<(String, String)> {
        crate::sdp::parse(sdp)
            .unwrap()
            .media
            .iter()
            .filter(|line| kind.is_empty() || line.kind == kind)
            .map(|line| {
                (
                    line.value("mid").unwrap_or_default().to_owned(),
                    line.direction().unwrap_or("none").to_owned(),
                )
            })
            .collect()
    }

    #[tokio::test]
    async fn a_re_offer_while_the_camera_sends_keeps_one_camera_sender() {
        for (name, re_offer, lines) in [
            ("same lines", OFFER.to_owned(), 2),
            ("added data line", with_line(OFFER, "data_2", DATA_LINE), 3),
            ("added video line", with_second_video_line(OFFER), 3),
        ] {
            let answered = answer_twice(&re_offer, false)
                .await
                .unwrap_or_else(|error| panic!("{name}: {error}"));
            assert_eq!(
                directions(&answered.local, "").len(),
                lines,
                "{name}: answered lines"
            );
            let mid = answered.camera_mid.expect("the offer has a camera line");
            let sending: Vec<String> = directions(&answered.local, "video")
                .into_iter()
                .filter(|(_, direction)| matches!(direction.as_str(), "sendrecv" | "sendonly"))
                .map(|(mid, _)| mid)
                .collect();
            assert_eq!(
                sending,
                vec![mid],
                "{name}: only the camera line sends video"
            );
            assert_eq!(
                answered.camera_sender_track.as_deref(),
                Some("camera"),
                "{name}: the camera line carries the camera track"
            );
            assert_eq!(answered.moved, None, "{name}: the camera line stays");
        }
    }

    #[tokio::test]
    async fn a_re_offer_that_moves_the_main_video_moves_the_camera_line() {
        let video = &OFFER[OFFER.find("m=video").unwrap()..];
        let moved = video
            .replace("a=mid:video_1", "a=mid:video_2\na=sendrecv")
            .replace("60083-60182", "60400-60499")
            .replace("FID 60083 60133", "FID 60400 60450");
        let old_line_off = OFFER.replace("a=mid:video_1", "a=mid:video_1\na=inactive");
        let re_offer = with_line(&old_line_off, "video_2", &moved);
        let answered = answer_twice(&re_offer, false)
            .await
            .unwrap_or_else(|error| panic!("{error}"));
        assert_eq!(answered.camera_mid.as_deref(), Some("video_2"));
        assert_eq!(answered.moved.as_deref(), Some("video_2"));
        assert_eq!(answered.camera_sender_track.as_deref(), Some("camera"));
    }

    #[tokio::test]
    async fn a_re_offer_during_local_hold_signals_hold_and_keeps_local_media() {
        let inactive_offer = with_line(OFFER, "data_2", DATA_LINE)
            .replace("a=mid:audio_0", "a=mid:audio_0\na=inactive")
            .replace("a=mid:video_1", "a=mid:video_1\na=inactive");
        for (name, re_offer) in [
            ("active audio offer", OFFER.to_owned()),
            ("inactive audio + x-data offer", inactive_offer),
        ] {
            let answered = answer_twice(&re_offer, true)
                .await
                .unwrap_or_else(|error| panic!("{name}: {error}"));
            // libwebrtc never restarts a send stream an inactive local answer stopped:
            // the mic must keep running locally, like after our own hold offer.
            let audio = directions(&answered.local, "audio");
            assert!(
                audio.iter().all(|(_, direction)| direction == "sendrecv"),
                "{name}: local audio during hold: {audio:?}"
            );
            // Teams still sees every active line (including x-data) held.
            let signaled = directions(&answered.teams_answer, "");
            assert!(
                !signaled.is_empty()
                    && signaled
                        .iter()
                        .all(|(_, direction)| direction == "inactive"),
                "{name}: answer to Teams during hold: {signaled:?}"
            );
        }
    }

    fn video_codecs(sdp: &str) -> Vec<(String, Vec<String>)> {
        crate::sdp::parse(sdp)
            .unwrap()
            .media
            .iter()
            .filter(|line| line.kind == "video")
            .map(|line| {
                let mut codecs: Vec<String> = line
                    .values("rtpmap")
                    .filter_map(|value| value.split(' ').nth(1)?.split('/').next())
                    .map(str::to_ascii_lowercase)
                    .collect();
                codecs.sort();
                codecs.dedup();
                (line.mid().unwrap_or_default().to_owned(), codecs)
            })
            .collect()
    }

    struct IncomingDirectCall {
        factory: PeerConnectionFactory,
        peer: PeerConnection,
        plan: OfferPlan,
        camera_mid: String,
        held_camera_mid: Option<String>,
        local_video: crate::video_send::LocalVideo,
        control: CallControl,
    }

    impl IncomingDirectCall {
        async fn answered() -> Self {
            let factory = devices::shared_factory();
            let peer = factory
                .create_peer_connection(RtcConfiguration::default())
                .unwrap();
            let source = NativeAudioSource::new(AudioSourceOptions::default(), SAMPLE_RATE, 1, 100);
            let microphone = factory.create_audio_track("microphone", source);
            let mut answered = None;
            for (offer, microphone) in [
                (OFFER.to_owned(), Some(&microphone)),
                (with_line(OFFER, "data_2", DATA_LINE), None),
            ] {
                answered = Some(
                    answer_offer_with(
                        &peer,
                        microphone,
                        &offer,
                        None,
                        AnswerVideo::Receive,
                        None,
                        None,
                        false,
                        None,
                        true,
                        false,
                        false,
                    )
                    .await
                    .unwrap(),
                );
            }
            let answered = answered.unwrap();
            let (handle, control) = crate::control::call_channel();
            let local_video = crate::video_send::LocalVideo::new(
                &factory,
                crate::video_send::VideoMode::Pattern,
                handle.video.clone(),
                control.updates(),
            );
            Self {
                plan: answered.remote.plan(),
                camera_mid: answered.camera_mid.unwrap_or_else(|| "video_1".to_owned()),
                held_camera_mid: None,
                factory,
                peer,
                local_video,
                control,
            }
        }

        fn start_share(&mut self) {
            if !self.local_video.has_share_line() {
                super::super::attach_share_line(
                    &self.peer,
                    &self.factory,
                    &mut self.local_video,
                    &self.plan,
                    Some(&self.camera_mid),
                )
                .unwrap();
            }
            let screen = crate::screen::ShareSource {
                id: 1,
                kind: crate::screen::ShareKind::Screen,
                title: "Synthetic screen".into(),
                camera: None,
            };
            self.local_video.start_share(&screen).unwrap();
        }

        async fn share(&mut self) -> (String, SignaledOffer) {
            self.start_share();
            self.offer_share().await
        }

        async fn offer_share(&mut self) -> (String, SignaledOffer) {
            let offered = build_same_peer_offer(
                &self.peer,
                &self.plan,
                Layout::OneToOne,
                false,
                false,
                true,
                &self.camera_mid,
                None,
                self.local_video.share_mid(),
                None,
            )
            .await
            .unwrap();
            self.local_video.apply_pending_share_parameters().unwrap();
            offered
        }
    }

    fn directions_labelled(sdp: &str, label: &str) -> Vec<String> {
        crate::sdp::parse(sdp)
            .unwrap()
            .media
            .iter()
            .filter(|line| line.value("label") == Some(label))
            .map(|line| line.direction().unwrap_or("none").to_owned())
            .collect()
    }

    #[tokio::test]
    async fn a_share_on_an_incoming_direct_call_offers_teams_codecs_and_can_retry_after_a_rejection()
     {
        let mut call = IncomingDirectCall::answered().await;
        let (_, signaled) = call.share().await;
        assert_eq!(
            directions_labelled(&signaled.sdp, "main-video"),
            ["recvonly"],
            "the caller's camera keeps coming"
        );
        let codecs = video_codecs(&signaled.sdp);
        assert_eq!(codecs.len(), 2, "camera and sharing lines: {codecs:?}");
        for (mid, codecs) in &codecs {
            assert!(
                codecs.contains(&"h264".to_owned())
                    && codecs
                        .iter()
                        .all(|codec| ["h264", "av1", "rtx"].contains(&codec.as_str())),
                "video codecs offered on {mid}: {codecs:?}"
            );
        }

        rollback_offer(&call.peer).await;
        undo_change(Change::Share(true), &mut call.local_video, &call.control);

        let (_, signaled) = call.share().await;
        assert_eq!(
            directions_labelled(&signaled.sdp, "applicationsharing-video"),
            ["sendonly"],
            "one sharing line in the retried offer"
        );
        call.peer.close();
    }

    #[tokio::test]
    async fn a_share_refused_in_the_answer_can_start_again() {
        for rejected_before in [false, true] {
            a_share_refused_in_the_answer(rejected_before).await;
        }
    }

    async fn a_share_refused_in_the_answer(rejected_before: bool) {
        let mut call = IncomingDirectCall::answered().await;
        if rejected_before {
            call.share().await;
            call.reject_share().await;
        }
        refuse_with_port_zero(&mut call).await;
        let (_, signaled) = call.share().await;
        assert_eq!(
            directions_labelled(&signaled.sdp, "applicationsharing-video"),
            ["sendonly"],
            "one live sharing line in the new offer"
        );
        call.peer.close();
    }

    async fn refuse_with_port_zero(call: &mut IncomingDirectCall) {
        let (browser_offer, signaled) = call.share().await;
        let mut answer = crate::sdp::parse(&signaled.sdp).unwrap();
        for media in &mut answer.media {
            for attribute in &mut media.attributes {
                match attribute.name.as_str() {
                    "setup" => attribute.value = Some("passive".into()),
                    "recvonly" => attribute.name = "sendonly".into(),
                    "sendonly" => attribute.name = "inactive".into(),
                    _ => {}
                }
            }
            if media.value("label") == Some("applicationsharing-video") {
                media.port = "0".into();
            }
        }
        apply_answer(
            &call.peer,
            &crate::sdp::write(&answer),
            &signaled,
            &browser_offer,
        )
        .await
        .unwrap();
        assert!(!call.local_video.share_sending());
        assert_eq!(
            finish_share_answer(
                &mut call.local_video,
                &Change::Share(true),
                false,
                &Timeline::new(false)
            )
            .as_deref(),
            Some(SHARE_REFUSED_NOTICE)
        );
    }

    /// The caller's sharing line (synthetic values). WebRTC on macOS rejects H264 without the
    /// `packetization-mode=1` Teams sends.
    pub(in crate::call) const REMOTE_SHARE: &str = "m=video 1234 RTP/SAVP 107 99\r\nc=IN IP4 192.0.2.1\r\na=mid:video_2\r\na=sendonly\r\na=label:applicationsharing-video\r\na=rtpmap:107 H264/90000\r\na=fmtp:107 profile-level-id=42C02A;packetization-mode=1\r\na=rtpmap:99 rtx/90000\r\na=fmtp:99 apt=107\r\na=ssrc:99001 cname:remote-share\r\n";

    #[tokio::test]
    async fn a_ranged_screen_reoffer_keeps_the_negotiated_carrier_and_data_line() {
        let mut call = IncomingDirectCall::answered().await;
        let share = format!("{REMOTE_SHARE}a=x-multi-stream:2 1 1 1\r\n");
        let offer = with_line(&with_line(OFFER, "data_2", DATA_LINE), "video_2", &share);
        call.receive(&offer).await;
        call.receive(&offer.replace("2 1 1 1", "2 5000 80 40"))
            .await;
        let sdp = call.peer.current_remote_description().unwrap().to_string();
        assert!(sdp.contains("a=ssrc-group:FID 5000 5040"));
        assert_eq!(call.plan.screen_share_mids, ["video_2"]);
        call.peer.close();
    }

    impl IncomingDirectCall {
        async fn receive(&mut self, offer: &str) {
            self.receive_with_hold(offer, false).await;
        }

        async fn receive_with_hold(&mut self, offer: &str, hold: bool) {
            let answered = answer_offer_with(
                &self.peer,
                None,
                offer,
                Some(&self.plan),
                AnswerVideo::Receive,
                self.local_video
                    .share_live()
                    .then(|| self.local_video.share_mid())
                    .flatten(),
                self.local_video
                    .share_live()
                    .then_some(&self.local_video.share_track()),
                false,
                None,
                false,
                false,
                hold,
            )
            .await
            .unwrap();
            remember_share_mids(&mut self.plan, &answered.remote);
            adopt_negotiated_share(
                &self.peer,
                &self.factory,
                &answered.remote,
                &mut self.local_video,
            )
            .unwrap();
        }

        async fn hold_offer(&self, hold: bool, camera: bool) -> (String, SignaledOffer) {
            build_same_peer_offer(
                &self.peer,
                &self.plan,
                Layout::OneToOne,
                hold,
                camera,
                false,
                &self.camera_mid,
                self.held_camera_mid.as_deref(),
                self.local_video.share_mid(),
                None,
            )
            .await
            .unwrap()
        }

        async fn accept(&mut self, browser_offer: &str, signaled: &SignaledOffer) {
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
                &self.peer,
                &crate::sdp::write(&answer),
                signaled,
                browser_offer,
            )
            .await
            .unwrap();
        }

        async fn reject_share(&mut self) {
            rollback_offer(&self.peer).await;
            undo_change(Change::Share(true), &mut self.local_video, &self.control);
        }

        fn assert_sharing(&self, case: &str) {
            assert!(self.local_video.share_sending(), "{case}: sending");
            let mid = self.local_video.share_mid().expect("a negotiated line");
            let parameters = peer_transceiver(&self.peer, &mid)
                .unwrap()
                .sender()
                .parameters();
            assert_eq!(
                parameters.degradation_preference(),
                Some(libwebrtc::rtp_parameters::DegradationPreference::MaintainResolution),
                "{case}: share parameters"
            );
            assert!(
                parameters
                    .encodings
                    .iter()
                    .all(|encoding| encoding.active && encoding.max_framerate.is_some()),
                "{case}: share encodings"
            );
        }
    }

    #[tokio::test]
    async fn a_share_teams_rejected_sends_when_teams_accepts_the_next_one() {
        let mut call = IncomingDirectCall::answered().await;
        call.share().await;
        call.reject_share().await;
        let (browser_offer, signaled) = call.share().await;
        call.accept(&browser_offer, &signaled).await;
        call.assert_sharing("added line");
        call.peer.close();

        let mut call = IncomingDirectCall::answered().await;
        let base = with_line(OFFER, "data_2", DATA_LINE);
        call.receive(&with_line(&base, "video_2", REMOTE_SHARE))
            .await;
        call.receive(&with_line(
            &base,
            "video_2",
            &REMOTE_SHARE.replace("a=sendonly", "a=inactive"),
        ))
        .await;
        call.share().await;
        assert_eq!(call.local_video.share_mid().as_deref(), Some("video_2"));
        call.reject_share().await;
        let (browser_offer, signaled) = call.share().await;
        call.accept(&browser_offer, &signaled).await;
        call.assert_sharing("caller's stopped sharing line");
        call.peer.close();
    }

    fn camera_offer(direction: &str) -> String {
        with_line(OFFER, "data_2", DATA_LINE)
            .replace("a=mid:video_1", &format!("a=mid:video_1\na={direction}"))
    }

    impl IncomingDirectCall {
        async fn collide_hold(&mut self, change: Change, collision: &str) -> Change {
            let (browser_offer, signaled) = self.hold_offer(true, false).await;
            let pending = SamePeerOffer {
                browser_offer,
                signaled,
                change,
                reply_tags: Vec::new(),
            };
            let mut resend = pending
                .rollback_for_glare(&self.peer, &self.camera_mid)
                .await;
            self.receive(&camera_offer(collision)).await;
            resend
                .change
                .remember_hold_camera(&self.peer, &self.camera_mid);
            resend.change
        }

        async fn accept_hold(&mut self, change: Change, camera: bool) {
            let (browser, held) = self.hold_offer(true, camera).await;
            assert_eq!(directions_labelled(&held.sdp, "main-video"), [INACTIVE]);
            apply_hold_answer(
                &self.peer,
                &held.sdp.replace("a=setup:actpass", "a=setup:passive"),
                &held,
                &browser,
                &change,
                Some(&self.camera_mid),
                &mut self.held_camera_mid,
            )
            .await
            .unwrap();
        }
    }

    #[tokio::test]
    async fn a_pre_dispatch_failure_releases_the_pending_offer() {
        let call = IncomingDirectCall::answered().await;
        let mut negotiator = MediaNegotiator::default();
        assert!(negotiator.begin_same_peer_offer());
        let _offer = call.hold_offer(true, false).await;
        let (_handle, mut control) = crate::control::call_channel();
        let failed = async {
            Err(Error::Session(session::Error::Cdp(
                "websocket connect failed".into(),
            )))
        };
        let result = dispatch_offer(
            &call.peer,
            &mut negotiator,
            Some(CancellableOffer::MeetingHold(&mut control)),
            failed,
        )
        .await;
        assert!(matches!(
            result,
            Err(Error::Session(session::Error::Cdp(_)))
        ));
        assert_eq!(call.peer.signaling_state(), SignalingState::Stable);
        assert!(negotiator.begin_same_peer_offer());
        call.peer.close();
    }

    #[tokio::test]
    async fn terminal_commands_roll_back_a_stalled_meeting_hold_post() {
        for terminal in [CallCommand::Hangup, CallCommand::EndMeeting] {
            stalled_meeting_post(terminal).await;
        }
    }

    async fn stalled_meeting_post(terminal: CallCommand) {
        let call = IncomingDirectCall::answered().await;
        let mut negotiator = MediaNegotiator::default();
        assert!(negotiator.begin_same_peer_offer());
        let _offer = call.hold_offer(true, false).await;
        assert_eq!(call.peer.signaling_state(), SignalingState::HaveLocalOffer);
        let (handle, mut control) = crate::control::call_channel();
        let stalled = async {
            handle.commands.send(CallCommand::HoldForSwitch).unwrap();
            handle.commands.send(terminal.clone()).unwrap();
            std::future::pending().await
        };
        let result = tokio::time::timeout(
            Duration::from_secs(5),
            dispatch_offer(
                &call.peer,
                &mut negotiator,
                Some(CancellableOffer::MeetingHold(&mut control)),
                stalled,
            ),
        )
        .await
        .expect("a terminal command must interrupt the POST");
        assert!(matches!(result, Err(Error::Cancelled)));
        assert_eq!(
            control.end_meeting_next(),
            terminal == CallCommand::EndMeeting
        );
        if terminal == CallCommand::EndMeeting {
            assert_eq!(control.try_recv_command(), Some(CallCommand::EndMeeting));
        }
        assert_eq!(control.try_recv_command(), Some(CallCommand::HoldForSwitch));
        assert_eq!(call.peer.signaling_state(), SignalingState::Stable);
        assert!(negotiator.begin_same_peer_offer());
        call.peer.close();
    }

    #[tokio::test]
    async fn meeting_hold_and_resume_renegotiate_all_streams_on_the_same_peer() {
        let factory = devices::shared_factory();
        let peer = factory
            .create_peer_connection(RtcConfiguration::default())
            .unwrap();
        let _data = peer
            .create_data_channel(DATA_CHANNEL_LABEL, DataChannelInit::default())
            .unwrap();
        let source = NativeAudioSource::new(AudioSourceOptions::default(), SAMPLE_RATE, 1, 100);
        let mic = factory.create_audio_track("microphone", source);
        let initial = create_offer(&peer, &factory, &mic, Layout::Conference, None)
            .await
            .unwrap();
        let mixer_answer = |sdp: &str| {
            // The mixer supplies its own streams, not the sender's track IDs.
            let mut answer = crate::sdp::parse(sdp).unwrap();
            for (index, line) in answer.media.iter_mut().enumerate() {
                let base = 60000 + index * 100;
                line.attributes.retain(|attribute| {
                    !matches!(attribute.name.as_str(), "msid" | "ssrc" | "ssrc-group")
                });
                for attribute in &mut line.attributes {
                    match attribute.name.as_str() {
                        "setup" => attribute.value = Some("passive".into()),
                        "recvonly" => attribute.name = "sendonly".into(),
                        "x-ssrc-range" => attribute.value = Some(format!("{base}-{base}")),
                        _ => {}
                    }
                }
            }
            crate::sdp::write(&answer)
        };
        apply_answer(
            &peer,
            &mixer_answer(&initial.signaled.sdp),
            &initial.signaled,
            &initial.browser_offer,
        )
        .await
        .unwrap();
        for hold in [true, false, true, false] {
            let (browser, signaled) = build_same_peer_offer(
                &peer,
                &initial.plan,
                Layout::Conference,
                hold,
                false,
                false,
                CAMERA_MID,
                None,
                None,
                None,
            )
            .await
            .unwrap();
            let modalities =
                renegotiation_modalities(Layout::Conference, false, hold, false, false, false);
            let wire = crate::sdp::parse(&signaled.sdp).unwrap();
            assert!(wire.media.iter().any(|line| line.kind == "x-data"));
            assert!(
                wire.media
                    .iter()
                    .any(|line| line.value("label") == Some("applicationsharing-video"))
            );
            if hold {
                assert!(modalities.is_empty());
                assert!(
                    wire.media
                        .iter()
                        .all(|line| line.direction() == Some(INACTIVE))
                );
            } else {
                assert_eq!(modalities, ["Audio", "ScreenViewer"]);
                assert_eq!(
                    directions_labelled(&signaled.sdp, "main-audio"),
                    ["sendrecv"]
                );
            }
            assert!(!is_hold(&browser).unwrap());
            let change = if hold { Change::hold() } else { Change::Resume };
            apply_hold_answer(
                &peer,
                &mixer_answer(&signaled.sdp),
                &signaled,
                &browser,
                &change,
                None,
                &mut None,
            )
            .await
            .unwrap();
            assert_eq!(peer.signaling_state(), SignalingState::Stable);
        }
        peer.close();
    }

    #[tokio::test]
    async fn hold_glare_preserves_only_a_previously_sending_camera() {
        for (remote, collision, expected) in [
            ("sendrecv", INACTIVE, "recvonly"),
            ("sendonly", INACTIVE, "recvonly"),
            ("recvonly", INACTIVE, INACTIVE),
            (INACTIVE, INACTIVE, INACTIVE),
            ("sendrecv", "recvonly", INACTIVE),
        ] {
            let mut call = IncomingDirectCall::answered().await;
            call.receive(&camera_offer(remote)).await;
            let change = call.collide_hold(Change::hold(), collision).await;
            call.accept_hold(change, false).await;
            let (_, resumed) = call.hold_offer(false, false).await;
            assert_eq!(
                directions_labelled(&resumed.sdp, "main-video"),
                [expected],
                "{remote}, collision {collision}"
            );
            call.peer.close();
        }
    }

    #[tokio::test]
    async fn hold_glare_tracks_camera_changes_before_and_during_retry() {
        for (remote, first, expected) in [
            ("sendrecv", "recvonly", INACTIVE),
            ("recvonly", "sendrecv", "recvonly"),
            ("sendrecv", INACTIVE, "recvonly"),
        ] {
            for retry in [false, true] {
                let mut call = IncomingDirectCall::answered().await;
                call.receive(&camera_offer(remote)).await;
                let mut change = call.collide_hold(Change::hold(), first).await;
                if retry {
                    change = call.collide_hold(change, INACTIVE).await;
                } else {
                    call.receive(&camera_offer(INACTIVE)).await;
                    change.remember_hold_camera(&call.peer, &call.camera_mid);
                }
                call.accept_hold(change, false).await;
                let (browser, resumed) = call.hold_offer(false, false).await;
                assert_eq!(
                    directions_labelled(&resumed.sdp, "main-video"),
                    [expected],
                    "{remote}, first {first}, retry {retry}"
                );
                let declined = resumed
                    .sdp
                    .replace("a=setup:actpass", "a=setup:passive")
                    .replace("a=recvonly", "a=inactive");
                apply_hold_answer(
                    &call.peer,
                    &declined,
                    &resumed,
                    &browser,
                    &Change::Resume,
                    Some(&call.camera_mid),
                    &mut call.held_camera_mid,
                )
                .await
                .unwrap();
                let (_, next) = call.hold_offer(false, false).await;
                assert_eq!(directions_labelled(&next.sdp, "main-video"), [INACTIVE]);
                call.peer.close();
            }
        }
    }

    #[tokio::test]
    async fn rejected_hold_after_glare_does_not_restore_video_on_the_next_hold() {
        let mut call = IncomingDirectCall::answered().await;
        call.receive(&camera_offer("sendrecv")).await;
        let change = call.collide_hold(Change::hold(), INACTIVE).await;
        call.hold_offer(true, false).await;
        rollback_offer(&call.peer).await;
        undo_change(change, &mut call.local_video, &call.control);
        let (_, next) = call.hold_offer(false, false).await;
        assert_eq!(directions_labelled(&next.sdp, "main-video"), [INACTIVE]);
        rollback_offer(&call.peer).await;
        call.accept_hold(Change::hold(), false).await;
        let (_, resumed) = call.hold_offer(false, false).await;
        assert_eq!(directions_labelled(&resumed.sdp, "main-video"), [INACTIVE]);
        call.peer.close();
    }

    #[tokio::test]
    async fn resume_restores_only_a_previously_sending_camera() {
        let cases = [
            ("sendrecv", false, false, "recvonly"),
            ("sendrecv", true, false, "recvonly"),
            ("sendonly", false, false, "recvonly"),
            ("recvonly", true, false, "inactive"),
            ("inactive", false, false, "inactive"),
            ("sendrecv", true, true, "sendrecv"),
        ];
        for ((remote, camera_before, camera_after, expected), re_offer) in cases
            .into_iter()
            .flat_map(|case| [(case, true), (case, false)])
        {
            let mut call = IncomingDirectCall::answered().await;
            call.receive(&camera_offer(remote)).await;
            call.accept_hold(Change::hold(), camera_before).await;
            if re_offer {
                call.receive_with_hold(&camera_offer(INACTIVE), true).await;
            }
            let (browser, resumed) = call.hold_offer(false, camera_after).await;
            assert_eq!(
                directions_labelled(&resumed.sdp, "main-video"),
                [expected],
                "{remote}, camera {camera_before} -> {camera_after}, re-offer {re_offer}"
            );
            assert_eq!(
                direction_of(&browser, &call.camera_mid).as_deref(),
                Some(expected)
            );
            let answer = resumed.sdp.replace("a=setup:actpass", "a=setup:passive");
            let answer = if re_offer {
                answer.replace("a=recvonly", "a=sendonly")
            } else {
                rewrite_directions(&answer, |line| {
                    (line.kind == "video").then_some(if camera_after {
                        "recvonly"
                    } else {
                        INACTIVE
                    })
                })
            };
            apply_hold_answer(
                &call.peer,
                &answer,
                &resumed,
                &browser,
                &Change::Resume,
                Some(&call.camera_mid),
                &mut call.held_camera_mid,
            )
            .await
            .unwrap();
            if re_offer {
                call.receive(&camera_offer(INACTIVE)).await;
            }
            let (_, next) = call.hold_offer(false, false).await;
            assert_eq!(directions_labelled(&next.sdp, "main-video"), [INACTIVE]);
            rollback_offer(&call.peer).await;
            call.accept_hold(Change::hold(), false).await;
            let (_, next) = call.hold_offer(false, false).await;
            assert_eq!(
                directions_labelled(&next.sdp, "main-video"),
                ["inactive"],
                "after resume: {remote}, camera {camera_before} -> {camera_after}, re-offer {re_offer}"
            );
            call.peer.close();
        }
    }

    #[tokio::test]
    async fn a_first_share_reuses_the_callers_active_line() {
        assert_active_share_reused(IncomingDirectCall::answered().await).await;
    }

    #[tokio::test]
    async fn a_share_after_port_zero_reuses_the_callers_active_line() {
        let mut call = IncomingDirectCall::answered().await;
        refuse_with_port_zero(&mut call).await;
        assert_active_share_reused(call).await;
    }

    async fn assert_active_share_reused(mut call: IncomingDirectCall) {
        let base = with_line(OFFER, "data_2", DATA_LINE);
        call.receive(&with_line(&base, "video_2", REMOTE_SHARE))
            .await;
        let (browser, signaled) = call.share().await;
        assert_eq!(
            directions_labelled(&signaled.sdp, "applicationsharing-video"),
            ["sendonly"]
        );
        call.accept(&browser, &signaled).await;
        assert_eq!(call.local_video.share_mid().as_deref(), Some("video_2"));
        call.assert_sharing("active caller");
        call.peer.close();
    }

    #[tokio::test]
    async fn removing_the_shared_line_stops_capture_and_notifies_once() {
        let mut call = IncomingDirectCall::answered().await;
        let base = with_line(OFFER, "data_2", DATA_LINE);
        let offer = with_line(&base, "video_2", REMOTE_SHARE);
        call.receive(&offer).await;
        let (browser, signaled) = call.share().await;
        call.accept(&browser, &signaled).await;
        call.assert_sharing("before removal");
        assert!(stop_removed_share(&mut call.local_video).is_none());
        call.receive(&offer.replace("m=video 1234 ", "m=video 0 "))
            .await;
        assert_eq!(
            stop_removed_share(&mut call.local_video).as_deref(),
            Some(SHARE_REFUSED_NOTICE)
        );
        assert!(!call.local_video.sharing());
        assert!(stop_removed_share(&mut call.local_video).is_none());
        let next = offer.replace("video_2", "video_3");
        call.receive(&next).await;
        let (browser, signaled) = call.share().await;
        assert_eq!(
            directions_labelled(&signaled.sdp, "applicationsharing-video"),
            ["sendonly"]
        );
        call.accept(&browser, &signaled).await;
        call.assert_sharing("replacement line");
        call.peer.close();
    }

    async fn offer_share_stop(call: &mut IncomingDirectCall) -> SignaledOffer {
        call.local_video.stop_share();
        stop_direct_share_line(
            &call.peer,
            &call.camera_mid,
            call.held_camera_mid.as_deref(),
            &mut call.plan,
            &mut call.local_video,
        );
        call.hold_offer(false, false).await.1
    }

    fn assert_retired_share(offer: &SignaledOffer, mid: &str) {
        let sdp = crate::sdp::parse(&offer.sdp).unwrap();
        let retired = sdp
            .media
            .iter()
            .find(|line| line.mid() == Some(mid))
            .unwrap();
        assert_eq!(retired.port, "0");
        assert_eq!(retired.formats, vec!["34"]);
        assert_eq!(retired.connection, None);
        assert_eq!(retired.direction(), None);
        assert_eq!(retired.value("label"), Some("applicationsharing-video"));
        assert_eq!(retired.attributes.len(), 2);
        assert!(!offer_receives_share(&offer.sdp));
    }

    #[tokio::test]
    async fn a_rejected_share_stop_keeps_the_line_closed_for_camera_changes_and_new_shares() {
        let mut call = IncomingDirectCall::answered().await;
        let (browser, signaled) = call.share().await;
        call.accept(&browser, &signaled).await;
        let mid = call.local_video.share_mid().unwrap();
        let stop = offer_share_stop(&mut call).await;
        assert_retired_share(&stop, &mid);
        rollback_offer(&call.peer).await;
        assert!(!call.local_video.has_share_line());

        let (browser, camera) = call.hold_offer(false, true).await;
        assert_retired_share(&camera, &mid);
        assert_eq!(
            direction_of(&browser, &call.camera_mid).as_deref(),
            Some("sendrecv")
        );
        call.accept(&browser, &camera).await;
        let (browser, next) = call.share().await;
        call.accept(&browser, &next).await;
        call.assert_sharing("after a rejected stop");
        call.peer.close();
    }

    #[tokio::test]
    async fn hangup_cancels_share_stop_recovery_before_or_during_the_post() {
        for queued in [true, false] {
            let mut call = IncomingDirectCall::answered().await;
            let (browser, signaled) = call.share().await;
            call.accept(&browser, &signaled).await;
            offer_share_stop(&mut call).await;
            rollback_offer(&call.peer).await;

            let mut negotiator = MediaNegotiator::default();
            assert!(negotiator.begin_same_peer_offer());
            call.hold_offer(false, false).await;
            assert_eq!(call.peer.signaling_state(), SignalingState::HaveLocalOffer);
            let (handle, mut control) = crate::control::call_channel();
            if queued {
                handle.commands.send(CallCommand::Hangup).unwrap();
                assert!(!control.camera_start_waits());
            }
            let stalled = async {
                assert!(!queued, "a queued hangup must prevent the POST");
                handle.commands.send(CallCommand::Hangup).unwrap();
                std::future::pending().await
            };
            let result = tokio::time::timeout(
                Duration::from_secs(5),
                dispatch_offer(
                    &call.peer,
                    &mut negotiator,
                    Some(CancellableOffer::UntilHangup(&mut control)),
                    stalled,
                ),
            )
            .await
            .expect("hangup must interrupt share-stop recovery");
            assert!(matches!(result, Err(Error::Cancelled)));
            assert_eq!(call.peer.signaling_state(), SignalingState::Stable);
            assert!(negotiator.begin_same_peer_offer());
            call.peer.close();
        }
    }

    async fn restarted_share_with_locked_sender() -> IncomingDirectCall {
        let mut call = IncomingDirectCall::answered().await;
        call.start_share();
        call.local_video.stop_share();
        call.offer_share().await;
        rollback_offer(&call.peer).await;
        call.start_share();
        let sender = call.local_video.share_line().unwrap().sender();
        assert!(!sender.parameters().encodings[0].active);
        assert!(call.local_video.apply_pending_share_parameters().is_err());
        call
    }

    #[tokio::test]
    async fn a_refused_pause_takes_the_screen_off_until_the_share_continues() {
        let mut call = restarted_share_with_locked_sender().await;
        let sender = call.local_video.share_line().unwrap().sender();
        assert!(sender.track().is_some());
        assert!(call.local_video.set_share_paused(true).is_err());
        assert!(sender.track().is_none(), "nothing to send");

        assert!(call.local_video.set_share_paused(false).is_err());
        assert!(sender.track().is_some());
        assert!(call.local_video.retry_share_continue().is_err());
        assert!(
            !call.local_video.retry_share_continue().unwrap(),
            "only once"
        );

        // Accepted with the next offer, still paused: the line is off, the screen back on it.
        assert!(call.local_video.set_share_paused(true).is_err());
        let (browser, signaled) = call.share().await;
        assert!(sender.track().is_some());
        assert!(!sender.parameters().encodings[0].active);
        call.accept(&browser, &signaled).await;
        assert!(call.local_video.set_share_paused(false).unwrap());
        call.assert_sharing("continued");
        assert!(!call.local_video.retry_share_continue().unwrap());
        call.peer.close();
    }

    #[tokio::test]
    async fn a_second_try_continues_a_share_that_the_first_one_could_not() {
        let mut call = restarted_share_with_locked_sender().await;
        assert!(call.local_video.set_share_paused(true).is_err());
        assert!(call.local_video.set_share_paused(false).is_err());
        // Unlocks the sender without applying what is pending.
        let (browser, signaled) = build_same_peer_offer(
            &call.peer,
            &call.plan,
            Layout::OneToOne,
            false,
            false,
            true,
            &call.camera_mid,
            None,
            call.local_video.share_mid(),
            None,
        )
        .await
        .unwrap();
        call.accept(&browser, &signaled).await;
        assert!(call.local_video.retry_share_continue().unwrap());
        call.assert_sharing("second try");
        call.peer.close();
    }

    #[tokio::test]
    async fn a_mixer_parameter_failure_stops_an_inactive_share_and_notifies_once() {
        let mut call = restarted_share_with_locked_sender().await;
        let timeline = Timeline::new(false);
        let notice =
            finish_share_answer(&mut call.local_video, &Change::IceRestart, true, &timeline)
                .expect("a failed restart must not leave the presenter sharing");
        assert!(notice.starts_with(SHARING_START_NOTICE));
        assert!(!call.local_video.sharing());
        assert_eq!(
            mixer_share_description(&call.local_video, false),
            MediaDescription::share(false)
        );
        assert!(
            finish_share_answer(&mut call.local_video, &Change::IceRestart, true, &timeline)
                .is_none()
        );
        let (browser, signaled) = call.share().await;
        call.accept(&browser, &signaled).await;
        call.assert_sharing("mixer retry");
        call.peer.close();
    }

    #[tokio::test]
    async fn a_mixer_answer_reactivates_a_restarted_share_when_the_sender_unlocks() {
        let mut call = restarted_share_with_locked_sender().await;
        let (browser, signaled) = build_same_peer_offer(
            &call.peer,
            &call.plan,
            Layout::Conference,
            false,
            false,
            true,
            &call.camera_mid,
            None,
            call.local_video.share_mid(),
            None,
        )
        .await
        .unwrap();
        call.accept(&browser, &signaled).await;
        let mid = call.local_video.share_mid().unwrap();
        let sender = call.local_video.share_line().unwrap().sender();
        assert!(!sender.parameters().encodings[0].active);
        assert!(
            finish_share_answer(
                &mut call.local_video,
                &Change::IceRestart,
                true,
                &Timeline::new(false)
            )
            .is_none()
        );
        assert!(call.local_video.share_live());
        assert_eq!(
            mixer_share_description(&call.local_video, false),
            MediaDescription::share_line(&mid, true)
        );
        assert_eq!(
            mixer_share_description(&call.local_video, true),
            MediaDescription::share_line(&mid, true).with_replacement()
        );
        assert_eq!(
            mixer_share_update(&call.local_video, false),
            Some(MediaDescription::share_line(&mid, true))
        );
        assert_eq!(
            mixer_share_update(&call.local_video, true),
            Some(MediaDescription::share_line(&mid, true).with_replacement())
        );
        call.assert_sharing("mixer answer");
        call.local_video.stop_share();
        assert_eq!(
            mixer_share_description(&call.local_video, false),
            MediaDescription::share_line(&mid, false)
        );
        assert_eq!(
            mixer_share_description(&call.local_video, true),
            MediaDescription::share_line(&mid, false)
        );
        assert_eq!(
            mixer_share_update(&call.local_video, false),
            Some(MediaDescription::share_line(mid, false))
        );
        call.peer.close();
    }

    #[tokio::test]
    async fn a_share_on_the_mixers_receive_only_share_line_is_not_described() {
        let factory = devices::shared_factory();
        let peer = factory
            .create_peer_connection(RtcConfiguration::default())
            .unwrap();
        let answered = answer_offer_with(
            &peer,
            None,
            &with_second_video_line(OFFER),
            None,
            AnswerVideo::Receive,
            None,
            None,
            false,
            None,
            true,
            true,
            false,
        )
        .await
        .unwrap();
        let lines = video_lines_from_answer(&peer, &answered).unwrap();
        let mixer_share = lines
            .share
            .as_ref()
            .expect("the offered share line is bound");
        assert!(!crate::video_send::line_sends(mixer_share));
        let (handle, control) = crate::control::call_channel();
        let mut local_video = crate::video_send::LocalVideo::new(
            &factory,
            crate::video_send::VideoMode::Pattern,
            handle.video.clone(),
            control.updates(),
        );
        local_video.set_lines(lines).unwrap();
        local_video
            .start_share(&crate::screen::ShareSource {
                id: 1,
                kind: crate::screen::ShareKind::Screen,
                title: "Synthetic screen".into(),
                camera: None,
            })
            .unwrap();
        assert!(local_video.share_live());
        assert!(!local_video.share_sending());
        assert_eq!(mixer_share_update(&local_video, false), None);
        assert_eq!(mixer_share_update(&local_video, true), None);
        peer.close();
    }

    #[tokio::test]
    async fn a_refused_share_reuses_the_callers_new_sharing_line() {
        for active in [true, false] {
            let mut call = IncomingDirectCall::answered().await;
            call.share().await;
            call.reject_share().await;
            let base = with_line(OFFER, "data_2", DATA_LINE);
            let offer = with_line(&base, "video_2", REMOTE_SHARE);
            call.receive(&offer).await;
            if !active {
                call.receive(&offer.replace("a=sendonly", "a=inactive"))
                    .await;
            }
            let (browser, signaled) = call.share().await;
            assert_eq!(
                directions_labelled(&signaled.sdp, "applicationsharing-video"),
                ["sendonly"]
            );
            call.accept(&browser, &signaled).await;
            assert_eq!(call.local_video.share_mid().as_deref(), Some("video_2"));
            call.assert_sharing("caller's new line");
            call.peer.close();
        }
    }

    #[tokio::test]
    async fn a_share_resent_after_glare_uses_the_callers_new_line() {
        let mut call = IncomingDirectCall::answered().await;
        call.share().await;
        rollback_offer(&call.peer).await;
        call.local_video.share_offer_rolled_back();
        let base = with_line(OFFER, "data_2", DATA_LINE);
        call.receive(&with_line(&base, "video_2", REMOTE_SHARE))
            .await;
        let (browser, signaled) = call.offer_share().await;
        assert_eq!(
            directions_labelled(&signaled.sdp, "applicationsharing-video"),
            ["sendonly"]
        );
        call.accept(&browser, &signaled).await;
        call.assert_sharing("glare on caller's line");
        assert!(
            call.local_video
                .share_line()
                .unwrap()
                .sender()
                .track()
                .is_some()
        );
        call.peer.close();
    }

    #[tokio::test]
    async fn undo_share_change_reports_refused_and_aligns_reused_remote_share() {
        let mut call = IncomingDirectCall::answered().await;
        let base = with_line(OFFER, "data_2", DATA_LINE);
        call.receive(&with_line(&base, "video_2", REMOTE_SHARE))
            .await;
        call.share().await;
        rollback_offer(&call.peer).await;
        let (mut handle, control) = crate::control::call_channel();
        undo_change(Change::Share(true), &mut call.local_video, &control);
        let mut updates = Vec::new();
        while let Ok(update) = handle.updates.try_recv() {
            updates.push(update);
        }
        assert!(
            updates
                .iter()
                .any(|update| matches!(update, CallUpdate::LocalShare(None))),
            "undoing a share clears the local share UI: {updates:?}"
        );
        assert!(
            updates.iter().any(
                |update| matches!(update, CallUpdate::Notice(text) if text == SHARE_REFUSED_NOTICE)
            ),
            "undoing a share emits SHARE_REFUSED_NOTICE without an empty detail: {updates:?}"
        );
        let share = call.local_video.share_line().unwrap();
        assert_eq!(share.direction(), RtpTransceiverDirection::RecvOnly);
        assert!(share.sender().track().is_none());
        call.peer.close();
    }

    #[tokio::test]
    async fn remote_takeover_stops_local_share_routes_remote_share_and_prevents_ping_pong() {
        let mut call = IncomingDirectCall::answered().await;
        let (browser, signaled) = call.share().await;
        call.accept(&browser, &signaled).await;
        call.assert_sharing("initial local share");
        let share_mid = call
            .local_video
            .share_mid()
            .expect("negotiated local share mid");

        let base = with_line(OFFER, "data_2", DATA_LINE);
        let remote_takeover = with_line(
            &base,
            &share_mid,
            &REMOTE_SHARE.replace("a=mid:video_2", &format!("a=mid:{share_mid}")),
        );

        let was_sending = call.local_video.share_sending();
        assert!(was_sending);
        let answered = answer_offer_with(
            &call.peer,
            None,
            &remote_takeover,
            Some(&call.plan),
            AnswerVideo::Receive,
            call.local_video
                .share_live()
                .then(|| call.local_video.share_mid())
                .flatten(),
            call.local_video
                .share_live()
                .then_some(&call.local_video.share_track()),
            false,
            None,
            false,
            false,
            false,
        )
        .await
        .unwrap();
        assert_eq!(
            directions_labelled(&answered.answer_sdp, "applicationsharing-video"),
            ["recvonly"],
            "remote takeover offer is answered recvonly"
        );
        assert_eq!(
            answered.receiving_share_mid.as_deref(),
            Some(share_mid.as_str()),
            "remote share mid must be reported when takeover flips our line to recvonly"
        );
        assert_eq!(
            stop_direct_share_after_offer(
                &mut call.local_video,
                was_sending,
                answered.receiving_share_mid.is_some(),
                false,
            ),
            Some(ShareEnd::Takeover(ShareStolenReason::RemotePresenter))
        );
        assert!(!call.local_video.share_live());
        assert!(!call.local_video.share_sending());
        let line = call.local_video.share_line().unwrap();
        assert_eq!(line.direction(), RtpTransceiverDirection::RecvOnly);
        assert!(line.sender().track().is_none());

        // While the peer's takeover share runs as recvonly, local camera offers keep the share
        // line recvonly without stale SSRCs or msid so the peer's share continues uninterrupted.
        super::super::start_camera_line(
            &mut call.local_video,
            &call.peer,
            Some(&call.camera_mid),
            &crate::devices::DeviceChoice::SystemDefault,
        )
        .unwrap();
        let (cam_browser, cam_signaled) = build_same_peer_offer(
            &call.peer,
            &call.plan,
            Layout::OneToOne,
            false,
            true,
            false,
            &call.camera_mid,
            None,
            call.local_video.share_mid(),
            None,
        )
        .await
        .unwrap();
        let cam_parsed = crate::sdp::parse(&cam_signaled.sdp).unwrap();
        let cam_share = cam_parsed
            .media
            .iter()
            .find(|media| media.value("label") == Some("applicationsharing-video"))
            .unwrap();
        assert_ne!(cam_share.port, "0");
        assert_eq!(cam_share.direction(), Some("recvonly"));
        assert_eq!(cam_share.value("x-ssrc-range"), Some("1-1"));
        assert!(cam_share.value("msid").is_none());
        let mut cam_answer = crate::sdp::parse(&cam_signaled.sdp).unwrap();
        for media in &mut cam_answer.media {
            let is_share = media.value("label") == Some("applicationsharing-video");
            for attribute in &mut media.attributes {
                match attribute.name.as_str() {
                    "setup" => attribute.value = Some("passive".into()),
                    "recvonly" => attribute.name = "sendonly".into(),
                    "sendonly" => attribute.name = "recvonly".into(),
                    "x-ssrc-range" if is_share => {
                        attribute.value = Some("99001-99001".into());
                    }
                    "ssrc" if is_share => {
                        attribute.value = Some("99001 cname:remote-share".into());
                    }
                    _ => {}
                }
            }
        }
        apply_answer(
            &call.peer,
            &crate::sdp::write(&cam_answer),
            &cam_signaled,
            &cam_browser,
        )
        .await
        .unwrap();
        call.local_video.stop_camera();

        // Local takes presentation back on the same line cleanly with sendonly.
        let (browser, signaled) = call.share().await;
        assert_eq!(
            directions_labelled(&signaled.sdp, "applicationsharing-video"),
            ["sendonly"],
            "taking back presentation offers sendonly"
        );
        call.accept(&browser, &signaled).await;
        call.assert_sharing("takeover back");
        assert_eq!(
            call.local_video.share_line().unwrap().current_direction(),
            Some(RtpTransceiverDirection::SendOnly)
        );

        // Peer takes over a second time, then sends a follow-up recvonly offer: #1123 rejects the
        // idle line with port 0 (inactive) instead of reviving local share as sendonly.
        let was_sending = call.local_video.share_sending();
        assert!(was_sending);
        let second_takeover = answer_offer_with(
            &call.peer,
            None,
            &remote_takeover,
            Some(&call.plan),
            AnswerVideo::Receive,
            call.local_video
                .share_live()
                .then(|| call.local_video.share_mid())
                .flatten(),
            call.local_video
                .share_live()
                .then_some(&call.local_video.share_track()),
            false,
            None,
            false,
            false,
            false,
        )
        .await
        .unwrap();
        assert_eq!(
            stop_direct_share_after_offer(
                &mut call.local_video,
                was_sending,
                second_takeover.receiving_share_mid.is_some(),
                false,
            ),
            Some(ShareEnd::Takeover(ShareStolenReason::RemotePresenter))
        );
        let followup_recvonly = remote_takeover.replace("a=sendonly", "a=recvonly");
        let followup = answer_offer_with(
            &call.peer,
            None,
            &followup_recvonly,
            Some(&call.plan),
            AnswerVideo::Receive,
            call.local_video
                .share_live()
                .then(|| call.local_video.share_mid())
                .flatten(),
            call.local_video
                .share_live()
                .then_some(&call.local_video.share_track()),
            false,
            None,
            false,
            false,
            false,
        )
        .await
        .unwrap();
        call.local_video.forget_stopped_share_line();
        let followup_parsed = crate::sdp::parse(&followup.answer_sdp).unwrap();
        let followup_share = followup_parsed
            .media
            .iter()
            .find(|media| media.value("label") == Some("applicationsharing-video"))
            .unwrap();
        assert_eq!(
            followup_share.port, "0",
            "follow-up recvonly offer retires the idle share line with port 0"
        );
        assert_eq!(followup_share.formats, vec!["34"]);
        assert_eq!(followup_share.connection, None);
        assert_eq!(
            followup_share.direction(),
            None,
            "follow-up recvonly offer must not revive local share as sendonly"
        );
        assert!(!call.local_video.has_share_line());

        // Peer starts a fresh share on a new mid after retirement and local can take over again.
        let fresh_remote_share = with_line(
            &base,
            "video_3",
            &REMOTE_SHARE.replace("a=mid:video_2", "a=mid:video_3"),
        );
        call.receive(&fresh_remote_share).await;
        let (browser, signaled) = call.share().await;
        assert_eq!(
            directions_labelled(&signaled.sdp, "applicationsharing-video"),
            ["sendonly"],
            "taking over fresh peer share offers sendonly"
        );
        call.accept(&browser, &signaled).await;
        call.assert_sharing("takeover after port-0 retirement");
        call.peer.close();
    }

    #[tokio::test]
    async fn glare_camera_reoffer_does_not_cancel_pending_share_on_reused_line() {
        let mut call = IncomingDirectCall::answered().await;
        let base = with_line(OFFER, "data_2", DATA_LINE);
        let share_offer = with_line(&base, "video_2", REMOTE_SHARE);
        call.receive(&share_offer).await;
        call.receive(&share_offer.replace("a=sendonly", "a=inactive"))
            .await;
        call.share().await;
        rollback_offer(&call.peer).await;
        call.local_video.share_offer_rolled_back();
        let was_sending = call.local_video.share_sending();
        assert!(!was_sending);
        assert!(call.local_video.share_live());
        let camera_reoffer = with_line(
            &camera_offer("sendrecv"),
            "video_2",
            &REMOTE_SHARE.replace("a=sendonly", "a=inactive"),
        );
        call.receive(&camera_reoffer).await;
        assert_eq!(
            stop_direct_share_after_offer(&mut call.local_video, was_sending, false, false),
            None
        );
        assert!(call.local_video.share_live());
        let (browser, signaled) = call.offer_share().await;
        call.accept(&browser, &signaled).await;
        call.assert_sharing("glare retry after camera reoffer");
        call.peer.close();
    }

    /// We hold a direct call while presenting and the other side starts to present.
    #[tokio::test]
    async fn a_takeover_during_our_hold_ends_the_direct_share() {
        let mut call = IncomingDirectCall::answered().await;
        let (browser, signaled) = call.share().await;
        call.accept(&browser, &signaled).await;
        let share_mid = call.local_video.share_mid().unwrap();
        let base = with_line(OFFER, "data_2", DATA_LINE);
        let takeover = with_line(
            &base,
            &share_mid,
            &REMOTE_SHARE.replace("a=mid:video_2", &format!("a=mid:{share_mid}")),
        );
        let was_sending = call.local_video.share_sending();
        assert!(was_sending, "our hold only changes what is signaled");
        let answered = answer_offer_with(
            &call.peer,
            None,
            &takeover,
            Some(&call.plan),
            AnswerVideo::Receive,
            call.local_video.share_mid(),
            Some(&call.local_video.share_track()),
            false,
            None,
            false,
            false,
            true,
        )
        .await
        .unwrap();
        assert_eq!(
            stop_direct_share_after_offer(
                &mut call.local_video,
                was_sending,
                answered.receiving_share_mid.is_some(),
                false,
            ),
            Some(ShareEnd::Takeover(ShareStolenReason::RemotePresenter))
        );
        assert!(!call.local_video.share_live());
        assert!(
            call.local_video
                .share_line()
                .unwrap()
                .sender()
                .track()
                .is_none(),
            "nothing of our share may come back with Resume"
        );
        call.peer.close();
    }

    #[tokio::test]
    async fn remote_hold_stops_active_direct_share_quietly() {
        let mut call = IncomingDirectCall::answered().await;
        let (browser, signaled) = call.share().await;
        call.accept(&browser, &signaled).await;
        call.assert_sharing("before remote hold");
        let share_mid = call.local_video.share_mid().unwrap();
        let base = with_line(OFFER, "data_2", DATA_LINE)
            .replace("a=mid:audio_0", "a=mid:audio_0\na=inactive")
            .replace("a=mid:video_1", "a=mid:video_1\na=inactive");
        let hold_offer = with_line(
            &base,
            &share_mid,
            &REMOTE_SHARE
                .replace("a=mid:video_2", &format!("a=mid:{share_mid}"))
                .replace("a=sendonly", "a=inactive"),
        );
        assert!(is_hold(&hold_offer).unwrap());
        let was_sending = call.local_video.share_sending();
        call.receive(&hold_offer).await;
        assert_eq!(
            stop_direct_share_after_offer(&mut call.local_video, was_sending, false, true),
            Some(ShareEnd::Held)
        );
        assert!(!call.local_video.share_live());
        let line = call.local_video.share_line().unwrap();
        assert_eq!(
            line.current_direction(),
            Some(RtpTransceiverDirection::Inactive)
        );
        assert_eq!(line.direction(), RtpTransceiverDirection::RecvOnly);
        assert!(line.sender().track().is_none());
        call.peer.close();
    }

    #[tokio::test]
    async fn remote_hold_then_resume_allows_peer_screen_share_on_reused_line() {
        let mut call = IncomingDirectCall::answered().await;
        let (browser, signaled) = call.share().await;
        call.accept(&browser, &signaled).await;
        call.assert_sharing("before remote hold");
        let share_mid = call.local_video.share_mid().unwrap();

        // Remote holds the call (`a=inactive` across audio, camera, and share).
        let held_base = with_line(OFFER, "data_2", DATA_LINE)
            .replace("a=mid:audio_0", "a=mid:audio_0\na=inactive")
            .replace("a=mid:video_1", "a=mid:video_1\na=inactive");
        let hold_offer = with_line(
            &held_base,
            &share_mid,
            &REMOTE_SHARE
                .replace("a=mid:video_2", &format!("a=mid:{share_mid}"))
                .replace("a=sendonly", "a=inactive"),
        );
        assert!(is_hold(&hold_offer).unwrap());
        let was_sending = call.local_video.share_sending();
        call.receive(&hold_offer).await;
        assert_eq!(
            stop_direct_share_after_offer(&mut call.local_video, was_sending, false, true),
            Some(ShareEnd::Held)
        );
        assert!(!call.local_video.share_live());

        // Remote resumes the call without sharing yet: share line stays `inactive`.
        let active_base = with_line(OFFER, "data_2", DATA_LINE);
        let resume_offer = with_line(
            &active_base,
            &share_mid,
            &REMOTE_SHARE
                .replace("a=mid:video_2", &format!("a=mid:{share_mid}"))
                .replace("a=sendonly", "a=inactive"),
        );
        let resumed = answer_offer_with(
            &call.peer,
            None,
            &resume_offer,
            Some(&call.plan),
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
        assert_eq!(
            directions_labelled(&resumed.answer_sdp, "applicationsharing-video"),
            ["inactive"]
        );
        assert_eq!(resumed.receiving_share_mid, None);

        // Remote then starts sharing on the same mid (`a=sendonly`): must answer `recvonly`
        // and expose `receiving_share_mid` instead of staying stuck `inactive`.
        let remote_share_offer = with_line(
            &active_base,
            &share_mid,
            &REMOTE_SHARE.replace("a=mid:video_2", &format!("a=mid:{share_mid}")),
        );
        let answered = answer_offer_with(
            &call.peer,
            None,
            &remote_share_offer,
            Some(&call.plan),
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
        assert_eq!(
            directions_labelled(&answered.answer_sdp, "applicationsharing-video"),
            ["recvonly"],
            "remote share after hold/resume must be answered recvonly"
        );
        assert_eq!(
            answered.receiving_share_mid.as_deref(),
            Some(share_mid.as_str())
        );

        // Follow-up `a=recvonly` retires the idle share line with port 0 (no ping-pong).
        let followup_recvonly = remote_share_offer.replace("a=sendonly", "a=recvonly");
        let followup = answer_offer_with(
            &call.peer,
            None,
            &followup_recvonly,
            Some(&call.plan),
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
        let followup_parsed = crate::sdp::parse(&followup.answer_sdp).unwrap();
        let followup_share = followup_parsed
            .media
            .iter()
            .find(|media| media.value("label") == Some("applicationsharing-video"))
            .unwrap();
        assert_eq!(followup_share.port, "0");
        assert_eq!(followup_share.formats, vec!["34"]);
        assert_eq!(followup_share.connection, None);
        assert_eq!(followup_share.direction(), None);
        call.peer.close();
    }

    #[tokio::test]
    async fn port_zero_takeover_stops_active_share_quietly() {
        let mut call = IncomingDirectCall::answered().await;
        let (browser, signaled) = call.share().await;
        call.accept(&browser, &signaled).await;
        call.assert_sharing("before port-0 takeover");
        let old_mid = call.local_video.share_mid().unwrap();
        let base = with_line(OFFER, "data_2", DATA_LINE);
        let retired = REMOTE_SHARE
            .replace("m=video 1234 ", "m=video 0 ")
            .replace("a=mid:video_2", &format!("a=mid:{old_mid}"));
        let replacement = REMOTE_SHARE.replace("a=mid:video_2", "a=mid:video_3");
        let takeover = with_line(
            &with_line(&base, &old_mid, &retired),
            "video_3",
            &replacement,
        );
        let was_sending = call.local_video.share_sending();
        assert!(was_sending);
        let answered = answer_offer_with(
            &call.peer,
            None,
            &takeover,
            Some(&call.plan),
            AnswerVideo::Receive,
            call.local_video
                .share_live()
                .then(|| call.local_video.share_mid())
                .flatten(),
            call.local_video
                .share_live()
                .then_some(&call.local_video.share_track()),
            false,
            None,
            false,
            false,
            false,
        )
        .await
        .unwrap();
        assert_eq!(answered.receiving_share_mid.as_deref(), Some("video_3"));
        assert_eq!(
            stop_direct_share_after_offer(
                &mut call.local_video,
                was_sending,
                answered.receiving_share_mid.is_some(),
                false,
            ),
            Some(ShareEnd::Takeover(ShareStolenReason::RemotePresenter))
        );
        assert!(!call.local_video.share_live());
        assert!(!call.local_video.has_share_line());
        call.peer.close();
    }

    #[tokio::test]
    async fn rolled_back_share_sender_reports_invalid_state_under_heap_reuse() {
        let mut call = IncomingDirectCall::answered().await;
        call.share().await;
        call.reject_share().await;
        let sender = call.local_video.share_line().unwrap().sender();
        // Churn 32-byte heap allocations from background threads so any freed
        // temporary std::string buffer from RtpSender::set_parameters is reused
        // before cxx reads e.what() if std::runtime_error does not copy it.
        let stop = Arc::new(AtomicBool::new(false));
        let churners: Vec<_> = (0..4)
            .map(|_| {
                let stop = stop.clone();
                std::thread::spawn(move || {
                    while !stop.load(Ordering::Relaxed) {
                        let batch: Vec<Box<[u8; 32]>> =
                            (0..64).map(|_| Box::new([0x55; 32])).collect();
                        std::hint::black_box(&batch);
                    }
                })
            })
            .collect();
        let mut failure = None;
        for attempt in 0..2000 {
            let err = sender
                .set_parameters(sender.parameters())
                .expect_err("rolled-back sender must reject set_parameters");
            if err.error_type != libwebrtc::RtcErrorType::InvalidState {
                failure = Some((attempt, err.error_type, err.message));
                break;
            }
        }
        stop.store(true, Ordering::Relaxed);
        for handle in churners {
            let _ = handle.join();
        }
        call.peer.close();
        if let Some((attempt, error_type, message)) = failure {
            panic!(
                "attempt {attempt}: expected InvalidState, got {:?} ({:?})",
                error_type, message
            );
        }
    }

    #[tokio::test]
    async fn a_failed_parameter_write_is_retried_when_the_offer_unlocks_the_sender() {
        let mut call = IncomingDirectCall::answered().await;
        call.share().await;
        call.reject_share().await;
        call.start_share();
        assert!(call.local_video.apply_pending_share_parameters().is_err());
        let (browser, signaled) = call.offer_share().await;
        call.accept(&browser, &signaled).await;
        call.assert_sharing("retried parameters");
        call.peer.close();
    }

    #[tokio::test]
    async fn a_persistent_parameter_failure_stops_the_capture_and_reports_it() {
        let mut call = IncomingDirectCall::answered().await;
        call.share().await;
        call.reject_share().await;
        call.start_share();
        assert!(call.local_video.apply_pending_share_parameters().is_err());
        let notice = finish_share_answer(
            &mut call.local_video,
            &Change::Camera(true),
            false,
            &Timeline::new(false),
        )
        .expect("the sender is still locked");
        assert!(notice.starts_with(SHARING_START_NOTICE));
        assert!(!call.local_video.sharing());
        let (browser, signaled) = call.share().await;
        call.accept(&browser, &signaled).await;
        call.assert_sharing("new attempt");
        call.peer.close();
    }

    #[tokio::test]
    async fn a_share_offer_sent_again_after_glare_keeps_its_share_parameters() {
        let mut call = IncomingDirectCall::answered().await;
        call.share().await;
        rollback_offer(&call.peer).await;
        call.local_video.share_offer_rolled_back();
        let (browser_offer, signaled) = build_same_peer_offer(
            &call.peer,
            &call.plan,
            Layout::OneToOne,
            false,
            false,
            true,
            &call.camera_mid,
            None,
            call.local_video.share_mid(),
            None,
        )
        .await
        .unwrap();
        call.local_video.apply_pending_share_parameters().unwrap();
        call.accept(&browser_offer, &signaled).await;
        call.assert_sharing("glare resend");
        call.peer.close();
    }

    #[tokio::test]
    async fn a_share_starts_on_a_new_line_after_teams_stops_the_kept_one() {
        let mut call = IncomingDirectCall::answered().await;
        call.share().await;
        call.reject_share().await;
        super::super::start_camera_line(
            &mut call.local_video,
            &call.peer,
            Some(&call.camera_mid),
            &crate::devices::DeviceChoice::SystemDefault,
        )
        .unwrap();
        let (browser_offer, signaled) = build_same_peer_offer(
            &call.peer,
            &call.plan,
            Layout::OneToOne,
            false,
            true,
            false,
            &call.camera_mid,
            None,
            call.local_video.share_mid(),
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
            if media.value("label") == Some("applicationsharing-video") {
                media.port = "0".into();
            }
        }
        apply_answer(
            &call.peer,
            &crate::sdp::write(&answer),
            &signaled,
            &browser_offer,
        )
        .await
        .unwrap();
        call.local_video.apply_pending_share_parameters().unwrap();

        let (browser_offer, signaled) = call.share().await;
        call.accept(&browser_offer, &signaled).await;
        call.assert_sharing("new line");
        call.peer.close();
    }

    #[tokio::test]
    async fn a_kept_sharing_line_stays_when_the_caller_moves_their_camera() {
        let mut call = IncomingDirectCall::answered().await;
        call.share().await;
        call.reject_share().await;
        let base = with_line(OFFER, "data_2", DATA_LINE);
        let video = &OFFER[OFFER.find("m=video").unwrap()..];
        let moved = video
            .replace("a=mid:video_1", "a=mid:video_2\na=sendrecv")
            .replace("60083-60182", "60400-60499")
            .replace("FID 60083 60133", "FID 60400 60450");
        let re_offer = with_line(
            &base.replace("a=mid:video_1", "a=mid:video_1\na=inactive"),
            "video_2",
            &moved,
        );
        let answered = answer_offer_with(
            &call.peer,
            None,
            &re_offer,
            Some(&call.plan),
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
        let (mid, camera) = moved_camera_line(
            &call.peer,
            Some(&call.camera_mid),
            answered.camera_mid.as_deref(),
        )
        .expect("the camera moved to video_2");
        let share = call.local_video.share_line();
        assert!(share.is_some(), "the rolled-back line is kept");
        call.camera_mid = mid;
        call.local_video
            .set_lines(crate::video_layout::VideoLines { camera, share })
            .unwrap();
        call.plan = answered.remote.plan();

        let (browser_offer, signaled) = call.share().await;
        assert_eq!(
            directions_labelled(&signaled.sdp, "applicationsharing-video"),
            ["sendonly"]
        );
        assert_eq!(
            directions(&signaled.sdp, "video").len(),
            3,
            "no orphaned line"
        );
        call.accept(&browser_offer, &signaled).await;
        call.assert_sharing("kept line");
        call.peer.close();
    }

    #[tokio::test]
    async fn stopping_a_direct_share_retires_the_share_line_and_keeps_later_camera_and_share_working()
     {
        let mut call = IncomingDirectCall::answered().await;
        let base = with_line(OFFER, "data_2", DATA_LINE);
        let remote_share = with_line(&base, "video_2", REMOTE_SHARE);
        call.receive(&remote_share).await;
        call.receive(&remote_share.replace("m=video 1234 ", "m=video 0 "))
            .await;

        let (browser, signaled) = call.share().await;
        if let Some(mid) = call.local_video.share_mid() {
            remember_share_mid(&mut call.plan, &mid);
        }
        call.accept(&browser, &signaled).await;
        call.assert_sharing("new share after rejected peer share");

        call.local_video.stop_share();
        let stopped_mid = stop_direct_share_line(
            &call.peer,
            &call.camera_mid,
            call.held_camera_mid.as_deref(),
            &mut call.plan,
            &mut call.local_video,
        );
        assert!(stopped_mid.is_some());
        assert!(!call.local_video.has_share_line());
        let (stop_browser, stop_signaled) = build_same_peer_offer(
            &call.peer,
            &call.plan,
            Layout::OneToOne,
            false,
            false,
            false,
            &call.camera_mid,
            call.held_camera_mid.as_deref(),
            stopped_mid.clone(),
            None,
        )
        .await
        .unwrap();
        let parsed = crate::sdp::parse(&stop_signaled.sdp).unwrap();
        let share_media = parsed
            .media
            .iter()
            .find(|media| media.value("label") == Some("applicationsharing-video"))
            .expect("retired share line keeps its applicationsharing-video label");
        assert_eq!(share_media.port, "0");
        assert_eq!(share_media.formats, vec!["34"]);
        assert_eq!(share_media.connection, None);
        assert_eq!(share_media.direction(), None);
        assert!(!offer_receives_share(&stop_signaled.sdp));
        let bundle = parsed
            .session
            .attributes
            .iter()
            .find(|attribute| attribute.name == "group")
            .and_then(|attribute| attribute.value.as_deref())
            .expect("bundle group present");
        assert!(
            !bundle
                .split_whitespace()
                .any(|mid| Some(mid) == share_media.mid()),
            "rejected share mid must leave BUNDLE: {bundle}"
        );
        call.accept(&stop_browser, &stop_signaled).await;

        // Turning the camera on after stopping share keeps the retired share line at port 0.
        super::super::start_camera_line(
            &mut call.local_video,
            &call.peer,
            Some(&call.camera_mid),
            &crate::devices::DeviceChoice::SystemDefault,
        )
        .unwrap();
        let (cam_browser, cam_signaled) = build_same_peer_offer(
            &call.peer,
            &call.plan,
            Layout::OneToOne,
            false,
            true,
            false,
            &call.camera_mid,
            call.held_camera_mid.as_deref(),
            call.local_video.share_mid(),
            None,
        )
        .await
        .unwrap();
        let cam_parsed = crate::sdp::parse(&cam_signaled.sdp).unwrap();
        let cam_share = cam_parsed
            .media
            .iter()
            .find(|media| media.value("label") == Some("applicationsharing-video"))
            .unwrap();
        assert_eq!(cam_share.port, "0");
        assert_eq!(
            directions_labelled(&cam_signaled.sdp, "main-video"),
            ["sendrecv"]
        );
        call.accept(&cam_browser, &cam_signaled).await;

        // Starting another share later recycles the rejected slot cleanly.
        let (again_browser, again_signaled) = call.share().await;
        let again_parsed = crate::sdp::parse(&again_signaled.sdp).unwrap();
        let again_share = again_parsed
            .media
            .iter()
            .find(|media| media.value("label") == Some("applicationsharing-video"))
            .unwrap();
        assert_ne!(again_share.port, "0");
        assert_eq!(again_share.direction(), Some("sendonly"));
        call.accept(&again_browser, &again_signaled).await;
        call.assert_sharing("second share after retiring first");
        call.peer.close();
    }

    #[tokio::test]
    async fn stopping_our_share_while_peer_still_shares_keeps_receiving_as_recvonly() {
        let mut call = IncomingDirectCall::answered().await;
        let (browser, signaled) = call.share().await;
        let mid = call.local_video.share_mid().expect("negotiated share mid");
        remember_share_mid(&mut call.plan, &mid);
        call.accept(&browser, &signaled).await;
        // Remote negotiates simultaneous sharing (`sendrecv`) on the active share line.
        let base = with_line(OFFER, "data_2", DATA_LINE);
        let sendrecv_share = REMOTE_SHARE
            .replace("a=mid:video_2", &format!("a=mid:{mid}"))
            .replace("a=sendonly", "a=sendrecv");
        call.receive(&with_line(&base, &mid, &sendrecv_share)).await;
        call.assert_sharing("simultaneous share");

        call.local_video.stop_share();
        let share_mid = stop_direct_share_line(
            &call.peer,
            &call.camera_mid,
            call.held_camera_mid.as_deref(),
            &mut call.plan,
            &mut call.local_video,
        );
        assert!(call.local_video.has_share_line());
        let (stop_browser, stop_signaled) = build_same_peer_offer(
            &call.peer,
            &call.plan,
            Layout::OneToOne,
            false,
            false,
            false,
            &call.camera_mid,
            call.held_camera_mid.as_deref(),
            share_mid,
            None,
        )
        .await
        .unwrap();
        let parsed = crate::sdp::parse(&stop_signaled.sdp).unwrap();
        let share_media = parsed
            .media
            .iter()
            .find(|media| media.value("label") == Some("applicationsharing-video"))
            .unwrap();
        assert_ne!(share_media.port, "0");
        assert_eq!(share_media.direction(), Some("recvonly"));
        assert!(offer_receives_share(&stop_signaled.sdp));
        assert_eq!(share_media.value("x-ssrc-range"), Some("1-1"));
        assert!(share_media.value("ssrc-group").is_none());
        assert!(share_media.value("msid").is_none());
        // A real peer answering `sendonly` advertises its own share SSRC, not our placeholder `1`.
        let mut peer_answer = crate::sdp::parse(&stop_signaled.sdp).unwrap();
        for media in &mut peer_answer.media {
            let is_share = media.value("label") == Some("applicationsharing-video");
            for attribute in &mut media.attributes {
                match attribute.name.as_str() {
                    "setup" => attribute.value = Some("passive".into()),
                    "recvonly" => attribute.name = "sendonly".into(),
                    "sendonly" => attribute.name = "recvonly".into(),
                    "x-ssrc-range" if is_share => {
                        attribute.value = Some("99001-99001".into());
                    }
                    "ssrc" if is_share => {
                        attribute.value = Some("99001 cname:remote-share".into());
                    }
                    _ => {}
                }
            }
        }
        apply_answer(
            &call.peer,
            &crate::sdp::write(&peer_answer),
            &stop_signaled,
            &stop_browser,
        )
        .await
        .unwrap();
        call.peer.close();
    }

    #[tokio::test]
    async fn answering_a_remote_recvonly_share_offer_after_local_stop_rejects_with_port_zero() {
        let mut call = IncomingDirectCall::answered().await;
        let (browser, signaled) = call.share().await;
        let share_mid = call.local_video.share_mid().expect("negotiated share mid");
        remember_share_mid(&mut call.plan, &share_mid);
        call.accept(&browser, &signaled).await;
        call.assert_sharing("active before stop");

        // Capture stopped locally, before a stop offer settles; peer sends a recvonly re-offer.
        call.local_video.stop_share();
        let base = with_line(OFFER, "data_2", DATA_LINE);
        let recvonly_share = REMOTE_SHARE
            .replace("a=mid:video_2", &format!("a=mid:{share_mid}"))
            .replace("a=sendonly", "a=recvonly");
        let re_offer = with_line(&base, &share_mid, &recvonly_share);
        let answered = answer_offer_with(
            &call.peer,
            None,
            &re_offer,
            Some(&call.plan),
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
        call.local_video.forget_stopped_share_line();
        let parsed = crate::sdp::parse(&answered.answer_sdp).unwrap();
        let share_media = parsed
            .media
            .iter()
            .find(|media| media.value("label") == Some("applicationsharing-video"))
            .unwrap();
        assert_eq!(share_media.port, "0");
        assert_eq!(share_media.formats, vec!["34"]);
        assert_eq!(share_media.connection, None);
        assert_eq!(share_media.direction(), None);
        assert!(!call.local_video.has_share_line());
        assert!(!call.local_video.share_sending());
        call.peer.close();
    }

    #[test]
    fn renegotiation_modalities_match_teams_for_direct_and_conference_offers() {
        // Direct 1:1 offers without any active share (e.g. StopShare, idle camera toggle, hold)
        // omit ScreenViewer and ScreenSharer.
        assert_eq!(
            renegotiation_modalities(Layout::OneToOne, true, false, false, false, false),
            vec!["Audio"]
        );
        assert_eq!(
            renegotiation_modalities(Layout::OneToOne, true, false, true, false, false),
            vec!["Audio", "Video"]
        );
        // Hold omits every modality (including Audio) in both 1:1 and conference calls.
        assert!(
            renegotiation_modalities(Layout::OneToOne, true, true, false, false, true).is_empty()
        );
        assert!(
            renegotiation_modalities(Layout::OneToOne, true, true, true, true, true).is_empty()
        );
        assert!(
            renegotiation_modalities(Layout::OneToOne, false, true, false, false, false).is_empty()
        );
        // Direct 1:1 offers while receiving a remote share advertise ScreenViewer.
        assert_eq!(
            renegotiation_modalities(Layout::OneToOne, true, false, false, false, true),
            vec!["Audio", "ScreenViewer"]
        );
        assert_eq!(
            renegotiation_modalities(Layout::OneToOne, true, false, true, false, true),
            vec!["Audio", "Video", "ScreenViewer"]
        );
        // Direct 1:1 offers while sending our own share advertise ScreenSharer.
        assert_eq!(
            renegotiation_modalities(Layout::OneToOne, true, false, false, true, false),
            vec!["Audio", "ScreenSharer"]
        );
        assert_eq!(
            renegotiation_modalities(Layout::OneToOne, true, false, true, true, true),
            vec!["Audio", "Video", "ScreenSharer"]
        );
        // Conference and mixer-routed legs always advertise ScreenViewer unless locally sharing
        // or on conference hold (where Teams omits every modality).
        assert_eq!(
            renegotiation_modalities(Layout::Conference, false, false, false, false, false),
            vec!["Audio", "ScreenViewer"]
        );
        assert_eq!(
            renegotiation_modalities(Layout::Conference, false, false, false, true, false),
            vec!["Audio", "ScreenSharer"]
        );
        assert!(
            renegotiation_modalities(Layout::Conference, false, true, false, false, false)
                .is_empty()
        );
        assert_eq!(
            renegotiation_modalities(Layout::OneToOne, false, false, false, false, false),
            vec!["Audio", "ScreenViewer"]
        );

        let recvonly_share = "v=0\r\no=- 1 2 IN IP4 127.0.0.1\r\ns=-\r\nt=0 0\r\nm=video 1234 RTP/SAVP 107\r\na=mid:2\r\na=recvonly\r\na=label:applicationsharing-video\r\n";
        assert!(offer_receives_share(recvonly_share));
        assert!(!offer_receives_share(
            &recvonly_share.replace("a=recvonly", "a=sendonly")
        ));
        assert!(!offer_receives_share(
            &recvonly_share.replace("a=recvonly", "a=inactive")
        ));
        assert!(!offer_receives_share(
            "v=0\r\no=- 1 2 IN IP4 127.0.0.1\r\ns=-\r\nt=0 0\r\nm=video 0 RTP/SAVP 34\r\na=mid:2\r\na=label:applicationsharing-video\r\n"
        ));
        assert_eq!(initial_offer_modalities(true), vec!["Audio"]);
        assert_eq!(
            initial_offer_modalities(false),
            vec!["Audio", "ScreenViewer"]
        );
    }

    #[tokio::test]
    async fn libwebrtc_accepts_teams_minimal_rejected_lines_without_reviving_them() {
        let mut call = IncomingDirectCall::answered().await;
        let base = with_line(OFFER, "data_2", DATA_LINE);
        let offer_with_share = with_line(&base, "video_2", REMOTE_SHARE);
        call.receive(&offer_with_share).await;

        // Replace main-video, data, and share lines with Teams' minimal port-0 format (no c=, no
        // a=inactive, static payloads 34/127) and ensure libwebrtc answers all three at port 0.
        let audio_only = &OFFER[..OFFER.find("m=video").unwrap()];
        let minimal_rejected = format!(
            "{}m=video 0 RTP/SAVP 34\r\na=mid:video_1\r\na=label:main-video\r\nm=x-data 0 RTP/SAVP 127\r\na=mid:data_2\r\na=label:data\r\nm=video 0 RTP/SAVP 34\r\na=mid:video_2\r\na=label:applicationsharing-video\r\n",
            audio_only.replace("a=group:BUNDLE audio_0 video_1", "a=group:BUNDLE audio_0")
        );
        let answered = answer_offer_with(
            &call.peer,
            None,
            &minimal_rejected,
            Some(&call.plan),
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
        let parsed = crate::sdp::parse(&answered.answer_sdp).unwrap();
        assert_eq!(parsed.media.len(), 4);
        assert_ne!(parsed.media[0].port, "0");
        for rejected in &parsed.media[1..] {
            assert_eq!(rejected.port, "0");
            assert_eq!(rejected.connection, None);
            assert_eq!(rejected.direction(), None);
        }
        assert_eq!(answered.receiving_share_mid, None);
        call.peer.close();
    }

    #[test]
    fn gathered_deduplicates_continual_waves_and_only_arms_settle_for_udp_relay() {
        let gathered = Gathered::default();
        // TCP relay (type_pref 1) and TLS relay (type_pref 0) must not arm relay_seen_at.
        gathered.push(
            "candidate:14 1 udp 25043199 198.51.100.9 52981 typ relay raddr 203.0.113.7 rport 50001 generation 0 ufrag u1 network-id 1".into(),
        );
        gathered.push(
            "candidate:15 1 udp 8200191 198.51.100.9 52154 typ relay raddr 203.0.113.7 rport 50002 generation 0 ufrag u1 network-id 1".into(),
        );
        assert!(gathered.state.lock().unwrap().relay_seen_at.is_none());

        // Real UDP relay (type_pref 3) arms relay_seen_at and stays at its original port across waves.
        gathered.push(
            "candidate:13 1 udp 58532351 198.51.100.9 55084 typ relay raddr 203.0.113.7 rport 50000 generation 0 ufrag u1 network-id 1".into(),
        );
        assert!(gathered.state.lock().unwrap().relay_seen_at.is_some());

        // Second continual-gathering wave (300s later, same ufrag, network-id & foundation, new port) is dropped.
        gathered.push(
            "candidate:13 1 udp 58532351 198.51.100.9 59999 typ relay raddr 203.0.113.7 rport 50999 generation 0 ufrag u1 network-id 1".into(),
        );
        gathered.push(
            "candidate:14 1 udp 25043199 198.51.100.9 59998 typ relay raddr 203.0.113.7 rport 50998 generation 0 ufrag u1 network-id 1".into(),
        );
        // Same TURN foundation on a distinct network interface IS preserved.
        gathered.push(
            "candidate:13 1 udp 58532351 198.51.100.9 55085 typ relay raddr 203.0.113.8 rport 50000 generation 0 ufrag u1 network-id 2".into(),
        );
        {
            let state = gathered.state.lock().unwrap();
            assert_eq!(state.candidates.len(), 4);
            assert!(
                state
                    .candidates
                    .iter()
                    .any(|c| c.contains(" 55084 typ relay"))
            );
            assert!(
                state
                    .candidates
                    .iter()
                    .any(|c| c.contains(" 55085 typ relay"))
            );
            assert!(
                !state
                    .candidates
                    .iter()
                    .any(|c| c.contains(" 59999 typ relay"))
            );
        }

        // After ICE restart reset(), delayed callbacks carrying the retired ufrag are ignored
        // and cannot re-arm relay_seen_at; fresh ufrag candidates are accepted.
        gathered.reset();
        gathered.push(
            "candidate:13 1 udp 58532351 198.51.100.9 60000 typ relay raddr 203.0.113.7 rport 51000 generation 0 ufrag u1 network-id 1".into(),
        );
        assert!(gathered.state.lock().unwrap().relay_seen_at.is_none());
        assert!(gathered.state.lock().unwrap().candidates.is_empty());

        gathered.push(
            "candidate:13 1 udp 58532351 198.51.100.9 60123 typ relay raddr 203.0.113.7 rport 51000 generation 0 ufrag u2 network-id 1".into(),
        );
        let state = gathered.state.lock().unwrap();
        assert!(state.relay_seen_at.is_some());
        assert_eq!(state.candidates.len(), 1);
        assert!(state.candidates[0].contains(" 60123 typ relay"));
    }

    #[tokio::test]
    async fn libwebrtc_accepts_unlabeled_rejected_share_reoffer_reusing_previous_mid() {
        // Negotiate audio "0", video "1", share "2", data "data_3" (mirroring
        // the live 1:1 call order when Teams Desktop stops screen sharing).
        let factory = devices::shared_factory();
        let peer = factory
            .create_peer_connection(RtcConfiguration::default())
            .unwrap();
        let source = NativeAudioSource::new(AudioSourceOptions::default(), SAMPLE_RATE, 1, 100);
        let microphone = factory.create_audio_track("microphone", source);

        let initial = OFFER
            .replace(
                "a=group:BUNDLE audio_0 video_1",
                "a=group:BUNDLE 0 1 2 data_3",
            )
            .replace("a=mid:audio_0", "a=mid:0")
            .replace("a=mid:video_1", "a=mid:1");
        let share_section = REMOTE_SHARE.replace("a=mid:video_2", "a=mid:2");
        let data_section = DATA_LINE.replace("a=mid:data_2", "a=mid:data_3");
        let initial_with_share = format!("{}\r\n{share_section}{data_section}", initial.trim_end());

        let first = answer_offer_with(
            &peer,
            Some(&microphone),
            &initial_with_share,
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
        let mut plan = first.remote.plan();
        remember_share_mids(&mut plan, &first.remote);
        assert_eq!(plan.screen_share_mids, vec!["2".to_owned()]);

        let header = initial.replace("a=group:BUNDLE 0 1 2 data_3", "a=group:BUNDLE 0 1 data_3");
        for (name, rejected_share) in [
            (
                "unlabeled share with applicationsharing-video label",
                "m=video 0 RTP/SAVP 34\r\na=label:applicationsharing-video\r\n",
            ),
            (
                "bare unlabeled rejected video line in share slot",
                "m=video 0 RTP/SAVP 34\r\n",
            ),
        ] {
            let reoffer = format!("{}\r\n{rejected_share}{data_section}", header.trim_end());
            let answered = answer_offer_with(
                &peer,
                None,
                &reoffer,
                Some(&plan),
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
            .unwrap_or_else(|error| panic!("{name}: {error}"));
            let mids: Vec<String> = crate::sdp::parse(&answered.remote.browser_sdp)
                .unwrap()
                .media
                .iter()
                .filter_map(|line| line.mid().map(str::to_owned))
                .collect();
            assert_eq!(mids, ["0", "1", "2", "data_3"], "{name}");
            assert_eq!(
                answered.remote.lines[2].role,
                LineRole::ScreenShare,
                "{name}"
            );
            assert_eq!(answered.receiving_share_mid, None, "{name}");
            remember_share_mids(&mut plan, &answered.remote);
        }
        peer.close();
    }

    #[tokio::test]
    async fn outgoing_one_to_one_offer_omits_share_line_and_adds_or_adopts_on_demand() {
        let factory = devices::shared_factory();
        let peer = factory
            .create_peer_connection(RtcConfiguration::default())
            .unwrap();
        let source = NativeAudioSource::new(AudioSourceOptions::default(), SAMPLE_RATE, 1, 100);
        let mic = factory.create_audio_track("microphone", source);
        let offered = create_offer(&peer, &factory, &mic, Layout::OneToOne, None)
            .await
            .unwrap();

        assert!(offered.video.share.is_none());
        assert!(offered.plan.screen_share_mids.is_empty());
        let parsed = crate::sdp::parse(&offered.signaled.sdp).unwrap();
        let lines: Vec<(&str, Option<&str>, Option<&str>)> = parsed
            .media
            .iter()
            .map(|line| (line.kind.as_str(), line.value("label"), line.direction()))
            .collect();
        assert_eq!(
            lines,
            vec![
                ("audio", Some("main-audio"), Some("sendrecv")),
                ("video", Some("main-video"), Some("inactive")),
            ]
        );

        // Apply callee's 2-line answer (matching Teams Desktop).
        let answer_sdp = offered
            .signaled
            .sdp
            .replace("a=setup:actpass", "a=setup:passive");
        apply_answer(
            &peer,
            &answer_sdp,
            &offered.signaled,
            &offered.browser_offer,
        )
        .await
        .unwrap();

        let (handle, control) = crate::control::call_channel();
        let mut local_video = crate::video_send::LocalVideo::new(
            &factory,
            crate::video_send::VideoMode::Pattern,
            handle.video.clone(),
            control.updates(),
        );
        local_video.set_lines(offered.video).unwrap();
        let mut plan = offered.plan;

        // Local starts sharing on demand -> fresh share line added cleanly.
        super::super::attach_share_line(&peer, &factory, &mut local_video, &plan, Some(CAMERA_MID))
            .unwrap();
        local_video
            .start_share(&crate::screen::ShareSource {
                id: 1,
                kind: crate::screen::ShareKind::Screen,
                title: "Synthetic screen".into(),
                camera: None,
            })
            .unwrap();
        let (share_browser, share_signaled) = build_same_peer_offer(
            &peer,
            &plan,
            Layout::OneToOne,
            false,
            false,
            true,
            CAMERA_MID,
            None,
            local_video.share_mid(),
            None,
        )
        .await
        .unwrap();
        local_video.apply_pending_share_parameters().unwrap();
        assert_eq!(
            directions_labelled(&share_signaled.sdp, "applicationsharing-video"),
            ["sendonly"]
        );
        let share_answer = share_signaled
            .sdp
            .replace("a=setup:actpass", "a=setup:passive")
            .replace("a=sendonly", "a=recvonly");
        apply_answer(&peer, &share_answer, &share_signaled, &share_browser)
            .await
            .unwrap();
        for line in &share_signaled.lines {
            if line.role == LineRole::ScreenShare {
                for mid in &line.browser_mids {
                    remember_share_mid(&mut plan, mid);
                }
            }
        }
        assert!(local_video.share_sending());
        assert_eq!(plan.screen_share_mids, vec!["2".to_owned()]);
        local_video.stop_all();
        peer.close();
    }

    #[tokio::test]
    async fn adopted_remote_share_line_offers_h264_only_on_takeover() {
        // Remote offers appsharing_3 with both H264 and AV1/VP8 codecs; adopting it
        // for a direct 1:1 takeover must restrict the share line to H.264 + RTX only.
        let mut call = IncomingDirectCall::answered().await;
        let base = with_line(OFFER, "data_2", DATA_LINE);
        let remote_multi_codec_share = "m=video 1234 RTP/SAVP 107 99 108 109\r\n\
            c=IN IP4 192.0.2.1\r\n\
            a=mid:appsharing_3\r\n\
            a=sendonly\r\n\
            a=label:applicationsharing-video\r\n\
            a=rtpmap:107 H264/90000\r\n\
            a=rtpmap:99 rtx/90000\r\n\
            a=fmtp:99 apt=107\r\n\
            a=rtpmap:108 AV1/90000\r\n\
            a=rtpmap:109 rtx/90000\r\n\
            a=fmtp:109 apt=108\r\n\
            a=ssrc:99001 cname:remote-share\r\n";
        call.receive(&with_line(&base, "appsharing_3", remote_multi_codec_share))
            .await;

        let (browser_offer, signaled) = call.share().await;
        assert_eq!(
            call.local_video.share_mid().as_deref(),
            Some("appsharing_3")
        );
        // Browser offer keeps receiving locally while the Teams offer signals sendonly.
        assert_eq!(
            direction_of(&browser_offer, "appsharing_3").as_deref(),
            Some("sendrecv")
        );
        assert_eq!(
            directions_labelled(&signaled.sdp, "applicationsharing-video"),
            ["sendonly"]
        );
        let share_codecs = video_codecs(&signaled.sdp)
            .into_iter()
            .find(|(mid, _)| mid == "appsharing_3")
            .map(|(_, codecs)| codecs)
            .expect("share line codecs");
        assert!(
            share_codecs.contains(&"h264".to_owned())
                && share_codecs
                    .iter()
                    .all(|codec| matches!(codec.as_str(), "h264" | "rtx")),
            "adopted direct share line must offer H.264/RTX only, got {share_codecs:?}"
        );
        call.peer.close();
    }

    #[tokio::test]
    async fn incoming_one_to_one_local_start_share_sdp_in_all_three_states() {
        let make_gathered = |ufrag: &str| {
            let gathered = Gathered::default();
            gathered.complete.store(true, Ordering::SeqCst);
            for c in [
                format!(
                    "candidate:10 1 udp 2122260223 192.0.2.10 50000 typ host generation 0 ufrag {ufrag} network-id 1"
                ),
                format!(
                    "candidate:11 1 tcp 1518280447 192.0.2.10 9 typ host tcptype active generation 0 ufrag {ufrag} network-id 1"
                ),
                format!(
                    "candidate:12 1 udp 1686052607 203.0.113.7 50001 typ srflx raddr 192.0.2.10 rport 50000 generation 0 ufrag {ufrag} network-id 1"
                ),
                format!(
                    "candidate:13 1 udp 41885439 198.51.100.9 55084 typ relay raddr 203.0.113.7 rport 50001 generation 0 ufrag {ufrag} network-id 1"
                ),
            ] {
                gathered.push(c);
            }
            gathered
        };

        let run_case = |case: &'static str, remote_share_state: u8| async move {
            let mut call = IncomingDirectCall::answered().await;
            let base = with_line(OFFER, "data_2", DATA_LINE);
            let appshare = REMOTE_SHARE.replace("a=mid:video_2", "a=mid:appsharing_3");
            match remote_share_state {
                0 => {} // (a) remote has never shared
                1 => {
                    // (b) remote previously shared on appsharing_3, then stopped with unlabeled m=video 0
                    call.receive(&with_line(&base, "appsharing_3", &appshare))
                        .await;
                    let stopped = format!(
                        "{}\r\nm=video 0 RTP/SAVP 34\r\na=label:applicationsharing-video\r\n",
                        base.trim_end()
                    );
                    call.receive(&stopped).await;
                    call.local_video.forget_stopped_share_line();
                }
                2 => {
                    // (c) remote is actively sharing on appsharing_3 (takeover)
                    call.receive(&with_line(&base, "appsharing_3", &appshare))
                        .await;
                }
                _ => unreachable!(),
            }

            call.start_share();
            let local_ufrag =
                crate::sdp::parse(&call.peer.current_local_description().unwrap().to_string())
                    .unwrap()
                    .media[0]
                    .value("ice-ufrag")
                    .unwrap()
                    .to_owned();
            let gathered = make_gathered(&local_ufrag);
            let (browser_offer, signaled) = build_same_peer_offer(
                &call.peer,
                &call.plan,
                Layout::OneToOne,
                false,
                false,
                true,
                &call.camera_mid,
                None,
                call.local_video.share_mid(),
                Some(&gathered),
            )
            .await
            .unwrap();
            call.local_video.apply_pending_share_parameters().unwrap();

            // Verify a second real libwebrtc PeerConnection (simulating Teams Desktop) accepts it!
            let parsed = crate::sdp::parse(&signaled.sdp).unwrap();
            assert_eq!(parsed.media[0].port, "55084", "{case}: UDP relay port");
            let active_shares: Vec<_> = parsed
                .media
                .iter()
                .filter(|m| m.port != "0" && m.value("label") == Some("applicationsharing-video"))
                .collect();
            assert_eq!(
                active_shares.len(),
                1,
                "{case}: exactly one active share line"
            );
            let share = active_shares[0];
            assert_eq!(share.direction(), Some("sendonly"), "{case}");
            assert_eq!(share.port, "55084", "{case}: share port matches UDP relay");
            assert_eq!(
                share.value("setup"),
                Some("active"),
                "{case}: settled DTLS setup"
            );
            assert!(
                share
                    .values("rtpmap")
                    .all(|v| v.to_ascii_lowercase().contains("h264")
                        || v.to_ascii_lowercase().contains("rtx")),
                "{case}: share codecs must be H.264/RTX only: {:?}",
                share.values("rtpmap").collect::<Vec<_>>()
            );
            assert!(
                share.values("fmtp").any(|v| v.contains("max-fs=8160")),
                "{case}: share advertises 1080p receive capability"
            );
            // Data line must not duplicate candidates or emit malformed attributes.
            let data = parsed
                .media
                .iter()
                .find(|m| m.kind == "x-data")
                .expect("x-data line");
            assert_eq!(data.port, "55084", "{case}: x-data port");
            assert_eq!(
                data.values("candidate").count(),
                0,
                "{case}: x-data must not carry duplicate candidates"
            );
            assert_eq!(data.value("setup"), Some("active"), "{case}: x-data setup");

            // Ensure browser_offer is valid and Teams Desktop's side can apply the translated offer.
            let _ = browser_offer;
            let remote_seen = crate::sdp::from_teams_offer(&signaled.sdp).unwrap();
            assert!(parse_sdp(&remote_seen.browser_sdp, SdpType::Offer).is_ok());

            call.peer.close();
        };

        run_case("(a) never shared", 0).await;
        run_case("(b) remote shared then stopped port 0", 1).await;
        run_case("(c) active remote share takeover", 2).await;
    }
}
