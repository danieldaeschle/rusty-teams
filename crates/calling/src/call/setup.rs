use std::sync::Arc;

use super::announced_shares::{AnnouncedShares, JoinedShare};
use super::mic_start::MicStart;
use super::prepared::wait_for_click;
use super::*;
use crate::camera::CameraStart;
use crate::mic_warm::WarmMicrophone;
use crate::relay_tunnel::RelayTunnel;
use crate::roster::{snapshot_counts, snapshot_is_partial};

pub(super) enum DriveStep {
    Stay,
    Next,
    Stop,
}

pub(super) struct DriveState {
    pub(super) _device_watcher: crate::device_watch::DeviceWatcher,
    pub(super) own_mri: String,
    pub(super) links: CallbackLinks,
    pub(super) participant: Participant,
    pub(super) callbacks: mpsc::UnboundedReceiver<TrouterCallback>,
    pub(super) grant: RelayGrant,
    pub(super) factory: PeerConnectionFactory,
    pub(super) input: DeviceChoice,
    pub(super) output: DeviceChoice,
    pub(super) device_lists: crate::devices::DeviceLists,
    pub(super) applied_input: Option<AppliedDevice>,
    pub(super) applied_output: Option<AppliedDevice>,
    pub(super) device_changes: mpsc::UnboundedReceiver<Option<String>>,
    pub(super) device_debounce: Debounce,
    pub(super) mic_settings: MicSettings,
    pub(super) track: RtcAudioTrack,
    pub(super) mic: MicStart,
    pub(super) remote_audio_received: bool,
    pub(super) local_video: LocalVideo,
    pub(super) camera_choice: DeviceChoice,
    pub(super) media_description_request: DescriptionRequests,
    pub(super) description_outcomes: mpsc::UnboundedReceiver<DescriptionOutcome>,
    pub(super) description_resend: DescriptionResend,
    pub(super) current: PeerSession,
    pub(super) signaling: Arc<Signaling>,
    pub(super) media_leg_id: String,
    pub(super) offered: Option<OfferedMedia>,
    pub(super) negotiator: MediaNegotiator,
    pub(super) remote_set: bool,
    pub(super) keep_alive_link: Option<String>,
    pub(super) keep_alive_seconds: Option<u64>,
    pub(super) keep_alive_at: Option<Instant>,
    pub(super) outgoing_deadline: Option<Instant>,
    pub(super) is_meeting: bool,
    pub(super) is_echo: bool,
    pub(super) echo_watch: EchoWatch,
    pub(super) callee_gate: CalleeGate,
    pub(super) meeting_target: Option<MeetingTarget>,
    pub(super) layout: Layout,
    pub(super) peer_mri: Option<String>,
    pub(super) layout_plan: OfferPlan,
    pub(super) direct_video_mid: Option<String>,
    pub(super) media_links: BTreeMap<String, String>,
    pub(super) remote: RemoteCall,
    pub(super) muted: bool,
    pub(super) server_mute_cleared: bool,
    pub(super) stats_tick: tokio::time::Interval,
    pub(super) speaking_sources: Vec<u32>,
    pub(super) speaker_sources_seen: bool,
    pub(super) hard_deadline: Option<Instant>,
    pub(super) leave_at: Option<Instant>,
    pub(super) restart_requested: bool,
    pub(super) restart_attempted: bool,
    /// When the next ICE restart is due.
    pub(super) restart_at: Option<Instant>,
    pub(super) reconnect_deadline: Option<Instant>,
    pub(super) next: Option<NextPeer>,
    pub(super) roster: Roster,
    pub(super) roster_report: RosterReport,
    pub(super) lobby: bool,
    pub(super) capability: MeetingCapability,
    pub(super) previous_packets: u64,
    pub(super) ticks: u32,
    pub(super) follow_streams_from_tick: u32,
    pub(super) host_cpu: std::collections::HashMap<u64, u64>,
    pub(super) segmentation_model: Option<&'static str>,
    pub(super) health_sampler: HealthSampler,
    pub(super) video_receive_log: super::stats::VideoReceiveLog,
    pub(super) out_level: StreamLevels,
    pub(super) in_level: StreamLevels,
    pub(super) tick_out_level: StreamLevels,
    pub(super) speaking_while_muted: crate::mute::SpeakingWhileMuted,
    pub(super) tick_in_level: StreamLevels,
    pub(super) quality_tracker: QualityTracker,
    pub(super) second: u32,
    pub(super) echo_thread: Option<String>,
    pub(super) video: VideoReceive,
    pub(super) software_audio: Option<SoftwareAudio>,
    pub(super) share_sound_wanted: bool,
    pub(super) shown_share_paused: bool,
    pub(super) audio_disabled: bool,
    pub(super) remote_audio: Option<RtcAudioTrack>,
    pub(super) own_hand: Option<String>,
    pub(super) depacketizer: Depacketizer,
    pub(super) together_messages: u32,
    pub(super) seat_plan: SeatPlan,
    pub(super) caption_flow: CaptionFlow,
    pub(super) caption_deadline: Option<Instant>,
    pub(super) recording_flow: CaptionFlow,
    pub(super) recording_deadline: Option<Instant>,
    pub(super) recording_plan: RecordingPlan,
    pub(super) recording_audio_only: bool,
    pub(super) spoken_language: Option<String>,
    pub(super) recording_status: RecordingStatus,
    pub(super) capture_notice: crate::recording::CaptureNotice,
    pub(super) meeting_timer: crate::meeting_timer::MeetingTimerWatcher,
    pub(super) interpretation: Interpretation,
    pub(super) green_room: GreenRoom,
    pub(super) group_request: Option<GroupRequest>,
    pub(super) rename_request: Option<RenameRequest>,
    pub(super) bot_pending: bool,
    pub(super) admit_notices: AdmitNotices,
    pub(super) consent: ConsentGate,
    pub(super) room_watcher: RoomWatcher,
    pub(super) main_meeting_sent: bool,
    pub(super) local_hold: bool,
    /// Local isolation for a non-meeting call parked by `HoldForSwitch`. Survives a failed,
    /// rejected, or timed-out signaling hold offer until Resume (`Hold(false)`) or peer acceptance.
    pub(super) switch_held: bool,
    pub(super) meeting_hold: MeetingHold,
    /// The latest Hold or Resume of a direct call that has not gone out yet, because only one
    /// negotiation can run at a time. A meeting has `meeting_hold`.
    pub(super) hold_requested: Option<bool>,
    /// What a direct call last told the user about holds, see `settle_direct_hold`.
    pub(super) shown_hold: HoldState,
    /// A Hold stopped the camera and the other side may not know. Cleared once a hold is accepted
    /// or `sync_direct_hold` has queued the camera stop, which is sent once like any other.
    pub(super) camera_stop_untold: bool,
    pub(super) remote_hold: bool,
    pub(super) remote_audio_inactive: bool,
    pub(super) same_peer: Option<SamePeerOffer>,
    pub(super) send_requests: RequestFilter,
    pub(super) send_capabilities: SendCapabilityReporter,
    pub(super) bitrate_governor: BitrateGovernor,
    pub(super) voice_bitrate: VoiceBitrate,
    pub(super) last_bitrate_cap_error: Option<String>,
    pub(super) same_peer_deadline: Option<Instant>,
    pub(super) same_peer_grace_until: Option<Instant>,
    pub(super) meeting_chat: Option<String>,
    pub(super) meeting_chat_post: Option<(String, String)>,
    pub(super) start_camera_pending: bool,
    pub(super) share_pending: Option<ShareSource>,
    pub(super) portal_pending: Option<ShareKind>,
    pub(super) glare_resend: Option<GlareResend>,
    pub(super) share_stop_dispatch_retry: Option<Instant>,
    pub(super) share_carry: ShareCarry,
    pub(super) share_takeover: ShareTakeover,
    pub(super) deferred_changes: Vec<Change>,
    pub(super) remote_direct_share: Option<String>,
    pub(super) content_share: Option<whiteboard::ContentShare>,
    pub(super) announced_shares: AnnouncedShares,
    pub(super) own_board: Option<super::own_board::OwnBoard>,
    pub(super) joined_shares_tx: mpsc::UnboundedSender<JoinedShare>,
    pub(super) joined_shares: mpsc::UnboundedReceiver<JoinedShare>,
    pub(super) sent_replacement: Option<Replacement>,
    pub(super) merge_pending: bool,
    pub(super) echo_add_tx: mpsc::UnboundedSender<Result<()>>,
    pub(super) echo_add_rx: mpsc::UnboundedReceiver<Result<()>>,
    pub(super) echo_add_pending: bool,
}

/// Local isolation takes effect before the mixer answers. Keep the latest
/// request while a previous offer, ICE restart or glare retry owns the peer.
#[derive(Default)]
pub(super) struct MeetingHold {
    mixer_held: bool,
    pub(super) resume_camera: bool,
    uncertain: bool,
    pub(super) requested: Option<bool>,
    retries: u8,
}

impl MeetingHold {
    pub(super) fn request(&mut self, held: bool) {
        // Only a new command renews the budget, never a peer replacement.
        self.retries = 0;
        self.requested = Some(held);
    }

    pub(super) fn resume_failed(&mut self) {
        // The mixer is active but the local tracks are still parked.
        self.requested = Some(true);
    }

    pub(super) fn park_camera(&mut self, sending: bool, pending: &mut bool) {
        // During replacement an enabled camera may still be preview-only.
        let queued = std::mem::take(pending);
        self.resume_camera |= sending || queued;
    }

    fn target(change: &Change) -> Option<bool> {
        match change {
            Change::Hold { .. } => Some(true),
            Change::Resume => Some(false),
            _ => None,
        }
    }

    pub(super) fn superseded(&mut self, change: &Change) -> bool {
        let Some(held) = Self::target(change) else {
            return false;
        };
        // Requeue now, not at promotion: a failed replacement leaves the old
        // peer alive, and the mixer may already have acted on its offer.
        self.uncertain = true;
        self.requested.get_or_insert(held);
        true
    }

    pub(super) fn on_new_peer(&mut self) {
        // A follow-up answer on the replacement may already have set its
        // streams inactive. Renegotiate even when Resume was queued first.
        self.uncertain = true;
        self.requested.get_or_insert(true);
    }

    // Either direction may have been applied. Keep unrelated renegotiations
    // inactive and require an answer even if the next request repeats a state.
    pub(super) fn rolled_back_for_glare(&mut self, change: &Change) {
        if Self::target(change).is_some() {
            self.uncertain = true;
        }
    }

    // Share the budget across glare and unanswered offers. An alternating
    // sequence of the two must not keep the negotiation alive forever.
    fn retry(&mut self) -> bool {
        if self.retries >= 2 {
            return false;
        }
        self.retries += 1;
        true
    }

    pub(super) fn retry_glare(&mut self, change: &Change) -> bool {
        Self::target(change).is_none() || self.retry()
    }

    pub(super) fn answer_missing(&mut self, change: &Change) -> bool {
        let Some(held) = Self::target(change) else {
            return false;
        };
        self.uncertain = true;
        if self.requested.is_some() {
            return true;
        }
        if !self.retry() {
            return false;
        }
        self.requested = Some(held);
        true
    }

    pub(super) fn answered(&mut self, held: bool) -> bool {
        self.mixer_held = held;
        self.uncertain = false;
        // An old Resume must never open this mic after a newer switch away.
        !held && self.requested != Some(true)
    }

    pub(super) fn take_offer(&mut self) -> Option<bool> {
        let requested = self.requested.take()?;
        (self.uncertain || requested != self.mixer_held).then_some(requested)
    }
}

impl DriveState {
    pub(super) fn signaling_hold(&self) -> bool {
        if self.is_meeting {
            self.meeting_hold.mixer_held || self.meeting_hold.uncertain
        } else {
            self.local_hold
        }
    }

    pub(super) fn playout_enabled(&self) -> bool {
        !self.audio_disabled && !(self.is_meeting && self.local_hold)
    }

    /// Whether the user hears the other side now. Our own hold of a direct call counts from the
    /// click on; `playout_enabled` covers a meeting hold.
    pub(super) fn hears_others(&self, control: &mut CallControl) -> bool {
        self.playout_enabled() && !self.direct_hold(control)
    }

    pub(super) fn audio_receivers(&self) -> impl Iterator<Item = &RtcAudioTrack> {
        // The audio device is shared. Silence only this meeting's tracks,
        // including the replacement peer while a reconnect is in flight.
        let replacement = self
            .next
            .as_ref()
            .and_then(|next| next.remote_audio.as_ref());
        self.remote_audio.iter().chain(replacement)
    }

    /// Our own hold of a direct call, from the click on. Nothing of the user may leave.
    /// A meeting has its own way, `set_meeting_media_hold`.
    pub(super) fn direct_hold(&self, control: &mut CallControl) -> bool {
        !self.is_meeting
            && (self.local_hold || self.switch_held || self.hold_asked() || control.hold_waits())
    }

    /// The other side answered a hold or a resume of ours. Only an accepted hold takes over from
    /// `switch_held`: the answer to an older resume must not open the mic of a call that was
    /// parked meanwhile.
    pub(super) fn direct_hold_answered(&mut self, held: bool) {
        self.local_hold = held;
        if held {
            self.switch_held = false;
        }
    }

    /// Another negotiation runs, or a reconnect is about to start one.
    pub(super) fn negotiation_busy(&self) -> bool {
        self.same_peer.is_some()
            || self.glare_resend.is_some()
            || self.next.is_some()
            || self.reconnect_deadline.is_some()
            || self.restart_requested
            || self.restart_at.is_some()
    }

    /// A hold is on its way to the other side, or waits to go out.
    pub(super) fn hold_asked(&self) -> bool {
        let is_hold = |change: &Change| matches!(change, Change::Hold { .. });
        self.hold_requested == Some(true)
            || self
                .same_peer
                .as_ref()
                .is_some_and(|pending| is_hold(&pending.change))
            || self
                .glare_resend
                .as_ref()
                .is_some_and(|resend| is_hold(&resend.change))
    }
}

/// Opens the camera with its background, or goes on with the one from the join preview. Returns
/// the choice the call keeps using.
fn open_camera(
    inner: &Inner,
    options: &CallOptions,
    start_camera: bool,
    accept_mode: AcceptMode,
    local_video: &mut LocalVideo,
    control: &mut CallControl,
    timeline: &Timeline,
) -> Result<DeviceChoice> {
    let running_camera = control.running_camera.take().filter(|_| start_camera);
    let shown_background =
        running_camera.and_then(|camera| local_video.take_over_camera(camera, &options.camera));
    if inner.config.wait_for_background && (start_camera || accept_mode == AcceptMode::Video) {
        let background = control
            .take_background()?
            .unwrap_or(BackgroundChoice::Pending);
        // Loading the same picture again would cover the camera for a moment.
        if !matches!(&background, BackgroundChoice::Image(path) if shown_background.as_ref() == Some(path))
        {
            apply_background(background, local_video, control, timeline);
        }
    }
    let camera_choice = match control.preview_camera.take() {
        Some(binding) => {
            let choice = DeviceChoice::Device(binding.key.clone());
            local_video.bind_preview_camera(binding);
            choice
        }
        _ => options.camera.clone(),
    };
    if local_video.camera_previewing() {
        control.send(CallUpdate::Camera(true));
    } else if start_camera {
        match local_video.preview_camera(&camera_choice) {
            Ok(()) => control.send(CallUpdate::Camera(true)),
            Err(error) => timeline.record("camera preview failed", error.to_string()),
        }
    }
    Ok(camera_choice)
}

#[allow(clippy::too_many_arguments, unused_mut)]
pub(super) async fn prepare(
    inner: &Inner,
    options: &mut CallOptions,
    timeline: &Timeline,
    plan: Plan,
    live: &mut Live,
    control: &mut CallControl,
) -> Result<Box<DriveState>> {
    let own_mri = inner.own_mri();
    control.send(CallUpdate::OwnIdentity {
        mri: own_mri.clone(),
    });
    let (spec, incoming) = match plan {
        Plan::Outgoing(spec) => (Some(spec), None),
        Plan::Incoming(incoming) => (None, Some(*incoming)),
    };
    let accept_mode = incoming
        .as_ref()
        .map_or(AcceptMode::Audio, |incoming| incoming.accept);
    let (mut links, participant, mut callbacks, incoming_media) = match incoming {
        Some(IncomingCall {
            callback_changes: _,
            accept: _,
            notification,
            attached,
            links,
            participant,
            callbacks,
        }) => (
            links,
            participant,
            callbacks,
            Some((notification, attached)),
        ),
        None => {
            let checked = on_heap(|| control.until_hangup(inner.confirm_callback_socket())).await?;
            timeline.record("Trouter checked", checked);
            let links = inner.callback_links();
            let participant = inner.participant(&uuid::Uuid::new_v4().to_string());
            let callbacks = inner.register_route(&links);
            (links, participant, callbacks, None)
        }
    };
    live.route_id = Some(links.call_id().to_owned());
    // An outgoing call recorded its own check above; a ring proves the socket by arriving on it.
    if incoming_media.is_some() {
        timeline.record("Trouter connected", "callback socket ready");
    }

    // The user has accepted or placed the call by now. Nothing below waits for this. A meeting
    // starts muted, so it opens no microphone unless the user already asked to be heard.
    let starts_muted = spec.as_ref().is_some_and(CallSpec::is_meeting) && !control.unmute_waits();
    let warm_microphone = (options.audio == AudioMode::Platform && !starts_muted)
        .then(|| WarmMicrophone::start(&options.input));

    let thread_id = if matches!(spec, Some(CallSpec::Echo)) {
        let thread_id = on_heap(|| {
            control.until_hangup(ensure_echo_bot_thread(
                &inner.session,
                &inner.identity.object_id,
            ))
        })
        .await??;
        timeline.record("echo bot chat", thread_id.clone());
        Some(thread_id)
    } else {
        None
    };
    let (grant, selection) = control
        .until_hangup(async {
            tokio::join!(
                inner.relay.grant_for(&inner.session, inner.config.personal),
                inner.relay.resolve_host(&options.relay_host),
            )
        })
        .await?;
    let mut grant = grant?;
    options.relay_host = selection.host.clone();
    timeline.record("relay host", selection.describe());
    grant.tunnel = RelayTunnel::open(&options.relay_host).await.map(Arc::new);
    if grant.tunnel.is_some() {
        timeline.record("relay proxy", "a way through the system proxy added");
    }
    if crate::relay::binding_is_blocked() {
        timeline.record(
            "network",
            "bound connections are blocked, unbound ones added",
        );
    }
    timeline.record(
        "GET trap/tokens",
        format!("relay grant, expires in {} s", grant.expires_in_seconds),
    );

    let factory = on_heap(|| control.until_hangup(devices::shared_factory_async())).await?;
    let mut input = options.input.clone();
    let mut output = options.output.clone();
    let audio = AudioSetup::start(
        &factory,
        options.audio,
        options.tone_hz,
        &input,
        &output,
        options.mic,
    );
    audio.set_track_enabled(false);
    let mut mic = match warm_microphone {
        _ if !audio.microphone_pending => MicStart::settled(),
        Some(warm) => MicStart::opening(warm),
        // The unmute of the join dialog can arrive during the requests above.
        None if control.unmute_waits() => MicStart::opening(WarmMicrophone::start(&options.input)),
        None => MicStart::released(),
    };
    control.send(CallUpdate::ListenOnly(audio.listen_only));
    let mut device_lists = devices::list_devices(&factory);
    let mut applied_input = devices::applied_device(
        &device_lists.inputs,
        &devices::present_or_default(&device_lists.inputs, &input),
        devices::system_default_id(Flow::Capture).as_deref(),
    );
    record_missing_input(
        timeline,
        &device_lists.inputs,
        &DeviceChoice::SystemDefault,
        &input,
    );
    let mut applied_output = devices::applied_device(
        &device_lists.outputs,
        &output,
        devices::system_default_id(Flow::Render).as_deref(),
    );
    let (_device_watcher, mut device_changes) = device_watch::watch();
    let mut device_debounce = Debounce::default();
    timeline.record(
        "audio setup",
        format!(
            "listen only {}, {} input(s), {} output(s); {}",
            audio.listen_only,
            device_lists.inputs.len(),
            device_lists.outputs.len(),
            audio.adm_state
        ),
    );
    record_audio_devices(
        timeline,
        &device_lists,
        applied_input.as_ref(),
        applied_output.as_ref(),
    );
    control.send(CallUpdate::Devices(device_lists.clone()));
    control.send(CallUpdate::Selected {
        input: input.clone(),
        output: output.clone(),
    });
    let mut mic_settings = options.mic;
    let track = audio.track.clone();
    live.audio = Some(audio);
    let mut local_video = LocalVideo::new(
        &factory,
        options.video,
        control.video.clone(),
        control.updates(),
    );
    local_video.attach_timeline(timeline.clone());
    local_video.attach_commands(control.command_sender());
    local_video.attach_urgent(control.urgent());
    if let Some(quality) = control.waiting_video_quality() {
        local_video.set_video_quality(quality);
    }
    let clicked = control.clicked.take();
    let prepared = clicked.is_some();
    let mut start_camera = options.start_camera;
    let mut camera_choice = options.camera.clone();
    if !prepared {
        camera_choice = open_camera(
            inner,
            options,
            start_camera,
            accept_mode,
            &mut local_video,
            control,
            timeline,
        )?;
    }
    let (mut media_description_request, description_outcomes) = DescriptionRequests::new(1);

    let wants_data_channel = options.data_channel
        && match (&spec, &incoming_media) {
            (Some(spec), _) => spec.starts_as_conference(),
            (None, Some((_, attached))) => attached.offer_sdp.as_deref().is_some_and(offers_data),
            (None, None) => false,
        };
    let mut current = open_peer(&factory, &grant, &options.relay_host, wants_data_channel)?;
    live.peers.push(current.peer.clone());

    let signaling = Arc::new(inner.signaling(timeline.clone()));
    let media_leg_id = new_media_leg_id();
    let call_started = Instant::now();
    let mut offered: Option<OfferedMedia> = None;
    let mut negotiator = MediaNegotiator::default();
    let mut remote_set = false;
    let mut keep_alive_link: Option<String> = None;
    let mut keep_alive_seconds: Option<u64> = None;
    let mut keep_alive_at: Option<Instant> = None;
    let mut outgoing_deadline: Option<Instant> = None;
    let mut outgoing_limit = OUTGOING_TIMEOUT;
    let is_meeting = spec.as_ref().is_some_and(CallSpec::is_meeting);
    let is_echo = matches!(spec, Some(CallSpec::Echo));
    let mut echo_watch = EchoWatch::default();
    let mut callee_gate = CalleeGate::new(spec.as_ref().map_or(0, CallSpec::callee_count));
    let meeting_target = match &spec {
        Some(CallSpec::Meeting(target)) => Some(target.clone()),
        _ => None,
    };
    let people_thread = match &spec {
        Some(CallSpec::People { thread_id, .. }) if !thread_id.is_empty() => {
            Some(thread_id.clone())
        }
        _ => incoming_media
            .as_ref()
            .filter(|(notification, _)| !notification.is_multi_party)
            .and_then(|(notification, _)| {
                notification
                    .thread_id
                    .clone()
                    .filter(|thread| *thread != notification.caller.mri)
                    .or_else(|| {
                        one_to_one_thread(&inner.identity.object_id, &notification.caller.mri)
                    })
            }),
    };
    let mut layout = match &spec {
        Some(CallSpec::People { callees, .. }) if callees.len() == 1 => Layout::OneToOne,
        _ => Layout::Conference,
    };
    let peer_mri = match &spec {
        Some(CallSpec::People { callees, .. }) if callees.len() == 1 => {
            Some(callees[0].mri.clone())
        }
        _ => incoming_media
            .as_ref()
            .map(|(notification, _)| notification.caller.mri.clone()),
    };
    let mut layout_plan: OfferPlan;
    let mut direct_video_mid: Option<String> = None;
    let mut initial_share_mid: Option<String> = None;
    let mut initial_remote_audio_inactive = false;
    // An incoming group call's mixer offer: its video lines are negotiated once the receive
    // side exists, like an escalation's (offer, signaled lines, from the mixer).
    let mut group_offer: Option<(String, Vec<crate::sdp::SignaledLine>, bool)> = None;
    let mut sending_camera = false;
    let mut media_links: BTreeMap<String, String> = BTreeMap::new();

    let mut incoming_notification_chat: Option<(Option<String>, Option<String>)> = None;
    let conversation = match (spec, incoming_media) {
        (Some(spec), None) => {
            let direct_invite = spec.target().is_one_to_one() && !options.concurrent;
            let offer_started = Instant::now();
            let media = on_heap(|| {
                control.until_hangup(create_offer(
                    &current.peer,
                    &factory,
                    &track,
                    layout,
                    direct_invite.then_some(&current.gathered),
                ))
            })
            .await??;
            timeline.record(
                "offer created",
                format!("{} ms", offer_started.elapsed().as_millis()),
            );
            layout_plan = media.plan.clone();
            if layout == Layout::OneToOne {
                direct_video_mid = Some(CAMERA_MID.to_owned());
            }
            timeline.record(
                "setLocalDescription",
                format!("{} m-line(s) signaled", media.signaled.lines.len()),
            );
            timeline.record_sdp("local offer", &media.signaled.sdp);
            dump_sdp(options, "1-browser-offer.sdp", &media.browser_offer);
            dump_sdp(options, "2-teams-offer.sdp", &media.signaled.sdp);
            let target = spec.target();
            let invitation = Invitation {
                from: &participant,
                offer_sdp: &media.signaled.sdp,
                media_leg_id: &media_leg_id,
                callbacks: &links,
                target: &target,
                modalities: &media.modalities,
                direct: !options.concurrent,
            };
            let threadless = invitation.is_direct();
            let conversation = match &target {
                InviteTarget::Meeting(meeting) => {
                    let subscribed = on_heap(|| {
                        control.until_hangup(signaling.subscribe_meeting(
                            &participant,
                            &links,
                            meeting,
                        ))
                    })
                    .await??;
                    let join = Box::pin(signaling.join_meeting(&subscribed, &invitation, prepared));
                    if prepared {
                        // A join cut off half way would stay in the meeting: finish it, then leave.
                        timeout(SETUP_STEP_TIMEOUT, join).await.map_err(|_| {
                            Error::Signaling("Teams did not answer in time".into())
                        })??
                    } else {
                        setup_step(control, join).await?
                    }
                }
                _ => {
                    on_heap(|| setup_step(control, signaling.create_conversation(&invitation)))
                        .await?
                }
            };
            // People and the Echo test call share outgoing ringback while connecting.
            if spec.is_people() || matches!(spec, CallSpec::Echo) {
                control.send(CallUpdate::Progress(Progress::Calling));
            }
            if let Some(audio) = live.audio.as_ref().filter(|_| !prepared) {
                audio.open_playout();
            }
            if spec.is_people() {
                if threadless {
                    outgoing_limit = DIRECT_OUTGOING_TIMEOUT;
                }
                outgoing_deadline = Some(Instant::now() + outgoing_limit);
            }
            if let Err(error) = local_video.set_lines(media.video.clone()) {
                timeline.record("video lines not attached", error.to_string());
            }
            offered = Some(media);
            live.remote = Some(RemoteCall {
                signaling: signaling.clone(),
                conversation: conversation.clone(),
                participant: participant.clone(),
                threadless,
            });
            conversation
        }
        (None, Some((notification, attached))) => {
            // One-to-one pushes can carry the caller's MRI as groupChat.threadId; keep that out
            // of meeting_chat so people_thread still resolves the 1:1 thread cleanly.
            let notification_thread = notification.thread_id.clone().filter(|thread| {
                notification.is_multi_party || thread.trim() != notification.caller.mri
            });
            incoming_notification_chat =
                Some((notification_thread, notification.message_id.clone()));
            let teams_offer = attached
                .offer_sdp
                .clone()
                .ok_or_else(|| Error::Signaling("attach answer without an offer".into()))?;
            let conversation = attached
                .conversation
                .clone()
                .ok_or_else(|| Error::Signaling("attach answer without a conversation".into()))?;
            live.remote = Some(RemoteCall {
                signaling: signaling.clone(),
                conversation: conversation.clone(),
                participant: participant.clone(),
                threadless: notification.thread_id.is_none(),
            });
            let one_to_one = !attached.from_mixer && !notification.is_multi_party;
            layout = if one_to_one {
                Layout::OneToOne
            } else {
                Layout::Conference
            };
            let camera_track = local_video.camera_track();
            let video_answer = match accept_mode {
                AcceptMode::Video if local_video.is_available() => AnswerVideo::Send(&camera_track),
                _ => AnswerVideo::Receive,
            };
            dump_sdp(options, "3-teams-offer.sdp", &teams_offer);
            // A group call's mixer offer is answered like an escalation's: every video mid stays
            // (gallery, screen share). Rejecting them stops their transceivers for good, so no
            // later renegotiation brings cameras or a shared screen back.
            let answered = on_heap(|| {
                answer_offer_with(
                    &current.peer,
                    Some(&track),
                    &teams_offer,
                    None,
                    video_answer,
                    None,
                    None,
                    false,
                    one_to_one.then_some(&current.gathered),
                    !one_to_one,
                    !one_to_one && attached.from_mixer,
                    false,
                )
            })
            .await?;
            layout_plan = answered.remote.plan();
            // The direct camera and share routing is one-to-one only; a group call routes its
            // video through the slot table that negotiate_video_lines builds.
            initial_remote_audio_inactive = is_audio_inactive(&teams_offer);
            if one_to_one {
                direct_video_mid = answered.camera_mid.clone();
                initial_share_mid = answered.receiving_share_mid.clone();
            } else {
                group_offer = Some((
                    answered.offer_sdp.clone(),
                    answered.remote.lines.clone(),
                    attached.from_mixer,
                ));
            }
            timeline.record(
                "setRemoteDescription",
                format!(
                    "offer applied, {} signaled line(s)",
                    answered.remote.lines.len()
                ),
            );
            if one_to_one {
                timeline.record("ice gathered", current.gathered.summary());
            }
            timeline.record_sdp("remote offer", &teams_offer);
            timeline.record_sdp("local answer", &answered.answer_sdp);
            dump_sdp(options, "4-teams-answer.sdp", &answered.answer_sdp);
            let acceptance_url = attached.links.get("acceptance").ok_or_else(|| {
                Error::Signaling("attach answer without an acceptance link".into())
            })?;
            let modalities = accepted_modalities(
                matches!(video_answer, AnswerVideo::Send(_)) && answered.camera_mid.is_some(),
            );
            // The socket used for attach can change while ringing or gathering ICE.
            links = inner.refresh_route(links.call_id());
            let answer = Answer {
                from: &participant,
                answer_sdp: &answered.answer_sdp,
                media_leg_id: &media_leg_id,
                callbacks: &links,
                modalities: &modalities,
            };
            let acknowledged =
                on_heap(|| setup_step(control, signaling.accept(acceptance_url, &answer))).await?;
            negotiator.answered_incoming(attached.from_mixer);
            remote_set = true;
            media_links.extend(attached.links.clone());
            media_links.extend(acknowledged);
            // A group call binds the camera and share lines like an escalation, so a camera
            // or a share started later finds its line; a one-to-one call binds the camera only
            // when it is sent.
            let lines = if one_to_one {
                match (video_answer, &answered.camera_mid) {
                    (AnswerVideo::Send(_), Some(mid)) => Some(
                        peer_transceiver(&current.peer, mid)
                            .map(|camera| VideoLines {
                                camera,
                                share: None,
                            })
                            .ok_or("no transceiver for the camera line"),
                    ),
                    _ => None,
                }
            } else {
                Some(
                    video_lines_from_answer(&current.peer, &answered)
                        .ok_or("no transceiver for the answered camera line"),
                )
            };
            match lines {
                Some(Ok(lines)) => match local_video.set_lines(lines) {
                    Ok(()) if matches!(video_answer, AnswerVideo::Send(_)) => {
                        // Acceptance can take seconds. Keep the preview choice unless
                        // another one arrived while we were answering the offer.
                        if let Some(background) = control.take_background()? {
                            apply_background(background, &local_video, control, timeline);
                        }
                        match local_video.start_camera(&camera_choice) {
                            Ok(()) => sending_camera = true,
                            Err(error) => control.send(CallUpdate::Notice(notice_with_detail(
                                CAMERA_START_NOTICE,
                                error,
                            ))),
                        }
                    }
                    Ok(()) => {}
                    Err(error) => timeline.record("video lines not attached", error.to_string()),
                },
                Some(Err(reason)) => timeline.record("video lines not attached", reason),
                None => {}
            }
            keep_alive_link = media_links.get("callLeg").cloned();
            remember_call_leg(live, keep_alive_link.as_deref());
            keep_alive_at = Some(Instant::now() + keep_alive_period(None));
            conversation
        }
        _ => {
            return Err(Error::Callback(
                "call plan without an offer or an invitation".into(),
            ));
        }
    };
    let remote = live.remote.clone().expect("remote call set above");
    if let Some(clicked) = clicked {
        let now = Box::pin(wait_for_click(control, &mut callbacks, clicked, timeline)).await?;
        start_camera = now.camera != CameraStart::Off;
        options.camera = now.choice;
        match now.camera {
            CameraStart::Running(camera) => control.hand_over_camera(camera),
            CameraStart::Preview(binding) => control.bind_preview_camera(binding),
            CameraStart::Off | CameraStart::Saved => {}
        }
        if let Some(quality) = control.waiting_video_quality() {
            local_video.set_video_quality(quality);
        }
        camera_choice = open_camera(
            inner,
            options,
            start_camera,
            accept_mode,
            &mut local_video,
            control,
            timeline,
        )?;
        if mic.pending() && control.unmute_waits() {
            mic = MicStart::opening(WarmMicrophone::start(&options.input));
        }
        if let Some(audio) = live.audio.as_ref() {
            audio.open_playout();
        }
    }
    live.broker_running.store(true, Ordering::SeqCst);
    live.broker = Some(tokio::spawn(poll_broker(
        signaling.clone(),
        conversation.clone(),
        live.broker_running.clone(),
    )));

    if mic.pending() {
        // Opens nothing yet. WebRTC clears a mute set in Windows on the selected device when the
        // track is enabled, so that has to be the user's device, not the default one.
        devices::select_input(&factory, &input);
    }
    let initial = MuteEffect::initial(is_meeting);
    let silence_waits = control.silence_waits(initial.muted);
    let mut muted = initial.muted;
    let mut server_mute_cleared = false;
    live.audio
        .as_ref()
        .expect("audio set above")
        .set_track_enabled(initial.track_enabled && !silence_waits);
    // The app knows how the call starts from `watch_urgent`. Told again here, it would count as a
    // mute by someone else.
    if prepared {
        let entered = on_heap(|| {
            setup_step(
                control,
                signaling.enter_prepared(&conversation, &participant, initial.endpoint_is_muted),
            )
        })
        .await;
        if matches!(entered, Err(Error::Signaling(_))) {
            live.entry_refused = Some((start_camera, options.camera.clone()));
        }
        entered?;
    } else {
        match on_heap(|| {
            setup_step(
                control,
                signaling.update_endpoint_state(
                    &conversation,
                    &participant,
                    initial.endpoint_is_muted,
                ),
            )
        })
        .await
        {
            Err(Error::Cancelled) => return Err(Error::Cancelled),
            Err(error) => timeline.record("updateEndpointState failed", error.to_string()),
            Ok(()) => {}
        }
    }

    // Only the menus need these lists, so they wait until the voice is signaled.
    refresh_cameras(control.updates(), options.video, timeline.clone());
    live.video_tasks.extend(watch_cameras(
        control.updates(),
        options.video,
        timeline.clone(),
    ));
    control.send(CallUpdate::SharePicker(current_share_picker()));
    refresh_share_sources(control.updates(), options.video, false);

    let mut stats_tick = interval(STATS_PERIOD);
    crate::voice_meter::SENT.restart();
    crate::voice_meter::RECEIVED.restart();
    let mut speaking_sources: Vec<u32> = Vec::new();
    let mut speaker_sources_seen = false;
    let hard_deadline = options.hard_limit.map(|limit| call_started + limit);
    let mut leave_at = hard_deadline;
    let mut reconnect_deadline: Option<Instant> = None;
    let mut next: Option<NextPeer> = None;
    let mut roster = Roster::for_self(own_mri.clone());
    let roster_report = RosterReport::default();
    if let Some(snapshot) = &conversation.roster {
        let (listed, total) = snapshot_counts(snapshot);
        let total = total.map_or_else(|| "?".to_owned(), |total| total.to_string());
        let partial = if snapshot_is_partial(snapshot) {
            ", partial: later updates may add people"
        } else {
            ""
        };
        timeline.record(
            "roster answer",
            format!("{listed} active listed of {total} in the meeting{partial}"),
        );
        if roster.apply_snapshot(snapshot) {
            let entries = roster.entries();
            timeline.record(
                "roster",
                format!(
                    "{} participant(s) from the conversation answer",
                    entries.len()
                ),
            );
            control.send(CallUpdate::Roster(entries));
        }
    }
    let mut lobby = false;
    let mut capability = MeetingCapability::default();
    let mut previous_packets = 0u64;
    let mut ticks = 0u32;
    let mut host_cpu = std::collections::HashMap::new();
    let mut segmentation_model: Option<&'static str> = None;
    let mut health_sampler = HealthSampler::default();
    let out_level = StreamLevels::default();
    let in_level = StreamLevels::default();
    let tick_out_level = StreamLevels::default();
    let tick_in_level = StreamLevels::default();
    let mut quality_tracker = QualityTracker::default();
    let mut second = 0u32;
    let echo_thread = thread_id;
    let mut video = VideoReceive::new(own_mri.clone(), VideoRouter::default()).with_own_endpoint(
        participant.endpoint_id.clone(),
        participant.participant_id.clone(),
    );
    if let (Some(mid), Some(mri)) = (&direct_video_mid, &peer_mri) {
        video.router().set(mid, Some(VideoKey::Person(mri.clone())));
    }
    if let Some(mid) = &initial_share_mid {
        video.router().set(mid, Some(VideoKey::Screen));
        control.send(CallUpdate::ScreenShare(peer_mri.clone()));
    }
    if let Some((offer_sdp, lines, from_mixer)) = &group_offer {
        negotiate_video_lines(
            &mut video,
            &signaling,
            control,
            timeline,
            offer_sdp,
            lines,
            *from_mixer,
            &media_links,
            &roster,
        );
    }
    if sending_camera {
        control.send(CallUpdate::Camera(true));
    }
    let mut software_audio: Option<SoftwareAudio> = None;
    let mut share_sound_wanted = false;
    let mut audio_disabled = false;
    let mut remote_audio: Option<RtcAudioTrack> = None;
    // Music mode opens its own capture once the device is open, see `settle_microphone`.
    if !mic.pending() {
        sync_software_audio(
            &factory,
            options,
            &input,
            muted,
            false,
            None,
            &current.peer,
            &track,
            software_wanted(
                mic_settings,
                share_sound_wanted,
                &local_video,
                live.audio.as_ref(),
            ),
            false,
            &mut software_audio,
            control,
            timeline,
        );
    }
    let mut own_hand: Option<String> = None;
    let mut depacketizer = Depacketizer::default();
    let mut caption_flow = CaptionFlow::default();
    let mut caption_deadline: Option<Instant> = None;
    let mut recording_flow = CaptionFlow::default();
    let mut recording_deadline: Option<Instant> = None;
    let mut recording_plan = RecordingPlan::default();
    let mut recording_audio_only = false;
    let mut recording_status = RecordingStatus::default();
    let meeting_timer = crate::meeting_timer::MeetingTimerWatcher::default();
    let mut bot_pending = false;
    let mut consent = ConsentGate::default();
    let mut room_watcher = RoomWatcher::default();
    let mut main_meeting_sent = false;
    let mut local_hold = false;
    let mut remote_hold = false;
    let remote_audio_inactive = initial_remote_audio_inactive;
    let mut same_peer: Option<SamePeerOffer> = None;
    let mut send_requests = RequestFilter::default();
    let mut send_capabilities = SendCapabilityReporter::default();
    let mut bitrate_governor = BitrateGovernor::default();
    let mut same_peer_deadline: Option<Instant> = None;
    let mut same_peer_grace_until: Option<Instant> = None;
    let (mut meeting_chat, mut meeting_chat_post) = match incoming_notification_chat {
        Some((notification_thread, notification_message)) => {
            let (thread, message) = crate::signaling::merge_group_chat(
                conversation.chat_thread.as_deref(),
                conversation.chat_message_id.as_deref(),
                notification_thread.as_deref(),
                notification_message.as_deref(),
            );
            let post = thread
                .as_ref()
                .zip(message)
                .map(|(thread_id, message_id)| (thread_id.clone(), message_id));
            (thread, post)
        }
        None => {
            let post = conversation
                .chat_thread
                .as_ref()
                .zip(conversation.chat_message_id.as_ref())
                .map(|(thread_id, message_id)| (thread_id.clone(), message_id.clone()));
            (conversation.chat_thread.clone(), post)
        }
    };
    if let Some(thread) = &meeting_chat {
        control.send(CallUpdate::MeetingChat(thread.clone()));
    }
    if let Some((thread_id, message_id)) = &meeting_chat_post {
        control.send(CallUpdate::MeetingChatPost {
            thread_id: thread_id.clone(),
            message_id: message_id.clone(),
        });
    }
    if let Some(target) = &meeting_target {
        control.send(CallUpdate::MeetingTenant(target.tenant_id.clone()));
    }
    if meeting_chat.is_none() {
        meeting_chat = people_thread;
        meeting_chat_post = None;
    }
    // A failed setup preview leaves the button off, so the video call queues nothing.
    let mut start_camera_pending =
        queued_camera_holds(start_camera, local_video.camera_previewing());
    let mut share_pending: Option<ShareSource> = None;
    let mut portal_pending: Option<ShareKind> = None;
    let mut glare_resend: Option<GlareResend> = None;
    let mut deferred_changes: Vec<Change> = Vec::new();
    let mut remote_direct_share: Option<String> = initial_share_mid.clone();
    let mut sent_replacement: Option<Replacement> = None;
    let (echo_add_tx, mut echo_add_rx) = mpsc::unbounded_channel::<Result<()>>();
    let mut echo_add_pending = false;
    let (joined_shares_tx, joined_shares) = mpsc::unbounded_channel();

    let share_takeover = ShareTakeover::new(roster.other_screen_sharers(
        &own_mri,
        &participant.endpoint_id,
        &participant.participant_id,
    ));
    let mut drive_state = Box::new(DriveState {
        _device_watcher,
        own_mri,
        links,
        participant,
        callbacks,
        grant,
        factory,
        input,
        output,
        device_lists,
        applied_input,
        applied_output,
        device_changes,
        device_debounce,
        mic_settings,
        track,
        mic,
        remote_audio_received: false,
        local_video,
        camera_choice,
        media_description_request,
        description_outcomes,
        description_resend: DescriptionResend::default(),
        current,
        signaling,
        media_leg_id,
        offered,
        negotiator,
        remote_set,
        keep_alive_link,
        keep_alive_seconds,
        keep_alive_at,
        outgoing_deadline,
        is_meeting,
        is_echo,
        echo_watch,
        callee_gate,
        meeting_target,
        layout,
        peer_mri,
        layout_plan,
        direct_video_mid,
        media_links,
        remote,
        muted,
        server_mute_cleared,
        stats_tick,
        speaking_sources,
        speaker_sources_seen,
        hard_deadline,
        leave_at,
        restart_requested: false,
        restart_attempted: false,
        restart_at: None,
        reconnect_deadline,
        next,
        roster,
        roster_report,
        lobby,
        capability,
        previous_packets,
        ticks,
        follow_streams_from_tick: 0,
        host_cpu,
        segmentation_model,
        health_sampler,
        video_receive_log: Default::default(),
        out_level,
        in_level,
        tick_out_level,
        speaking_while_muted: Default::default(),
        tick_in_level,
        quality_tracker,
        second,
        echo_thread,
        video,
        software_audio,
        share_sound_wanted,
        shown_share_paused: false,
        audio_disabled,
        remote_audio,
        own_hand,
        depacketizer,
        together_messages: 0,
        seat_plan: SeatPlan::default(),
        caption_flow,
        caption_deadline,
        recording_flow,
        recording_deadline,
        recording_plan,
        recording_audio_only,
        spoken_language: None,
        recording_status,
        capture_notice: Default::default(),
        meeting_timer,
        interpretation: Interpretation::default(),
        green_room: GreenRoom::default(),
        group_request: None,
        rename_request: None,
        bot_pending,
        admit_notices: AdmitNotices::default(),
        consent,
        room_watcher,
        main_meeting_sent,
        local_hold,
        switch_held: false,
        meeting_hold: MeetingHold::default(),
        hold_requested: None,
        shown_hold: HoldState::from_flags(local_hold, remote_hold),
        camera_stop_untold: false,
        remote_hold,
        remote_audio_inactive,
        same_peer,
        send_requests,
        send_capabilities,
        bitrate_governor,
        voice_bitrate: VoiceBitrate::default(),
        last_bitrate_cap_error: None,
        same_peer_deadline,
        same_peer_grace_until,
        meeting_chat,
        meeting_chat_post,
        start_camera_pending,
        share_pending,
        portal_pending,
        glare_resend,
        share_stop_dispatch_retry: None,
        share_carry: ShareCarry::Idle,
        share_takeover,
        deferred_changes,
        remote_direct_share,
        content_share: None,
        announced_shares: AnnouncedShares::default(),
        own_board: None,
        joined_shares_tx,
        joined_shares,
        sent_replacement,
        merge_pending: false,
        echo_add_tx,
        echo_add_rx,
        echo_add_pending,
    });
    if let Some(roster) = conversation.roster.as_ref() {
        super::signaling_loop::follow_interpretation(&mut drive_state, control, roster);
        super::signaling_loop::follow_green_room(&mut drive_state, control, roster);
    }
    if let Some(meeting_state) = conversation.meeting_state.as_ref() {
        super::signaling_loop::apply_conversation_update(
            &mut drive_state,
            live,
            control,
            timeline,
            meeting_state,
        );
        let status = &drive_state.recording_status;
        timeline.record(
            "meeting state from the conversation answer",
            format!(
                "consent required: {}, recording: {}, transcribing: {}",
                status.consent_required(),
                status.active(),
                status.transcribing()
            ),
        );
    }
    super::announced_shares::follow(&mut drive_state, options, live, control, timeline);
    if let Some(link) = drive_state.media_links.get("replacement") {
        let replacement = Replacement::of_call(link.clone());
        drive_state.sent_replacement = Some(replacement.clone());
        control.send(CallUpdate::ReplacementLink(replacement));
    }
    Ok(drive_state)
}

#[cfg(test)]
mod meeting_hold_tests {
    use super::{Change, MeetingHold};

    #[test]
    fn switching_away_again_before_resume_is_answered_keeps_the_microphone_closed() {
        let mut hold = MeetingHold::default();
        hold.requested = Some(true);
        assert_eq!(hold.take_offer(), Some(true));
        hold.requested = Some(false);
        assert!(!hold.answered(true));
        assert_eq!(hold.take_offer(), Some(false));
        hold.requested = Some(true);
        assert!(!hold.answered(false));
        assert_eq!(hold.take_offer(), Some(true));
        assert!(!hold.answered(true));
        hold.requested = Some(false);
        assert_eq!(hold.take_offer(), Some(false));
        assert!(hold.answered(false));
        assert_eq!(hold.take_offer(), None);
    }

    #[test]
    fn repeated_holds_preserve_a_queued_camera_start_but_not_an_off_camera() {
        for (sending, queued) in [(false, true), (true, false), (false, false)] {
            let mut hold = MeetingHold::default();
            let mut pending = queued;
            hold.park_camera(sending, &mut pending);
            assert!(!pending);
            hold.park_camera(false, &mut pending);
            assert_eq!(hold.resume_camera, sending || queued);
        }
    }

    #[test]
    fn failed_replacement_retries_the_latest_request_on_the_surviving_peer() {
        for held in [true, false] {
            for newer in [None, Some(!held)] {
                let mut hold = MeetingHold::default();
                hold.answered(!held);
                hold.requested = Some(held);
                assert_eq!(hold.take_offer(), Some(held));
                hold.requested = newer;
                let change = if held { Change::hold() } else { Change::Resume };
                assert!(hold.superseded(&change));
                // No on_new_peer() on timeout. Even a reversal matching the last
                // confirmed state needs a new offer to settle uncertain delivery.
                assert_eq!(hold.take_offer(), Some(newer.unwrap_or(held)));
            }
        }
    }

    #[test]
    fn superseded_resume_survives_replacement_unless_a_newer_hold_wins() {
        for newer in [None, Some(true)] {
            let mut hold = MeetingHold::default();
            hold.answered(true);
            hold.requested = Some(false);
            assert_eq!(hold.take_offer(), Some(false));
            hold.requested = newer;
            assert!(hold.superseded(&Change::Resume));
            hold.on_new_peer();
            assert_eq!(hold.take_offer(), Some(newer.unwrap_or(false)));
        }
    }

    #[test]
    fn queued_resume_needs_a_fresh_answer_after_peer_replacement() {
        let mut hold = MeetingHold::default();
        hold.answered(true);
        hold.requested = Some(false);
        hold.on_new_peer();
        assert_eq!(hold.take_offer(), Some(false));
        assert!(hold.answered(false));
    }

    #[test]
    fn failed_speaker_start_restores_mixer_hold_until_an_explicit_resume() {
        let mut hold = MeetingHold::default();
        hold.answered(true);
        hold.request(false);
        assert_eq!(hold.take_offer(), Some(false));
        assert!(hold.answered(false));
        hold.resume_failed();
        assert_eq!(hold.take_offer(), Some(true));
        assert!(!hold.answered(true));
        assert_eq!(hold.take_offer(), None);
        hold.request(false);
        assert_eq!(hold.take_offer(), Some(false));
        assert!(hold.answered(false));
        assert_eq!(hold.take_offer(), None);
    }

    #[test]
    fn replacement_requeues_the_last_attempt_without_renewing_retries() {
        for held in [true, false] {
            for promoted in [true, false] {
                let mut hold = MeetingHold::default();
                let change = if held { Change::hold() } else { Change::Resume };
                hold.answered(!held);
                hold.request(held);
                assert_eq!(hold.take_offer(), Some(held));
                for _ in 0..2 {
                    assert!(hold.answer_missing(&change));
                    assert_eq!(hold.take_offer(), Some(held));
                }
                assert!(hold.superseded(&change));
                if promoted {
                    hold.on_new_peer();
                }
                assert_eq!(hold.take_offer(), Some(held));
                assert!(!hold.answer_missing(&change));
                assert_eq!(hold.take_offer(), None);
            }
        }
    }

    #[test]
    fn unanswered_hold_and_resume_retry_twice_then_allow_a_fresh_request() {
        for held in [true, false] {
            let mut hold = MeetingHold::default();
            let change = if held { Change::hold() } else { Change::Resume };
            hold.answered(!held);
            hold.request(held);
            assert_eq!(hold.take_offer(), Some(held));
            for _ in 0..2 {
                assert!(hold.answer_missing(&change));
                assert_eq!(hold.take_offer(), Some(held));
            }
            assert!(!hold.answer_missing(&change));
            assert_eq!(hold.requested, None);
            assert!(hold.uncertain);
            hold.request(held);
            assert_eq!(hold.take_offer(), Some(held));
            assert!(hold.answer_missing(&change));
            assert_eq!(hold.take_offer(), Some(held));
            assert_eq!(hold.answered(held), !held);
            assert!(!hold.uncertain);
        }
    }

    #[test]
    fn glare_and_lost_answers_share_one_retry_limit() {
        let mut hold = MeetingHold::default();
        hold.answered(true);
        hold.requested = Some(false);
        assert_eq!(hold.take_offer(), Some(false));
        hold.rolled_back_for_glare(&Change::Resume);
        assert!(hold.retry_glare(&Change::Resume));
        assert!(hold.answer_missing(&Change::Resume));
        assert_eq!(hold.take_offer(), Some(false));
        assert!(!hold.retry_glare(&Change::Resume));
    }

    #[test]
    fn rejected_glare_retry_cannot_rule_out_a_late_resume_answer() {
        let mut hold = MeetingHold::default();
        hold.answered(true);
        hold.requested = Some(false);
        assert_eq!(hold.take_offer(), Some(false));
        hold.rolled_back_for_glare(&Change::Resume);
        // The late answer is acknowledged without applying it to the peer.
        assert!(hold.retry_glare(&Change::Resume));
        // A definite rejection of the retry does not confirm the mixer state.
        hold.requested = Some(true);
        assert_eq!(hold.take_offer(), Some(true));
        assert!(!hold.answered(true));
        hold.requested = Some(true);
        assert_eq!(hold.take_offer(), None);
    }

    #[test]
    fn lost_resume_answer_requires_a_fresh_hold_even_when_already_parked() {
        let mut hold = MeetingHold::default();
        assert!(!hold.answered(true));
        hold.requested = Some(false);
        assert_eq!(hold.take_offer(), Some(false));
        hold.requested = Some(true);
        hold.answer_missing(&Change::Resume);
        assert_eq!(hold.take_offer(), Some(true));
        // Even a rejection of the new Hold cannot resolve the previous Resume.
        hold.requested = Some(false);
        assert_eq!(hold.take_offer(), Some(false));
        assert!(hold.answered(false));
        hold.requested = Some(false);
        assert_eq!(hold.take_offer(), None);
    }

    #[test]
    fn a_lost_hold_answer_needs_a_resume_offer_but_a_rejected_hold_does_not() {
        let mut hold = MeetingHold::default();
        hold.requested = Some(false);
        assert_eq!(hold.take_offer(), None);
        hold.answer_missing(&Change::hold());
        hold.requested = Some(false);
        assert_eq!(hold.take_offer(), Some(false));
        hold.on_new_peer();
        assert_eq!(hold.take_offer(), Some(true));
    }
}
