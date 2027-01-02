use std::cell::Cell;
use std::collections::HashMap;
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant};

use calling::{
    AttendeeLimits, CallCommand, CallState, CallUpdate, CameraDevice, CaptionEntry, CaptionState,
    ContentShare, DEFAULT_TIMER_DURATION_MS, DeviceChoice, DeviceLists, EndKind, EndReason,
    HoldState, MeetingCapability, MeetingRole, MeetingTarget, MeetingTimerState, MicStatus,
    Progress, Reaction, Replacement, RosterEntry, ShareKind, SharePicker, ShareSource,
    SpeakingDetector, StatsSample, VideoHub, VideoWant,
};
use teams_core::RecordingPolicy;
use tokio::sync::mpsc::UnboundedSender;

use super::background::BackgroundPick;
use super::breakout_board::BreakoutBoard;
use super::bubbles::ChatBubble;
use super::caption_style::CaptionHeight;
use super::fullscreen::FullscreenState;
use super::health::{HealthBanner, HealthState};
use super::meeting_info::MeetingInfo;
use super::options_dialog::OptionsDialog;
use super::pictures::CallPictures;
use super::push_to_talk::PushToTalk;
use super::report::SharedRecorder;
use super::share_view::ShareStage;
use super::speaker_level::SpeakerLevel;
use super::stage_layout::{
    FILMSTRIP_MAX, GALLERY_MAX, RECENT_SPEAKER, SPEAKER_HOLD, VisibleRotation, first_page_size,
    split_overflow,
};
use super::transcript::{Transcript, TranscriptEntry};
use super::view_settings::{CallLayout, ViewSettings};

pub const ECHO_NAME: &str = "Teams echo";
pub const ECHO_MRI: &str = calling::signaling::ECHO_BOT_MRI;
const ORGID_PREFIX: &str = "8:orgid:";
const LIVE_PREFIX: &str = "8:live:";

pub(crate) fn user_id_from_mri(mri: &str) -> Option<String> {
    mri.strip_prefix(ORGID_PREFIX)
        .or_else(|| mri.strip_prefix(LIVE_PREFIX))
        .map(str::to_owned)
}
const BOT_PREFIX: &str = "28:";
/// Teams numbers the raised hands on the tiles up to here.
const LAST_NUMBERED_HAND: usize = 20;
const AVATAR_SHARE: f32 = 0.42;
const MIN_AVATAR: f32 = 32.;
const MAX_AVATAR: f32 = 96.;
pub const REACTION_SHOWN: Duration = Duration::from_secs(3);
const OWN_ECHO_WINDOW: Duration = Duration::from_secs(2);
pub const CAPTION_SHOWN: Duration = Duration::from_secs(4);

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PendingRoom {
    pub address: String,
    pub name: String,
    pub nearby: Option<calling::nearby_rooms::NearbyRoom>,
}

pub struct ActiveCall {
    pub id: u64,
    pub model: CallModel,
    pub commands: UnboundedSender<CallCommand>,
    pub viewing: bool,
    pub conversation_id: Option<String>,
    pub video: Arc<VideoHub>,
    pub pictures: CallPictures,
    pub pictures_taken: Option<Instant>,
    pub pictures_waiting: bool,
    pub stage_fullscreen: bool,
    pub fullscreen: Option<FullscreenState>,
    pub stage_size: Rc<Cell<(f32, f32)>>,
    /// Device pixels per layout pixel where the stage was last drawn.
    pub stage_scale: Rc<Cell<f32>>,
    /// When the stage was last drawn; `None` before the first time.
    pub stage_drawn: Rc<Cell<Option<Instant>>>,
    pub sent_wants: Vec<VideoWant>,
    pub share_stage: ShareStage,
    pub bubbles: Vec<ChatBubble>,
    pub share_menu_open: bool,
    /// The page that sets up a share from the camera is open.
    pub share_camera_open: bool,
    pub lobby_list_open: bool,
    pub chat_open: bool,
    pub transcript_open: bool,
    pub people_open: bool,
    pub people_scroll: gpui_kit::ScrollHandle,
    pub meeting_info_open: bool,
    pub meeting_info_scroll: gpui_kit::ScrollHandle,
    pub explicit_join_url: Option<String>,
    pub meeting_info: MeetingInfo,
    pub options_dialog: Option<OptionsDialog>,
    pub facilitator_checked: bool,
    pub options_scroll: gpui_kit::ScrollHandle,
    pub meeting_target: Option<MeetingTarget>,
    /// Selected on the pre-join screen, invited once connected.
    pub pending_room: Option<PendingRoom>,
    pub pending_move: Option<PendingMove>,
    pub pending_leave: bool,
    pub consult: Option<ConsultCall>,
    /// How another call takes over the person in this one.
    pub replacement: Option<Replacement>,
    /// The call on hold is being merged into this one. Holds the timer that gives up.
    pub merging: Option<gpui_kit::Task<()>>,
    pub push_to_talk: PushToTalk,
    pub speaker: SpeakerLevel,
    pub report: Option<SharedRecorder>,
    pub lobby_tone_at: Option<Instant>,
    /// Chosen in the menu of this meeting; `None` follows the setting.
    pub notifications_muted: Option<bool>,
    pub timer_draft_ms: u64,
    /// The time and its popover show while somebody sets the timer.
    pub timer_setup_open: bool,
    /// The timer seen counting down here: only then its end plays the chime.
    pub timer_counting: Option<u64>,
    pub alone_watch: crate::alone::AloneWatch,
    /// Everybody else left and the user is asked whether to stay: the minutes left to answer.
    pub alone_minutes: Option<u64>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct PendingMove {
    pub target: MeetingTarget,
    pub title: String,
    pub breakout: Option<BreakoutState>,
    pub explicit_join_url: Option<String>,
}

pub struct ConsultCall {
    pub target: (String, String),
    pub held_name: String,
    pub transfer: ConsultTransfer,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum ConsultTransfer {
    #[default]
    Idle,
    Pending,
    Done,
}

impl ConsultCall {
    pub fn new(target: (String, String), held_name: String) -> Self {
        ConsultCall {
            target,
            held_name,
            transfer: ConsultTransfer::Idle,
        }
    }

    pub fn banner_text(&self) -> String {
        match self.transfer {
            ConsultTransfer::Idle => app_base::ui_locale::tr_with(
                "calls.model.consult_on_hold",
                &[("name", self.held_name.as_str())],
            ),
            ConsultTransfer::Pending | ConsultTransfer::Done => app_base::ui_locale::tr_with(
                "calls.model.consult_transferring",
                &[
                    ("name", self.held_name.as_str()),
                    ("target", self.target.1.as_str()),
                ],
            ),
        }
    }
}

impl ActiveCall {
    pub fn ready_to_transfer(&self) -> bool {
        self.model.is_live()
            && self.replacement.is_some()
            && self.merging.is_none()
            && self
                .consult
                .as_ref()
                .is_some_and(|consult| consult.transfer == ConsultTransfer::Idle)
    }

    pub fn new(
        id: u64,
        model: CallModel,
        commands: UnboundedSender<CallCommand>,
        conversation_id: Option<String>,
        video: Arc<VideoHub>,
    ) -> Self {
        ActiveCall {
            id,
            model,
            commands,
            viewing: true,
            conversation_id,
            video,
            pictures: CallPictures::default(),
            pictures_taken: None,
            pictures_waiting: false,
            stage_fullscreen: false,
            fullscreen: None,
            stage_size: Rc::default(),
            stage_scale: Rc::default(),
            stage_drawn: Rc::default(),
            sent_wants: Vec::new(),
            share_stage: ShareStage::default(),
            lobby_tone_at: None,
            notifications_muted: None,
            bubbles: Vec::new(),
            share_menu_open: false,
            share_camera_open: false,
            lobby_list_open: false,
            chat_open: false,
            transcript_open: false,
            people_open: false,
            people_scroll: gpui_kit::ScrollHandle::new(),
            meeting_info_open: false,
            meeting_info_scroll: gpui_kit::ScrollHandle::new(),
            explicit_join_url: None,
            meeting_info: MeetingInfo::default(),
            options_dialog: None,
            facilitator_checked: false,
            options_scroll: gpui_kit::ScrollHandle::new(),
            meeting_target: None,
            pending_room: None,
            pending_move: None,
            pending_leave: false,
            consult: None,
            replacement: None,
            merging: None,
            push_to_talk: PushToTalk::default(),
            speaker: SpeakerLevel::default(),
            report: None,
            timer_draft_ms: DEFAULT_TIMER_DURATION_MS,
            timer_setup_open: false,
            timer_counting: None,
            alone_watch: Default::default(),
            alone_minutes: None,
        }
    }

    pub fn chat_thread(&self) -> Option<&str> {
        chat_thread(
            self.model.kind,
            self.model.meeting_chat.as_deref(),
            self.conversation_id.as_deref(),
        )
    }
}

pub fn chat_thread<'a>(
    kind: CallKind,
    meeting_chat: Option<&'a str>,
    conversation_id: Option<&'a str>,
) -> Option<&'a str> {
    match kind {
        CallKind::Meeting | CallKind::Group => meeting_chat.or(conversation_id),
        CallKind::Test | CallKind::Direct => conversation_id,
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CallKind {
    Test,
    Direct,
    Group,
    Meeting,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TileState {
    Invited,
    Present,
    InLobby,
    Left,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Tile {
    pub mri: String,
    pub user_id: Option<String>,
    pub name: String,
    /// `name` is one the person chose for this meeting.
    pub renamed: bool,
    pub muted: bool,
    pub on_hold: bool,
    pub state: TileState,
    pub invited: bool,
    pub has_video: bool,
    pub hand: Option<u64>,
    pub spotlight: Option<u64>,
    pub role: Option<MeetingRole>,
    pub limits: AttendeeLimits,
}

impl Tile {
    pub fn invited(mri: &str, name: &str) -> Tile {
        Tile {
            mri: mri.to_owned(),
            user_id: user_id_from_mri(mri),
            name: name.to_owned(),
            renamed: false,
            muted: false,
            on_hold: false,
            state: TileState::Invited,
            invited: true,
            has_video: false,
            hand: None,
            spotlight: None,
            role: None,
            limits: AttendeeLimits::default(),
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct BreakoutState {
    pub room_name: String,
    pub main: Option<MeetingTarget>,
    pub main_title: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Focus {
    pub mri: String,
    pub own: bool,
    pub spotlight: bool,
    pub pinned: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CaptionLine {
    pub id: String,
    /// The row in the transcript. Unlike the id it never repeats.
    pub row: usize,
    pub speaker: String,
    pub text: String,
    raw_text: Option<String>,
    is_final: Option<bool>,
    pub at: Instant,
}

impl CaptionLine {
    /// The words with asterisks in place of the profane ones, or as they were said.
    pub fn words(&self, filter_profanity: bool) -> &str {
        match &self.raw_text {
            Some(raw) if !filter_profanity => raw,
            _ => &self.text,
        }
    }

    /// How long the line stays. The final text of an unfinished one can come in a line of its
    /// own after `CAPTION_SHOWN`, so the unfinished one is gone by then.
    pub fn shown(&self, height: CaptionHeight) -> Duration {
        match self.is_final {
            Some(false) => CAPTION_SHOWN,
            _ => height.shown(),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TileSize {
    pub width: f32,
    pub height: f32,
    pub avatar: f32,
}

impl TileSize {
    pub fn sixteen_by_nine(width: f32) -> TileSize {
        let height = width * 9. / 16.;
        TileSize {
            width,
            height,
            avatar: (height * AVATAR_SHARE).clamp(MIN_AVATAR, MAX_AVATAR),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReactionChip {
    pub mri: String,
    pub reaction: Reaction,
    pub since: Instant,
    pub serial: u64,
}

/// The app of a window in the share menu.
#[derive(Debug, Clone)]
pub struct ListedApp {
    pub name: String,
    pub icon: Option<Arc<gpui_kit::RenderImage>>,
}

#[derive(Debug, Clone)]
pub struct CallModel {
    pub title: String,
    pub kind: CallKind,
    pub peer_name: String,
    pub state: CallState,
    pub progress: Option<Progress>,
    pub muted: bool,
    pub listen_only: bool,
    pub mic_status: MicStatus,
    pub audio_off: bool,
    pub lobby: bool,
    pub can_end_meeting: bool,
    /// A group chat's own room, opened without ringing anyone.
    pub group_room: bool,
    pub incoming: bool,
    pub input: DeviceChoice,
    pub output: DeviceChoice,
    pub devices: DeviceLists,
    pub local_speaking: bool,
    /// Lit segments of the microphone level row, 0..=`mic_meter::SEGMENTS`.
    pub mic_level: u8,
    pub remote_speaking: bool,
    pub speaking_mris: Vec<String>,
    pub connected_since: Option<Instant>,
    /// When the meeting or group call itself began, before we joined it.
    pub conversation_started: Option<Instant>,
    pub own_mri: Option<String>,
    pub tiles: Vec<Tile>,
    pub screen_sharer: Option<String>,
    pub camera_on: bool,
    pub cameras: Vec<CameraDevice>,
    pub camera: DeviceChoice,
    pub share_picker: SharePicker,
    pub local_share_source: Option<ShareSource>,
    pub share_sources: Vec<ShareSource>,
    /// Counts the lists that came, so a command knows when a new one is there.
    pub share_lists: u64,
    pub share_thumbnails: Vec<(ShareSource, Arc<gpui_kit::RenderImage>)>,
    pub share_apps: Vec<(u64, ListedApp)>,
    /// A click on a person while content is shared: the people fill the stage and the content is
    /// small above them, until a click on it.
    pub(super) content_aside: bool,
    pub last_sample: Option<StatsSample>,
    pub share_sound: bool,
    pub share_paused: bool,
    pub own_hand: Option<u64>,
    pub own_spotlight: Option<u64>,
    pub organizer: bool,
    pub own_role: Option<MeetingRole>,
    /// The own name in this meeting, when it was changed.
    pub own_renamed: Option<String>,
    pub together: super::together::Together,
    pub own_limits: AttendeeLimits,
    pub capability: MeetingCapability,
    pub pinned: Option<String>,
    /// The sign language interpreters this account chose, as MRIs.
    interpreters: Vec<String>,
    pub fit_choices: HashMap<String, bool>,
    pub captions: CaptionState,
    pub caption_lines: Vec<CaptionLine>,
    pub transcript: Transcript,
    pub caption_language: Option<String>,
    /// The language heard instead of the one of the transcript, until it is changed or closed.
    pub heard_language: Option<&'static str>,
    language_pending: bool,
    pub background: BackgroundPick,
    pub video_quality: calling::VideoQuality,
    pub recording: bool,
    pub recording_audio_only: bool,
    pub transcribing: bool,
    pub facilitator: Option<bool>,
    pub record_pending: bool,
    pub recording_policy: RecordingPolicy,
    pub meeting_tenant: Option<String>,
    pub own_tenant: Option<String>,
    pub consent_required: bool,
    pub hold: HoldState,
    pub health: HealthState,
    pub end_alert: super::meeting_alerts::EndAlert,
    pub hand_alert: super::meeting_alerts::HandAlert,
    pub spotlight_alert: super::meeting_alerts::SpotlightAlert,
    pub role_alert: super::meeting_alerts::RoleAlert,
    pub rename_alert: super::meeting_alerts::RenameAlert,
    pub lobby_mute: super::meeting_alerts::LobbyMute,
    pub whiteboard: Option<ContentShare>,
    /// The board that we share.
    pub own_board: Option<ContentShare>,
    pub meeting_timer: Option<MeetingTimerState>,
    pub interpretation: calling::Interpretation,
    pub green_room: calling::GreenRoom,
    /// The notice about interpreters was answered or closed.
    pub interpretation_told: bool,
    pub breakout: Option<BreakoutState>,
    pub breakout_board: BreakoutBoard,
    pub main_meeting: Option<MeetingTarget>,
    pub reactions: Vec<ReactionChip>,
    reaction_serial: u64,
    pub meeting_chat: Option<String>,
    /// Channel post anchor `(thread_id, message_id)` reported by signaling (`activeModalities.groupChat`).
    pub meeting_chat_post: Option<(String, String)>,
    pub view: ViewSettings,
    pub gallery_page: usize,
    /// How many people a gallery page holds, fewer in a small window.
    pub gallery_cells: usize,
    rotation: VisibleRotation,
    stage_speaker: Option<String>,
    recent_speakers: Vec<String>,
    local_detector: SpeakingDetector,
    remote_detector: SpeakingDetector,
}

impl CallModel {
    fn base(kind: CallKind, title: &str, peer_name: &str, tiles: Vec<Tile>) -> Self {
        CallModel {
            title: title.to_owned(),
            kind,
            peer_name: peer_name.to_owned(),
            state: CallState::Connecting,
            progress: None,
            muted: false,
            listen_only: false,
            mic_status: MicStatus::Ready,
            audio_off: false,
            lobby: false,
            can_end_meeting: false,
            group_room: false,
            incoming: false,
            input: DeviceChoice::SystemDefault,
            output: DeviceChoice::SystemDefault,
            devices: DeviceLists::default(),
            local_speaking: false,
            mic_level: 0,
            remote_speaking: false,
            speaking_mris: Vec::new(),
            connected_since: None,
            conversation_started: None,
            own_mri: None,
            tiles,
            screen_sharer: None,
            camera_on: false,
            cameras: Vec::new(),
            camera: DeviceChoice::SystemDefault,
            share_picker: SharePicker::List,
            local_share_source: None,
            share_sources: Vec::new(),
            share_lists: 0,
            share_thumbnails: Vec::new(),
            share_apps: Vec::new(),
            content_aside: false,
            last_sample: None,
            share_sound: false,
            share_paused: false,
            own_hand: None,
            own_spotlight: None,
            organizer: false,
            own_role: None,
            own_renamed: None,
            together: super::together::Together::default(),
            own_limits: AttendeeLimits::default(),
            capability: MeetingCapability::default(),
            pinned: None,
            interpreters: Vec::new(),
            fit_choices: HashMap::new(),
            captions: CaptionState::Off,
            caption_lines: Vec::new(),
            transcript: Transcript::default(),
            caption_language: None,
            heard_language: None,
            language_pending: false,
            background: BackgroundPick::None,
            video_quality: calling::VideoQuality::default(),
            recording: false,
            recording_audio_only: false,
            transcribing: false,
            facilitator: None,
            record_pending: false,
            recording_policy: RecordingPolicy::default(),
            meeting_tenant: None,
            own_tenant: None,
            consent_required: false,
            hold: HoldState::Active,
            health: HealthState::default(),
            end_alert: Default::default(),
            hand_alert: Default::default(),
            spotlight_alert: Default::default(),
            role_alert: Default::default(),
            rename_alert: Default::default(),
            lobby_mute: Default::default(),
            interpretation: Default::default(),
            green_room: Default::default(),
            interpretation_told: false,
            whiteboard: None,
            own_board: None,
            meeting_timer: None,
            breakout: None,
            breakout_board: BreakoutBoard::default(),
            main_meeting: None,
            reactions: Vec::new(),
            reaction_serial: 0,
            meeting_chat: None,
            meeting_chat_post: None,
            view: ViewSettings::default(),
            gallery_page: 0,
            gallery_cells: GALLERY_MAX,
            rotation: VisibleRotation::default(),
            stage_speaker: None,
            recent_speakers: Vec::new(),
            local_detector: SpeakingDetector::default(),
            remote_detector: SpeakingDetector::default(),
        }
    }

    pub fn test() -> Self {
        Self::base(
            CallKind::Test,
            &app_base::ui_locale::tr("calls.model.test_call"),
            ECHO_NAME,
            vec![Tile::invited(ECHO_MRI, ECHO_NAME)],
        )
    }

    pub fn people(title: &str, callees: &[(String, String)]) -> Self {
        let kind = if callees.len() == 1 {
            CallKind::Direct
        } else {
            CallKind::Group
        };
        let peer_name = match callees {
            [(_, name)] => name.clone(),
            _ => title.to_owned(),
        };
        let tiles = callees
            .iter()
            .map(|(mri, name)| Tile::invited(mri, name))
            .collect();
        Self::base(kind, title, &peer_name, tiles)
    }

    pub fn meeting(title: &str, can_end_meeting: bool) -> Self {
        let mut model = Self::base(CallKind::Meeting, title, title, Vec::new());
        model.can_end_meeting = can_end_meeting;
        model
    }

    pub fn incoming(title: &str, caller_mri: &str, caller_name: &str) -> Self {
        let mut model = Self::base(
            CallKind::Direct,
            title,
            caller_name,
            vec![Tile {
                state: TileState::Present,
                ..Tile::invited(caller_mri, caller_name)
            }],
        );
        model.incoming = true;
        model
    }

    pub fn apply(&mut self, update: CallUpdate) {
        match update {
            CallUpdate::State(state) => {
                if let Some(since) = state.started_at() {
                    self.connected_since = Some(since);
                }
                if !matches!(state, CallState::Connected { .. }) {
                    self.silence();
                }
                self.state = state;
            }
            CallUpdate::Muted(muted) => {
                self.muted = muted;
                if muted {
                    self.local_speaking = false;
                    self.mic_level = 0;
                    self.local_detector.reset();
                }
            }
            CallUpdate::Levels { local, remote } => {
                self.local_speaking = !self.muted && self.local_detector.update(local);
                // Nobody hears the microphone while muted, on hold or
                // reconnecting, so the row stays dark although levels come.
                let sending = !self.muted
                    && self.hold == HoldState::Active
                    && matches!(self.state, CallState::Connected { .. });
                self.mic_level = if sending {
                    crate::mic_meter::segments(local)
                } else {
                    0
                };
                self.remote_speaking = self.remote_detector.update(remote);
            }
            CallUpdate::Devices(devices) => self.devices = devices,
            CallUpdate::Selected { input, output } => {
                self.input = input;
                self.output = output;
            }
            CallUpdate::ListenOnly(listen_only) => self.listen_only = listen_only,
            CallUpdate::Microphone(status) => self.mic_status = status,
            CallUpdate::Stats { .. } => {}
            CallUpdate::Progress(progress) => self.progress = Some(progress),
            CallUpdate::Roster(entries) => {
                self.apply_roster(&entries);
                self.refresh_layout(Instant::now());
            }
            CallUpdate::Speakers(mris) => {
                self.speaking_mris = mris;
                self.refresh_layout(Instant::now());
            }
            CallUpdate::Lobby(lobby) => self.lobby = lobby,
            CallUpdate::OwnIdentity { mri } => self.own_mri = Some(mri),
            CallUpdate::ScreenShare(sharer) => {
                self.screen_sharer = sharer;
                self.content_aside &= self.has_content();
            }
            CallUpdate::VideoReady | CallUpdate::VideoStopped(_) | CallUpdate::Notice(_) => {}
            CallUpdate::Camera(on) => self.camera_on = on,
            CallUpdate::Cameras(cameras) => self.cameras = cameras,
            CallUpdate::LocalShare(source) => {
                if source.is_none() {
                    self.share_sound = false;
                    self.share_paused = false;
                }
                self.local_share_source = source;
            }
            CallUpdate::SharePicker(picker) => self.share_picker = picker,
            CallUpdate::ShareSources(sources) => {
                self.share_thumbnails
                    .retain(|(source, _)| sources.contains(source));
                self.share_sources = sources;
                self.share_lists += 1;
            }
            CallUpdate::ShareApps(apps) => {
                self.share_apps = apps
                    .into_iter()
                    .map(|(window, app)| {
                        let icon = app.icon.and_then(crate::pictures::render_image);
                        let name = app.name;
                        (window, ListedApp { name, icon })
                    })
                    .collect();
            }
            CallUpdate::ShareThumbnail { source, picture } => {
                if let Some(image) = crate::pictures::render_image((*picture).clone()) {
                    self.share_thumbnails.retain(|(known, _)| *known != source);
                    self.share_thumbnails.push((source, image));
                }
            }
            CallUpdate::ShareSound(active) => self.share_sound = active,
            CallUpdate::SharePaused(paused) => self.share_paused = paused,
            CallUpdate::OwnHand(rank) => self.own_hand = rank,
            CallUpdate::Reaction { mri, reaction } => {
                self.note_reaction(mri, reaction, Instant::now())
            }
            CallUpdate::InviteFailed(mris) => self
                .tiles
                .retain(|tile| tile.state != TileState::Invited || !mris.contains(&tile.mri)),
            CallUpdate::MeetingChat(thread) => {
                let trimmed = thread.trim();
                if trimmed.is_empty() {
                    return;
                }
                if self
                    .meeting_chat_post
                    .as_ref()
                    .is_some_and(|(post_thread, _)| post_thread != trimmed)
                {
                    self.meeting_chat_post = None;
                }
                self.meeting_chat = Some(trimmed.to_owned());
            }
            CallUpdate::MeetingChatPost {
                thread_id,
                message_id,
            } => {
                let thread_id = thread_id.trim();
                let message_id = message_id.trim();
                if !thread_id.is_empty()
                    && !message_id.is_empty()
                    && message_id != "0"
                    && self
                        .meeting_chat
                        .as_deref()
                        .is_none_or(|current| current == thread_id)
                {
                    self.meeting_chat_post = Some((thread_id.to_owned(), message_id.to_owned()));
                }
            }
            CallUpdate::Captions(state) => {
                if state != CaptionState::On {
                    self.caption_lines.clear();
                }
                self.captions = state;
            }
            CallUpdate::Caption(entry) => self.note_caption(entry, Instant::now()),
            CallUpdate::Recording(on) => self.recording = on,
            CallUpdate::RecordingAudioOnly(audio_only) => self.recording_audio_only = audio_only,
            CallUpdate::Transcribing(on) => {
                self.transcribing = on;
                if !on {
                    self.heard_language = None;
                }
            }
            CallUpdate::SpokenLanguage(tag) => {
                if !self.language_pending {
                    self.caption_language = calling::spoken_language(&tag).map(str::to_owned);
                }
                self.heard_language = None;
            }
            CallUpdate::LanguageDetected { .. } => {}
            CallUpdate::RecordingPending(pending) => self.record_pending = pending,
            CallUpdate::CaptureStarted(_) => {}
            CallUpdate::MeetingTenant(tenant) => self.meeting_tenant = Some(tenant),
            CallUpdate::ConsentRequired(required) => self.consent_required = required,
            CallUpdate::Hold(hold) => {
                self.hold = hold;
                // Nobody hears the microphone on hold: the row goes dark at
                // once, not with the next level tick.
                if hold != HoldState::Active {
                    self.mic_level = 0;
                }
            }
            CallUpdate::Health(health) => self.health.apply(health),
            CallUpdate::IncomingVideo(enabled) => self.health.incoming_video = enabled,
            CallUpdate::Whiteboard(share) => {
                self.whiteboard = share;
                self.content_aside &= self.has_content();
            }
            CallUpdate::AppNotShared(_) => {}
            CallUpdate::OwnBoard(share) => {
                self.own_board = share;
                self.content_aside &= self.has_content();
            }
            CallUpdate::MeetingTimer(timer) => {
                self.meeting_timer = timer.is_active().then_some(timer);
            }
            CallUpdate::Interpretation(interpretation) => self.interpretation = interpretation,
            CallUpdate::GreenRoom(green_room) => self.green_room = green_room,
            CallUpdate::Capability(capability) => self.capability = capability,
            CallUpdate::BreakoutRooms(result) => self.breakout_board.settle(result),
            CallUpdate::BreakoutManagers(managers) => self.breakout_board.managers = managers,
            CallUpdate::OpenBreakoutRooms(threads) => self.breakout_board.set_open(threads),
            CallUpdate::BreakoutRoom { main } => self.main_meeting = Some(main),
            CallUpdate::Sample(sample) => self.last_sample = Some(sample),
            CallUpdate::MeetingOptions(Ok(options))
            | CallUpdate::MeetingOptionsSaved(Ok(options)) => {
                self.facilitator = options.facilitator;
            }
            CallUpdate::Facilitator(on) => self.facilitator = Some(on),
            CallUpdate::BlurTiming(_)
            | CallUpdate::HeldForSwitch
            | CallUpdate::Diagnostics(_)
            | CallUpdate::Organizer { .. }
            | CallUpdate::MeetingOptions(Err(_))
            | CallUpdate::MeetingOptionsSaved(Err(_))
            | CallUpdate::WhiteboardUrl(_)
            | CallUpdate::TogetherScene(_)
            | CallUpdate::TogetherSeats(_)
            | CallUpdate::BreakoutMove(_)
            | CallUpdate::ReplacementLink(_)
            | CallUpdate::TransferResult { .. }
            | CallUpdate::MergeResult { .. } => {}
        }
    }

    pub fn note_caption(&mut self, entry: CaptionEntry, at: Instant) {
        if self.captions == CaptionState::Off {
            return;
        }
        let speaker = if entry.display_name.is_empty() {
            app_base::ui_locale::tr("calls.model.someone")
        } else {
            entry.display_name
        };
        let offset = self
            .connected_since
            .map_or(Duration::ZERO, |since| at.saturating_duration_since(since));
        let Some((row, saved)) = self.transcript.note(TranscriptEntry {
            id: entry.id,
            id_source: entry.id_source,
            speaker,
            text: entry.text,
            offset,
            user_id: entry.user_id,
            is_final: entry.is_final,
            updated: at,
        }) else {
            return;
        };
        let line = CaptionLine {
            id: saved.id.clone(),
            row,
            speaker: saved.speaker.clone(),
            text: saved.text.clone(),
            raw_text: entry.raw_text,
            is_final: saved.is_final,
            at: saved.updated,
        };
        self.caption_lines.retain(|old| old.row != row);
        let position = self.caption_lines.partition_point(|old| old.row < row);
        self.caption_lines.insert(position, line);
        let height = self.view.caption_height;
        while self.caption_lines.len() > height.captions() {
            // A refreshed earlier row can outlive the row below it.
            let expired = self
                .caption_lines
                .iter()
                .position(|old| at.saturating_duration_since(old.at) >= old.shown(height));
            // With room for one line, the person who spoke last has it.
            let oldest = || {
                let lines = self.caption_lines.iter().enumerate();
                let single = height.captions() == 1;
                lines
                    .min_by_key(|(index, line)| (single.then_some(line.at), *index))
                    .map_or(0, |(index, _)| index)
            };
            self.caption_lines.remove(expired.unwrap_or_else(oldest));
        }
    }

    pub fn visible_captions(&self, now: Instant) -> Vec<&CaptionLine> {
        let height = self.view.caption_height;
        let mut lines: Vec<&CaptionLine> = self
            .caption_lines
            .iter()
            .filter(|line| now.saturating_duration_since(line.at) < line.shown(height))
            .collect();
        if height.captions() == 1 {
            return lines
                .into_iter()
                .max_by_key(|line| line.at)
                .into_iter()
                .collect();
        }
        lines.split_off(lines.len().saturating_sub(height.captions()))
    }

    pub fn choose_caption_language(&mut self, tag: &str) {
        self.caption_language = Some(tag.to_owned());
        self.language_pending = true;
        self.heard_language = None;
    }

    pub fn take_ready_caption_language(&mut self) -> Option<String> {
        if self.language_pending && (self.captions == CaptionState::On || self.transcribing) {
            self.language_pending = false;
            return self.caption_language.clone();
        }
        None
    }

    /// As in Teams: one-to-one calls have a policy of their own, everything else follows the
    /// one for meetings.
    pub fn captions_allowed(&self) -> bool {
        match self.kind {
            CallKind::Meeting => self.is_active() && self.recording_policy.meeting_captions,
            CallKind::Group => self.is_live() && self.recording_policy.meeting_captions,
            CallKind::Direct => self.is_live() && self.recording_policy.call_captions,
            CallKind::Test => false,
        }
    }

    pub fn captions_on(&self) -> bool {
        matches!(self.captions, CaptionState::Starting | CaptionState::On)
    }

    fn silence(&mut self) {
        self.local_speaking = false;
        self.mic_level = 0;
        self.remote_speaking = false;
        self.speaking_mris.clear();
        self.local_detector.reset();
        self.remote_detector.reset();
    }

    pub fn note_reaction(&mut self, mri: String, reaction: Reaction, at: Instant) {
        let own_echo = Some(&mri) == self.own_mri.as_ref()
            && self.reactions.iter().any(|chip| {
                chip.mri == mri
                    && chip.reaction == reaction
                    && at.saturating_duration_since(chip.since) < OWN_ECHO_WINDOW
            });
        if own_echo {
            return;
        }
        self.reactions.retain(|chip| {
            chip.mri != mri && at.saturating_duration_since(chip.since) < REACTION_SHOWN
        });
        self.reaction_serial += 1;
        self.reactions.push(ReactionChip {
            mri,
            reaction,
            since: at,
            serial: self.reaction_serial,
        });
    }

    pub fn chip_of(&self, mri: &str, now: Instant) -> Option<&ReactionChip> {
        self.reactions.iter().find(|chip| {
            chip.mri == mri && now.saturating_duration_since(chip.since) < REACTION_SHOWN
        })
    }

    pub fn own_chip(&self, now: Instant) -> Option<&ReactionChip> {
        self.chip_of(self.own_mri.as_deref()?, now)
    }

    pub fn hand_position(&self, rank: u64) -> usize {
        let raised = self
            .tiles
            .iter()
            .filter_map(|tile| tile.hand)
            .chain(self.own_hand);
        1 + raised.filter(|other| *other < rank).count()
    }

    /// The number on the tile of a raised hand. `u64::MAX` stands for a rank Teams has not sent.
    pub fn hand_number(&self, rank: u64) -> Option<usize> {
        (rank != u64::MAX)
            .then(|| self.hand_position(rank))
            .filter(|position| *position <= LAST_NUMBERED_HAND)
    }

    pub fn can_manage(&self) -> bool {
        self.can_end_meeting || self.organizer
    }

    pub fn can_rename_self(&self) -> bool {
        self.kind == CallKind::Meeting && self.capability.renaming && !self.lobby
    }

    /// The attendees wait, and you are one of those who can let them in.
    pub fn can_start_meeting(&self) -> bool {
        self.is_live()
            && self.green_room.is_waiting()
            && self.own_role != Some(MeetingRole::Attendee)
    }

    pub fn organizes_meeting(&self) -> bool {
        self.kind == CallKind::Meeting && self.can_manage()
    }

    pub fn present_others(&self) -> usize {
        self.tiles
            .iter()
            .filter(|tile| tile.state == TileState::Present)
            .count()
    }

    pub fn can_invite(&self) -> bool {
        let open_to_everyone = matches!(self.kind, CallKind::Direct | CallKind::Group);
        self.is_live() && !self.lobby && (open_to_everyone || self.organizes_meeting())
    }

    pub fn tile_role(&self, mri: &str) -> Option<MeetingRole> {
        self.tiles
            .iter()
            .find(|tile| tile.mri == mri)
            .and_then(|tile| tile.role)
    }

    pub fn can_change_roles(&self, mri: &str) -> bool {
        self.organizes_meeting() && self.tile_role(mri) != Some(MeetingRole::Organizer)
    }

    pub fn attendee_allowed(&self, mri: &str, modality: calling::Modality) -> bool {
        let limits = self
            .tiles
            .iter()
            .find(|tile| tile.mri == mri)
            .map(|tile| tile.limits.clone())
            .unwrap_or_default();
        calling::modality_allowed(modality, self.capability, &limits)
    }

    pub fn can_lower_hands(&self) -> bool {
        self.can_manage()
    }

    pub fn lobby_guests(&self) -> Vec<&Tile> {
        self.tiles
            .iter()
            .filter(|tile| tile.state == TileState::InLobby)
            .collect()
    }

    pub fn lobby_mris(&self) -> Vec<String> {
        self.lobby_guests()
            .into_iter()
            .map(|tile| tile.mri.clone())
            .collect()
    }

    pub fn someone_entered_the_lobby(&self, before: &[String]) -> bool {
        self.can_admit()
            && self
                .lobby_guests()
                .iter()
                .any(|tile| !before.contains(&tile.mri))
    }

    /// Organizers, co-organizers and presenters admit from the lobby, as Teams does with its
    /// default meeting option ("Who can admit from the lobby": organizers and presenters).
    /// Attendees do not. Where the organizer limited it to organizers, the server refuses a
    /// presenter's admit.
    pub fn can_admit(&self) -> bool {
        (self.can_manage() || self.own_role == Some(MeetingRole::Presenter))
            && self.is_live()
            && !self.lobby
    }

    pub fn can_use_meeting_timer(&self) -> bool {
        self.kind == CallKind::Meeting && self.is_live() && !self.lobby
    }

    /// Organizers, co-organizers, and presenters can start, pause, reset, and cancel the timer.
    pub fn can_edit_meeting_timer(&self) -> bool {
        self.can_use_meeting_timer()
            && (self.can_manage() || self.own_role == Some(MeetingRole::Presenter))
    }

    pub fn can_toggle_facilitator(&self) -> bool {
        self.kind == CallKind::Meeting
            && self.is_live()
            && !self.lobby
            && self.organizes_meeting()
            && self.facilitator.is_some()
    }

    pub fn is_pinned(&self, mri: &str) -> bool {
        self.pinned.as_deref() == Some(mri)
    }

    pub fn toggle_pin(&mut self, mri: &str) {
        self.pinned = if self.is_pinned(mri) {
            None
        } else {
            Some(mri.to_owned())
        };
        self.refresh_layout(Instant::now());
    }

    /// Returns whether they changed.
    pub fn set_interpreters(&mut self, interpreters: Vec<String>) -> bool {
        let changed = self.interpreters != interpreters;
        if changed {
            self.interpreters = interpreters;
            self.refresh_layout(Instant::now());
        }
        changed
    }

    /// An interpreter can only be followed while their camera is on.
    fn is_shown_interpreter(&self, tile: &Tile) -> bool {
        self.kind != CallKind::Direct
            && tile.has_video
            && tile.state == TileState::Present
            && self.interpreters.contains(&tile.mri)
    }

    fn shown_interpreter(&self) -> Option<&Tile> {
        self.visible_tiles()
            .into_iter()
            .find(|tile| self.is_shown_interpreter(tile))
    }

    pub fn is_fitted(&self, mri: &str) -> bool {
        self.fit_choices
            .get(mri)
            .copied()
            .unwrap_or_else(|| self.is_one_to_one())
    }

    pub fn toggle_fit(&mut self, mri: &str) {
        let fitted = !self.is_fitted(mri);
        self.fit_choices.insert(mri.to_owned(), fitted);
    }

    pub fn is_spotlighted(&self, mri: &str) -> bool {
        self.own_mri.as_deref() == Some(mri) && self.own_spotlight.is_some()
            || self
                .tiles
                .iter()
                .any(|tile| tile.mri == mri && tile.spotlight.is_some())
    }

    pub fn focus(&self) -> Option<Focus> {
        let own = |mri: &str| self.own_mri.as_deref() == Some(mri);
        let on_stage = |mri: &str| {
            own(mri)
                || self
                    .visible_tiles()
                    .iter()
                    .any(|tile| tile.mri == mri && tile.state == TileState::Present)
        };
        if let Some(pinned) = self.pinned.as_deref().filter(|mri| on_stage(mri)) {
            return Some(Focus {
                mri: pinned.to_owned(),
                own: own(pinned),
                spotlight: self.is_spotlighted(pinned),
                pinned: true,
            });
        }
        if let Some(interpreter) = self.shown_interpreter() {
            return Some(Focus {
                mri: interpreter.mri.clone(),
                own: false,
                spotlight: interpreter.spotlight.is_some(),
                pinned: false,
            });
        }
        let remote = self
            .tiles
            .iter()
            .filter(|tile| tile.state == TileState::Present)
            .filter_map(|tile| Some((tile.spotlight?, tile.mri.as_str())));
        let (_, mri) = remote
            .chain(self.own_spotlight.zip(self.own_mri.as_deref()))
            .min_by_key(|(rank, _)| *rank)?;
        Some(Focus {
            mri: mri.to_owned(),
            own: own(mri),
            spotlight: true,
            pinned: false,
        })
    }

    pub fn raised_hands(&self) -> usize {
        self.tiles.iter().filter(|tile| tile.hand.is_some()).count()
            + usize::from(self.own_hand.is_some())
    }

    pub fn any_hand_raised(&self) -> bool {
        self.own_hand.is_some() || self.tiles.iter().any(|tile| tile.hand.is_some())
    }

    pub fn own_cell_index(&self, remote_cells: usize) -> usize {
        let Some(own) = self.own_hand else {
            return remote_cells;
        };
        let ahead = self
            .visible_tiles()
            .iter()
            .filter(|tile| tile.hand.is_some_and(|rank| rank < own))
            .count();
        ahead.min(remote_cells)
    }

    fn rename_tile_mri(&mut self, old: &str, new: &str) {
        if self.pinned.as_deref() == Some(old) {
            self.pinned = Some(new.to_owned());
        }
        if let Some(fitted) = self.fit_choices.remove(old) {
            self.fit_choices.insert(new.to_owned(), fitted);
        }
        if self.screen_sharer.as_deref() == Some(old) {
            self.screen_sharer = Some(new.to_owned());
        }
        if self.stage_speaker.as_deref() == Some(old) {
            self.stage_speaker = Some(new.to_owned());
        }
        for mri in &mut self.speaking_mris {
            if mri == old {
                *mri = new.to_owned();
            }
        }
        for mri in &mut self.recent_speakers {
            if mri == old {
                *mri = new.to_owned();
            }
        }
    }

    fn apply_roster(&mut self, entries: &[RosterEntry]) {
        let own_entry = entries
            .iter()
            .find(|entry| Some(&entry.mri) == self.own_mri.as_ref());
        if let Some(entry) = own_entry {
            self.own_hand = entry.hand.as_ref().map(|hand| hand.rank);
            self.own_spotlight = entry.spotlight.as_ref().map(|spotlight| spotlight.rank);
            self.organizer = entry.organizer;
            self.own_role = entry.role;
            self.own_renamed = entry.renamed.clone();
            self.own_limits = entry.limits.clone();
        }
        self.follow_together_bot(entries);
        let controlled = self.controls_rooms();
        // Whoever took over last controls the rooms, should an older state still be there.
        self.breakout_board.controller = entries
            .iter()
            .filter_map(|entry| Some((entry.manages_rooms.as_ref()?.rank, &entry.mri)))
            .max()
            .map(|(_, mri)| mri.clone());
        if !controlled && self.controls_rooms() {
            self.breakout_board.outdate();
        }
        let own_mri = self.own_mri.clone();
        for entry in entries
            .iter()
            .filter(|entry| Some(&entry.mri) != own_mri.as_ref())
        {
            let state = if entry.in_lobby {
                TileState::InLobby
            } else {
                TileState::Present
            };
            let entry_user_id = user_id_from_mri(&entry.mri);
            let matched_index = self.tiles.iter().position(|tile| {
                tile.mri == entry.mri || (entry_user_id.is_some() && tile.user_id == entry_user_id)
            });
            match matched_index {
                Some(index) => {
                    let tile = &mut self.tiles[index];
                    let old_mri = (tile.mri != entry.mri)
                        .then(|| std::mem::replace(&mut tile.mri, entry.mri.clone()));
                    tile.state = state;
                    tile.muted = entry.muted;
                    tile.on_hold = entry.on_hold;
                    tile.has_video = entry.has_video;
                    tile.hand = entry.hand.as_ref().map(|hand| hand.rank);
                    tile.spotlight = entry.spotlight.as_ref().map(|spotlight| spotlight.rank);
                    tile.role = entry.role;
                    tile.limits = entry.limits.clone();
                    if let Some(name) = &entry.renamed {
                        tile.name = name.clone();
                        tile.renamed = true;
                    } else if !entry.display_name.is_empty()
                        && (tile.name.is_empty() || tile.renamed)
                    {
                        tile.name = entry.display_name.clone();
                        tile.renamed = false;
                    }
                    if let Some(old_mri) = old_mri {
                        self.rename_tile_mri(&old_mri, &entry.mri);
                    }
                }
                None if entry.mri.starts_with(BOT_PREFIX) => {}
                None => self.tiles.push(Tile {
                    mri: entry.mri.clone(),
                    user_id: user_id_from_mri(&entry.mri),
                    name: entry
                        .renamed
                        .as_ref()
                        .unwrap_or(&entry.display_name)
                        .clone(),
                    renamed: entry.renamed.is_some(),
                    muted: entry.muted,
                    on_hold: entry.on_hold,
                    state,
                    invited: false,
                    has_video: entry.has_video,
                    hand: entry.hand.as_ref().map(|hand| hand.rank),
                    spotlight: entry.spotlight.as_ref().map(|spotlight| spotlight.rank),
                    role: entry.role,
                    limits: entry.limits.clone(),
                }),
            }
        }
        if self.kind == CallKind::Direct && self.present_others() > 1 {
            self.kind = CallKind::Group;
        }
        let listed = |mri: &str| {
            let mri_user = user_id_from_mri(mri);
            entries.iter().any(|entry| {
                entry.mri == mri || (mri_user.is_some() && user_id_from_mri(&entry.mri) == mri_user)
            })
        };
        if self
            .pinned
            .as_deref()
            .is_some_and(|mri| !listed(mri) && Some(mri) != own_mri.as_deref())
        {
            self.pinned = None;
        }
        self.tiles.retain_mut(|tile| {
            if listed(&tile.mri) || Some(&tile.mri) == own_mri.as_ref() {
                return true;
            }
            match (tile.invited, tile.state) {
                (true, TileState::Invited) => true,
                (true, _) if self.kind == CallKind::Direct => {
                    tile.state = TileState::Left;
                    true
                }
                _ => false,
            }
        });
    }

    pub fn visible_tiles(&self) -> Vec<&Tile> {
        let mut tiles: Vec<&Tile> = self
            .tiles
            .iter()
            .filter(|tile| tile.state != TileState::InLobby)
            .collect();
        tiles.sort_by_key(|tile| {
            let state = match tile.state {
                TileState::Present => 0,
                TileState::Invited => 1,
                _ => 2,
            };
            (
                !self.is_pinned(&tile.mri),
                !self.is_shown_interpreter(tile),
                tile.hand.is_none(),
                tile.hand.unwrap_or(0),
                state,
            )
        });
        tiles
    }

    pub fn strip_tiles(&self) -> Vec<&Tile> {
        self.layout_members()
    }

    pub fn has_content(&self) -> bool {
        self.screen_sharer.is_some() || self.whiteboard.is_some() || self.own_board.is_some()
    }

    /// We share a screen, a window or a board.
    pub fn is_presenting(&self) -> bool {
        self.local_share_source.is_some() || self.own_board.is_some()
    }

    pub fn set_content_aside(&mut self, aside: bool) {
        self.content_aside = aside && self.has_content();
    }

    pub fn content_is_aside(&self) -> bool {
        self.content_aside && self.effective_layout() != CallLayout::Content
    }

    pub fn effective_layout(&self) -> CallLayout {
        if self.shows_together() || self.shows_panorama() {
            return CallLayout::Together;
        }
        let people = match self.view.layout {
            CallLayout::Content if self.has_content() => return CallLayout::Content,
            CallLayout::Content => self.view.layout_before_content,
            layout => layout,
        };
        // Only this layout has a large tile.
        match people {
            CallLayout::Speaker => CallLayout::Speaker,
            _ if self.shown_interpreter().is_some() => CallLayout::Speaker,
            _ => CallLayout::Gallery,
        }
    }

    pub fn is_prioritized(&self, tile: &Tile) -> bool {
        self.is_pinned(&tile.mri)
            || self.is_shown_interpreter(tile)
            || tile.spotlight.is_some()
            || tile.hand.is_some()
    }

    pub fn hidden_for_no_video(&self, tile: &Tile) -> bool {
        self.view.hide_no_video
            && matches!(self.kind, CallKind::Group | CallKind::Meeting)
            && tile.state == TileState::Present
            && !tile.has_video
            && !self.is_pinned(&tile.mri)
            && !self.tile_speaking(tile)
            && !self.recent_speakers.contains(&tile.mri)
    }

    pub fn hidden_without_video(&self) -> usize {
        self.visible_tiles()
            .into_iter()
            .filter(|tile| self.hidden_for_no_video(tile))
            .count()
    }

    pub fn layout_members(&self) -> Vec<&Tile> {
        let mut tiles: Vec<&Tile> = self
            .visible_tiles()
            .into_iter()
            .filter(|tile| !self.hidden_for_no_video(tile))
            .collect();
        tiles.sort_by_key(|tile| !self.is_prioritized(tile));
        tiles
    }

    pub fn layout_tiles(&self) -> Vec<&Tile> {
        let members = self.layout_members();
        let mut ordered: Vec<&Tile> = self
            .rotation
            .order()
            .iter()
            .filter_map(|mri| members.iter().find(|tile| &tile.mri == mri).copied())
            .collect();
        ordered.extend(
            members
                .into_iter()
                .filter(|tile| !self.rotation.order().contains(&tile.mri)),
        );
        ordered
    }

    pub fn is_recent_speaker(&self, mri: &str) -> bool {
        self.recent_speakers.iter().any(|recent| recent == mri)
    }

    pub fn own_cells(&self) -> usize {
        usize::from(!self.view.hide_me)
    }

    fn rotation_capacity(&self, others: usize) -> usize {
        let cells = match self.effective_layout() {
            _ if self.has_content() && !self.content_is_aside() => return others,
            CallLayout::Speaker => FILMSTRIP_MAX,
            CallLayout::Together => return others,
            CallLayout::Gallery | CallLayout::Content => {
                return first_page_size(others, self.own_cells(), self.gallery_cells);
            }
        };
        split_overflow(others, self.own_cells(), cells).shown
    }

    pub fn refresh_layout(&mut self, now: Instant) -> bool {
        let members: Vec<String> = self
            .layout_members()
            .iter()
            .map(|tile| tile.mri.clone())
            .collect();
        let priority: Vec<String> = self
            .layout_members()
            .iter()
            .filter(|tile| self.is_prioritized(tile))
            .map(|tile| tile.mri.clone())
            .collect();
        let capacity = self.rotation_capacity(members.len());
        let speaking = self.speaking_mris.clone();
        let reordered = self
            .rotation
            .update(now, &members, &priority, &speaking, capacity);
        let recent: Vec<String> = self
            .tiles
            .iter()
            .filter(|tile| self.rotation.spoke_within(&tile.mri, now, RECENT_SPEAKER))
            .map(|tile| tile.mri.clone())
            .collect();
        let held = self.stage_speaker.as_deref().is_some_and(|mri| {
            members.iter().any(|member| member == mri)
                && self.rotation.spoke_within(mri, now, SPEAKER_HOLD)
        });
        let stage_speaker = if held {
            self.stage_speaker.clone()
        } else {
            self.rotation
                .steady_speaker(now, &members)
                .map(str::to_owned)
                .or_else(|| {
                    self.stage_speaker
                        .clone()
                        .filter(|mri| members.contains(mri))
                })
        };
        let changed =
            reordered || recent != self.recent_speakers || stage_speaker != self.stage_speaker;
        self.recent_speakers = recent;
        self.stage_speaker = stage_speaker;
        changed
    }

    pub fn speaker_focus(&self) -> Option<Focus> {
        if let Some(focus) = self.focus() {
            return Some(focus);
        }
        let tiles = self.layout_tiles();
        let spoken = self
            .stage_speaker
            .as_deref()
            .filter(|mri| tiles.iter().any(|tile| tile.mri == *mri))
            .or_else(|| {
                self.rotation
                    .last_speaker()
                    .filter(|mri| tiles.iter().any(|tile| tile.mri == *mri))
            })
            .or_else(|| tiles.first().map(|tile| tile.mri.as_str()));
        let own_mri = self.own_mri.clone().filter(|_| self.own_cells() > 0);
        let (mri, own) = match (spoken, own_mri) {
            (Some(mri), _) => (mri.to_owned(), false),
            (None, Some(own_mri)) => (own_mri, true),
            (None, None) => return None,
        };
        Some(Focus {
            mri,
            own,
            spotlight: false,
            pinned: false,
        })
    }

    /// The name of [`Self::presenter_to_replace_mri`]. Two people can have the same one.
    pub fn presenter_to_replace(&self) -> Option<String> {
        self.presenter_to_replace_mri()
            .map(|presenter| self.presenter_name(presenter))
    }

    /// Whoever a share started now would replace. `None` while nobody else presents, and while we
    /// present ourselves: then it only switches the source.
    pub fn presenter_to_replace_mri(&self) -> Option<&str> {
        if self.is_presenting() {
            return None;
        }
        let content = self
            .whiteboard
            .as_ref()
            .and_then(|share| share.presenter.as_ref())
            .filter(|presenter| Some(*presenter) != self.own_mri.as_ref());
        self.screen_sharer.as_ref().or(content).map(String::as_str)
    }

    fn presenter_name(&self, presenter: &str) -> String {
        let user = user_id_from_mri(presenter);
        self.tiles
            .iter()
            .find(|tile| {
                tile.mri == presenter || (user.is_some() && user_id_from_mri(&tile.mri) == user)
            })
            .map(|tile| tile.name.as_str())
            .filter(|name| !name.is_empty())
            .map_or_else(
                || app_base::ui_locale::tr("calls.model.someone"),
                str::to_owned,
            )
    }

    pub fn sharing_label(&self) -> Option<String> {
        let name = self.presenter_name(self.screen_sharer.as_ref()?);
        Some(app_base::ui_locale::tr_with(
            "calls.model.is_sharing",
            &[("name", name.as_str())],
        ))
    }

    pub fn whiteboard_label(&self) -> Option<String> {
        let share = self.whiteboard.as_ref()?;
        let name = share
            .presenter
            .as_deref()
            .and_then(|presenter| self.tiles.iter().find(|tile| tile.mri == presenter))
            .map(|tile| tile.name.as_str())
            .filter(|name| !name.is_empty())
            .map_or_else(
                || app_base::ui_locale::tr("calls.model.someone"),
                str::to_owned,
            );
        let key = if share.whiteboard {
            "calls.model.is_sharing_whiteboard"
        } else if share.app_id.is_some() {
            "calls.model.is_sharing_content"
        } else {
            "calls.model.is_sharing_document"
        };
        Some(app_base::ui_locale::tr_with(
            key,
            &[("name", name.as_str())],
        ))
    }

    pub fn content_share_is_whiteboard(&self) -> bool {
        self.whiteboard
            .as_ref()
            .is_some_and(|share| share.whiteboard)
    }

    pub fn content_share_subject(&self) -> Option<&str> {
        let share = self.whiteboard.as_ref()?;
        (!share.whiteboard)
            .then_some(share.subject.trim())
            .filter(|subject| !subject.is_empty())
    }

    pub fn content_share_url(&self) -> Option<&str> {
        self.whiteboard
            .as_ref()?
            .url
            .as_deref()
            .filter(|url| is_web_share_url(url))
    }

    pub fn whiteboard_url(&self) -> Option<&str> {
        self.whiteboard
            .as_ref()
            .filter(|share| share.whiteboard)?
            .url
            .as_deref()
            .filter(|url| is_web_share_url(url))
    }

    /// The board or app for the stage. What somebody else shares goes before the own one.
    pub fn shared_board(&self) -> Option<&ContentShare> {
        let share = self.whiteboard.as_ref().or(self.own_board.as_ref())?;
        (share.whiteboard || share.app_id.is_some()).then_some(share)
    }

    pub fn shows_own_board(&self) -> bool {
        self.whiteboard.is_none() && self.own_board.is_some()
    }

    pub fn health_banner(&self) -> Option<HealthBanner> {
        self.health.banner(self.background != BackgroundPick::None)
    }

    pub fn is_one_to_one(&self) -> bool {
        self.kind == CallKind::Direct
    }

    pub fn can_hold(&self) -> bool {
        self.is_one_to_one() && self.is_live() && self.hold != HoldState::Remote
    }

    pub fn can_transfer(&self) -> bool {
        self.is_one_to_one() && self.is_live() && self.hold == HoldState::Active
    }

    /// As in Teams, attendees cannot.
    pub fn can_share_app(&self) -> bool {
        self.can_open_whiteboard() && self.own_role != Some(MeetingRole::Attendee)
    }

    pub fn can_open_whiteboard(&self) -> bool {
        self.kind == CallKind::Meeting && self.is_live() && !self.lobby
    }

    pub fn tile_speaking(&self, tile: &Tile) -> bool {
        if tile.on_hold {
            return false;
        }
        if self.speaking_mris.contains(&tile.mri) {
            return true;
        }
        let only_remote = self.tiles.len() == 1;
        only_remote && tile.state != TileState::Left && self.remote_speaking
    }

    pub fn tile_caption(&self, tile: &Tile) -> Option<&'static str> {
        use crate::i18n::tr_static;
        match tile.state {
            TileState::Invited => Some(match self.progress {
                Some(Progress::Ringing) => tr_static("calls.model.ringing"),
                _ => tr_static("calls.model.calling"),
            }),
            TileState::Left => Some(tr_static("calls.model.left")),
            TileState::Present if tile.on_hold => Some(tr_static("calls.chrome.on_hold")),
            TileState::Present | TileState::InLobby => None,
        }
    }

    pub fn elapsed(&self, now: Instant) -> Option<Duration> {
        self.connected_since
            .map(|since| now.saturating_duration_since(since))
    }

    pub fn connecting_text(&self) -> &'static str {
        match (self.kind, self.progress) {
            (CallKind::Meeting, _) => crate::i18n::tr_static("calls.model.joining"),
            // A group chat's room rings nobody: no tile and no ringback, it is just joined.
            (CallKind::Group, None) if !self.incoming && self.tiles.is_empty() => {
                crate::i18n::tr_static("calls.model.joining")
            }
            (_, _) if self.incoming => crate::i18n::tr_static("calls.model.connecting"),
            (_, Some(Progress::Ringing)) => crate::i18n::tr_static("calls.model.ringing"),
            _ => crate::i18n::tr_static("calls.model.calling"),
        }
    }

    pub fn is_active(&self) -> bool {
        matches!(
            self.state,
            CallState::Connecting | CallState::Connected { .. } | CallState::Reconnecting { .. }
        )
    }

    pub fn is_connecting(&self) -> bool {
        matches!(self.state, CallState::Connecting)
    }

    pub fn is_reconnecting(&self) -> bool {
        matches!(self.state, CallState::Reconnecting { .. })
    }

    pub fn ended_reason(&self) -> Option<&EndReason> {
        match &self.state {
            CallState::Ended { reason } => Some(reason),
            _ => None,
        }
    }

    pub fn timer_text(&self, now: Instant) -> String {
        let Some(own) = self.elapsed(now) else {
            return String::new();
        };
        let whole = self
            .conversation_started
            .map_or(own, |started| now.saturating_duration_since(started));
        format_elapsed(own.max(whole))
    }

    pub fn has_reaction_controls(&self) -> bool {
        matches!(self.kind, CallKind::Group | CallKind::Meeting)
    }

    pub fn can_react(&self) -> bool {
        self.is_live() && !self.lobby
    }

    /// The microphone the call records from: the saved one, or the system default when the
    /// saved one is not listed (`calling::devices::in_use`). The menu ticks it.
    pub fn input_in_use(&self) -> DeviceChoice {
        calling::devices::in_use(&self.devices.inputs, &self.input)
    }

    /// The speaker the call plays to, by the same rule as `input_in_use`.
    pub fn output_in_use(&self) -> DeviceChoice {
        calling::devices::in_use(&self.devices.outputs, &self.output)
    }

    pub fn can_use_camera(&self) -> bool {
        !self.cameras.is_empty() && !self.turned_off_for_me(calling::Modality::Camera)
    }

    /// The camera choice the camera menu ticks: a saved camera that is not
    /// in the list runs as the default camera, so the default is ticked.
    pub fn camera_in_use(&self) -> DeviceChoice {
        calling::camera::camera_present_or_default(&self.cameras, &self.camera)
    }

    pub fn can_share(&self) -> bool {
        self.is_live() && (self.uses_portal_picker() || !self.share_sources.is_empty())
    }

    pub fn uses_portal_picker(&self) -> bool {
        self.share_picker == SharePicker::Portal
    }

    pub fn is_live(&self) -> bool {
        matches!(
            self.state,
            CallState::Connected { .. } | CallState::Reconnecting { .. }
        )
    }

    pub fn screens(&self) -> Vec<&ShareSource> {
        self.share_sources
            .iter()
            .filter(|source| source.kind == ShareKind::Screen)
            .collect()
    }

    /// The latest thumbnail of a screen or window. Matched by id and kind, not title, so an open
    /// share menu still finds it after the window's title changed.
    pub fn share_thumbnail(&self, source: &ShareSource) -> Option<Arc<gpui_kit::RenderImage>> {
        self.share_thumbnails
            .iter()
            .rev()
            .find(|(known, _)| known.id == source.id && known.kind == source.kind)
            .map(|(_, image)| image.clone())
    }

    /// The app of a listed window.
    pub fn share_app(&self, window: u64) -> Option<&ListedApp> {
        self.share_apps
            .iter()
            .find(|(known, _)| *known == window)
            .map(|(_, app)| app)
    }

    pub fn windows(&self) -> Vec<&ShareSource> {
        self.share_sources
            .iter()
            .filter(|source| source.kind == ShareKind::Window)
            .collect()
    }

    /// The user is not muted, but the others cannot hear them: the microphone still starts or
    /// did not start.
    pub fn unheard(&self) -> Option<MicStatus> {
        (!self.muted
            && self.hold == HoldState::Active
            && self.can_unmute()
            && self.mic_status != MicStatus::Ready)
            .then_some(self.mic_status)
    }

    pub fn can_unmute(&self) -> bool {
        !self.listen_only && !self.audio_off && !self.turned_off_for_me(calling::Modality::Mic)
    }

    /// The organizer does not let this attendee speak or show a picture.
    pub fn turned_off_for_me(&self, modality: calling::Modality) -> bool {
        self.own_role == Some(MeetingRole::Attendee)
            && !calling::modality_allowed(modality, self.capability, &self.own_limits)
    }
}

pub fn format_elapsed(elapsed: Duration) -> String {
    let seconds = elapsed.as_secs();
    let (hours, minutes, seconds) = (seconds / 3600, seconds / 60 % 60, seconds % 60);
    if hours > 0 {
        format!("{hours}:{minutes:02}:{seconds:02}")
    } else {
        format!("{minutes:02}:{seconds:02}")
    }
}

pub fn ended_notice(reason: &EndReason, elapsed: Option<Duration>, peer_name: &str) -> String {
    use app_base::ui_locale::{tr, tr_with};
    let ended = || match elapsed {
        Some(elapsed) => tr_with(
            "calls.model.call_ended_after",
            &[("elapsed", format_elapsed(elapsed).as_str())],
        ),
        None => tr("calls.model.call_ended"),
    };
    match reason {
        EndReason::Cancelled => tr("calls.model.call_cancelled"),
        EndReason::Dropped => tr("calls.model.end_dropped"),
        EndReason::Failed(message) => {
            let text = if message == "The call stopped unexpectedly" {
                tr("calls.model.unexpected_stop")
            } else {
                message.clone()
            };
            tr_with("calls.model.call_failed", &[("message", &text)])
        }
        EndReason::LocalHangup => ended(),
        EndReason::Remote(EndKind::Declined) => {
            tr_with("calls.model.peer_declined", &[("name", peer_name)])
        }
        EndReason::Remote(EndKind::NoAnswer) => tr("calls.model.no_answer"),
        EndReason::Remote(EndKind::Unavailable) => {
            tr_with("calls.model.peer_unavailable", &[("name", peer_name)])
        }
        EndReason::Remote(EndKind::DeniedFromLobby) => tr("calls.model.denied_from_lobby"),
        EndReason::Remote(EndKind::LobbyTimedOut) => tr("calls.model.lobby_timed_out"),
        EndReason::Remote(EndKind::MeetingFull) => tr("calls.model.meeting_full"),
        EndReason::Remote(EndKind::LobbyFull) => tr("calls.model.lobby_full"),
        EndReason::Remote(_) => ended(),
    }
}

fn is_web_share_url(raw: &str) -> bool {
    app_base::open_link::openable_url(raw)
        .is_some_and(|url| url.starts_with("https://") || url.starts_with("http://"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_camera_menu_ticks_the_default_camera_when_the_saved_one_is_gone() {
        let mut model = CallModel::test();
        model.camera = DeviceChoice::Device("0x1100000046d0892".into());
        model.apply(CallUpdate::Cameras(vec![CameraDevice {
            key: "0x8020000005ac8514".into(),
            name: "Camera".into(),
            dshow_alias: None,
        }]));
        assert_eq!(model.camera_in_use(), DeviceChoice::SystemDefault);
        model.camera = DeviceChoice::Device("0x8020000005ac8514".into());
        assert_eq!(model.camera_in_use(), model.camera);
    }

    fn audio(index: u16, guid: &str, name: &str) -> calling::AudioDevice {
        calling::AudioDevice {
            index,
            guid: guid.into(),
            name: name.into(),
        }
    }

    #[test]
    fn the_device_menus_tick_the_device_in_use() {
        let mut model = CallModel::test();
        model.input = DeviceChoice::Device("81".into());
        model.output = DeviceChoice::Device("90".into());
        // No list yet: the saved choice stays ticked.
        assert_eq!(model.input_in_use(), model.input);
        assert_eq!(model.output_in_use(), model.output);
        model.devices = DeviceLists {
            inputs: vec![
                audio(0, "", "default (BlackHole 2ch)"),
                audio(1, "81", "USB Mic"),
            ],
            outputs: vec![
                audio(0, "", "default (Speakers)"),
                audio(1, "91", "Headset"),
            ],
        };
        // Saved microphone present: it is in use.
        assert_eq!(model.input_in_use(), DeviceChoice::Device("81".into()));
        // Saved speaker gone: the system default plays.
        assert_eq!(model.output_in_use(), DeviceChoice::SystemDefault);
        // Saved microphone gone: the system default records.
        model.devices.inputs.pop();
        assert_eq!(model.input_in_use(), DeviceChoice::SystemDefault);
        // The default choice stays the default.
        model.input = DeviceChoice::SystemDefault;
        assert_eq!(model.input_in_use(), DeviceChoice::SystemDefault);
        model.output = DeviceChoice::SystemDefault;
        assert_eq!(model.output_in_use(), DeviceChoice::SystemDefault);
        // A saved key in another case ticks the listed row under its own key.
        model.output = DeviceChoice::Device("HEADSET-91".into());
        model.devices.outputs[1].guid = "headset-91".into();
        assert_eq!(
            model.output_in_use(),
            DeviceChoice::Device("headset-91".into())
        );
    }

    fn connected_model() -> CallModel {
        let mut model = CallModel::test();
        model.apply(CallUpdate::State(CallState::Connected {
            since: Instant::now(),
        }));
        model
    }

    fn entry(mri: &str, name: &str, muted: bool, in_lobby: bool) -> RosterEntry {
        RosterEntry {
            mri: mri.into(),
            display_name: name.into(),
            renamed: None,
            muted,
            on_hold: false,
            in_lobby,
            has_video: false,
            sharing: false,
            hand: None,
            spotlight: None,
            manages_rooms: None,
            organizer: false,
            role: None,
            limits: AttendeeLimits::default(),
            together_for_all: None,
            has_panorama: false,
        }
    }

    fn spotlit(mri: &str, name: &str, rank: u64) -> RosterEntry {
        RosterEntry {
            spotlight: Some(calling::Spotlight {
                state_id: format!("sp-{rank}"),
                rank,
            }),
            ..entry(mri, name, false, false)
        }
    }

    fn organizer_entry(mri: &str) -> RosterEntry {
        RosterEntry {
            organizer: true,
            ..entry(mri, "Me", false, false)
        }
    }

    fn raised(mri: &str, name: &str, rank: u64) -> RosterEntry {
        RosterEntry {
            hand: Some(calling::RaisedHand {
                state_id: format!("s-{rank}"),
                rank,
            }),
            ..entry(mri, name, false, false)
        }
    }

    fn meeting_with_me() -> CallModel {
        let mut model = CallModel::meeting("Standup", false);
        model.apply(CallUpdate::OwnIdentity {
            mri: "8:orgid:me".into(),
        });
        model
    }

    #[test]
    fn elapsed_text_is_minutes_and_seconds() {
        assert_eq!(format_elapsed(Duration::from_secs(42)), "00:42");
        assert_eq!(format_elapsed(Duration::from_secs(61)), "01:01");
        assert_eq!(format_elapsed(Duration::from_secs(3725)), "1:02:05");
    }

    #[test]
    fn levels_drive_the_speaking_rings() {
        let mut model = connected_model();
        model.apply(CallUpdate::Levels {
            local: 0.0,
            remote: 0.4,
        });
        assert!(model.remote_speaking);
        assert!(!model.local_speaking);
        model.apply(CallUpdate::Levels {
            local: 0.4,
            remote: 0.0,
        });
        assert!(model.local_speaking);
    }

    #[test]
    fn the_mic_level_follows_the_local_level_and_drops_on_mute() {
        let mut model = connected_model();
        model.apply(CallUpdate::Levels {
            local: 0.1,
            remote: 0.0,
        });
        assert_eq!(model.mic_level, crate::mic_meter::segments(0.1));
        assert!(model.mic_level > 0);
        model.apply(CallUpdate::Muted(true));
        assert_eq!(model.mic_level, 0);
        model.apply(CallUpdate::Levels {
            local: 0.1,
            remote: 0.0,
        });
        assert_eq!(model.mic_level, 0);
        model.apply(CallUpdate::Muted(false));
        model.apply(CallUpdate::Levels {
            local: 1.0,
            remote: 0.0,
        });
        assert_eq!(model.mic_level, crate::mic_meter::SEGMENTS);
        model.apply(CallUpdate::State(CallState::Reconnecting {
            since: Instant::now(),
        }));
        assert_eq!(model.mic_level, 0);
        model.apply(CallUpdate::Levels {
            local: 1.0,
            remote: 0.0,
        });
        assert_eq!(model.mic_level, 0, "no level while reconnecting");
    }

    #[test]
    fn the_mic_level_stays_dark_on_hold() {
        let mut model = connected_model();
        model.apply(CallUpdate::Levels {
            local: 1.0,
            remote: 0.0,
        });
        assert_eq!(model.mic_level, crate::mic_meter::SEGMENTS);
        model.apply(CallUpdate::Hold(HoldState::Local));
        assert_eq!(
            model.mic_level, 0,
            "dark at once when the call goes on hold"
        );
        model.apply(CallUpdate::Levels {
            local: 1.0,
            remote: 0.0,
        });
        assert_eq!(model.mic_level, 0);
    }

    #[test]
    fn muting_switches_the_local_ring_off_at_once() {
        let mut model = connected_model();
        model.apply(CallUpdate::Levels {
            local: 0.5,
            remote: 0.0,
        });
        assert!(model.local_speaking);
        model.apply(CallUpdate::Muted(true));
        assert!(!model.local_speaking);
        model.apply(CallUpdate::Levels {
            local: 0.5,
            remote: 0.0,
        });
        assert!(!model.local_speaking);
    }

    #[test]
    fn reconnecting_keeps_the_timer_and_clears_the_rings() {
        let mut model = connected_model();
        let since = model.connected_since.unwrap();
        model.apply(CallUpdate::Levels {
            local: 0.5,
            remote: 0.5,
        });
        model.apply(CallUpdate::State(CallState::Reconnecting { since }));
        assert!(model.is_reconnecting());
        assert_eq!(model.connected_since, Some(since));
        assert!(!model.remote_speaking && !model.local_speaking);
    }

    #[test]
    fn a_late_joiner_sees_how_long_the_meeting_runs() {
        let mut model = connected_model();
        let joined = model.connected_since.unwrap();
        let now = joined + Duration::from_secs(700);
        assert_eq!(model.timer_text(now), "11:40");
        model.conversation_started = Some(joined + Duration::from_secs(100));
        assert_eq!(model.timer_text(now), "11:40");
        model.connected_since = Some(joined + Duration::from_secs(640));
        assert_eq!(model.timer_text(now), "10:00");
        assert_eq!(model.elapsed(now), Some(Duration::from_secs(60)));
    }

    #[test]
    fn notices_for_every_end_reason() {
        let elapsed = Some(Duration::from_secs(42));
        let notice = |reason: EndReason, elapsed| ended_notice(&reason, elapsed, "Bea");
        assert_eq!(notice(EndReason::LocalHangup, elapsed), "Call ended 00:42");
        assert_eq!(
            notice(EndReason::Remote(EndKind::Normal), elapsed),
            "Call ended 00:42"
        );
        assert_eq!(
            notice(EndReason::Remote(EndKind::Normal), None),
            "Call ended"
        );
        assert_eq!(notice(EndReason::Cancelled, None), "Call cancelled");
        assert_eq!(notice(EndReason::Dropped, elapsed), "Call dropped");
        assert_eq!(
            notice(EndReason::Failed("no route".into()), None),
            "Call failed: no route"
        );
        assert_eq!(
            notice(EndReason::Remote(EndKind::Declined), None),
            "Bea declined"
        );
        assert_eq!(
            notice(EndReason::Remote(EndKind::NoAnswer), None),
            "No answer"
        );
        assert_eq!(
            notice(EndReason::Remote(EndKind::Unavailable), None),
            "Bea is not available"
        );
        assert_eq!(
            notice(EndReason::Remote(EndKind::Cancelled), None),
            "Call ended"
        );
        assert_eq!(
            notice(EndReason::Remote(EndKind::Other), None),
            "Call ended"
        );
        assert_eq!(
            notice(EndReason::Remote(EndKind::AnsweredElsewhere), None),
            "Call ended"
        );
    }

    #[test]
    fn the_connecting_text_follows_the_kind_of_call() {
        let mut direct = CallModel::people("Bea", &[("8:orgid:b".into(), "Bea".into())]);
        assert_eq!(direct.connecting_text(), "Calling...");
        direct.apply(CallUpdate::Progress(Progress::Ringing));
        assert_eq!(direct.connecting_text(), "Ringing");
        assert_eq!(
            CallModel::meeting("Standup", false).connecting_text(),
            "Joining..."
        );
        assert_eq!(
            CallModel::incoming("Bea", "8:orgid:b", "Bea").connecting_text(),
            "Connecting..."
        );
        assert_eq!(CallModel::test().connecting_text(), "Calling...");
        let group_ring = CallModel::people(
            "Team",
            &[
                ("8:orgid:a".into(), "Ada".into()),
                ("8:orgid:b".into(), "Bea".into()),
            ],
        );
        assert_eq!(group_ring.connecting_text(), "Calling...");
        // A group chat's room invites nobody, so it is joined, not called.
        assert_eq!(
            CallModel::people("Team", &[]).connecting_text(),
            "Joining..."
        );
    }

    #[test]
    fn an_unmuted_user_is_unheard_until_the_microphone_records() {
        let mut model = CallModel::incoming("Ada", "8:ada", "Ada");
        assert_eq!(model.unheard(), None);
        model.apply(CallUpdate::Microphone(MicStatus::Starting));
        assert_eq!(model.unheard(), Some(MicStatus::Starting));
        assert!(
            model.can_unmute(),
            "the user can still mute while it starts"
        );
        model.apply(CallUpdate::Muted(true));
        assert_eq!(model.unheard(), None);
        model.apply(CallUpdate::Muted(false));
        model.apply(CallUpdate::Microphone(MicStatus::Ready));
        assert_eq!(model.unheard(), None);
    }

    #[test]
    fn listen_only_blocks_unmuting() {
        let mut model = connected_model();
        assert!(model.can_unmute());
        model.apply(CallUpdate::ListenOnly(true));
        assert!(!model.can_unmute());
    }

    #[test]
    fn a_mic_turned_off_for_attendees_blocks_only_attendees() {
        let mut model = connected_model();
        model.apply(CallUpdate::Capability(MeetingCapability {
            attendee_mic_off: true,
            ..MeetingCapability::default()
        }));
        for (role, can_speak) in [
            (MeetingRole::Organizer, true),
            (MeetingRole::Presenter, true),
            (MeetingRole::Attendee, false),
        ] {
            model.own_role = Some(role);
            assert_eq!(model.can_unmute(), can_speak);
        }
        assert!(!model.turned_off_for_me(calling::Modality::Camera));
        model.apply(CallUpdate::Capability(MeetingCapability::default()));
        assert!(model.can_unmute());
    }

    #[test]
    fn a_call_without_audio_blocks_unmuting() {
        let mut model = connected_model();
        model.audio_off = true;
        assert!(!model.can_unmute());
    }

    #[test]
    fn callees_start_invited_and_follow_the_progress() {
        let mut model = CallModel::people("Bea", &[("8:orgid:b".into(), "Bea".into())]);
        assert_eq!(model.kind, CallKind::Direct);
        assert_eq!(model.peer_name, "Bea");
        assert_eq!(model.tile_caption(&model.tiles[0]), Some("Calling..."));
        model.apply(CallUpdate::Progress(Progress::Ringing));
        assert_eq!(model.tile_caption(&model.tiles[0]), Some("Ringing"));
        model.apply(CallUpdate::Roster(vec![entry(
            "8:orgid:b",
            "Bea",
            false,
            false,
        )]));
        assert_eq!(model.tiles[0].state, TileState::Present);
        assert_eq!(model.tile_caption(&model.tiles[0]), None);
    }

    #[test]
    fn several_callees_make_a_group_call_named_after_the_chat() {
        let model = CallModel::people(
            "Retro team",
            &[
                ("8:orgid:b".into(), "Bea".into()),
                ("8:orgid:c".into(), "Cy".into()),
            ],
        );
        assert_eq!(model.kind, CallKind::Group);
        assert_eq!(model.peer_name, "Retro team");
        assert_eq!(model.tiles.len(), 2);
    }

    #[test]
    fn roster_adds_guests_updates_mute_and_drops_leavers() {
        let mut model = meeting_with_me();
        model.apply(CallUpdate::Roster(vec![
            entry("8:orgid:me", "Me", false, false),
            entry("8:orgid:a", "Ana", true, false),
            entry("8:orgid:b", "Bo", false, false),
        ]));
        assert_eq!(model.tiles.len(), 2);
        assert!(
            model
                .tiles
                .iter()
                .find(|tile| tile.name == "Ana")
                .unwrap()
                .muted
        );
        model.apply(CallUpdate::Roster(vec![
            entry("8:orgid:me", "Me", false, false),
            entry("8:orgid:b", "Bo", false, false),
        ]));
        assert_eq!(model.tiles.len(), 1);
        assert_eq!(model.tiles[0].name, "Bo");
    }

    #[test]
    fn meeting_bots_get_no_tile_but_the_called_echo_bot_keeps_its_own() {
        let mut model = meeting_with_me();
        model.apply(CallUpdate::Roster(vec![
            entry("8:orgid:me", "Me", false, false),
            entry("8:orgid:a", "Ana", false, false),
            entry("28:bdd75849-e0a6-4cce-8fc1-d7c0d4da43e5", "", false, false),
        ]));
        let names: Vec<&str> = model
            .strip_tiles()
            .iter()
            .map(|tile| tile.name.as_str())
            .collect();
        assert_eq!(names, vec!["Ana"]);
        assert_eq!(model.present_others(), 1);
        let mut echo = CallModel::people(ECHO_NAME, &[(ECHO_MRI.into(), ECHO_NAME.into())]);
        echo.apply(CallUpdate::Roster(vec![entry(ECHO_MRI, "", false, false)]));
        assert_eq!(echo.tiles.len(), 1);
        assert_eq!(echo.tiles[0].state, TileState::Present);
    }

    #[test]
    fn an_invited_callee_who_leaves_stays_as_left() {
        let mut model = CallModel::people("Bea", &[("8:orgid:b".into(), "Bea".into())]);
        model.apply(CallUpdate::Roster(vec![entry(
            "8:orgid:b",
            "Bea",
            false,
            false,
        )]));
        model.apply(CallUpdate::Roster(Vec::new()));
        assert_eq!(model.tiles[0].state, TileState::Left);
        assert_eq!(model.tile_caption(&model.tiles[0]), Some("Left"));
    }

    #[test]
    fn a_group_callee_leaves_the_gallery_and_can_rejoin_once() {
        let ana = ("8:orgid:a".to_owned(), "Ana".to_owned());
        let bo = ("8:orgid:b".to_owned(), "Bo".to_owned());
        let mut model = CallModel::people("Group", &[ana.clone(), bo.clone()]);
        let joined = entry(&ana.0, &ana.1, false, false);
        model.apply(CallUpdate::Roster(vec![joined.clone()]));
        model.apply(CallUpdate::Roster(Vec::new()));

        assert!(model.strip_tiles().iter().all(|tile| tile.mri != ana.0));
        assert!(model.layout_tiles().iter().all(|tile| tile.mri != ana.0));
        assert_eq!(model.tiles.len(), 1);
        assert_eq!(model.tiles[0].mri, bo.0);
        assert_eq!(model.tiles[0].state, TileState::Invited);

        model.apply(CallUpdate::Roster(vec![joined.clone()]));
        model.apply(CallUpdate::Roster(vec![joined]));
        assert_eq!(model.present_others(), 1);
        assert_eq!(
            model.tiles.iter().filter(|tile| tile.mri == ana.0).count(),
            1
        );
    }

    #[test]
    fn lobby_guests_get_no_tile() {
        let mut model = meeting_with_me();
        model.apply(CallUpdate::Roster(vec![
            entry("8:orgid:a", "Ana", false, false),
            entry("8:orgid:g", "Guest", false, true),
        ]));
        let names: Vec<&str> = model
            .visible_tiles()
            .iter()
            .map(|tile| tile.name.as_str())
            .collect();
        assert_eq!(names, vec!["Ana"]);
    }

    #[test]
    fn the_lobby_flag_follows_the_call() {
        let mut model = meeting_with_me();
        model.apply(CallUpdate::Lobby(true));
        assert!(model.lobby);
        model.apply(CallUpdate::Lobby(false));
        assert!(!model.lobby);
    }

    #[test]
    fn speakers_light_their_own_tile_and_a_lone_remote_follows_the_level() {
        let mut model = meeting_with_me();
        model.apply(CallUpdate::Roster(vec![
            entry("8:orgid:a", "Ana", false, false),
            entry("8:orgid:b", "Bo", false, false),
        ]));
        model.apply(CallUpdate::State(CallState::Connected {
            since: Instant::now(),
        }));
        model.apply(CallUpdate::Speakers(vec!["8:orgid:b".into()]));
        let tiles: Vec<Tile> = model.tiles.clone();
        assert!(!model.tile_speaking(&tiles[0]));
        assert!(model.tile_speaking(&tiles[1]));
        let mut lone = CallModel::people("Bea", &[("8:orgid:b".into(), "Bea".into())]);
        lone.apply(CallUpdate::State(CallState::Connected {
            since: Instant::now(),
        }));
        lone.apply(CallUpdate::Levels {
            local: 0.0,
            remote: 0.5,
        });
        assert!(lone.tile_speaking(&lone.tiles[0].clone()));
    }

    fn crowd(count: usize) -> CallModel {
        let mut model = meeting_with_me();
        model.apply(CallUpdate::Roster(
            (0..count)
                .map(|index| {
                    entry(
                        &format!("8:orgid:p{index}"),
                        &format!("P{index}"),
                        false,
                        false,
                    )
                })
                .collect(),
        ));
        model
    }

    fn shown_mris(model: &CallModel) -> Vec<String> {
        model
            .layout_tiles()
            .iter()
            .map(|tile| tile.mri.clone())
            .collect()
    }

    #[test]
    fn the_only_other_picture_is_shown_whole_until_the_user_chooses() {
        let mut model = CallModel::people("Bea", &[("8:orgid:b".into(), "Bea".into())]);
        assert!(model.is_one_to_one());
        assert!(model.is_fitted("8:orgid:b"));
        model.toggle_fit("8:orgid:b");
        assert!(!model.is_fitted("8:orgid:b"));
    }

    #[test]
    fn fit_to_frame_is_per_tile_and_toggles_back_to_fill() {
        let mut model = meeting_with_me();
        assert!(!model.is_fitted("8:orgid:a"));
        model.toggle_fit("8:orgid:a");
        assert!(model.is_fitted("8:orgid:a"));
        assert!(!model.is_fitted("8:orgid:b"));
        model.toggle_fit("8:orgid:a");
        assert!(!model.is_fitted("8:orgid:a"));
    }

    #[test]
    fn hiding_people_without_video_keeps_speakers_and_the_pinned_person() {
        let mut model = meeting_with_me();
        model.apply(CallUpdate::Roster(vec![
            entry("8:orgid:a", "Ana", false, false),
            RosterEntry {
                has_video: true,
                ..entry("8:orgid:b", "Bo", false, false)
            },
            entry("8:orgid:c", "Cy", false, false),
        ]));
        model.view.hide_no_video = true;
        assert_eq!(model.hidden_without_video(), 2);
        assert_eq!(shown_mris(&model), vec!["8:orgid:b"]);
        model.apply(CallUpdate::Speakers(vec!["8:orgid:a".into()]));
        assert_eq!(model.hidden_without_video(), 1);
        assert!(shown_mris(&model).contains(&"8:orgid:a".to_owned()));
        model.toggle_pin("8:orgid:c");
        assert_eq!(model.hidden_without_video(), 0);
    }

    #[test]
    fn people_without_video_stay_in_one_to_one_calls() {
        let mut model = CallModel::people("Bea", &[("8:orgid:b".into(), "Bea".into())]);
        model.view.hide_no_video = true;
        model.apply(CallUpdate::Roster(vec![entry(
            "8:orgid:b",
            "Bea",
            false,
            false,
        )]));
        assert_eq!(model.hidden_without_video(), 0);
    }

    #[test]
    fn focus_on_content_falls_back_to_the_previous_layout_when_the_share_ends() {
        let mut model = meeting_with_me();
        model.view.choose(CallLayout::Speaker);
        model.view.choose(CallLayout::Content);
        assert_eq!(model.effective_layout(), CallLayout::Speaker);
        model.apply(CallUpdate::ScreenShare(Some("8:orgid:a".into())));
        assert_eq!(model.effective_layout(), CallLayout::Content);
        model.apply(CallUpdate::ScreenShare(None));
        assert_eq!(model.effective_layout(), CallLayout::Speaker);
    }

    #[test]
    fn the_speaker_stage_follows_the_active_speaker_and_keeps_the_last_one() {
        let mut model = crowd(3);
        model.apply(CallUpdate::Speakers(vec!["8:orgid:p1".into()]));
        assert_eq!(model.speaker_focus().unwrap().mri, "8:orgid:p1");
        model.apply(CallUpdate::Speakers(Vec::new()));
        assert_eq!(model.speaker_focus().unwrap().mri, "8:orgid:p1");
        model.toggle_pin("8:orgid:p2");
        let focus = model.speaker_focus().unwrap();
        assert_eq!((focus.mri.as_str(), focus.pinned), ("8:orgid:p2", true));
    }

    #[test]
    fn a_chosen_interpreter_stays_large_while_their_camera_is_on() {
        let mut model = meeting_with_me();
        let roster = |has_video| {
            CallUpdate::Roster(vec![
                entry("8:orgid:a", "Ana", false, false),
                RosterEntry {
                    has_video,
                    ..entry("8:orgid:b", "Bo", false, false)
                },
            ])
        };
        let large = |model: &CallModel| model.focus().map(|focus| focus.mri);
        model.apply(roster(true));
        assert_eq!(large(&model), None);
        assert_eq!(model.effective_layout(), CallLayout::Gallery);
        assert!(model.set_interpreters(vec!["8:orgid:b".into()]));
        assert_eq!(model.effective_layout(), CallLayout::Speaker);
        assert_eq!(large(&model).as_deref(), Some("8:orgid:b"));
        assert_eq!(model.layout_members()[0].mri, "8:orgid:b");
        model.toggle_pin("8:orgid:a");
        assert_eq!(large(&model).as_deref(), Some("8:orgid:a"));
        model.toggle_pin("8:orgid:a");
        model.apply(roster(false));
        assert_eq!(large(&model), None);
        assert_eq!(model.effective_layout(), CallLayout::Gallery);
    }

    #[test]
    fn a_pinned_person_outside_the_grid_moves_into_it() {
        let mut model = crowd(12);
        let grid = first_page_size(12, 1, GALLERY_MAX);
        assert_eq!(grid, 8);
        assert!(!shown_mris(&model)[..grid].contains(&"8:orgid:p11".to_owned()));
        model.toggle_pin("8:orgid:p11");
        assert!(shown_mris(&model)[..grid].contains(&"8:orgid:p11".to_owned()));
        assert_eq!(model.layout_tiles().len(), 12);
    }

    #[test]
    fn hiding_me_frees_a_grid_cell() {
        let mut model = crowd(12);
        assert_eq!(model.own_cells(), 1);
        model.view.hide_me = true;
        assert_eq!(model.own_cells(), 0);
        assert_eq!(first_page_size(12, model.own_cells(), GALLERY_MAX), 9);
    }

    #[test]
    fn the_stage_label_names_the_sharer_and_speaking_keeps_strip_positions() {
        let mut model = meeting_with_me();
        model.apply(CallUpdate::Roster(vec![
            entry("8:orgid:a", "Ana", false, false),
            entry("8:orgid:b", "Bo", false, false),
        ]));
        assert_eq!(model.sharing_label(), None);
        model.apply(CallUpdate::ScreenShare(Some("8:orgid:b".into())));
        assert_eq!(model.sharing_label().as_deref(), Some("Bo is sharing"));
        model.apply(CallUpdate::State(CallState::Connected {
            since: Instant::now(),
        }));
        model.apply(CallUpdate::Speakers(vec!["8:orgid:b".into()]));
        let names: Vec<&str> = model
            .strip_tiles()
            .iter()
            .map(|tile| tile.name.as_str())
            .collect();
        assert_eq!(names, vec!["Ana", "Bo"]);
        model.apply(CallUpdate::ScreenShare(None));
        assert_eq!(model.sharing_label(), None);
    }

    #[test]
    fn roster_entries_carry_the_camera_flag_to_the_tile() {
        let mut model = meeting_with_me();
        let mut with_camera = entry("8:orgid:a", "Ana", false, false);
        with_camera.has_video = true;
        model.apply(CallUpdate::Roster(vec![with_camera]));
        assert!(model.tiles[0].has_video);
        model.apply(CallUpdate::Roster(vec![entry(
            "8:orgid:a",
            "Ana",
            false,
            false,
        )]));
        assert!(!model.tiles[0].has_video);
    }

    #[test]
    fn present_guests_sort_before_waiting_ones() {
        let mut model = CallModel::people(
            "Group",
            &[
                ("8:orgid:b".into(), "Bea".into()),
                ("8:orgid:c".into(), "Cy".into()),
            ],
        );
        model.apply(CallUpdate::Roster(vec![entry(
            "8:orgid:c",
            "Cy",
            false,
            false,
        )]));
        let names: Vec<&str> = model
            .visible_tiles()
            .iter()
            .map(|tile| tile.name.as_str())
            .collect();
        assert_eq!(names, vec!["Cy", "Bea"]);
    }

    #[test]
    fn raised_hands_get_queue_positions_by_raise_time_and_sort_first() {
        let mut model = meeting_with_me();
        model.apply(CallUpdate::Roster(vec![
            entry("8:orgid:a", "Ana", false, false),
            raised("8:orgid:b", "Bo", 9),
            raised("8:orgid:c", "Cy", 4),
            raised("8:orgid:me", "Me", 6),
        ]));
        assert_eq!(model.own_hand, Some(6));
        assert!(model.any_hand_raised());
        let names: Vec<&str> = model
            .visible_tiles()
            .iter()
            .map(|tile| tile.name.as_str())
            .collect();
        assert_eq!(names, vec!["Cy", "Bo", "Ana"]);
        let positions: Vec<usize> = [4, 6, 9]
            .into_iter()
            .map(|rank| model.hand_position(rank))
            .collect();
        assert_eq!(positions, vec![1, 2, 3]);
        assert_eq!(model.own_cell_index(3), 1);
        let strip: Vec<&str> = model
            .strip_tiles()
            .iter()
            .map(|tile| tile.name.as_str())
            .collect();
        assert_eq!(strip, vec!["Cy", "Bo", "Ana"]);
    }

    #[test]
    fn raised_hands_are_numbered_up_to_twenty() {
        let mut model = meeting_with_me();
        model.tiles = (1..=22)
            .map(|rank| Tile {
                hand: Some(rank * 10),
                ..Tile::invited(&format!("8:orgid:p{rank}"), "Guest")
            })
            .collect();
        let numbers = [10, 200, 210, 220].map(|rank| model.hand_number(rank));
        assert_eq!(numbers, [Some(1), Some(20), None, None]);
        model.own_hand = Some(15);
        let numbers = [10, 15, 190, 200].map(|rank| model.hand_number(rank));
        assert_eq!(numbers, [Some(1), Some(2), Some(20), None]);
    }

    #[test]
    fn the_own_hand_gets_its_number_when_teams_sends_the_rank() {
        let mut model = meeting_with_me();
        model.apply(CallUpdate::Roster(vec![raised("8:orgid:b", "Bo", 9)]));
        model.own_hand = Some(u64::MAX);
        assert_eq!(model.hand_number(u64::MAX), None);
        assert_eq!(model.hand_number(9), Some(1));
        model.apply(CallUpdate::OwnHand(Some(12)));
        assert_eq!(
            model.own_hand.and_then(|rank| model.hand_number(rank)),
            Some(2)
        );
    }

    #[test]
    fn a_roster_without_the_own_entry_keeps_the_own_hand() {
        let mut model = meeting_with_me();
        model.apply(CallUpdate::OwnHand(Some(5)));
        model.apply(CallUpdate::Roster(vec![entry(
            "8:orgid:a",
            "Ana",
            false,
            false,
        )]));
        assert_eq!(model.own_hand, Some(5));
        model.apply(CallUpdate::Roster(vec![entry(
            "8:orgid:me",
            "Me",
            false,
            false,
        )]));
        assert_eq!(model.own_hand, None);
    }

    #[test]
    fn reaction_controls_show_in_group_calls_and_meetings_only() {
        let mut model = CallModel::test();
        for (kind, expected) in [
            (CallKind::Test, false),
            (CallKind::Direct, false),
            (CallKind::Group, true),
            (CallKind::Meeting, true),
        ] {
            model.kind = kind;
            assert_eq!(model.has_reaction_controls(), expected);
        }
    }

    #[test]
    fn the_server_echo_of_an_own_reaction_does_not_restart_the_chip() {
        let mut model = meeting_with_me();
        let start = Instant::now();
        model.note_reaction("8:orgid:me".into(), Reaction::Like, start);
        let serial = model.reactions[0].serial;
        model.note_reaction(
            "8:orgid:me".into(),
            Reaction::Like,
            start + Duration::from_millis(1500),
        );
        assert_eq!(model.reactions.len(), 1);
        assert_eq!(model.reactions[0].serial, serial);
        model.note_reaction(
            "8:orgid:me".into(),
            Reaction::Heart,
            start + Duration::from_millis(1600),
        );
        assert_eq!(model.reactions[0].reaction, Reaction::Heart);
        model.note_reaction(
            "8:orgid:me".into(),
            Reaction::Heart,
            start + Duration::from_secs(4),
        );
        assert_ne!(model.reactions[0].serial, serial);
    }

    #[test]
    fn another_persons_repeated_reaction_restarts_the_chip() {
        let mut model = meeting_with_me();
        let start = Instant::now();
        model.note_reaction("8:orgid:a".into(), Reaction::Like, start);
        let serial = model.reactions[0].serial;
        model.note_reaction(
            "8:orgid:a".into(),
            Reaction::Like,
            start + Duration::from_secs(1),
        );
        assert_ne!(model.reactions[0].serial, serial);
    }

    #[test]
    fn lowering_clears_the_hand_everywhere() {
        let mut model = meeting_with_me();
        model.apply(CallUpdate::Roster(vec![
            raised("8:orgid:a", "Ana", 1),
            raised("8:orgid:me", "Me", 2),
        ]));
        model.apply(CallUpdate::Roster(vec![
            entry("8:orgid:a", "Ana", false, false),
            entry("8:orgid:me", "Me", false, false),
        ]));
        assert!(!model.any_hand_raised());
        assert_eq!(model.own_cell_index(1), 1);
    }

    #[test]
    fn only_organizers_may_lower_hands() {
        assert!(!CallModel::meeting("Standup", false).can_lower_hands());
        assert!(CallModel::meeting("Standup", true).can_lower_hands());
    }

    #[test]
    fn a_reaction_shows_for_three_seconds_on_its_sender_and_the_latest_wins() {
        let mut model = meeting_with_me();
        let start = Instant::now();
        model.note_reaction("8:orgid:a".into(), Reaction::Heart, start);
        model.note_reaction("8:orgid:me".into(), Reaction::Like, start);
        let reaction_at = |model: &CallModel, mri: &str, seconds: u64| {
            model
                .chip_of(mri, start + Duration::from_secs(seconds))
                .map(|chip| chip.reaction.clone())
        };
        assert_eq!(reaction_at(&model, "8:orgid:a", 2), Some(Reaction::Heart));
        assert_eq!(
            model
                .own_chip(start + Duration::from_secs(2))
                .map(|chip| chip.reaction.clone()),
            Some(Reaction::Like)
        );
        assert_eq!(reaction_at(&model, "8:orgid:a", 3), None);
        model.note_reaction(
            "8:orgid:a".into(),
            Reaction::Laugh,
            start + Duration::from_secs(1),
        );
        assert_eq!(reaction_at(&model, "8:orgid:a", 2), Some(Reaction::Laugh));
        assert_eq!(model.reactions.len(), 2);
    }

    #[test]
    fn the_chat_panel_picks_the_meeting_thread_or_the_call_chat() {
        assert_eq!(
            chat_thread(CallKind::Meeting, Some("19:meeting_x"), Some("19:list")),
            Some("19:meeting_x")
        );
        assert_eq!(
            chat_thread(CallKind::Meeting, None, Some("19:list")),
            Some("19:list")
        );
        assert_eq!(
            chat_thread(CallKind::Direct, Some("19:meeting_x"), Some("19:dm")),
            Some("19:dm")
        );
        assert_eq!(
            chat_thread(CallKind::Group, None, Some("19:group")),
            Some("19:group")
        );
        assert_eq!(
            chat_thread(CallKind::Group, Some("19:meeting_x"), Some("19:channel")),
            Some("19:meeting_x")
        );
        assert_eq!(chat_thread(CallKind::Test, None, None), None);
    }

    #[test]
    fn a_failed_invite_takes_the_calling_tile_away() {
        let mut model = connected_model();
        let before = model.tiles.len();
        model.tiles.push(Tile::invited("8:orgid:room", "Aurora"));
        model.tiles.push(Tile::invited("8:orgid:guest", "Gus"));
        model.apply(CallUpdate::InviteFailed(vec!["8:orgid:room".into()]));
        assert_eq!(model.tiles.len(), before + 1);
        assert!(model.tiles.iter().all(|tile| tile.mri != "8:orgid:room"));
    }

    #[test]
    fn meeting_chat_post_stays_paired_with_active_meeting_chat() {
        let mut model = CallModel::incoming("Standup", "8:orgid:caller", "Cara");
        model.kind = CallKind::Group;

        // Post arriving before MeetingChat for the same thread is preserved.
        model.apply(CallUpdate::MeetingChatPost {
            thread_id: "19:channel@thread.tacv2".into(),
            message_id: "1735100000000".into(),
        });
        model.apply(CallUpdate::MeetingChat("19:channel@thread.tacv2".into()));
        assert_eq!(
            model.meeting_chat_post,
            Some(("19:channel@thread.tacv2".into(), "1735100000000".into()))
        );

        // Mismatched MeetingChatPost does not clobber the valid anchor.
        model.apply(CallUpdate::MeetingChatPost {
            thread_id: "19:other@thread.tacv2".into(),
            message_id: "1735999999999".into(),
        });
        assert_eq!(
            model.meeting_chat_post,
            Some(("19:channel@thread.tacv2".into(), "1735100000000".into()))
        );

        // Switching to a separate meeting chat clears the old channel post anchor.
        model.apply(CallUpdate::MeetingChat("19:meeting_sep@thread.v2".into()));
        assert_eq!(model.meeting_chat_post, None);
    }

    #[test]
    fn computer_sound_follows_the_share() {
        let mut model = connected_model();
        let selected = calling::ShareSource {
            id: 2,
            kind: calling::ShareKind::Screen,
            title: String::new(),
            camera: None,
        };
        model.apply(CallUpdate::LocalShare(Some(selected.clone())));
        assert_eq!(model.local_share_source.as_ref(), Some(&selected));
        model.apply(CallUpdate::ShareSound(true));
        assert!(model.share_sound);
        model.apply(CallUpdate::SharePaused(true));
        assert!(model.share_paused);
        model.apply(CallUpdate::LocalShare(None));
        assert!(!model.share_sound && !model.share_paused);
        assert!(model.local_share_source.is_none());
    }

    #[test]
    fn portal_share_works_without_a_source_list() {
        let mut model = connected_model();
        assert!(model.share_sources.is_empty());
        assert!(!model.can_share());
        model.apply(CallUpdate::SharePicker(SharePicker::Portal));
        assert!(model.uses_portal_picker());
        assert!(model.can_share());
    }

    #[test]
    fn lobby_guests_are_listed_for_organizers_who_may_admit() {
        let mut model = meeting_with_me();
        model.apply(CallUpdate::State(CallState::Connected {
            since: Instant::now(),
        }));
        model.apply(CallUpdate::Roster(vec![
            entry("8:orgid:a", "Ana", false, false),
            entry("8:orgid:g1", "Gast Eins", false, true),
            entry("8:orgid:g2", "Gast Zwei", false, true),
        ]));
        let waiting: Vec<&str> = model
            .lobby_guests()
            .iter()
            .map(|tile| tile.name.as_str())
            .collect();
        assert_eq!(waiting, vec!["Gast Eins", "Gast Zwei"]);
        assert!(!model.can_admit());
        model.apply(CallUpdate::Roster(vec![
            organizer_entry("8:orgid:me"),
            entry("8:orgid:g1", "Gast Eins", false, true),
        ]));
        assert!(model.organizer && model.can_admit() && model.organizes_meeting());
        let mut owner = CallModel::meeting("Standup", true);
        owner.apply(CallUpdate::State(CallState::Connected {
            since: Instant::now(),
        }));
        assert!(owner.can_admit());
        owner.apply(CallUpdate::Lobby(true));
        assert!(!owner.can_admit());
    }

    #[test]
    fn only_a_new_lobby_guest_counts_as_an_arrival_for_an_admitting_organizer() {
        let mut owner = CallModel::meeting("Standup", true);
        owner.apply(CallUpdate::State(CallState::Connected {
            since: Instant::now(),
        }));
        let empty = owner.lobby_mris();
        owner.apply(CallUpdate::Roster(vec![entry(
            "8:orgid:g1",
            "Gast Eins",
            false,
            true,
        )]));
        assert!(owner.someone_entered_the_lobby(&empty));
        let waiting = owner.lobby_mris();
        assert!(!owner.someone_entered_the_lobby(&waiting));
        let mut guest = meeting_with_me();
        guest.apply(CallUpdate::Roster(vec![entry(
            "8:orgid:g1",
            "Gast Eins",
            false,
            true,
        )]));
        assert!(!guest.someone_entered_the_lobby(&empty));
    }

    #[test]
    fn a_presenter_admits_from_the_lobby_and_an_attendee_does_not() {
        for (role, admits) in [
            (MeetingRole::Presenter, true),
            (MeetingRole::Attendee, false),
        ] {
            let mut model = meeting_with_me();
            model.apply(CallUpdate::State(CallState::Connected {
                since: Instant::now(),
            }));
            let empty = model.lobby_mris();
            model.apply(CallUpdate::Roster(vec![
                RosterEntry {
                    role: Some(role),
                    ..entry("8:orgid:me", "Me", false, false)
                },
                entry("8:orgid:g1", "Gast Eins", false, true),
            ]));
            assert_eq!(model.can_admit(), admits, "{role:?}");
            assert_eq!(model.someone_entered_the_lobby(&empty), admits, "{role:?}");
        }
    }

    #[test]
    fn a_spotlight_takes_the_stage_and_the_lowest_rank_wins() {
        let mut model = meeting_with_me();
        model.apply(CallUpdate::Roster(vec![
            entry("8:orgid:a", "Ana", false, false),
            spotlit("8:orgid:b", "Bo", 4),
            spotlit("8:orgid:c", "Cy", 2),
        ]));
        assert_eq!(
            model.focus(),
            Some(Focus {
                mri: "8:orgid:c".into(),
                own: false,
                spotlight: true,
                pinned: false
            })
        );
        assert!(model.is_spotlighted("8:orgid:b") && !model.is_spotlighted("8:orgid:a"));
        model.apply(CallUpdate::Roster(vec![
            entry("8:orgid:a", "Ana", false, false),
            spotlit("8:orgid:b", "Bo", 4),
            entry("8:orgid:c", "Cy", false, false),
        ]));
        assert_eq!(
            model.focus().map(|focus| focus.mri),
            Some("8:orgid:b".to_owned())
        );
        model.apply(CallUpdate::Roster(vec![entry(
            "8:orgid:a",
            "Ana",
            false,
            false,
        )]));
        assert_eq!(model.focus(), None);
    }

    #[test]
    fn spotlighting_yourself_puts_your_own_tile_on_the_stage() {
        let mut model = meeting_with_me();
        model.apply(CallUpdate::Roster(vec![
            entry("8:orgid:a", "Ana", false, false),
            spotlit("8:orgid:me", "Me", 1),
        ]));
        assert_eq!(
            model.focus(),
            Some(Focus {
                mri: "8:orgid:me".into(),
                own: true,
                spotlight: true,
                pinned: false
            })
        );
    }

    #[test]
    fn a_roster_without_the_own_entry_keeps_the_own_spotlight() {
        let mut model = meeting_with_me();
        model.apply(CallUpdate::Roster(vec![spotlit("8:orgid:me", "Me", 1)]));
        let ana = entry("8:orgid:a", "Ana", false, false);
        model.apply(CallUpdate::Roster(vec![ana]));
        assert_eq!(model.own_spotlight, Some(1));
        let me = entry("8:orgid:me", "Me", false, false);
        model.apply(CallUpdate::Roster(vec![me]));
        assert_eq!(model.own_spotlight, None);
    }

    #[test]
    fn a_pin_is_local_beats_the_spotlight_and_ends_when_the_person_leaves() {
        let mut model = meeting_with_me();
        model.apply(CallUpdate::State(CallState::Connected {
            since: Instant::now(),
        }));
        model.apply(CallUpdate::Roster(vec![
            entry("8:orgid:a", "Ana", false, false),
            spotlit("8:orgid:b", "Bo", 1),
        ]));
        model.toggle_pin("8:orgid:a");
        assert_eq!(
            model.focus(),
            Some(Focus {
                mri: "8:orgid:a".into(),
                own: false,
                spotlight: false,
                pinned: true
            })
        );
        let names: Vec<&str> = model
            .strip_tiles()
            .iter()
            .map(|tile| tile.name.as_str())
            .collect();
        assert_eq!(names[0], "Ana");
        model.toggle_pin("8:orgid:b");
        assert_eq!(
            model
                .focus()
                .map(|focus| (focus.mri, focus.spotlight, focus.pinned)),
            Some(("8:orgid:b".to_owned(), true, true))
        );
        model.toggle_pin("8:orgid:b");
        assert_eq!(model.pinned, None);
        model.toggle_pin("8:orgid:a");
        model.apply(CallUpdate::Roster(vec![spotlit("8:orgid:b", "Bo", 1)]));
        assert_eq!(model.pinned, None);
    }

    fn caption(id: &str, speaker: &str, text: &str, is_final: bool) -> CaptionEntry {
        CaptionEntry {
            id: id.into(),
            id_source: calling::captions::CaptionIdSource::Result,
            user_id: "u".into(),
            display_name: speaker.into(),
            text: text.into(),
            raw_text: None,
            is_final: Some(is_final),
        }
    }

    #[test]
    fn the_height_sets_how_many_captions_stand_and_how_long() {
        let start = Instant::now();
        let at = |seconds| start + Duration::from_secs(seconds);
        let shown = |model: &CallModel, now| -> Vec<String> {
            let lines = model.visible_captions(now);
            lines.iter().map(|line| line.text.clone()).collect()
        };
        let spoken = |height| {
            let mut model = meeting_with_me();
            model.view.caption_height = height;
            model.apply(CallUpdate::Captions(CaptionState::On));
            for (index, text) in ["One", "Two", "Three", "Four", "Five", "Six"]
                .into_iter()
                .enumerate()
            {
                model.note_caption(caption(text, "Ana", text, true), at(index as u64));
            }
            model
        };
        assert_eq!(shown(&spoken(CaptionHeight::Small), at(5)), ["Six"]);
        assert_eq!(
            shown(&spoken(CaptionHeight::Medium), at(5)),
            ["Five", "Six"]
        );
        let mut model = spoken(CaptionHeight::Large);
        assert_eq!(
            shown(&model, at(5)),
            ["Two", "Three", "Four", "Five", "Six"]
        );
        assert_eq!(shown(&model, at(19)), ["Five", "Six"]);
        assert!(shown(&model, at(21)).is_empty());
        model.view.caption_height = CaptionHeight::Small;
        assert_eq!(shown(&model, at(5)), ["Six"]);
        model.note_caption(caption("Seven", "Ana", "Seven", true), at(6));
        assert_eq!(shown(&model, at(6)), ["Seven"]);
    }

    #[test]
    fn the_only_caption_is_of_the_person_who_spoke_last() {
        let start = Instant::now();
        let at = |seconds| start + Duration::from_secs(seconds);
        let mut model = meeting_with_me();
        model.view.caption_height = CaptionHeight::Small;
        model.apply(CallUpdate::Captions(CaptionState::On));
        model.note_caption(caption("a", "Ana", "We should", false), at(0));
        let mut yes = caption("b", "Ben", "Yes", true);
        yes.user_id = "ben".into();
        model.note_caption(yes, at(1));
        assert_eq!(model.visible_captions(at(1))[0].text, "Yes");
        model.note_caption(caption("a", "Ana", "We should go", false), at(2));
        let lines = model.visible_captions(at(2));
        assert_eq!(lines.len(), 1);
        assert_eq!(lines[0].text, "We should go");
    }

    #[test]
    fn an_unfinished_caption_is_gone_before_its_late_final_text() {
        let start = Instant::now();
        let mut model = meeting_with_me();
        model.view.caption_height = CaptionHeight::Large;
        model.apply(CallUpdate::Captions(CaptionState::On));
        model.note_caption(caption("a", "Ana", "We should", false), start);
        let late = start + Duration::from_secs(5);
        model.note_caption(caption("b", "Ana", "We should go.", true), late);
        let lines = model.visible_captions(late);
        assert_eq!(lines.len(), 1);
        assert_eq!(lines[0].text, "We should go.");
    }

    #[test]
    fn a_caption_is_one_line_with_and_without_the_profanity_filter() {
        let mut model = meeting_with_me();
        model.apply(CallUpdate::Captions(CaptionState::On));
        let now = Instant::now();
        let swearing = |id, text: &str, raw: &str, done| CaptionEntry {
            raw_text: Some(raw.into()),
            ..caption(id, "Ana", text, done)
        };
        model.note_caption(swearing("a", "That is ****", "That is darn", false), now);
        model.note_caption(
            swearing("b", "That is **** good.", "That is darn good.", true),
            now,
        );
        model.note_caption(caption("c", "Ana", "No raw words", true), now);
        let words = |filter| -> Vec<String> {
            let lines = model.visible_captions(now);
            lines.iter().map(|line| line.words(filter).into()).collect()
        };
        assert_eq!(words(true), ["That is **** good.", "No raw words"]);
        assert_eq!(words(false), ["That is darn good.", "No raw words"]);
    }

    #[test]
    fn caption_replay_updates_a_partial_but_keeps_a_repeated_final() {
        let mut model = meeting_with_me();
        model.apply(CallUpdate::Captions(CaptionState::On));
        let start = Instant::now();
        let frames = [
            r#"{"recognitionResults":[{"userId":"a","id":"1","text":"Buongiorno","isFinal":false}]}"#,
            r#"{"textTracks":[{"userId":"a","id":"2","text":"Buongiorno","isFinal":true}]}"#,
            r#"{"recognitionResults":[{"userId":"a","id":"1","text":"Buongiorno","isFinal":false}]}"#,
            r#"{"textTracks":[{"userId":"a","id":"3","text":"Buongiorno","isFinal":true}]}"#,
        ];
        for (i, frame) in frames.iter().enumerate() {
            let at = start + Duration::from_millis(i as u64 * 250);
            for entry in calling::captions::parse_caption_message(frame.as_bytes()) {
                model.note_caption(entry, at);
            }
            let expected = [1, 1, 1, 2][i];
            assert_eq!(model.visible_captions(at).len(), expected);
            assert_eq!(model.transcript.filtered("Buongiorno").len(), expected);
        }
    }

    #[test]
    fn caption_final_adds_capitalization_and_punctuation_without_repeating_the_partial() {
        let mut model = meeting_with_me();
        let start = Instant::now();
        model.apply(CallUpdate::State(CallState::Connected { since: start }));
        model.apply(CallUpdate::Captions(CaptionState::On));
        let frames = [
            r#"{"recognitionResults":[{"userId":"a","id":"1","text":"hello hello","isFinal":false}]}"#,
            r#"{"textTracks":[{"userId":"a","id":"2","text":"Hello, hello.","isFinal":true}]}"#,
        ];
        for (i, frame) in frames.iter().enumerate() {
            for entry in calling::captions::parse_caption_message(frame.as_bytes()) {
                model.note_caption(entry, start + Duration::from_millis(i as u64 * 250));
            }
        }
        let now = start + Duration::from_secs(1);
        let overlay = model.visible_captions(now);
        assert_eq!(overlay.len(), 1);
        assert_eq!(overlay[0].text, "Hello, hello.");
        let rows = model.transcript.filtered("");
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].offset, Duration::ZERO);
        assert_eq!(rows[0].text, overlay[0].text);
        let mut repeated = caption("3", "Ana", "Hello, hello.", true);
        repeated.user_id = "a".into();
        model.note_caption(repeated, now);
        assert_eq!(model.transcript.filtered("").len(), 2);
    }

    #[test]
    fn caption_replay_finishes_a_word_without_adding_a_row() {
        let mut model = meeting_with_me();
        let start = Instant::now();
        model.apply(CallUpdate::State(CallState::Connected { since: start }));
        model.apply(CallUpdate::Captions(CaptionState::On));
        let frames = [
            r#"{"recognitionResults":[{"userId":"a","id":"1","text":"We are buying ban","isFinal":false}]}"#,
            r#"{"textTracks":[{"userId":"a","id":"2","text":"We are buying bananas today.","isFinal":true}]}"#,
        ];
        for (i, frame) in frames.iter().enumerate() {
            for entry in calling::captions::parse_caption_message(frame.as_bytes()) {
                model.note_caption(entry, start + Duration::from_millis(i as u64 * 250));
            }
        }
        let overlay = model.visible_captions(start + Duration::from_secs(1));
        assert_eq!(overlay.len(), 1);
        assert_eq!(overlay[0].text, "We are buying bananas today.");
        let rows = model.transcript.filtered("");
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].offset, Duration::ZERO);
        assert_eq!(rows[0].text, overlay[0].text);
    }

    #[test]
    fn caption_repeated_word_fragment_grows_without_merging_completed_repeats() {
        let mut model = meeting_with_me();
        model.apply(CallUpdate::Captions(CaptionState::On));
        let start = Instant::now();
        model.apply(CallUpdate::State(CallState::Connected { since: start }));
        for (index, (millis, text, done, count)) in [
            (0, "Florence", false, 1),
            (1000, "Florence.", true, 1),
            (5000, "Florence", false, 2),
            (6500, "Florence.", true, 2),
            (9400, "Flor", false, 3),
            (10100, "Flor", false, 3),
            (10400, "Florence", false, 3),
            (11900, "Florence.", true, 3),
        ]
        .into_iter()
        .enumerate()
        {
            let at = start + Duration::from_millis(millis);
            model.note_caption(caption(&index.to_string(), "Ana", text, done), at);
            assert_eq!(model.transcript.filtered("").len(), count);
        }
        let rows = model.transcript.filtered("");
        assert!(rows.iter().all(|row| row.text == "Florence."));
        assert_eq!(rows[2].offset, Duration::from_millis(9400));
        assert_eq!(
            model
                .visible_captions(start + Duration::from_secs(12))
                .len(),
            1
        );
    }

    #[test]
    fn caption_first_word_can_finish_directly_in_the_final_result() {
        let mut model = meeting_with_me();
        model.apply(CallUpdate::Captions(CaptionState::On));
        let start = Instant::now();
        model.note_caption(caption("a", "Ana", "Floren", false), start);
        let at = start + Duration::from_millis(1174);
        model.note_caption(caption("b", "Ana", "Florence.", true), at);
        assert_eq!(model.visible_captions(at).len(), 1);
        let rows = model.transcript.filtered("");
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].text, "Florence.");
    }

    #[test]
    fn caption_first_word_can_grow_across_partial_result_ids() {
        let mut model = meeting_with_me();
        model.apply(CallUpdate::Captions(CaptionState::On));
        let start = Instant::now();
        for (i, text) in ["Flor", "Floren", "Florence", "Florence."]
            .iter()
            .enumerate()
        {
            let at = start + Duration::from_millis(i as u64 * 200);
            model.note_caption(caption(&i.to_string(), "Ana", text, i == 3), at);
            assert_eq!(model.visible_captions(at).len(), 1);
            assert_eq!(model.transcript.filtered("").len(), 1);
        }
    }

    #[test]
    fn caption_final_can_capitalize_a_surname_in_place() {
        let mut model = meeting_with_me();
        model.apply(CallUpdate::Captions(CaptionState::On));
        let now = Instant::now();
        model.note_caption(caption("a", "Ana", "Mara lind is here", false), now);
        model.note_caption(caption("b", "Ana", "Mara Lind is here.", true), now);
        assert_eq!(model.visible_captions(now).len(), 1);
        let rows = model.transcript.filtered("");
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].text, "Mara Lind is here.");
    }

    #[test]
    fn caption_shorter_final_leaves_room_for_the_next_sentence() {
        let mut model = meeting_with_me();
        let start = Instant::now();
        model.apply(CallUpdate::State(CallState::Connected { since: start }));
        model.apply(CallUpdate::Captions(CaptionState::On));
        let updates = [
            ("Ready we should", false),
            ("Ready.", true),
            ("We should go bring the", false),
            ("We should go.", true),
            ("Bring the map.", true),
        ];
        for (i, (text, done)) in updates.into_iter().enumerate() {
            let at = start + Duration::from_millis(i as u64 * 500);
            model.note_caption(caption(&i.to_string(), "Ana", text, done), at);
            let lines = model.visible_captions(at);
            assert_eq!(lines.last().unwrap().text, text);
            assert_eq!(model.transcript.filtered("").len(), 1 + i / 2);
            assert_eq!(lines.len(), (1 + i / 2).min(2));
        }
        let rows = model.transcript.filtered("");
        for (i, text) in ["Ready.", "We should go.", "Bring the map."]
            .iter()
            .enumerate()
        {
            assert_eq!(rows[i].text, *text);
            assert_eq!(rows[i].offset, Duration::from_secs(i as u64));
        }
    }

    #[test]
    fn caption_identical_partial_with_a_new_result_id_keeps_growing() {
        let mut model = meeting_with_me();
        model.apply(CallUpdate::Captions(CaptionState::On));
        let now = Instant::now();
        for (i, (text, done)) in [
            ("Bring the map", false),
            ("Bring the map", false),
            ("Bring the map tomorrow", false),
            ("Bring the map tomorrow.", true),
            ("Bring the map tomorrow.", true),
        ]
        .into_iter()
        .enumerate()
        {
            let at = now + Duration::from_millis(i as u64 * 300);
            model.note_caption(caption(&i.to_string(), "Ana", text, done), at);
            let count = if i == 4 { 2 } else { 1 };
            assert_eq!(model.transcript.filtered("").len(), count);
            assert_eq!(model.visible_captions(at).len(), count);
        }
    }

    #[test]
    fn caption_prefix_alone_does_not_prove_the_first_line_was_partial() {
        let mut model = meeting_with_me();
        model.apply(CallUpdate::Captions(CaptionState::On));
        let now = Instant::now();
        let frame = br#"{"textTracks":[
            {"userId":"a","id":"first","text":"No"},
            {"userId":"a","id":"next","text":"No, grazie","isFinal":true}
        ]}"#;
        for entry in calling::captions::parse_caption_message(frame) {
            model.note_caption(entry, now);
        }
        assert_eq!(model.transcript.filtered("").len(), 2);
        assert_eq!(model.visible_captions(now).len(), 2);
    }

    #[test]
    fn caption_overlay_keeps_the_last_two_unexpired_rows_in_transcript_order() {
        let mut model = meeting_with_me();
        model.apply(CallUpdate::Captions(CaptionState::On));
        let start = Instant::now();
        let at = |seconds| start + Duration::from_secs(seconds);
        model.note_caption(caption("a", "Ana", "One", false), at(0));
        model.note_caption(caption("b", "Ana", "Two", true), at(1));
        model.note_caption(caption("a", "Ana", "One more", false), at(3));
        model.note_caption(caption("c", "Ana", "Three", true), at(5));
        assert_eq!(model.visible_captions(at(5))[0].text, "One more");
        model.note_caption(caption("d", "Ana", "Four", true), at(6));
        model.note_caption(caption("a", "Ana", "One more.", true), at(6));
        let lines = model.visible_captions(at(6));
        assert_eq!(lines.len(), 2);
        assert_eq!(lines[0].text, "Three");
        assert_eq!(lines[1].text, "Four");
        assert_eq!(model.transcript.filtered("")[0].text, "One more.");
    }

    #[test]
    fn similar_captions_with_distinct_utterance_ids_stay_separate() {
        let mut model = meeting_with_me();
        model.apply(CallUpdate::Captions(CaptionState::On));
        let now = Instant::now();
        let frame = br#"{"textTracks":[
            {"userId":"a","utteranceId":41,"text":"Si","isFinal":false},
            {"userId":"a","utteranceId":42,"text":"Si certo","isFinal":true}
        ]}"#;
        for entry in calling::captions::parse_caption_message(frame) {
            model.note_caption(entry, now);
        }
        assert_eq!(model.visible_captions(now).len(), 2);
        assert_eq!(model.transcript.filtered("").len(), 2);
    }

    #[test]
    fn growing_captions_with_new_ids_update_both_views_even_with_another_speaker() {
        let mut model = meeting_with_me();
        let start = Instant::now();
        model.apply(CallUpdate::State(CallState::Connected { since: start }));
        model.apply(CallUpdate::Captions(CaptionState::On));
        let at = |seconds| start + Duration::from_secs(seconds);
        model.note_caption(caption("a", "Ana", "We should", false), at(1));
        let mut other = caption("b", "Ana", "We should wait", true);
        other.user_id = "other".into();
        model.note_caption(other, at(2));
        model.note_caption(caption("c", "Ana", "We should go", false), at(3));
        model.note_caption(caption("d", "Ana", "We should go now.", true), at(4));
        model.note_caption(caption("d", "Ana", "We should go", false), at(5));

        let lines = model.visible_captions(at(5));
        assert_eq!(lines.len(), 2);
        assert_eq!(lines[0].text, "We should go now.");
        assert_eq!(lines[1].text, "We should wait");
        let rows = model.transcript.filtered("");
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].offset, Duration::from_secs(1));
        assert_eq!(rows[0].text, lines[0].text);
        assert_eq!(rows[1].text, lines[1].text);
    }

    #[test]
    fn captions_keep_separate_sentences_when_only_the_speaker_id_is_available() {
        let mut model = meeting_with_me();
        model.apply(CallUpdate::Captions(CaptionState::On));
        let now = Instant::now();
        let fallback = |text, done| CaptionEntry {
            id_source: calling::captions::CaptionIdSource::Speaker,
            ..caption("u", "Ana", text, done)
        };
        model.note_caption(fallback("Yes", false), now);
        model.note_caption(fallback("Yes indeed", true), now);
        model.note_caption(fallback("Yes indeed again", true), now);
        assert_eq!(model.caption_lines.len(), 2);
        assert_eq!(model.transcript.filtered("").len(), 2);
        model.note_caption(fallback("One", false), now);
        model.note_caption(fallback("One more", true), now + CAPTION_SHOWN);
        assert_eq!(model.transcript.filtered("").len(), 4);
    }

    #[test]
    fn captions_keep_two_lines_update_partials_and_fade_after_four_seconds() {
        let mut model = meeting_with_me();
        let start = Instant::now();
        model.note_caption(caption("1", "Ana", "ignored while off", false), start);
        assert!(model.caption_lines.is_empty());
        model.apply(CallUpdate::Captions(CaptionState::On));
        model.note_caption(caption("1", "Ana", "Hello", false), start);
        model.note_caption(caption("1", "Ana", "Hello there", true), start);
        assert_eq!(model.caption_lines.len(), 1);
        assert_eq!(model.caption_lines[0].text, "Hello there");
        model.note_caption(
            caption("2", "", "Next", false),
            start + Duration::from_secs(1),
        );
        model.note_caption(
            caption("3", "Bo", "Third", false),
            start + Duration::from_secs(2),
        );
        let texts: Vec<&str> = model
            .caption_lines
            .iter()
            .map(|line| line.text.as_str())
            .collect();
        assert_eq!(texts, vec!["Next", "Third"]);
        assert_eq!(model.caption_lines[0].speaker, "Someone");
        assert_eq!(
            model.visible_captions(start + Duration::from_secs(3)).len(),
            2
        );
        assert_eq!(
            model
                .visible_captions(start + Duration::from_millis(5500))
                .len(),
            1
        );
        assert!(
            model
                .visible_captions(start + Duration::from_secs(7))
                .is_empty()
        );
        model.apply(CallUpdate::Captions(CaptionState::Off));
        assert!(model.caption_lines.is_empty() && !model.captions_on());
    }

    fn one_to_one() -> CallModel {
        let mut model = CallModel::people("Bea", &[("8:orgid:bea".into(), "Bea".into())]);
        model.apply(CallUpdate::State(CallState::Connected {
            since: Instant::now(),
        }));
        model
    }

    #[test]
    fn hold_and_transfer_belong_to_one_to_one_calls_and_follow_the_hold_state() {
        let mut model = one_to_one();
        assert!(model.can_hold() && model.can_transfer());
        model.apply(CallUpdate::Hold(HoldState::Local));
        assert!(model.can_hold() && !model.can_transfer());
        model.apply(CallUpdate::Hold(HoldState::Remote));
        assert!(!model.can_hold() && !model.can_transfer());
        let meeting = meeting_with_me();
        assert!(!meeting.can_hold() && !meeting.can_transfer());
        assert!(
            !CallModel::people(
                "Group",
                &[
                    ("8:orgid:a".into(), "A".into()),
                    ("8:orgid:b".into(), "B".into())
                ]
            )
            .can_hold()
        );
    }

    #[test]
    fn the_transcript_keeps_every_caption_with_its_offset_while_the_overlay_keeps_two() {
        let mut model = meeting_with_me();
        let start = Instant::now();
        model.apply(CallUpdate::State(CallState::Connected { since: start }));
        model.apply(CallUpdate::Captions(CaptionState::On));
        model.note_caption(
            caption("1", "Ana Example", "One", true),
            start + Duration::from_secs(5),
        );
        model.note_caption(
            caption("2", "Bo Sample", "Two", true),
            start + Duration::from_secs(65),
        );
        model.note_caption(
            caption("3", "Ana Example", "Three", true),
            start + Duration::from_secs(70),
        );
        assert_eq!(model.caption_lines.len(), 2);
        assert_eq!(model.transcript.filtered("").len(), 3);
        assert_eq!(
            model.transcript.filtered("")[1].offset,
            Duration::from_secs(65)
        );
        model.apply(CallUpdate::Captions(CaptionState::Off));
        model.note_caption(
            caption("4", "Bo Sample", "Ignored", true),
            start + Duration::from_secs(80),
        );
        assert!(model.caption_lines.is_empty());
        assert_eq!(model.transcript.filtered("").len(), 3);
    }

    #[test]
    fn a_chosen_spoken_language_is_handed_out_once_the_captions_are_on() {
        let mut model = meeting_with_me();
        model.choose_caption_language("de-DE");
        model.apply(CallUpdate::Captions(CaptionState::Starting));
        assert_eq!(model.take_ready_caption_language(), None);
        model.apply(CallUpdate::Captions(CaptionState::On));
        assert_eq!(
            model.take_ready_caption_language().as_deref(),
            Some("de-DE")
        );
        assert_eq!(model.take_ready_caption_language(), None);
        assert_eq!(model.caption_language.as_deref(), Some("de-DE"));
    }

    #[test]
    fn audio_only_and_transcription_follow_their_own_updates() {
        let mut model = meeting_with_me();
        model.apply(CallUpdate::Transcribing(true));
        assert!(model.transcribing && !model.recording);
        model.apply(CallUpdate::Recording(true));
        model.apply(CallUpdate::RecordingAudioOnly(true));
        assert!(model.recording && model.recording_audio_only);
        model.apply(CallUpdate::Transcribing(false));
        assert!(!model.transcribing && model.recording);
    }

    #[test]
    fn recording_and_consent_follow_the_call_updates() {
        let mut model = meeting_with_me();
        assert!(!model.can_record());
        model.apply(CallUpdate::State(CallState::Connected {
            since: Instant::now(),
        }));
        assert!(model.can_record());
        model.apply(CallUpdate::Recording(true));
        model.apply(CallUpdate::ConsentRequired(true));
        assert!(model.recording && model.consent_required);
        model.apply(CallUpdate::ConsentRequired(false));
        assert!(model.recording && !model.consent_required);
        model.apply(CallUpdate::Recording(false));
        assert!(!model.recording);
    }

    #[test]
    fn a_whiteboard_share_names_the_presenter_and_offers_the_browser_only_with_a_link() {
        let mut model = meeting_with_me();
        model.apply(CallUpdate::Roster(vec![entry(
            "8:orgid:ana",
            "Ana",
            false,
            false,
        )]));
        assert_eq!(model.whiteboard_label(), None);
        let share = |presenter: &str, url: Option<&str>| calling::ContentShare {
            session_id: "s".into(),
            presenter: Some(presenter.into()),
            subject: "Whiteboard".into(),
            url: url.map(str::to_owned),
            whiteboard: true,
            app_id: None,
            pass_through: None,
        };
        model.apply(CallUpdate::Whiteboard(Some(share(
            "8:orgid:ana",
            Some("https://app.whiteboard.microsoft.com/x"),
        ))));
        assert_eq!(
            model.whiteboard_label().as_deref(),
            Some("Ana is sharing a whiteboard")
        );
        assert_eq!(
            model.whiteboard_url(),
            Some("https://app.whiteboard.microsoft.com/x")
        );
        model.apply(CallUpdate::Whiteboard(Some(share(
            "8:orgid:stranger",
            None,
        ))));
        assert_eq!(
            model.whiteboard_label().as_deref(),
            Some("Someone is sharing a whiteboard")
        );
        assert_eq!(model.whiteboard_url(), None);
        model.apply(CallUpdate::Whiteboard(None));
        assert_eq!(model.whiteboard_label(), None);
    }

    #[test]
    fn only_a_share_of_somebody_else_is_replaced() {
        let mut model = meeting_with_me();
        let own = model.own_mri.clone().expect("own identity");
        model.apply(CallUpdate::Roster(vec![entry(
            "8:orgid:ana",
            "Ana",
            false,
            false,
        )]));
        assert_eq!(model.presenter_to_replace(), None, "nobody presents");

        model.apply(CallUpdate::ScreenShare(Some("8:orgid:ana".into())));
        assert_eq!(model.presenter_to_replace().as_deref(), Some("Ana"));
        model.apply(CallUpdate::LocalShare(Some(ShareSource {
            id: 1,
            kind: calling::ShareKind::Screen,
            title: "Screen".into(),
            camera: None,
        })));
        assert_eq!(
            model.presenter_to_replace(),
            None,
            "only the source changes"
        );
        model.apply(CallUpdate::LocalShare(None));
        model.apply(CallUpdate::ScreenShare(None));
        assert_eq!(model.presenter_to_replace(), None, "Ana stopped");

        let content = |presenter: Option<&str>| {
            CallUpdate::Whiteboard(Some(calling::ContentShare {
                session_id: "s".into(),
                presenter: presenter.map(str::to_owned),
                subject: "Whiteboard".into(),
                url: None,
                whiteboard: true,
                app_id: None,
                pass_through: None,
            }))
        };
        model.apply(content(Some("8:orgid:ana")));
        assert_eq!(model.presenter_to_replace().as_deref(), Some("Ana"));
        model.apply(content(Some(&own)));
        assert_eq!(model.presenter_to_replace(), None, "our own whiteboard");
        model.apply(content(None));
        assert_eq!(
            model.presenter_to_replace(),
            None,
            "the call would not replace it"
        );
    }

    #[test]
    fn a_document_share_exposes_its_label_subject_and_link_without_impersonating_a_whiteboard() {
        let mut model = meeting_with_me();
        model.apply(CallUpdate::Roster(vec![entry(
            "8:orgid:ana",
            "Ana",
            false,
            false,
        )]));
        model.apply(CallUpdate::Whiteboard(Some(calling::ContentShare {
            session_id: "s-ppt".into(),
            presenter: Some("8:orgid:ana".into()),
            subject: "Quarterly slides.pptx".into(),
            url: Some("https://contoso.sharepoint.com/sites/team/slides.pptx".into()),
            whiteboard: false,
            app_id: None,
            pass_through: None,
        })));
        assert!(model.has_content());
        assert!(!model.content_share_is_whiteboard());
        assert_eq!(
            model.whiteboard_label().as_deref(),
            Some("Ana is sharing a document")
        );
        assert_eq!(model.content_share_subject(), Some("Quarterly slides.pptx"));
        assert_eq!(
            model.content_share_url(),
            Some("https://contoso.sharepoint.com/sites/team/slides.pptx")
        );
        assert_eq!(model.whiteboard_url(), None);

        let shared = model.whiteboard.as_mut().unwrap();
        shared.app_id = Some("app".into());
        assert_eq!(
            model.whiteboard_label().as_deref(),
            Some("Ana is sharing content")
        );

        model.apply(CallUpdate::Whiteboard(Some(calling::ContentShare {
            session_id: "s-bad".into(),
            presenter: None,
            subject: "   ".into(),
            url: Some("javascript:alert(1)".into()),
            whiteboard: false,
            app_id: None,
            pass_through: None,
        })));
        assert_eq!(
            model.whiteboard_label().as_deref(),
            Some("Someone is sharing a document")
        );
        assert_eq!(model.content_share_subject(), None);
        assert_eq!(model.content_share_url(), None);

        for non_web in [
            "ms-word:ofe|u|https://contoso.sharepoint.com/a.docx",
            "mailto:someone@example.com",
            "tel:+491234",
            "msteams:/l/chat/0/0",
            "onenote:https://contoso.sharepoint.com/n.one",
            "file:///etc/passwd",
        ] {
            model.apply(CallUpdate::Whiteboard(Some(calling::ContentShare {
                session_id: "s-wb-unsafe".into(),
                presenter: None,
                subject: "Whiteboard".into(),
                url: Some(non_web.into()),
                whiteboard: true,
                app_id: None,
                pass_through: None,
            })));
            assert_eq!(model.content_share_url(), None, "{non_web}");
            assert_eq!(model.whiteboard_url(), None, "{non_web}");
        }
    }

    #[test]
    fn a_consultation_can_transfer_once_connected_with_a_replacement_link() {
        let model = CallModel::people("Ana", &[("8:orgid:ana".into(), "Ana".into())]);
        let (handle, _control) = calling::call_channel();
        let mut call = ActiveCall::new(1, model, handle.commands, None, handle.video);
        let consult = ConsultCall::new(("8:orgid:ana".into(), "Ana".into()), "Chris".into());
        assert_eq!(consult.banner_text(), "Chris is on hold");
        call.consult = Some(consult);
        call.replacement = Some(Replacement::of_call("https://cc/replacement"));
        assert!(!call.ready_to_transfer());
        call.model.apply(CallUpdate::State(CallState::Connected {
            since: Instant::now(),
        }));
        assert!(call.ready_to_transfer());
        call.merging = Some(gpui_kit::Task::ready(()));
        assert!(!call.ready_to_transfer());
        call.merging = None;
        call.consult.as_mut().unwrap().transfer = ConsultTransfer::Pending;
        assert!(!call.ready_to_transfer());
        assert_eq!(
            call.consult.as_ref().unwrap().banner_text(),
            "Transferring Chris to Ana..."
        );
    }

    #[test]
    fn meeting_timer_permissions_require_live_meeting_and_presenter_or_organizer() {
        let mut meeting = CallModel::meeting("Standup", false);
        assert!(!meeting.can_use_meeting_timer());
        assert!(!meeting.can_edit_meeting_timer());

        meeting.apply(CallUpdate::State(CallState::Connected {
            since: Instant::now(),
        }));
        assert!(meeting.can_use_meeting_timer());
        // Unknown role (before roster arrives) cannot edit.
        assert!(!meeting.can_edit_meeting_timer());

        meeting.own_role = Some(MeetingRole::Attendee);
        assert!(meeting.can_use_meeting_timer());
        assert!(!meeting.can_edit_meeting_timer());

        meeting.own_role = Some(MeetingRole::Presenter);
        assert!(meeting.can_edit_meeting_timer());

        meeting.lobby = true;
        assert!(!meeting.can_use_meeting_timer());
        assert!(!meeting.can_edit_meeting_timer());

        let mut organizer = CallModel::meeting("Standup", true);
        organizer.apply(CallUpdate::State(CallState::Connected {
            since: Instant::now(),
        }));
        assert!(organizer.can_edit_meeting_timer());

        let mut direct = CallModel::people("Ana", &[("8:orgid:ana".into(), "Ana".into())]);
        direct.apply(CallUpdate::State(CallState::Connected {
            since: Instant::now(),
        }));
        assert!(!direct.can_use_meeting_timer());
        assert!(!direct.can_edit_meeting_timer());
    }

    #[test]
    fn facilitator_follows_options_and_requires_live_organizer_meeting() {
        let options = |value: Option<bool>| {
            let mut list = vec![
                serde_json::json!({"name": "AutoAdmittedUsers", "type": "List", "currentValue": "EveryoneInCompany"}),
                serde_json::json!({"name": "PresenterOption", "type": "List", "currentValue": "Everyone"}),
                serde_json::json!({"name": "AttendeeRestrictions", "type": "BitMask", "currentValue": "UnRestricted"}),
                serde_json::json!({"name": "AllowMeetingChat", "type": "List", "currentValue": "Enabled"}),
            ];
            if let Some(enabled) = value {
                list.push(serde_json::json!({
                    "name": "IsGroupCopilotEnabled",
                    "type": "Boolean",
                    "currentValue": enabled,
                    "isDisabled": false,
                }));
            }
            calling::MeetingOptions::from_response(&serde_json::json!({"options": list})).unwrap()
        };

        let mut model = CallModel::meeting("Standup", true);
        assert_eq!(model.facilitator, None);
        assert!(!model.can_toggle_facilitator());

        model.apply(CallUpdate::MeetingOptions(Ok(options(Some(false)))));
        assert_eq!(model.facilitator, Some(false));
        assert!(!model.can_toggle_facilitator()); // not connected yet

        model.apply(CallUpdate::State(CallState::Connected {
            since: Instant::now(),
        }));
        assert!(model.can_toggle_facilitator());

        // Failed refresh keeps the known value.
        model.apply(CallUpdate::MeetingOptions(Err("timeout".into())));
        assert_eq!(model.facilitator, Some(false));

        model.apply(CallUpdate::Facilitator(true));
        assert_eq!(model.facilitator, Some(true));

        model.apply(CallUpdate::MeetingOptionsSaved(Ok(options(Some(false)))));
        assert_eq!(model.facilitator, Some(false));

        model.lobby = true;
        assert!(!model.can_toggle_facilitator());
        model.lobby = false;

        let mut attendee = CallModel::meeting("Standup", false);
        attendee.apply(CallUpdate::State(CallState::Connected {
            since: Instant::now(),
        }));
        attendee.apply(CallUpdate::MeetingOptions(Ok(options(Some(false)))));
        assert!(!attendee.can_toggle_facilitator());

        let mut direct = CallModel::people("Ana", &[("8:orgid:ana".into(), "Ana".into())]);
        direct.apply(CallUpdate::State(CallState::Connected {
            since: Instant::now(),
        }));
        direct.apply(CallUpdate::MeetingOptions(Ok(options(Some(false)))));
        assert!(!direct.can_toggle_facilitator());
    }
}
