use std::sync::Arc;
use std::time::{Duration, Instant};

use calling::CameraDevice;
use calling::call::VideoReport;
use calling::timeline::TimelineEntry;
use calling::together::{Seat, Seats, TOGETHER_BOT_MRI, TOGETHER_PANORAMA, TogetherNews};
use calling::video_frame::surface_from_i420;
use calling::video_pattern::{PatternKind, pattern_frame};
use calling::{
    AttendeeLimits, AudioDevice, BackgroundChoice, BreakoutMove, BreakoutRoom, CallCommand,
    CallControl, CallHandle, CallHealth, CallState, CallUpdate, Caller, CaptionEntry, CaptionState,
    ContentShare, DeviceChoice, DeviceLists, EndReason, HealthSample, HoldState, IncomingRing,
    Limitation, MediaPath, MeetingCapability, MeetingOptions, MeetingRole, MeetingRooms,
    MeetingTarget, Modality, NetworkLevel, Progress, PublishedState, RaisedHand, Reaction,
    RecordingKind, Replacement, RoomsRequest, RosterEntry, ShareKind, ShareSource, StopScope,
    TransportDetails, VideoKey, VideoPicture, call_channel,
};
use calling::{CallDiagnostics, SdpLine, SdpSummary, StatsSample};

use super::demo_scene::self_view;
use super::end_screen::EndCause;
use tokio::time::{interval, sleep};

use super::model::{ECHO_MRI, ECHO_NAME};

const CONNECT_DELAY: Duration = Duration::from_millis(2200);
const RING_START: Duration = Duration::from_millis(1400);
const ANSWER_DELAY: Duration = Duration::from_millis(3200);
const INCOMING_CONNECT_DELAY: Duration = Duration::from_millis(600);
const LOBBY_WAIT: Duration = Duration::from_secs(6);
const LEVEL_PERIOD: Duration = Duration::from_millis(200);
const SAMPLE_EVERY_TICKS: u32 = 10;
const SAMPLE_PACKETS_PER_TICK: u64 = 10;
const CYCLE_TICKS: u32 = 40;
const REMOTE_SPEAKS: std::ops::Range<u32> = 0..18;
const LOCAL_SPEAKS: std::ops::Range<u32> = 24..32;
const SPEAKING_LEVEL: f32 = 0.3;
/// The own level while the demo speaks, one per tick: it rises and falls like
/// speech, so the microphone menu's level row moves.
const LOCAL_LEVELS: [f32; 8] = [0.04, 0.12, 0.3, 0.18, 0.07, 0.25, 0.1, 0.03];

fn local_level(phase: u32) -> f32 {
    LOCAL_LEVELS[(phase - LOCAL_SPEAKS.start) as usize % LOCAL_LEVELS.len()]
}
const SPEAKER_TICKS: u32 = 10;
const VIDEO_PERIOD: Duration = Duration::from_millis(125);
const DEMO_CAMERAS: usize = 4;
const DEMO_THUMBNAILS: usize = 3;
const GALLERY_CAMERAS: usize = 7;
const GALLERY_SPEAKER_TICKS: u32 = 15;
const SCREEN_EVERY_TICKS: u32 = 4;
const SHARE_START: Duration = Duration::from_secs(10);
const SHARE_END: Duration = Duration::from_secs(45);
const REACTION_EVERY_TICKS: u32 = 20;
const DEMO_FIRST_HANDS: [(usize, u64); 2] = [(2, 1), (0, 2)];
const DEMO_WAITING: [&str; 3] = ["Anja Vogel", "Matteo Conti", "Hannah Weiss"];
const CAPTION_WORDS_PER_TICK: usize = 2;
const CAPTION_HOLD_TICKS: usize = 14;
const DEMO_PROFANE_WORD: &str = "darn";
const DEMO_CAPTIONS: [(usize, &str); 4] = [
    (
        0,
        "Thanks everyone for joining, let us start with the release status.",
    ),
    (1, "The build is green again, that darn flaky test is gone."),
    (
        2,
        "Can we admit the two people from the lobby before we begin?",
    ),
    (
        0,
        "Yes, I am letting them in now and we will share the plan on screen.",
    ),
];
const GUEST_PHASE: u32 = 37;
const SELF_PHASE: u32 = 211;

fn demo_green_room(phase: &str) -> serde_json::Value {
    serde_json::json!({
        "meetingCapability": {
            "stagingRoomEnabled": true,
            "meetingLiveState": {"phase": phase, "seqNum": 1},
        },
        "participants": {DEMO_OWN_MRI: {"endpoints": {"demo": {
            "meetingGroupDetails": {"groups": {"greenGroup": [{"id": "green"}]}},
        }}}},
    })
}

fn demo_language_groups() -> serde_json::Value {
    let groups: Vec<_> = ["de", "fr", "pt-br"]
        .map(|label| serde_json::json!({"id": format!("demo-{label}"), "label": label}))
        .into();
    serde_json::json!({
        "meetingCapability": {"interpretationEnabled": true},
        "meetingGroups": {"groups": {"languageGroup": groups}},
    })
}

pub const DEMO_OWN_MRI: &str = "8:orgid:demo-me";
pub const DEMO_RING_ID: u64 = 9001;
pub const DEMO_SENSITIVITY_LABEL: uuid::Uuid = uuid::Uuid::from_u128(1);
const DEMO_CALLER: (&str, &str) = ("8:orgid:demo-mara", "Mara Lindqvist");
const DEMO_GUESTS: [&str; 12] = [
    "Mara Lindqvist",
    "Jonas Ortega",
    "Priya Nair",
    "Lea Schneider",
    "Tobias Klein",
    "Ines Duarte",
    "Noor Haddad",
    "Felix Brandt",
    "Yuki Tanaka",
    "Carlos Mendez",
    "Sofia Rossi",
    "Emil Nowak",
];

pub type Person = (String, String);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum DemoScene {
    #[default]
    Plain,
    Call,
    Recording,
    Consent,
    Timer,
    Interpretation,
    GreenRoom,
    Hold,
    Held,
    Consult,
    MeetingHold,
    MeetingHeld,
    MeetingInfo,
    Breakout,
    Whiteboard,
    Document,
    Network,
    Gallery,
    Sharing,
    Mini,
    MiniOff,
    MiniShare,
    GalleryShare,
    WindowShare,
    Blocked,
    Removed,
    Dropped,
}

impl DemoScene {
    pub fn from_name(name: &str) -> Option<Self> {
        Some(match name.trim() {
            "call" => DemoScene::Call,
            "recording" => DemoScene::Recording,
            "consent" => DemoScene::Consent,
            "timer" => DemoScene::Timer,
            "interpretation" => DemoScene::Interpretation,
            "green-room" => DemoScene::GreenRoom,
            "hold" => DemoScene::Hold,
            "held" => DemoScene::Held,
            "consult" => DemoScene::Consult,
            "meeting-hold" => DemoScene::MeetingHold,
            "meeting-held" => DemoScene::MeetingHeld,
            "meeting-info" => DemoScene::MeetingInfo,
            "breakout" => DemoScene::Breakout,
            "whiteboard" => DemoScene::Whiteboard,
            "document" => DemoScene::Document,
            "network" => DemoScene::Network,
            "gallery" => DemoScene::Gallery,
            "sharing" => DemoScene::Sharing,
            "mini" => DemoScene::Mini,
            "mini-off" => DemoScene::MiniOff,
            "mini-share" => DemoScene::MiniShare,
            "gallery-share" => DemoScene::GalleryShare,
            "window-share" => DemoScene::WindowShare,
            "blocked" => DemoScene::Blocked,
            "removed" => DemoScene::Removed,
            "dropped" => DemoScene::Dropped,
            _ => return None,
        })
    }

    pub fn is_one_to_one(self) -> bool {
        matches!(
            self,
            DemoScene::Call
                | DemoScene::Hold
                | DemoScene::Held
                | DemoScene::Consult
                | DemoScene::Network
                | DemoScene::Mini
                | DemoScene::MiniOff
                | DemoScene::MiniShare
                | DemoScene::Blocked
        )
    }

    pub fn end_cause(self) -> Option<EndCause> {
        match self {
            DemoScene::Removed => Some(EndCause::Removed),
            DemoScene::Dropped => Some(EndCause::Dropped),
            _ => None,
        }
    }

    pub fn minimized(self) -> bool {
        matches!(
            self,
            DemoScene::Mini | DemoScene::MiniOff | DemoScene::MiniShare
        )
    }

    pub fn guests(self) -> Option<usize> {
        match self {
            DemoScene::Gallery => Some(DEMO_GALLERY_GUESTS),
            DemoScene::Sharing | DemoScene::GalleryShare | DemoScene::WindowShare => {
                Some(DEMO_SHARING_GUESTS)
            }
            _ => None,
        }
    }

    fn cameras(self) -> usize {
        match self {
            DemoScene::Gallery => GALLERY_CAMERAS,
            DemoScene::MiniOff => 0,
            _ => DEMO_CAMERAS,
        }
    }

    fn speaker_ticks(self) -> u32 {
        match self {
            DemoScene::Gallery => GALLERY_SPEAKER_TICKS,
            _ => SPEAKER_TICKS,
        }
    }
}

pub const DEMO_GALLERY_GUESTS: usize = 12;
const DEMO_SHARING_GUESTS: usize = 9;
const DEMO_SHARED_WINDOW: &str = "Standup board";
const BREAKOUT_AT_TICKS: u32 = 20;
const WHITEBOARD_AT_TICKS: u32 = 5;
const DEMO_BOARD_URL: &str = "https://app.whiteboard.microsoft.com/me/whiteboards/demo";
const DEMO_DOCUMENT_URL: &str =
    "https://contoso.sharepoint.com/sites/product/Shared%20Documents/Q3-roadmap.pptx";
const DEMO_REPLACEMENT_LINK: &str = "https://demo.invalid/replacement";
const DEMO_ROOM_THREAD: &str = "19:meeting_demo-room-1@thread.v2";

pub enum DemoCall {
    Test,
    People(Vec<Person>),
    Meeting {
        guests: Vec<Person>,
        lobby: bool,
        organizer: bool,
    },
    Incoming(Person),
}

pub fn demo_guests(count: usize) -> Vec<Person> {
    DEMO_GUESTS
        .iter()
        .take(count)
        .enumerate()
        .map(|(index, name)| (format!("8:orgid:demo-guest-{index}"), (*name).to_owned()))
        .collect()
}

pub fn demo_caller() -> Person {
    (DEMO_CALLER.0.to_owned(), DEMO_CALLER.1.to_owned())
}

pub fn demo_video_ring() -> IncomingRing {
    IncomingRing {
        video: true,
        ..demo_ring()
    }
}

pub fn demo_ring() -> IncomingRing {
    let (mri, display_name) = demo_caller();
    IncomingRing {
        ring_id: DEMO_RING_ID,
        caller: Caller { mri, display_name },
        thread_id: Some("demo-chat-mara".to_owned()),
        message_id: None,
        video: false,
        is_group: false,
        subject: None,
        call_type: Default::default(),
    }
}

fn device(index: u16, name: &str) -> AudioDevice {
    AudioDevice {
        index,
        guid: format!("demo-{index}"),
        name: name.to_owned(),
    }
}

fn demo_cameras() -> Vec<CameraDevice> {
    vec![
        CameraDevice {
            key: "0".into(),
            name: "Integrated Camera".into(),
            dshow_alias: None,
        },
        CameraDevice {
            key: "1".into(),
            name: "Studio Webcam".into(),
            dshow_alias: None,
        },
    ]
}

fn demo_share_sources() -> Vec<ShareSource> {
    let window = |id: u64, title: &str| ShareSource {
        id,
        kind: ShareKind::Window,
        title: title.to_owned(),
        camera: None,
    };
    vec![
        ShareSource {
            id: 1,
            kind: ShareKind::Screen,
            title: String::new(),
            camera: None,
        },
        window(2, "Release notes - Docs"),
        window(3, DEMO_SHARED_WINDOW),
        window(4, "Terminal"),
    ]
}

fn send_demo_share_sources(control: &CallControl) {
    let sources = demo_share_sources();
    control.send(CallUpdate::ShareSources(sources.clone()));
    let apps = [
        ("Firefox", (40, 110, 230)),
        ("Rusty Teams", (60, 100, 200)),
        ("Terminal", (90, 90, 90)),
    ];
    control.send(CallUpdate::ShareApps(
        sources
            .iter()
            .filter(|source| source.kind == ShareKind::Window)
            .zip(apps)
            .map(|(source, (name, (blue, green, red)))| {
                let name = name.to_owned();
                let icon = Some(VideoPicture::solid(32, 32, blue, green, red));
                (source.id, calling::ShareApp { name, icon })
            })
            .collect(),
    ));
    for (index, source) in sources.into_iter().take(DEMO_THUMBNAILS).enumerate() {
        control.send(CallUpdate::ShareThumbnail {
            source,
            picture: Arc::new(demo_thumbnail(index as u8)),
        });
    }
}

fn demo_thumbnail(seed: u8) -> VideoPicture {
    let (width, height) = (160u32, 90u32);
    let mut bgra = Vec::with_capacity((width * height * 4) as usize);
    for row in 0..height {
        for column in 0..width {
            let shade = (column * 255 / width) as u8;
            let header = row < height / 6;
            bgra.extend_from_slice(&if header {
                [70, 50, 40, 255]
            } else {
                [
                    shade / 2 + 60,
                    seed.wrapping_mul(60)
                        .wrapping_add((row * 120 / height) as u8),
                    90,
                    255,
                ]
            });
        }
    }
    VideoPicture {
        width,
        height,
        bgra,
    }
}

fn demo_devices() -> DeviceLists {
    DeviceLists {
        inputs: vec![
            device(0, "Headset Microphone"),
            device(1, "Built-in Microphone"),
        ],
        outputs: vec![device(0, "Headset"), device(1, "Speakers")],
    }
}

pub fn start_demo_call(script: DemoCall) -> CallHandle {
    start_demo_scene_call(script, DemoScene::Plain)
}

pub fn start_demo_scene_call(script: DemoCall, scene: DemoScene) -> CallHandle {
    let (handle, control) = call_channel();
    app_base::runtime::handle().spawn(run_demo_call(control, script, scene));
    handle
}

fn roster_of(people: &[Person], cameras: usize) -> Vec<RosterEntry> {
    people
        .iter()
        .enumerate()
        .map(|(index, (mri, name))| RosterEntry {
            mri: mri.clone(),
            display_name: name.clone(),
            renamed: None,
            muted: index % 3 == 1,
            on_hold: false,
            in_lobby: false,
            has_video: index < cameras,
            sharing: false,
            hand: None,
            spotlight: None,
            manages_rooms: None,
            role: Some(demo_role(index)),
            limits: demo_limits(index),
            organizer: false,
            together_for_all: None,
            has_panorama: false,
        })
        .collect()
}

async fn run_demo_call(mut control: CallControl, script: DemoCall, scene: DemoScene) {
    control.send(CallUpdate::OwnIdentity {
        mri: DEMO_OWN_MRI.to_owned(),
    });
    let (mut people, lobby) = match &script {
        DemoCall::Test => (vec![(ECHO_MRI.to_owned(), ECHO_NAME.to_owned())], false),
        DemoCall::People(callees) => (callees.clone(), false),
        DemoCall::Meeting { guests, lobby, .. } => (guests.clone(), *lobby),
        DemoCall::Incoming(caller) => (vec![caller.clone()], false),
    };
    if !ring_until_answered(&mut control, &script).await {
        end(&control, EndReason::Cancelled);
        return;
    }
    control.send(CallUpdate::ListenOnly(false));
    control.send(CallUpdate::Devices(demo_devices()));
    control.send(CallUpdate::Cameras(demo_cameras()));
    send_demo_share_sources(&control);
    control.send(CallUpdate::Selected {
        input: DeviceChoice::SystemDefault,
        output: DeviceChoice::SystemDefault,
    });
    control.send(CallUpdate::State(CallState::Connected {
        since: Instant::now(),
    }));
    if lobby {
        control.send(CallUpdate::Lobby(true));
        if control.until_hangup(sleep(LOBBY_WAIT)).await.is_err() {
            end(&control, EndReason::LocalHangup);
            return;
        }
        control.send(CallUpdate::Lobby(false));
    }
    let mut roster = roster_of(&people, scene.cameras());
    if scene == DemoScene::MeetingHeld
        && let Some(guest) = roster.last_mut()
    {
        guest.on_hold = true;
        guest.has_video = false;
        // Keep the guest in the roster, out of the simulated speakers and cameras.
        people.pop();
    }
    if scene == DemoScene::Sharing {
        roster.push(RosterEntry {
            mri: calling::captions::RECORDING_BOT_MRI.to_owned(),
            ..RosterEntry::default()
        });
    }
    if matches!(script, DemoCall::People(_)) {
        control.send(CallUpdate::ReplacementLink(Replacement::of_call(
            DEMO_REPLACEMENT_LINK,
        )));
    }
    if matches!(
        script,
        DemoCall::Meeting {
            organizer: true,
            ..
        }
    ) {
        roster.push(demo_organizer());
        roster.extend(
            DEMO_WAITING
                .iter()
                .enumerate()
                .map(|(index, name)| demo_waiting(index, name)),
        );
    }
    if matches!(script, DemoCall::Meeting { .. }) {
        for (index, rank) in DEMO_FIRST_HANDS {
            if let Some(entry) = roster.get_mut(index) {
                entry.hand = Some(demo_hand(rank));
            }
        }
    }
    control.send(CallUpdate::Roster(roster.clone()));
    let video = !matches!(script, DemoCall::Test);
    let sharer = matches!(script, DemoCall::Meeting { .. })
        .then(|| people.get(1).map(|person| person.0.clone()))
        .flatten()
        .filter(|_| {
            !matches!(
                scene,
                DemoScene::Gallery | DemoScene::MeetingHeld | DemoScene::Document
            )
        });
    start_scene(&control, scene);
    speak_until_hangup(control, people, roster, video, sharer, scene).await;
}

async fn ring_until_answered(control: &mut CallControl, script: &DemoCall) -> bool {
    let steps: Vec<(Option<Progress>, Duration)> = match script {
        DemoCall::People(callees) if callees.is_empty() => vec![(None, CONNECT_DELAY)],
        DemoCall::People(_) => vec![
            (Some(Progress::Calling), RING_START),
            (Some(Progress::Ringing), ANSWER_DELAY - RING_START),
        ],
        DemoCall::Incoming(_) => vec![(None, INCOMING_CONNECT_DELAY)],
        DemoCall::Test | DemoCall::Meeting { .. } => vec![(None, CONNECT_DELAY)],
    };
    for (progress, wait) in steps {
        if let Some(progress) = progress {
            control.send(CallUpdate::Progress(progress));
        }
        if control.until_hangup(sleep(wait)).await.is_err() {
            return false;
        }
    }
    true
}

fn publish_together_picture(control: &CallControl, tick: u32) {
    let key = VideoKey::Person(TOGETHER_BOT_MRI.to_owned());
    let frame = pattern_frame(PatternKind::Camera, tick);
    if let Some(surface) = surface_from_i420(frame, key.max_width(), false) {
        control.video.publish_surface(key, surface);
    }
    let (width, height) = (1280u32, 192u32);
    let bgra = (0..height)
        .flat_map(|y| (0..width).map(move |x| [90 + (x / 16) as u8, 70 + (y / 4) as u8, 60, 255]))
        .flatten()
        .collect();
    let wide = VideoPicture {
        width,
        height,
        bgra,
    };
    (control.video).publish(VideoKey::Person(TOGETHER_PANORAMA.to_owned()), wide);
}

/// The people in two rows, the later ones in front.
fn demo_seats(people: &[Person]) -> Seats {
    let row = |left: f32, top: f32, width: f32, height: f32, step: f32| {
        move |(index, mri): (usize, String)| Seat {
            mri,
            left: left + step * index as f32,
            top,
            width,
            height,
        }
    };
    let everyone = std::iter::once(DEMO_OWN_MRI.to_owned())
        .chain(people.iter().map(|(mri, _)| mri.clone()))
        .take(8)
        .collect::<Vec<_>>();
    let (back, front) = everyone.split_at(everyone.len() / 2);
    let scene = (back.iter().cloned().enumerate())
        .map(row(0.1, 0.1, 0.24, 0.42, 0.2))
        .chain((front.iter().cloned().enumerate()).map(row(0.02, 0.5, 0.26, 0.46, 0.23)))
        .collect();
    let panorama = (everyone.iter().cloned().enumerate())
        .map(row(0.01, 0.1, 0.12, 0.88, 0.123))
        .collect();
    Seats { scene, panorama }
}

fn publish_demo_video(
    control: &CallControl,
    people: &[Person],
    tick: u32,
    sharing: bool,
    sharer: Option<&str>,
    camera: Option<bool>,
    cameras: usize,
) {
    if let Some(blur) = camera {
        control.video.publish(
            VideoKey::LocalCamera,
            self_view((tick + SELF_PHASE) as usize, blur),
        );
    }
    for (index, (mri, _)) in people.iter().take(cameras).enumerate() {
        let frame = pattern_frame(PatternKind::Camera, tick + index as u32 * GUEST_PHASE);
        let key = VideoKey::Person(mri.clone());
        if let Some(surface) = surface_from_i420(frame, key.max_width(), false) {
            control.video.publish_surface(key, surface);
        }
    }
    if sharing
        && sharer.is_some()
        && tick.is_multiple_of(SCREEN_EVERY_TICKS)
        && let Some(surface) = surface_from_i420(
            pattern_frame(PatternKind::Screen, tick),
            VideoKey::Screen.max_width(),
            false,
        )
    {
        control.video.publish_surface(VideoKey::Screen, surface);
    }
}

fn start_scene(control: &CallControl, scene: DemoScene) {
    match scene {
        DemoScene::Recording => {
            control.send(CallUpdate::Recording(true));
            control.send(CallUpdate::Transcribing(true));
            control.send(CallUpdate::Captions(CaptionState::On));
        }
        DemoScene::Consent => {
            control.send(CallUpdate::Recording(true));
            control.send(CallUpdate::ConsentRequired(true));
        }
        DemoScene::Timer => {
            if let Some(timer) = calling::meeting_timer::apply_action(
                None,
                calling::MeetingTimerAction::Start {
                    duration_ms: calling::DEFAULT_TIMER_DURATION_MS,
                },
                1,
                calling::now_epoch_ms() - 4_000,
            ) {
                control.send(CallUpdate::MeetingTimer(timer));
            }
        }
        DemoScene::Hold => control.send(CallUpdate::Hold(HoldState::Local)),
        DemoScene::Held => control.send(CallUpdate::Hold(HoldState::Remote)),
        DemoScene::Network => control.send(CallUpdate::Health(poor_network_health())),
        DemoScene::MiniShare | DemoScene::GalleryShare => control.send(CallUpdate::LocalShare(
            demo_share_sources()
                .into_iter()
                .find(|s| s.kind == ShareKind::Screen),
        )),
        DemoScene::WindowShare => control.send(CallUpdate::LocalShare(
            demo_share_sources()
                .into_iter()
                .find(|s| s.title == DEMO_SHARED_WINDOW),
        )),
        DemoScene::Call
        | DemoScene::Mini
        | DemoScene::MiniOff
        | DemoScene::Consult
        | DemoScene::MeetingHold
        | DemoScene::MeetingHeld
        | DemoScene::MeetingInfo
        | DemoScene::Breakout
        | DemoScene::Whiteboard
        | DemoScene::Document
        | DemoScene::Gallery
        | DemoScene::Sharing
        | DemoScene::Blocked
        | DemoScene::Removed
        | DemoScene::Dropped
        | DemoScene::Interpretation
        | DemoScene::GreenRoom
        | DemoScene::Plain => {}
    }
}

fn poor_network_health() -> CallHealth {
    CallHealth {
        level: NetworkLevel::Poor,
        cpu_limited: false,
        sample: HealthSample {
            loss_percent: 7.2,
            round_trip_ms: 310.,
            jitter_ms: 38.,
            sent_kbps: 420.,
            received_kbps: 1180.,
            video_sent_kbps: 380.,
            video_fps: 15.,
            video_width: 640,
            video_height: 360,
            limitation: Limitation::Bandwidth,
        },
        transport: TransportDetails {
            dtls_state: "Connected".to_owned(),
            tls_version: "FEFD".to_owned(),
            dtls_cipher: "TLS_ECDHE_RSA_WITH_AES_128_GCM_SHA256".to_owned(),
            srtp_cipher: "AEAD_AES_128_GCM".to_owned(),
            local_fingerprint: String::new(),
            remote_fingerprint: String::new(),
        },
        path: MediaPath::Direct,
    }
}

fn scene_tick(control: &CallControl, scene: DemoScene, ticks: u32, people: &[Person]) {
    match scene {
        DemoScene::Breakout if ticks == BREAKOUT_AT_TICKS => {
            control.send(CallUpdate::BreakoutMove(BreakoutMove {
                room_name: "Room 1".to_owned(),
                target: MeetingTarget {
                    thread_id: DEMO_ROOM_THREAD.to_owned(),
                    message_id: None,
                    tenant_id: "demo-tenant".to_owned(),
                    organizer_id: "demo-me".to_owned(),
                    meeting_data: None,
                },
                returning: false,
            }))
        }
        DemoScene::Whiteboard if ticks == WHITEBOARD_AT_TICKS => {
            control.send(CallUpdate::Whiteboard(Some(ContentShare {
                session_id: "demo-whiteboard".to_owned(),
                presenter: people.first().map(|person| person.0.clone()),
                subject: "Whiteboard".to_owned(),
                url: Some(DEMO_BOARD_URL.to_owned()),
                whiteboard: true,
                app_id: None,
                pass_through: None,
            })))
        }
        DemoScene::Document if ticks == WHITEBOARD_AT_TICKS => {
            control.send(CallUpdate::Whiteboard(Some(ContentShare {
                session_id: "demo-document".to_owned(),
                presenter: people.first().map(|person| person.0.clone()),
                subject: "Q3 Roadmap.pptx".to_owned(),
                url: Some(DEMO_DOCUMENT_URL.to_owned()),
                whiteboard: false,
                app_id: None,
                pass_through: None,
            })))
        }
        _ => {}
    }
}

async fn speak_until_hangup(
    mut control: CallControl,
    people: Vec<Person>,
    mut roster: Vec<RosterEntry>,
    video: bool,
    mut sharer: Option<String>,
    scene: DemoScene,
) {
    let started = Instant::now();
    let mut video_ticks = 0u32;
    let mut sharing = false;
    let mut camera_on = false;
    let mut held = false;
    let mut incoming_video = true;
    let mut blur = false;
    let mut breakout_rooms = MeetingRooms::default();
    let mut captions_on = scene == DemoScene::Recording;
    let mut recording_on = matches!(scene, DemoScene::Recording | DemoScene::Consent);
    let mut transcribing_on = scene == DemoScene::Recording;
    let mut caption_ticks = 0usize;
    let mut video_tick = interval(VIDEO_PERIOD);
    let mut muted = false;
    let mut input = DeviceChoice::SystemDefault;
    let mut output = DeviceChoice::SystemDefault;
    let mut ticks = 0u32;
    let mut share_sound = false;
    let mut capability = MeetingCapability {
        renaming: true,
        ..MeetingCapability::default()
    };
    if scene == DemoScene::Recording {
        capability.sensitivity_label = Some(DEMO_SENSITIVITY_LABEL);
    }
    control.send(CallUpdate::Capability(capability));
    let mut green_room = calling::GreenRoom::default();
    if scene == DemoScene::GreenRoom {
        green_room.apply(&demo_green_room("staging"), DEMO_OWN_MRI, "demo");
        control.send(CallUpdate::GreenRoom(green_room.clone()));
    }
    let mut interpretation = calling::Interpretation::default();
    if scene == DemoScene::Interpretation {
        interpretation.apply(&demo_language_groups(), DEMO_OWN_MRI, "demo");
        control.send(CallUpdate::Interpretation(interpretation.clone()));
    }
    let mut meeting_timer = calling::meeting_timer::MeetingTimerWatcher::default();
    if scene == DemoScene::Timer
        && let Some(timer) = calling::meeting_timer::apply_action(
            None,
            calling::MeetingTimerAction::Start {
                duration_ms: calling::DEFAULT_TIMER_DURATION_MS,
            },
            1,
            calling::now_epoch_ms() - 4_000,
        )
    {
        meeting_timer.record_local("demo".to_owned(), timer);
    }
    let mut tick = interval(LEVEL_PERIOD);
    loop {
        tokio::select! {
            _ = video_tick.tick(), if !held && (video || camera_on) => {
                let elapsed = started.elapsed();
                let share_now = sharer.is_some() && (scene == DemoScene::Sharing || (SHARE_START..SHARE_END).contains(&elapsed));
                if share_now != sharing {
                    sharing = share_now;
                    control.send(CallUpdate::ScreenShare(sharer.clone().filter(|_| sharing)));
                }
                publish_demo_video(&control, if incoming_video { people.as_slice() } else { &[] }, video_ticks, sharing, sharer.as_deref(), camera_on.then_some(blur), scene.cameras());
                if roster.iter().any(|entry| entry.mri == TOGETHER_BOT_MRI) {
                    publish_together_picture(&control, video_ticks);
                }
                video_ticks += 1;
            }
            _ = tick.tick(), if !held => {
                let phase = ticks % CYCLE_TICKS;
                let remote_speaks = REMOTE_SPEAKS.contains(&phase);
                control.send(CallUpdate::Levels {
                    local: if LOCAL_SPEAKS.contains(&phase) && !muted { local_level(phase) } else { 0.0 },
                    remote: if remote_speaks { SPEAKING_LEVEL } else { 0.0 },
                });
                if people.len() > 1 && ticks.is_multiple_of(scene.speaker_ticks()) {
                    let speaker = &people[(ticks / scene.speaker_ticks()) as usize % people.len()];
                    control.send(CallUpdate::Speakers(vec![speaker.0.clone()]));
                }
                if ticks % REACTION_EVERY_TICKS == REACTION_EVERY_TICKS / 2
                    && let Some((mri, _)) = people.get((ticks / REACTION_EVERY_TICKS) as usize % people.len().max(1))
                {
                    let reaction = Reaction::ALL[(ticks / REACTION_EVERY_TICKS) as usize % Reaction::ALL.len()].clone();
                    control.send(CallUpdate::Reaction { mri: mri.clone(), reaction });
                }
                if captions_on {
                    if let Some(entry) = demo_caption(&people, caption_ticks) {
                        control.send(CallUpdate::Caption(entry));
                    }
                    caption_ticks += 1;
                }
                if ticks.is_multiple_of(SAMPLE_EVERY_TICKS) {
                    control.send(CallUpdate::Sample(demo_sample(ticks, video)));
                }
                scene_tick(&control, scene, ticks, &people);
                ticks += 1;
            }
            command = control.recv() => match command {
                Some(CallCommand::Mute(command)) => {
                    muted = command.target(muted);
                    control.send(CallUpdate::Muted(muted));
                }
                Some(CallCommand::DisableAudio) => {
                    muted = true;
                    control.send(CallUpdate::Muted(muted));
                }
                Some(CallCommand::SelectInput(choice)) => {
                    input = choice;
                    control.send(CallUpdate::Selected { input: input.clone(), output: output.clone() });
                }
                Some(CallCommand::SelectOutput(choice)) => {
                    output = choice;
                    control.send(CallUpdate::Selected { input: input.clone(), output: output.clone() });
                }
                Some(CallCommand::RefreshDevices) => control.send(CallUpdate::Devices(demo_devices())),
                Some(CallCommand::SetCamera(on)) => {
                    camera_on = on;
                    control.send(CallUpdate::Camera(on));
                }
                Some(CallCommand::SelectCamera(_)) => control.video.finish_camera_pick(),
                Some(CallCommand::SetMicSettings(_) | CallCommand::SetSpeakerVolume(_)) => {}
                Some(CallCommand::StartShare(source)) => {
                    if sharer.take().is_some() && std::mem::take(&mut sharing) {
                        control.send(CallUpdate::ScreenShare(None));
                    }
                    if matches!(scene, DemoScene::Whiteboard | DemoScene::Document) {
                        control.send(CallUpdate::Whiteboard(None));
                    }
                    control.send(CallUpdate::LocalShare(Some(source)));
                    if share_sound {
                        control.send(CallUpdate::ShareSound(true));
                    }
                }
                Some(CallCommand::StopShare | CallCommand::ShareLost(_)) => {
                    control.send(CallUpdate::LocalShare(None))
                }
                Some(CallCommand::SetShareSound(on)) => share_sound = on,
                Some(CallCommand::PauseShare(paused)) => {
                    control.send(CallUpdate::SharePaused(paused))
                }
                Some(command @ (CallCommand::RaiseHand(_) | CallCommand::LowerOwnHand)) => {
                    let raised = matches!(command, CallCommand::RaiseHand(_));
                    set_demo_hand(&mut roster, DEMO_OWN_MRI, raised);
                    control.send(CallUpdate::Roster(roster.clone()));
                }
                Some(CallCommand::LowerHand { mri }) => {
                    set_demo_hand(&mut roster, &mri, false);
                    control.send(CallUpdate::Roster(roster.clone()));
                }
                Some(CallCommand::LowerAllHands) => {
                    roster.iter_mut().for_each(|entry| entry.hand = None);
                    control.send(CallUpdate::Roster(roster.clone()));
                }
                Some(CallCommand::SendReaction(reaction, _)) => {
                    control.send(CallUpdate::Reaction { mri: DEMO_OWN_MRI.to_owned(), reaction });
                }
                Some(CallCommand::Admit { mri }) => {
                    roster.iter_mut().filter(|entry| entry.mri == mri).for_each(|entry| entry.in_lobby = false);
                    control.send(CallUpdate::Roster(roster.clone()));
                }
                Some(CallCommand::AdmitAll) => {
                    roster.iter_mut().for_each(|entry| entry.in_lobby = false);
                    control.send(CallUpdate::Roster(roster.clone()));
                }
                Some(CallCommand::Deny { mri } | CallCommand::RemoveParticipant { mri }) => {
                    roster.retain(|entry| entry.mri != mri);
                    control.send(CallUpdate::Roster(roster.clone()));
                }
                Some(CallCommand::MuteParticipant { mri }) => {
                    roster.iter_mut().filter(|entry| entry.mri == mri).for_each(|entry| entry.muted = true);
                    control.send(CallUpdate::Roster(roster.clone()));
                }
                Some(CallCommand::RenameSelf(name)) => {
                    let renamed = Some(name).filter(|name| !name.is_empty());
                    match roster.iter_mut().find(|entry| entry.mri == DEMO_OWN_MRI) {
                        Some(own) => own.renamed = renamed,
                        None => roster.push(RosterEntry { mri: DEMO_OWN_MRI.to_owned(), renamed, ..RosterEntry::default() }),
                    }
                    control.send(CallUpdate::Roster(roster.clone()));
                }
                Some(CallCommand::StartMeeting) => {
                    green_room.apply(&demo_green_room("live"), DEMO_OWN_MRI, "demo");
                    control.send(CallUpdate::GreenRoom(green_room.clone()));
                }
                Some(CallCommand::MuteAll) => {
                    roster.iter_mut().filter(|entry| entry.mri != DEMO_OWN_MRI).for_each(|entry| entry.muted = true);
                    control.send(CallUpdate::Roster(roster.clone()));
                }
                Some(CallCommand::SetLock(locked)) => {
                    capability.locked = locked;
                    control.send(CallUpdate::Capability(capability));
                }
                Some(CallCommand::SetRole { mri, role }) => {
                    roster.iter_mut().filter(|entry| entry.mri == mri).for_each(|entry| entry.role = Some(role));
                    control.send(CallUpdate::Roster(roster.clone()));
                }
                Some(CallCommand::SetAttendeeModality { mri, modality, allowed }) => {
                    if let Some(entry) = roster.iter_mut().find(|entry| entry.mri == mri) {
                        let (blocked, released) = match modality {
                            Modality::Mic => (&mut entry.limits.mic_blocked, &mut entry.limits.mic_released),
                            Modality::Camera => (&mut entry.limits.camera_blocked, &mut entry.limits.camera_released),
                        };
                        *blocked = (!allowed).then(|| demo_state("demo-blocked", 1));
                        *released = None;
                    }
                    control.send(CallUpdate::Roster(roster.clone()));
                }
                Some(CallCommand::SetAttendeeRestrictions { mic_off, camera_off }) => {
                    capability.attendee_mic_off = mic_off;
                    capability.attendee_camera_off = camera_off;
                    control.send(CallUpdate::Capability(capability));
                }
                Some(CallCommand::Invite { callees, .. }) => {
                    for callee in callees {
                        roster.push(RosterEntry { mri: callee.mri, display_name: callee.display_name, role: Some(MeetingRole::Attendee), ..RosterEntry::default() });
                    }
                    let bot = roster.iter_mut().find(|entry| entry.mri == TOGETHER_BOT_MRI);
                    let seats = bot.map(|bot| {
                        bot.has_panorama = true;
                        demo_seats(&people)
                    });
                    control.send(CallUpdate::Roster(roster.clone()));
                    if let Some(seats) = seats {
                        control.send(CallUpdate::TogetherSeats(seats));
                    }
                }
                Some(CallCommand::Merge { callee, .. }) => {
                    roster.push(RosterEntry { mri: callee.mri, display_name: callee.display_name, ..RosterEntry::default() });
                    control.send(CallUpdate::Roster(roster.clone()));
                    control.send(CallUpdate::MergeResult { succeeded: true });
                }
                Some(CallCommand::ManageBreakoutRooms) => {
                    demo_controller(&mut roster, DEMO_OWN_MRI);
                    control.send(CallUpdate::Roster(roster.clone()));
                }
                Some(CallCommand::BreakoutRooms(request)) => {
                    // The first manager you choose takes over at once.
                    if let RoomsRequest::SaveSettings(settings) = &request
                        && let Some(manager) = settings.managers().first()
                    {
                        demo_controller(&mut roster, &manager.mri);
                        control.send(CallUpdate::Roster(roster.clone()));
                    }
                    demo_rooms(&mut breakout_rooms, request);
                    control.send(CallUpdate::BreakoutRooms(Ok(breakout_rooms.clone())));
                }
                Some(CallCommand::LoadMeetingOptions) => control.send(CallUpdate::MeetingOptions(Ok(demo_options()))),
                Some(CallCommand::SaveMeetingOptions(_)) => control.send(CallUpdate::MeetingOptionsSaved(Ok(demo_options()))),
                Some(CallCommand::SetFacilitator { enabled, language, .. }) => {
                    if enabled
                        && let Some(language) = language
                    {
                        control.send(CallUpdate::SpokenLanguage(language));
                        transcribing_on = true;
                        control.send(CallUpdate::Transcribing(true));
                    }
                    control.send(CallUpdate::Facilitator(enabled));
                }
                Some(CallCommand::ChooseTogetherScene(url)) => {
                    let scene = super::together::SCENES.iter().find(|scene| scene.url() == url);
                    if let Some(scene) = scene {
                        control.send(CallUpdate::TogetherScene(TogetherNews::Scene {
                            id: scene.id.to_owned(),
                            by: Some(DEMO_OWN_MRI.to_owned()),
                        }));
                    }
                }
                Some(CallCommand::TogetherForAll(on)) => {
                    if let Some(bot) = roster.iter_mut().find(|entry| entry.mri == TOGETHER_BOT_MRI) {
                        bot.together_for_all = on.then(|| DEMO_OWN_MRI.to_owned());
                    }
                    control.send(CallUpdate::Roster(roster.clone()));
                }
                Some(CallCommand::Spotlight { mri }) => {
                    let rank = roster.iter().filter_map(|entry| entry.spotlight.as_ref().map(|state| state.rank)).max().unwrap_or(0) + 1;
                    if let Some(entry) = roster.iter_mut().find(|entry| entry.mri == mri) {
                        entry.spotlight = Some(demo_spotlight(rank));
                    }
                    control.send(CallUpdate::Roster(roster.clone()));
                }
                Some(CallCommand::StopSpotlight { mri }) => {
                    roster.iter_mut().filter(|entry| entry.mri == mri).for_each(|entry| entry.spotlight = None);
                    control.send(CallUpdate::Roster(roster.clone()));
                }
                Some(CallCommand::SetCaptions(on)) => {
                    captions_on = on;
                    caption_ticks = 0;
                    control.send(CallUpdate::Captions(if on { CaptionState::On } else { CaptionState::Off }));
                }
                Some(CallCommand::SetBackground(choice)) => blur = choice != BackgroundChoice::None,
                Some(CallCommand::SetIncomingVideo(enabled)) => {
                    incoming_video = enabled;
                    people.iter().for_each(|(mri, _)| control.video.forget(&VideoKey::Person(mri.clone())));
                    control.send(CallUpdate::IncomingVideo(enabled));
                }
                Some(CallCommand::SetCameraEffects(_) | CallCommand::SetVideoQuality(_) | CallCommand::SetVideoWants(_) | CallCommand::SetShareMotion(_) | CallCommand::SetPresenterMode(_)) => {}
                Some(CallCommand::StartRecording { kind, language, .. }) => {
                    control.send(CallUpdate::SpokenLanguage(language));
                    recording_on = kind != RecordingKind::TranscriptOnly;
                    transcribing_on = true;
                    control.send(CallUpdate::Recording(recording_on));
                    control.send(CallUpdate::RecordingAudioOnly(kind == RecordingKind::AudioOnly));
                    control.send(CallUpdate::Transcribing(true));
                }
                Some(CallCommand::StopRecording { scope }) => {
                    recording_on = recording_on && scope == StopScope::TranscriptionOnly;
                    transcribing_on = transcribing_on && scope == StopScope::RecordingOnly;
                    control.send(CallUpdate::Recording(recording_on));
                    control.send(CallUpdate::Transcribing(transcribing_on));
                }
                Some(CallCommand::SetCaptionLanguage(language)) => {
                    control.send(CallUpdate::SpokenLanguage(language.clone()));
                    // The people of the demo speak English.
                    let detection = calling::LanguageDetection { detected: "en".into(), current: language };
                    control.send(CallUpdate::LanguageDetected { detection, transcript_is_mine: true });
                }
                Some(CallCommand::ConsentToRecording) => control.send(CallUpdate::ConsentRequired(false)),
                Some(command @ (CallCommand::Hold(_) | CallCommand::HoldForSwitch)) => {
                    let hold = command != CallCommand::Hold(false);
                    held = hold;
                    if hold {
                        control.send(CallUpdate::LocalShare(None));
                        control.send(CallUpdate::ShareSound(false));
                    } else {
                        tick.reset();
                        video_tick.reset();
                    }
                    control.send(CallUpdate::Camera(camera_on && !hold));
                    control.send(CallUpdate::Hold(if hold { HoldState::Local } else { HoldState::Active }));
                    if command == CallCommand::HoldForSwitch {
                        control.send(CallUpdate::HeldForSwitch);
                    }
                }
                Some(CallCommand::Transfer { .. }) => {
                    control.send(CallUpdate::TransferResult { succeeded: true });
                    control.send(CallUpdate::Notice("Call transferred".to_owned()));
                    end(&control, EndReason::LocalHangup);
                    return;
                }
                Some(CallCommand::OpenWhiteboard { .. }) => control.send(CallUpdate::WhiteboardUrl(DEMO_BOARD_URL.to_owned())),
                Some(CallCommand::ShareBoard { .. }) => control.send(CallUpdate::OwnBoard(Some(ContentShare {
                    session_id: "own-board".into(),
                    presenter: None,
                    subject: String::new(),
                    url: Some(DEMO_BOARD_URL.to_owned()),
                    whiteboard: true,
                    app_id: None,
                    pass_through: None,
                }))),
                Some(CallCommand::ShareApp(app)) => control.send(CallUpdate::OwnBoard(Some(ContentShare {
                    session_id: "own-app".into(),
                    presenter: None,
                    subject: app.name,
                    url: Some(app.url),
                    whiteboard: false,
                    app_id: Some(app.app_id),
                    pass_through: None,
                }))),
                Some(CallCommand::StopBoard) => control.send(CallUpdate::OwnBoard(None)),
                Some(CallCommand::BoardAddress(_)) => {}
                Some(CallCommand::ListenTo(group)) => {
                    interpretation.choose(group);
                    control.send(CallUpdate::Interpretation(interpretation.clone()));
                }
                Some(CallCommand::MeetingTimer(action)) => {
                    if let Some(next) = calling::meeting_timer::apply_action(
                        meeting_timer.current(),
                        action,
                        meeting_timer.next_sequence(),
                        calling::now_epoch_ms(),
                    ) {
                        meeting_timer.record_local("demo".to_owned(), next.clone());
                        control.send(CallUpdate::MeetingTimer(next));
                    }
                }
                Some(CallCommand::RefreshShareSources | CallCommand::ListShareSources) => send_demo_share_sources(&control),
                Some(
                    CallCommand::StartPortalShare(_)
                    | CallCommand::AbandonPortalShare { .. }
                    | CallCommand::FinishPortalShare { .. },
                ) => {}
                Some(CallCommand::Hangup | CallCommand::EndMeeting) | None => {
                    end(&control, EndReason::LocalHangup);
                    return;
                }
            },
        }
    }
}

fn demo_role(index: usize) -> MeetingRole {
    match index {
        3 => MeetingRole::Organizer,
        0 | 1 => MeetingRole::Presenter,
        _ => MeetingRole::Attendee,
    }
}

fn demo_limits(index: usize) -> AttendeeLimits {
    AttendeeLimits {
        mic_blocked: (index == 5).then(|| demo_state("demo-blocked-5", 1)),
        ..AttendeeLimits::default()
    }
}

fn demo_state(id: &str, rank: u64) -> PublishedState {
    PublishedState {
        state_id: id.to_owned(),
        rank,
    }
}

fn demo_controller(roster: &mut Vec<RosterEntry>, mri: &str) {
    if !roster.iter().any(|entry| entry.mri == mri) {
        roster.push(RosterEntry {
            mri: mri.to_owned(),
            ..RosterEntry::default()
        });
    }
    for entry in roster {
        entry.manages_rooms = (entry.mri == mri).then(|| demo_state("demo-rooms", 1));
    }
}

pub fn demo_rooms(meeting: &mut MeetingRooms, request: RoomsRequest) {
    let rooms = &mut meeting.rooms;
    let room = |name: String| {
        let target = MeetingTarget {
            thread_id: format!("19:meeting_{name}@thread.v2"),
            message_id: None,
            tenant_id: "demo".into(),
            organizer_id: "demo".into(),
            meeting_data: None,
        };
        BreakoutRoom::new(name, target)
    };
    match request {
        RoomsRequest::Load | RoomsRequest::Announce { .. } => {}
        RoomsRequest::Open(_) | RoomsRequest::Close(_) => {}
        RoomsRequest::Create { names, people } => {
            rooms.extend(names.into_iter().map(room));
            for (room, people) in rooms.iter_mut().zip(people) {
                room.people = people;
            }
        }
        RoomsRequest::Add { name } => rooms.push(room(name)),
        RoomsRequest::Change(changed) => {
            for new in changed {
                let old = rooms.iter_mut().find(|room| room.target == new.target);
                if let Some(old) = old {
                    *old = new;
                }
            }
        }
        RoomsRequest::Delete(target) => rooms.retain(|room| room.target != target),
        RoomsRequest::DeleteAll => rooms.clear(),
        RoomsRequest::SaveSettings(settings) => meeting.settings = settings,
    }
}

fn demo_invitee(user_id: &str, name: &str) -> serde_json::Value {
    serde_json::json!({
        "mri": format!("8:orgid:{user_id}"),
        "objectId": user_id,
        "upn": format!("{name}@example.com"),
    })
}

pub fn demo_options() -> MeetingOptions {
    let option = |name: &str, value: serde_json::Value| serde_json::json!({"name": name, "currentValue": value});
    MeetingOptions::from_response(&serde_json::json!({"options": [
        option("AutoAdmittedUsers", serde_json::json!("EveryoneInCompany")),
        option("PresenterOption", serde_json::json!("Everyone")),
        option("AttendeeRestrictions", serde_json::json!("UnRestricted")),
        option("AllowMeetingChat", serde_json::json!("Enabled")),
        option("AllowTeamsMeetingReactions", serde_json::json!(true)),
        option("AutoRecordAndTranscribeMode", serde_json::json!("Off")),
        option("UsersCanAdmitFromLobby", serde_json::json!("OrganizersAndPresentersOnly")),
        option("AllowPstnUsersToBypassLobby", serde_json::json!(false)),
        option("EntryExitAnnouncementsEnabled", serde_json::json!(false)),
        option("WhoCanAccessTranscriptAndRecording", serde_json::json!("Default")),
        option("YammerQNAEnabled", serde_json::json!(false)),
        option("AttendanceReportEnabled", serde_json::json!(true)),
        option("StagingRoomEnabled", serde_json::json!(false)),
        option("IsGroupCopilotEnabled", serde_json::json!(false)),
        serde_json::json!({
            "name": "CoOrganizers",
            "selectedPeople": [demo_invitee("demo-mara", "mara")],
            "maxPeopleSelectionAllowed": 10,
        }),
        serde_json::json!({
            "name": "Interpretation",
            "currentValue": false,
            "interpreters": [],
            "languages": ["de", "en", "es", "fr", "pt", "pt-pt"],
        }),
        serde_json::json!({
            "name": "SelectedSensitivityLabel",
            "currentValue": {"id": DEMO_SENSITIVITY_LABEL, "name": "Staff only"},
            "values": [
                {"id": "", "name": "None"},
                {"id": "demo-public", "name": "Public", "priority": 2},
                {"id": "demo-internal", "name": "Internal", "subLabels": [
                    {"id": "demo-partners", "name": "With partners", "priority": 3},
                    {"id": DEMO_SENSITIVITY_LABEL, "name": "Staff only", "priority": 4},
                ]},
            ],
        }),
    ], "invitees": [
        demo_invitee("demo-mara", "mara"),
        demo_invitee("demo-jonas", "jonas"),
        demo_invitee("demo-priya", "priya"),
    ]}))
    .expect("the demo options are complete")
}

fn demo_organizer() -> RosterEntry {
    RosterEntry {
        mri: DEMO_OWN_MRI.to_owned(),
        display_name: "You".to_owned(),
        muted: false,
        in_lobby: false,
        has_video: false,
        sharing: false,
        hand: None,
        spotlight: None,
        organizer: true,
        role: Some(MeetingRole::Organizer),
        ..Default::default()
    }
}

fn demo_waiting(index: usize, name: &str) -> RosterEntry {
    RosterEntry {
        mri: format!("8:orgid:demo-waiting-{index}"),
        display_name: name.to_owned(),
        muted: false,
        in_lobby: true,
        has_video: false,
        sharing: false,
        hand: None,
        spotlight: None,
        organizer: false,
        ..Default::default()
    }
}

fn demo_spotlight(rank: u64) -> PublishedState {
    PublishedState {
        state_id: format!("demo-spotlight-{rank}"),
        rank,
    }
}

fn demo_caption(people: &[Person], tick: usize) -> Option<CaptionEntry> {
    let line = tick / (CAPTION_HOLD_TICKS * 2);
    if line >= DEMO_CAPTIONS.len() {
        return None;
    }
    let within = tick % (CAPTION_HOLD_TICKS * 2);
    let (speaker, text) = DEMO_CAPTIONS[line];
    let words: Vec<&str> = text.split(' ').collect();
    let shown = ((within + 1) * CAPTION_WORDS_PER_TICK).min(words.len());
    let said = words[..shown].join(" ");
    let (mri, name) = people.get(speaker % people.len().max(1))?;
    Some(CaptionEntry {
        id: format!("demo-caption-{}", tick / (CAPTION_HOLD_TICKS * 2)),
        id_source: calling::captions::CaptionIdSource::Utterance,
        user_id: mri.clone(),
        display_name: name.clone(),
        text: said.replace(DEMO_PROFANE_WORD, "****"),
        raw_text: said.contains(DEMO_PROFANE_WORD).then_some(said),
        is_final: Some(shown == words.len()),
    })
}

fn demo_hand(rank: u64) -> RaisedHand {
    RaisedHand {
        state_id: format!("demo-hand-{rank}"),
        rank,
    }
}

fn set_demo_hand(roster: &mut Vec<RosterEntry>, mri: &str, raised: bool) {
    let next_rank = roster
        .iter()
        .filter_map(|entry| entry.hand.as_ref().map(|hand| hand.rank))
        .max()
        .unwrap_or(0)
        + 1;
    if !raised {
        if let Some(entry) = roster.iter_mut().find(|entry| entry.mri == mri) {
            entry.hand = None;
        }
        roster.retain(|entry| {
            entry.mri != DEMO_OWN_MRI || entry.hand.is_some() || entry.renamed.is_some()
        });
        return;
    }
    match roster.iter_mut().find(|entry| entry.mri == mri) {
        Some(entry) => entry.hand = Some(demo_hand(next_rank)),
        None => roster.push(RosterEntry {
            mri: mri.to_owned(),
            display_name: "You".to_owned(),
            muted: false,
            in_lobby: false,
            has_video: false,
            sharing: false,
            hand: Some(demo_hand(next_rank)),
            spotlight: None,
            organizer: false,
            ..Default::default()
        }),
    }
}

fn end(control: &CallControl, reason: EndReason) {
    control.send(CallUpdate::State(CallState::Ended { reason }));
    control.send(CallUpdate::Diagnostics(Box::new(demo_diagnostics())));
}

fn demo_sample(ticks: u32, video: bool) -> StatsSample {
    let packets = u64::from(ticks) * SAMPLE_PACKETS_PER_TICK;
    StatsSample {
        audio_in_packets: packets,
        audio_out_packets: packets,
        audio_in_level: 0.05,
        audio_out_level: 0.04,
        video: if video {
            VideoReport {
                inbound_packets: packets * 4,
                inbound_frames_decoded: packets,
                inbound_width: 1280,
                inbound_height: 720,
                outbound_packets: packets * 3,
                outbound_frames_encoded: packets,
                outbound_width: 640,
                outbound_height: 360,
                ..VideoReport::default()
            }
        } else {
            VideoReport::default()
        },
        ..StatsSample::default()
    }
}

fn demo_diagnostics() -> CallDiagnostics {
    let entry = |elapsed_ms: u128, label: &str, detail: &str| TimelineEntry {
        elapsed_ms,
        label: label.to_owned(),
        detail: detail.to_owned(),
    };
    let line = |kind: &str, mid: &str, codecs: &[&str]| SdpLine {
        kind: kind.to_owned(),
        mid: mid.to_owned(),
        direction: "sendrecv".to_owned(),
        codecs: codecs.iter().map(|codec| (*codec).to_owned()).collect(),
        payload_count: codecs.len(),
        ssrc_count: 1,
        rejected: false,
    };
    CallDiagnostics {
        timeline: vec![
            entry(5, "Trouter checked", "answered in 0 ms"),
            entry(40, "setLocalDescription", "2 m-line(s) signaled"),
            entry(900, "ICE state", "Connected"),
            entry(950, "PeerConnection state", "Connected"),
        ],
        sdp: vec![
            SdpSummary {
                at_ms: 40,
                role: "local offer".to_owned(),
                lines: vec![line("audio", "0", &["opus"]), line("video", "1", &["H264"])],
            },
            SdpSummary {
                at_ms: 800,
                role: "remote answer".to_owned(),
                lines: vec![line("audio", "0", &["opus"]), line("video", "1", &["H264"])],
            },
        ],
        ice_connected_ms: Some(900),
        peer_connected_ms: Some(950),
        selected_pair: Some("local Host/udp <-> remote Host/udp".to_owned()),
        tls_version: "1.2".to_owned(),
        dtls_cipher: "demo".to_owned(),
        srtp_cipher: "demo".to_owned(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn demo_guests_have_distinct_mris_and_names() {
        let guests = demo_guests(12);
        assert_eq!(guests.len(), 12);
        let mut mris: Vec<&String> = guests.iter().map(|guest| &guest.0).collect();
        mris.sort();
        mris.dedup();
        assert_eq!(mris.len(), 12);
    }

    /// The next share must not ask about a presenter who was replaced already.
    #[tokio::test]
    async fn a_share_over_a_document_takes_it_away() {
        let (mut handle, control) = call_channel();
        let script = DemoCall::Meeting {
            guests: demo_guests(3),
            lobby: false,
            organizer: false,
        };
        let call = tokio::spawn(run_demo_call(control, script, DemoScene::Document));
        let mut next_content = async || {
            loop {
                let update = tokio::time::timeout(Duration::from_secs(20), handle.updates.recv());
                if let Some(CallUpdate::Whiteboard(share)) = update.await.expect("no content") {
                    return share;
                }
            }
        };
        assert!(next_content().await.is_some());
        let source = demo_share_sources().remove(0);
        handle
            .commands
            .send(CallCommand::StartShare(source))
            .unwrap();
        assert!(next_content().await.is_none());
        call.abort();
    }

    #[test]
    fn demo_hands_queue_in_order_and_lowering_drops_the_own_entry() {
        let mut roster = roster_of(&demo_guests(3), DEMO_CAMERAS);
        set_demo_hand(&mut roster, "8:orgid:demo-guest-1", true);
        set_demo_hand(&mut roster, DEMO_OWN_MRI, true);
        let ranks: Vec<u64> = roster
            .iter()
            .filter_map(|entry| entry.hand.as_ref().map(|hand| hand.rank))
            .collect();
        assert_eq!(ranks, vec![1, 2]);
        set_demo_hand(&mut roster, DEMO_OWN_MRI, false);
        assert!(roster.iter().all(|entry| entry.mri != DEMO_OWN_MRI));
    }

    #[test]
    fn demo_captions_stop_after_the_last_line() {
        let people = demo_guests(3);
        let ticks_per_line = CAPTION_HOLD_TICKS * 2;
        assert!(demo_caption(&people, ticks_per_line * DEMO_CAPTIONS.len() - 1).is_some());
        assert!(demo_caption(&people, ticks_per_line * DEMO_CAPTIONS.len()).is_none());
    }

    #[test]
    fn the_demo_ring_names_a_caller_and_a_chat() {
        let ring = demo_ring();
        assert_eq!(ring.caller.display_name, "Mara Lindqvist");
        assert_eq!(ring.thread_id.as_deref(), Some("demo-chat-mara"));
    }
}
