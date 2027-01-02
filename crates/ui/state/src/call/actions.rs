use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use app_base::diagnostics::SessionDiagnostics;
use app_base::ui_locale::{localize_notice, tr, tr_with};
use calling::camera::CameraStart;
use calling::meeting::LiveMeeting;
use calling::{
    AcceptMode, CallCommand, CallHandle, CallSpec, CallState, CallUpdate, Callee, CameraEffects,
    DeviceChoice, EndReason, EngineEvent, MeetingTarget, MicSettings, MuteCommand, PresenterMode,
    Reaction, RingSignal, ShareKind, ShareSource, VideoKey,
};
use gpui_kit::*;

use super::background::{
    BACKGROUND_META_KEY, BackgroundPick, SHOWN_IMAGES, SelectionAfterRefresh, is_image_file,
    save_custom_backgrounds,
};
use super::demo::{
    DemoCall, DemoScene, demo_caller, demo_guests, demo_ring, demo_video_ring, start_demo_call,
    start_demo_scene_call,
};
use super::end_screen::{CallEndScreen, end_tone};
use super::features::{TransferCandidate, room_closed_move};
use super::launcher::sign_in_needed;
use super::media::CallMedia;
use super::mic::save_mic;
use super::model::{ActiveCall, CallKind, CallModel, ConsultTransfer, ended_notice};
use super::prejoin::{DemoMeeting, MeetingJoin};
use super::report::{
    CallRecorder, OwnIdentity, PendingReport, REPORT_FALLBACK, ReportFiles, ReportStep,
    SETTING_META_KEY, SharedFiles, SharedRecorder, missing_diagnostics_notice, shared,
};
use super::ring::{MissedCall, RingOutcome};
use super::summary::ShareTarget;
use super::target::{
    CallPlan, has_group_room, is_echo_chat, is_organizer, organized_by, plan_for_chat,
    too_big_to_ring, too_big_to_ring_text,
};
use crate::app_state::{AppEvent, AppState, CaptionLine, Selection, chat_title, selection_for};
use crate::demo::{JONAS_ID, LEA_ID, MARA_ID, PRIYA_ID, TOBIAS_ID};
use crate::notice::NoticeAction;
use app_call_model::speaker_level::SpeakerLevel;

const LOBBY_TONE_THROTTLE: Duration = Duration::from_secs(30);
const PRIVACY_URL: &str = "https://aka.ms/teamsprivacy";
const CAPTURE_NOTICE: Duration = Duration::from_secs(20);
const TIMER_REFRESH: Duration = Duration::from_millis(500);
const PICTURES_EVERY: Duration = Duration::from_millis(16);
const SHARE_SOURCES_EVERY_TICKS: u32 = 10;
const DEMO_CONSULT_TARGET: (&str, &str) = ("8:orgid:demo-guest-1", "Jonas Ortega");
const MEETING_KIND: &str = "meeting";
const GROUP_CHAT_KIND: &str = "group";
const DEMO_LOBBY_MEETING: &str = "demo-chat-meeting-retro";
const DEMO_GROUP_CALL: &str = "demo-chat-muted-lunch";
const DEMO_CROWD: usize = 11;
/// The ids of the first demo guests, for their pictures and presence.
const DEMO_CALL_PEOPLE: [&str; 5] = [MARA_ID, JONAS_ID, PRIYA_ID, LEA_ID, TOBIAS_ID];
const DEMO_SMALL_MEETING: usize = 4;
const DEMO_LIVE_MINUTES: i64 = 60;
const ORGID_PREFIX: &str = "8:orgid:";
pub const SHARE_SOUND_META_KEY: &str = "call_share_sound";
const CAMERA_META_KEY: &str = "call_camera";
const VIDEO_QUALITY_META_KEY: &str = "call_video_quality";
const INPUT_META_KEY: &str = "call_input";

pub struct CallChatTarget<'a> {
    pub conversation_id: &'a str,
    pub thread_root: Option<&'a str>,
}

impl<'a> CallChatTarget<'a> {
    pub(super) fn resolve(call: &'a ActiveCall, sidebar: &store::Sidebar) -> Option<Self> {
        let id = call.chat_thread()?.trim();
        if id.is_empty() {
            return None;
        }
        // Signaling can replace the channel with a separate, flat meeting chat.
        let channel = !id.starts_with("19:meeting_")
            && (id.ends_with("@thread.tacv2")
                || sidebar
                    .teams
                    .iter()
                    .flat_map(|team| &team.channels)
                    .any(|channel| channel.id == id));
        let thread_root = if channel {
            let valid_root = |raw: &'a str| {
                let trimmed = raw.trim();
                (!trimmed.is_empty() && trimmed != "0").then_some(trimmed)
            };
            let from_target = call
                .meeting_target
                .as_ref()
                .filter(|target| target.thread_id == id)
                .and_then(|target| target.message_id.as_deref())
                .and_then(valid_root);
            let from_signaling = call
                .model
                .meeting_chat_post
                .as_ref()
                .filter(|(thread_id, _)| thread_id == id)
                .and_then(|(_, message_id)| valid_root(message_id.as_str()));
            Some(from_target.or(from_signaling)?)
        } else {
            None
        };
        Some(Self {
            conversation_id: id,
            thread_root,
        })
    }
}

/// The real report folder for the app. Tests of this crate get a temporary folder,
/// so a test call never lands among the user's reports.
#[cfg(not(test))]
pub(crate) fn default_report_directory() -> PathBuf {
    super::report::report_directory()
}

#[cfg(test)]
pub(crate) fn default_report_directory() -> PathBuf {
    std::env::temp_dir().join("rusty-teams-test-call-reports")
}

/// Books writes of one call report and hands them to its writer task.
#[derive(Clone)]
struct ReportJobs {
    files: SharedFiles,
    queue: tokio::sync::mpsc::UnboundedSender<u64>,
}

impl ReportJobs {
    fn send(&self) {
        let job = ReportFiles::lock(&self.files).book();
        let _ = self.queue.send(job);
    }
}

/// Writes the report for one call. Jobs run one after the other, so a rewrite always
/// lands on the files of the write before it. A quit writes what is still owed itself
/// ([`AppState::write_call_reports_on_quit`]); a job it covered is skipped.
fn spawn_report_writer(
    report: &PendingReport,
    log: SessionDiagnostics,
    cx: &mut Context<AppState>,
) -> ReportJobs {
    let (queue, mut jobs) = tokio::sync::mpsc::unbounded_channel::<u64>();
    let (recorder, files) = (report.recorder.clone(), report.files.clone());
    let writer_files = files.clone();
    cx.spawn(async move |_, cx| {
        while let Some(job) = jobs.recv().await {
            recorder.borrow_mut().end_if_open();
            let snapshot = recorder.borrow().clone();
            let files = writer_files.clone();
            let outcome = cx
                .background_executor()
                .spawn(async move {
                    let document = snapshot.document();
                    ReportFiles::lock(&files).write(job, &document)
                })
                .await;
            if let Some(Err(error)) = outcome {
                report_not_saved(&log, &error, "");
            }
        }
    })
    .detach();
    ReportJobs { files, queue }
}

/// A report write failed: the diagnostics log keeps the error kind (no path, no
/// names), the debug log the full error. `when` names the moment, e.g. " on quit".
fn report_not_saved(log: &SessionDiagnostics, error: &std::io::Error, when: &str) {
    log.record(format!(
        "calls: report not saved{when} kind={:?}",
        error.kind()
    ));
    log.record_debug(format!("call test report not saved{when}: {error}"));
}

pub fn apply_sound_output(choice: &DeviceChoice) {
    let device_key = match choice {
        DeviceChoice::SystemDefault => None,
        DeviceChoice::Device(device_key) => Some(device_key.clone()),
    };
    app_desktop::notify::platform::set_sound_output(device_key);
}

const OUTPUT_META_KEY: &str = "call_output";
const EFFECTS_META_KEY: &str = "call_camera_effects";
const DEFAULT_DEVICE_META: &str = "default";

pub fn load_share_sound(store: &store::Store) -> bool {
    store.meta(SHARE_SOUND_META_KEY).ok().flatten().as_deref() == Some("1")
}

pub fn load_camera(store: &store::Store) -> DeviceChoice {
    load_device(store, CAMERA_META_KEY)
}

pub fn load_input(store: &store::Store) -> DeviceChoice {
    load_device(store, INPUT_META_KEY)
}

pub fn load_output(store: &store::Store) -> DeviceChoice {
    load_device(store, OUTPUT_META_KEY)
}

fn load_device(store: &store::Store, key: &str) -> DeviceChoice {
    match store.meta(key).ok().flatten() {
        Some(key) if !key.is_empty() && key != DEFAULT_DEVICE_META => DeviceChoice::Device(key),
        _ => DeviceChoice::SystemDefault,
    }
}

pub fn load_camera_effects(store: &store::Store) -> CameraEffects {
    store
        .meta(EFFECTS_META_KEY)
        .ok()
        .flatten()
        .map_or_else(CameraEffects::default, |value| {
            CameraEffects::from_meta(&value)
        })
}

pub fn load_video_quality(store: &store::Store) -> calling::VideoQuality {
    store
        .meta(VIDEO_QUALITY_META_KEY)
        .ok()
        .flatten()
        .as_deref()
        .map_or_else(
            calling::VideoQuality::default,
            calling::VideoQuality::from_meta,
        )
}

pub fn save_video_quality(store: &store::Store, quality: calling::VideoQuality) {
    let _ = store.set_meta(VIDEO_QUALITY_META_KEY, quality.to_meta());
}

fn device_meta(choice: &DeviceChoice) -> &str {
    match choice {
        DeviceChoice::SystemDefault => DEFAULT_DEVICE_META,
        DeviceChoice::Device(key) => key,
    }
}

fn demo_consult_target() -> TransferCandidate {
    TransferCandidate {
        mri: DEMO_CONSULT_TARGET.0.to_owned(),
        name: DEMO_CONSULT_TARGET.1.to_owned(),
        user_id: None,
        chat_id: "demo-chat-jonas".to_owned(),
    }
}

/// Per-organization call presence publisher wired to that org's presence link.
///
/// Dropping the handle resets that org's endpoint presence back to [`chatsvc::EndpointPresence::Available`].
pub struct CallPresenceHandle(tokio::sync::watch::Sender<chatsvc::EndpointPresence>);

impl CallPresenceHandle {
    pub fn new() -> (
        Self,
        tokio::sync::watch::Receiver<chatsvc::EndpointPresence>,
    ) {
        let (sender, receiver) = tokio::sync::watch::channel(chatsvc::EndpointPresence::Available);
        (Self(sender), receiver)
    }

    pub fn set(&self, presence: chatsvc::EndpointPresence) {
        self.0.send_if_modified(|current| {
            if *current == presence {
                false
            } else {
                *current = presence;
                true
            }
        });
    }
}

impl Drop for CallPresenceHandle {
    fn drop(&mut self) {
        self.set(chatsvc::EndpointPresence::Available);
    }
}

pub fn merge_endpoint_presence(
    a: chatsvc::EndpointPresence,
    b: chatsvc::EndpointPresence,
) -> chatsvc::EndpointPresence {
    fn rank(presence: chatsvc::EndpointPresence) -> u8 {
        match presence {
            chatsvc::EndpointPresence::Available => 0,
            chatsvc::EndpointPresence::InACall => 1,
            chatsvc::EndpointPresence::InAConferenceCall => 2,
            chatsvc::EndpointPresence::Presenting => 3,
        }
    }
    if rank(a) >= rank(b) { a } else { b }
}

pub(crate) fn call_endpoint_presence(
    call: Option<&ActiveCall>,
    held_call: Option<&ActiveCall>,
) -> chatsvc::EndpointPresence {
    fn for_call(model: &CallModel, held: bool) -> chatsvc::EndpointPresence {
        if !model.is_live() || model.kind == CallKind::Test {
            return chatsvc::EndpointPresence::Available;
        }
        if !held && model.hold == calling::HoldState::Active && model.local_share_source.is_some() {
            return chatsvc::EndpointPresence::Presenting;
        }
        match model.kind {
            CallKind::Direct => chatsvc::EndpointPresence::InACall,
            CallKind::Group | CallKind::Meeting => chatsvc::EndpointPresence::InAConferenceCall,
            CallKind::Test => chatsvc::EndpointPresence::Available,
        }
    }

    let primary = call
        .map(|active| for_call(&active.model, false))
        .unwrap_or_default();
    let held = held_call
        .map(|active| for_call(&active.model, true))
        .unwrap_or_default();
    merge_endpoint_presence(primary, held)
}

/// Clears the pictures and share stage of a share or camera that is no longer on.
pub(super) fn drop_stopped_media(call: &mut ActiveCall, cx: &mut App) {
    if call.model.local_share_source.is_none() {
        call.pictures.forget(&VideoKey::LocalScreen, cx);
    }
    if call.model.screen_sharer.is_none() {
        call.stage_fullscreen = false;
        call.share_stage.end();
        call.pictures.forget(&VideoKey::Screen, cx);
    }
    if !call.model.camera_on {
        call.pictures.forget(&VideoKey::LocalCamera, cx);
    }
}

fn now_unix() -> i64 {
    chrono::Utc::now().timestamp()
}

impl AppState {
    pub fn start_test_call(&mut self, cx: &mut Context<Self>) {
        if let Some(call) = &self.call {
            if call.model.kind == CallKind::Test {
                self.return_to_call(cx);
                return;
            }
            if !self.can_join_another_meeting() {
                self.refuse_second_call(cx);
                return;
            }
        }
        let pending = super::meeting_switch::PendingOutgoing {
            spec: CallSpec::Echo,
            demo: DemoCall::Test,
            camera: CameraStart::Off,
            model: CallModel::test(),
            conversation_id: None,
            user_ids: Vec::new(),
            demo_video: false,
            hold_is_ours: false,
        };
        if self.call.is_some() {
            if self.can_place_call(cx) {
                self.hold_for_outgoing(pending, cx);
            }
        } else {
            self.connect_outgoing(pending, cx);
        }
    }

    pub fn start_chat_call(&mut self, conversation_id: &str, cx: &mut Context<Self>) {
        self.ring_chat_call(conversation_id, false, cx);
    }

    /// In a group chat this is "Meet now".
    pub fn start_chat_video_call(&mut self, conversation_id: &str, cx: &mut Context<Self>) {
        self.start_chat_call_with(conversation_id, true, true, cx);
    }

    /// Rings everyone in the chat, also in a group and with video.
    pub fn ring_chat_call(
        &mut self,
        conversation_id: &str,
        with_video: bool,
        cx: &mut Context<Self>,
    ) {
        self.start_chat_call_with(conversation_id, with_video, false, cx);
    }

    fn start_chat_call_with(
        &mut self,
        conversation_id: &str,
        with_video: bool,
        room_in_group: bool,
        cx: &mut Context<Self>,
    ) {
        if let Some(call) = &self.call {
            if call.chat_thread() == Some(conversation_id) {
                self.return_to_call(cx);
                return;
            }
            if !self.can_join_another_meeting() {
                self.refuse_second_call(cx);
                return;
            }
        }
        let chat = self
            .sidebar
            .chats
            .iter()
            .find(|chat| chat.id == conversation_id);
        if chat.is_some_and(is_echo_chat) {
            self.start_test_call(cx);
            return;
        }
        let chat = self
            .sidebar
            .chats
            .iter()
            .find(|chat| chat.id == conversation_id);
        let group_chat = chat.is_some_and(|chat| chat.kind.eq_ignore_ascii_case("group"));
        // Teams' Meet now in a group chat joins the room the chat already has; it only rings
        // the members when nobody is in it. Ringing people who are already in this very
        // call makes them "unavailable".
        if group_chat && self.running_meeting(conversation_id).is_some() {
            self.join_meeting_call(conversation_id, cx);
            return;
        }
        // The group's Meet now button (the video start) opens the chat's room: it rings nobody
        // and follows the camera choice saved from the prejoin (off by default), like every
        // other join. The calls from the menu beside it ring the members.
        let room = room_in_group && chat.is_some_and(has_group_room);
        if !room && chat.is_some_and(too_big_to_ring) {
            self.raise_notice(too_big_to_ring_text(), None, cx);
            return;
        }
        let with_video = if room {
            self.join_options.camera_on
        } else {
            with_video
        };
        let plan = chat.and_then(|chat| {
            if room {
                // Nobody is invited, so nobody is shown as ringing; people appear as they join.
                return Some(CallPlan {
                    title: crate::app_state::chat_title(chat),
                    callees: Vec::new(),
                });
            }
            plan_for_chat(chat, self.directory.me.as_ref())
        });
        let Some(plan) = plan else {
            self.raise_notice(
                app_base::ui_locale::tr("calls.notice.not_callable"),
                None,
                cx,
            );
            return;
        };
        // A group chat's Meet now opens the chat's room and rings nobody, as in Teams: the
        // others see the call in the chat and join it themselves.
        let spec = CallSpec::People {
            callees: plan
                .callees
                .iter()
                .map(|(mri, name)| Callee {
                    mri: mri.clone(),
                    display_name: name.clone(),
                })
                .collect(),
            thread_id: conversation_id.to_owned(),
        };
        let user_ids = plan
            .callees
            .iter()
            .filter_map(|(mri, _)| mri.strip_prefix(ORGID_PREFIX).map(str::to_owned))
            .collect();
        let mut model = CallModel::people(&plan.title, &plan.callees);
        model.group_room = room;
        // A group chat stays a group call even when only one other person is left, matching
        // the invitation Teams receives and the incoming-ring path.
        if group_chat {
            model.kind = CallKind::Group;
        }
        let pending = super::meeting_switch::PendingOutgoing {
            spec,
            demo: DemoCall::People(plan.callees),
            camera: if with_video {
                CameraStart::Saved
            } else {
                CameraStart::Off
            },
            model,
            conversation_id: Some(conversation_id.to_owned()),
            user_ids,
            demo_video: with_video && self.mode.demo,
            hold_is_ours: false,
        };
        if self.call.is_some() {
            if self.can_place_call(cx) {
                self.hold_for_outgoing(pending, cx);
            }
        } else {
            self.connect_outgoing(pending, cx);
        }
    }

    pub(super) fn connect_outgoing(
        &mut self,
        pending: super::meeting_switch::PendingOutgoing,
        cx: &mut Context<Self>,
    ) {
        let Some(handle) = self.place_call(pending.spec, pending.demo, pending.camera, cx) else {
            return;
        };
        if !pending.user_ids.is_empty() {
            self.request_avatars(pending.user_ids, cx);
        }
        if self.call.is_some() {
            self.park_meeting();
        }
        self.begin_call(handle, pending.model, pending.conversation_id, cx);
        if pending.demo_video {
            self.send_call_command(CallCommand::SetCamera(true));
        }
    }

    pub fn join_meeting_call(&mut self, conversation_id: &str, cx: &mut Context<Self>) {
        if self.return_to_meeting_of(conversation_id, cx) {
            return;
        }
        if self.call.is_some() && !self.can_join_another_meeting() {
            self.refuse_second_call(cx);
            return;
        }
        let Some(meeting) = self.running_meeting(conversation_id).cloned() else {
            self.raise_notice(
                app_base::ui_locale::tr("calls.notice.meeting_unavailable"),
                None,
                cx,
            );
            return;
        };
        let Some(target) = meeting.target() else {
            self.raise_notice(
                app_base::ui_locale::tr("calls.notice.meeting_unavailable"),
                None,
                cx,
            );
            return;
        };
        let demo = DemoMeeting {
            guests: if conversation_id == DEMO_LOBBY_MEETING {
                DEMO_SMALL_MEETING
            } else {
                DEMO_CROWD
            },
            lobby: conversation_id == DEMO_LOBBY_MEETING,
            organizer: conversation_id != DEMO_LOBBY_MEETING,
        };
        let title = meeting
            .subject
            .clone()
            .or_else(|| {
                selection_for(&self.sidebar, conversation_id)
                    .map(|selection| crate::app_state::selection_title(&self.sidebar, &selection))
            })
            .unwrap_or_else(|| "Meeting".to_owned());
        let join = MeetingJoin {
            organizer: is_organizer(&meeting, self.directory.me.as_ref()),
            conversation_id: Some(conversation_id.to_owned()),
            join_url: None,
            target,
            title,
            demo,
        };
        self.stage_meeting_join(join, cx);
    }

    fn can_place_call(&mut self, cx: &mut Context<Self>) -> bool {
        if self.call_elsewhere {
            self.raise_notice(
                app_base::ui_locale::tr("calls.notice.call_elsewhere"),
                None,
                cx,
            );
            return false;
        }
        self.mode.demo || self.calls_available(cx)
    }

    /// Says why not when this start of the app cannot take part in calls.
    fn calls_available(&mut self, cx: &mut Context<Self>) -> bool {
        if self.mode.read_only {
            self.raise_notice(app_base::ui_locale::tr("calls.notice.read_only"), None, cx);
            return false;
        }
        if self.call_launcher.is_none() {
            self.raise_notice(
                app_base::ui_locale::tr("calls.notice.not_connected"),
                None,
                cx,
            );
            return false;
        }
        true
    }

    pub(super) fn place_call(
        &mut self,
        spec: CallSpec,
        demo: DemoCall,
        camera: CameraStart,
        cx: &mut Context<Self>,
    ) -> Option<CallHandle> {
        if !self.can_place_call(cx) {
            return None;
        }
        if self.mode.demo {
            // Let GPUI tests drive Hold acknowledgements on the test thread.
            #[cfg(test)]
            if let Some(handle) = self.next_demo_call.take() {
                return Some(handle);
            }
            return Some(start_demo_call(demo));
        }
        let launcher = self.call_launcher.clone()?;
        let concurrent = self.in_call();
        Some(launcher.start_when_ready(spec, concurrent, camera))
    }

    pub(super) fn begin_call(
        &mut self,
        handle: CallHandle,
        model: CallModel,
        conversation_id: Option<String>,
        cx: &mut Context<Self>,
    ) {
        self.begin_call_with_camera(handle, model, conversation_id, false, cx);
    }

    pub(super) fn begin_call_with_camera(
        &mut self,
        handle: CallHandle,
        model: CallModel,
        conversation_id: Option<String>,
        preview_bound: bool,
        cx: &mut Context<Self>,
    ) {
        self.call_count += 1;
        self.meeting_switch = None;
        let call_id = self.call_count;
        self.call_end = None;
        self.prejoin = None;
        let CallHandle {
            commands,
            updates,
            video,
        } = handle;
        self.call = Some(ActiveCall::new(
            call_id,
            model,
            commands,
            conversation_id,
            video,
        ));
        self.sync_call_presence();
        if let Some(call) = self.call.as_ref() {
            self.diagnostics.record(format!(
                "calls: start kind={:?} incoming={} peer_chars={}",
                call.model.kind,
                call.model.incoming,
                call.model.peer_name.chars().count()
            ));
        }
        if self.call_share_sound {
            self.send_call_command(CallCommand::SetShareSound(true));
        }
        if self.call_share_motion {
            self.send_call_command(CallCommand::SetShareMotion(true));
        }
        if self.call_presenter_mode != PresenterMode::default() {
            self.send_call_command(CallCommand::SetPresenterMode(self.call_presenter_mode));
        }
        if self.call_mic != MicSettings::default() {
            self.send_call_command(CallCommand::SetMicSettings(self.call_mic));
        }
        self.send_call_command(CallCommand::SetVideoQuality(self.call_video_quality));
        if let Some(call) = self.call.as_mut() {
            call.model.background = self.call_background.clone();
            call.model.video_quality = self.call_video_quality;
            call.model.camera = self.call_camera.clone();
            call.model.view = self.call_view;
            call.model.refresh_layout(Instant::now());
        }
        // A startup SelectCamera would discard the preview binding just like a user pick.
        if !preview_bound && self.call_camera != DeviceChoice::SystemDefault {
            self.send_call_command(CallCommand::SelectCamera(self.call_camera.clone()));
        }
        if self.call_input != DeviceChoice::SystemDefault {
            self.send_call_command(CallCommand::SelectInput(self.call_input.clone()));
        }
        if self.call_output != DeviceChoice::SystemDefault {
            self.send_call_command(CallCommand::SelectOutput(self.call_output.clone()));
        }
        let speaker = SpeakerLevel::at(self.call_volume);
        if let Some(call) = self.call.as_mut() {
            call.speaker = speaker;
        }
        // Every call opens the output at full volume.
        self.call_heard = SpeakerLevel::default().heard();
        self.play_at(speaker);
        self.send_background_command(cx);
        self.send_call_command(CallCommand::SetCameraEffects(self.call_effects));
        self.refresh_call_backgrounds(cx);
        self.new_chat = false;
        let report = self.start_call_report();
        if let Some(call) = self.call.as_mut() {
            call.report.clone_from(&report);
        }
        self.apply_recording_rights();
        self.follow_call(call_id, updates, report, cx);
        self.follow_system_mic(cx);
        cx.emit(AppEvent::Call);
        cx.notify();
    }

    fn start_call_report(&self) -> Option<SharedRecorder> {
        let call = self.call.as_ref().filter(|_| self.call_report_enabled)?;
        let me = self.directory.me.as_ref();
        let own = OwnIdentity {
            mri: me.map_or_else(String::new, |me| {
                let id = me.user_id.as_str();
                if id.starts_with("8:") {
                    id.to_owned()
                } else if id.starts_with("live:") {
                    format!("8:{id}")
                } else if id.starts_with(".cid.") {
                    format!("8:live:{id}")
                } else {
                    format!("{ORGID_PREFIX}{id}")
                }
            }),
            display_name: me.map_or_else(String::new, |me| me.display_name.clone()),
            email: self.own_email.clone(),
        };
        let mut people: Vec<(String, String)> = call
            .model
            .tiles
            .iter()
            .map(|tile| (tile.mri.clone(), tile.name.clone()))
            .collect();
        if people.is_empty() {
            people.push((String::new(), call.model.peer_name.clone()));
        }
        let recorder = CallRecorder::begin(
            call.model.kind,
            call.model.incoming,
            self.mode.demo,
            own,
            people,
        );
        Some(shared(recorder))
    }

    pub(super) fn note_call_feature(&self, feature: &'static str, detail: String) {
        if let Some(report) = self.call.as_ref().and_then(|call| call.report.as_ref()) {
            report.borrow_mut().local_feature(feature, detail);
        }
    }

    /// A call report still waits for the engine's diagnostics. "Hang up and quit"
    /// waits for them, so the report it writes on quit carries them.
    pub fn call_reports_awaiting_diagnostics(&self) -> bool {
        self.call_reports
            .iter()
            .any(PendingReport::awaits_diagnostics)
    }

    /// The app quits: writes every call report still owed now, as the process ends
    /// before the writer tasks and the diagnostics fallback would run.
    pub fn write_call_reports_on_quit(&mut self) {
        for report in std::mem::take(&mut self.call_reports) {
            if let Some(Err(error)) = report.write_on_quit() {
                report_not_saved(&self.diagnostics, &error, " on quit");
            }
        }
    }

    pub fn set_call_report_enabled(&mut self, on: bool, cx: &mut Context<Self>) {
        self.call_report_enabled = on;
        let _ = self
            .store
            .set_meta(SETTING_META_KEY, if on { "1" } else { "0" });
        cx.notify();
    }

    fn follow_call(
        &mut self,
        call_id: u64,
        mut updates: tokio::sync::mpsc::UnboundedReceiver<CallUpdate>,
        report: Option<SharedRecorder>,
        cx: &mut Context<Self>,
    ) {
        let pending =
            report.map(|recorder| PendingReport::new(recorder, self.call_report_dir.clone()));
        let jobs = pending.as_ref().map(|pending| {
            // Settled: final with its diagnostics, or its channel closed after the
            // fallback wrote it. A later quit has nothing left to write for it.
            self.call_reports.retain(|report| !report.settled());
            self.call_reports.push(pending.clone());
            spawn_report_writer(pending, self.diagnostics.clone(), cx)
        });
        let report = pending.as_ref().map(|pending| pending.recorder.clone());
        let finish = pending.map(|pending| pending.finish);
        cx.spawn(async move |this, cx| {
            while let Some(update) = updates.recv().await {
                let step = match (&report, &finish) {
                    (Some(report), Some(finish)) => {
                        report.borrow_mut().observe(&update);
                        finish.borrow_mut().observe(&update)
                    }
                    _ => ReportStep::Wait,
                };
                let alive =
                    this.update(cx, |state, cx| state.apply_call_update(call_id, update, cx));
                if alive.is_err() {
                    return;
                }
                let (Some(report), Some(finish), Some(jobs)) = (&report, &finish, &jobs) else {
                    continue;
                };
                match step {
                    ReportStep::Write | ReportStep::Rewrite => jobs.send(),
                    ReportStep::StartFallback => {
                        let (report, finish, jobs) = (report.clone(), finish.clone(), jobs.clone());
                        cx.spawn(async move |cx| {
                            cx.background_executor().timer(REPORT_FALLBACK).await;
                            if finish.borrow_mut().fallback_elapsed() == ReportStep::Write {
                                report
                                    .borrow_mut()
                                    .observe(&CallUpdate::Notice(missing_diagnostics_notice()));
                                jobs.send();
                            }
                        })
                        .detach();
                    }
                    ReportStep::Wait => {}
                }
            }
            let _ = this.update(cx, |state, cx| state.end_orphaned_call(call_id, cx));
            if let (Some(jobs), Some(finish)) = (&jobs, &finish)
                && finish.borrow_mut().channel_closed() == ReportStep::Write
            {
                jobs.send();
            }
        })
        .detach();
        cx.spawn(async move |this, cx| {
            let mut ticks = 0u32;
            let mut last_tick = Instant::now();
            let mut last_snapshot: Option<CallTickSnapshot> = None;
            loop {
                cx.background_executor().timer(TIMER_REFRESH).await;
                ticks += 1;
                let now = Instant::now();
                let now_ms = calling::now_epoch_ms();
                let running = this.update(cx, |state, cx| {
                    let visible = state.call.as_ref().is_some_and(|call| call.id == call_id);
                    if visible {
                        if ticks.is_multiple_of(SHARE_SOURCES_EVERY_TICKS) {
                            state.list_share_sources_while_empty();
                        }
                        state.check_meeting_timer_chime(now_ms, cx);
                        state.check_alone_in_meeting(now, cx);
                        state.check_meeting_alerts(now, cx);
                        let layout_changed = state.tick_call_layout(cx);
                        if let Some(call) = state.call.as_ref() {
                            let snapshot = call_tick_snapshot(call, now, now_ms);
                            let newly_stale = call.pictures.has_newly_stale(last_tick, now);
                            let needs_redraw = layout_changed
                                || newly_stale
                                || snapshot.has_ephemeral_ui
                                || last_snapshot.is_none_or(|previous| previous != snapshot);
                            last_snapshot = Some(snapshot);
                            if needs_redraw {
                                CallMedia::changed(&state.call_media, cx);
                            }
                        }
                    } else {
                        last_snapshot = None;
                    }
                    visible || state.is_held_call(call_id)
                });
                last_tick = now;
                if !running.unwrap_or(false) {
                    return;
                }
            }
        })
        .detach();
    }

    fn end_orphaned_call(&mut self, call_id: u64, cx: &mut Context<Self>) {
        let still_open = self
            .call
            .iter()
            .chain(&self.held_call)
            .any(|call| call.id == call_id && call.model.is_active());
        if still_open {
            let reason = EndReason::Failed("The call stopped unexpectedly".to_owned());
            self.apply_call_update(call_id, CallUpdate::State(CallState::Ended { reason }), cx);
        }
    }

    fn with_known_names(&self, update: CallUpdate) -> CallUpdate {
        let mut entries = match update {
            CallUpdate::Roster(entries) => entries,
            other => return other,
        };
        let user_id =
            |entry: &calling::RosterEntry| entry.mri.strip_prefix(ORGID_PREFIX).map(str::to_owned);
        let missing: Vec<String> = entries
            .iter()
            .filter(|entry| entry.display_name.is_empty())
            .filter_map(user_id)
            .collect();
        if !missing.is_empty() {
            let names = crate::people::resolve_names(self, &missing);
            for entry in entries
                .iter_mut()
                .filter(|entry| entry.display_name.is_empty())
            {
                if let Some(name) = user_id(entry).and_then(|id| names.get(&id)) {
                    entry.display_name = name.clone();
                    entry.renamed.take_if(|renamed| renamed == name);
                }
            }
        }
        CallUpdate::Roster(entries)
    }

    /// The signal the mic level row observes, made on first use.
    pub fn call_mic_level_signal(&mut self, cx: &mut Context<Self>) -> Entity<CallMedia> {
        self.call_mic_level
            .get_or_insert_with(|| cx.new(|_| CallMedia))
            .clone()
    }

    /// Shows the waiting pictures at most every [`PICTURES_EVERY`]: the streams of a meeting do
    /// not arrive together, and each arrival would redraw the whole call window.
    fn show_waiting_pictures(&mut self, call_id: u64, cx: &mut Context<Self>) {
        let media = self.call_media.clone();
        let Some(call) = self.call.as_mut().filter(|call| call.id == call_id) else {
            return;
        };
        if call.pictures_waiting {
            return;
        }
        let now = Instant::now();
        let wait = call.pictures_taken.map_or(Duration::ZERO, |taken| {
            PICTURES_EVERY.saturating_sub(now.saturating_duration_since(taken))
        });
        if wait.is_zero() {
            call.pictures_taken = Some(now);
            if call.pictures.apply(&call.video, cx) {
                CallMedia::changed(&media, cx);
            }
            return;
        }
        call.pictures_waiting = true;
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(wait).await;
            let _ = this.update(cx, |state, cx| {
                // The call may have gone on hold meanwhile and must not come back waiting.
                for call in [&mut state.call, &mut state.held_call]
                    .into_iter()
                    .flatten()
                {
                    if call.id == call_id {
                        call.pictures_waiting = false;
                        call.pictures_taken = None;
                    }
                }
                state.show_waiting_pictures(call_id, cx);
            });
        })
        .detach();
    }

    pub(super) fn apply_call_update(
        &mut self,
        call_id: u64,
        update: CallUpdate,
        cx: &mut Context<Self>,
    ) {
        let update = self.with_known_names(update);
        match &update {
            CallUpdate::OwnBoard(Some(share)) => self.app_got_on_stage(call_id, share),
            CallUpdate::AppNotShared(app) => return self.app_not_shared(call_id, app),
            _ => {}
        }
        if let CallUpdate::Cameras(cameras) = &update {
            self.adopt_camera_list(cameras);
        }
        if let CallUpdate::Muted(muted) = &update {
            self.system_mic.saw_mute(call_id, *muted);
            if self.call.as_ref().is_some_and(|call| call.id == call_id) {
                self.system_mic.show_mute(*muted);
            }
        }
        if self.is_held_call(call_id) {
            self.apply_held_call_update(update, cx);
            return;
        }
        if let (CallUpdate::LocalShare(shared), Some(sound)) = (&update, self.call_share_sound_once)
        {
            self.call_share_sound = if shared.is_some() {
                sound
            } else {
                load_share_sound(&self.store)
            };
        }
        let media = self.call_media.clone();
        let mic_level = self.call_mic_level.clone();
        let Some(call) = self.call.as_mut().filter(|call| call.id == call_id) else {
            return;
        };
        match update {
            CallUpdate::Camera(_) => self.camera_starting.set(None),
            CallUpdate::VideoReady => {
                self.show_waiting_pictures(call_id, cx);
                return;
            }
            CallUpdate::VideoStopped(key) => {
                call.pictures.forget(&key, cx);
                CallMedia::changed(&media, cx);
                return;
            }
            CallUpdate::LanguageDetected {
                ref detection,
                transcript_is_mine,
            } => {
                self.note_heard_language(detection, transcript_is_mine, cx);
                return;
            }
            CallUpdate::Stats { .. } => return,
            CallUpdate::Levels { local, remote } => {
                let rings = |model: &CallModel| (model.local_speaking, model.remote_speaking);
                let (rings_before, level_before) = (rings(&call.model), call.model.mic_level);
                call.model.apply(CallUpdate::Levels { local, remote });
                if rings_before != rings(&call.model) {
                    CallMedia::changed(&media, cx);
                }
                // The mic level row redraws only when a segment lights or goes dark.
                if level_before != call.model.mic_level {
                    CallMedia::changed(&mic_level, cx);
                }
                return;
            }
            CallUpdate::Notice(text) => {
                // An immediate camera-open failure can report only a notice.
                if text.starts_with(calling::notices::CAMERA_START_NOTICE)
                    || (text == calling::notices::ON_HOLD_NOTICE
                        && call.model.hold == calling::HoldState::Local)
                    || (text == calling::notices::CONSENT_FIRST_NOTICE
                        && call.model.consent_required)
                {
                    self.camera_starting.set(None);
                    cx.notify();
                }
                let about_mute = matches!(
                    text.as_str(),
                    calling::notices::MUTED_BY_SOMEONE_NOTICE
                        | calling::notices::SPEAKING_WHILE_MUTED_NOTICE
                );
                let can_unmute = call.model.muted && call.model.can_unmute();
                if text == calling::notices::SPEAKING_WHILE_MUTED_NOTICE && !can_unmute {
                    return;
                }
                let unmute = (about_mute && can_unmute).then(|| {
                    NoticeAction::new(
                        &app_base::ui_locale::tr("calls.notice.unmute"),
                        move |state, cx| {
                            if (state.call.as_ref())
                                .is_some_and(|call| call.id == call_id && call.model.muted)
                            {
                                state.toggle_call_mute(cx);
                            }
                        },
                    )
                });
                self.raise_notice(localize_notice(&text), unmute, cx);
                return;
            }
            CallUpdate::CaptureStarted(start) => {
                if call.model.consent_required {
                    return;
                }
                let own = start.by.is_some() && start.by == call.model.own_mri;
                let name = start.by.as_ref().and_then(|mri| {
                    let tile = call.model.tiles.iter().find(|tile| tile.mri == *mri)?;
                    (!tile.name.is_empty()).then(|| tile.name.clone())
                });
                self.tell_capture_started(&start, own, name, cx);
                return;
            }
            CallUpdate::TogetherScene(news) => {
                self.tell_together_scene(news, cx);
                return;
            }
            CallUpdate::TogetherSeats(seats) => {
                self.seat_together(seats, cx);
                return;
            }
            CallUpdate::InviteFailed(mris)
                if mris
                    .iter()
                    .any(|mri| mri == calling::together::TOGETHER_BOT_MRI) =>
            {
                self.together_mode_failed(cx);
                return;
            }
            CallUpdate::WhiteboardUrl(url) => {
                app_base::open_link::open_url(cx, &calling::whiteboard::browser_page(&url));
                return;
            }
            CallUpdate::BreakoutMove(moved) => {
                self.begin_breakout_move(moved, cx);
                return;
            }
            CallUpdate::MeetingOptions(result) => {
                let result = result.map(|options| self.with_option_names(options));
                if let Some(call) = self.call.as_mut() {
                    if let Ok(options) = &result {
                        call.model.facilitator = options.facilitator;
                    }
                    if let Some(dialog) = call.options_dialog.as_mut() {
                        dialog.loaded(result);
                    }
                }
                cx.notify();
                return;
            }
            CallUpdate::ReplacementLink(replacement) => {
                call.replacement = Some(replacement);
                cx.notify();
                return;
            }
            CallUpdate::MergeResult { succeeded } => {
                self.settle_merge(succeeded, cx);
                return;
            }
            CallUpdate::MeetingOptionsSaved(result) => {
                if let Ok(options) = &result {
                    call.model.facilitator = options.facilitator;
                }
                if call
                    .options_dialog
                    .as_mut()
                    .is_some_and(|dialog| dialog.saved(result))
                {
                    call.options_dialog = None;
                }
                cx.notify();
                return;
            }
            CallUpdate::Facilitator(on) => {
                call.model.facilitator = Some(on);
                cx.notify();
                return;
            }
            _ => {}
        }
        if let (CallUpdate::Caption(entry), Some(thread)) = (&update, call.chat_thread()) {
            let speaker = if entry.display_name.is_empty() {
                "Someone"
            } else {
                &entry.display_name
            };
            cx.emit(AppEvent::Caption(CaptionLine {
                thread: thread.to_owned(),
                call_id: call.id,
                caption_id: entry.id.clone(),
                speaker: speaker.to_owned(),
                text: entry.text.clone(),
            }));
        }
        let sharer_before = call.model.screen_sharer.clone();
        let local_share_before = call.model.local_share_source.is_some();
        let lobby_before = call.model.lobby_mris();
        let switch_ack = matches!(update, CallUpdate::HeldForSwitch);
        let resumed = matches!(update, CallUpdate::Hold(calling::HoldState::Active));
        let thumbnails = matches!(
            update,
            CallUpdate::ShareSources(_) | CallUpdate::ShareThumbnail { .. }
        )
        .then(|| call.model.share_thumbnails.clone());
        let app_icons = matches!(update, CallUpdate::ShareApps(_))
            .then(|| std::mem::take(&mut call.model.share_apps));
        let turned_off = [calling::Modality::Mic, calling::Modality::Camera]
            .map(|modality| (modality, call.model.turned_off_for_me(modality)));
        let labelled = matches!(
            &update,
            CallUpdate::Capability(capability) if capability.sensitivity_label.is_some()
        );
        let label_before = call.model.capability.sensitivity_label;
        let together_before =
            matches!(update, CallUpdate::Roster(_)).then(|| call.model.together.clone());
        call.model.apply(update);
        let relabelled = (call.model.capability.sensitivity_label)
            .filter(|label| label_before.is_some_and(|before| before != *label));
        let turned: Vec<(calling::Modality, bool)> = turned_off
            .into_iter()
            .map(|(modality, before)| (modality, before, call.model.turned_off_for_me(modality)))
            .filter(|(_, before, now)| before != now)
            .map(|(modality, _, now)| (modality, now))
            .collect();
        for (modality, off) in turned {
            self.attendee_modality_turned(modality, off, cx);
        }
        self.look_for_meeting_apps(cx);
        self.ensure_call_facilitator_loaded(cx);
        if labelled {
            self.load_sensitivity_labels(cx);
        }
        if let Some(before) = together_before {
            self.tell_together_changes(&before, cx);
        }
        if let Some(label) = relabelled.and_then(|id| self.sensitivity_labels.get(id)) {
            let text = tr_with("calls.view.label_changed", &[("label", &label.name)]);
            self.raise_notice(text, None, cx);
        }
        let Some(call) = self.call.as_mut().filter(|call| call.id == call_id) else {
            return;
        };
        for image in app_icons
            .into_iter()
            .flatten()
            .filter_map(|(_, app)| app.icon)
        {
            cx.drop_image(image, None);
        }
        for (_, image) in thumbnails.into_iter().flatten() {
            let kept = &call.model.share_thumbnails;
            if !kept.iter().any(|(_, shown)| Arc::ptr_eq(shown, &image)) {
                cx.drop_image(image, None);
            }
        }
        if call.model.someone_entered_the_lobby(&lobby_before)
            && !call.model.lobby_mute.is_muted()
            && call
                .lobby_tone_at
                .is_none_or(|played_at| played_at.elapsed() >= LOBBY_TONE_THROTTLE)
        {
            call.lobby_tone_at = Some(Instant::now());
            cx.emit(AppEvent::CallTone(
                chatsvc::sounds::CallTone::MeetingReminder,
            ));
        }
        // The banner goes when nobody waits or the user may no longer admit; its guest list
        // closes with it, so it does not open by itself when the next guest knocks.
        if !call.model.can_admit() || call.model.lobby_guests().is_empty() {
            call.lobby_list_open = false;
        }
        if !local_share_before
            && call.model.local_share_source.is_some()
            && CallChatTarget::resolve(call, &self.sidebar).is_some()
        {
            call.chat_open = true;
            call.transcript_open = false;
            call.people_open = false;
            call.meeting_info_open = false;
            self.transcript_panel = None;
            self.breakout_panel = None;
            self.meeting_apps.open = None;
        }
        if call.model.screen_sharer != sharer_before {
            call.pictures.forget(&VideoKey::Screen, cx);
        }
        if let Some(language) = call.model.take_ready_caption_language() {
            let _ = call
                .commands
                .send(CallCommand::SetCaptionLanguage(language));
        }
        let pending_room = (matches!(call.model.state, calling::CallState::Connected { .. })
            && !call.model.lobby
            && !call.pending_leave
            && call.model.hold != calling::HoldState::Local
            && call.pending_move.is_none())
        .then(|| call.pending_room.take())
        .flatten();
        let finish_switch = switch_ack && call.model.hold == calling::HoldState::Local;
        drop_stopped_media(call, cx);
        let Some(reason) = call.model.ended_reason().cloned() else {
            if let Some(room) = pending_room {
                self.invite_room_to_call(call_id, room, cx);
            }
            self.sync_conversation_start();
            if finish_switch {
                self.finish_meeting_switch(cx);
            } else if resumed {
                self.restore_system_mic_on_resume();
            }
            self.sync_call_presence();
            cx.emit(AppEvent::Call);
            cx.notify();
            return;
        };
        let elapsed = call.model.elapsed(Instant::now());
        self.diagnostics.record(format!(
            "calls: end kind={:?} reason={reason:?} elapsed_ms={}",
            call.model.kind,
            elapsed.map(|value| value.as_millis()).unwrap_or(0)
        ));
        let consult = call.consult.take();
        let notice = match &consult {
            Some(consult) if consult.transfer == ConsultTransfer::Done => tr_with(
                "calls.notice.call_transferred_to",
                &[("name", &consult.target.1)],
            ),
            Some(_) if self.held_call.is_some() => {
                app_base::ui_locale::tr("calls.notice.consult_ended")
            }
            _ => ended_notice(&reason, elapsed, &call.model.peer_name),
        };
        self.meeting_switch = None;
        let next_move = call
            .pending_move
            .take()
            .or_else(|| room_closed_move(call, &reason));
        let back_to_held = next_move.is_none()
            && self.held_call.is_some()
            && consult
                .as_ref()
                .is_none_or(|consult| consult.transfer != ConsultTransfer::Done);
        if let Some(tone) = end_tone(call.model.kind, next_move.is_some()) {
            cx.emit(AppEvent::CallTone(tone));
        }
        let end_screen = (call.viewing && !back_to_held && next_move.is_none())
            .then(|| CallEndScreen::for_call(call, &reason))
            .flatten();
        call.pictures.clear(cx);
        let icons = call.model.share_apps.drain(..);
        let icons = icons.filter_map(|(_, app)| app.icon);
        let thumbnails = call
            .model
            .share_thumbnails
            .drain(..)
            .map(|(_, image)| image);
        for image in icons.chain(thumbnails) {
            cx.drop_image(image, None);
        }
        if let Some(thread) = call.chat_thread() {
            cx.emit(AppEvent::CaptionsEnded {
                thread: thread.to_owned(),
                call_id: call.id,
            });
        }
        // A drag that was still going when the call ended never saw its
        // mouse-up.
        self.save_call_side_panel_width();
        let kept =
            (self.call.as_ref()).map(|call| (call.model.lobby_mute, call.notifications_muted));
        self.call = None;
        self.transcript_panel = None;
        self.breakout_panel = None;
        self.meeting_apps.open = None;
        if back_to_held && let Some(held) = self.held_call.take() {
            self.restore_held_call(held, cx);
        }
        self.stop_system_mic();
        self.sync_call_presence();
        match (next_move, end_screen) {
            (Some(next_move), _) => {
                self.join_moved_call(next_move, cx);
                if let (Some(call), Some(kept)) = (self.call.as_mut(), kept) {
                    (call.model.lobby_mute, call.notifications_muted) = kept;
                }
            }
            (None, Some(end_screen)) => self.call_end = Some(end_screen),
            (None, None) => match reason {
                EndReason::Failed(message) if message == sign_in_needed() => {
                    self.raise_sign_in_notice(cx)
                }
                _ => self.raise_notice(notice, None, cx),
            },
        }
        self.refresh_call_history_after_call(cx);
        cx.emit(AppEvent::Call);
        cx.notify();
    }

    /// Calls need a new sign-in. Offers the sign-in window where the app has one and it helps.
    pub(super) fn raise_sign_in_notice(&mut self, cx: &mut Context<Self>) {
        let helps = self
            .call_launcher
            .as_ref()
            .is_some_and(|launcher| launcher.teams_asks_for_sign_in());
        let action = self.browser.clone().filter(|_| helps).map(|browser| {
            NoticeAction::new(&app_base::ui_locale::tr("auth.sign_in"), move |_, _| {
                browser.open_login_window(true)
            })
        });
        self.raise_notice(sign_in_needed(), action, cx);
    }

    pub fn current_call_presence(&self) -> chatsvc::EndpointPresence {
        call_endpoint_presence(self.call.as_ref(), self.held_call.as_ref())
    }

    pub fn set_call_presence(&mut self, handle: CallPresenceHandle) {
        let previous = self.call_presence.replace(handle);
        self.sync_call_presence();
        drop(previous);
    }

    pub fn clear_call_presence(&mut self) {
        self.call_presence = None;
    }

    pub fn sync_call_presence(&self) {
        if let Some(handle) = &self.call_presence {
            handle.set(self.current_call_presence());
        }
    }

    pub(super) fn send_call_command(&self, command: CallCommand) {
        if self.meeting_switch.is_some() && command == CallCommand::Hold(false) {
            return;
        }
        if let Some(call) = &self.call {
            if let Some(report) = &call.report {
                report.borrow_mut().command(&command);
            }
            // The media loop opens the device before it reports Camera(true).
            // Stop any preview first, including for remote camera commands.
            let starting = matches!(command, CallCommand::SetCamera(true)) && !call.model.camera_on;
            let picking = matches!(command, CallCommand::SelectCamera(_));
            if picking {
                call.video.queue_camera_pick();
            }
            if starting || (picking && call.model.camera_on) {
                self.preview_capture.borrow().release();
            }
            if starting {
                self.camera_starting.set(Some(call.id));
            }
            if call.commands.send(command).is_err() {
                if starting {
                    self.camera_starting.set(None);
                }
                if picking {
                    call.video.finish_camera_pick();
                }
            }
        }
    }

    fn attendee_modality_turned(
        &mut self,
        modality: calling::Modality,
        off: bool,
        cx: &mut Context<Self>,
    ) {
        use calling::Modality::{Camera, Mic};
        let Some(call) = self.call.as_ref() else {
            return;
        };
        let stop = match modality {
            Mic if off && !call.model.muted => Some(CallCommand::Mute(MuteCommand::Mute)),
            Camera if off && call.model.camera_on => Some(CallCommand::SetCamera(false)),
            _ => None,
        };
        let (title, detail) = match (modality, off) {
            (Mic, true) => ("calls.notice.mic_turned_off", "calls.notice.cannot_unmute"),
            (Mic, false) => ("calls.notice.mic_turned_on", "calls.notice.unmute_to_speak"),
            (Camera, true) => (
                "calls.notice.camera_turned_off",
                "calls.notice.cannot_share_video",
            ),
            (Camera, false) => ("calls.notice.camera_turned_on", ""),
        };
        let text = if detail.is_empty() {
            app_base::ui_locale::tr(title)
        } else {
            format!(
                "{} {}",
                app_base::ui_locale::tr(title),
                app_base::ui_locale::tr(detail)
            )
        };
        if let Some(command) = stop {
            self.send_call_command(command);
        }
        self.raise_notice(text, None, cx);
    }

    pub fn toggle_call_mute(&mut self, _cx: &mut Context<Self>) {
        let Some(call) = self.call.as_ref().filter(|call| call.model.can_unmute()) else {
            return;
        };
        // What the button shows decides: a recording notice may mute the call just before the
        // press arrives.
        let command = if call.model.muted {
            MuteCommand::Unmute
        } else {
            MuteCommand::Mute
        };
        self.send_call_command(CallCommand::Mute(command));
    }

    pub fn toggle_call_camera(&mut self, cx: &mut Context<Self>) {
        let Some(call) = self
            .call
            .as_ref()
            .filter(|call| call.model.can_use_camera())
        else {
            return;
        };
        let on = !call.model.camera_on;
        self.send_call_command(CallCommand::SetCamera(on));
        cx.notify();
    }

    pub fn set_call_mic(&mut self, settings: MicSettings, cx: &mut Context<Self>) {
        self.call_mic = settings;
        save_mic(&self.store, settings);
        if let Some(launcher) = &self.call_launcher {
            launcher.set_default_mic(settings);
        }
        self.send_call_command(CallCommand::SetMicSettings(settings));
        cx.notify();
    }

    pub fn pick_camera_quality(
        &mut self,
        preview_id: Option<u64>,
        quality: calling::VideoQuality,
        cx: &mut Context<Self>,
    ) {
        let Some(id) = preview_id else {
            self.set_call_video_quality(quality, cx);
            return;
        };
        if let Some(pending) = self.prejoin.as_mut().filter(|pending| pending.id == id) {
            pending.quality = quality;
            cx.notify();
        }
    }

    pub fn set_call_video_quality(
        &mut self,
        quality: calling::VideoQuality,
        cx: &mut Context<Self>,
    ) {
        self.call_video_quality = quality;
        if let Some(call) = self.call.as_mut() {
            call.model.video_quality = quality;
        }
        save_video_quality(&self.store, quality);
        self.send_call_command(CallCommand::SetVideoQuality(quality));
        cx.notify();
    }

    pub fn press_push_to_talk(&mut self, _cx: &mut Context<Self>) {
        let Some(call) = self.call.as_mut() else {
            return;
        };
        let command = call
            .push_to_talk
            .press(call.model.muted, call.model.can_unmute());
        if let Some(command) = command {
            self.send_call_command(CallCommand::Mute(command));
        }
    }

    pub fn release_push_to_talk(&mut self, _cx: &mut Context<Self>) {
        let command = self
            .call
            .as_mut()
            .and_then(|call| call.push_to_talk.release());
        if let Some(command) = command {
            self.send_call_command(CallCommand::Mute(command));
        }
    }

    /// Preview device pickers set defaults for the next join. Only the live
    /// call's picker should also switch the device currently being broadcast.
    pub fn save_call_camera(&mut self, choice: DeviceChoice) {
        let _ = self.store.set_meta(CAMERA_META_KEY, device_meta(&choice));
        self.call_camera = choice.clone();
        if let Some(launcher) = &self.call_launcher {
            launcher.set_default_camera(choice);
        }
    }

    pub fn select_call_camera(&mut self, choice: DeviceChoice, cx: &mut Context<Self>) {
        self.save_call_camera(choice.clone());
        if let Some(call) = self.call.as_mut() {
            call.model.camera = choice.clone();
        }
        self.send_call_command(CallCommand::SelectCamera(choice));
        cx.notify();
    }

    /// A camera saved as a list index ("1") is saved again as the stable key
    /// of the camera at that index, so the pickers find it. Runs once: the
    /// stable key is then in the list.
    pub fn adopt_camera_list(&mut self, cameras: &[calling::CameraDevice]) -> Option<DeviceChoice> {
        let migrated = calling::camera::migrated_camera_choice(&self.call_camera, cameras)?;
        self.save_call_camera(migrated.clone());
        if let Some(call) = self.call.as_mut() {
            call.model.camera = migrated.clone();
        }
        Some(migrated)
    }

    /// Shares with a sound choice that ends with the share and is not saved. The app shows it
    /// once the share runs: the system's dialog can still be cancelled.
    pub fn start_share_once(&mut self, target: ShareTarget, sound: bool, cx: &mut Context<Self>) {
        self.call_share_sound_once = None;
        self.send_call_command(CallCommand::SetShareSound(sound));
        match target {
            ShareTarget::Listed(source) => self.start_call_share(source, cx),
            ShareTarget::Portal(kind) => self.start_portal_share(kind, cx),
        }
        self.call_share_sound_once = Some(sound);
        cx.notify();
    }

    fn send_share_sound_after_once(&mut self) {
        if self.call_share_sound_once.take().is_some() {
            self.send_call_command(CallCommand::SetShareSound(self.call_share_sound));
        }
    }

    pub fn start_call_share(&mut self, source: ShareSource, _cx: &mut Context<Self>) {
        self.send_share_sound_after_once();
        let camera_on = (self.call.as_ref()).is_some_and(|call| call.model.camera_on);
        if source.kind == ShareKind::Camera && camera_on {
            self.send_call_command(CallCommand::SetCamera(false));
        }
        self.send_call_command(CallCommand::StartShare(source));
    }

    pub fn start_portal_share(&mut self, kind: ShareKind, _cx: &mut Context<Self>) {
        self.diagnostics
            .record(format!("calls: start_portal_share {kind:?}"));
        self.send_share_sound_after_once();
        self.send_call_command(CallCommand::StartPortalShare(kind));
    }

    pub fn stop_call_share(&mut self, _cx: &mut Context<Self>) {
        self.diagnostics.record("calls: stop_call_share");
        let board = (self.call.as_ref()).is_some_and(|call| call.model.own_board.is_some());
        self.send_call_command(if board {
            CallCommand::StopBoard
        } else {
            CallCommand::StopShare
        });
    }

    pub fn pause_call_share(&mut self, paused: bool, _cx: &mut Context<Self>) {
        self.diagnostics
            .record(format!("calls: pause_call_share {paused}"));
        self.send_call_command(CallCommand::PauseShare(paused));
    }

    /// Captures a thumbnail of every screen and window for the Share menu. Only when the menu
    /// opens, or while nothing is listed: on Windows each capture draws the yellow capture border
    /// around its window, and Windows 10 cannot turn that border off.
    pub fn refresh_share_sources(&self) {
        if self.share_idle() {
            self.send_call_command(CallCommand::RefreshShareSources);
        }
    }

    /// Lists the share sources, without thumbnails, while none is known, so the Share button
    /// does not stay disabled when the first listing of the call came back empty.
    pub(crate) fn list_share_sources_while_empty(&self) {
        let empty = self.call.as_ref().is_some_and(|call| {
            !call.model.uses_portal_picker() && call.model.share_sources.is_empty()
        });
        if empty && self.share_idle() {
            self.send_call_command(CallCommand::ListShareSources);
        }
    }

    /// Lists them anew for the `teams` command, without thumbnails.
    pub fn list_share_sources(&self) {
        self.send_call_command(CallCommand::ListShareSources);
    }

    fn share_idle(&self) -> bool {
        self.call
            .as_ref()
            .is_some_and(|call| call.model.local_share_source.is_none())
    }

    pub fn leave_call(&mut self, _cx: &mut Context<Self>) {
        self.diagnostics.record("calls: leave_call");
        self.meeting_switch = None;
        if let Some(call) = self.call.as_mut() {
            call.pending_leave = true;
            call.pending_room = None;
            // Otherwise the end of this call joins the room or the main meeting.
            call.pending_move = None;
        }
        self.send_call_command(CallCommand::Hangup);
    }

    /// A call is running or on hold, including one still connecting or ringing out.
    pub fn in_call(&self) -> bool {
        self.call.is_some() || self.held_call.is_some()
    }

    /// Hangs up the call and a held one, so the server drops us before the app quits.
    pub fn hang_up_all(&mut self, cx: &mut Context<Self>) {
        self.leave_call(cx);
        if let Some(held) = &self.held_call {
            super::consult::send_to(held, CallCommand::Hangup);
        }
    }

    pub fn end_meeting_for_all(&mut self, _cx: &mut Context<Self>) {
        let allowed = self
            .call
            .as_ref()
            .is_some_and(|call| call.model.can_end_meeting);
        if allowed {
            self.meeting_switch = None;
            if let Some(call) = self.call.as_mut() {
                call.pending_leave = true;
                call.pending_room = None;
                call.pending_move = None;
            }
            self.send_call_command(CallCommand::EndMeeting);
        }
    }

    pub fn save_call_input(&mut self, choice: DeviceChoice) {
        let _ = self.store.set_meta(INPUT_META_KEY, device_meta(&choice));
        self.call_input = choice;
    }

    pub fn select_call_input(&mut self, choice: DeviceChoice, _cx: &mut Context<Self>) {
        self.save_call_input(choice.clone());
        self.system_mic.follow_microphone(&choice);
        self.send_call_command(CallCommand::SelectInput(choice));
    }

    pub fn save_call_output(&mut self, choice: DeviceChoice) {
        let _ = self.store.set_meta(OUTPUT_META_KEY, device_meta(&choice));
        apply_sound_output(&choice);
        self.call_output = choice;
    }

    pub fn select_call_output(&mut self, choice: DeviceChoice, _cx: &mut Context<Self>) {
        self.save_call_output(choice.clone());
        self.send_call_command(CallCommand::SelectOutput(choice));
    }

    pub fn call_speaker(&self) -> SpeakerLevel {
        self.call
            .as_ref()
            .map_or_else(SpeakerLevel::default, |call| call.speaker)
    }

    /// How loud the others are in this call.
    pub fn set_call_speaker(&mut self, level: SpeakerLevel, cx: &mut Context<Self>) {
        // The call being left could still set the output after the other one took it over.
        if self.call_switch_in_flight() {
            cx.notify();
            return;
        }
        let Some(call) = self.call.as_mut().filter(|call| call.speaker != level) else {
            return;
        };
        call.speaker = level;
        // A call that starts silent would look broken.
        if level.volume > 0 {
            self.call_volume = level.volume;
        }
        self.play_at(level);
        cx.notify();
    }

    pub fn toggle_call_speaker(&mut self, cx: &mut Context<Self>) {
        self.set_call_speaker(self.call_speaker().toggled(), cx);
    }

    pub(super) fn play_at(&mut self, level: SpeakerLevel) {
        let heard = level.heard();
        if std::mem::replace(&mut self.call_heard, heard) != heard {
            self.send_call_command(CallCommand::SetSpeakerVolume(heard));
        }
    }

    pub fn show_call(&mut self, viewing: bool, cx: &mut Context<Self>) {
        let Some(call) = self.call.as_mut().filter(|call| call.viewing != viewing) else {
            return;
        };
        call.viewing = viewing;
        if viewing {
            self.new_chat = false;
        }
        self.sync_video_wants();
        cx.emit(AppEvent::Call);
        cx.notify();
    }

    /// Shows the running call and brings its window to the front, also when it is open already.
    pub fn return_to_call(&mut self, cx: &mut Context<Self>) {
        self.show_call(true, cx);
        self.raise_call_window = self.call.is_some();
    }

    /// The running call can't make room for another one: says so and brings it to the front.
    pub(super) fn refuse_second_call(&mut self, cx: &mut Context<Self>) {
        self.raise_notice(
            app_base::ui_locale::tr("calls.notice.already_in_call"),
            None,
            cx,
        );
        self.return_to_call(cx);
    }

    pub(super) fn keep_call_instead_of(&mut self, target: &MeetingTarget, cx: &mut Context<Self>) {
        if self.is_in_meeting(target) {
            self.return_to_call(cx);
        } else {
            self.refuse_second_call(cx);
        }
    }

    pub fn toggle_call_chat(&mut self, cx: &mut Context<Self>) {
        let Some(call) = self
            .call
            .as_mut()
            .filter(|call| CallChatTarget::resolve(call, &self.sidebar).is_some())
        else {
            return;
        };
        call.chat_open = !call.chat_open;
        let chat_state = if call.chat_open { "open" } else { "close" };
        if call.chat_open {
            call.transcript_open = false;
            self.transcript_panel = None;
            self.breakout_panel = None;
            self.meeting_apps.open = None;
            call.people_open = false;
            call.meeting_info_open = false;
        }
        self.note_call_feature("chat", chat_state.to_owned());
        cx.emit(AppEvent::Call);
        cx.notify();
    }

    pub(super) fn build_meeting_info(
        &self,
        explicit_join_url: Option<&str>,
        target: Option<&MeetingTarget>,
        conversation_id: Option<&str>,
    ) -> super::MeetingInfo {
        let now = chrono::Utc::now();
        let thread_id = target
            .map(|target| target.thread_id.as_str())
            .or(conversation_id);
        // When joining a scheduled channel meeting through its chat (where `explicit_join_url` is
        // `None`), synthesize its lookup URL from `target` once it carries a real post `message_id`
        // so calendar matching finds the exact occurrence without relaxing channel thread isolation.
        let derived_lookup_url = explicit_join_url
            .is_none()
            .then_some(target)
            .flatten()
            .filter(|target| {
                !target.thread_id.ends_with("@thread.tacv2")
                    || target
                        .message_id
                        .as_deref()
                        .map(str::trim)
                        .is_some_and(|id| !id.is_empty() && id != "0")
            })
            .and_then(super::meeting_info::meetup_join_url);
        let lookup_url = explicit_join_url.or(derived_lookup_url.as_deref());
        let event = super::meeting_info::find_matching_event(
            self.calendar_events
                .iter()
                .chain(self.grid_events.events.iter()),
            thread_id,
            lookup_url,
            now,
        );
        let live = thread_id
            .and_then(|id| self.running_meeting(id))
            .filter(|live| target.is_none_or(|target| live_matches_target(live, target)));
        let mut info = super::MeetingInfo::from_sources(explicit_join_url, event, live, target);
        if self.mode.demo && info.dial_in.is_none() {
            info.fill_missing(super::MeetingInfo::demo(now));
        }
        info
    }

    fn tell_capture_started(
        &mut self,
        start: &calling::recording::CaptureStart,
        own: bool,
        name: Option<String>,
        cx: &mut Context<Self>,
    ) {
        let what = match (start.recording, start.transcription) {
            (true, true) => "both",
            (true, false) => "recording",
            (false, _) => "transcript",
        };
        if own {
            let text = format!(
                "{} {}",
                tr("calls.capture.started_by_you"),
                tr(&format!("calls.capture.tell_{what}"))
            );
            self.raise_notice(text, None, cx);
            return;
        }
        let consent = tr(&format!("calls.capture.consent_{what}"));
        let text = match name {
            Some(name) => format!(
                "{} {consent}",
                tr_with("calls.capture.started_by", &[("name", &name)])
            ),
            None => consent,
        };
        let privacy = NoticeAction::new(&tr("calls.capture.privacy"), |_, cx| {
            app_base::open_link::open_url(cx, PRIVACY_URL)
        });
        // The new one tells the present state, so the one before must not come back after it.
        if let Some(outdated) = self.capture_notice.take() {
            self.withdraw_notice(outdated, cx);
        }
        self.raise_lasting_notice(CAPTURE_NOTICE, text, privacy, cx);
        self.capture_notice = self.notice.as_ref().map(|notice| notice.id);
    }

    fn sync_conversation_start(&mut self) {
        let Some(call) = self.call.as_mut().filter(|call| {
            matches!(call.model.kind, CallKind::Meeting | CallKind::Group)
                && call.model.breakout.is_none()
        }) else {
            return;
        };
        let target = call.meeting_target.as_ref();
        let started_at = target
            .map(|target| target.thread_id.as_str())
            .or(call.conversation_id.as_deref())
            .and_then(|thread| self.live_meetings.get(thread))
            .filter(|live| live.is_running(now_unix()))
            .filter(|live| target.is_none_or(|target| live_matches_target(live, target)))
            .and_then(|live| live.started_at);
        if let Some(started_at) = started_at {
            let age = Duration::from_secs((now_unix() - started_at).max(0).unsigned_abs());
            let started = Instant::now().checked_sub(age);
            let moved = match (call.model.conversation_started, started) {
                (Some(old), Some(new)) => {
                    old.max(new).duration_since(old.min(new)) >= Duration::from_secs(2)
                }
                _ => true,
            };
            if moved {
                call.model.conversation_started = started;
            }
        }
    }

    /// Re-merges calendar and live meeting details into the active meeting's saved `meeting_info`
    /// so an open Meeting info panel updates as soon as background calendar or live refreshes land.
    pub(super) fn refresh_call_meeting_info(&mut self, cx: &mut Context<Self>) {
        let Some((explicit_join_url, target, conversation_id)) = self
            .call
            .as_ref()
            .filter(|call| call.model.kind == CallKind::Meeting)
            .map(|call| {
                let effective_target = call
                    .model
                    .breakout
                    .as_ref()
                    .and_then(|room| room.main.clone())
                    .or_else(|| call.meeting_target.clone());
                let effective_conversation = effective_target
                    .as_ref()
                    .map(|target| target.thread_id.clone())
                    .or_else(|| call.conversation_id.clone());
                (
                    call.explicit_join_url.clone(),
                    effective_target,
                    effective_conversation,
                )
            })
        else {
            return;
        };
        let fresh = self.build_meeting_info(
            explicit_join_url.as_deref(),
            target.as_ref(),
            conversation_id.as_deref(),
        );
        let Some(call) = self.call.as_mut() else {
            return;
        };
        let mut updated = call.meeting_info.clone();
        updated.merge(fresh);
        if updated != call.meeting_info {
            call.meeting_info = updated;
            cx.emit(AppEvent::Call);
            cx.notify();
        }
    }

    pub fn toggle_call_meeting_info(&mut self, cx: &mut Context<Self>) {
        let Some((kind, was_open, explicit_join_url, target, conversation_id)) =
            self.call.as_ref().map(|call| {
                let effective_target = call
                    .model
                    .breakout
                    .as_ref()
                    .and_then(|room| room.main.clone())
                    .or_else(|| call.meeting_target.clone());
                let effective_conversation = effective_target
                    .as_ref()
                    .map(|target| target.thread_id.clone())
                    .or_else(|| call.conversation_id.clone());
                (
                    call.model.kind,
                    call.meeting_info_open,
                    call.explicit_join_url.clone(),
                    effective_target,
                    effective_conversation,
                )
            })
        else {
            return;
        };
        if kind != CallKind::Meeting {
            return;
        }
        let open = !was_open;
        let fresh = open.then(|| {
            self.build_meeting_info(
                explicit_join_url.as_deref(),
                target.as_ref(),
                conversation_id.as_deref(),
            )
        });
        let Some(call) = self.call.as_mut() else {
            return;
        };
        call.meeting_info_open = open;
        if let Some(fresh) = fresh {
            call.meeting_info.merge(fresh);
            call.chat_open = false;
            call.people_open = false;
            call.transcript_open = false;
            self.transcript_panel = None;
            self.breakout_panel = None;
            self.meeting_apps.open = None;
        }
        cx.emit(AppEvent::Call);
        cx.notify();
    }

    pub fn call_chat_target(&self) -> Option<CallChatTarget<'_>> {
        CallChatTarget::resolve(self.call.as_ref()?, &self.sidebar)
    }

    pub fn call_chat_thread(&self) -> Option<String> {
        self.call.as_ref().filter(|call| call.chat_open)?;
        Some(self.call_chat_target()?.conversation_id.to_owned())
    }

    pub fn call_chat_unread(&self) -> u32 {
        // A channel-wide count says nothing about the meeting's post.
        let Some(thread) = self
            .call
            .as_ref()
            .filter(|call| !call.chat_open)
            .and_then(|call| CallChatTarget::resolve(call, &self.sidebar))
            .filter(|target| target.thread_root.is_none())
            .map(|target| target.conversation_id)
        else {
            return 0;
        };
        let counted = self.directory.unread_counts.get(thread).copied();
        counted.unwrap_or_else(|| {
            u32::from(
                self.sidebar
                    .chats
                    .iter()
                    .any(|chat| chat.id == thread && chat.unread),
            )
        })
    }

    /// `None` for the default yellow, as Teams sends it.
    fn chosen_skin_tone(&self) -> Option<u8> {
        Some(teams_core::skin_tone(&self.store)).filter(|tone| *tone > 0)
    }

    pub fn toggle_call_hand(&mut self, cx: &mut Context<Self>) {
        let Some(call) = self
            .call
            .as_mut()
            .filter(|call| call.model.is_active() && call.model.has_reaction_controls())
        else {
            return;
        };
        let raised = call.model.own_hand.is_none();
        call.model.own_hand = raised.then_some(u64::MAX);
        self.send_call_command(if raised {
            CallCommand::RaiseHand(self.chosen_skin_tone())
        } else {
            CallCommand::LowerOwnHand
        });
        if raised {
            self.raise_notice(tr("calls.notice.hand_raised"), None, cx);
        }
        cx.emit(AppEvent::Call);
        cx.notify();
    }

    pub fn lower_call_hand(&mut self, mri: String, _cx: &mut Context<Self>) {
        let allowed = self
            .call
            .as_ref()
            .is_some_and(|call| call.model.can_lower_hands());
        if allowed {
            self.send_call_command(CallCommand::LowerHand { mri });
        }
    }

    pub fn lower_all_call_hands(&mut self, _cx: &mut Context<Self>) {
        let allowed = self
            .call
            .as_ref()
            .is_some_and(|call| call.model.can_lower_hands() && call.model.any_hand_raised());
        if allowed {
            self.send_call_command(CallCommand::LowerAllHands);
        }
    }

    pub fn send_call_reaction(&mut self, reaction: Reaction, cx: &mut Context<Self>) {
        let Some(call) = self
            .call
            .as_mut()
            .filter(|call| call.model.is_active() && call.model.has_reaction_controls())
        else {
            return;
        };
        if let Some(own_mri) = call.model.own_mri.clone() {
            call.model
                .note_reaction(own_mri, reaction.clone(), Instant::now());
        }
        let skin_tone = self.chosen_skin_tone();
        self.send_call_command(CallCommand::SendReaction(reaction, skin_tone));
        cx.emit(AppEvent::Call);
        cx.notify();
    }

    pub fn set_call_share_sound(&mut self, on: bool, cx: &mut Context<Self>) {
        self.call_share_sound_once = None;
        self.call_share_sound = on;
        let _ = self
            .store
            .set_meta(SHARE_SOUND_META_KEY, if on { "1" } else { "0" });
        self.send_call_command(CallCommand::SetShareSound(on));
        cx.notify();
    }

    pub fn admit_call_guest(&mut self, mri: String, _cx: &mut Context<Self>) {
        if self
            .call
            .as_ref()
            .is_some_and(|call| call.model.can_admit())
        {
            self.send_call_command(CallCommand::Admit { mri });
        }
    }

    pub fn admit_all_call_guests(&mut self, _cx: &mut Context<Self>) {
        if self
            .call
            .as_ref()
            .is_some_and(|call| call.model.can_admit() && !call.model.lobby_guests().is_empty())
        {
            self.send_call_command(CallCommand::AdmitAll);
        }
    }

    pub fn deny_call_guest(&mut self, mri: String, _cx: &mut Context<Self>) {
        if self
            .call
            .as_ref()
            .is_some_and(|call| call.model.can_admit())
        {
            self.send_call_command(CallCommand::Deny { mri });
        }
    }

    pub fn mute_call_participant(&mut self, mri: String, _cx: &mut Context<Self>) {
        if self
            .call
            .as_ref()
            .is_some_and(|call| call.model.can_manage())
        {
            self.send_call_command(CallCommand::MuteParticipant { mri });
        }
    }

    /// Changes the name this meeting shows for you.
    pub fn rename_self_in_call(&mut self, name: String, cx: &mut Context<Self>) {
        if self
            .call
            .as_ref()
            .is_some_and(|call| call.model.can_rename_self())
        {
            self.send_call_command(CallCommand::RenameSelf(name));
        } else {
            // The organizer can turn it off while the dialog is open.
            self.raise_notice(tr(calling::notices::RENAME_FAILED_NOTICE), None, cx);
        }
    }

    /// Lets the attendees of a meeting with a green room in.
    pub fn start_meeting_for_all(&mut self) {
        if (self.call.as_ref()).is_some_and(|call| call.model.can_start_meeting()) {
            self.send_call_command(CallCommand::StartMeeting);
        }
    }

    pub fn mute_all_call(&mut self, _cx: &mut Context<Self>) {
        if self
            .call
            .as_ref()
            .is_some_and(|call| call.model.can_manage())
        {
            self.send_call_command(CallCommand::MuteAll);
        }
    }

    pub fn remove_call_participant(&mut self, mri: String, _cx: &mut Context<Self>) {
        if self
            .call
            .as_ref()
            .is_some_and(|call| call.model.can_manage())
        {
            self.send_call_command(CallCommand::RemoveParticipant { mri });
        }
    }

    pub fn toggle_call_spotlight(&mut self, mri: String, _cx: &mut Context<Self>) {
        let Some(call) = self
            .call
            .as_ref()
            .filter(|call| call.model.can_manage() && call.model.is_active())
        else {
            return;
        };
        let command = if call.model.is_spotlighted(&mri) {
            CallCommand::StopSpotlight { mri }
        } else {
            CallCommand::Spotlight { mri }
        };
        self.send_call_command(command);
    }

    pub fn toggle_call_pin(&mut self, mri: &str, cx: &mut Context<Self>) {
        if let Some(call) = self.call.as_mut() {
            call.model.toggle_pin(mri);
            self.sync_video_wants();
            cx.notify();
        }
    }

    pub fn toggle_call_fit(&mut self, mri: &str, cx: &mut Context<Self>) {
        if let Some(call) = self.call.as_mut() {
            call.model.toggle_fit(mri);
            self.sync_video_wants();
            cx.notify();
        }
    }

    pub fn toggle_call_captions(&mut self, _cx: &mut Context<Self>) {
        let Some(call) = self
            .call
            .as_ref()
            .filter(|call| call.model.captions_allowed() || call.model.captions_on())
        else {
            return;
        };
        let on = !call.model.captions_on();
        self.send_call_command(CallCommand::SetCaptions(on));
    }

    pub fn set_call_effects(&mut self, effects: CameraEffects, cx: &mut Context<Self>) {
        let _ = self.store.set_meta(EFFECTS_META_KEY, &effects.to_meta());
        self.call_effects = effects;
        self.send_call_command(CallCommand::SetCameraEffects(effects));
        cx.notify();
    }

    pub(super) fn save_call_background(&mut self, pick: BackgroundPick) {
        let _ = self.store.set_meta(BACKGROUND_META_KEY, &pick.to_meta());
        // Reselecting the same picture retries a failed preview decode.
        self.call_backgrounds.selection_revision += 1;
        self.call_background = pick;
    }

    pub fn set_call_background(&mut self, pick: BackgroundPick, cx: &mut Context<Self>) {
        self.save_call_background(pick.clone());
        if let Some(call) = self.call.as_mut() {
            call.model.background = pick;
        }
        self.send_background_command(cx);
        cx.notify();
    }

    pub fn toggle_call_background_blur(&mut self, cx: &mut Context<Self>) {
        if self.call.is_none() {
            return;
        }
        let pick = if self.call_background.is_blur() {
            BackgroundPick::None
        } else {
            BackgroundPick::Blur
        };
        self.set_call_background(pick, cx);
    }

    pub(super) fn send_background_command(&mut self, cx: &mut Context<Self>) {
        if let Some(choice) = self.call_backgrounds.choice_for(&self.call_background) {
            self.send_call_command(CallCommand::SetBackground(choice));
            return;
        }
        self.send_call_command(CallCommand::SetBackground(
            calling::BackgroundChoice::Pending,
        ));
        self.download_selected_background(cx);
    }

    pub fn prepare_preview_backgrounds(&mut self, cx: &mut Context<Self>) {
        if self.mode.demo {
            return;
        }
        // Devices and prejoin can open before the backend delivers the launcher.
        self.preview_backgrounds_pending = self.call_launcher.is_none();
        if self.preview_backgrounds_pending {
            return;
        }
        self.download_selected_background(cx);
        self.refresh_call_backgrounds(cx);
    }

    fn download_selected_background(&mut self, cx: &mut Context<Self>) {
        self.download_background(self.call_background.clone(), cx);
    }

    pub fn pick_camera_background(
        &mut self,
        preview_id: Option<u64>,
        pick: BackgroundPick,
        cx: &mut Context<Self>,
    ) {
        let Some(id) = preview_id else {
            self.set_call_background(pick, cx);
            return;
        };
        if let Some(pending) = self.prejoin.as_mut().filter(|pending| pending.id == id) {
            pending.background = pick.clone();
            self.call_backgrounds.selection_revision += 1;
            self.download_background(pick, cx);
            cx.notify();
        }
    }

    fn download_background(&mut self, pick: BackgroundPick, cx: &mut Context<Self>) {
        let Some(launcher) = self.call_launcher.clone() else {
            return;
        };
        let Some(image) = self.call_backgrounds.begin_download(&pick) else {
            return;
        };
        let id = image.id.clone();
        let cache = self.call_backgrounds.cache.clone();
        let receiver =
            crate::runtime::spawn(
                async move { launcher.download_background(&cache, &image).await },
            );
        cx.spawn(async move |this, cx| {
            let path = receiver.await.ok().flatten();
            this.update(cx, |state, cx| {
                state.call_backgrounds.finish_download(&id);
                state.finish_background_download(pick, path, cx);
            })
            .ok();
        })
        .detach();
    }

    fn finish_background_download(
        &mut self,
        pick: BackgroundPick,
        path: Option<PathBuf>,
        cx: &mut Context<Self>,
    ) {
        // The meeting waiting for this image may now be parked.
        let held = self
            .held_call
            .as_ref()
            .filter(|call| call.model.background == pick);
        let preview = self
            .prejoin
            .as_ref()
            .is_some_and(|pending| pending.background == pick);
        let current = self.call_background == pick;
        let Some(path) = path else {
            if current || preview || held.is_some() {
                self.background_image_failed(cx);
            }
            return;
        };
        if let Some(held) = held {
            super::consult::send_to(
                held,
                CallCommand::SetBackground(calling::BackgroundChoice::Image(path.clone())),
            );
        }
        if current {
            self.send_call_command(CallCommand::SetBackground(
                calling::BackgroundChoice::Image(path),
            ));
        }
        if current || preview {
            cx.notify();
        }
    }

    fn background_image_failed(&mut self, cx: &mut Context<Self>) {
        self.raise_notice(
            app_base::ui_locale::tr(calling::notices::BACKGROUND_IMAGE_FAILED_NOTICE),
            None,
            cx,
        );
    }

    fn refresh_call_backgrounds(&mut self, cx: &mut Context<Self>) {
        let Some(launcher) = self.call_launcher.clone() else {
            return;
        };
        if self.mode.demo || !self.call_backgrounds.begin_refresh(&self.call_background) {
            return;
        }
        let cache = self.call_backgrounds.cache.clone();
        let wanted = SHOWN_IMAGES;
        let receiver =
            crate::runtime::spawn(
                async move { launcher.refresh_backgrounds(&cache, wanted).await },
            );
        cx.spawn(async move |this, cx| {
            let catalog = receiver.await.ok().flatten();
            this.update(cx, |state, cx| state.finish_background_refresh(catalog, cx))
                .ok();
        })
        .detach();
    }

    fn finish_background_refresh(
        &mut self,
        catalog: Option<Vec<calling::DefaultBackground>>,
        cx: &mut Context<Self>,
    ) {
        match self
            .call_backgrounds
            .finish_refresh(&self.call_background, catalog)
        {
            SelectionAfterRefresh::NewlyAvailable => self.send_background_command(cx),
            SelectionAfterRefresh::Missing => self.background_image_failed(cx),
            SelectionAfterRefresh::Unchanged => {}
        }
        cx.notify();
    }

    pub fn add_call_background(&mut self, preview_id: Option<u64>, cx: &mut Context<Self>) {
        let receiver = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: None,
        });
        cx.spawn(async move |this, cx| {
            let Some(path) = receiver
                .await
                .ok()
                .and_then(Result::ok)
                .flatten()
                .and_then(|paths| paths.into_iter().next())
            else {
                return;
            };
            this.update(cx, |state, cx| {
                if let Some(id) = preview_id
                    && state
                        .prejoin
                        .as_ref()
                        .is_none_or(|pending| pending.id != id)
                {
                    return;
                }
                if !is_image_file(&path) {
                    state.raise_notice(tr("calls.notice.pick_background_picture"), None, cx);
                    return;
                }
                state.call_backgrounds.add_custom(path.clone());
                save_custom_backgrounds(&state.store, &state.call_backgrounds.customs);
                state.pick_camera_background(preview_id, BackgroundPick::Custom(path), cx);
            })
            .ok();
        })
        .detach();
    }

    pub fn toggle_stage_fullscreen(&mut self, cx: &mut Context<Self>) {
        let Some(call) = self
            .call
            .as_mut()
            .filter(|call| call.model.screen_sharer.is_some())
        else {
            return;
        };
        call.stage_fullscreen = !call.stage_fullscreen;
        cx.emit(AppEvent::Call);
        cx.notify();
    }

    pub fn leave_stage_fullscreen(&mut self, cx: &mut Context<Self>) {
        let Some(call) = self.call.as_mut().filter(|call| call.stage_fullscreen) else {
            return;
        };
        call.stage_fullscreen = false;
        cx.emit(AppEvent::Call);
        cx.notify();
    }

    pub fn stage_fullscreen(&self) -> bool {
        self.call
            .as_ref()
            .is_some_and(|call| call.stage_fullscreen && call.model.screen_sharer.is_some())
    }

    pub fn viewing_call(&self) -> bool {
        self.call.as_ref().is_some_and(|call| call.viewing)
    }
}

impl AppState {
    pub fn on_engine_event(&mut self, event: EngineEvent, cx: &mut Context<Self>) {
        match event {
            EngineEvent::Incoming(ring) => self.push_ring(ring, false, cx),
            EngineEvent::RingEnded { ring_id, kind, .. } => {
                self.signal_ring(ring_id, RingSignal::Remote(kind), cx);
            }
            EngineEvent::CallbackSocket(status) => self.diagnostics.record(format!(
                "calls: trouter {:?} {}",
                status.kind, status.detail
            )),
        }
    }

    pub(super) fn push_ring(
        &mut self,
        ring: calling::IncomingRing,
        demo: bool,
        cx: &mut Context<Self>,
    ) {
        let caller_user_id = ring
            .caller
            .mri
            .strip_prefix(ORGID_PREFIX)
            .map(str::to_owned);
        self.rings.push(ring, demo, Instant::now());
        if let Some(user_id) = caller_user_id {
            self.request_avatars(vec![user_id], cx);
        }
        cx.emit(AppEvent::Ring);
        cx.notify();
    }

    pub fn demo_incoming_ring(&mut self, cx: &mut Context<Self>) {
        self.push_ring(demo_ring(), true, cx);
    }

    pub fn demo_incoming_video_ring(&mut self, cx: &mut Context<Self>) {
        self.push_ring(demo_video_ring(), true, cx);
    }

    pub fn start_demo_scene(&mut self, scene: DemoScene, cx: &mut Context<Self>) {
        if self.call.is_some() {
            return;
        }
        if let Some(cause) = scene.end_cause() {
            self.demo_call_end(cause, cx);
            return;
        }
        let (script, model, conversation_id) = if scene.is_one_to_one() {
            (
                DemoCall::People(vec![demo_caller()]),
                CallModel::people("Mara Lindqvist", &[demo_caller()]),
                "demo-chat-mara",
            )
        } else {
            let script = DemoCall::Meeting {
                guests: demo_guests(scene.guests().unwrap_or(DEMO_SMALL_MEETING)),
                lobby: false,
                organizer: true,
            };
            (
                script,
                CallModel::meeting("Standup", true),
                "demo-chat-meeting-standup",
            )
        };
        let handle = start_demo_scene_call(script, scene);
        self.begin_call(handle, model, Some(conversation_id.to_owned()), cx);
        if let Some(call) = self.call.as_mut().filter(|_| !scene.is_one_to_one()) {
            call.meeting_target = Some(calling::MeetingTarget {
                thread_id: conversation_id.to_owned(),
                message_id: None,
                tenant_id: "demo-tenant".to_owned(),
                organizer_id: "demo-me".to_owned(),
                meeting_data: None,
            });
            call.meeting_info = super::MeetingInfo::demo(chrono::Utc::now());
            if scene == DemoScene::MeetingInfo {
                call.meeting_info_open = true;
            }
        }
        if scene.minimized() {
            self.show_call(false, cx);
        }
        if let Some(call) = self.call.as_mut().filter(|_| scene == DemoScene::Blocked) {
            call.model.recording_policy.call_recording = false;
            call.model.recording_policy.call_transcription = false;
        }
        if scene == DemoScene::Gallery {
            self.queue_demo_bubbles(conversation_id, cx);
        }
        if matches!(scene, DemoScene::Consult | DemoScene::MeetingHold) {
            if let Some(call) = self.call.as_mut() {
                call.model.apply(CallUpdate::State(CallState::Connected {
                    since: Instant::now(),
                }));
            }
            if scene == DemoScene::Consult {
                self.start_consult(demo_consult_target(), cx);
            } else {
                self.demo_live_meetings();
                self.join_meeting_call(DEMO_LOBBY_MEETING, cx);
            }
        }
    }

    fn signal_ring(&mut self, ring_id: u64, signal: RingSignal, cx: &mut Context<Self>) {
        if let Some(outcome) = self.rings.signal(ring_id, signal, Instant::now()) {
            self.finish_ring(ring_id, outcome, cx);
        }
    }

    /// Whether a call rings, is being answered, or did so a moment ago.
    pub fn call_coming(&self) -> bool {
        /// For a key pressed twice, or just when the caller gives up.
        const AFTERWARDS: std::time::Duration = std::time::Duration::from_secs(3);
        self.rings.is_ringing()
            || self.answering
            || self.ring_ended.is_some_and(|at| at.elapsed() < AFTERWARDS)
    }

    fn finish_ring(&mut self, ring_id: u64, outcome: RingOutcome, cx: &mut Context<Self>) {
        self.ring_ended = Some(Instant::now());
        if let RingOutcome::Missed(missed) = outcome {
            if let Some(launcher) = &self.call_launcher {
                launcher.drop_ring(ring_id);
            }
            cx.emit(AppEvent::MissedCall(missed));
        }
        cx.emit(AppEvent::Ring);
        cx.notify();
    }

    pub fn tick_rings(&mut self, cx: &mut Context<Self>) {
        if self.rings.is_empty() {
            return;
        }
        for (ring_id, outcome) in self.rings.tick(Instant::now()) {
            self.finish_ring(ring_id, outcome, cx);
        }
    }

    pub fn accept_ringing_call(&mut self, mode: AcceptMode, cx: &mut Context<Self>) {
        if let Some(ring_id) = self.rings.first_ringing_id() {
            self.accept_ring(ring_id, mode, cx);
        }
    }

    pub fn decline_ringing_call(&mut self, cx: &mut Context<Self>) {
        if let Some(ring_id) = self.rings.first_ringing_id() {
            self.decline_ring(ring_id, cx);
        }
    }

    pub fn accept_ring(&mut self, ring_id: u64, mode: AcceptMode, cx: &mut Context<Self>) {
        let Some(entry) = self.rings.get(ring_id).cloned() else {
            return;
        };
        if self.call.is_some() {
            if !self.can_join_another_meeting() {
                // Keep the running call alive and let the incoming call keep ringing.
                self.refuse_second_call(cx);
                return;
            }
            if !entry.demo && !self.can_place_call(cx) {
                return;
            }
            self.hold_for_incoming(ring_id, mode, cx);
            return;
        }
        if !entry.demo && !self.calls_available(cx) {
            // The call keeps ringing, here and on the other devices.
            return;
        }
        self.accept_ring_now(ring_id, entry, mode, false, false, cx);
    }

    /// Only once the answered call is there: until then the answer can still fail.
    fn hang_up_other_calls(&mut self, cx: &mut Context<Self>) {
        if self.call_elsewhere {
            cx.emit(crate::app_state::AppEvent::Org(
                crate::org_actions::OrgRequest::HangUpElsewhere,
            ));
        }
        if let Some(held) = &self.held_call {
            let _ = held.commands.send(CallCommand::Hangup);
        }
    }

    pub(super) fn accept_ring_now(
        &mut self,
        ring_id: u64,
        entry: super::ring::RingEntry,
        mode: AcceptMode,
        park_previous: bool,
        hold_is_ours: bool,
        cx: &mut Context<Self>,
    ) {
        self.signal_ring(ring_id, RingSignal::Accept, cx);
        let (conversation_id, model) = self.incoming_call_model(&entry);
        if entry.demo {
            #[cfg(test)]
            let handle = self
                .next_demo_call
                .take()
                .unwrap_or_else(|| start_demo_call(DemoCall::Incoming(demo_caller())));
            #[cfg(not(test))]
            let handle = start_demo_call(DemoCall::Incoming(demo_caller()));
            if !park_previous {
                self.hang_up_other_calls(cx);
            } else if self.call.is_some() {
                self.park_meeting();
            }
            self.begin_call(handle, model, conversation_id, cx);
            if mode == AcceptMode::Video {
                self.send_call_command(CallCommand::SetCamera(true));
            }
            return;
        }
        let Some(launcher) = self.call_launcher.clone() else {
            if park_previous {
                self.meeting_switch = None;
                if hold_is_ours {
                    self.send_call_command(CallCommand::Hold(false));
                }
            }
            self.raise_notice(
                app_base::ui_locale::tr("calls.notice.answer_failed"),
                None,
                cx,
            );
            return;
        };
        let answered = crate::runtime::spawn(async move {
            launcher.accept_ring(ring_id, mode, park_previous).await
        });
        self.follow_answer(
            async move { answered.await.ok().flatten() },
            model,
            conversation_id,
            park_previous,
            hold_is_ours,
            cx,
        );
    }

    /// Shows the answered call once it is there, unless something else began in the meantime.
    fn follow_answer(
        &mut self,
        answered: impl Future<Output = Option<CallHandle>> + 'static,
        model: CallModel,
        conversation_id: Option<String>,
        park_previous: bool,
        hold_is_ours: bool,
        cx: &mut Context<Self>,
    ) {
        self.answering = true;
        let previous_call_id = self.call.as_ref().map(|call| call.id);
        let calls_before = self.call_count;
        let expected_launcher = self.call_launcher.clone();
        let personal_generation = self
            .personal_session
            .is_some()
            .then_some(self.personal_realtime_generation);
        cx.spawn(async move |this, cx| {
            let handle = answered.await;
            this.update(cx, |state, cx| {
                state.answering = false;
                state.ring_ended = Some(Instant::now());
                let guard_matches = !park_previous
                    || (state.call.is_none() && state.meeting_switch.is_none())
                    || matches!(
                        state.meeting_switch,
                        Some(super::meeting_switch::MeetingSwitch::Accepting { call_id, .. })
                            if Some(call_id) == previous_call_id
                    );
                if park_previous && state.meeting_switch.is_some() && guard_matches {
                    state.meeting_switch = None;
                }
                let call_unchanged = state.call.is_none()
                    || (previous_call_id.is_some()
                        && state.call.as_ref().map(|call| call.id) == previous_call_id
                        && (!park_previous
                            || state
                                .call
                                .as_ref()
                                .is_some_and(|call| call.model.hold == calling::HoldState::Local)));
                let same_launcher = match (&state.call_launcher, &expected_launcher) {
                    (Some(current), Some(expected)) => std::sync::Arc::ptr_eq(current, expected),
                    (current, expected) => current.is_none() && expected.is_none(),
                };
                let still_current = guard_matches
                    && call_unchanged
                    && state.call_count == calls_before
                    && (!park_previous || state.held_call.is_none())
                    && same_launcher
                    && personal_generation
                        .is_none_or(|generation| state.personal_realtime_generation == generation);
                if !still_current {
                    if let Some(handle) = handle {
                        let _ = handle.commands.send(CallCommand::Hangup);
                    }
                    if guard_matches
                        && park_previous
                        && hold_is_ours
                        && previous_call_id.is_some()
                        && state.call.as_ref().map(|call| call.id) == previous_call_id
                    {
                        state.send_call_command(CallCommand::Hold(false));
                    }
                    return;
                }
                match handle {
                    Some(handle) => {
                        if !park_previous {
                            state.hang_up_other_calls(cx);
                        }
                        if park_previous {
                            if state.call.is_some() {
                                state.park_meeting();
                            }
                        } else if let Some(mut old_call) =
                            state.call.take_if(|call| Some(call.id) == previous_call_id)
                        {
                            old_call.pictures.clear(cx);
                            if let Some(thread) = old_call.chat_thread() {
                                cx.emit(AppEvent::CaptionsEnded {
                                    thread: thread.to_owned(),
                                    call_id: old_call.id,
                                });
                            }
                            state.save_call_side_panel_width();
                            state.transcript_panel = None;
                            state.breakout_panel = None;
                            state.meeting_apps.open = None;
                            state.stop_system_mic();
                        }
                        state.begin_call(handle, model, conversation_id, cx);
                    }
                    None => {
                        if park_previous && hold_is_ours && state.call.is_some() {
                            state.send_call_command(CallCommand::Hold(false));
                        }
                        state.raise_notice(
                            app_base::ui_locale::tr("calls.notice.answer_failed"),
                            None,
                            cx,
                        );
                    }
                }
            })
            .ok();
        })
        .detach();
    }

    pub fn decline_ring(&mut self, ring_id: u64, cx: &mut Context<Self>) {
        let Some(entry) = self.rings.get(ring_id) else {
            return;
        };
        let demo = entry.demo;
        if !demo && let Some(launcher) = &self.call_launcher {
            launcher.decline_ring(ring_id);
        }
        self.signal_ring(ring_id, RingSignal::Decline, cx);
    }

    pub fn conversation_of_missed_call(&self, missed: &MissedCall) -> Option<String> {
        if let Some(thread_id) = missed
            .thread_id
            .as_ref()
            .filter(|id| self.sidebar.chats.iter().any(|chat| &chat.id == *id))
        {
            return Some(thread_id.clone());
        }
        self.one_on_one_chat_with_mri(&missed.caller_mri)
    }

    pub(super) fn incoming_call_model(
        &self,
        entry: &super::ring::RingEntry,
    ) -> (Option<String>, CallModel) {
        let conversation_id = self.conversation_of_ring(&entry.ring);
        let title = conversation_id
            .as_deref()
            .and_then(|id| self.sidebar.chats.iter().find(|chat| chat.id == id))
            .filter(|_| entry.ring.is_group)
            .map(chat_title)
            .unwrap_or_else(|| entry.caller_name().to_owned());
        let mut model = CallModel::incoming(&title, &entry.ring.caller.mri, entry.caller_name());
        if entry.ring.is_group {
            model.kind = CallKind::Group;
        }
        if let (Some(thread_id), Some(message_id)) = (&entry.ring.thread_id, &entry.ring.message_id)
        {
            let thread_id = thread_id.trim();
            let message_id = message_id.trim();
            if !thread_id.is_empty()
                && conversation_id.as_deref() == Some(thread_id)
                && !message_id.is_empty()
                && message_id != "0"
            {
                model.meeting_chat_post = Some((thread_id.to_owned(), message_id.to_owned()));
            }
        }
        (conversation_id, model)
    }

    fn conversation_of_ring(&self, ring: &calling::IncomingRing) -> Option<String> {
        ring.thread_id
            .as_deref()
            .map(str::trim)
            .filter(|thread| !thread.is_empty())
            .map(str::to_owned)
            .or_else(|| {
                (!ring.is_group)
                    .then(|| self.one_on_one_chat_with_mri(&ring.caller.mri))
                    .flatten()
            })
    }

    fn one_on_one_chat_with_mri(&self, mri: &str) -> Option<String> {
        self.one_on_one_chat_with(mri.strip_prefix(ORGID_PREFIX)?)
    }
}

impl AppState {
    pub fn running_meeting(&self, conversation_id: &str) -> Option<&LiveMeeting> {
        self.live_meetings
            .get(conversation_id)
            .filter(|meeting| meeting.is_running(now_unix()) && meeting.target().is_some())
    }

    pub fn demo_live_meetings(&mut self) {
        const CHANNEL: &str = "demo-channel-1-1";
        for conversation_id in [
            "demo-chat-meeting-standup",
            DEMO_LOBBY_MEETING,
            DEMO_GROUP_CALL,
            CHANNEL,
        ] {
            self.live_meetings.insert(
                conversation_id.to_owned(),
                LiveMeeting {
                    subject: (conversation_id == CHANNEL).then(|| "Release 42 rollout".to_owned()),
                    started_at: Some(now_unix() - 453),
                    attendance: calling::meeting::LiveAttendance {
                        count: if conversation_id == DEMO_LOBBY_MEETING {
                            DEMO_SMALL_MEETING
                        } else {
                            DEMO_CROWD
                        },
                        people: demo_guests(if conversation_id == DEMO_GROUP_CALL {
                            DEMO_CROWD
                        } else {
                            2
                        })
                        .into_iter()
                        .enumerate()
                        .map(|(index, (_, name))| calling::meeting::LiveAttendee {
                            user_id: DEMO_CALL_PEOPLE.get(index).map(|id| (*id).to_owned()),
                            name,
                        })
                        .collect(),
                        ..Default::default()
                    },
                    thread_id: conversation_id.to_owned(),
                    message_id: (conversation_id == CHANNEL).then(|| "t3".to_owned()),
                    conversation_url: None,
                    expiration: Some(now_unix() + DEMO_LIVE_MINUTES * 60),
                    organizer_id: Some("demo-jonas".to_owned()),
                    tenant_id: Some("demo-tenant".to_owned()),
                    meeting_code: None,
                    passcode: None,
                },
            );
        }
    }

    /// Meeting chats and channels are always watched. A group chat is watched only while it is
    /// the open one: its Join pill matters there, and every message in every group would
    /// otherwise cost a request.
    pub fn watches_live_meeting(&self, conversation_id: &str) -> bool {
        let meeting_chat =
            self.sidebar.chats.iter().any(|chat| {
                chat.id == conversation_id && chat.kind.eq_ignore_ascii_case(MEETING_KIND)
            });
        let open_group = self.sidebar.chats.iter().any(|chat| {
            chat.id == conversation_id && chat.kind.eq_ignore_ascii_case(GROUP_CHAT_KIND)
        }) && self
            .selection
            .as_ref()
            .is_some_and(|selection| selection.conversation_id() == conversation_id);
        meeting_chat
            || open_group
            || matches!(
                selection_for(&self.sidebar, conversation_id),
                Some(Selection::Channel(_))
            )
    }

    pub fn refresh_live_meeting(&mut self, conversation_id: &str, cx: &mut Context<Self>) {
        if let Some(again) = self.live_refreshing.get_mut(conversation_id) {
            // The current snapshot might predate this thread event. Coalesce
            // bursts into one follow-up; periodic polls alone don't queue work.
            *again = true;
        } else if self.watches_live_meeting(conversation_id) {
            self.fetch_live_meeting(conversation_id, cx);
        }
    }

    pub fn fetch_live_meeting(&mut self, conversation_id: &str, cx: &mut Context<Self>) {
        if self.mode.demo || self.live_refreshing.contains_key(conversation_id) {
            return;
        }
        let Some(session) = self.live_session.clone() else {
            return;
        };
        self.live_refreshing
            .insert(conversation_id.to_owned(), false);
        let thread_id = conversation_id.to_owned();
        let store = self.store.clone();
        let receiver = crate::runtime::spawn(async move {
            let Some(mut meeting) = calling::meeting::fetch_live_meeting(&session, &thread_id)
                .await
                .map_err(|error| error.to_string())?
            else {
                return Ok::<_, String>(None);
            };
            // A channel's anchor can be the actual call-start event, or an
            // earlier scheduled post. Only the former dates the live session.
            if let Some(post) = meeting.message_id.as_ref().filter(|id| *id != "0")
                && (meeting.subject.is_none() || meeting.started_at.is_none())
                && let Ok(posts) = store.messages_by_id(&thread_id, std::slice::from_ref(post))
                && let Some(record) = posts.get(post).filter(|record| !record.deleted)
            {
                if meeting.subject.is_none() {
                    meeting.subject = record.subject.clone().filter(|s| !s.trim().is_empty());
                }
                if teams_core::call_event(record)
                    .is_some_and(|event| event.phase == teams_core::CallPhase::Started)
                    && record.created_at.timestamp() <= now_unix()
                {
                    meeting
                        .started_at
                        .get_or_insert(record.created_at.timestamp());
                }
            }
            Ok(Some(meeting))
        });
        let conversation_id = conversation_id.to_owned();
        cx.spawn(async move |this, cx| {
            let result = receiver.await;
            this.update(cx, |state, cx| {
                let again = state.live_refreshing.remove(&conversation_id) == Some(true);
                if let Ok(Ok(meeting)) = result {
                    state.apply_live_meeting(conversation_id.clone(), meeting, cx);
                } else {
                    // A failed read is not a meeting-ended signal.
                    state.retry_live_discovery(&conversation_id);
                }
                if again {
                    state.fetch_live_meeting(&conversation_id, cx);
                }
            })
            .ok();
        })
        .detach();
    }

    pub fn apply_live_meeting(
        &mut self,
        conversation_id: String,
        meeting: Option<LiveMeeting>,
        cx: &mut Context<Self>,
    ) {
        self.anchor_started_channel_meeting(&conversation_id, meeting.as_ref(), cx);
        let changed = match meeting {
            Some(mut meeting) => {
                // A refresh must not restart the clock when the server omits startTime.
                if meeting.started_at.is_none() {
                    meeting.started_at = self
                        .live_meetings
                        .get(&conversation_id)
                        .filter(|old| {
                            old.message_id == meeting.message_id
                                && old.conversation_url == meeting.conversation_url
                                && old.is_running(now_unix())
                        })
                        .and_then(|old| old.started_at)
                        .or_else(|| Some(now_unix()));
                }
                self.request_call_faces(&meeting.attendance, cx);
                self.live_meetings
                    .insert(conversation_id.clone(), meeting.clone())
                    != Some(meeting)
            }
            None => self.live_meetings.remove(&conversation_id).is_some(),
        };
        if changed {
            self.refresh_call_meeting_info(cx);
            self.sync_conversation_start();
            cx.emit(AppEvent::LiveMeeting);
            cx.notify();
        }
    }

    /// A channel meeting started here has no post yet: the calling service posts "Meeting
    /// started" once the call runs. Its id anchors the meeting chat and a later rejoin, which
    /// without it would start another meeting. Only a meeting we organize is ours: another
    /// meeting running in the same channel keeps its own post. A call held for another one is
    /// anchored too, so its chat works once it is resumed.
    fn anchor_started_channel_meeting(
        &mut self,
        conversation_id: &str,
        meeting: Option<&LiveMeeting>,
        cx: &mut Context<Self>,
    ) {
        let Some(meeting) = meeting else {
            return;
        };
        let Some(message_id) = meeting
            .message_id
            .as_deref()
            .map(str::trim)
            .filter(|id| !id.is_empty() && *id != "0")
        else {
            return;
        };
        let anchored = self
            .call
            .iter_mut()
            .chain(self.held_call.iter_mut())
            .find(|call| {
                call.meeting_target.as_ref().is_some_and(|target| {
                    target.thread_id == conversation_id
                        && target.message_id.is_none()
                        && organized_by(meeting, &target.organizer_id)
                })
            })
            .and_then(|call| {
                let target = call.meeting_target.as_mut()?;
                target.message_id = Some(message_id.to_owned());
                Some((
                    call.id,
                    call.explicit_join_url.clone(),
                    target.clone(),
                    call.conversation_id.clone(),
                ))
            });
        let Some((anchored_id, explicit_join_url, target, conv_id)) = anchored else {
            return;
        };
        let fresh = self.build_meeting_info(
            explicit_join_url.as_deref(),
            Some(&target),
            conv_id.as_deref(),
        );
        if let Some(call) = self
            .call
            .iter_mut()
            .chain(self.held_call.iter_mut())
            .find(|call| call.id == anchored_id)
        {
            call.meeting_info.merge(fresh);
        }
        cx.emit(AppEvent::Call);
        cx.notify();
    }

    pub fn on_thread_changed(&mut self, conversation_id: &str, cx: &mut Context<Self>) {
        self.refresh_live_meeting(conversation_id, cx);
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct CallTickSnapshot {
    connected_second: Option<u64>,
    /// Keeps `stage_drawn` fresh within `STAGE_DRAWN_WITHIN` (3 s) at 0.5 Hz when `hide_timer`
    /// is enabled and remote video/content is active, preventing `drawn_scale` from downgrading
    /// video wants to `Small`.
    stage_keepalive_bucket: Option<u64>,
    meeting_timer_second: Option<i64>,
    meeting_timer_overtime: bool,
    has_ephemeral_ui: bool,
}

fn call_tick_snapshot(call: &ActiveCall, now: Instant, now_ms: i64) -> CallTickSnapshot {
    let connected_elapsed = match &call.model.state {
        CallState::Connected { since } => Some(now.saturating_duration_since(*since).as_secs()),
        _ => None,
    };
    let connected_second = (!call.model.view.hide_timer)
        .then_some(connected_elapsed)
        .flatten();
    let stage_keepalive_bucket = (call.model.view.hide_timer
        && call.viewing
        && (call.model.has_content() || call.model.tiles.iter().any(|tile| tile.has_video)))
    .then_some(connected_elapsed.map(|seconds| seconds / 2))
    .flatten();
    let active_timer = call
        .model
        .meeting_timer
        .as_ref()
        .filter(|timer| timer.status == calling::TimerStatus::InProgress);
    let meeting_timer_second =
        active_timer.map(|timer| timer.remaining_ms(now_ms).div_euclid(1000));
    let meeting_timer_overtime = active_timer.is_some_and(|timer| timer.remaining_ms(now_ms) <= 0);
    let has_recent_reactions = call.model.reactions.iter().any(|chip| {
        now.saturating_duration_since(chip.since) <= super::model::REACTION_SHOWN + TIMER_REFRESH
    });
    let caption_shown = call.model.view.caption_height.shown();
    let has_recent_captions = call
        .model
        .caption_lines
        .iter()
        .any(|line| now.saturating_duration_since(line.at) <= caption_shown + TIMER_REFRESH);
    let has_recent_bubbles = call.bubbles.iter().any(|bubble| {
        now.saturating_duration_since(bubble.at) <= super::bubbles::BUBBLE_SHOWN + TIMER_REFRESH
    });
    let has_invited_tile = call
        .model
        .tiles
        .iter()
        .any(|tile| tile.state == super::model::TileState::Invited);
    let has_ephemeral_ui = has_recent_reactions
        || has_recent_captions
        || has_invited_tile
        || has_recent_bubbles
        || call.fullscreen.is_some()
        || !matches!(call.model.state, CallState::Connected { .. });
    CallTickSnapshot {
        connected_second,
        stage_keepalive_bucket,
        meeting_timer_second,
        meeting_timer_overtime,
        has_ephemeral_ui,
    }
}

fn live_matches_target(live: &LiveMeeting, target: &MeetingTarget) -> bool {
    if live.thread_id != target.thread_id {
        return false;
    }
    if let (Some(live_msg), Some(target_msg)) = (
        live.message_id
            .as_deref()
            .map(str::trim)
            .filter(|id| !id.is_empty() && *id != "0"),
        target
            .message_id
            .as_deref()
            .map(str::trim)
            .filter(|id| !id.is_empty() && *id != "0"),
    ) && live_msg != target_msg
    {
        return false;
    }
    if let Some(live_org) = live.organizer_id.as_deref()
        && !live_org.eq_ignore_ascii_case(&target.organizer_id)
    {
        return false;
    }
    if let Some(live_tenant) = live.tenant_id.as_deref()
        && !live_tenant.eq_ignore_ascii_case(&target.tenant_id)
    {
        return false;
    }
    true
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::time::{Duration, Instant};

    use std::path::PathBuf;

    use calling::{
        BackgroundChoice, CallCommand, CallControl, CallDiagnostics, CallState, CallUpdate,
        CameraEffects, DeviceChoice, EndKind, EndReason, EngineEvent, HoldState, Reaction,
        RecordingKind, StopScope, VideoQuality, call_channel,
    };
    use gpui_kit::{AppContext as _, Entity, TestAppContext};
    use store::{ChatRecord, MemberRecord, Store};
    use tempfile::TempDir;

    use super::{
        ActiveCall, CallModel, REPORT_FALLBACK, load_camera, load_camera_effects, load_input,
        load_output, load_video_quality,
    };
    use crate::app_state::{AppEvent, AppState, Mode, Selection};
    use crate::call::TransferCandidate;
    use crate::call::background::{BackgroundLibrary, BackgroundPick};
    use crate::call::demo::demo_ring;
    use crate::call::features::room_closed_move;
    use crate::call::model::{BreakoutState, CallKind};
    use crate::call::{CaptionPosition, CaptionSize, RecordAction, SpeakerLevel, ViewSettings};
    use crate::data::Person;
    use chatsvc::sounds::CallTone;

    fn app_with_call(cx: &mut TestAppContext) -> Entity<AppState> {
        cx.update(gpui_kit::init);
        let store = Arc::new(Store::open_in_memory().unwrap());
        let app = cx.update(|cx| cx.new(|_| AppState::new(store, Mode::default())));
        let (handle, _control) = call_channel();
        cx.update(|cx| {
            app.update(cx, |state, _| {
                state.call = Some(ActiveCall::new(
                    7,
                    CallModel::test(),
                    handle.commands,
                    None,
                    handle.video,
                ));
            })
        });
        app
    }

    #[gpui_kit::test]
    fn quitting_in_a_call_hangs_it_up(cx: &mut TestAppContext) {
        let (app, mut control) = app_with_commands(cx, live_meeting(false), None);
        cx.update(|cx| {
            app.update(cx, |state, cx| {
                assert!(state.in_call());
                state.hang_up_all(cx);
            })
        });
        assert_eq!(control.try_recv_command(), Some(CallCommand::Hangup));
    }

    #[gpui_kit::test]
    fn hanging_up_to_quit_drops_a_pending_room_move(cx: &mut TestAppContext) {
        let (app, mut control) = app_with_commands(cx, live_meeting(false), None);
        cx.update(|cx| {
            app.update(cx, |state, cx| {
                state.call.as_mut().unwrap().meeting_target = Some(main_target());
                state.apply_call_update(7, CallUpdate::BreakoutMove(room_move(false)), cx);
                state.hang_up_all(cx);
                assert!(state.call.as_ref().unwrap().pending_move.is_none());
            })
        });
        assert_eq!(control.try_recv_command(), Some(CallCommand::Hangup));
    }

    fn app_with_commands(
        cx: &mut TestAppContext,
        model: CallModel,
        conversation_id: Option<&str>,
    ) -> (Entity<AppState>, CallControl) {
        cx.update(gpui_kit::init);
        let store = Arc::new(Store::open_in_memory().unwrap());
        let app = cx.update(|cx| cx.new(|_| AppState::new(store, Mode::default())));
        let (handle, control) = call_channel();
        let conversation_id = conversation_id.map(str::to_owned);
        cx.update(|cx| {
            app.update(cx, |state, _| {
                state.call = Some(ActiveCall::new(
                    7,
                    model,
                    handle.commands,
                    conversation_id,
                    handle.video,
                ));
            })
        });
        (app, control)
    }

    fn live_meeting(can_end: bool) -> CallModel {
        let mut model = CallModel::meeting("Standup", can_end);
        model.apply(CallUpdate::State(CallState::Connected {
            since: Instant::now(),
        }));
        model.apply(CallUpdate::OwnIdentity {
            mri: "8:orgid:me".into(),
        });
        model
    }

    #[gpui_kit::test]
    fn an_app_learns_about_the_running_meeting_of_its_chat_only(cx: &mut TestAppContext) {
        const CHAT: &str = "19:meeting_standup@thread.v2";
        let (app, _control) = app_with_commands(cx, live_meeting(false), Some(CHAT));
        app.update(cx, |state, _| {
            let call = state.call.as_mut().unwrap();
            call.meeting_target = Some(calling::MeetingTarget {
                thread_id: CHAT.into(),
                message_id: None,
                tenant_id: "tenant-1".into(),
                organizer_id: "ada".into(),
                meeting_data: None,
            });
            call.explicit_join_url = Some("https://example.com/join".into());
            assert_eq!(state.meeting_for_apps("19:other@thread.v2"), None);
            let told = state.meeting_for_apps(CHAT).unwrap();
            assert_eq!(told["conversation"]["id"], CHAT);
            assert_eq!(told["organizer"]["id"], "ada");
            assert_eq!(told["organizer"]["tenantId"], "tenant-1");
            assert_eq!(told["details"]["title"], "Standup");
            assert_eq!(told["details"]["joinUrl"], "https://example.com/join");
            assert!(told["details"].get("scheduledStartTime").is_none());
        });
    }

    #[gpui_kit::test]
    fn the_command_turns_things_off_and_never_on(cx: &mut TestAppContext) {
        use calling::MuteCommand;

        let (app, mut control) = app_with_commands(cx, live_meeting(false), None);
        app.update(cx, |state, cx| {
            state.apply_call_update(7, CallUpdate::Muted(false), cx);
            assert!(!state.call_summary().unwrap().muted);
            let mute = super::super::summary::QuietChange {
                mute: true,
                ..Default::default()
            };
            let both = super::super::summary::QuietChange {
                camera_off: true,
                ..mute.clone()
            };
            assert!(state.quiet_call(both, cx).unwrap().muted);
            assert_eq!(
                control.try_recv_command(),
                Some(CallCommand::Mute(MuteCommand::Mute))
            );
            assert!(control.try_recv_command().is_none(), "the camera was off");
            state.apply_call_update(7, CallUpdate::Muted(true), cx);
            assert!(state.quiet_call(mute, cx).unwrap().muted);
            assert_eq!(
                control.try_recv_command(),
                Some(CallCommand::Mute(MuteCommand::Mute)),
                "an unmute may still be on its way"
            );
        });
    }

    #[gpui_kit::test]
    fn the_mute_button_does_what_it_shows(cx: &mut TestAppContext) {
        use calling::MuteCommand;

        let (app, mut control) = app_with_commands(cx, live_meeting(false), None);
        app.update(cx, |state, cx| {
            for (shown, sent) in [(false, MuteCommand::Mute), (true, MuteCommand::Unmute)] {
                state.apply_call_update(7, CallUpdate::Muted(shown), cx);
                state.toggle_call_mute(cx);
                assert_eq!(control.try_recv_command(), Some(CallCommand::Mute(sent)));
            }
        });
    }

    #[gpui_kit::test]
    fn everybody_is_told_who_started_a_recording(cx: &mut TestAppContext) {
        let _lock = app_base::ui_locale::locale_test_lock();
        app_base::ui_locale::apply_locale("en");
        let (app, _control) = app_with_commands(cx, live_meeting(false), None);
        app.update(cx, |state, cx| {
            let model = &mut state.call.as_mut().unwrap().model;
            model.own_mri = Some("8:orgid:me".into());
            let mut tell = |recording, by: Option<&str>| {
                let start = calling::recording::CaptureStart {
                    recording,
                    transcription: true,
                    by: by.map(str::to_owned),
                };
                state.apply_call_update(7, CallUpdate::CaptureStarted(start), cx);
                let notice = state.notice.as_ref().unwrap();
                (notice.text.clone(), notice.action.is_some())
            };
            assert_eq!(
                tell(true, Some("8:orgid:me")),
                (
                    "Started by you. Let everyone know they're being recorded and transcribed."
                        .into(),
                    false
                )
            );
            assert_eq!(
                tell(false, None),
                (
                    "By attending this meeting, you consent to being transcribed.".into(),
                    true
                )
            );
        });
    }

    #[gpui_kit::test]
    fn a_notice_about_the_mute_offers_to_unmute(cx: &mut TestAppContext) {
        use calling::MuteCommand;
        use calling::notices::{MUTED_BY_SOMEONE_NOTICE, SPEAKING_WHILE_MUTED_NOTICE};

        let (app, mut control) = app_with_commands(cx, live_meeting(false), None);
        app.update(cx, |state, cx| {
            state.apply_call_update(7, CallUpdate::Muted(false), cx);
            let speaking = CallUpdate::Notice(SPEAKING_WHILE_MUTED_NOTICE.into());
            state.apply_call_update(7, speaking.clone(), cx);
            assert!(state.notice.is_none(), "unmuted in the meantime");
            state.apply_call_update(7, CallUpdate::Muted(true), cx);
            for notice in [CallUpdate::Notice(MUTED_BY_SOMEONE_NOTICE.into()), speaking] {
                state.apply_call_update(7, notice, cx);
                let action = state.notice.as_ref().unwrap().action.clone().unwrap();
                (action.run)(state, cx);
                assert_eq!(
                    control.try_recv_command(),
                    Some(CallCommand::Mute(MuteCommand::Unmute))
                );
            }
        });
    }

    #[gpui_kit::test]
    fn system_mic_waits_for_parked_meeting_media_to_resume(cx: &mut TestAppContext) {
        use calling::MuteCommand;

        let (app, mut first) = app_with_commands(cx, live_meeting(false), None);
        let (handle, mut second) = call_channel();
        app.update(cx, |state, cx| {
            state.apply_call_update(7, CallUpdate::Muted(false), cx);
            state.apply_system_mic(true, true);
            assert_eq!(
                first.try_recv_command(),
                Some(CallCommand::Mute(MuteCommand::Mute))
            );
            state.apply_call_update(7, CallUpdate::Muted(true), cx);
            state.apply_call_update(7, CallUpdate::Hold(HoldState::Local), cx);
            state.park_meeting();
            state.call = Some(ActiveCall::new(
                8,
                live_meeting(false),
                handle.commands,
                None,
                handle.video,
            ));
            state.apply_system_mic(false, true);
            assert_eq!(second.try_recv_command(), None);
            state.resume_meeting(7, cx);
            assert_eq!(second.try_recv_command(), Some(CallCommand::HoldForSwitch));
            state.apply_call_update(8, CallUpdate::Hold(HoldState::Local), cx);
            state.apply_call_update(8, CallUpdate::HeldForSwitch, cx);
            assert_eq!(first.try_recv_command(), Some(CallCommand::Hold(false)));
            assert_eq!(first.try_recv_command(), None);
            state.apply_call_update(7, CallUpdate::Hold(HoldState::Active), cx);
            assert_eq!(
                first.try_recv_command(),
                Some(CallCommand::Mute(MuteCommand::Unmute))
            );
        });
    }

    #[gpui_kit::test]
    fn pictures_right_after_others_follow_a_moment_later(cx: &mut TestAppContext) {
        let app = app_with_call(cx);
        let publish = |name: &str, cx: &mut TestAppContext| {
            cx.update(|cx| {
                app.update(cx, |state, cx| {
                    let hub = state.call.as_ref().unwrap().video.clone();
                    let key = calling::VideoKey::Person(name.into());
                    hub.publish(key, calling::VideoPicture::solid(4, 4, 10, 20, 30));
                    state.apply_call_update(7, CallUpdate::VideoReady, cx);
                })
            })
        };
        let shown = |name: &str, cx: &mut TestAppContext| {
            let key = calling::VideoKey::Person(name.into());
            app.read_with(cx, |state, _| {
                let call = state.call.as_ref().unwrap();
                call.pictures.live(&key, Instant::now()).is_some()
            })
        };
        publish("a", cx);
        assert!(shown("a", cx));
        app.update(cx, |state, _| {
            // Far enough ahead that a slow test machine still finds the second one early.
            state.call.as_mut().unwrap().pictures_taken =
                Some(Instant::now() + Duration::from_secs(60));
        });
        publish("b", cx);
        publish("c", cx);
        assert!(!shown("b", cx) && !shown("c", cx));
        cx.executor().advance_clock(Duration::from_millis(16));
        cx.run_until_parked();
        assert!(shown("b", cx) && shown("c", cx));
        assert!(!app.read_with(cx, |state, _| state.call.as_ref().unwrap().pictures_waiting));
    }

    #[gpui_kit::test]
    fn high_rate_updates_do_not_emit_call_events(cx: &mut TestAppContext) {
        let app = app_with_call(cx);
        let emitted = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let counter = emitted.clone();
        cx.update(|cx| {
            cx.subscribe(&app, move |_, event: &AppEvent, _| {
                if matches!(event, AppEvent::Call) {
                    counter.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                }
            })
            .detach();
            app.update(cx, |state, cx| {
                state.apply_call_update(7, CallUpdate::VideoReady, cx);
                state.apply_call_update(
                    7,
                    CallUpdate::Levels {
                        local: 0.5,
                        remote: 0.5,
                    },
                    cx,
                );
                state.apply_call_update(
                    7,
                    CallUpdate::Stats {
                        inbound_packets: 1,
                        outbound_packets: 1,
                    },
                    cx,
                );
            });
        });
        assert_eq!(emitted.load(std::sync::atomic::Ordering::SeqCst), 0);
        assert!(cx.update(|cx| app.read(cx).call.as_ref().unwrap().model.remote_speaking));
        cx.update(|cx| {
            app.update(cx, |state, cx| {
                state.apply_call_update(7, CallUpdate::Muted(true), cx)
            })
        });
        assert_eq!(emitted.load(std::sync::atomic::Ordering::SeqCst), 1);
    }

    #[gpui_kit::test]
    fn a_camera_the_peer_stops_leaves_the_tile_at_once(cx: &mut TestAppContext) {
        let app = app_with_call(cx);
        let key = calling::VideoKey::Person("8:orgid:peer".into());
        let shown = |app: &Entity<AppState>, cx: &mut TestAppContext| {
            cx.update(|cx| {
                app.read(cx)
                    .call
                    .as_ref()
                    .unwrap()
                    .pictures
                    .live(&key, Instant::now())
                    .is_some()
            })
        };
        cx.update(|cx| {
            app.update(cx, |state, cx| {
                let hub = state.call.as_ref().unwrap().video.clone();
                hub.publish(key.clone(), calling::VideoPicture::solid(4, 4, 10, 20, 30));
                state.apply_call_update(7, CallUpdate::VideoReady, cx);
            })
        });
        assert!(shown(&app, cx));
        cx.update(|cx| {
            app.update(cx, |state, cx| {
                state.apply_call_update(7, CallUpdate::VideoStopped(key.clone()), cx)
            })
        });
        assert!(!shown(&app, cx));
    }

    #[gpui_kit::test]
    fn pausing_the_share_asks_the_call_and_shows_what_it_answers(cx: &mut TestAppContext) {
        let (app, mut control) = app_with_commands(cx, live_meeting(false), None);
        let paused = |cx: &mut TestAppContext| {
            cx.update(|cx| app.read(cx).call.as_ref().unwrap().model.share_paused)
        };
        cx.update(|cx| app.update(cx, |state, cx| state.pause_call_share(true, cx)));
        assert_eq!(
            control.try_recv_command(),
            Some(CallCommand::PauseShare(true))
        );
        assert!(!paused(cx), "only once the call says so");
        cx.update(|cx| {
            app.update(cx, |state, cx| {
                state.apply_call_update(7, CallUpdate::SharePaused(true), cx)
            })
        });
        assert!(paused(cx));
    }

    #[gpui_kit::test]
    fn the_computer_sound_switch_is_remembered_and_sent_to_the_call(cx: &mut TestAppContext) {
        let (app, mut control) = app_with_commands(cx, live_meeting(false), None);
        let store = cx.update(|cx| app.read(cx).store.clone());
        assert!(!cx.update(|cx| app.read(cx).call_share_sound));
        cx.update(|cx| app.update(cx, |state, cx| state.set_call_share_sound(true, cx)));
        assert_eq!(
            control.try_recv_command(),
            Some(CallCommand::SetShareSound(true))
        );
        let reopened = cx.update(|cx| cx.new(|_| AppState::new(store.clone(), Mode::default())));
        assert!(cx.update(|cx| reopened.read(cx).call_share_sound));
        cx.update(|cx| app.update(cx, |state, cx| state.set_call_share_sound(false, cx)));
        let reopened = cx.update(|cx| cx.new(|_| AppState::new(store.clone(), Mode::default())));
        assert!(!cx.update(|cx| reopened.read(cx).call_share_sound));
    }

    #[gpui_kit::test]
    fn the_speaker_volume_goes_to_the_call(cx: &mut TestAppContext) {
        let (app, mut control) = app_with_commands(cx, live_meeting(false), None);
        cx.update(|cx| {
            app.update(cx, |state, cx| {
                state.set_call_speaker(SpeakerLevel::at(40), cx);
                state.toggle_call_speaker(cx);
            })
        });
        for heard in [40, 0] {
            assert_eq!(
                control.try_recv_command(),
                Some(CallCommand::SetSpeakerVolume(heard))
            );
        }
    }

    #[gpui_kit::test]
    fn in_call_device_picks_are_saved_including_system_default(cx: &mut TestAppContext) {
        let (app, mut control) = app_with_commands(cx, live_meeting(false), None);
        let store = cx.update(|cx| app.read(cx).store.clone());
        assert_eq!(load_input(&store), DeviceChoice::SystemDefault);
        cx.update(|cx| {
            app.update(cx, |state, cx| {
                state.select_call_input(DeviceChoice::Device("headset-mic".into()), cx);
                state.select_call_output(DeviceChoice::Device("headset".into()), cx);
            })
        });
        assert_eq!(
            load_input(&store),
            DeviceChoice::Device("headset-mic".into())
        );
        assert_eq!(load_output(&store), DeviceChoice::Device("headset".into()));
        assert_eq!(
            control.try_recv_command(),
            Some(CallCommand::SelectInput(DeviceChoice::Device(
                "headset-mic".into()
            )))
        );
        cx.update(|cx| {
            app.update(cx, |state, cx| {
                state.select_call_input(DeviceChoice::SystemDefault, cx)
            })
        });
        assert_eq!(load_input(&store), DeviceChoice::SystemDefault);
        let reopened = cx.update(|cx| cx.new(|_| AppState::new(store.clone(), Mode::default())));
        assert_eq!(
            cx.update(|cx| reopened.read(cx).call_output.clone()),
            DeviceChoice::Device("headset".into())
        );
    }

    fn app_with_report(cx: &mut TestAppContext) -> (Entity<AppState>, CallControl, TempDir) {
        cx.update(gpui_kit::init);
        let store = Arc::new(Store::open_in_memory().unwrap());
        let app = cx.update(|cx| cx.new(|_| AppState::new(store, Mode::default())));
        let directory = TempDir::new().unwrap();
        let (handle, control) = call_channel();
        cx.update(|cx| {
            app.update(cx, |state, cx| {
                state.call_report_dir = directory.path().to_path_buf();
                state.begin_call(handle, CallModel::test(), None, cx)
            })
        });
        (app, control, directory)
    }

    fn reports(directory: &TempDir) -> Vec<String> {
        let mut names: Vec<String> = std::fs::read_dir(directory.path())
            .map(|entries| {
                entries
                    .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
                    .filter(|name| name.ends_with(".json"))
                    .collect()
            })
            .unwrap_or_default();
        names.sort();
        names
    }

    fn end_call(control: &CallControl) {
        control.send(CallUpdate::State(CallState::Ended {
            reason: EndReason::LocalHangup,
        }));
    }

    fn send_diagnostics(control: &CallControl) {
        control.send(CallUpdate::Diagnostics(Box::default()));
    }

    #[gpui_kit::test]
    fn the_report_is_written_on_diagnostics_while_a_sender_is_still_alive(cx: &mut TestAppContext) {
        let (_app, control, directory) = app_with_report(cx);
        end_call(&control);
        cx.run_until_parked();
        assert!(reports(&directory).is_empty());
        send_diagnostics(&control);
        cx.run_until_parked();
        assert_eq!(reports(&directory).len(), 1);
        drop(control);
    }

    #[gpui_kit::test]
    fn a_written_report_raises_no_notice(cx: &mut TestAppContext) {
        let (app, control, directory) = app_with_report(cx);
        end_call(&control);
        cx.run_until_parked();
        let notices = cx.update(|cx| app.read(cx).notice_count);
        send_diagnostics(&control);
        cx.run_until_parked();
        assert_eq!(reports(&directory).len(), 1);
        assert_eq!(cx.update(|cx| app.read(cx).notice_count), notices);
        let text = cx.update(|cx| {
            app.read(cx)
                .notice
                .as_ref()
                .map(|notice| notice.text.clone())
        });
        assert!(
            !text
                .unwrap_or_default()
                .to_lowercase()
                .contains("report saved")
        );
        drop(control);
    }

    #[gpui_kit::test]
    fn the_report_is_written_ten_seconds_after_the_end_without_diagnostics(
        cx: &mut TestAppContext,
    ) {
        let (_app, control, directory) = app_with_report(cx);
        end_call(&control);
        cx.run_until_parked();
        cx.executor()
            .advance_clock(REPORT_FALLBACK - Duration::from_secs(1));
        cx.run_until_parked();
        assert!(reports(&directory).is_empty());
        cx.executor().advance_clock(Duration::from_secs(1));
        cx.run_until_parked();
        let written = reports(&directory);
        assert_eq!(written.len(), 1);
        let json = std::fs::read_to_string(directory.path().join(&written[0])).unwrap();
        assert!(json.contains("did not arrive within 10 s"));
        drop(control);
    }

    #[gpui_kit::test]
    fn a_finished_report_is_never_written_twice(cx: &mut TestAppContext) {
        let (app, control, directory) = app_with_report(cx);
        end_call(&control);
        send_diagnostics(&control);
        cx.run_until_parked();
        cx.executor().advance_clock(REPORT_FALLBACK * 2);
        cx.run_until_parked();
        send_diagnostics(&control);
        drop(control);
        cx.update(|cx| app.update(cx, |state, _| state.call = None));
        cx.run_until_parked();
        assert_eq!(reports(&directory).len(), 1);
    }

    #[gpui_kit::test]
    fn a_quit_before_the_diagnostics_writes_the_report_at_once(cx: &mut TestAppContext) {
        let (app, control, directory) = app_with_report(cx);
        end_call(&control);
        cx.run_until_parked();
        assert!(reports(&directory).is_empty());
        cx.update(|cx| app.update(cx, |state, _| state.write_call_reports_on_quit()));
        let written = reports(&directory);
        assert_eq!(written.len(), 1);
        let json = std::fs::read_to_string(directory.path().join(&written[0])).unwrap();
        assert!(json.contains("the app quit before they arrived"));
        cx.executor().advance_clock(REPORT_FALLBACK * 2);
        cx.run_until_parked();
        send_diagnostics(&control);
        cx.run_until_parked();
        cx.update(|cx| app.update(cx, |state, _| state.write_call_reports_on_quit()));
        assert_eq!(reports(&directory), written);
        drop(control);
    }

    #[gpui_kit::test]
    fn a_quit_during_the_call_names_the_quit_as_the_end(cx: &mut TestAppContext) {
        let (app, control, directory) = app_with_report(cx);
        control.send(CallUpdate::State(CallState::Connecting));
        cx.run_until_parked();
        cx.update(|cx| app.update(cx, |state, _| state.write_call_reports_on_quit()));
        let written = reports(&directory);
        assert_eq!(written.len(), 1);
        let json = std::fs::read_to_string(directory.path().join(&written[0])).unwrap();
        assert!(json.contains("app quit during the call"));
        assert!(!json.contains("The call stopped unexpectedly"));
        drop(control);
    }

    #[gpui_kit::test]
    fn a_quit_after_the_report_was_written_writes_nothing(cx: &mut TestAppContext) {
        let (app, control, directory) = app_with_report(cx);
        end_call(&control);
        send_diagnostics(&control);
        cx.run_until_parked();
        let written = reports(&directory);
        assert_eq!(written.len(), 1);
        let before = std::fs::read_to_string(directory.path().join(&written[0])).unwrap();
        cx.update(|cx| app.update(cx, |state, _| state.write_call_reports_on_quit()));
        assert_eq!(reports(&directory), written);
        let after = std::fs::read_to_string(directory.path().join(&written[0])).unwrap();
        assert_eq!(after, before);
        drop(control);
    }

    #[gpui_kit::test]
    fn late_diagnostics_after_the_fallback_rewrite_the_same_report(cx: &mut TestAppContext) {
        let (app, control, directory) = app_with_report(cx);
        end_call(&control);
        cx.run_until_parked();
        cx.executor().advance_clock(REPORT_FALLBACK);
        cx.run_until_parked();
        let written = reports(&directory);
        assert_eq!(written.len(), 1);
        let first = std::fs::read_to_string(directory.path().join(&written[0])).unwrap();
        assert!(first.contains("without engine diagnostics"));
        let notices = cx.update(|cx| app.read(cx).notice_count);
        control.send(CallUpdate::Diagnostics(Box::new(CallDiagnostics {
            tls_version: "TLS-late-diagnostics".to_owned(),
            ..CallDiagnostics::default()
        })));
        cx.run_until_parked();
        drop(control);
        cx.update(|cx| app.update(cx, |state, _| state.call = None));
        cx.run_until_parked();
        assert_eq!(reports(&directory), written);
        let rewritten = std::fs::read_to_string(directory.path().join(&written[0])).unwrap();
        assert!(rewritten.contains("TLS-late-diagnostics"));
        assert!(!rewritten.contains("without engine diagnostics"));
        assert_eq!(cx.update(|cx| app.read(cx).notice_count), notices);
    }

    #[gpui_kit::test]
    fn a_report_without_diagnostics_is_dropped_once_its_call_is_gone(cx: &mut TestAppContext) {
        let (app, control, directory) = app_with_report(cx);
        end_call(&control);
        cx.run_until_parked();
        cx.executor().advance_clock(REPORT_FALLBACK);
        cx.run_until_parked();
        assert_eq!(reports(&directory).len(), 1);
        drop(control);
        cx.update(|cx| app.update(cx, |state, _| state.call = None));
        cx.run_until_parked();
        let (handle, next) = call_channel();
        cx.update(|cx| {
            app.update(cx, |state, cx| {
                state.begin_call(handle, CallModel::test(), None, cx)
            })
        });
        assert_eq!(cx.update(|cx| app.read(cx).call_reports.len()), 1);
        drop(next);
    }

    #[gpui_kit::test]
    fn a_report_waits_for_its_diagnostics_until_they_come(cx: &mut TestAppContext) {
        let (app, control, _directory) = app_with_report(cx);
        let waiting = |cx: &mut TestAppContext| {
            cx.update(|cx| app.read(cx).call_reports_awaiting_diagnostics())
        };
        assert!(waiting(cx), "during the call");
        end_call(&control);
        cx.run_until_parked();
        assert!(waiting(cx), "after the end, before the diagnostics");
        send_diagnostics(&control);
        cx.run_until_parked();
        assert!(!waiting(cx));
        drop(control);
    }

    #[gpui_kit::test]
    fn a_report_the_fallback_wrote_does_not_hold_up_a_quit(cx: &mut TestAppContext) {
        let (app, control, _directory) = app_with_report(cx);
        end_call(&control);
        cx.run_until_parked();
        cx.executor().advance_clock(REPORT_FALLBACK);
        cx.run_until_parked();
        assert!(!cx.update(|cx| app.read(cx).call_reports_awaiting_diagnostics()));
        drop(control);
    }

    #[gpui_kit::test]
    fn diagnostics_without_an_end_report_an_unexpected_stop(cx: &mut TestAppContext) {
        let (_app, control, directory) = app_with_report(cx);
        send_diagnostics(&control);
        cx.run_until_parked();
        let written = reports(&directory);
        assert_eq!(written.len(), 1);
        let json = std::fs::read_to_string(directory.path().join(&written[0])).unwrap();
        assert!(json.contains("The call stopped unexpectedly"));
        drop(control);
    }

    #[gpui_kit::test]
    fn a_call_whose_engine_stops_without_an_end_still_gets_a_report(cx: &mut TestAppContext) {
        let (app, control, directory) = app_with_report(cx);
        drop(control);
        cx.update(|cx| app.update(cx, |state, _| state.call = None));
        cx.run_until_parked();
        let written = reports(&directory);
        assert_eq!(written.len(), 1);
        let json = std::fs::read_to_string(directory.path().join(&written[0])).unwrap();
        assert!(json.contains("The call stopped unexpectedly"));
    }

    #[test]
    fn tests_of_this_crate_never_use_the_real_report_folder() {
        assert_ne!(
            super::default_report_directory(),
            crate::call::report::report_directory()
        );
        assert!(super::default_report_directory().starts_with(std::env::temp_dir()));
    }

    #[gpui_kit::test]
    fn every_call_starts_with_the_saved_devices_even_when_they_are_not_present(
        cx: &mut TestAppContext,
    ) {
        cx.update(gpui_kit::init);
        let store = Arc::new(Store::open_in_memory().unwrap());
        let app = cx.update(|cx| cx.new(|_| AppState::new(store.clone(), Mode::default())));
        cx.update(|cx| {
            app.update(cx, |state, cx| {
                state.select_call_input(DeviceChoice::Device("unplugged-mic".into()), cx);
                state.select_call_output(DeviceChoice::Device("headset".into()), cx);
            })
        });
        let (handle, mut control) = call_channel();
        cx.update(|cx| {
            app.update(cx, |state, cx| {
                state.begin_call(handle, CallModel::test(), None, cx)
            })
        });
        let mut commands = Vec::new();
        while let Some(command) = control.try_recv_command() {
            commands.push(command);
        }
        assert!(
            commands.contains(&CallCommand::SelectInput(DeviceChoice::Device(
                "unplugged-mic".into()
            )))
        );
        assert!(
            commands.contains(&CallCommand::SelectOutput(DeviceChoice::Device(
                "headset".into()
            )))
        );
        assert!(commands.contains(&CallCommand::SetVideoQuality(VideoQuality::Auto)));
        assert!(commands.contains(&CallCommand::SetBackground(BackgroundChoice::None)));
        assert_eq!(
            load_input(&store),
            DeviceChoice::Device("unplugged-mic".into())
        );
    }

    #[gpui_kit::test]
    fn an_old_camera_index_is_saved_as_the_stable_key_once_the_list_is_known(
        cx: &mut TestAppContext,
    ) {
        let (app, _control) = app_with_commands(cx, live_meeting(false), None);
        let store = cx.update(|cx| app.read(cx).store.clone());
        cx.update(|cx| {
            app.update(cx, |state, cx| {
                state.select_call_camera(DeviceChoice::Device("1".into()), cx)
            })
        });
        let cameras = [
            calling::CameraDevice {
                key: "BUILT-IN-UID".into(),
                name: "Built-in".into(),
                dshow_alias: None,
            },
            calling::CameraDevice {
                key: "OBS-UID".into(),
                name: "OBS Virtual Camera".into(),
                dshow_alias: None,
            },
        ];
        let migrated = cx.update(|cx| app.update(cx, |state, _| state.adopt_camera_list(&cameras)));
        assert_eq!(migrated, Some(DeviceChoice::Device("OBS-UID".into())));
        assert_eq!(load_camera(&store), DeviceChoice::Device("OBS-UID".into()));
        assert_eq!(
            cx.update(|cx| app.read(cx).call_camera.clone()),
            DeviceChoice::Device("OBS-UID".into())
        );
        let again = cx.update(|cx| app.update(cx, |state, _| state.adopt_camera_list(&cameras)));
        assert_eq!(again, None, "the migration runs once");
    }

    #[gpui_kit::test]
    fn the_camera_pick_is_remembered_and_the_next_call_starts_with_it(cx: &mut TestAppContext) {
        let (app, _control) = app_with_commands(cx, live_meeting(false), None);
        let store = cx.update(|cx| app.read(cx).store.clone());
        assert_eq!(load_camera(&store), DeviceChoice::SystemDefault);
        cx.update(|cx| {
            app.update(cx, |state, cx| {
                state.select_call_camera(DeviceChoice::Device("cam-2".into()), cx)
            })
        });
        assert_eq!(load_camera(&store), DeviceChoice::Device("cam-2".into()));
        let reopened = cx.update(|cx| cx.new(|_| AppState::new(store.clone(), Mode::default())));
        assert_eq!(
            cx.update(|cx| reopened.read(cx).call_camera.clone()),
            DeviceChoice::Device("cam-2".into())
        );
        cx.update(|cx| {
            app.update(cx, |state, cx| {
                state.select_call_camera(DeviceChoice::SystemDefault, cx)
            })
        });
        assert_eq!(load_camera(&store), DeviceChoice::SystemDefault);
    }

    #[gpui_kit::test]
    fn the_camera_effects_are_remembered_and_sent_to_the_call(cx: &mut TestAppContext) {
        let (app, mut control) = app_with_commands(cx, live_meeting(false), None);
        let store = cx.update(|cx| app.read(cx).store.clone());
        assert_eq!(load_camera_effects(&store), CameraEffects::default());
        let effects = CameraEffects {
            mirror: false,
            auto_framing: true,
            soft_focus: true,
            soft_focus_strength: 75,
            ..CameraEffects::default()
        };
        cx.update(|cx| app.update(cx, |state, cx| state.set_call_effects(effects, cx)));
        assert_eq!(
            control.try_recv_command(),
            Some(CallCommand::SetCameraEffects(effects))
        );
        assert_eq!(load_camera_effects(&store), effects);
        let reopened = cx.update(|cx| cx.new(|_| AppState::new(store.clone(), Mode::default())));
        assert_eq!(cx.update(|cx| reopened.read(cx).call_effects), effects);
    }

    #[gpui_kit::test]
    fn the_video_quality_is_remembered_and_sent_to_the_call(cx: &mut TestAppContext) {
        let (app, mut control) = app_with_commands(cx, live_meeting(false), None);
        let store = cx.update(|cx| app.read(cx).store.clone());
        assert_eq!(load_video_quality(&store), VideoQuality::Auto);
        cx.update(|cx| {
            app.update(cx, |state, cx| {
                state.set_call_video_quality(VideoQuality::P1080, cx)
            })
        });
        assert_eq!(
            control.try_recv_command(),
            Some(CallCommand::SetVideoQuality(VideoQuality::P1080))
        );
        assert_eq!(load_video_quality(&store), VideoQuality::P1080);
        let reopened = cx.update(|cx| cx.new(|_| AppState::new(store.clone(), Mode::default())));
        assert_eq!(
            cx.update(|cx| reopened.read(cx).call_video_quality),
            VideoQuality::P1080
        );
    }

    #[gpui_kit::test]
    fn hands_and_reactions_become_call_commands_and_lowering_needs_the_organizer(
        cx: &mut TestAppContext,
    ) {
        let (app, mut control) = app_with_commands(cx, live_meeting(false), None);
        cx.update(|cx| {
            app.update(cx, |state, cx| {
                state.toggle_call_hand(cx);
                state.send_call_reaction(Reaction::Heart, cx);
                state.lower_call_hand("8:orgid:a".into(), cx);
                state.lower_all_call_hands(cx);
            })
        });
        assert_eq!(
            control.try_recv_command(),
            Some(CallCommand::RaiseHand(None))
        );
        assert_eq!(
            control.try_recv_command(),
            Some(CallCommand::SendReaction(Reaction::Heart, None))
        );
        assert_eq!(control.try_recv_command(), None);
        let (organizer, mut organizer_control) = app_with_commands(cx, live_meeting(true), None);
        cx.update(|cx| {
            organizer.update(cx, |state, cx| {
                state.apply_call_update(
                    7,
                    CallUpdate::Roster(vec![calling::RosterEntry {
                        mri: "8:orgid:a".into(),
                        display_name: "Ana".into(),
                        muted: false,
                        in_lobby: false,
                        has_video: false,
                        sharing: false,
                        hand: Some(calling::RaisedHand {
                            state_id: "s".into(),
                            rank: 1,
                        }),
                        spotlight: None,
                        organizer: false,
                        ..Default::default()
                    }]),
                    cx,
                );
                state.lower_call_hand("8:orgid:a".into(), cx);
                state.lower_all_call_hands(cx);
            })
        });
        assert_eq!(
            organizer_control.try_recv_command(),
            Some(CallCommand::LowerHand {
                mri: "8:orgid:a".into()
            })
        );
        assert_eq!(
            organizer_control.try_recv_command(),
            Some(CallCommand::LowerAllHands)
        );
    }

    #[gpui_kit::test]
    fn together_mode_calls_its_bot_and_goes_back_when_it_cannot_come(cx: &mut TestAppContext) {
        use calling::together::{TOGETHER_BOT_MRI, TogetherNews};

        use crate::call::CallLayout;
        use crate::call::together::SCENES;

        let (app, mut control) = app_with_commands(cx, live_meeting(true), None);
        let update =
            |cx: &mut TestAppContext,
             change: &dyn Fn(&mut AppState, &mut gpui_kit::Context<AppState>)| {
                cx.update(|cx| {
                    app.update(cx, |state, cx| {
                        change(state, cx);
                        state.call.as_ref().unwrap().model.effective_layout()
                    })
                })
            };
        let bot = |for_all: Option<&str>| {
            CallUpdate::Roster(vec![calling::RosterEntry {
                mri: TOGETHER_BOT_MRI.into(),
                together_for_all: for_all.map(str::to_owned),
                ..Default::default()
            }])
        };
        let shown = update(cx, &|state, cx| {
            state.set_call_layout(CallLayout::Together, cx)
        });
        assert_eq!(shown, CallLayout::Together);
        assert!(matches!(
            control.try_recv_command(),
            Some(CallCommand::Invite { callees, .. }) if callees[0].mri == TOGETHER_BOT_MRI
        ));
        let failed = CallUpdate::InviteFailed(vec![TOGETHER_BOT_MRI.into()]);
        let shown = update(cx, &|state, cx| {
            state.apply_call_update(7, failed.clone(), cx)
        });
        assert_eq!(shown, CallLayout::Gallery);

        update(cx, &|state, cx| {
            state.set_call_layout(CallLayout::Together, cx);
            state.choose_together_scene(&SCENES[1]);
            state.set_together_for_all(true);
        });
        assert!(matches!(
            control.try_recv_command(),
            Some(CallCommand::Invite { .. })
        ));
        assert_eq!(control.try_recv_command(), None, "the bot is not here yet");
        update(cx, &|state, cx| {
            state.apply_call_update(7, bot(None), cx);
            state.choose_together_scene(&SCENES[1]);
            state.set_together_for_all(true);
        });
        assert_eq!(
            control.try_recv_command(),
            Some(CallCommand::ChooseTogetherScene(SCENES[1].url()))
        );
        assert_eq!(
            control.try_recv_command(),
            Some(CallCommand::TogetherForAll(true))
        );
        update(cx, &|state, cx| {
            let scene = TogetherNews::Scene {
                id: SCENES[1].id.into(),
                by: None,
            };
            state.apply_call_update(7, CallUpdate::TogetherScene(scene), cx);
            let together = &state.call.as_ref().unwrap().model.together;
            assert_eq!(together.scene.as_deref(), Some(SCENES[1].id));
        });
        let shown = update(cx, &|state, cx| {
            state.set_call_layout(CallLayout::Speaker, cx)
        });
        assert_eq!(shown, CallLayout::Speaker);
        let shown = update(cx, &|state, cx| {
            state.apply_call_update(7, bot(Some("8:orgid:a")), cx)
        });
        assert_eq!(shown, CallLayout::Together);
    }

    #[gpui_kit::test]
    fn a_room_close_by_is_invited_with_its_code(cx: &mut TestAppContext) {
        use calling::nearby_rooms::NearbyRoom;

        use crate::call::model::PendingRoom;

        let (app, mut control) = app_with_commands(cx, live_meeting(true), None);
        let room = PendingRoom {
            address: "room@example.com".into(),
            name: "Room".into(),
            nearby: Some(NearbyRoom {
                user_id: "room-1".into(),
                code: Some(4660),
                signal: -48,
                beside: true,
            }),
        };
        app.update(cx, |state, cx| {
            let call = state.call.as_mut().unwrap();
            call.model.state = calling::CallState::Connected {
                since: Instant::now(),
            };
            state.invite_room_to_call(7, room, cx);
        });
        cx.run_until_parked();
        let Some(CallCommand::Invite {
            callees, room_code, ..
        }) = control.try_recv_command()
        else {
            panic!("the room is invited");
        };
        assert_eq!(callees[0].mri, "8:orgid:room-1");
        assert_eq!(room_code, Some(4660));
    }

    #[gpui_kit::test]
    fn each_try_of_together_mode_waits_its_own_time_for_the_bot(cx: &mut TestAppContext) {
        use crate::call::CallLayout;

        let (app, _control) = app_with_commands(cx, live_meeting(true), None);
        let choose = |cx: &mut TestAppContext, layout| {
            cx.update(|cx| app.update(cx, |state, cx| state.set_call_layout(layout, cx)))
        };
        let after = |cx: &mut TestAppContext, seconds| {
            cx.executor().advance_clock(Duration::from_secs(seconds));
            cx.run_until_parked();
            cx.update(|cx| {
                let call = app.read(cx).call.as_ref().unwrap();
                call.model.effective_layout()
            })
        };
        choose(cx, CallLayout::Together);
        after(cx, 30);
        choose(cx, CallLayout::Gallery);
        choose(cx, CallLayout::Together);
        assert_eq!(after(cx, 30), CallLayout::Together);
        assert_eq!(after(cx, 20), CallLayout::Gallery);

        // This bot has no wide picture, so the content makes room for the scene.
        choose(cx, CallLayout::Together);
        app.update(cx, |state, cx| {
            let bot = calling::RosterEntry {
                mri: calling::together::TOGETHER_BOT_MRI.into(),
                ..Default::default()
            };
            state.apply_call_update(7, CallUpdate::Roster(vec![bot]), cx);
            let sharer = Some("8:orgid:a".to_owned());
            state.apply_call_update(7, CallUpdate::ScreenShare(sharer), cx);
        });
        assert_eq!(after(cx, 1), CallLayout::Gallery);
        assert_eq!(after(cx, 50), CallLayout::Together);
    }

    fn guest(mri: &str, name: &str, in_lobby: bool, spotlit: bool) -> calling::RosterEntry {
        calling::RosterEntry {
            mri: mri.into(),
            display_name: name.into(),
            muted: false,
            in_lobby,
            has_video: false,
            sharing: false,
            hand: None,
            spotlight: spotlit.then(|| calling::Spotlight {
                state_id: "sp".into(),
                rank: 1,
            }),
            organizer: false,
            ..Default::default()
        }
    }

    #[gpui_kit::test]
    fn organizer_controls_become_commands_and_attendees_send_nothing(cx: &mut TestAppContext) {
        let (attendee, mut attendee_control) = app_with_commands(cx, live_meeting(false), None);
        cx.update(|cx| {
            attendee.update(cx, |state, cx| {
                state.admit_call_guest("8:orgid:g".into(), cx);
                state.admit_all_call_guests(cx);
                state.deny_call_guest("8:orgid:g".into(), cx);
                state.mute_call_participant("8:orgid:a".into(), cx);
                state.mute_all_call(cx);
                state.remove_call_participant("8:orgid:a".into(), cx);
                state.toggle_call_spotlight("8:orgid:a".into(), cx);
            })
        });
        assert_eq!(attendee_control.try_recv_command(), None);
        let (organizer, mut control) = app_with_commands(cx, live_meeting(true), None);
        cx.update(|cx| {
            organizer.update(cx, |state, cx| {
                state.apply_call_update(
                    7,
                    CallUpdate::Roster(vec![
                        guest("8:orgid:a", "Ana", false, false),
                        guest("8:orgid:g", "Gast", true, false),
                    ]),
                    cx,
                );
                state.admit_call_guest("8:orgid:g".into(), cx);
                state.admit_all_call_guests(cx);
                state.deny_call_guest("8:orgid:g".into(), cx);
                state.mute_call_participant("8:orgid:a".into(), cx);
                state.mute_all_call(cx);
                state.remove_call_participant("8:orgid:a".into(), cx);
                state.toggle_call_spotlight("8:orgid:a".into(), cx);
            })
        });
        assert_eq!(
            control.try_recv_command(),
            Some(CallCommand::Admit {
                mri: "8:orgid:g".into()
            })
        );
        assert_eq!(control.try_recv_command(), Some(CallCommand::AdmitAll));
        assert_eq!(
            control.try_recv_command(),
            Some(CallCommand::Deny {
                mri: "8:orgid:g".into()
            })
        );
        assert_eq!(
            control.try_recv_command(),
            Some(CallCommand::MuteParticipant {
                mri: "8:orgid:a".into()
            })
        );
        assert_eq!(control.try_recv_command(), Some(CallCommand::MuteAll));
        assert_eq!(
            control.try_recv_command(),
            Some(CallCommand::RemoveParticipant {
                mri: "8:orgid:a".into()
            })
        );
        assert_eq!(
            control.try_recv_command(),
            Some(CallCommand::Spotlight {
                mri: "8:orgid:a".into()
            })
        );
    }

    #[gpui_kit::test]
    fn a_presenter_admits_and_denies_but_gets_no_organizer_controls(cx: &mut TestAppContext) {
        let (presenter, mut control) = app_with_commands(cx, live_meeting(false), None);
        cx.update(|cx| {
            presenter.update(cx, |state, cx| {
                state.apply_call_update(
                    7,
                    CallUpdate::Roster(vec![
                        calling::RosterEntry {
                            role: Some(calling::MeetingRole::Presenter),
                            ..guest("8:orgid:me", "Me", false, false)
                        },
                        guest("8:orgid:a", "Ana", false, false),
                        guest("8:orgid:g", "Gast", true, false),
                    ]),
                    cx,
                );
                state.admit_call_guest("8:orgid:g".into(), cx);
                state.admit_all_call_guests(cx);
                state.deny_call_guest("8:orgid:g".into(), cx);
                state.mute_call_participant("8:orgid:a".into(), cx);
                state.mute_all_call(cx);
                state.remove_call_participant("8:orgid:a".into(), cx);
                state.toggle_call_spotlight("8:orgid:a".into(), cx);
            })
        });
        assert_eq!(
            control.try_recv_command(),
            Some(CallCommand::Admit {
                mri: "8:orgid:g".into()
            })
        );
        assert_eq!(control.try_recv_command(), Some(CallCommand::AdmitAll));
        assert_eq!(
            control.try_recv_command(),
            Some(CallCommand::Deny {
                mri: "8:orgid:g".into()
            })
        );
        assert_eq!(control.try_recv_command(), None);
    }

    #[gpui_kit::test]
    fn a_muted_lobby_plays_no_tone_until_it_is_undone(cx: &mut TestAppContext) {
        let (organizer, _control) = app_with_commands(cx, live_meeting(true), None);
        cx.update(|cx| {
            organizer.update(cx, |state, cx| {
                let mut tone_after = |muted, mri: &str| {
                    state.mute_call_lobby(muted, cx);
                    let roster = vec![guest(mri, "Gast", true, false)];
                    state.apply_call_update(7, CallUpdate::Roster(roster), cx);
                    state.call.as_ref().unwrap().lobby_tone_at.is_some()
                };
                assert!(!tone_after(true, "8:orgid:g"));
                assert!(tone_after(false, "8:orgid:h"));
            })
        });
    }

    #[gpui_kit::test]
    fn the_lobby_shortcut_opens_the_people_while_the_notice_is_muted(cx: &mut TestAppContext) {
        let (organizer, _control) = app_with_commands(cx, live_meeting(true), None);
        cx.update(|cx| {
            organizer.update(cx, |state, cx| {
                let roster = vec![guest("8:orgid:g", "Gast", true, false)];
                state.apply_call_update(7, CallUpdate::Roster(roster), cx);
                state.mute_call_lobby(true, cx);
                for _ in 0..2 {
                    state.open_call_lobby_list(cx);
                    let call = state.call.as_ref().unwrap();
                    assert!(call.people_open && !call.lobby_list_open);
                }
                state.mute_call_lobby(false, cx);
                state.open_call_lobby_list(cx);
                assert!(state.call.as_ref().unwrap().lobby_list_open);
            })
        });
    }

    #[gpui_kit::test]
    fn the_lobby_list_closes_when_nobody_waits_any_more(cx: &mut TestAppContext) {
        let (organizer, _control) = app_with_commands(cx, live_meeting(true), None);
        cx.update(|cx| {
            organizer.update(cx, |state, cx| {
                state.apply_call_update(
                    7,
                    CallUpdate::Roster(vec![guest("8:orgid:g", "Gast", true, false)]),
                    cx,
                );
                state.call.as_mut().unwrap().lobby_list_open = true;
                state.apply_call_update(
                    7,
                    CallUpdate::Roster(vec![guest("8:orgid:g", "Gast", false, false)]),
                    cx,
                );
                assert!(!state.call.as_ref().unwrap().lobby_list_open);
            })
        });
    }

    #[gpui_kit::test]
    fn the_spotlight_button_stops_an_existing_spotlight_and_pinning_stays_local(
        cx: &mut TestAppContext,
    ) {
        let (app, mut control) = app_with_commands(cx, live_meeting(true), None);
        cx.update(|cx| {
            app.update(cx, |state, cx| {
                state.apply_call_update(
                    7,
                    CallUpdate::Roster(vec![guest("8:orgid:a", "Ana", false, true)]),
                    cx,
                );
                state.toggle_call_spotlight("8:orgid:a".into(), cx);
                state.toggle_call_pin("8:orgid:a", cx);
                assert_eq!(
                    state.call.as_ref().unwrap().model.pinned.as_deref(),
                    Some("8:orgid:a")
                );
                state.toggle_call_pin("8:orgid:a", cx);
                assert_eq!(state.call.as_ref().unwrap().model.pinned, None);
            })
        });
        assert_eq!(
            control.try_recv_command(),
            Some(CallCommand::StopSpotlight {
                mri: "8:orgid:a".into()
            })
        );
        // Pinning only changes the size the own client receives.
        while let Some(command) = control.try_recv_command() {
            assert!(
                matches!(command, CallCommand::SetVideoWants(_)),
                "{command:?}"
            );
        }
    }

    #[gpui_kit::test]
    fn captions_toggle_between_on_and_off_but_not_in_a_test_call(cx: &mut TestAppContext) {
        let (app, mut control) = app_with_commands(cx, live_meeting(false), None);
        cx.update(|cx| {
            app.update(cx, |state, cx| {
                state.toggle_call_captions(cx);
                state.apply_call_update(7, CallUpdate::Captions(calling::CaptionState::On), cx);
                state.toggle_call_captions(cx);
            })
        });
        assert_eq!(
            control.try_recv_command(),
            Some(CallCommand::SetCaptions(true))
        );
        assert_eq!(
            control.try_recv_command(),
            Some(CallCommand::SetCaptions(false))
        );
        let app = app_with_call(cx);
        cx.update(|cx| app.update(cx, |state, cx| state.toggle_call_captions(cx)));
    }

    #[gpui_kit::test]
    fn captions_in_a_call_follow_the_policy_for_its_kind(cx: &mut TestAppContext) {
        let person = |name: &str| (format!("8:orgid:{name}"), name.to_owned());
        let direct = CallModel::people("Mara", &[person("mara")]);
        let group = CallModel::people("Trip", &[person("mara"), person("jonas")]);
        for (mut model, kind) in [(direct, CallKind::Direct), (group, CallKind::Group)] {
            assert_eq!(model.kind, kind);
            assert!(!model.captions_allowed(), "nobody answered yet");
            model.apply(CallUpdate::State(CallState::Connected {
                since: Instant::now(),
            }));
            let (app, mut control) = app_with_commands(cx, model, None);
            app.update(cx, |state, cx| {
                let policy = |calls, meetings| teams_core::RecordingPolicy {
                    call_captions: calls,
                    meeting_captions: meetings,
                    ..Default::default()
                };
                let set = |state: &mut AppState, policy| {
                    state.call.as_mut().unwrap().model.recording_policy = policy;
                };
                let one_to_one = kind == CallKind::Direct;
                set(state, policy(!one_to_one, one_to_one));
                state.toggle_call_captions(cx);
                state.show_call_transcript(cx);
                state.choose_call_caption_language("de-DE", cx);
                assert_eq!(control.try_recv_command(), None, "{kind:?}");
                assert!(!state.call.as_ref().unwrap().transcript_open);

                set(state, policy(one_to_one, !one_to_one));
                state.toggle_call_captions(cx);
                state.apply_call_update(7, CallUpdate::Captions(calling::CaptionState::On), cx);
                state.choose_call_caption_language("fr-FR", cx);
                state.show_call_transcript(cx);
                assert!(state.call.as_ref().unwrap().transcript_open);
                // The organization can take them away while they run.
                set(state, policy(false, false));
                state.close_call_transcript(cx);
                state.show_call_transcript(cx);
                assert!(state.call.as_ref().unwrap().transcript_open);
                state.toggle_call_captions(cx);
            });
            let sent: Vec<_> = std::iter::from_fn(|| control.try_recv_command()).collect();
            let expected = [
                CallCommand::SetCaptions(true),
                // Picked before there were captions.
                CallCommand::SetCaptionLanguage("de-DE".into()),
                CallCommand::SetCaptionLanguage("fr-FR".into()),
                CallCommand::SetCaptions(false),
            ];
            assert_eq!(sent, expected, "{kind:?}");
        }
    }

    #[gpui_kit::test]
    fn the_background_choice_is_remembered_and_sent_to_the_call(cx: &mut TestAppContext) {
        let (app, mut control) = app_with_commands(cx, live_meeting(false), None);
        let store = cx.update(|cx| app.read(cx).store.clone());
        assert_eq!(
            cx.update(|cx| app.read(cx).call_background.clone()),
            BackgroundPick::None
        );
        cx.update(|cx| {
            app.update(cx, |state, cx| {
                state.set_call_background(BackgroundPick::Blur, cx)
            })
        });
        assert_eq!(
            control.try_recv_command(),
            Some(CallCommand::SetBackground(BackgroundChoice::Blur))
        );
        assert_eq!(
            cx.update(|cx| app.read(cx).call.as_ref().unwrap().model.background.clone()),
            BackgroundPick::Blur
        );
        let reopened = cx.update(|cx| cx.new(|_| AppState::new(store.clone(), Mode::default())));
        assert_eq!(
            cx.update(|cx| reopened.read(cx).call_background.clone()),
            BackgroundPick::Blur
        );
        let picture = PathBuf::from("/pictures/wall.jpg");
        cx.update(|cx| {
            app.update(cx, |state, cx| {
                state.set_call_background(BackgroundPick::Custom(picture.clone()), cx)
            })
        });
        assert_eq!(
            control.try_recv_command(),
            Some(CallCommand::SetBackground(BackgroundChoice::Image(
                picture.clone()
            )))
        );
        let reopened = cx.update(|cx| cx.new(|_| AppState::new(store.clone(), Mode::default())));
        assert_eq!(
            cx.update(|cx| reopened.read(cx).call_background.clone()),
            BackgroundPick::Custom(picture)
        );
        cx.update(|cx| {
            app.update(cx, |state, cx| {
                state.set_call_background(BackgroundPick::None, cx)
            })
        });
        assert_eq!(
            control.try_recv_command(),
            Some(CallCommand::SetBackground(BackgroundChoice::None))
        );
    }

    #[gpui_kit::test]
    fn a_default_image_that_is_not_downloaded_yet_keeps_the_camera_covered(
        cx: &mut TestAppContext,
    ) {
        let (app, mut control) = app_with_commands(cx, live_meeting(false), None);
        cx.update(|cx| {
            app.update(cx, |state, cx| {
                state.set_call_background(BackgroundPick::Default("office_01".into()), cx)
            })
        });
        assert_eq!(
            control.try_recv_command(),
            Some(CallCommand::SetBackground(BackgroundChoice::Pending))
        );
    }

    #[gpui_kit::test]
    fn a_failed_download_notifies_for_a_held_meeting_and_keeps_its_camera_covered(
        cx: &mut TestAppContext,
    ) {
        let (app, mut control) = app_with_commands(cx, live_meeting(false), None);
        cx.update(|cx| {
            app.update(cx, |state, cx| {
                let pick = BackgroundPick::Default("office_01".into());
                state.set_call_background(pick.clone(), cx);
                assert_eq!(
                    control.try_recv_command(),
                    Some(CallCommand::SetBackground(BackgroundChoice::Pending))
                );
                state.held_call = state.call.take();
                state.call_background = BackgroundPick::Blur;
                let notices = state.notice_count;
                state.finish_background_download(
                    BackgroundPick::Default("garden".into()),
                    None,
                    cx,
                );
                assert_eq!(state.notice_count, notices);
                state.finish_background_download(pick, None, cx);
                assert_eq!(state.notice_count, notices + 1);
                assert_eq!(
                    state.notice.as_ref().unwrap().text,
                    app_base::ui_locale::tr(calling::notices::BACKGROUND_IMAGE_FAILED_NOTICE)
                );
                assert_eq!(control.try_recv_command(), None);
            })
        });
    }

    #[gpui_kit::test]
    fn a_failed_catalog_refresh_notifies_once_and_keeps_the_saved_background_covered(
        cx: &mut TestAppContext,
    ) {
        let (app, mut control) = app_with_commands(cx, live_meeting(false), None);
        let directory = TempDir::new().unwrap();
        cx.update(|cx| {
            app.update(cx, |state, cx| {
                state.call_backgrounds = BackgroundLibrary::new(directory.path().to_owned());
                state.call_background = BackgroundPick::from_meta("default:office");
                state.send_background_command(cx);
                assert_eq!(
                    control.try_recv_command(),
                    Some(CallCommand::SetBackground(BackgroundChoice::Pending))
                );
                let notices = state.notice_count;
                assert!(state.call_backgrounds.begin_refresh(&state.call_background));
                state.finish_background_refresh(None, cx);
                assert_eq!(
                    state.notice.as_ref().unwrap().text,
                    app_base::ui_locale::tr(calling::notices::BACKGROUND_IMAGE_FAILED_NOTICE)
                );
                state.dismiss_notice(cx);
                assert!(state.call_backgrounds.begin_refresh(&state.call_background));
                state.finish_background_refresh(None, cx);
                assert_eq!(state.notice_count, notices + 1);
                assert_eq!(control.try_recv_command(), None);
            })
        });
    }

    #[gpui_kit::test]
    fn a_failed_catalog_refresh_does_not_report_a_superseded_background(cx: &mut TestAppContext) {
        let app = app_with_call(cx);
        let directory = TempDir::new().unwrap();
        cx.update(|cx| {
            app.update(cx, |state, cx| {
                state.call_backgrounds = BackgroundLibrary::new(directory.path().to_owned());
                state.call_background = BackgroundPick::from_meta("default:office");
                let notices = state.notice_count;
                assert!(state.call_backgrounds.begin_refresh(&state.call_background));
                state.set_call_background(BackgroundPick::Default("garden".into()), cx);
                state.finish_background_refresh(None, cx);
                assert_eq!(state.notice_count, notices);

                assert!(state.call_backgrounds.begin_refresh(&state.call_background));
                state.set_call_background(BackgroundPick::Blur, cx);
                state.finish_background_refresh(None, cx);
                assert_eq!(state.notice_count, notices);
            })
        });
    }

    #[gpui_kit::test]
    fn attendees_cannot_start_a_recording_and_the_notice_needs_a_consent_request(
        cx: &mut TestAppContext,
    ) {
        let mut attendee_model = live_meeting(false);
        attendee_model.own_role = Some(calling::MeetingRole::Attendee);
        let (attendee, mut attendee_control) = app_with_commands(cx, attendee_model, None);
        cx.update(|cx| {
            attendee.update(cx, |state, cx| {
                state.run_call_record_action(RecordAction::Start(RecordingKind::Video), cx);
                state.accept_recording_notice(cx);
            })
        });
        assert_eq!(attendee_control.try_recv_command(), None);
        let (organizer, mut control) = app_with_commands(cx, live_meeting(true), None);
        cx.update(|cx| {
            organizer.update(cx, |state, cx| {
                state.start_call_recording(RecordingKind::Video, "de-DE", cx);
                state.apply_call_update(7, CallUpdate::Recording(true), cx);
                state.run_call_record_action(RecordAction::Stop(StopScope::Both), cx);
                state.accept_recording_notice(cx);
                state.apply_call_update(7, CallUpdate::ConsentRequired(true), cx);
                state.accept_recording_notice(cx);
            })
        });
        assert_eq!(
            control.try_recv_command(),
            Some(CallCommand::StartRecording {
                kind: RecordingKind::Video,
                title: "Standup".into(),
                language: "de-DE".into()
            })
        );
        assert_eq!(
            control.try_recv_command(),
            Some(CallCommand::StopRecording {
                scope: StopScope::Both
            })
        );
        assert_eq!(
            control.try_recv_command(),
            Some(CallCommand::ConsentToRecording)
        );
        assert_eq!(control.try_recv_command(), None);
    }

    #[gpui_kit::test]
    fn only_the_last_capture_notice_stays(cx: &mut TestAppContext) {
        let (app, _control) = app_with_commands(cx, live_meeting(true), None);
        app.update(cx, |state, cx| {
            for recording in [false, true] {
                let start = calling::recording::CaptureStart {
                    recording,
                    transcription: true,
                    by: None,
                };
                state.tell_capture_started(&start, false, None, cx);
                assert!(state.notice.is_some());
            }
            state.dismiss_notice(cx);
            assert!(state.notice.is_none());
        });
    }

    #[gpui_kit::test]
    fn every_record_action_becomes_its_own_command_for_the_organizer(cx: &mut TestAppContext) {
        let (organizer, mut control) = app_with_commands(cx, live_meeting(true), None);
        cx.update(|cx| {
            organizer.update(cx, |state, cx| {
                state.start_call_recording(RecordingKind::AudioOnly, "de-DE", cx);
                state.start_call_recording(RecordingKind::TranscriptOnly, "fr-FR", cx);
                state.run_call_record_action(RecordAction::Stop(StopScope::RecordingOnly), cx);
                state.run_call_record_action(RecordAction::Stop(StopScope::TranscriptionOnly), cx);
            })
        });
        let title = "Standup".to_owned();
        assert_eq!(
            control.try_recv_command(),
            Some(CallCommand::StartRecording {
                kind: RecordingKind::AudioOnly,
                title: title.clone(),
                language: "de-DE".into()
            })
        );
        assert_eq!(
            control.try_recv_command(),
            Some(CallCommand::StartRecording {
                kind: RecordingKind::TranscriptOnly,
                title,
                language: "fr-FR".into()
            })
        );
        assert_eq!(
            control.try_recv_command(),
            Some(CallCommand::StopRecording {
                scope: StopScope::RecordingOnly
            })
        );
        assert_eq!(
            control.try_recv_command(),
            Some(CallCommand::StopRecording {
                scope: StopScope::TranscriptionOnly
            })
        );
        assert_eq!(control.try_recv_command(), None);
    }

    #[gpui_kit::test]
    fn the_transcript_turns_captions_on_and_excludes_the_chat_panel(cx: &mut TestAppContext) {
        let (app, mut control) = app_with_commands(cx, live_meeting(false), None);
        cx.update(|cx| {
            app.update(cx, |state, cx| {
                state.apply_call_update(
                    7,
                    CallUpdate::MeetingChat("19:meeting_x@thread.v2".into()),
                    cx,
                );
                state.toggle_call_chat(cx);
                state.show_call_transcript(cx);
            })
        });
        let (chat_open, transcript_open) = cx.update(|cx| {
            let call = app.read(cx).call.as_ref().unwrap();
            (call.chat_open, call.transcript_open)
        });
        assert!(!chat_open && transcript_open);
        assert_eq!(
            control.try_recv_command(),
            Some(CallCommand::SetCaptions(true))
        );
        cx.update(|cx| {
            app.update(cx, |state, cx| {
                state.apply_call_update(7, CallUpdate::Captions(calling::CaptionState::On), cx);
                state.show_call_transcript(cx);
                state.toggle_call_chat(cx);
            })
        });
        let (chat_open, transcript_open) = cx.update(|cx| {
            let call = app.read(cx).call.as_ref().unwrap();
            (call.chat_open, call.transcript_open)
        });
        assert!(chat_open && !transcript_open);
        assert_eq!(control.try_recv_command(), None);
    }

    #[gpui_kit::test]
    fn the_language_changes_while_only_the_transcript_runs(cx: &mut TestAppContext) {
        let (app, mut control) = app_with_commands(cx, live_meeting(false), None);
        cx.update(|cx| {
            app.update(cx, |state, cx| {
                state.apply_call_update(7, CallUpdate::Transcribing(true), cx);
                state.apply_call_update(7, CallUpdate::SpokenLanguage("pt-br".into()), cx);
                assert_eq!(state.call_spoken_language(), "pt-BR");
                state.choose_call_caption_language("de-DE", cx);
            })
        });
        assert_eq!(
            control.try_recv_command(),
            Some(CallCommand::SetCaptionLanguage("de-DE".into()))
        );
        assert_eq!(control.try_recv_command(), None);
    }

    fn hear(
        app: &Entity<AppState>,
        cx: &mut TestAppContext,
        detected: &str,
        transcript_is_mine: bool,
    ) -> Option<&'static str> {
        let update = CallUpdate::LanguageDetected {
            detection: calling::LanguageDetection {
                detected: detected.into(),
                current: "fr-fr".into(),
            },
            transcript_is_mine,
        };
        cx.update(|cx| {
            app.update(cx, |state, cx| {
                state.apply_call_update(7, update, cx);
                state.call.as_ref().unwrap().model.heard_language
            })
        })
    }

    #[gpui_kit::test]
    fn a_transcript_in_the_wrong_language_is_told_to_who_can_change_it(cx: &mut TestAppContext) {
        let _locale = app_base::ui_locale::locale_test_lock();
        let (app, mut control) = app_with_commands(cx, live_meeting(false), None);
        assert_eq!(hear(&app, cx, "en", true), None, "nothing is transcribed");
        cx.update(|cx| {
            app.update(cx, |state, cx| {
                state.apply_call_update(7, CallUpdate::Transcribing(true), cx);
                state.choose_call_caption_language("pt-PT", cx);
            })
        });
        let speak = |cx: &mut TestAppContext, tag: &str| {
            let update = CallUpdate::SpokenLanguage(tag.into());
            cx.update(|cx| {
                app.update(cx, |state, cx| {
                    state.apply_call_update(7, update, cx);
                    state.call.as_ref().unwrap().model.heard_language
                })
            })
        };
        assert_eq!(hear(&app, cx, "pt", true), None, "sent before the change");
        speak(cx, "fr-fr");
        assert_eq!(
            hear(&app, cx, "pt", false),
            None,
            "somebody else started it"
        );
        assert_eq!(
            hear(&app, cx, "de", true),
            None,
            "not a language of this user"
        );
        assert_eq!(hear(&app, cx, "pt", true), Some("pt-PT"));
        assert_eq!(hear(&app, cx, "fr", true), None, "the language fits again");
        assert_eq!(hear(&app, cx, "pt", true), Some("pt-PT"));
        assert_eq!(speak(cx, "pt-br"), None, "somebody else changed it");
        speak(cx, "fr-fr");
        assert_eq!(hear(&app, cx, "pt", true), Some("pt-PT"));
        let left = cx.update(|cx| {
            app.update(cx, |state, cx| {
                state.choose_call_caption_language("pt-PT", cx);
                state.call.as_ref().unwrap().model.heard_language
            })
        });
        assert_eq!(left, None);
        while let Some(command) = control.try_recv_command() {
            assert_eq!(command, CallCommand::SetCaptionLanguage("pt-PT".into()));
        }
    }

    #[gpui_kit::test]
    fn the_next_meeting_starts_with_the_language_picked_last(cx: &mut TestAppContext) {
        let _locale = app_base::ui_locale::locale_test_lock();
        let (app, _control) = app_with_commands(cx, live_meeting(true), None);
        cx.update(|cx| {
            app.update(cx, |state, cx| {
                state.start_call_recording(RecordingKind::Video, "pt-BR", cx);
                state.call.as_mut().unwrap().model.caption_language = None;
                assert_eq!(state.call_spoken_language(), "pt-BR");
            })
        });
    }

    #[gpui_kit::test]
    fn a_spoken_language_picked_while_captions_are_off_is_sent_once_they_are_on(
        cx: &mut TestAppContext,
    ) {
        let (app, mut control) = app_with_commands(cx, live_meeting(false), None);
        cx.update(|cx| {
            app.update(cx, |state, cx| {
                state.choose_call_caption_language("de-DE", cx);
                state.apply_call_update(
                    7,
                    CallUpdate::Captions(calling::CaptionState::Starting),
                    cx,
                );
            })
        });
        assert_eq!(
            control.try_recv_command(),
            Some(CallCommand::SetCaptions(true))
        );
        assert_eq!(control.try_recv_command(), None);
        cx.update(|cx| {
            app.update(cx, |state, cx| {
                state.apply_call_update(7, CallUpdate::Captions(calling::CaptionState::On), cx);
                state.choose_call_caption_language("fr-FR", cx);
            })
        });
        assert_eq!(
            control.try_recv_command(),
            Some(CallCommand::SetCaptionLanguage("de-DE".into()))
        );
        assert_eq!(
            control.try_recv_command(),
            Some(CallCommand::SetCaptionLanguage("fr-FR".into()))
        );
        assert_eq!(control.try_recv_command(), None);
    }

    #[gpui_kit::test]
    fn a_dragged_side_panel_width_reaches_the_call_and_is_stored_when_the_drag_ends(
        cx: &mut TestAppContext,
    ) {
        let (app, _control) = app_with_commands(cx, live_meeting(false), None);
        let stored = |cx: &mut TestAppContext| {
            cx.update(|cx| ViewSettings::load(&app.read(cx).store).side_panel_width)
        };
        let set = |cx: &mut TestAppContext, width: f32| {
            cx.update(|cx| app.update(cx, |state, cx| state.set_call_side_panel_width(width, cx)))
        };
        let save = |cx: &mut TestAppContext| {
            cx.update(|cx| app.update(cx, |state, _| state.save_call_side_panel_width()))
        };
        set(cx, 450.4);
        let view = cx.update(|cx| app.read(cx).call.as_ref().unwrap().model.view);
        assert_eq!(view.side_panel_width, 450);
        assert_eq!(stored(cx), 320);
        save(cx);
        assert_eq!(stored(cx), 450);
        set(cx, 100.);
        save(cx);
        assert_eq!(stored(cx), 320);
        set(cx, 512.);
        assert_eq!(stored(cx), 320);
        save(cx);
        assert_eq!(stored(cx), 512);
        assert_eq!(cx.update(|cx| app.read(cx).call_view.side_panel_width), 512);
    }

    #[gpui_kit::test]
    fn a_side_panel_width_dragged_when_the_call_ends_is_still_stored(cx: &mut TestAppContext) {
        let (app, _control) = app_with_commands(cx, live_meeting(false), None);
        cx.update(|cx| {
            app.update(cx, |state, cx| {
                state.set_call_side_panel_width(480., cx);
                state.apply_call_update(
                    7,
                    CallUpdate::State(CallState::Ended {
                        reason: EndReason::LocalHangup,
                    }),
                    cx,
                );
                assert!(state.call.is_none());
            })
        });
        let stored = cx.update(|cx| ViewSettings::load(&app.read(cx).store).side_panel_width);
        assert_eq!(stored, 480);
    }

    #[gpui_kit::test]
    fn caption_size_and_position_are_stored_and_reach_the_call_model(cx: &mut TestAppContext) {
        let (app, _control) = app_with_commands(cx, live_meeting(false), None);
        cx.update(|cx| {
            app.update(cx, |state, cx| {
                state.set_call_caption_size(CaptionSize::Large, cx);
                state.set_call_caption_position(CaptionPosition::Top, cx);
            })
        });
        let (view, stored) = cx.update(|cx| {
            let state = app.read(cx);
            (
                state.call.as_ref().unwrap().model.view,
                ViewSettings::load(&state.store),
            )
        });
        assert_eq!(
            (view.caption_size, view.caption_position),
            (CaptionSize::Large, CaptionPosition::Top)
        );
        assert_eq!(
            (stored.caption_size, stored.caption_position),
            (CaptionSize::Large, CaptionPosition::Top)
        );
    }

    fn live_one_to_one() -> CallModel {
        let mut model = CallModel::people("Bea", &[("8:orgid:bea".into(), "Bea".into())]);
        model.apply(CallUpdate::State(CallState::Connected {
            since: Instant::now(),
        }));
        model
    }

    #[gpui_kit::test]
    fn hold_and_resume_alternate_and_stop_while_the_other_side_holds(cx: &mut TestAppContext) {
        let (app, mut control) = app_with_commands(cx, live_one_to_one(), None);
        cx.update(|cx| {
            app.update(cx, |state, cx| {
                state.toggle_call_hold(cx);
                state.apply_call_update(7, CallUpdate::Hold(HoldState::Local), cx);
                state.toggle_call_hold(cx);
                state.apply_call_update(7, CallUpdate::Hold(HoldState::Remote), cx);
                state.toggle_call_hold(cx);
            })
        });
        assert_eq!(control.try_recv_command(), Some(CallCommand::Hold(true)));
        assert_eq!(control.try_recv_command(), Some(CallCommand::Hold(false)));
        assert_eq!(control.try_recv_command(), None);
        let (meeting, mut meeting_control) = app_with_commands(cx, live_meeting(true), None);
        cx.update(|cx| meeting.update(cx, |state, cx| state.toggle_call_hold(cx)));
        assert_eq!(meeting_control.try_recv_command(), None);
    }

    fn candidate(name: &str) -> TransferCandidate {
        TransferCandidate {
            mri: format!("8:orgid:{name}"),
            name: name.into(),
            user_id: Some(name.into()),
            chat_id: format!("19:{name}"),
        }
    }

    #[gpui_kit::test]
    fn a_blind_transfer_names_the_target(cx: &mut TestAppContext) {
        let (app, mut control) = app_with_commands(cx, live_one_to_one(), None);
        cx.update(|cx| {
            app.update(cx, |state, cx| {
                state.transfer_call_blind(candidate("ana"), cx)
            })
        });
        assert_eq!(
            control.try_recv_command(),
            Some(CallCommand::Transfer {
                target: calling::Callee {
                    mri: "8:orgid:ana".into(),
                    display_name: "ana".into()
                },
                replaces: None
            })
        );
    }

    #[gpui_kit::test]
    fn the_transfer_list_holds_one_to_one_chats_without_the_person_on_the_call(
        cx: &mut TestAppContext,
    ) {
        let app = app_with_chats(cx);
        cx.update(|cx| {
            app.update(cx, |state, cx| {
                let names: Vec<String> = state
                    .transfer_candidates()
                    .into_iter()
                    .map(|candidate| candidate.name)
                    .collect();
                assert_eq!(names, vec!["Bea".to_owned()]);
                let (handle, _control) = call_channel();
                let mut on_the_call =
                    CallModel::people("Bea", &[("8:orgid:bea-id".into(), "Bea".into())]);
                on_the_call.apply(CallUpdate::State(CallState::Connected {
                    since: Instant::now(),
                }));
                state.call = Some(ActiveCall::new(
                    9,
                    on_the_call,
                    handle.commands,
                    None,
                    handle.video,
                ));
                assert!(state.transfer_candidates().is_empty());
                cx.notify();
            })
        });
    }

    fn room_move(returning: bool) -> calling::BreakoutMove {
        calling::BreakoutMove {
            room_name: "Room 1".into(),
            target: calling::MeetingTarget {
                thread_id: "19:meeting_room@thread.v2".into(),
                message_id: None,
                tenant_id: "t".into(),
                organizer_id: "o".into(),
                meeting_data: None,
            },
            returning,
        }
    }

    fn main_target() -> calling::MeetingTarget {
        calling::MeetingTarget {
            thread_id: "19:meeting_main@thread.v2".into(),
            message_id: None,
            tenant_id: "t".into(),
            organizer_id: "o".into(),
            meeting_data: None,
        }
    }

    #[gpui_kit::test]
    fn a_breakout_move_cannot_take_over_a_confirmed_switch(cx: &mut TestAppContext) {
        let (app, mut control) = app_with_commands(cx, live_meeting(false), None);
        cx.update(|cx| {
            app.update(cx, |state, cx| {
                state.meeting_switch = Some(crate::call::meeting_switch::MeetingSwitch::Resume {
                    id: 8,
                    hold_is_ours: true,
                });
                state.apply_call_update(7, CallUpdate::BreakoutMove(room_move(false)), cx);
                assert!(state.call.as_ref().unwrap().pending_move.is_none());
                assert!(state.meeting_switch.is_some());
            })
        });
        assert_eq!(control.try_recv_command(), None);
    }

    #[gpui_kit::test]
    fn being_moved_to_a_room_leaves_the_call_and_remembers_the_way_back(cx: &mut TestAppContext) {
        let (app, mut control) = app_with_commands(cx, live_meeting(false), None);
        cx.update(|cx| {
            app.update(cx, |state, cx| {
                state.call.as_mut().unwrap().meeting_target = Some(main_target());
                state.apply_call_update(7, CallUpdate::BreakoutMove(room_move(false)), cx);
                let pending = state
                    .call
                    .as_ref()
                    .unwrap()
                    .pending_move
                    .clone()
                    .expect("a move is pending");
                assert_eq!(pending.target.thread_id, "19:meeting_room@thread.v2");
                assert_eq!(pending.title, "Room 1");
                let room = pending.breakout.expect("a room");
                assert_eq!(room.main, Some(main_target()));
                assert_eq!(room.main_title, "Standup");
                assert_eq!(
                    state.notice.as_ref().map(|notice| notice.text.as_str()),
                    Some("Moving you to Room 1")
                );
                state.apply_call_update(7, CallUpdate::BreakoutMove(room_move(false)), cx);
            })
        });
        assert_eq!(control.try_recv_command(), Some(CallCommand::Hangup));
        assert_eq!(control.try_recv_command(), None);
    }

    #[gpui_kit::test]
    fn the_return_button_and_a_closed_room_both_lead_back_to_the_main_meeting(
        cx: &mut TestAppContext,
    ) {
        let mut room = live_meeting(false);
        room.breakout = Some(BreakoutState {
            room_name: "Room 1".into(),
            main: Some(main_target()),
            main_title: "Standup".into(),
        });
        let (app, mut control) = app_with_commands(cx, room.clone(), None);
        cx.update(|cx| {
            app.update(cx, |state, cx| {
                state.return_to_main_meeting(cx);
                let pending = state
                    .call
                    .as_ref()
                    .unwrap()
                    .pending_move
                    .clone()
                    .expect("a move is pending");
                assert_eq!(pending.target, main_target());
                assert_eq!(pending.title, "Standup");
                assert!(pending.breakout.is_none());
            })
        });
        assert_eq!(control.try_recv_command(), Some(CallCommand::Hangup));
        let (closed, _control) = app_with_commands(cx, room, None);
        cx.update(|cx| {
            closed.update(cx, |state, _| {
                let call = state.call.as_ref().unwrap();
                let moved = room_closed_move(call, &EndReason::Remote(EndKind::RoomClosed))
                    .expect("goes back");
                assert_eq!(moved.target, main_target());
                assert!(room_closed_move(call, &EndReason::Remote(EndKind::Normal)).is_none());
                assert!(room_closed_move(call, &EndReason::LocalHangup).is_none());
            })
        });
        let (plain, _control) = app_with_commands(cx, live_meeting(false), None);
        cx.update(|cx| {
            plain.update(cx, |state, _| {
                assert!(
                    room_closed_move(
                        state.call.as_ref().unwrap(),
                        &EndReason::Remote(EndKind::RoomClosed)
                    )
                    .is_none()
                )
            })
        });
    }

    #[gpui_kit::test]
    fn the_whiteboard_menu_asks_for_the_board_unless_someone_already_shares_one(
        cx: &mut TestAppContext,
    ) {
        let (app, mut control) = app_with_commands(cx, live_meeting(false), None);
        cx.update(|cx| {
            app.update(cx, |state, cx| {
                state.open_call_whiteboard(cx);
                state.apply_call_update(
                    7,
                    CallUpdate::Whiteboard(Some(calling::ContentShare {
                        session_id: "s".into(),
                        presenter: Some("8:orgid:ana".into()),
                        subject: "Whiteboard".into(),
                        url: Some("https://app.whiteboard.microsoft.com/x".into()),
                        whiteboard: true,
                        app_id: None,
                        pass_through: None,
                    })),
                    cx,
                );
                state.open_call_whiteboard(cx);
            })
        });
        assert_eq!(
            control.try_recv_command(),
            Some(CallCommand::OpenWhiteboard {
                title: "Standup".into()
            })
        );
        assert_eq!(control.try_recv_command(), None);
    }

    #[gpui_kit::test]
    fn a_shared_board_stands_in_the_window_only_where_a_web_page_can(cx: &mut TestAppContext) {
        let (app, _control) = app_with_commands(cx, live_meeting(false), None);
        let share = |url: &str| {
            CallUpdate::Whiteboard(Some(calling::ContentShare {
                session_id: "s".into(),
                presenter: Some("8:orgid:ana".into()),
                subject: "Whiteboard".into(),
                url: Some(url.into()),
                whiteboard: true,
                app_id: None,
                pass_through: Some("{}".into()),
            }))
        };
        let board = "https://app.whiteboard.microsoft.com/meeting?embed=1";
        cx.update(|cx| {
            app.update(cx, |state, cx| {
                state.call.as_mut().unwrap().conversation_id = Some("19:a@thread.v2".into());
                state.apply_call_update(7, share(board), cx);
                assert_eq!(state.shared_board(), None);
                state.web_pages = Some(crate::app_state::WebViewProfile {
                    user_data_folder: Default::default(),
                    os_sso: false,
                });
                let shown = state.shared_board().unwrap();
                assert_eq!(
                    (shown.session_id.as_str(), shown.url.as_str()),
                    ("s", board)
                );
                assert_eq!(shown.pass_through.as_deref(), Some("{}"));
                state.apply_call_update(7, share("https://whiteboard.example.com/x"), cx);
                assert_eq!(state.shared_board(), None, "not a page of Microsoft");
            })
        });
    }

    #[gpui_kit::test]
    fn an_app_goes_on_the_stage_unless_it_or_the_role_does_not_allow_it(cx: &mut TestAppContext) {
        let (app, mut control) = app_with_commands(cx, live_meeting(false), None);
        cx.update(|cx| {
            app.update(cx, |state, cx| {
                state.mode.demo = true;
                state.call.as_mut().unwrap().conversation_id = Some("19:a@thread.v2".into());
                state.refresh_meeting_apps(cx);
                state.open_meeting_app("demo-app-agenda", cx);
                assert_eq!(state.app_for_stage(), None, "not made for the stage");

                state.open_meeting_app("demo-app-polls", cx);
                let polls = state.app_for_stage().unwrap();
                assert_eq!(polls.name, "Polls");
                let role = |state: &mut AppState, role| {
                    state.call.as_mut().unwrap().model.own_role = Some(role);
                };
                role(state, calling::MeetingRole::Attendee);
                assert_eq!(state.app_for_stage(), None);
                state.share_meeting_app(cx);
                role(state, calling::MeetingRole::Presenter);
                state.share_meeting_app(cx);
                let told = std::iter::from_fn(|| control.try_recv_command());
                let told: Vec<_> = told
                    .filter(|command| matches!(command, CallCommand::ShareApp(_)))
                    .collect();
                assert_eq!(told, [CallCommand::ShareApp(polls.clone())]);

                let share = calling::ContentShare {
                    session_id: "s".into(),
                    presenter: None,
                    subject: polls.name.clone(),
                    url: Some(polls.url.clone()),
                    whiteboard: false,
                    app_id: Some(polls.app_id.clone()),
                    pass_through: None,
                };
                state.apply_call_update(7, CallUpdate::OwnBoard(Some(share)), cx);
                assert!(state.is_on_stage(&polls));
                assert_eq!(state.shared_board(), None);
                state.web_pages = Some(crate::app_state::WebViewProfile {
                    user_data_folder: Default::default(),
                    os_sso: false,
                });
                assert!(state.shared_board().unwrap().is_own);
            })
        });
    }

    #[gpui_kit::test]
    async fn the_page_of_an_app_shares_itself_and_learns_how_it_went(cx: &mut TestAppContext) {
        use app_base::task_dialog::sdk::{self, Effect};
        use gpui_kit::{Context, Task};
        use serde_json::{Value, json};

        fn ask(
            state: &mut AppState,
            func: &str,
            args: Value,
            cx: &mut Context<AppState>,
        ) -> Task<Value> {
            let page = sdk::HostContext {
                app_id: "demo-app-polls".into(),
                conversation_id: "19:a@thread.v2".into(),
                user_id: "me".into(),
                user_display_name: "Ada".into(),
                tenant_id: "tenant".into(),
                session_id: "session".into(),
                dark: false,
                web_application_resource: None,
                page_host: None,
                tab: Some("polls".into()),
                sub_entity_id: None,
                in_meeting: true,
                on_stage: false,
                sets_up_tab: false,
                meeting: sdk::MeetingAccess::None,
                live_share: false,
                may_go_on_stage: true,
            };
            let message = json!({"id": 1, "uuidAsString": "u", "func": func, "args": args});
            let raw = json!({"kind": "sdk", "message": message}).to_string();
            let Some(Effect::Stage(call)) = sdk::handle(&raw, &page).effect else {
                panic!("{func} is not for the stage");
            };
            state.answer_stage_call(&page, call, cx)
        }
        const SHARE: &str = "meeting.shareAppContentToStage";
        const STATE: &str = "meeting.getAppContentStageSharingState";
        const URL: &str = "https://polls.example.com/together?theme={theme}";

        let (app, mut control) = app_with_commands(cx, live_meeting(false), None);
        let (shared, again, elsewhere) = app.update(cx, |state, cx| {
            state.mode.demo = true;
            state.call.as_mut().unwrap().conversation_id = Some("19:a@thread.v2".into());
            state.refresh_meeting_apps(cx);
            for found in &mut state.meeting_apps.found {
                found.app.valid_domains = vec!["polls.example.com".into()];
            }
            state.open_meeting_app("demo-app-polls", cx);
            let elsewhere = ask(state, SHARE, json!(["https://other.example.com/"]), cx);
            let shared = ask(state, SHARE, json!([URL]), cx);
            let again = ask(state, SHARE, json!([URL]), cx);
            (shared, again, elsewhere)
        });
        let error = |answer: &Value| answer["message"]["args"][0]["errorCode"].clone();
        assert_eq!(error(&elsewhere.await), 501);
        assert_eq!(error(&again.await), 7000);
        let told: Vec<_> = std::iter::from_fn(|| control.try_recv_command())
            .filter_map(|command| match command {
                CallCommand::ShareApp(app) => Some(app),
                _ => None,
            })
            .collect();
        assert_eq!(told.len(), 1);
        assert_eq!(told[0].url, URL);
        let share = calling::ContentShare {
            session_id: "s".into(),
            presenter: None,
            subject: told[0].name.clone(),
            url: Some(URL.into()),
            whiteboard: false,
            app_id: Some(told[0].app_id.clone()),
            pass_through: None,
        };
        let is_shared = app.update(cx, |state, cx| {
            state.apply_call_update(7, CallUpdate::OwnBoard(Some(share)), cx);
            ask(state, STATE, json!([]), cx)
        });
        let result = |answer: Value| answer["message"]["args"][1].clone();
        assert_eq!(result(shared.await), true);
        assert_eq!(
            result(is_shared.await),
            json!({"isAppSharing": true, "isShareInitiator": true})
        );

        let failing = app.update(cx, |state, cx| {
            state.apply_call_update(7, CallUpdate::OwnBoard(None), cx);
            let failing = ask(state, SHARE, json!([URL]), cx);
            state.apply_call_update(7, CallUpdate::AppNotShared(told[0].clone()), cx);
            failing
        });
        assert_eq!(error(&failing.await), 500);
    }

    #[gpui_kit::test]
    fn the_whiteboard_menu_still_opens_a_whiteboard_while_a_document_is_shared(
        cx: &mut TestAppContext,
    ) {
        let (app, mut control) = app_with_commands(cx, live_meeting(false), None);
        cx.update(|cx| {
            app.update(cx, |state, cx| {
                state.apply_call_update(
                    7,
                    CallUpdate::Whiteboard(Some(calling::ContentShare {
                        session_id: "s-ppt".into(),
                        presenter: Some("8:orgid:ana".into()),
                        subject: "Quarterly slides.pptx".into(),
                        url: Some("https://contoso.sharepoint.com/slides.pptx".into()),
                        whiteboard: false,
                        app_id: None,
                        pass_through: None,
                    })),
                    cx,
                );
                state.open_call_content_share(cx);
                state.open_call_whiteboard(cx);
            })
        });
        assert_eq!(
            control.try_recv_command(),
            Some(CallCommand::OpenWhiteboard {
                title: "Standup".into()
            })
        );
        assert_eq!(control.try_recv_command(), None);
    }

    #[gpui_kit::test]
    fn the_chat_panel_opens_the_meeting_thread_and_the_badge_counts_only_while_closed(
        cx: &mut TestAppContext,
    ) {
        let (app, _control) = app_with_commands(cx, live_meeting(false), Some("19:list@thread.v2"));
        cx.update(|cx| {
            app.update(cx, |state, cx| {
                state
                    .directory
                    .unread_counts
                    .insert("19:meeting_x@thread.v2".into(), 3);
                assert_eq!(state.call_chat_thread(), None);
                assert_eq!(state.call_chat_unread(), 0);
                state.apply_call_update(
                    7,
                    CallUpdate::MeetingChat("19:meeting_x@thread.v2".into()),
                    cx,
                );
                assert_eq!(state.call_chat_unread(), 3);
                state.toggle_call_chat(cx);
                assert_eq!(
                    state.call_chat_thread().as_deref(),
                    Some("19:meeting_x@thread.v2")
                );
                assert_eq!(state.call_chat_unread(), 0);
                state.toggle_call_chat(cx);
                assert_eq!(state.call_chat_thread(), None);
            })
        });
    }

    #[gpui_kit::test]
    fn channel_meeting_needs_an_anchor_unless_signaling_supplies_a_separate_chat(
        cx: &mut TestAppContext,
    ) {
        let channel = "19:channel@thread.tacv2";
        let (app, _control) = app_with_commands(cx, live_meeting(false), Some(channel));
        cx.update(|cx| {
            app.update(cx, |state, cx| {
                assert!(state.call_chat_target().is_none());
                for anchor in [None, Some(""), Some("0")] {
                    state.call.as_mut().unwrap().meeting_target = Some(calling::MeetingTarget {
                        thread_id: channel.into(),
                        message_id: anchor.map(str::to_owned),
                        ..main_target()
                    });
                    state.toggle_call_chat(cx);
                    assert!(!state.call.as_ref().unwrap().chat_open);
                    assert!(state.call_chat_target().is_none());
                }
                let chat = "19:meeting_other@thread.v2";
                state.apply_call_update(7, CallUpdate::MeetingChat(chat.into()), cx);
                state.toggle_call_chat(cx);
                assert_eq!(state.call_chat_thread().as_deref(), Some(chat));
                assert_eq!(state.call_chat_target().unwrap().thread_root, None);
            })
        });
    }

    #[gpui_kit::test]
    fn incoming_channel_ring_uses_signaled_post_anchor_and_hides_missing_zero_or_mismatched_ids(
        cx: &mut TestAppContext,
    ) {
        let channel = "19:channel@thread.tacv2";
        let other_channel = "19:other@thread.tacv2";
        let app = app_with_chats(cx);
        cx.update(|cx| {
            app.update(cx, |state, cx| {
                // Incoming ring with threadId + messageId opens replies to that exact post.
                let ring = calling::IncomingRing {
                    ring_id: 20,
                    is_group: true,
                    thread_id: Some(channel.into()),
                    message_id: Some("1735100000000".into()),
                    ..demo_ring()
                };
                state.push_ring(ring, false, cx);
                let entry = state.rings.get(20).cloned().unwrap();
                let (conversation_id, model) = state.incoming_call_model(&entry);
                let (handle, _control) = calling::call_channel();
                state.begin_call(handle, model, conversation_id, cx);
                let target = state.call_chat_target().expect("anchored channel chat");
                assert_eq!(target.conversation_id, channel);
                assert_eq!(target.thread_root, Some("1735100000000"));

                // Separate meeting chat from signaling clears the channel post anchor and stays flat.
                let call_id = state.call.as_ref().unwrap().id;
                let separate = "19:meeting_separate@thread.v2";
                state.apply_call_update(call_id, CallUpdate::MeetingChat(separate.into()), cx);
                let separate_target = state.call_chat_target().expect("separate meeting chat");
                assert_eq!(separate_target.conversation_id, separate);
                assert_eq!(separate_target.thread_root, None);

                // Incoming ring without messageId keeps Chat hidden until conversationUpdate supplies
                // a matching non-zero messageId (ignoring zero or mismatched threadId).
                let ring_without_post = calling::IncomingRing {
                    ring_id: 21,
                    is_group: true,
                    thread_id: Some(channel.into()),
                    message_id: None,
                    ..demo_ring()
                };
                state.push_ring(ring_without_post, false, cx);
                let entry = state.rings.get(21).cloned().unwrap();
                let (conversation_id, model) = state.incoming_call_model(&entry);
                let (handle, _control) = calling::call_channel();
                state.begin_call(handle, model, conversation_id, cx);
                let call_id = state.call.as_ref().unwrap().id;
                assert!(state.call_chat_target().is_none());

                state.apply_call_update(
                    call_id,
                    CallUpdate::MeetingChatPost {
                        thread_id: channel.into(),
                        message_id: "0".into(),
                    },
                    cx,
                );
                assert!(state.call_chat_target().is_none());

                state.apply_call_update(
                    call_id,
                    CallUpdate::MeetingChatPost {
                        thread_id: other_channel.into(),
                        message_id: "1735999999999".into(),
                    },
                    cx,
                );
                assert!(state.call_chat_target().is_none());

                state.apply_call_update(
                    call_id,
                    CallUpdate::MeetingChatPost {
                        thread_id: channel.into(),
                        message_id: "1735200000000".into(),
                    },
                    cx,
                );
                let resolved = state.call_chat_target().expect("late post anchor");
                assert_eq!(resolved.conversation_id, channel);
                assert_eq!(resolved.thread_root, Some("1735200000000"));

                // A later mismatched MeetingChatPost does not clobber the valid post anchor.
                state.apply_call_update(call_id, CallUpdate::MeetingChat(channel.into()), cx);
                state.apply_call_update(
                    call_id,
                    CallUpdate::MeetingChatPost {
                        thread_id: other_channel.into(),
                        message_id: "1735999999999".into(),
                    },
                    cx,
                );
                assert_eq!(
                    state.call_chat_target().unwrap().thread_root,
                    Some("1735200000000")
                );

                // Placeholder "0" in meeting_target does not shadow a valid signaling post anchor.
                state.call.as_mut().unwrap().meeting_target = Some(calling::MeetingTarget {
                    thread_id: channel.into(),
                    message_id: Some("0".into()),
                    ..main_target()
                });
                assert_eq!(
                    state.call_chat_target().unwrap().thread_root,
                    Some("1735200000000")
                );
            })
        });
    }

    #[gpui_kit::test]
    fn a_channel_meeting_started_here_anchors_to_its_post_once_it_appears(cx: &mut TestAppContext) {
        let channel = "19:channel@thread.tacv2";
        let (app, _control) = app_with_commands(cx, live_meeting(false), Some(channel));
        cx.update(|cx| {
            app.update(cx, |state, cx| {
                state.call.as_mut().unwrap().meeting_target = Some(calling::MeetingTarget {
                    thread_id: channel.into(),
                    message_id: None,
                    ..main_target()
                });
                assert!(state.call_chat_target().is_none());
                let started =
                    |message_id: &str, organizer: Option<&str>| calling::meeting::LiveMeeting {
                        subject: None,
                        started_at: None,
                        attendance: Default::default(),
                        thread_id: channel.into(),
                        message_id: Some(message_id.into()),
                        conversation_url: None,
                        expiration: None,
                        organizer_id: organizer.map(str::to_owned),
                        tenant_id: None,
                        meeting_code: None,
                        passcode: None,
                    };
                let mine = |message_id: &str| started(message_id, Some("O"));
                state.apply_live_meeting("19:other@thread.tacv2".into(), Some(mine("1")), cx);
                assert!(state.call_chat_target().is_none());
                // Someone else started a meeting in the same channel: its post is not ours.
                state.apply_live_meeting(channel.into(), Some(started("3", Some("someone"))), cx);
                assert!(state.call_chat_target().is_none());
                state.apply_live_meeting(channel.into(), Some(started("4", None)), cx);
                assert!(state.call_chat_target().is_none());
                state.apply_live_meeting(channel.into(), Some(mine("1790000000000")), cx);
                let target = state.call.as_ref().unwrap().meeting_target.clone().unwrap();
                assert_eq!(target.message_id.as_deref(), Some("1790000000000"));
                assert_eq!(
                    state.call_chat_target().unwrap().thread_root,
                    Some("1790000000000")
                );
                state.apply_live_meeting(channel.into(), Some(mine("2")), cx);
                let target = state.call.as_ref().unwrap().meeting_target.clone().unwrap();
                assert_eq!(target.message_id.as_deref(), Some("1790000000000"));
                // Held for another call before its post arrived: resuming finds the post.
                let mut held = state.call.take().unwrap();
                held.meeting_target.as_mut().unwrap().message_id = None;
                state.held_call = Some(held);
                state.apply_live_meeting(channel.into(), Some(mine("1790000000001")), cx);
                let target = state.held_call.as_ref().unwrap().meeting_target.clone();
                assert_eq!(target.unwrap().message_id.as_deref(), Some("1790000000001"));
            })
        });
    }

    #[gpui_kit::test]
    fn channel_meeting_bubbles_only_show_the_meeting_post_and_its_replies(cx: &mut TestAppContext) {
        let channel = "19:channel@thread.tacv2";
        let (app, _control) = app_with_commands(cx, live_meeting(false), Some(channel));
        cx.update(|cx| {
            app.update(cx, |state, cx| {
                state.call.as_mut().unwrap().meeting_target = Some(calling::MeetingTarget {
                    thread_id: channel.into(),
                    message_id: Some("meeting".into()),
                    ..main_target()
                });
                for (id, root) in [
                    ("meeting", None),
                    ("reply", Some("meeting")),
                    ("other", None),
                    ("other-reply", Some("other")),
                ] {
                    state
                        .store
                        .upsert_messages(&[store::MessageRecord {
                            conversation_id: channel.into(),
                            message_id: id.into(),
                            reply_to_id: root.map(str::to_owned),
                            ..Default::default()
                        }])
                        .unwrap();
                    state.note_call_chat_message(channel, id, None, "Ada", "Hello", cx);
                }
                state.note_call_chat_message(channel, "uncached", None, "Ada", "Hello", cx);
                let bubbles = &state.call.as_ref().unwrap().bubbles;
                assert_eq!(bubbles.len(), 2);
                assert!(bubbles.iter().any(|bubble| bubble.id == "meeting"));
                assert!(bubbles.iter().any(|bubble| bubble.id == "reply"));
            })
        });
    }

    #[gpui_kit::test]
    fn a_call_without_a_chat_has_no_panel(cx: &mut TestAppContext) {
        let app = app_with_call(cx);
        cx.update(|cx| {
            app.update(cx, |state, cx| {
                state.toggle_call_chat(cx);
                assert!(!state.call.as_ref().unwrap().chat_open);
            })
        });
    }

    fn app_with_chats(cx: &mut TestAppContext) -> Entity<AppState> {
        cx.update(gpui_kit::init);
        let store = Arc::new(Store::open_in_memory().unwrap());
        let app = cx.update(|cx| cx.new(|_| AppState::new(store, Mode::default())));
        cx.update(|cx| {
            app.update(cx, |state, _| {
                state.directory.me = Some(Person {
                    user_id: "me-id".into(),
                    display_name: "Me".into(),
                });
                state.sidebar.chats = vec![
                    ChatRecord {
                        id: "19:meeting@thread.v2".into(),
                        kind: "meeting".into(),
                        members: vec![MemberRecord {
                            user_id: Some("bea-id".into()),
                            display_name: "Bea".into(),
                        }],
                        ..Default::default()
                    },
                    ChatRecord {
                        id: "19:dm@unq.gbl.spaces".into(),
                        kind: "oneOnOne".into(),
                        members: vec![
                            MemberRecord {
                                user_id: Some("me-id".into()),
                                display_name: "Me".into(),
                            },
                            MemberRecord {
                                user_id: Some("bea-id".into()),
                                display_name: "Bea".into(),
                            },
                        ],
                        ..Default::default()
                    },
                ];
            })
        });
        app
    }

    #[gpui_kit::test]
    fn declining_by_shortcut_only_acts_while_a_ring_shows(cx: &mut TestAppContext) {
        let app = app_with_chats(cx);
        cx.update(|cx| {
            app.update(cx, |state, cx| {
                state.decline_ringing_call(cx);
                assert!(!state.rings.is_ringing());
                state.demo_incoming_ring(cx);
                assert!(state.rings.is_ringing());
                state.decline_ringing_call(cx);
                assert!(!state.rings.is_ringing());
            })
        });
    }

    #[gpui_kit::test]
    fn picking_another_chat_keeps_the_call_window_showing_the_call(cx: &mut TestAppContext) {
        let app = app_with_call(cx);
        cx.update(|cx| {
            app.update(cx, |state, cx| {
                assert!(state.viewing_call());
                state.select(Selection::Chat("c1".into()), cx);
                assert!(state.viewing_call());
            })
        });
    }

    #[gpui_kit::test]
    fn an_ended_call_closes_the_view_and_raises_a_notice(cx: &mut TestAppContext) {
        let app = app_with_call(cx);
        let since = Instant::now() - Duration::from_secs(42);
        cx.update(|cx| {
            app.update(cx, |state, cx| {
                state.apply_call_update(7, CallUpdate::State(CallState::Connected { since }), cx);
                assert!(state.call.is_some());
                state.apply_call_update(
                    7,
                    CallUpdate::State(CallState::Ended {
                        reason: EndReason::LocalHangup,
                    }),
                    cx,
                );
                assert!(state.call.is_none());
                let notice = state.notice.as_ref().expect("notice");
                assert_eq!(notice.text, "Call ended 00:42");
            })
        });
    }

    #[gpui_kit::test]
    fn a_dropped_call_shows_the_end_screen_and_plays_the_end_tone(cx: &mut TestAppContext) {
        let app = app_with_call(cx);
        let tones = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
        let heard = tones.clone();
        cx.update(|cx| {
            cx.subscribe(&app, move |_, event: &AppEvent, _| {
                if let AppEvent::CallTone(tone) = event {
                    heard.borrow_mut().push(*tone);
                }
            })
            .detach();
            app.update(cx, |state, cx| {
                state.apply_call_update(
                    7,
                    CallUpdate::State(CallState::Ended {
                        reason: EndReason::Dropped,
                    }),
                    cx,
                );
                assert!(state.call.is_none());
                assert!(state.notice.is_none());
                let screen = state.call_end.as_ref().expect("end screen");
                assert_eq!(screen.heading(), "Call dropped");
                assert_eq!(screen.retry_label(), "Call back");
                state.dismiss_call_end(cx);
                assert!(state.call_end.is_none());
            })
        });
        assert_eq!(*tones.borrow(), vec![CallTone::CallEnded]);
    }

    #[gpui_kit::test]
    fn a_normal_end_keeps_the_notice_and_no_end_screen(cx: &mut TestAppContext) {
        let app = app_with_call(cx);
        cx.update(|cx| {
            app.update(cx, |state, cx| {
                state.apply_call_update(
                    7,
                    CallUpdate::State(CallState::Ended {
                        reason: EndReason::Remote(EndKind::Removed),
                    }),
                    cx,
                );
                assert!(state.call_end.is_none());
                assert!(state.notice.is_some());
            })
        });
    }

    #[gpui_kit::test]
    fn full_window_exists_only_while_someone_shares_and_escape_leaves_it(cx: &mut TestAppContext) {
        let app = app_with_call(cx);
        cx.update(|cx| {
            app.update(cx, |state, cx| {
                state.toggle_stage_fullscreen(cx);
                assert!(!state.stage_fullscreen());
                state.apply_call_update(7, CallUpdate::ScreenShare(Some("8:orgid:a".into())), cx);
                state.toggle_stage_fullscreen(cx);
                assert!(state.stage_fullscreen());
                state.leave_stage_fullscreen(cx);
                assert!(!state.stage_fullscreen());
                state.toggle_stage_fullscreen(cx);
                state.apply_call_update(7, CallUpdate::ScreenShare(None), cx);
                assert!(!state.stage_fullscreen());
            })
        });
    }

    #[gpui_kit::test]
    fn a_declined_call_names_who_declined(cx: &mut TestAppContext) {
        let app = app_with_call(cx);
        cx.update(|cx| {
            app.update(cx, |state, cx| {
                state.call.as_mut().unwrap().model.peer_name = "Bea".into();
                state.apply_call_update(
                    7,
                    CallUpdate::State(CallState::Ended {
                        reason: EndReason::Remote(EndKind::Declined),
                    }),
                    cx,
                );
                assert_eq!(state.notice.as_ref().unwrap().text, "Bea declined");
            })
        });
    }

    #[gpui_kit::test]
    fn updates_of_an_older_call_are_ignored(cx: &mut TestAppContext) {
        let app = app_with_call(cx);
        cx.update(|cx| {
            app.update(cx, |state, cx| {
                state.apply_call_update(
                    6,
                    CallUpdate::State(CallState::Ended {
                        reason: EndReason::Dropped,
                    }),
                    cx,
                );
                assert!(state.call.is_some());
                assert!(state.notice.is_none());
            })
        });
    }

    #[gpui_kit::test]
    fn a_ring_that_times_out_becomes_a_missed_call_event(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let store = Arc::new(Store::open_in_memory().unwrap());
        let app = cx.update(|cx| cx.new(|_| AppState::new(store, Mode::default())));
        cx.update(|cx| {
            app.update(cx, |state, cx| {
                state.on_engine_event(EngineEvent::Incoming(demo_ring()), cx);
                assert!(state.rings.is_ringing());
                state.tick_rings(cx);
                assert!(state.rings.is_ringing());
                state.on_engine_event(
                    EngineEvent::RingEnded {
                        ring_id: demo_ring().ring_id,
                        kind: EndKind::Cancelled,
                        answered_by: None,
                    },
                    cx,
                );
                assert!(!state.rings.is_ringing());
            })
        });
    }

    #[gpui_kit::test]
    fn calls_are_refused_for_meeting_chats_and_missing_chats(cx: &mut TestAppContext) {
        let app = app_with_chats(cx);
        cx.update(|cx| {
            app.update(cx, |state, cx| {
                state.start_chat_call("19:meeting@thread.v2", cx);
                assert!(state.call.is_none());
                assert_eq!(
                    state.notice.as_ref().unwrap().text,
                    "This chat cannot be called"
                );
                state.start_chat_call("19:unknown", cx);
                assert!(state.call.is_none());
            })
        });
    }

    #[gpui_kit::test]
    fn meet_now_in_a_group_with_a_running_call_joins_it_instead_of_ringing(
        cx: &mut TestAppContext,
    ) {
        let app = app_with_chats(cx);
        cx.update(|cx| {
            app.update(cx, |state, cx| {
                let group = "19:group@thread.v2";
                state.sidebar.chats.push(ChatRecord {
                    id: group.into(),
                    kind: "group".into(),
                    members: vec![
                        MemberRecord {
                            user_id: Some("me-id".into()),
                            display_name: "Me".into(),
                        },
                        MemberRecord {
                            user_id: Some("bea-id".into()),
                            display_name: "Bea".into(),
                        },
                        MemberRecord {
                            user_id: Some("cy-id".into()),
                            display_name: "Cy".into(),
                        },
                    ],
                    ..Default::default()
                });
                assert!(
                    !state.watches_live_meeting(group),
                    "a closed group is not watched"
                );
                state.selection = Some(Selection::Chat(group.into()));
                assert!(state.watches_live_meeting(group));
                state.demo_live_meetings();
                let mut live = state.live_meetings["demo-chat-meeting-standup"].clone();
                live.thread_id = group.into();
                state.live_meetings.insert(group.into(), live);
                state.start_chat_video_call(group, cx);
                assert!(state.call.is_none(), "no ringing call is placed");
                let pending = state.prejoin.as_ref().expect("the prejoin opens");
                assert_eq!(pending.join.target.thread_id, group);
            })
        });
    }

    fn app_with_group(cx: &mut TestAppContext, group: &str) -> Entity<AppState> {
        let app = app_with_chats(cx);
        cx.update(|cx| {
            app.update(cx, |state, _| {
                state.mode.demo = true;
                state.sidebar.chats.push(ChatRecord {
                    id: group.into(),
                    kind: "group".into(),
                    members: ["me-id", "bea-id", "cy-id"]
                        .into_iter()
                        .map(|id| MemberRecord {
                            user_id: Some(id.into()),
                            display_name: id.into(),
                        })
                        .collect(),
                    ..Default::default()
                });
            })
        });
        app
    }

    fn camera_commands(control: &mut CallControl) -> Vec<bool> {
        let mut seen = Vec::new();
        while let Some(command) = control.try_recv_command() {
            if let CallCommand::SetCamera(on) = command {
                seen.push(on);
            }
        }
        seen
    }

    #[gpui_kit::test]
    fn meet_now_in_a_group_follows_the_saved_camera_choice(cx: &mut TestAppContext) {
        let group = "19:group@thread.v2";
        let app = app_with_group(cx, group);
        for (saved, expected) in [(false, Vec::new()), (true, vec![true])] {
            let (handle, mut control) = call_channel();
            cx.update(|cx| {
                app.update(cx, |state, cx| {
                    state.call = None;
                    state.join_options.camera_on = saved;
                    state.next_demo_call = Some(handle);
                    state.start_chat_video_call(group, cx);
                    assert!(state.call.is_some(), "the room opens");
                })
            });
            assert_eq!(camera_commands(&mut control), expected, "saved={saved}");
        }
    }

    #[gpui_kit::test]
    fn a_group_audio_call_keeps_the_camera_off_whatever_was_saved(cx: &mut TestAppContext) {
        let group = "19:group@thread.v2";
        let app = app_with_group(cx, group);
        let (handle, mut control) = call_channel();
        cx.update(|cx| {
            app.update(cx, |state, cx| {
                state.join_options.camera_on = true;
                state.next_demo_call = Some(handle);
                state.start_chat_call(group, cx);
                assert!(state.call.is_some());
            })
        });
        assert!(camera_commands(&mut control).is_empty());
    }

    #[gpui_kit::test]
    fn a_group_video_call_rings_everyone(cx: &mut TestAppContext) {
        let group = "19:group@thread.v2";
        let app = app_with_group(cx, group);
        let (handle, _control) = call_channel();
        cx.update(|cx| {
            app.update(cx, |state, cx| {
                state.next_demo_call = Some(handle);
                state.ring_chat_call(group, true, cx);
                let call = state.call.as_ref().expect("the call");
                assert!(!call.model.group_room);
                assert_eq!(call.model.tiles.len(), 2, "Bea and Cy are called");
            })
        });
    }

    #[gpui_kit::test]
    fn rejoining_a_dropped_group_room_rings_nobody(cx: &mut TestAppContext) {
        let group = "19:group@thread.v2";
        let app = app_with_group(cx, group);
        cx.update(|cx| {
            app.update(cx, |state, cx| {
                for (room, ringing) in [(true, 0), (false, 2)] {
                    state.next_demo_call = Some(call_channel().0);
                    if room {
                        state.start_chat_video_call(group, cx);
                    } else {
                        state.start_chat_call(group, cx);
                    }
                    let call = state.call.take().expect("the first call");
                    state.call_end = crate::call::end_screen::CallEndScreen::for_call(
                        &call,
                        &EndReason::Dropped,
                    );
                    state.next_demo_call = Some(call_channel().0);
                    state.retry_call_end(cx);
                    let again = state.call.take().expect("the call is placed again");
                    assert_eq!(again.model.group_room, room);
                    assert_eq!(again.model.tiles.len(), ringing, "room={room}");
                }
            })
        });
    }

    #[gpui_kit::test]
    fn a_group_with_only_me_opens_its_room(cx: &mut TestAppContext) {
        let group = "19:group@thread.v2";
        let app = app_with_group(cx, group);
        cx.update(|cx| {
            app.update(cx, |state, cx| {
                let chat = state.sidebar.chats.iter_mut().find(|chat| chat.id == group);
                chat.unwrap().members.truncate(1);
                state.next_demo_call = Some(call_channel().0);
                state.start_chat_video_call(group, cx);
                assert!(
                    state
                        .call
                        .as_ref()
                        .is_some_and(|call| call.model.group_room)
                );
            })
        });
    }

    #[gpui_kit::test]
    fn a_missed_call_finds_the_one_on_one_chat_of_the_caller(cx: &mut TestAppContext) {
        let app = app_with_chats(cx);
        cx.update(|cx| {
            app.update(cx, |state, _| {
                let missed = super::MissedCall {
                    caller_mri: "8:orgid:bea-id".into(),
                    caller_name: "Bea".into(),
                    thread_id: None,
                    at: chrono::Utc::now(),
                };
                assert_eq!(
                    state.conversation_of_missed_call(&missed).as_deref(),
                    Some("19:dm@unq.gbl.spaces")
                );
                let direct = super::MissedCall {
                    thread_id: Some("19:dm@unq.gbl.spaces".into()),
                    ..missed.clone()
                };
                assert_eq!(
                    state.conversation_of_missed_call(&direct).as_deref(),
                    Some("19:dm@unq.gbl.spaces")
                );
            })
        });
    }

    #[gpui_kit::test]
    fn an_accepted_one_on_one_ring_gets_the_chat_with_the_caller(cx: &mut TestAppContext) {
        let app = app_with_chats(cx);
        cx.update(|cx| {
            app.update(cx, |state, _| {
                let ring = calling::IncomingRing {
                    caller: calling::Caller {
                        mri: "8:orgid:bea-id".into(),
                        display_name: "Bea".into(),
                    },
                    thread_id: None,
                    ..demo_ring()
                };
                assert_eq!(
                    state.conversation_of_ring(&ring).as_deref(),
                    Some("19:dm@unq.gbl.spaces")
                );
                let group = calling::IncomingRing {
                    is_group: true,
                    ..ring
                };
                assert_eq!(state.conversation_of_ring(&group), None);
            })
        });
    }

    #[gpui_kit::test]
    fn meeting_chats_channels_and_the_open_group_watch_for_a_running_meeting(
        cx: &mut TestAppContext,
    ) {
        let app = app_with_chats(cx);
        cx.update(|cx| {
            app.update(cx, |state, _| {
                assert!(state.watches_live_meeting("19:meeting@thread.v2"));
                assert!(!state.watches_live_meeting("19:dm@unq.gbl.spaces"));
                assert!(!state.watches_live_meeting("19:unknown"));
            })
        });
    }

    #[gpui_kit::test]
    fn a_group_is_watched_only_while_it_is_the_open_chat(cx: &mut TestAppContext) {
        let group = "19:group@thread.v2";
        let other = "19:other@thread.v2";
        let app = app_with_group(cx, group);
        cx.update(|cx| {
            app.update(cx, |state, _| {
                assert!(!state.watches_live_meeting(group));
                state.selection = Some(Selection::Chat(group.into()));
                assert!(state.watches_live_meeting(group));
                state.selection = Some(Selection::Chat(other.into()));
                assert!(!state.watches_live_meeting(group));
            })
        });
    }

    #[gpui_kit::test]
    fn back_to_meeting_only_uses_details_from_the_joined_channel_post(cx: &mut TestAppContext) {
        let (app, _control) = app_with_commands(cx, live_meeting(false), None);
        app.update(cx, |state, _| {
            state.demo_live_meetings();
            let thread = "demo-channel-1-1";
            let target = state.running_meeting(thread).unwrap().target().unwrap();
            state.call.as_mut().unwrap().meeting_target = Some(target);
            assert_eq!(state.meeting_banner().unwrap().1, "Release 42 rollout");
            state.sync_conversation_start();
            let started = state.call.as_ref().unwrap().model.conversation_started;
            assert!(started.unwrap().elapsed() >= Duration::from_secs(453));
            state.sync_conversation_start();
            let model = &state.call.as_ref().unwrap().model;
            assert_eq!(
                model.conversation_started, started,
                "the clock does not jump"
            );
            state.call.as_mut().unwrap().model.lobby = true;
            assert!(state.meeting_banner().is_none());
            state.call.as_mut().unwrap().model.lobby = false;
            state.live_meetings.get_mut(thread).unwrap().message_id = Some("other".into());
            assert_eq!(state.meeting_banner(), Some((None, "Standup".into())));
            state.live_meetings.clear();
            assert_eq!(state.meeting_banner(), Some((None, "Standup".into())));
            // A call between two people has no meeting, and its window can be out of sight too.
            let call = state.call.as_mut().unwrap();
            call.model.kind = CallKind::Direct;
            call.meeting_target = None;
            assert_eq!(state.meeting_banner(), Some((None, "Standup".into())));
        });
    }

    #[gpui_kit::test]
    fn a_live_channel_without_an_invite_opens_the_banner_post_in_prejoin(cx: &mut TestAppContext) {
        let app = app_with_chats(cx);
        cx.update(|cx| {
            app.update(cx, |state, cx| {
                state.mode.demo = true;
                state.sidebar.teams.push(store::SidebarTeam {
                    access: Default::default(),
                    team: store::TeamRecord {
                        id: "team".into(),
                        name: "Design".into(),
                    },
                    channels: vec![store::ChannelRecord {
                        id: "demo-channel-1-1".into(),
                        team_id: "team".into(),
                        name: "General".into(),
                        membership_type: None,
                        last_message_at: None,
                        unread: false,
                    }],
                    hidden: false,
                    rights: Default::default(),
                    hidden_channel_ids: vec![],
                    threaded_channel_ids: Vec::new(),
                    notifications: Default::default(),
                    mentions: Default::default(),
                });
                assert_eq!(state.live_channels(), ["demo-channel-1-1"]);
                assert!(state.live_channels().is_empty());
                let later = |minutes| chrono::Utc::now() + chrono::Duration::minutes(minutes);
                assert_eq!(state.live_channels_at(later(4)).len(), 1);
                state.apply(
                    crate::backend::BackendEvent::Live(crate::backend::LiveState::Live),
                    cx,
                );
                assert_eq!(state.live_channels_at(later(4)).len(), 1, "after a gap");
                assert!(state.live_channels_at(later(8)).is_empty(), "pushes tell");
                assert_eq!(state.live_channels_at(later(35)).len(), 1);
                state.apply(
                    crate::backend::BackendEvent::Live(crate::backend::LiveState::MessageLoss),
                    cx,
                );
                assert_eq!(state.live_channels().len(), 1, "after lost pushes");
                assert!(state.live_channels_at(later(8)).is_empty(), "still live");
                let thread = "demo-channel-1-1";
                assert!(state.watches_live_meeting(thread));
                state.live_refreshing.insert(thread.into(), false);
                state.on_thread_changed(thread, cx);
                state.on_thread_changed(thread, cx);
                assert_eq!(state.live_refreshing.remove(thread), Some(true));
                state.demo_live_meetings();
                assert_eq!(state.live_channels(), ["demo-channel-1-1"]);
                let (meeting, title) = state.meeting_banner().unwrap();
                assert_eq!(title, "Release 42 rollout");
                let id = meeting.unwrap().thread_id.clone();
                state.join_meeting_call(&id, cx);
                let pending = state.prejoin.as_ref().unwrap();
                assert_eq!(pending.join.target.message_id.as_deref(), Some("t3"));
                assert_eq!(pending.join.target.thread_id, id);
                let pending_id = pending.id;
                assert!(state.meeting_banner().is_none());
                state.cancel_prejoin(pending_id, cx);
                assert!(state.meeting_banner().is_some());
                let now = chrono::Utc::now();
                state.live_meetings.get_mut(&id).unwrap().expiration = Some(now.timestamp() + 3);
                state.tick_live_meetings(now, cx);
                assert_eq!(
                    state.next_live_check().unwrap().timestamp(),
                    now.timestamp() + 3
                );
                state.tick_live_meetings(now + chrono::Duration::seconds(3), cx);
                assert!(!state.live_meetings.contains_key(&id));
                assert!(state.meeting_banner().is_none());
            })
        });
    }

    #[gpui_kit::test]
    fn a_live_meeting_shows_until_it_ends(cx: &mut TestAppContext) {
        let app = app_with_chats(cx);
        let meeting = calling::meeting::LiveMeeting {
            subject: None,
            started_at: None,
            attendance: Default::default(),
            thread_id: "19:meeting@thread.v2".into(),
            message_id: None,
            conversation_url: None,
            expiration: Some(chrono::Utc::now().timestamp() + 600),
            organizer_id: Some("org".into()),
            tenant_id: Some("tenant".into()),
            meeting_code: None,
            passcode: None,
        };
        cx.update(|cx| {
            app.update(cx, |state, cx| {
                assert!(state.running_meeting("19:meeting@thread.v2").is_none());
                state.apply_live_meeting("19:meeting@thread.v2".into(), Some(meeting), cx);
                assert!(state.running_meeting("19:meeting@thread.v2").is_some());
                state.apply_live_meeting("19:meeting@thread.v2".into(), None, cx);
                assert!(state.running_meeting("19:meeting@thread.v2").is_none());
            })
        });
    }

    #[gpui_kit::test]
    fn call_lifecycle_updates_endpoint_presence(cx: &mut TestAppContext) {
        let app = app_with_chats(cx);
        let (handle, presence_rx) = super::CallPresenceHandle::new();
        let (cmd_tx, _cmd_rx) = tokio::sync::mpsc::unbounded_channel();
        let (upd_tx, _upd_rx) = tokio::sync::mpsc::unbounded_channel();
        let share = calling::ShareSource {
            id: 1,
            title: "Main display".into(),
            kind: calling::ShareKind::Screen,
            camera: None,
        };
        cx.update(|cx| {
            app.update(cx, |state, cx| {
                state.set_call_presence(handle);

                // Starting a 1:1 call (Connecting) does not mark busy yet.
                state.call = Some(ActiveCall::new(
                    1,
                    CallModel::people("Bea", &[("8:orgid:bea".into(), "Bea".into())]),
                    cmd_tx.clone(),
                    None,
                    calling::VideoHub::new(upd_tx.clone()),
                ));
                state.sync_call_presence();
                assert_eq!(*presence_rx.borrow(), chatsvc::EndpointPresence::Available);

                // Connecting marks the endpoint as Busy / InACall.
                state.apply_call_update(
                    1,
                    CallUpdate::State(CallState::Connected {
                        since: Instant::now(),
                    }),
                    cx,
                );
                assert_eq!(*presence_rx.borrow(), chatsvc::EndpointPresence::InACall);

                // Local screen share upgrades to DoNotDisturb / Presenting, drops back on hold,
                // and restores on stop.
                state.apply_call_update(1, CallUpdate::LocalShare(Some(share.clone())), cx);
                assert_eq!(*presence_rx.borrow(), chatsvc::EndpointPresence::Presenting);
                state.apply_call_update(1, CallUpdate::Hold(calling::HoldState::Local), cx);
                assert_eq!(*presence_rx.borrow(), chatsvc::EndpointPresence::InACall);
                state.apply_call_update(1, CallUpdate::Hold(calling::HoldState::Active), cx);
                assert_eq!(*presence_rx.borrow(), chatsvc::EndpointPresence::Presenting);
                state.apply_call_update(1, CallUpdate::LocalShare(None), cx);
                assert_eq!(*presence_rx.borrow(), chatsvc::EndpointPresence::InACall);

                // Holding a live call while a consult call connects keeps InACall.
                let held = state.call.take();
                state.held_call = held;
                state.call = Some(ActiveCall::new(
                    2,
                    CallModel::people("Carl", &[("8:orgid:carl".into(), "Carl".into())]),
                    cmd_tx.clone(),
                    None,
                    calling::VideoHub::new(upd_tx.clone()),
                ));
                state.sync_call_presence();
                assert_eq!(*presence_rx.borrow(), chatsvc::EndpointPresence::InACall);

                // Ending both calls restores Available.
                state.held_call = None;
                state.apply_call_update(
                    2,
                    CallUpdate::State(CallState::Ended {
                        reason: EndReason::LocalHangup,
                    }),
                    cx,
                );
                assert_eq!(*presence_rx.borrow(), chatsvc::EndpointPresence::Available);

                // A meeting reports InAConferenceCall once live, and Test calls stay Available.
                state.call = Some(ActiveCall::new(
                    3,
                    CallModel::meeting("Standup", false),
                    cmd_tx.clone(),
                    None,
                    calling::VideoHub::new(upd_tx.clone()),
                ));
                state.apply_call_update(
                    3,
                    CallUpdate::State(CallState::Connected {
                        since: Instant::now(),
                    }),
                    cx,
                );
                assert_eq!(
                    *presence_rx.borrow(),
                    chatsvc::EndpointPresence::InAConferenceCall
                );
                state.apply_call_update(
                    3,
                    CallUpdate::State(CallState::Ended {
                        reason: EndReason::LocalHangup,
                    }),
                    cx,
                );
                assert_eq!(*presence_rx.borrow(), chatsvc::EndpointPresence::Available);

                state.call = Some(ActiveCall::new(
                    4,
                    CallModel::test(),
                    cmd_tx,
                    None,
                    calling::VideoHub::new(upd_tx),
                ));
                state.apply_call_update(
                    4,
                    CallUpdate::State(CallState::Connected {
                        since: Instant::now(),
                    }),
                    cx,
                );
                assert_eq!(*presence_rx.borrow(), chatsvc::EndpointPresence::Available);
            })
        });
    }

    /// One call on hold and one in another organization, and a third one rings.
    fn ringing_beside_two_calls(
        cx: &mut TestAppContext,
    ) -> (
        Entity<AppState>,
        CallControl,
        std::rc::Rc<std::cell::Cell<bool>>,
    ) {
        let (app, held) = app_with_commands(cx, CallModel::test(), None);
        let ended_elsewhere = std::rc::Rc::new(std::cell::Cell::new(false));
        let ended = ended_elsewhere.clone();
        cx.update(|cx| {
            cx.subscribe(&app, move |_, event, _| {
                if matches!(
                    event,
                    AppEvent::Org(crate::org_actions::OrgRequest::HangUpElsewhere)
                ) {
                    ended.set(true);
                }
            })
            .detach();
            app.update(cx, |state, cx| {
                state.held_call = state.call.take();
                state.call_elsewhere = true;
                let ring = calling::IncomingRing {
                    ring_id: 55,
                    ..demo_ring()
                };
                state.push_ring(ring, false, cx);
            });
        });
        (app, held, ended_elsewhere)
    }

    fn hung_up(control: &mut CallControl) -> bool {
        std::iter::from_fn(|| control.try_recv_command())
            .any(|command| command == CallCommand::Hangup)
    }

    #[gpui_kit::test]
    fn a_ring_that_cannot_be_answered_keeps_ringing_and_ends_no_call(cx: &mut TestAppContext) {
        for read_only in [true, false] {
            let (app, mut held, ended_elsewhere) = ringing_beside_two_calls(cx);
            app.update(cx, |state, cx| {
                state.mode.read_only = read_only;
                state.accept_ring(55, calling::AcceptMode::Audio, cx);
                assert!(state.rings.get(55).is_some());
                assert!(state.held_call.is_some());
                assert!(state.notice.is_some());
            });
            cx.run_until_parked();
            assert!(!hung_up(&mut held));
            assert!(!ended_elsewhere.get());
        }
    }

    #[gpui_kit::test]
    fn other_calls_end_only_when_the_answered_call_is_there(cx: &mut TestAppContext) {
        for (answers, new_call_meanwhile, ends) in [
            (true, false, true),
            (false, false, false),
            (true, true, false),
        ] {
            let (app, mut held, ended_elsewhere) = ringing_beside_two_calls(cx);
            let (answer, answered) = tokio::sync::oneshot::channel();
            let (handle, mut control) = call_channel();
            app.update(cx, |state, cx| {
                let model = CallModel::test();
                let answered = async move { answered.await.ok().flatten() };
                state.follow_answer(answered, model, None, false, false, cx);
            });
            cx.run_until_parked();
            assert!(!hung_up(&mut held));
            if new_call_meanwhile {
                app.update(cx, |state, cx| {
                    let (handle, _) = call_channel();
                    let model = CallModel::test();
                    state.begin_call(handle, model, None, cx);
                    state.call = None;
                });
            }
            let _ = answer.send(answers.then_some(handle));
            cx.run_until_parked();
            assert_eq!(hung_up(&mut held), ends);
            assert_eq!(ended_elsewhere.get(), ends);
            assert_eq!(app.read_with(cx, |state, _| state.call.is_some()), ends);
            assert_eq!(hung_up(&mut control), new_call_meanwhile);
        }
    }

    #[gpui_kit::test]
    fn accept_ring_preserves_group_classification_for_endpoint_presence(cx: &mut TestAppContext) {
        let app = app_with_chats(cx);
        let (handle, presence_rx) = super::CallPresenceHandle::new();
        cx.update(|cx| {
            app.update(cx, |state, cx| {
                state.set_call_presence(handle);

                let group_ring = calling::IncomingRing {
                    ring_id: 10,
                    is_group: true,
                    ..demo_ring()
                };
                state.push_ring(group_ring, false, cx);
                let entry = state.rings.get(10).cloned().unwrap();
                let (conversation_id, model) = state.incoming_call_model(&entry);
                let (handle, _control) = calling::call_channel();
                state.begin_call(handle, model, conversation_id, cx);
                let call = state.call.as_ref().expect("group call started");
                assert_eq!(call.model.kind, super::CallKind::Group);
                let call_id = call.id;
                state.apply_call_update(
                    call_id,
                    CallUpdate::State(CallState::Connected {
                        since: Instant::now(),
                    }),
                    cx,
                );
                assert_eq!(
                    *presence_rx.borrow(),
                    chatsvc::EndpointPresence::InAConferenceCall
                );

                let direct_ring = calling::IncomingRing {
                    ring_id: 11,
                    is_group: false,
                    ..demo_ring()
                };
                state.push_ring(direct_ring, false, cx);
                let entry = state.rings.get(11).cloned().unwrap();
                let (conversation_id, model) = state.incoming_call_model(&entry);
                let (handle, _control) = calling::call_channel();
                state.begin_call(handle, model, conversation_id, cx);
                let call = state.call.as_ref().expect("direct call started");
                assert_eq!(call.model.kind, super::CallKind::Direct);
                let call_id = call.id;
                state.apply_call_update(
                    call_id,
                    CallUpdate::State(CallState::Connected {
                        since: Instant::now(),
                    }),
                    cx,
                );
                assert_eq!(*presence_rx.borrow(), chatsvc::EndpointPresence::InACall);
            })
        });
    }

    #[gpui_kit::test]
    fn call_presence_stays_scoped_to_the_org_holding_the_call(cx: &mut TestAppContext) {
        let home = app_with_chats(cx);
        let guest = app_with_chats(cx);
        let (home_presence, mut home_rx) = super::CallPresenceHandle::new();
        let (guest_presence, mut guest_rx) = super::CallPresenceHandle::new();
        let (cmd_tx, _cmd_rx) = tokio::sync::mpsc::unbounded_channel();
        let (upd_tx, _upd_rx) = tokio::sync::mpsc::unbounded_channel();
        let share = calling::ShareSource {
            id: 1,
            title: "Main display".into(),
            kind: calling::ShareKind::Screen,
            camera: None,
        };
        cx.update(|cx| {
            home.update(cx, |state, cx| {
                state.set_call_presence(home_presence);
                state.call = Some(ActiveCall::new(
                    1,
                    CallModel::people("Bea", &[("8:orgid:bea".into(), "Bea".into())]),
                    cmd_tx.clone(),
                    None,
                    calling::VideoHub::new(upd_tx.clone()),
                ));
                state.apply_call_update(
                    1,
                    CallUpdate::State(CallState::Connected {
                        since: Instant::now(),
                    }),
                    cx,
                );
                state.apply_call_update(1, CallUpdate::LocalShare(Some(share)), cx);
            });
            guest.update(cx, |state, _| {
                state.set_call_presence(guest_presence);
            });
            assert_eq!(
                *home_rx.borrow_and_update(),
                chatsvc::EndpointPresence::Presenting
            );
            assert_eq!(
                *guest_rx.borrow_and_update(),
                chatsvc::EndpointPresence::Available
            );

            // A call in the guest org updates only the guest org's endpoint presence.
            home.update(cx, |state, cx| {
                state.apply_call_update(
                    1,
                    CallUpdate::State(CallState::Ended {
                        reason: EndReason::LocalHangup,
                    }),
                    cx,
                );
            });
            guest.update(cx, |state, cx| {
                let (handle, _control) = calling::call_channel();
                state.begin_call(
                    handle,
                    CallModel::people("Carl", &[("8:orgid:carl".into(), "Carl".into())]),
                    None,
                    cx,
                );
                let id = state.call.as_ref().unwrap().id;
                state.apply_call_update(
                    id,
                    CallUpdate::State(CallState::Connected {
                        since: Instant::now(),
                    }),
                    cx,
                );
            });
            assert_eq!(
                *home_rx.borrow_and_update(),
                chatsvc::EndpointPresence::Available
            );
            assert_eq!(
                *guest_rx.borrow_and_update(),
                chatsvc::EndpointPresence::InACall
            );

            // Clearing the guest org's handle restores Available on the guest org only.
            guest.update(cx, |state, _| state.clear_call_presence());
            assert_eq!(
                *guest_rx.borrow_and_update(),
                chatsvc::EndpointPresence::Available
            );
            assert_eq!(
                *home_rx.borrow_and_update(),
                chatsvc::EndpointPresence::Available
            );
        });
    }

    #[gpui_kit::test]
    fn self_view_publishing_pauses_when_hidden_and_tick_snapshot_skips_same_second(
        cx: &mut TestAppContext,
    ) {
        let app = app_with_chats(cx);
        let (handle, _control) = calling::call_channel();
        cx.update(|cx| {
            app.update(cx, |state, cx| {
                let model = CallModel::meeting("Sync", true);
                state.begin_call(handle, model, Some("19:meeting@thread.v2".into()), cx);
                let since = Instant::now();
                let call_id = state.call.as_ref().unwrap().id;
                state.apply_call_update(
                    call_id,
                    CallUpdate::State(CallState::Connected { since }),
                    cx,
                );

                assert!(state.call.as_ref().unwrap().video.self_view_enabled());

                // Hiding self-view on the main stage disables local preview publishing.
                state.set_call_hide_me(true, cx);
                assert!(!state.call.as_ref().unwrap().video.self_view_enabled());

                // Unhiding restores it.
                state.set_call_hide_me(false, cx);
                assert!(state.call.as_ref().unwrap().video.self_view_enabled());

                // Focus on content during screen share also disables self-view publishing.
                state.apply_call_update(
                    call_id,
                    CallUpdate::ScreenShare(Some("8:orgid:presenter".into())),
                    cx,
                );
                state.set_call_layout(crate::call::view_settings::CallLayout::Content, cx);
                assert!(!state.call.as_ref().unwrap().video.self_view_enabled());

                // Tick snapshot stays identical across half-seconds within the same second, and
                // ignores clock ticks altogether when hide_timer is enabled.
                let call = state.call.as_ref().unwrap();
                let first =
                    super::call_tick_snapshot(call, since + Duration::from_millis(100), 1000);
                let second =
                    super::call_tick_snapshot(call, since + Duration::from_millis(600), 1500);
                let next_sec =
                    super::call_tick_snapshot(call, since + Duration::from_millis(1100), 2000);
                assert_eq!(first, second);
                assert_ne!(first, next_sec);

                state.toggle_call_hide_timer(cx);
                let call = state.call.as_ref().unwrap();
                // While remote content is active with hide_timer on, keepalive advances every 2 s
                // so `stage_drawn` stays fresh for `drawn_scale`.
                let keepalive_a =
                    super::call_tick_snapshot(call, since + Duration::from_millis(1100), 2000);
                let keepalive_b =
                    super::call_tick_snapshot(call, since + Duration::from_millis(5600), 6500);
                assert_eq!(keepalive_a.connected_second, None);
                assert_ne!(
                    keepalive_a.stage_keepalive_bucket,
                    keepalive_b.stage_keepalive_bucket
                );
                assert!(!keepalive_a.has_ephemeral_ui);

                // Once no remote video or content is active, hide_timer needs zero redraw ticks.
                state.apply_call_update(call_id, CallUpdate::ScreenShare(None), cx);
                let call = state.call.as_ref().unwrap();
                let hidden_a =
                    super::call_tick_snapshot(call, since + Duration::from_millis(1100), 2000);
                let hidden_b =
                    super::call_tick_snapshot(call, since + Duration::from_millis(5600), 6500);
                assert_eq!(hidden_a, hidden_b);
                assert!(!hidden_a.has_ephemeral_ui);

                // A chat bubble needs ticks only until it is gone.
                let at = Instant::now();
                state
                    .call
                    .as_mut()
                    .unwrap()
                    .bubbles
                    .push(crate::call::bubbles::ChatBubble {
                        id: "1".into(),
                        sender_id: None,
                        name: "Ana".into(),
                        text: "Hi".into(),
                        at,
                    });
                let ticks = |after: Duration, state: &AppState| {
                    let call = state.call.as_ref().unwrap();
                    super::call_tick_snapshot(call, at + after, 0).has_ephemeral_ui
                };
                assert!(ticks(Duration::from_secs(1), state));
                assert!(!ticks(Duration::from_secs(20), state));
            });
        });
    }

    #[gpui_kit::test]
    fn meeting_info_panel_toggles_exclusively_and_refreshes_calendar_dial_in(
        cx: &mut TestAppContext,
    ) {
        let app = app_with_chats(cx);
        let (handle, _control) = calling::call_channel();
        cx.update(|cx| {
            app.update(cx, |state, cx| {
                let model = CallModel::meeting("Sprint sync", true);
                state.begin_call(handle, model, Some("19:meeting_sync@thread.v2".into()), cx);
                state.call.as_mut().unwrap().meeting_target = Some(calling::MeetingTarget {
                    thread_id: "19:meeting_sync@thread.v2".into(),
                    message_id: None,
                    tenant_id: "tenant-1".into(),
                    organizer_id: "org-1".into(),
                    meeting_data: Some(serde_json::json!({
                        "meetingCode": "987654321000",
                        "passcode": "abc123"
                    })),
                });
                state.mode.demo = false;
                state.calendar_events.push(chatsvc::CalendarEvent {
                    object_id: "evt-sync".into(),
                    subject: "Sprint sync".into(),
                    thread_id: Some("19:meeting_sync@thread.v2".into()),
                    join_url: Some("https://teams.microsoft.com/meet/987654321000?p=abc123".into()),
                    organizer_name: Some("Jonas Ortega".into()),
                    location: Some("Conf Room B".into()),
                    dial_in: Some(chatsvc::DialIn {
                        toll_number: "+49 30 5550100".into(),
                        conference_id: "111 222 333".into(),
                        toll_free_number: Some("+49 800 5550199".into()),
                        dialin_url: Some("https://dialin.teams.microsoft.com/sync".into()),
                    }),
                    ..Default::default()
                });

                // Open people first, then open meeting info: people must close.
                state.toggle_call_people(cx);
                assert!(state.call.as_ref().unwrap().people_open);

                state.toggle_call_meeting_info(cx);
                let call = state.call.as_ref().unwrap();
                assert!(call.meeting_info_open);
                assert!(!call.people_open);
                assert!(!call.chat_open);
                assert_eq!(call.meeting_info.organizer.as_deref(), Some("Jonas Ortega"));
                assert_eq!(call.meeting_info.location.as_deref(), Some("Conf Room B"));
                assert_eq!(
                    call.meeting_info.meeting_code.as_deref(),
                    Some("987654321000")
                );
                assert_eq!(call.meeting_info.passcode.as_deref(), Some("abc123"));
                let copy = call.meeting_info.copy_text().expect("copy text");
                assert!(copy.contains("+49 30 5550100,,111 222 333#"));
                assert!(copy.contains("+49 800 5550199,,111 222 333#"));

                // Reopening people closes meeting info.
                state.toggle_call_people(cx);
                let call = state.call.as_ref().unwrap();
                assert!(call.people_open);
                assert!(!call.meeting_info_open);
            });
        });
    }

    #[gpui_kit::test]
    fn meeting_info_matches_channel_chat_join_and_refreshes_when_calendar_arrives(
        cx: &mut TestAppContext,
    ) {
        let app = app_with_chats(cx);
        let (handle, _control) = calling::call_channel();
        cx.update(|cx| {
            app.update(cx, |state, cx| {
                let model = CallModel::meeting("Channel standup", true);
                state.begin_call(
                    handle,
                    model,
                    Some("19:chan_abc@thread.tacv2".into()),
                    cx,
                );
                state.mode.demo = false;
                // Chat join: no explicit_join_url, only MeetingTarget with real post message_id.
                state.call.as_mut().unwrap().meeting_target = Some(calling::MeetingTarget {
                    thread_id: "19:chan_abc@thread.tacv2".into(),
                    message_id: Some("1735140000111".into()),
                    tenant_id: "tenant-1".into(),
                    organizer_id: "org-1".into(),
                    meeting_data: None,
                });

                // Open panel before calendar sync arrives.
                state.toggle_call_meeting_info(cx);
                assert!(state.call.as_ref().unwrap().meeting_info_open);
                assert!(state.call.as_ref().unwrap().meeting_info.dial_in.is_none());

                // Calendar poll lands with two meetings in the same channel: a sibling post and
                // our post (even on teams.cloud.microsoft). Only ours should match and populate
                // the already-open panel immediately.
                let now = chrono::Utc::now();
                state.apply_calendar(
                    vec![
                        chatsvc::CalendarEvent {
                            object_id: "evt-sibling".into(),
                            subject: "Other channel sync".into(),
                            start: now - chrono::Duration::minutes(5),
                            end: now + chrono::Duration::minutes(25),
                            thread_id: Some("19:chan_abc@thread.tacv2".into()),
                            join_url: Some(
                                "https://teams.microsoft.com/l/meetup-join/19%3achan_abc%40thread.tacv2/1735140000999?context=%7b%22Tid%22%3a%22tenant-1%22%2c%22Oid%22%3a%22org-1%22%7d".into(),
                            ),
                            organizer_name: Some("Wrong Organizer".into()),
                            dial_in: Some(chatsvc::DialIn {
                                toll_number: "+1 555-9999".into(),
                                conference_id: "999 999 999".into(),
                                toll_free_number: None,
                                dialin_url: None,
                            }),
                            ..Default::default()
                        },
                        chatsvc::CalendarEvent {
                            object_id: "evt-ours".into(),
                            subject: "Channel standup".into(),
                            start: now - chrono::Duration::minutes(5),
                            end: now + chrono::Duration::minutes(25),
                            thread_id: Some("19:chan_abc@thread.tacv2".into()),
                            join_url: Some(
                                "https://teams.cloud.microsoft/l/meetup-join/19%3achan_abc%40thread.tacv2/1735140000111?context=%7b%22Tid%22%3a%22tenant-1%22%2c%22Oid%22%3a%22org-1%22%7d".into(),
                            ),
                            organizer_name: Some("Right Organizer".into()),
                            location: Some("Channel Room".into()),
                            dial_in: Some(chatsvc::DialIn {
                                toll_number: "+49 30 7770100".into(),
                                conference_id: "333 444 555".into(),
                                toll_free_number: None,
                                dialin_url: Some("https://dialin.teams.microsoft.com/chan".into()),
                            }),
                            ..Default::default()
                        },
                    ],
                    cx,
                );

                let info = &state.call.as_ref().unwrap().meeting_info;
                assert_eq!(info.organizer.as_deref(), Some("Right Organizer"));
                assert_eq!(info.location.as_deref(), Some("Channel Room"));
                assert_eq!(
                    info.dial_in.as_ref().map(|d| d.toll_number.as_str()),
                    Some("+49 30 7770100")
                );
            });
        });
    }
}
