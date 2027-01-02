mod announced_shares;
mod audio_switch;
mod bots;
mod commands;
mod consent;
#[cfg(test)]
#[path = "tests/consent_drive.rs"]
mod consent_drive;
mod description_resend;
mod escalation;
mod followed_streams;
#[cfg(test)]
#[path = "tests/followed_streams_loopback.rs"]
mod followed_streams_loopback;
pub(crate) mod media_ticks;
mod mic_start;
mod own_board;
mod peer_sdp;
pub mod prejoin;
mod prepared;
mod recovery;
#[cfg(test)]
#[path = "tests/recovery_drive.rs"]
mod recovery_drive;
#[cfg(test)]
#[path = "tests/screen_loopback.rs"]
mod screen_loopback;
mod setup;
mod share_carry;
mod share_end;
mod share_takeover;
mod signaling_loop;
mod stats;
mod teardown;

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::Duration;

use self::consent::ConsentGate;
use self::description_resend::{
    DescriptionOutcome, DescriptionRequests, DescriptionResend, follow_description_link,
    on_description_outcome, resend_refused_descriptions,
};
pub(crate) use self::prepared::ClickWait;
pub use self::prepared::{Click, PreparedCall};
use self::share_carry::{
    ShareCarry, carry_share_to_own_line, share_carry_failed, stop_carried_share,
};
use self::share_end::{ShareEnd, end_share, settle_ended_share, sync_share_software_audio};
use self::share_takeover::{ShareStolenReason, ShareTakeover};
use self::{audio_switch::*, bots::*, escalation::*, peer_sdp::*, stats::*, teardown::*};

use chatsvc::TrouterCallback;
use futures_util::StreamExt;
use libwebrtc::audio_stream::native::NativeAudioStream;
use libwebrtc::data_channel::{DataChannel, DataChannelInit};
use libwebrtc::prelude::*;
use libwebrtc::rtp_transceiver::{RtpTransceiver, RtpTransceiverDirection, RtpTransceiverInit};
use libwebrtc::session_description::{SdpType, SessionDescription};
use libwebrtc::stats::RtcStats;
use session::Session;
use tokio::sync::{Mutex, mpsc};
use tokio::task::JoinHandle;
use tokio::time::{Instant, interval, sleep_until, timeout};

use crate::active_speakers;
use crate::audio::{SAMPLE_RATE, rms, tone_ratio, write_wav};
use crate::audio_io::{AudioMode, AudioSetup};
use crate::background::{BackgroundChoice, BackgroundPicture};
use crate::breakout::{self, RoomWatcher};
use crate::breakout_rooms;
use crate::callee_gate::{CalleeGate, EchoWatch, roster_has_callee};
use crate::camera::{
    CAMERA_SETTLE, CAMERA_WATCH_PERIOD, CameraDevice, CameraHotplug, list_cameras,
};
use crate::candidates::{
    CandidateKey, SdpKind, candidate_dedup_key, default_route_addresses, is_udp_relay,
    negotiated_setup, with_candidates,
};
use crate::captions::{
    BotAction, CAPTIONS_DATA_ID, CaptionEntry, CaptionFlow, CaptionState, CaptionStep,
    parse_caption_message, parse_language_detections,
};
use crate::control::{CallCommand, CallControl, CallUpdate, Progress};
use crate::data_channel::{Depacketizer, packetize};
use crate::device_watch::{self, Debounce};
use crate::devices::{self, AppliedDevice, AudioDevice, DeviceChoice, Flow, Reselect};
use crate::diagnostics::{CallDiagnostics, StatsSample};
use crate::end::EndKind;
use crate::engine::{CallEngine, EngineConfig, Inner};
use crate::error::{Error, Result};
use crate::green_room::GreenRoom;
use crate::health::{
    CallHealth, HealthCounters, HealthSampler, QualityTracker, TransportDetails, health_from_stats,
};
use crate::hold::{
    HoldState, INACTIVE, MediaLine, ShareModality, accepted_modalities, direction_of,
    is_audio_inactive, is_hold, keep_audio_running, keep_media_running, offer_modalities,
    offer_sends_video, reject_line, rewrite_directions, stop_sending_on,
};
use crate::interpretation::{GroupRequest, Interpretation};
use crate::meeting_options::{self, OptionWrite};
use crate::meeting_timer::{self, TimerStatusOutcome};
use crate::mic_processing::MicSettings;
use crate::mute::{MuteCommand, MuteEffect, sync_server_mute};
use crate::notices::{
    ADMIT_ALL_FAILED_NOTICE, ADMIT_FAILED_NOTICE, APP_SHARE_FAILED_NOTICE,
    ATTENDEE_SETTINGS_FAILED_NOTICE, BACKGROUND_IMAGE_FAILED_NOTICE, CALL_TRANSFERRED_NOTICE,
    CAMERA_EFFECTS_FAILED_NOTICE, CAMERA_RESTART_NOTICE, CAMERA_SETTING_FAILED_NOTICE,
    CAMERA_START_NOTICE, CAPTION_LANGUAGE_FAILED_NOTICE, CAPTIONS_JOIN_FAILED_NOTICE,
    CAPTIONS_START_FAILED_NOTICE, CHANGE_ROLE_FAILED_NOTICE, CHANGE_RUNNING_NOTICE,
    CONFIRM_RECORDING_FAILED_NOTICE, CONSENT_FIRST_NOTICE, DENY_FAILED_NOTICE,
    ECHO_TEST_FAILED_NOTICE, FACILITATOR_FAILED_NOTICE, HOLD_CHANGE_FAILED_NOTICE,
    HOLD_FAILED_NOTICE, INVITE_PERSON_FAILED_NOTICE, LISTEN_TO_FAILED_NOTICE,
    LOWER_ALL_HANDS_FAILED_NOTICE, LOWER_HAND_FAILED_NOTICE, LOWER_THAT_HAND_FAILED_NOTICE,
    MANAGE_ROOMS_FAILED_NOTICE, MEETING_LOCK_FAILED_NOTICE, MEETING_TIMER_FAILED_NOTICE,
    MIC_SETTING_FAILED_NOTICE, MUTE_ALL_FAILED_NOTICE, MUTE_PARTICIPANT_FAILED_NOTICE,
    MUTED_BY_SOMEONE_NOTICE, NOT_CONNECTED_FOR_VIDEO, ON_HOLD_NOTICE, RAISE_HAND_FAILED_NOTICE,
    REACTION_FAILED_NOTICE, RECORDING_JOIN_FAILED_NOTICE, RECORDING_NOT_STARTED_NOTICE,
    RECORDING_START_FAILED_NOTICE, RECORDING_STOP_FAILED_NOTICE, REMOVE_PARTICIPANT_FAILED_NOTICE,
    RENAME_FAILED_NOTICE, RESUME_FAILED_NOTICE, SHARE_QUEUED_NOTICE, SHARE_REFUSED_NOTICE,
    SHARE_STOPPED_GROUP_CALL_NOTICE, SHARING_START_NOTICE, SPEAKING_WHILE_MUTED_NOTICE,
    SPOTLIGHT_FAILED_NOTICE, START_MEETING_FAILED_NOTICE, STOP_SPOTLIGHT_FAILED_NOTICE,
    STOP_TOGETHER_FOR_ALL_FAILED_NOTICE, TOGETHER_FOR_ALL_FAILED_NOTICE,
    TRANSFER_CALL_FAILED_NOTICE, TRANSFER_FAILED_NOTICE, TRANSFER_NOT_ALLOWED_NOTICE,
    TRANSFERRING_NOTICE, VIDEO_FAILED_NOTICE, WHITEBOARD_OPEN_FAILED_NOTICE,
    WHITEBOARDS_MEETINGS_ONLY_NOTICE, notice_with_detail,
};
use crate::organizer::{
    Invitee, MeetingCapability, Modality, RenameRequest, StateStep, Target, modality_steps,
    rename_refused,
};
use crate::outcome::{embedded_end, failed_participant_count, outcome_summary};
use crate::push::CallNotification;
use crate::recording::{Consent, RecordingPlan, RecordingStatus};
use crate::relay::{DEFAULT_RELAY_HOST, RelayGrant};
use crate::renegotiation::{MediaAction, MediaNegotiator, MediaPath, RejectedOffer};
use crate::roster::{Roster, RosterReport, direct_roster};
use crate::screen::{
    ShareKind, SharePicker, ShareSource, current_share_picker, list_share_sources,
    share_sources_for_menu, share_thumbnails,
};
use crate::sdp::{
    LineRole, OfferPlan, RemoteOffer, SignaledOffer, stream_lines, to_browser_answer,
    to_teams_answer, to_teams_offer,
};
use crate::send_control::{BitrateGovernor, RequestFilter, parse_request};
use crate::signaling::{
    Answer, Attached, Callee, Conversation, DescriptionsAnswer, Invitation, InviteTarget,
    LeaveReason, MeetingTarget, NegotiationFailure, Participant, Signaling, TenantRouting,
    chat_group, ensure_echo_bot_thread, escalation_answer_body, one_to_one_thread,
    renegotiation_body,
};
use crate::software_audio::{SoftwareAudio, SoftwareAudioPlan};
use crate::state::{CallSignal, CallState};
use crate::timeline::{Timeline, TimelineEntry};
use crate::together::{
    SeatChange, SeatPlan, TOGETHER_BOT_MRI, TOGETHER_DATA_ID, TOGETHER_PANORAMA, TogetherNews,
    parse_together_message, seat_mapping_message, select_scene_message,
};
use crate::transfer::{Replacement, TransferEvent, TransferTarget};
use crate::trouter_events::{
    CallEnd, CallEvent, CallbackLinks, ProgressStatus, callback_tag, classify, decode_body,
    nested_links, object_keys,
};
use crate::video_frame::{VideoKey, VideoPicture};
use crate::video_layout::{
    CAMERA_MID, MediaDescription, SCREEN_STREAM, SHARE_MID, SendCapabilityReporter, SlotTable,
    VideoLines, VideoRouter, add_one_to_one_lines, add_share_line, add_video_lines, offer_plan,
    one_to_one_plan, prefer_h264_share_codecs,
};
use crate::video_receive::{
    ReceiveChange, SourceRequester, VideoCounters, VideoReceive, spawn_video_pump,
};
use crate::video_send::{LocalVideo, SendSource, VideoMode, line_sends};
use crate::voice_bitrate::VoiceBitrate;
use crate::whiteboard;

const END_CALLBACK_WAIT: Duration = Duration::from_secs(4);
const STATS_PERIOD: Duration = Duration::from_millis(200);
const TICKS_PER_SECOND: u32 = 5;
const PASSIVE_RECONNECT: Duration = Duration::from_secs(10);
const ICE_RECOVERY: Duration = Duration::from_secs(20);
const RECONNECT_WINDOW: Duration = PASSIVE_RECONNECT.saturating_add(ICE_RECOVERY);
const OUTGOING_TIMEOUT: Duration = Duration::from_secs(90);
const BROKER_IDLE_WAIT: Duration = Duration::from_millis(500);
const BROKER_RETRY_WAIT: Duration = Duration::from_secs(3);
const SETUP_STEP_TIMEOUT: Duration = Duration::from_secs(30);
const DIRECT_OUTGOING_TIMEOUT: Duration = Duration::from_secs(185);
const FAR_FUTURE: Duration = Duration::from_secs(60 * 60 * 24 * 365);
const DEFAULT_KEEP_ALIVE_SECONDS: u64 = 2700;
const MIN_KEEP_ALIVE_SECONDS: u64 = 60;
const KEEP_ALIVE_FRACTION: f64 = 0.9;
const MIC_STREAM: &str = "microphone";
const DATA_CHANNEL_LABEL: &str = "main-channel";
pub const DATA_CHANNEL_ENV: &str = "CALLING_DATA_CHANNEL";
const CAPTION_START_LIMIT: Duration = Duration::from_secs(40);
const SEND_CAPABILITIES_LABEL: &str = "POST applyChannelParameters";
const BLUR_TIMING_EVERY_TICKS: u32 = TICKS_PER_SECOND * 2;
const HEALTH_EVERY_TICKS: u32 = TICKS_PER_SECOND * crate::diagnostics::STATS_SAMPLE_SECONDS;
const VIDEO_RECEIVE_LOG_SECONDS: u32 = 30;
const BOT_PREFIX: &str = "28:";
const RECORDING_START_LIMIT: Duration = Duration::from_secs(40);
const SAME_PEER_ANSWER_LIMIT: Duration = Duration::from_secs(40);
/// Teams sometimes answers a few seconds after the soft limit; keep the local offer until this grace ends.
const SAME_PEER_LATE_GRACE: Duration = Duration::from_secs(15);
const GATHERING_LIMIT: Duration = Duration::from_secs(5);
const RELAY_SETTLE: Duration = Duration::from_millis(200);
const GATHERING_POLL: Duration = Duration::from_millis(50);
const NEXT_PEER_LIMIT: Duration = Duration::from_secs(40);
const GLARE_RESEND_LIMIT: Duration = Duration::from_secs(3);
const SHARE_STOP_RETRY_DELAY: Duration = Duration::from_secs(1);
const GLARE_CODE: i64 = 491;
const RETARGET_WAIT: Duration = Duration::from_secs(20);
const CAMERA_STREAM: &str = "camera";

#[derive(Debug, Clone)]
pub struct CallOptions {
    pub hold_after_connected: Option<Duration>,
    pub hard_limit: Option<Duration>,
    pub reconnect_window: Duration,
    pub audio: AudioMode,
    pub video: VideoMode,
    pub camera: DeviceChoice,
    pub tone_hz: f32,
    pub input: DeviceChoice,
    pub output: DeviceChoice,
    pub relay_host: String,
    pub routing: TenantRouting,
    pub record_remote: bool,
    pub wav_path: Option<PathBuf>,
    pub sdp_dump_dir: Option<PathBuf>,
    pub trace: bool,
    pub data_channel: bool,
    pub concurrent: bool,
    pub start_camera: bool,
    pub mic: MicSettings,
}

impl Default for CallOptions {
    fn default() -> Self {
        CallOptions {
            hold_after_connected: None,
            hard_limit: None,
            reconnect_window: RECONNECT_WINDOW,
            audio: AudioMode::from_env(),
            video: VideoMode::from_env(),
            camera: DeviceChoice::SystemDefault,
            tone_hz: 440.0,
            input: DeviceChoice::SystemDefault,
            output: DeviceChoice::SystemDefault,
            relay_host: DEFAULT_RELAY_HOST.to_owned(),
            routing: TenantRouting::default(),
            record_remote: false,
            wav_path: None,
            sdp_dump_dir: None,
            trace: std::env::var_os(crate::engine::TRACE_ENV).is_some(),
            data_channel: data_channel_from_env(),
            concurrent: false,
            start_camera: false,
            mic: MicSettings::default(),
        }
    }
}

#[derive(Debug, Clone, Default)]
pub struct AudioSecond {
    pub second: u32,
    pub packets: u64,
    pub bytes: u64,
    pub audio_level: f64,
    pub decoded_rms: f32,
    pub tone_ratio: f32,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct VideoReport {
    pub inbound_packets: u64,
    pub inbound_frames_decoded: u64,
    pub inbound_width: u32,
    pub inbound_height: u32,
    pub frames_received: u64,
    pub frames_published: u64,
    pub outbound_packets: u64,
    pub outbound_frames_encoded: u64,
    pub outbound_width: u32,
    pub outbound_height: u32,
    pub remote_reports: u64,
    pub remote_round_trip_ms: f64,
}

#[derive(Debug, Clone, Default)]
pub struct CallReport {
    pub timeline: Vec<TimelineEntry>,
    pub ice_connected_ms: Option<u128>,
    pub peer_connected_ms: Option<u128>,
    pub selected_pair: Option<String>,
    pub tls_version: String,
    pub dtls_cipher: String,
    pub srtp_cipher: String,
    pub inbound_packets: u64,
    pub inbound_bytes: u64,
    pub outbound_packets: u64,
    pub video: VideoReport,
    pub own_streams: Vec<String>,
    pub seconds_with_inbound_audio: u32,
    pub seconds: Vec<AudioSecond>,
    pub end: Option<CallEnd>,
    pub left_cleanly: bool,
    pub recorded_samples: usize,
}

#[derive(Debug, Clone)]
pub enum CallSpec {
    Echo,
    People {
        callees: Vec<Callee>,
        thread_id: String,
    },
    Meeting(MeetingTarget),
}

impl CallSpec {
    fn target(&self) -> InviteTarget {
        match self {
            CallSpec::Echo => InviteTarget::Echo,
            CallSpec::People { callees, thread_id } => InviteTarget::People {
                callees: callees.clone(),
                thread_id: thread_id.clone(),
            },
            CallSpec::Meeting(meeting) => InviteTarget::Meeting(meeting.clone()),
        }
    }

    fn is_meeting(&self) -> bool {
        matches!(self, CallSpec::Meeting(_))
    }

    /// Its first offer goes to the mixer, which carries the captions on a data channel. A
    /// one-to-one call gets one when it moves there.
    fn starts_as_conference(&self) -> bool {
        match self {
            CallSpec::Echo => false,
            CallSpec::People { callees, .. } => callees.len() != 1,
            CallSpec::Meeting(_) => true,
        }
    }

    /// A call that rings someone. `People` without callees is a group chat's own room: it
    /// opens the room without inviting anyone, so there is no ringback and no unanswered
    /// timeout, like a meeting.
    fn is_people(&self) -> bool {
        matches!(self, CallSpec::People { callees, .. } if !callees.is_empty())
    }

    fn callee_count(&self) -> usize {
        match self {
            CallSpec::People { callees, .. } => callees.len(),
            CallSpec::Echo => 1,
            CallSpec::Meeting(_) => 0,
        }
    }
}

pub(crate) struct IncomingCall {
    pub callback_changes: tokio::sync::watch::Receiver<()>,
    pub accept: AcceptMode,
    pub notification: CallNotification,
    pub attached: Attached,
    pub links: CallbackLinks,
    pub participant: Participant,
    pub callbacks: mpsc::UnboundedReceiver<TrouterCallback>,
}

pub(crate) enum Plan {
    Outgoing(CallSpec),
    Incoming(Box<IncomingCall>),
}

fn data_channel_from_env() -> bool {
    !matches!(
        std::env::var(DATA_CHANNEL_ENV).ok().as_deref(),
        Some("0" | "off")
    )
}

pub fn keep_alive_period(seconds: Option<u64>) -> Duration {
    let seconds = seconds
        .unwrap_or(DEFAULT_KEEP_ALIVE_SECONDS)
        .max(MIN_KEEP_ALIVE_SECONDS);
    Duration::from_secs_f64(seconds as f64 * KEEP_ALIVE_FRACTION)
}

fn random_u32() -> u32 {
    let bytes = uuid::Uuid::new_v4().into_bytes();
    u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]) & 0x7fff_ffff
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Layout {
    Conference,
    OneToOne,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AcceptMode {
    Audio,
    Video,
}

fn remember_call_leg(live: &mut Live, url: Option<&str>) {
    let Some(url) = url.filter(|url| !url.is_empty()) else {
        return;
    };
    if !live.call_legs.iter().any(|known| known == url) {
        live.call_legs.push(url.to_owned());
    }
}

fn advance(state: &mut CallState, signal: CallSignal, control: &CallControl) -> bool {
    let next = state.next(signal, std::time::Instant::now());
    if next == *state {
        return false;
    }
    *state = next.clone();
    control.send(CallUpdate::State(next));
    true
}

const LOCAL_PUBLISH_STOP_TIMEOUT: Duration = Duration::from_secs(1);

/// Ends the call for the app first, so its window closes at once, then switches publishing off
/// (`publish_off`) before the engine leaves the call on the server. A slow publish-off is cut off
/// after a second, so the leave is not held up and the next call is not blocked.
pub(super) async fn leave_then(
    state: &mut CallState,
    control: &CallControl,
    timeline: &Timeline,
    publish_off: impl std::future::Future<Output = ()>,
) {
    advance(state, CallSignal::LocalLeave, control);
    if tokio::time::timeout(LOCAL_PUBLISH_STOP_TIMEOUT, publish_off)
        .await
        .is_err()
    {
        timeline.record(
            "updateMediaDescriptions",
            "publish-off timed out; leaving anyway",
        );
    }
}

/// Places the Echo test call on its own non-ringable Trouter instance; the app uses a shared engine instead.
pub async fn run_test_call(
    session: &Session,
    poll_session: &Session,
    options: CallOptions,
    control: CallControl,
) -> Result<CallReport> {
    let config = EngineConfig {
        ringable: false,
        personal: false,
        wait_for_background: false,
        routing: options.routing.clone(),
        relay_host: options.relay_host.clone(),
        trace: options.trace,
        dump_dir: None,
        instance: chatsvc::InstanceNames {
            global: "__testCallTrouter".into(),
            binding: "__testCallRealtime".into(),
            endpoint_storage_key: "__testCallEpid".into(),
        },
    };
    let (engine, _events) =
        CallEngine::start(session.clone(), poll_session.clone(), config).await?;
    let report = engine
        .run(Plan::Outgoing(CallSpec::Echo), options, control)
        .await;
    engine.stop().await;
    report
}

impl CallEngine {
    pub(crate) async fn run(
        &self,
        plan: Plan,
        mut options: CallOptions,
        mut control: CallControl,
    ) -> Result<CallReport> {
        let inner = self.inner.as_ref();
        let _page_stays = inner.hold_page();
        let _one_call_at_a_time = if options.concurrent {
            None
        } else {
            match control.until_hangup(inner.gate.lock()).await {
                Ok(guard) => Some(guard),
                Err(_) => {
                    control.finish();
                    if let Plan::Incoming(incoming) = &plan {
                        inner.unregister_route(incoming.links.call_id());
                        if let Some(call_leg) = incoming.attached.links.get("callLeg") {
                            let signaling = inner.signaling(Timeline::new(options.trace));
                            let _ = signaling.decline(call_leg).await;
                        }
                    }
                    stop_before_start(&control);
                    return Ok(CallReport::default());
                }
            }
        };
        // Not while waiting above: every call shares the microphone, so a mute there would silence
        // the call that still runs.
        let starts_muted = matches!(&plan, Plan::Outgoing(spec) if spec.is_meeting());
        control.watch_urgent(MuteEffect::initial(starts_muted).muted);
        let timeline = Timeline::new(options.trace);
        let stay_awake = crate::awake::StayAwake::new();
        timeline.record(
            "stay awake",
            if stay_awake.requested() {
                "asked to keep the system and display awake"
            } else {
                "not available"
            },
        );
        let mut report = CallReport::default();
        let mut state = CallState::Idle;
        advance(&mut state, CallSignal::Dial, &control);
        let mut live = Live::default();
        let recording = Arc::new(Mutex::new(Recording::default()));
        let prepared_meeting = match &plan {
            Plan::Outgoing(spec) if control.clicked.is_some() => Some(spec.clone()),
            _ => None,
        };
        let mut outcome = on_heap(|| {
            drive(
                inner,
                &options,
                &timeline,
                &recording,
                plan,
                &mut live,
                &mut control,
                &mut state,
                &mut report,
                #[cfg(test)]
                |_, _, _| {},
            )
        })
        .await;
        if let (Err(error), Some(spec), Some((start_camera, camera))) =
            (&outcome, prepared_meeting, live.entry_refused.take())
        {
            timeline.record("prepared join", format!("refused, joining anew: {error}"));
            let mut refused = std::mem::take(&mut live);
            refused.callbacks = None;
            let mut unused = CallReport::default();
            tear_down(refused, inner, &timeline, &mut unused, false).await;
            options.start_camera = start_camera;
            options.camera = camera;
            outcome = on_heap(|| {
                drive(
                    inner,
                    &options,
                    &timeline,
                    &recording,
                    Plan::Outgoing(spec),
                    &mut live,
                    &mut control,
                    &mut state,
                    &mut report,
                    #[cfg(test)]
                    |_, _, _| {},
                )
            })
            .await;
        }
        // Leaving can take seconds, and a call that failed early never used this camera.
        control.running_camera = None;
        control.clicked = None;
        let failure = match outcome {
            Ok(()) => None,
            Err(Error::Cancelled) => {
                advance(&mut state, CallSignal::LocalLeave, &control);
                None
            }
            Err(error)
                if accept_found_no_call(&error) && matches!(state, CallState::Connecting) =>
            {
                advance(&mut state, CallSignal::LocalLeave, &control);
                None
            }
            Err(error) => {
                advance(&mut state, CallSignal::Error(error.to_string()), &control);
                Some(error)
            }
        };
        dump_timeline(&options, &timeline, failure.as_ref());
        let cancelled = live.cancel_leave
            || matches!(
                &state,
                CallState::Ended {
                    reason: crate::state::EndReason::Cancelled
                }
            );
        if let Some(audio) = &live.audio {
            audio.set_track_enabled(false);
        }
        control.finish();
        tear_down(live, inner, &timeline, &mut report, cancelled).await;
        let recording = recording.lock().await;
        report.recorded_samples = recording.samples.len();
        report.timeline = timeline.entries();
        control.send(CallUpdate::Diagnostics(Box::new(CallDiagnostics::new(
            &report,
            timeline.sdp_summaries(),
        ))));
        if let Some(path) = &options.wav_path {
            write_wav(path, &recording.samples)
                .map_err(|error| Error::Webrtc(format!("wav: {error}")))?;
        }
        match failure {
            Some(error) => Err(error),
            None => Ok(report),
        }
    }
}

/// Ends a call that was stopped before it got the engine. It still ends with diagnostics,
/// like every call, so the app writes its report at once.
fn stop_before_start(control: &CallControl) {
    let mut state = CallState::Idle;
    advance(&mut state, CallSignal::Dial, control);
    advance(&mut state, CallSignal::LocalLeave, control);
    control.send(CallUpdate::Diagnostics(Box::new(CallDiagnostics::new(
        &CallReport::default(),
        Vec::new(),
    ))));
}

/// Teams answers 404 when the caller already hung up. While we are still connecting
/// that is a cancelled ring, not a failed call.
pub(super) fn accept_found_no_call(error: &Error) -> bool {
    let Error::Signaling(reason) = error else {
        return false;
    };
    let reason = reason.to_ascii_lowercase();
    reason.contains("post acceptance")
        && reason.contains("http 404")
        && reason.contains("does not exist")
}

async fn setup_step<T, E>(
    control: &mut CallControl,
    step: impl std::future::Future<Output = std::result::Result<T, E>>,
) -> Result<T>
where
    Error: From<E>,
{
    setup_step_within(control, SETUP_STEP_TIMEOUT, step).await
}

async fn setup_step_within<T, E>(
    control: &mut CallControl,
    limit: Duration,
    step: impl std::future::Future<Output = std::result::Result<T, E>>,
) -> Result<T>
where
    Error: From<E>,
{
    match control.until_hangup(timeout(limit, step)).await? {
        Ok(result) => Ok(result?),
        Err(_) => Err(Error::Signaling("Teams did not answer in time".into())),
    }
}

/// Runs a step of the call on the heap. An unoptimized build otherwise keeps room for every step
/// of `drive` on the stack at once, about 2 MB, all a thread has. `step` runs in a function of its
/// own, because even building the future costs its whole size there.
#[inline(never)]
pub(super) fn on_heap<F: Future>(step: impl FnOnce() -> F) -> std::pin::Pin<Box<F>> {
    Box::pin(step())
}

#[allow(clippy::too_many_arguments)]
async fn drive(
    inner: &Inner,
    options: &CallOptions,
    timeline: &Timeline,
    recording: &Arc<Mutex<Recording>>,
    plan: Plan,
    live: &mut Live,
    control: &mut CallControl,
    state: &mut CallState,
    report: &mut CallReport,
    #[cfg(test)] mut before_tick: impl FnMut(&mut setup::DriveState, &CallState, &mut CallControl)
    + Send,
) -> Result<()> {
    let mut resolved = options.clone();
    // A cloned watch receiver retains unread changes, including message loss
    // while ringing even when the callback address stayed the same.
    let (mut endpoints, attached_links) = match &plan {
        Plan::Incoming(incoming) => (
            incoming.callback_changes.clone(),
            Some(incoming.links.clone()),
        ),
        Plan::Outgoing(_) => (inner.callback_changes(), None),
    };
    let mut session =
        on_heap(|| setup::prepare(inner, &mut resolved, timeline, plan, live, control)).await?;
    let mut recovery = recovery::Recovery::default();
    // Acceptance may already use a newer address than attach.
    if attached_links.is_some_and(|links| links != session.links) {
        recovery.reconnect(session.is_meeting);
    }
    let mut media_probe = recovery::MediaProbe::default();
    let record_recovery = |detail: &'static str| {
        timeline.record("callback recovery", detail);
        inner.record_recovery(detail);
    };
    let options = &resolved;
    let mut working: Option<(&'static str, std::time::Instant)> = None;
    loop {
        let reconnecting = endpoints.has_changed().unwrap_or(false) || recovery.reconnecting;
        consent::settle(&mut session, live, control, timeline, reconnecting);
        #[cfg(test)]
        before_tick(&mut session, state, control);
        mic_start::settle_microphone(&mut session, options, live, control, state, timeline);
        commands::settle_share_pause(&mut session, control, timeline);
        commands::settle_direct_hold(&mut session, control);
        // After the lines above have silenced what the command asked for.
        control.command_done();
        match on_heap(|| {
            signaling_loop::promote_escalation(
                &mut session,
                inner,
                options,
                timeline,
                recording,
                live,
                control,
                state,
                report,
            )
        })
        .await?
        {
            setup::DriveStep::Stop => break,
            setup::DriveStep::Next => continue,
            setup::DriveStep::Stay => {}
        }
        recovery.observe_leg(session.keep_alive_link.as_deref());
        if session.meeting_hold.requested.is_some()
            && session.remote_set
            && session.same_peer.is_none()
            && session.glare_resend.is_none()
            && session.next.is_none()
            && !session.restart_requested
            && let setup::DriveStep::Stop = on_heap(|| {
                commands::sync_meeting_hold(&mut session, options, live, control, timeline, state)
            })
            .await
        {
            break;
        }
        if (session.hold_requested.is_some() || session.camera_stop_untold)
            && let setup::DriveStep::Stop =
                on_heap(|| commands::sync_direct_hold(&mut session, live, control, timeline, state))
                    .await
        {
            break;
        }
        if session.share_takeover.needs_hold_recheck()
            && session.layout == Layout::Conference
            && !(session.local_hold || session.hold_asked())
        {
            signaling_loop::reconcile_share_takeover(
                &mut session,
                options,
                live,
                control,
                timeline,
            );
        }
        let next_peer_deadline = session.next.as_ref().and_then(|pending| pending.deadline);
        let glare_at = session.glare_resend.as_ref().map(|resend| resend.at);
        let share_stop_retry_at = session
            .share_stop_dispatch_retry
            .filter(|deadline| *deadline > Instant::now());
        let remote_set = session.remote_set;
        let echo_add_pending = session.echo_add_pending;
        let device_deadline = session.device_debounce.deadline();
        let reconnect_deadline = session.reconnect_deadline;
        match (media_probe.interrupted(), reconnect_deadline.is_some()) {
            (false, true) => record_recovery("media disconnected, checking signalling"),
            (true, false) => record_recovery("media reconnected"),
            _ => {}
        }
        media_probe.observe(
            reconnect_deadline,
            options.reconnect_window,
            session.is_meeting,
            session.restart_requested,
            inner.probe_callback_socket(),
        );
        let retry_at = session.restart_at;
        let leave_at = session.leave_at;
        let same_peer_deadline = session.same_peer_deadline;
        let same_peer_grace_until = session.same_peer_grace_until;
        let outgoing_deadline = session.outgoing_deadline;
        let keep_alive_at = session.keep_alive_at;
        let share_carry_at = session.share_carry.deadline();
        let description_resend_at = session.description_resend.deadline();
        let restart_at = media_probe.restart_at(
            session.restart_requested,
            session.restart_attempted,
            Instant::now(),
        );
        let restart_ready = restart_at.is_some()
            && session.same_peer.is_none()
            && session.next.is_none()
            && session.glare_resend.is_none();
        record_slow_step(timeline, working.take());
        let wake = tokio::select! {
            outcome = media_probe.complete() => {
                record_recovery(match outcome {
                    chatsvc::Confirmed::Alive => "media interruption: socket answered",
                    chatsvc::Confirmed::Reconnected => "media interruption: socket reconnected",
                    chatsvc::Confirmed::Unconfirmed => "media interruption: socket unconfirmed",
                    chatsvc::Confirmed::Unsupported => "media interruption: socket check unavailable",
                });
                continue;
            }
            Some(callback) = session.callbacks.recv() => DriveWake::Callback(Incoming::Push(callback)),
            Ok(()) = endpoints.changed() => {
                recovery.reconnect(session.is_meeting);
                session.consent.forget_microphone();
                continue;
            }
            result = recovery.next() => {
                if endpoints.has_changed().unwrap_or(false) {
                    recovery.reconnect(session.is_meeting);
                    session.consent.forget_microphone();
                    continue;
                }
                let Some(mut result) = result else {
                    let links = inner.refresh_route(session.links.call_id());
                    record_recovery(if links == session.links {
                        "refreshing links, address unchanged"
                    } else {
                        "refreshing links, address changed"
                    });
                    own_board::move_to(&session, links.clone());
                    announced_shares::move_to(&mut session, links);
                    recovery.start(&session.remote, &session.links, session.keep_alive_link.clone());
                    continue;
                };
                if result.snapshot.as_ref().is_some_and(|body| {
                    session.roster.stale_snapshot(body) || session.roster.outdated_lobby_view(body)
                }) {
                    result.snapshot = None;
                }
                let Some(snapshot) = recovery.finish(result, record_recovery) else { continue };
                DriveWake::Callback(Incoming::Snapshot(snapshot))
            }
            Some(result) = session.echo_add_rx.recv(), if echo_add_pending => DriveWake::EchoAdd(result),
            Some(joined) = session.joined_shares.recv() => DriveWake::JoinedShare(joined),
            Some(outcome) = session.description_outcomes.recv() => DriveWake::DescriptionOutcome(outcome),
            Some(event) = session.current.events.recv() => DriveWake::Peer(event),
            Some(event) = next_peer_event(&mut session.next) => DriveWake::NextPeer(event),
            command = control.recv() => DriveWake::Command(command),
            _ = sleep_until(share_stop_retry_at.unwrap_or_else(far_future)), if share_stop_retry_at.is_some() => {
                continue;
            }
            opened = session.mic.opened() => DriveWake::MicrophoneOpened(opened),
            _ = session.stats_tick.tick(), if remote_set => DriveWake::Stats,
            Some(device_id) = session.device_changes.recv() => DriveWake::Device(device_id),
            _ = sleep_until(device_deadline.unwrap_or_else(far_future)), if device_deadline.is_some() => {
                DriveWake::DeviceSettle
            }
            _ = async {
                if let Some(at) = restart_at && at > Instant::now() {
                    sleep_until(at).await;
                }
            }, if restart_ready => DriveWake::RestartIce,
            _ = sleep_until(retry_at.unwrap_or_else(far_future)), if retry_at.is_some() => {
                DriveWake::RestartDue
            }
            _ = sleep_until(reconnect_deadline.unwrap_or_else(far_future)), if reconnect_deadline.is_some() => {
                DriveWake::Reconnect
            }
            _ = sleep_until(leave_at.unwrap_or_else(far_future)), if leave_at.is_some() => DriveWake::Leave,
            _ = sleep_until(next_peer_deadline.unwrap_or_else(far_future)), if next_peer_deadline.is_some() => {
                DriveWake::NextPeerTimeout
            }
            _ = sleep_until(glare_at.unwrap_or_else(far_future)), if glare_at.is_some() => DriveWake::Glare,
            _ = sleep_until(same_peer_deadline.unwrap_or_else(far_future)), if same_peer_deadline.is_some() => {
                DriveWake::SamePeerTimeout
            }
            _ = sleep_until(same_peer_grace_until.unwrap_or_else(far_future)), if same_peer_grace_until.is_some() => {
                DriveWake::SamePeerGrace
            }
            _ = sleep_until(outgoing_deadline.unwrap_or_else(far_future)), if outgoing_deadline.is_some() => {
                DriveWake::OutgoingTimeout
            }
            _ = sleep_until(keep_alive_at.unwrap_or_else(far_future)), if keep_alive_at.is_some() => {
                DriveWake::KeepAlive
            }
            _ = sleep_until(share_carry_at.unwrap_or_else(far_future)), if share_carry_at.is_some() => {
                DriveWake::ShareCarry
            }
            _ = sleep_until(description_resend_at.unwrap_or_else(far_future)), if description_resend_at.is_some() => {
                DriveWake::DescriptionResend
            }
        };
        working = Some((wake.name(), std::time::Instant::now()));
        let step = match wake {
            DriveWake::Callback(callback) => {
                on_heap(|| {
                    signaling_loop::on_callback(
                        &mut session,
                        inner,
                        options,
                        timeline,
                        recording,
                        live,
                        control,
                        state,
                        report,
                        callback,
                        &mut recovery,
                    )
                })
                .await?
            }
            DriveWake::EchoAdd(result) => {
                on_heap(|| {
                    signaling_loop::on_echo_add(
                        &mut session,
                        inner,
                        options,
                        timeline,
                        recording,
                        live,
                        control,
                        state,
                        report,
                        result,
                    )
                })
                .await?
            }
            DriveWake::JoinedShare(joined) => {
                announced_shares::on_joined(&mut session, options, live, control, timeline, joined);
                setup::DriveStep::Stay
            }
            DriveWake::Peer(event) => {
                on_heap(|| {
                    signaling_loop::on_peer_event(
                        &mut session,
                        inner,
                        options,
                        timeline,
                        recording,
                        live,
                        control,
                        state,
                        report,
                        event,
                    )
                })
                .await?
            }
            DriveWake::NextPeer(event) => {
                on_heap(|| {
                    signaling_loop::on_next_peer(
                        &mut session,
                        inner,
                        options,
                        timeline,
                        recording,
                        live,
                        control,
                        state,
                        report,
                        event,
                    )
                })
                .await?
            }
            DriveWake::Command(command) => {
                on_heap(|| {
                    commands::on_command(
                        &mut session,
                        inner,
                        options,
                        timeline,
                        recording,
                        live,
                        control,
                        state,
                        report,
                        command,
                    )
                })
                .await?
            }
            DriveWake::MicrophoneOpened(opened) => {
                session.mic.note_opened(&opened, timeline);
                setup::DriveStep::Stay
            }
            DriveWake::Stats => {
                on_heap(|| {
                    media_ticks::on_stats(
                        &mut session,
                        inner,
                        options,
                        timeline,
                        recording,
                        live,
                        control,
                        state,
                        report,
                    )
                })
                .await?
            }
            DriveWake::Device(device_id) => {
                on_heap(|| {
                    media_ticks::on_device(
                        &mut session,
                        inner,
                        options,
                        timeline,
                        recording,
                        live,
                        control,
                        state,
                        report,
                        device_id,
                    )
                })
                .await?
            }
            DriveWake::DeviceSettle => {
                on_heap(|| {
                    media_ticks::on_device_settle(
                        &mut session,
                        inner,
                        options,
                        timeline,
                        recording,
                        live,
                        control,
                        state,
                        report,
                    )
                })
                .await?
            }
            DriveWake::RestartIce => {
                // The live peer can recover before its Connected event wins select!.
                if session.current.connected() {
                    signaling_loop::original_recovered(&mut session, timeline, control, state);
                    continue;
                }
                // A reconnected endpoint may still be in the callback refresh debounce.
                // The ICE answer must go to the new socket, not the previous one.
                let links = inner.refresh_route(session.links.call_id());
                if links != session.links {
                    record_recovery("address changed before ICE restart");
                    own_board::move_to(&session, links.clone());
                    announced_shares::move_to(&mut session, links);
                }
                on_heap(|| {
                    media_ticks::restart_ice(
                        &mut session,
                        options,
                        inner,
                        live,
                        state,
                        control,
                        timeline,
                    )
                })
                .await
            }
            DriveWake::RestartDue => {
                session.restart_at = None;
                session.restart_requested = session.reconnect_deadline.is_some();
                if session.restart_requested {
                    timeline.record("ICE restart", "due, the peer is still not connected");
                }
                setup::DriveStep::Stay
            }
            DriveWake::Reconnect => {
                record_recovery("media recovery timed out");
                on_heap(|| {
                    media_ticks::on_reconnect_timeout(
                        &mut session,
                        inner,
                        options,
                        timeline,
                        recording,
                        live,
                        control,
                        state,
                        report,
                    )
                })
                .await?
            }
            DriveWake::Leave => {
                on_heap(|| {
                    media_ticks::on_leave(
                        &mut session,
                        inner,
                        options,
                        timeline,
                        recording,
                        live,
                        control,
                        state,
                        report,
                    )
                })
                .await?
            }
            DriveWake::NextPeerTimeout => {
                on_heap(|| {
                    media_ticks::on_next_peer_timeout(
                        &mut session,
                        inner,
                        options,
                        timeline,
                        recording,
                        live,
                        control,
                        state,
                        report,
                    )
                })
                .await?
            }
            DriveWake::Glare => {
                on_heap(|| {
                    media_ticks::on_glare(
                        &mut session,
                        inner,
                        options,
                        timeline,
                        recording,
                        live,
                        control,
                        state,
                        report,
                    )
                })
                .await?
            }
            DriveWake::SamePeerTimeout => {
                on_heap(|| {
                    media_ticks::on_same_peer_timeout(
                        &mut session,
                        inner,
                        options,
                        timeline,
                        recording,
                        live,
                        control,
                        state,
                        report,
                    )
                })
                .await?
            }
            DriveWake::SamePeerGrace => {
                on_heap(|| {
                    media_ticks::on_same_peer_grace(
                        &mut session,
                        inner,
                        options,
                        timeline,
                        recording,
                        live,
                        control,
                        state,
                        report,
                    )
                })
                .await?
            }
            DriveWake::OutgoingTimeout => {
                on_heap(|| {
                    media_ticks::on_outgoing_timeout(
                        &mut session,
                        inner,
                        options,
                        timeline,
                        recording,
                        live,
                        control,
                        state,
                        report,
                    )
                })
                .await?
            }
            DriveWake::KeepAlive => {
                // Serialize the full notificationLinks body with endpoint repairs.
                // Resolve the current route when the request actually starts.
                session.keep_alive_at =
                    Some(Instant::now() + keep_alive_period(session.keep_alive_seconds));
                recovery.keep_alive();
                setup::DriveStep::Stay
            }
            DriveWake::ShareCarry => {
                carry_share_to_own_line(&mut session, options, live, control, timeline).await;
                setup::DriveStep::Stay
            }
            DriveWake::DescriptionOutcome(outcome) => {
                on_description_outcome(&mut session, options, live, control, outcome, timeline);
                setup::DriveStep::Stay
            }
            DriveWake::DescriptionResend => {
                resend_refused_descriptions(&mut session, timeline);
                setup::DriveStep::Stay
            }
        };
        match step {
            setup::DriveStep::Stop => break,
            setup::DriveStep::Next => continue,
            setup::DriveStep::Stay => {}
        }
    }
    record_slow_step(timeline, working.take());
    if session.software_audio.is_some() {
        timeline.record("software audio", "stopping before tear down");
        drop(session.software_audio);
    }
    live.callbacks = Some(session.callbacks);
    Ok(())
}

enum Incoming {
    Push(TrouterCallback),
    Snapshot(serde_json::Value),
}

enum DriveWake {
    Callback(Incoming),
    EchoAdd(Result<()>),
    JoinedShare(announced_shares::JoinedShare),
    Peer(PeerEvent),
    NextPeer(PeerEvent),
    Command(Option<CallCommand>),
    MicrophoneOpened(Result<Duration>),
    Stats,
    Device(Option<String>),
    DeviceSettle,
    RestartIce,
    RestartDue,
    Reconnect,
    Leave,
    NextPeerTimeout,
    Glare,
    SamePeerTimeout,
    SamePeerGrace,
    OutgoingTimeout,
    KeepAlive,
    ShareCarry,
    DescriptionOutcome(DescriptionOutcome),
    DescriptionResend,
}

impl DriveWake {
    fn name(&self) -> &'static str {
        match self {
            DriveWake::Callback(_) => "Trouter callback",
            DriveWake::EchoAdd(_) => "echo bot",
            DriveWake::JoinedShare(_) => "shared content",
            DriveWake::Peer(_) => "peer event",
            DriveWake::NextPeer(_) => "next peer event",
            DriveWake::Command(_) => "command",
            DriveWake::MicrophoneOpened(_) => "microphone opened",
            DriveWake::Stats => "stats",
            DriveWake::Device(_) | DriveWake::DeviceSettle => "devices",
            DriveWake::RestartIce | DriveWake::RestartDue => "ICE restart",
            DriveWake::Reconnect => "reconnect",
            DriveWake::Leave => "leave",
            DriveWake::NextPeerTimeout => "next peer timeout",
            DriveWake::Glare => "glare",
            DriveWake::SamePeerTimeout | DriveWake::SamePeerGrace => "same peer timeout",
            DriveWake::OutgoingTimeout => "outgoing timeout",
            DriveWake::KeepAlive => "keep alive",
            DriveWake::DescriptionOutcome(_) | DriveWake::DescriptionResend => "media description",
            DriveWake::ShareCarry => "share on its own line",
        }
    }
}

const SLOW_STEP: Duration = Duration::from_millis(500);

/// Names each step that kept the call loop from its next event, for the call report.
fn record_slow_step(timeline: &Timeline, step: Option<(&'static str, std::time::Instant)>) {
    if let Some((name, started)) = step
        && started.elapsed() >= SLOW_STEP
    {
        timeline.record(
            "call loop busy",
            format!(
                "{} ms in {name}, network waits included",
                started.elapsed().as_millis()
            ),
        );
    }
}

fn far_future() -> Instant {
    Instant::now() + FAR_FUTURE
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_call_stopped_before_it_started_still_ends_with_diagnostics() {
        let (mut handle, control) = crate::control::call_channel();
        super::stop_before_start(&control);
        let mut updates = Vec::new();
        while let Ok(update) = handle.updates.try_recv() {
            updates.push(update);
        }
        assert!(matches!(
            updates.as_slice(),
            [
                CallUpdate::State(CallState::Connecting),
                CallUpdate::State(CallState::Ended { .. }),
                CallUpdate::Diagnostics(_),
            ]
        ));
    }

    #[test]
    fn a_missing_call_on_accept_while_connecting_is_a_cancel() {
        let gone = Error::Signaling(
            "POST acceptance answered HTTP 404 {\"Message\":\"The requested call does not exist.\"}"
                .into(),
        );
        assert!(accept_found_no_call(&gone));
        let other = Error::Signaling("POST acceptance answered HTTP 500 boom".into());
        assert!(!accept_found_no_call(&other));
        let roster = Error::Signaling(
            "POST roster answered HTTP 404 {\"Message\":\"The requested call does not exist.\"}"
                .into(),
        );
        assert!(!accept_found_no_call(&roster));
        assert!(!accept_found_no_call(&Error::Cancelled));
    }

    #[test]
    fn gathering_settles_shortly_after_a_udp_relay_or_when_complete() {
        assert!(!gathering_settled(false, None));
        assert!(!gathering_settled(false, Some(Duration::from_millis(50))));
        assert!(gathering_settled(false, Some(RELAY_SETTLE)));
        assert!(gathering_settled(true, None));
    }

    #[tokio::test]
    async fn hanging_up_leaves_after_the_publish_off_limit_when_publishing_never_stops() {
        let (_handle, control) = crate::control::call_channel();
        let mut state = CallState::Connected {
            since: std::time::Instant::now(),
        };
        let timeline = Timeline::new(false);
        let hang_up = leave_then(
            &mut state,
            &control,
            &timeline,
            std::future::pending::<()>(),
        );
        assert!(
            tokio::time::timeout(Duration::from_secs(3), hang_up)
                .await
                .is_ok()
        );
        assert!(
            timeline
                .entries()
                .iter()
                .any(|entry| entry.detail == "publish-off timed out; leaving anyway")
        );
    }

    #[tokio::test]
    async fn hanging_up_ends_the_call_before_publishing_stops() {
        let (mut handle, control) = crate::control::call_channel();
        let mut state = CallState::Connected {
            since: std::time::Instant::now(),
        };
        let slow_publish_off = std::future::pending::<()>();
        let timeline = Timeline::new(false);
        let hang_up = leave_then(&mut state, &control, &timeline, slow_publish_off);
        let _ = tokio::time::timeout(Duration::from_millis(20), hang_up).await;
        assert!(matches!(
            handle.updates.try_recv(),
            Ok(CallUpdate::State(CallState::Ended { .. }))
        ));
    }

    #[tokio::test]
    async fn a_hanging_setup_step_ends_on_cancel_or_after_the_step_timeout() {
        let (handle, mut control) = crate::control::call_channel();
        handle.commands.send(CallCommand::Hangup).unwrap();
        let limit = Duration::from_millis(20);
        let cancelled = setup_step_within(
            &mut control,
            limit,
            std::future::pending::<std::result::Result<(), Error>>(),
        )
        .await;
        assert!(matches!(cancelled, Err(Error::Cancelled)));
        let timed_out = setup_step_within(
            &mut control,
            limit,
            std::future::pending::<std::result::Result<(), Error>>(),
        )
        .await;
        assert!(matches!(timed_out, Err(Error::Signaling(_))));
    }

    use super::*;

    #[test]
    fn an_echo_call_waits_for_the_echo_bot_before_it_counts_as_connected() {
        let mut gate = CalleeGate::new(CallSpec::Echo.callee_count());
        assert!(!gate.media_connected());
        assert!(gate.callee_joined());
    }

    #[test]
    fn only_a_conflict_answer_retries_a_recording_stop() {
        assert!(recorder_busy(&Error::Signaling(
            "recording command answered HTTP 409 no answer".into()
        )));
        assert!(!recorder_busy(&Error::Signaling(
            "recording command answered HTTP 500 no answer".into()
        )));
        assert!(!recorder_busy(&Error::Cancelled));
    }

    #[test]
    fn escalation_keeps_the_software_track_when_it_runs() {
        assert_eq!(*pick_track(Some(&1), &0), 1);
        assert_eq!(*pick_track(None, &0), 0);
    }

    #[test]
    fn video_is_possible_once_connected_and_not_waiting_on_a_mixer_escalation() {
        assert!(video_possible(true, Layout::OneToOne, MediaPath::Direct));
        assert!(video_possible(true, Layout::Conference, MediaPath::Mixer));
        assert!(!video_possible(true, Layout::OneToOne, MediaPath::Mixer));
        assert!(!video_possible(
            false,
            Layout::Conference,
            MediaPath::Direct
        ));
    }

    #[test]
    fn camera_does_not_start_while_a_peer_escalation_is_pending() {
        assert!(camera_may_start(true, false, true));
        assert!(!camera_may_start(true, true, true));
        assert!(!camera_may_start(false, false, true));
        assert!(!camera_may_start(true, false, false));
    }

    #[test]
    fn a_camera_turned_on_before_media_connects_waits_for_it() {
        assert!(camera_waits(true, false, false));
        assert!(camera_waits(true, true, true));
        assert!(!camera_waits(true, true, false));
        assert!(!camera_waits(false, false, false));
        assert!(!camera_waits(false, true, true));
    }

    #[test]
    fn a_camera_turned_off_or_without_a_picture_is_never_left_waiting() {
        // On while ringing with a working preview: it waits for media.
        assert!(camera_pending_after(true, true, true));
        // On while ringing but the camera is busy: nothing waits, the button shows off.
        assert!(!camera_pending_after(true, true, false));
        // Off while a peer escalation runs clears the wait, so the camera never starts later.
        assert!(!camera_pending_after(
            false,
            camera_waits(false, true, true),
            false
        ));
        assert!(!camera_pending_after(false, false, true));
        // On once media runs goes straight to the camera line.
        assert!(!camera_pending_after(true, false, true));
    }

    #[test]
    fn the_camera_button_follows_the_capture_while_the_camera_waits() {
        // A video call whose first preview failed waits with the button off. The user
        // clicks the camera while ringing and the preview now runs: the button shows on,
        // so the next click turns it off.
        assert_eq!(waiting_camera_button(true, true), Some(true));
        assert_eq!(waiting_camera_button(true, false), Some(false));
        // Not waiting: the camera line branches set the button.
        assert_eq!(waiting_camera_button(false, true), None);
        assert_eq!(waiting_camera_button(false, false), None);
    }

    #[test]
    fn a_queued_camera_starts_only_while_its_preview_runs() {
        // A video call with a running preview starts its camera once media is connected.
        assert!(camera_may_start(
            queued_camera_holds(true, true),
            false,
            true
        ));
        // The preview stopped (device change failed) or never ran (setup preview failed):
        // the button shows off, so nothing is queued and nothing starts.
        assert!(!queued_camera_holds(true, false));
        assert!(!camera_may_start(
            queued_camera_holds(true, false),
            false,
            true
        ));
        assert!(!queued_camera_holds(false, true));
    }

    #[test]
    fn a_portal_share_in_a_direct_call_opens_the_picker_instead_of_waiting_for_an_upgrade() {
        // A freshly attached 1:1 share line has no direction yet; the same-peer
        // offer after the pick turns it on, so the picker must still open.
        assert!(!portal_share_needs_upgrade(true, false, true, false));
        assert!(portal_share_needs_upgrade(false, false, true, false));
        assert!(portal_share_needs_upgrade(false, false, false, true));
        assert!(!portal_share_needs_upgrade(false, false, true, true));
        assert!(!portal_share_needs_upgrade(false, true, false, false));
    }

    #[tokio::test]
    async fn attached_direct_share_transceiver_reports_no_current_direction_until_negotiated() {
        use libwebrtc::audio_source::native::NativeAudioSource;
        use libwebrtc::peer_connection_factory::native::PeerConnectionFactoryExt;

        let factory = devices::shared_factory();
        let caller = factory
            .create_peer_connection(RtcConfiguration::default())
            .unwrap();
        let callee = factory
            .create_peer_connection(RtcConfiguration::default())
            .unwrap();
        let source = NativeAudioSource::new(AudioSourceOptions::default(), SAMPLE_RATE, 1, 100);
        let track = factory.create_audio_track("microphone", source);
        let initial = create_offer(&caller, &factory, &track, Layout::OneToOne, None)
            .await
            .unwrap();
        callee
            .set_remote_description(
                SessionDescription::parse(&initial.browser_offer, SdpType::Offer).unwrap(),
            )
            .await
            .unwrap();
        let initial_answer = callee
            .create_answer(AnswerOptions::default())
            .await
            .unwrap();
        callee
            .set_local_description(initial_answer.clone())
            .await
            .unwrap();
        caller.set_remote_description(initial_answer).await.unwrap();

        let (updates, _receiver) = mpsc::unbounded_channel();
        let hub = crate::VideoHub::new(updates.clone());
        let mut local_video = LocalVideo::new(&factory, VideoMode::Pattern, hub, updates);

        attach_share_line(
            &caller,
            &factory,
            &mut local_video,
            &OfferPlan::default(),
            Some(CAMERA_MID),
        )
        .unwrap();

        let share = caller
            .transceivers()
            .into_iter()
            .find(|transceiver| transceiver.mid().is_none())
            .expect("newly attached unnegotiated share transceiver");
        assert_eq!(share.current_direction(), None);
        assert!(!local_video.share_sending());
        assert!(!portal_share_needs_upgrade(
            true,
            local_video.sharing(),
            video_possible(true, Layout::OneToOne, MediaPath::Direct),
            local_video.share_sending(),
        ));

        let renegotiate = caller.create_offer(OfferOptions::default()).await.unwrap();
        caller
            .set_local_description(renegotiate.clone())
            .await
            .unwrap();
        callee.set_remote_description(renegotiate).await.unwrap();
        let answer = callee
            .create_answer(AnswerOptions::default())
            .await
            .unwrap();
        callee.set_local_description(answer.clone()).await.unwrap();
        caller.set_remote_description(answer).await.unwrap();

        assert_eq!(
            share.current_direction(),
            Some(RtpTransceiverDirection::SendOnly)
        );
        assert!(local_video.share_sending());

        caller.close();
        callee.close();
    }

    #[tokio::test]
    async fn an_incoming_direct_presentation_mid_is_reused_after_remote_stops_sharing() {
        use libwebrtc::audio_source::native::NativeAudioSource;
        use libwebrtc::peer_connection_factory::native::PeerConnectionFactoryExt;

        let factory = devices::shared_factory();
        let presenter = factory
            .create_peer_connection(RtcConfiguration::default())
            .unwrap();
        let receiver = factory
            .create_peer_connection(RtcConfiguration::default())
            .unwrap();
        let audio_source =
            NativeAudioSource::new(AudioSourceOptions::default(), SAMPLE_RATE, 1, 100);
        let audio_track = factory.create_audio_track("microphone", audio_source);
        presenter
            .add_track(MediaStreamTrack::Audio(audio_track), &["microphone"])
            .unwrap();

        let (presenter_updates, _presenter_updates_rx) = tokio::sync::mpsc::unbounded_channel();
        let mut presenter_video = crate::video_send::LocalVideo::new(
            &factory,
            crate::video_send::VideoMode::Pattern,
            crate::VideoHub::new(presenter_updates.clone()),
            presenter_updates,
        );
        let mut presenter_lines =
            crate::video_layout::add_one_to_one_lines(&presenter, &factory).unwrap();
        assert!(presenter_lines.share.is_none());
        let presenter_share = crate::video_layout::add_share_line(&presenter, &factory).unwrap();
        presenter_share
            .set_direction(RtpTransceiverDirection::SendOnly)
            .unwrap();
        presenter_lines.share = Some(presenter_share);
        presenter_video.set_lines(presenter_lines).unwrap();
        presenter_video
            .start_share(&crate::screen::ShareSource {
                id: 1,
                kind: crate::screen::ShareKind::Screen,
                title: "Synthetic screen".into(),
                camera: None,
            })
            .unwrap();

        let offer = presenter
            .create_offer(OfferOptions::default())
            .await
            .unwrap();
        let presenter_offer = offer.to_string();
        presenter.set_local_description(offer).await.unwrap();
        let offered_share_mid = presenter_video
            .share_mid()
            .expect("the presentation MID is assigned by the offer");
        let plan = crate::sdp::OfferPlan {
            screen_share_mids: vec![offered_share_mid.clone()],
            ..Default::default()
        };

        let mut next_number = 1000u32;
        let mut numbers = || {
            next_number += 1;
            next_number
        };
        let signaled = crate::sdp::to_teams_offer(&presenter_offer, &plan, &mut numbers).unwrap();
        let answered = super::peer_sdp::answer_offer_with(
            &receiver,
            None,
            &signaled.sdp,
            None,
            super::peer_sdp::AnswerVideo::Receive,
            None,
            None,
            false,
            None,
            true,
            false,
            false,
        )
        .await
        .unwrap();
        let layout_plan = answered.remote.plan();
        let share_mid = layout_plan
            .screen_share_mids
            .first()
            .cloned()
            .expect("incoming offer reserves its presentation MID");
        assert_eq!(share_mid, offered_share_mid);
        let camera_mid = answered.camera_mid.expect("incoming camera MID");
        presenter
            .set_remote_description(
                receiver
                    .current_local_description()
                    .expect("receiver's local answer"),
            )
            .await
            .unwrap();
        let incoming_share = receiver
            .transceivers()
            .into_iter()
            .find(|line| line.mid().as_deref() == Some(share_mid.as_str()))
            .expect("receiver's reserved presentation transceiver");
        assert_eq!(
            incoming_share.current_direction(),
            Some(RtpTransceiverDirection::RecvOnly)
        );

        presenter_video.stop_share();
        let presenter_share = presenter
            .transceivers()
            .into_iter()
            .find(|line| line.mid().as_deref() == Some(share_mid.as_str()))
            .expect("presenter's reserved share transceiver");
        presenter_share
            .set_direction(RtpTransceiverDirection::Inactive)
            .unwrap();
        let stop_offer = presenter
            .create_offer(OfferOptions::default())
            .await
            .unwrap();
        let stop_offer_sdp = stop_offer.to_string();
        presenter.set_local_description(stop_offer).await.unwrap();
        receiver
            .set_remote_description(
                SessionDescription::parse(&stop_offer_sdp, SdpType::Offer).unwrap(),
            )
            .await
            .unwrap();
        let stop_answer = receiver
            .create_answer(AnswerOptions::default())
            .await
            .unwrap();
        receiver.set_local_description(stop_answer).await.unwrap();
        presenter
            .set_remote_description(
                receiver
                    .current_local_description()
                    .expect("answer to the stopped-share offer"),
            )
            .await
            .unwrap();
        let stopped_remote_sdp = receiver.current_remote_description().unwrap().to_string();
        assert_eq!(
            super::direction_of(&stopped_remote_sdp, &share_mid).as_deref(),
            Some("inactive")
        );

        let (updates, _updates_rx) = tokio::sync::mpsc::unbounded_channel();
        let mut local_video = crate::video_send::LocalVideo::new(
            &factory,
            crate::video_send::VideoMode::Pattern,
            crate::VideoHub::new(updates.clone()),
            updates,
        );
        let camera = receiver
            .transceivers()
            .into_iter()
            .find(|line| line.mid().as_deref() == Some(camera_mid.as_str()))
            .expect("receiver's camera transceiver");
        local_video
            .set_lines(crate::video_layout::VideoLines {
                camera,
                share: None,
            })
            .unwrap();
        local_video
            .start_camera(&crate::devices::DeviceChoice::SystemDefault)
            .unwrap();

        let camera_track_id = receiver
            .transceivers()
            .into_iter()
            .find(|line| line.mid().as_deref() == Some(camera_mid.as_str()))
            .and_then(|line| line.sender().track())
            .expect("camera sender track was attached")
            .id();

        let negotiated_lines = receiver.transceivers().len();
        super::attach_share_line(
            &receiver,
            &factory,
            &mut local_video,
            &layout_plan,
            Some(&camera_mid),
        )
        .unwrap();
        assert_eq!(local_video.share_mid().as_deref(), Some(share_mid.as_str()));
        assert_eq!(receiver.transceivers().len(), negotiated_lines);

        local_video
            .start_share(&crate::screen::ShareSource {
                id: 2,
                kind: crate::screen::ShareKind::Screen,
                title: "Synthetic local screen".into(),
                camera: None,
            })
            .unwrap();
        let local_share_mid = local_video.share_mid().unwrap();
        let (browser_offer, teams_offer) = super::peer_sdp::build_same_peer_offer(
            &receiver,
            &layout_plan,
            Layout::OneToOne,
            false,
            true,
            true,
            &camera_mid,
            None,
            Some(local_share_mid.clone()),
            None,
        )
        .await
        .unwrap();
        assert_eq!(local_share_mid, share_mid);
        assert_eq!(
            super::direction_of(&browser_offer, &share_mid).as_deref(),
            Some("sendonly")
        );
        assert_eq!(
            super::direction_of(&browser_offer, &camera_mid).as_deref(),
            Some("sendrecv")
        );
        assert!(teams_offer.lines.iter().any(|line| {
            line.role == crate::sdp::LineRole::ScreenShare
                && line.browser_mids.len() == 1
                && line.browser_mids.first() == Some(&share_mid)
        }));
        assert_eq!(receiver.transceivers().len(), negotiated_lines);

        presenter
            .set_remote_description(
                SessionDescription::parse(&browser_offer, SdpType::Offer).unwrap(),
            )
            .await
            .unwrap();
        let remote_share = presenter
            .transceivers()
            .into_iter()
            .find(|line| line.mid().as_deref() == Some(share_mid.as_str()))
            .expect("presenter's reserved share transceiver");
        remote_share
            .set_direction(RtpTransceiverDirection::RecvOnly)
            .unwrap();
        let answer = presenter
            .create_answer(AnswerOptions::default())
            .await
            .unwrap();
        presenter.set_local_description(answer).await.unwrap();
        receiver
            .set_remote_description(
                presenter
                    .current_local_description()
                    .expect("presenter's answer"),
            )
            .await
            .unwrap();

        let local_share = receiver
            .transceivers()
            .into_iter()
            .find(|line| line.mid().as_deref() == Some(share_mid.as_str()))
            .expect("receiver's reused share transceiver");
        assert_eq!(
            local_share.current_direction(),
            Some(RtpTransceiverDirection::SendOnly)
        );
        let camera = receiver
            .transceivers()
            .into_iter()
            .find(|line| line.mid().as_deref() == Some(camera_mid.as_str()))
            .expect("receiver's camera transceiver");
        assert_eq!(camera.mid().as_deref(), Some(camera_mid.as_str()));
        assert_eq!(
            camera
                .sender()
                .track()
                .expect("camera sender track remains")
                .id(),
            camera_track_id
        );
        assert_ne!(
            local_share
                .sender()
                .track()
                .expect("local share sender track")
                .id(),
            camera_track_id
        );
        assert_eq!(
            local_video.camera_mid().as_deref(),
            Some(camera_mid.as_str())
        );
        assert!(local_video.camera_on());
        assert!(!presenter_video.share_sending());
        assert_eq!(receiver.transceivers().len(), negotiated_lines);

        local_video.stop_all();
        presenter_video.stop_all();
        receiver.close();
        presenter.close();
    }
    #[test]
    fn a_queued_share_waits_for_a_running_same_peer_change() {
        assert!(share_may_start(true, false, false, true));
        assert!(!share_may_start(true, false, true, true));
        assert!(!share_may_start(true, true, false, true));
        assert!(!share_may_start(false, false, false, true));
        assert!(!share_may_start(true, false, false, false));
    }

    #[test]
    fn a_second_portal_share_waits_only_while_a_pick_is_queued() {
        assert!(!portal_share_busy(false, false));
        assert!(portal_share_busy(true, false));
        assert!(portal_share_busy(true, true));
        // A bound pick that no queue entry will start is orphaned: a new click
        // reopens the picker, which drops the old capture.
        assert!(!portal_share_busy(false, true));
    }

    #[tokio::test]
    async fn share_sound_waits_for_the_pick_to_reach_the_line() {
        let (sender, _receiver) = tokio::sync::mpsc::unbounded_channel();
        let factory = crate::devices::shared_factory();
        let mut video = LocalVideo::new(
            &factory,
            crate::video_send::VideoMode::Pattern,
            crate::video_frame::VideoHub::new(sender.clone()),
            sender,
        );
        video.arm_portal_for_test();
        assert!(video.sharing());
        let sound = |video: &LocalVideo| {
            software_wanted(MicSettings::default(), true, video, None)
                .is_some_and(|plan| plan.computer_sound)
        };
        assert!(!sound(&video));
        video.start_portal_share_for_test();
        assert!(sound(&video));
        video.freeze_share(true);
        assert!(!sound(&video), "a paused share is silent");
        video.freeze_share(false);
        assert!(sound(&video));
        video.stop_share();
    }

    #[test]
    fn leg_switch_keeps_mixer_control_links_when_renegotiation_omits_them() {
        let mut media_links = BTreeMap::from([
            (
                "updateMediaDescriptions".to_owned(),
                "https://m/update".to_owned(),
            ),
            (
                "applyChannelParameters".to_owned(),
                "https://m/apply".to_owned(),
            ),
            ("callLeg".to_owned(), "https://m/leg".to_owned()),
        ]);
        replace_leg_media_links(
            &mut media_links,
            &BTreeMap::from([("mediaAnswer".to_owned(), "https://m/answer".to_owned())]),
        );
        assert_eq!(
            media_links
                .get("updateMediaDescriptions")
                .map(String::as_str),
            Some("https://m/update")
        );
        assert_eq!(
            media_links
                .get("applyChannelParameters")
                .map(String::as_str),
            Some("https://m/apply")
        );
        assert_eq!(
            media_links.get("mediaAnswer").map(String::as_str),
            Some("https://m/answer")
        );
        replace_leg_media_links(
            &mut media_links,
            &BTreeMap::from([(
                "updateMediaDescriptions".to_owned(),
                "https://m/update-new".to_owned(),
            )]),
        );
        assert_eq!(
            media_links
                .get("updateMediaDescriptions")
                .map(String::as_str),
            Some("https://m/update-new")
        );
    }

    #[test]
    fn keep_alive_fires_at_ninety_percent_of_the_interval() {
        assert_eq!(keep_alive_period(Some(2700)), Duration::from_secs(2430));
        assert_eq!(keep_alive_period(None), Duration::from_secs(2430));
        assert_eq!(keep_alive_period(Some(10)), Duration::from_secs(54));
    }

    const BROWSER_OFFER: &str = "v=0\r\no=- 1 2 IN IP4 127.0.0.1\r\ns=-\r\nt=0 0\r\nm=audio 9 UDP/TLS/RTP/SAVPF 111\r\na=mid:0\r\na=sendrecv\r\nm=video 9 UDP/TLS/RTP/SAVPF 102\r\na=mid:1\r\na=sendrecv\r\nm=video 9 UDP/TLS/RTP/SAVPF 102\r\na=mid:2\r\na=recvonly\r\n";

    fn directions(sdp: &str) -> Vec<String> {
        crate::sdp::parse(sdp)
            .unwrap()
            .media
            .iter()
            .map(|line| line.direction().unwrap_or("none").to_owned())
            .collect()
    }

    async fn local_offer(layout: Layout) -> Result<OfferedMedia> {
        use libwebrtc::audio_source::native::NativeAudioSource;
        use libwebrtc::peer_connection_factory::native::PeerConnectionFactoryExt;
        let factory = devices::shared_factory();
        let peer = factory
            .create_peer_connection(RtcConfiguration::default())
            .unwrap();
        let source = NativeAudioSource::new(AudioSourceOptions::default(), SAMPLE_RATE, 1, 100);
        let track = factory.create_audio_track("microphone", source);
        let offer = create_offer(&peer, &factory, &track, layout, None).await;
        peer.close();
        offer
    }

    #[tokio::test]
    async fn libwebrtc_accepts_its_own_offer_after_the_direction_rewrite() {
        for layout in [Layout::OneToOne, Layout::Conference] {
            if let Err(error) = local_offer(layout).await {
                panic!("{layout:?}: {error}");
            }
        }
    }

    #[tokio::test]
    async fn replacement_conference_offer_uses_fresh_ice_and_keeps_the_muted_track() {
        use libwebrtc::audio_source::native::NativeAudioSource;
        use libwebrtc::peer_connection_factory::native::PeerConnectionFactoryExt;
        let factory = devices::shared_factory();
        let source = NativeAudioSource::new(AudioSourceOptions::default(), SAMPLE_RATE, 1, 100);
        let mic = factory.create_audio_track("microphone", source);
        mic.set_enabled(false);
        let mut peers = Vec::new();
        let mut credentials = Vec::new();
        for _ in 0..2 {
            let peer = factory
                .create_peer_connection(RtcConfiguration::default())
                .unwrap();
            let channel = open_data_channel(&peer, mpsc::unbounded_channel().0).unwrap();
            let offer = create_offer(&peer, &factory, &mic, Layout::Conference, None)
                .await
                .unwrap();
            assert!(offer.browser_offer.contains("m=application"));
            let ufrag = offer
                .signaled
                .sdp
                .lines()
                .find(|line| line.starts_with("a=ice-ufrag:"))
                .unwrap();
            credentials.push(ufrag.to_owned());
            peers.push((peer, channel));
        }
        assert_ne!(credentials[0], credentials[1]);
        peers[0].0.close();
        assert!(!mic.enabled());
        assert_eq!(peers[1].0.signaling_state(), SignalingState::HaveLocalOffer);
        peers[1].0.close();
    }

    #[tokio::test]
    async fn the_opus_send_quality_of_an_incoming_call_stays_out_of_our_answer() {
        let offer =
            crate::sdp::from_teams_offer(include_str!("../../tests/fixtures/teams_p2p_offer.sdp"))
                .unwrap();
        let opus = offer
            .browser_sdp
            .lines()
            .find(|line| line.starts_with("a=fmtp:102 "))
            .unwrap();
        assert!(opus.contains("maxaveragebitrate=48000") && opus.contains("useinbandfec=1"));
        assert!(opus.contains("maxplaybackrate=16000"), "Teams' own limit");

        let peer = devices::shared_factory()
            .create_peer_connection(RtcConfiguration::default())
            .unwrap();
        peer.set_remote_description(parse_sdp(&offer.browser_sdp, SdpType::Offer).unwrap())
            .await
            .unwrap();
        let answer = peer.create_answer(AnswerOptions::default()).await.unwrap();
        peer.close();
        assert!(answer.to_string().contains(" opus/48000/2"));
        assert!(!answer.to_string().contains("maxaveragebitrate"));
    }

    #[tokio::test]
    async fn ice_restart_rotates_credentials_on_established_media_legs() {
        use libwebrtc::audio_source::native::NativeAudioSource;
        use libwebrtc::peer_connection_factory::native::PeerConnectionFactoryExt;
        async fn exchange(
            layout: Layout,
            caller: &PeerConnection,
            receiver: &PeerConnection,
            browser: &str,
            wire: &SignaledOffer,
        ) {
            if layout == Layout::Conference {
                // A native peer can answer the underlying WebRTC layout. Only the
                // Teams mixer can answer the folded conference wire format.
                receiver
                    .set_remote_description(parse_sdp(browser, SdpType::Offer).unwrap())
                    .await
                    .unwrap();
                let answer = receiver
                    .create_answer(AnswerOptions::default())
                    .await
                    .unwrap();
                let text = answer.to_string();
                receiver.set_local_description(answer).await.unwrap();
                set_browser_answer(caller, &text).await.unwrap();
            } else {
                let answer = answer_offer(
                    receiver,
                    None,
                    &wire.sdp,
                    AnswerVideo::Receive,
                    None,
                    false,
                    None,
                )
                .await
                .unwrap();
                apply_answer(caller, &answer.answer_sdp, wire, browser)
                    .await
                    .unwrap();
            }
        }
        let factory = devices::shared_factory();
        for layout in [Layout::OneToOne, Layout::Conference] {
            let new_peer = || {
                factory
                    .create_peer_connection(RtcConfiguration::default())
                    .unwrap()
            };
            let caller = new_peer();
            let receiver = new_peer();
            let source = NativeAudioSource::new(AudioSourceOptions::default(), SAMPLE_RATE, 1, 100);
            let mic = factory.create_audio_track("microphone", source);
            let initial = create_offer(&caller, &factory, &mic, layout, None)
                .await
                .unwrap();
            exchange(
                layout,
                &caller,
                &receiver,
                &initial.browser_offer,
                &initial.signaled,
            )
            .await;

            Gathered::default().restart(&caller);
            let (browser, restart) = build_same_peer_offer(
                &caller,
                &initial.plan,
                layout,
                false,
                false,
                false,
                CAMERA_MID,
                None,
                None,
                None,
            )
            .await
            .unwrap();
            for field in ["a=ice-ufrag:", "a=ice-pwd:"] {
                let previous = initial
                    .signaled
                    .sdp
                    .lines()
                    .find(|line| line.starts_with(field))
                    .unwrap();
                let fresh = restart
                    .sdp
                    .lines()
                    .find(|line| line.starts_with(field))
                    .unwrap();
                assert!(
                    previous != fresh,
                    "{layout:?} restart should rotate {field}"
                );
            }
            exchange(layout, &caller, &receiver, &browser, &restart).await;
            caller.close();
            receiver.close();
        }
    }

    #[tokio::test]
    async fn a_peer_to_peer_offer_from_the_teams_client_gets_an_answer() {
        use libwebrtc::audio_source::native::NativeAudioSource;
        use libwebrtc::peer_connection_factory::native::PeerConnectionFactoryExt;
        let factory = devices::shared_factory();
        let peer = factory
            .create_peer_connection(RtcConfiguration::default())
            .unwrap();
        let source = NativeAudioSource::new(AudioSourceOptions::default(), SAMPLE_RATE, 1, 100);
        let track = factory.create_audio_track("microphone", source);
        let offer = include_str!("../../tests/fixtures/teams_p2p_offer.sdp");
        let answered = answer_offer(
            &peer,
            Some(&track),
            offer,
            AnswerVideo::Receive,
            None,
            false,
            None,
        )
        .await;
        peer.close();
        if let Err(error) = answered {
            panic!("{error}");
        }
    }

    #[test]
    fn a_one_to_one_offer_has_audio_and_an_inactive_camera_until_the_camera_is_on() {
        use crate::video_layout::ONE_TO_ONE_SHARE_MID;
        assert_eq!(
            directions(&directions_for(
                Layout::OneToOne,
                false,
                false,
                false,
                CAMERA_MID,
                Some(ONE_TO_ONE_SHARE_MID),
                RemoteSends::default(),
                BROWSER_OFFER
            )),
            vec!["sendrecv", "inactive", "inactive"]
        );
        assert_eq!(
            directions(&directions_for(
                Layout::OneToOne,
                false,
                true,
                false,
                CAMERA_MID,
                Some(ONE_TO_ONE_SHARE_MID),
                RemoteSends::default(),
                BROWSER_OFFER
            )),
            vec!["sendrecv", "sendrecv", "inactive"]
        );
        assert_eq!(
            directions(&directions_for(
                Layout::OneToOne,
                false,
                false,
                true,
                CAMERA_MID,
                Some(ONE_TO_ONE_SHARE_MID),
                RemoteSends::default(),
                BROWSER_OFFER
            )),
            vec!["sendrecv", "inactive", "sendonly"]
        );
    }

    #[test]
    fn a_share_offer_keeps_receiving_the_other_camera() {
        use crate::video_layout::ONE_TO_ONE_SHARE_MID;
        assert_eq!(
            directions(&directions_for(
                Layout::OneToOne,
                false,
                false,
                true,
                CAMERA_MID,
                Some(ONE_TO_ONE_SHARE_MID),
                RemoteSends {
                    camera: true,
                    share: false,
                },
                BROWSER_OFFER
            )),
            vec!["sendrecv", "recvonly", "sendonly"]
        );
        // Taking over an active remote screen share offers sendonly on the
        // share line (matching Teams desktop) while keeping the remote camera.
        assert_eq!(
            directions(&directions_for(
                Layout::OneToOne,
                false,
                false,
                true,
                CAMERA_MID,
                Some(ONE_TO_ONE_SHARE_MID),
                RemoteSends {
                    camera: true,
                    share: true,
                },
                BROWSER_OFFER
            )),
            vec!["sendrecv", "recvonly", "sendonly"]
        );
    }

    #[test]
    fn a_hold_silences_every_line_and_a_conference_offer_is_left_alone() {
        for layout in [Layout::OneToOne, Layout::Conference] {
            assert_eq!(
                directions(&directions_for(
                    layout,
                    true,
                    true,
                    false,
                    CAMERA_MID,
                    None,
                    RemoteSends::default(),
                    BROWSER_OFFER
                )),
                vec!["inactive", "inactive", "inactive"]
            );
        }
        assert_eq!(
            directions_for(
                Layout::Conference,
                false,
                true,
                false,
                CAMERA_MID,
                None,
                RemoteSends::default(),
                BROWSER_OFFER
            ),
            BROWSER_OFFER
        );
    }

    #[test]
    fn a_hold_offer_body_is_inactive_on_every_teams_line_with_one_placeholder_candidate() {
        let held = directions_for(
            Layout::Conference,
            true,
            false,
            false,
            CAMERA_MID,
            None,
            RemoteSends::default(),
            BROWSER_OFFER,
        );
        let mut numbers = || 7;
        let signaled = to_teams_offer(&held, &offer_plan(), &mut numbers)
            .unwrap()
            .sdp;
        assert_eq!(
            directions(&signaled),
            vec!["inactive", "inactive", "inactive"]
        );
        assert_eq!(signaled.matches("a=candidate:").count(), 1);
    }

    #[test]
    fn a_move_into_the_meeting_you_are_already_in_is_ignored() {
        let target = |thread: &str| MeetingTarget {
            thread_id: thread.into(),
            message_id: None,
            tenant_id: "t".into(),
            organizer_id: "o".into(),
            meeting_data: None,
        };
        assert!(is_own_meeting(
            Some(&target("19:meeting_a@thread.v2")),
            &target("19:meeting_a@thread.v2")
        ));
        assert!(!is_own_meeting(
            Some(&target("19:meeting_a@thread.v2")),
            &target("19:meeting_b@thread.v2")
        ));
        assert!(!is_own_meeting(None, &target("19:meeting_a@thread.v2")));
    }

    #[test]
    fn a_video_call_names_the_video_modality_only_when_the_camera_sends() {
        assert_eq!(accepted_modalities(false), vec!["Audio".to_owned()]);
        assert_eq!(
            accepted_modalities(true),
            vec!["Audio".to_owned(), "Video".to_owned()]
        );
    }

    #[test]
    fn specs_map_to_invitation_targets() {
        assert_eq!(CallSpec::Echo.target(), InviteTarget::Echo);
        let people = CallSpec::People {
            callees: vec![Callee {
                mri: "8:orgid:b".into(),
                display_name: "Bea".into(),
            }],
            thread_id: "19:t@thread.v2".into(),
        };
        assert!(people.is_people() && !people.is_meeting());
        assert!(!people.starts_as_conference());
        assert!(
            matches!(people.target(), InviteTarget::People { thread_id, .. } if thread_id == "19:t@thread.v2")
        );
        let meeting = CallSpec::Meeting(MeetingTarget {
            thread_id: "19:meeting@thread.v2".into(),
            message_id: None,
            tenant_id: "t".into(),
            organizer_id: "o".into(),
            meeting_data: None,
        });
        assert!(meeting.is_meeting() && !meeting.is_people());
        assert!(meeting.starts_as_conference() && !CallSpec::Echo.starts_as_conference());
    }

    #[test]
    fn a_group_room_without_callees_rings_nobody() {
        let room = CallSpec::People {
            callees: Vec::new(),
            thread_id: "19:t@thread.v2".into(),
        };
        assert!(!room.is_people());
        assert!(room.starts_as_conference());
        assert_eq!(room.callee_count(), 0);
        let InviteTarget::People { callees, thread_id } = room.target() else {
            panic!("a room keeps the chat thread");
        };
        assert!(callees.is_empty());
        assert_eq!(thread_id, "19:t@thread.v2");
    }

    #[tokio::test]
    async fn a_camera_switch_that_fails_at_once_stops_the_camera_and_reports_it() {
        let (mut handle, control) = crate::control::call_channel();
        let factory = crate::devices::shared_factory();
        let mut local_video = LocalVideo::new(
            &factory,
            VideoMode::Pattern,
            control.video.clone(),
            control.updates(),
        );
        let timeline = Timeline::new(false);
        local_video.attach_timeline(timeline.clone());
        local_video
            .preview_camera(&DeviceChoice::SystemDefault)
            .unwrap();
        assert!(local_video.camera_previewing());

        camera_switch_failed(&mut local_video, &control, "device busy", false);

        assert!(!local_video.camera_previewing() && !local_video.camera_on());
        assert_eq!(local_video.camera_capture_summary(), None);
        let mut updates = Vec::new();
        while let Ok(update) = handle.updates.try_recv() {
            updates.push(update);
        }
        assert!(updates.iter().any(
            |update| matches!(update, CallUpdate::Notice(text) if text.contains("device busy"))
        ));
        assert!(matches!(updates.last(), Some(CallUpdate::Camera(false))));
        assert!(timeline.entries().iter().any(|entry| {
            entry.label == crate::video_send::CAMERA_FAILED_EVENT && entry.detail == "device busy"
        }));
        let mut control = control;
        assert!(
            control.try_recv_command().is_none(),
            "a preview was never announced, so nothing goes to the server"
        );
    }

    #[tokio::test]
    async fn a_sent_camera_that_fails_to_switch_goes_off_for_the_others_too() {
        let (mut handle, mut control) = crate::control::call_channel();
        let factory = crate::devices::shared_factory();
        let mut local_video = LocalVideo::new(
            &factory,
            VideoMode::Pattern,
            control.video.clone(),
            control.updates(),
        );

        camera_switch_failed(&mut local_video, &control, "device busy", true);

        assert!(!local_video.camera_previewing() && !local_video.camera_on());
        let mut updates = Vec::new();
        while let Ok(update) = handle.updates.try_recv() {
            updates.push(update);
        }
        assert!(matches!(updates.last(), Some(CallUpdate::Camera(false))));
        assert!(
            matches!(
                control.try_recv_command(),
                Some(CallCommand::SetCamera(false))
            ),
            "the full off path tells the server the camera line is off"
        );
    }

    #[tokio::test]
    async fn a_camera_switch_without_video_lines_keeps_the_running_camera() {
        use libwebrtc::MediaType;
        use libwebrtc::peer_connection_factory::RtcConfiguration;
        use libwebrtc::rtp_transceiver::RtpTransceiverInit;
        let (mut handle, control) = crate::control::call_channel();
        let factory = crate::devices::shared_factory();
        let peer = factory
            .create_peer_connection(RtcConfiguration::default())
            .expect("peer");
        let camera = peer
            .add_transceiver_for_media(
                MediaType::Video,
                RtpTransceiverInit {
                    direction: RtpTransceiverDirection::SendRecv,
                    stream_ids: vec!["camera".into()],
                    send_encodings: Vec::new(),
                },
            )
            .expect("transceiver");
        let mut local_video = LocalVideo::new(
            &factory,
            VideoMode::Pattern,
            control.video.clone(),
            control.updates(),
        );
        local_video
            .set_lines(crate::video_layout::VideoLines {
                camera,
                share: None,
            })
            .expect("lines");
        local_video
            .start_camera(&DeviceChoice::SystemDefault)
            .expect("camera");
        // A peer escalation clears the lines for a moment.
        local_video.clear_lines();

        select_camera(
            &mut local_video,
            &DeviceChoice::Device("1".into()),
            &control,
        )
        .await;

        assert!(local_video.camera_on(), "the running camera stays");
        let mut updates = Vec::new();
        while let Ok(update) = handle.updates.try_recv() {
            updates.push(update);
        }
        assert!(
            !updates
                .iter()
                .any(|update| matches!(update, CallUpdate::Camera(false)))
        );
        assert!(
            updates
                .iter()
                .any(|update| matches!(update, CallUpdate::Notice(_)))
        );
        peer.close();
    }

    #[tokio::test]
    async fn selecting_a_camera_while_it_is_off_changes_nothing() {
        let (mut handle, control) = crate::control::call_channel();
        let factory = crate::devices::shared_factory();
        let mut local_video = LocalVideo::new(
            &factory,
            VideoMode::Pattern,
            control.video.clone(),
            control.updates(),
        );
        select_camera(
            &mut local_video,
            &DeviceChoice::Device("1".into()),
            &control,
        )
        .await;
        assert!(!local_video.camera_previewing() && !local_video.camera_on());
        assert!(handle.updates.try_recv().is_err());
    }

    fn platform_video_with_default_camera_running() -> LocalVideo {
        let (sender, _receiver) = mpsc::unbounded_channel();
        let factory = crate::devices::shared_factory();
        let mut local_video = LocalVideo::new(
            &factory,
            VideoMode::Platform,
            crate::video_frame::VideoHub::new(sender.clone()),
            sender,
        );
        local_video.fake_running_camera(DeviceChoice::SystemDefault);
        local_video
    }

    fn camera(key: &str) -> CameraDevice {
        CameraDevice {
            key: key.into(),
            name: "Camera".into(),
            dshow_alias: None,
        }
    }

    #[tokio::test]
    async fn a_camera_pick_restarts_the_capture_when_the_camera_list_hangs() {
        let local_video = platform_video_with_default_camera_running();
        let gone = DeviceChoice::Device("0x1100000046d0892".into());
        let started = std::time::Instant::now();
        let kept = camera_kept_for(
            &local_video,
            &gone,
            || {
                // Stands for a /dev/video* driver that hangs.
                std::thread::sleep(Duration::from_millis(600));
                vec![camera("0x8020000005ac8514")]
            },
            Duration::from_millis(50),
        )
        .await;
        assert!(!kept, "without a list in time the capture restarts");
        assert!(
            started.elapsed() < Duration::from_millis(400),
            "the call loop does not wait for the driver"
        );
    }

    #[tokio::test]
    async fn a_missing_camera_pick_keeps_the_default_camera_listed_off_the_loop_thread() {
        let local_video = platform_video_with_default_camera_running();
        let gone = DeviceChoice::Device("0x1100000046d0892".into());
        let caller = std::thread::current().id();
        let (listed_on, listed) = std::sync::mpsc::channel();
        let kept = camera_kept_for(
            &local_video,
            &gone,
            move || {
                let _ = listed_on.send(std::thread::current().id());
                vec![camera("0x8020000005ac8514")]
            },
            CAMERA_PICK_LIST_LIMIT,
        )
        .await;
        assert!(kept, "a missing camera resolves to the default that runs");
        assert_ne!(listed.recv().unwrap(), caller);
        // A camera that is listed and does not run needs a restart.
        let present = DeviceChoice::Device("0x8020000005ac8514".into());
        let kept = camera_kept_for(
            &local_video,
            &present,
            || vec![camera("0x8020000005ac8514")],
            CAMERA_PICK_LIST_LIMIT,
        )
        .await;
        assert!(!kept);
    }

    #[tokio::test]
    async fn picking_the_default_camera_while_it_runs_lists_nothing() {
        let local_video = platform_video_with_default_camera_running();
        let kept = camera_kept_for(
            &local_video,
            &DeviceChoice::SystemDefault,
            || panic!("the default camera needs no list"),
            CAMERA_PICK_LIST_LIMIT,
        )
        .await;
        assert!(kept);
    }
}
