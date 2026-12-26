use std::cell::RefCell;
use std::rc::Rc;
use std::sync::Arc;

use calling::call::prejoin::{Attendance, Attendee};
use calling::camera::{CameraBinding, CameraStart};
use calling::running_camera::RunningCamera;
use calling::{CallCommand, CallSpec, MeetingTarget, MuteCommand, PreparedCall};
use gpui_kit::Context;
use tokio::sync::watch;

use super::BackgroundPick;
use super::demo::{DemoCall, demo_guests};
use super::end_screen::join_tone;
use super::model::CallModel;
use crate::app_state::{AppEvent, AppState};

const OPTIONS_META_KEY: &str = "prejoin_options";
const MUTE_AT_OTHER_ATTENDEES: usize = 3;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum PrejoinMic {
    #[default]
    Saved,
    AutoMuted,
    Manual(bool),
}

impl PrejoinMic {
    pub fn observe_attendance(&mut self, count: usize) {
        // A falling count or a lost roster must never turn the microphone back on.
        if *self == Self::Saved && count >= MUTE_AT_OTHER_ATTENDEES {
            *self = Self::AutoMuted;
        }
    }

    pub fn is_on(self, saved: bool) -> bool {
        match self {
            Self::Saved => saved,
            Self::AutoMuted => false,
            Self::Manual(on) => on,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum AudioChoice {
    #[default]
    Computer,
    RoomAudio,
    NoAudio,
}

impl AudioChoice {
    pub fn label(self) -> &'static str {
        match self {
            AudioChoice::Computer => app_call_model::i18n::tr_static("calls.model.audio_computer"),
            AudioChoice::RoomAudio => app_call_model::i18n::tr_static("calls.model.audio_room"),
            AudioChoice::NoAudio => app_call_model::i18n::tr_static("calls.model.audio_none"),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JoinOptions {
    pub camera_on: bool,
    pub mic_on: bool,
    pub audio: AudioChoice,
    pub room: Option<graph::MeetingRoom>,
}

impl Default for JoinOptions {
    fn default() -> Self {
        JoinOptions {
            camera_on: false,
            mic_on: true,
            audio: AudioChoice::Computer,
            room: None,
        }
    }
}

impl JoinOptions {
    pub fn to_meta(&self) -> String {
        format!(
            "camera={}\nmic={}",
            u8::from(self.camera_on),
            u8::from(self.mic_on)
        )
    }

    pub fn from_meta(text: &str) -> Self {
        let mut options = JoinOptions::default();
        for (key, value) in text.lines().filter_map(|line| line.split_once('=')) {
            match key {
                "camera" => options.camera_on = value == "1",
                "mic" => options.mic_on = value == "1",
                _ => {}
            }
        }
        options
    }

    pub fn audio_off(&self) -> bool {
        matches!(self.audio, AudioChoice::NoAudio | AudioChoice::RoomAudio)
    }

    pub fn commands_after_join(&self) -> Vec<CallCommand> {
        if self.audio_off() {
            return vec![CallCommand::DisableAudio];
        }
        if self.mic_on {
            vec![CallCommand::Mute(MuteCommand::Unmute)]
        } else {
            Vec::new()
        }
    }
}

pub fn load_join_options(store: &store::Store) -> JoinOptions {
    store
        .meta(OPTIONS_META_KEY)
        .ok()
        .flatten()
        .map(|text| JoinOptions::from_meta(&text))
        .unwrap_or_default()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DemoMeeting {
    pub guests: usize,
    pub lobby: bool,
    pub organizer: bool,
}

#[derive(Debug, Clone)]
pub struct MeetingJoin {
    pub target: MeetingTarget,
    pub title: String,
    pub organizer: bool,
    pub conversation_id: Option<String>,
    pub join_url: Option<String>,
    pub demo: DemoMeeting,
}

#[derive(Debug, Clone)]
struct PreviewDevices {
    camera: calling::DeviceChoice,
    binding: Option<CameraBinding>,
    input: calling::DeviceChoice,
    output: calling::DeviceChoice,
}

#[derive(Debug, Clone)]
pub struct PendingJoin {
    devices: PreviewDevices,
    /// Shared by the clones the views hold. The join is taken back once none is left.
    prepared: Rc<RefCell<Option<PreparedCall>>>,
    pub id: u64,
    pub join: MeetingJoin,
    pub separate_window: bool,
    pub background: BackgroundPick,
    pub quality: calling::VideoQuality,
    attendance: watch::Receiver<Arc<Attendance>>,
}

pub(crate) struct ConfirmedJoin {
    prepared: Option<PreparedCall>,
    camera: CameraStart,
    devices: PreviewDevices,
    join: MeetingJoin,
    video: Option<(BackgroundPick, calling::VideoQuality)>,
}

impl PendingJoin {
    pub fn attendance(&self) -> Arc<Attendance> {
        self.attendance.borrow().clone()
    }

    fn camera_start(&self, camera_on: bool) -> CameraStart {
        if !camera_on {
            return CameraStart::Off;
        }
        // A separate preview can outlive its original call. Even if Hold is
        // no longer needed, never re-resolve its choice after Join.
        if self.separate_window {
            return self
                .devices
                .binding
                .clone()
                .map_or(CameraStart::Off, CameraStart::Preview);
        }
        CameraStart::Saved
    }
}

impl AppState {
    pub fn register_preview_camera(&self, preview: &super::CameraPreview) {
        self.preview_capture
            .replace(preview.capture_handle())
            .release();
    }

    pub fn live_camera_starting(&self) -> bool {
        self.call.as_ref().is_some_and(|call| {
            self.camera_starting.get() == Some(call.id) || call.video.camera_pick_pending()
        })
    }

    pub(super) fn stage_meeting_join(&mut self, join: MeetingJoin, cx: &mut Context<Self>) {
        if self.call_elsewhere {
            self.raise_notice(
                app_base::ui_locale::tr("calls.notice.call_elsewhere"),
                None,
                cx,
            );
            return;
        }
        if self.call.is_some() && !self.can_join_target(&join.target) {
            self.keep_call_instead_of(&join.target, cx);
            return;
        }
        let prepared = self
            .call_launcher
            .as_ref()
            .filter(|_| self.call.is_none() && !self.mode.demo && !self.mode.read_only)
            .and_then(|launcher| launcher.prepare_meeting(join.target.clone()));
        self.prejoin_count += 1;
        self.call_end = None;
        let (updates, attendance) = watch::channel(Arc::default());
        if self.mode.demo {
            let people: Vec<_> = demo_guests(join.demo.guests)
                .into_iter()
                .map(|(mri, name)| Attendee {
                    user_id: mri.strip_prefix("8:orgid:").map(str::to_owned),
                    name,
                })
                .collect();
            updates.send_replace(Arc::new(Attendance {
                count: people.len(),
                people,
            }));
        } else if !self.mode.read_only
            && let Some(launcher) = self.call_launcher.clone()
        {
            let target = join.target.clone();
            let live_url = self
                .running_meeting(&target.thread_id)
                .and_then(|meeting| meeting.prejoin_url(&target));
            crate::runtime::handle().spawn(async move {
                launcher.watch_prejoin(target, live_url, updates).await;
            });
        }
        self.prejoin = Some(PendingJoin {
            id: self.prejoin_count,
            join,
            separate_window: self.call.is_some(),
            prepared: Rc::new(RefCell::new(prepared)),
            devices: PreviewDevices {
                camera: self.call_camera.clone(),
                binding: None,
                input: self.call_input.clone(),
                output: self.call_output.clone(),
            },
            attendance,
            background: self.call_background.clone(),
            quality: self.call_video_quality,
        });
        self.new_chat = false;
        self.sync_video_wants();
        cx.notify();
    }

    pub fn adopt_preview_camera_list(
        &mut self,
        preview: &calling::DeviceChoice,
        cameras: &[calling::CameraDevice],
    ) -> calling::DeviceChoice {
        // The preview picker may have changed independently while enumeration ran.
        self.adopt_camera_list(cameras);
        calling::camera::migrated_camera_choice(preview, cameras).unwrap_or_else(|| preview.clone())
    }

    pub fn set_preview_devices(
        &mut self,
        id: u64,
        camera: calling::DeviceChoice,
        binding: Option<CameraBinding>,
        input: calling::DeviceChoice,
        output: calling::DeviceChoice,
    ) {
        if let Some(pending) = self.prejoin.as_mut().filter(|join| join.id == id) {
            pending.devices = PreviewDevices {
                camera,
                binding,
                input,
                output,
            };
        }
    }

    /// `running` is the preview's open camera; it goes off unless the call takes it.
    pub fn confirm_prejoin(
        &mut self,
        id: u64,
        mut options: JoinOptions,
        mut mic: PrejoinMic,
        running: Option<RunningCamera>,
        cx: &mut Context<Self>,
    ) {
        if options.audio == AudioChoice::RoomAudio
            && options
                .room
                .as_ref()
                .is_none_or(|room| room.address.trim().is_empty())
        {
            return;
        }
        let Some(pending) = self.prejoin.take_if(|pending| pending.id == id) else {
            return;
        };
        // The roster can arrive between the last preview frame and Join now.
        mic.observe_attendance(pending.attendance().count);
        let camera = pending.camera_start(options.camera_on);
        drop(pending.attendance);
        let pending = ConfirmedJoin {
            prepared: pending.prepared.take(),
            camera,
            devices: pending.devices,
            join: pending.join,
            video: pending
                .separate_window
                .then_some((pending.background, pending.quality)),
        };
        if let PrejoinMic::Manual(on) = mic {
            options.mic_on = on;
        }
        let _ = self.store.set_meta(OPTIONS_META_KEY, &options.to_meta());
        let mut saved = options.clone();
        if saved.audio == AudioChoice::RoomAudio {
            // Room audio is chosen per meeting so the next call never auto-invites a past room.
            saved.audio = AudioChoice::Computer;
        }
        saved.room = None;
        self.join_options = saved;
        options.mic_on = mic.is_on(options.mic_on);
        if self.call.is_some() {
            if self.can_join_target(&pending.join.target) {
                self.hold_for_meeting(pending, options, cx);
            } else {
                self.keep_call_instead_of(&pending.join.target, cx);
            }
        } else {
            self.connect_pending(pending, &options, running, cx);
        }
    }

    pub fn cancel_prejoin(&mut self, pending_id: u64, cx: &mut Context<Self>) -> bool {
        if self
            .prejoin
            .take_if(|pending| pending.id == pending_id)
            .is_none()
        {
            return false;
        }
        cx.notify();
        true
    }

    pub(super) fn connect_pending(
        &mut self,
        pending: ConfirmedJoin,
        options: &JoinOptions,
        running: Option<RunningCamera>,
        cx: &mut Context<Self>,
    ) {
        // Apply the devices shown in this preview only after Hold is acknowledged.
        // The live meeting may have changed the defaults in the meantime.
        let camera = match (pending.camera, running) {
            (CameraStart::Saved, Some(running)) => CameraStart::Running(running),
            (camera, _) => camera,
        };
        self.save_call_camera(pending.devices.camera);
        self.save_call_input(pending.devices.input);
        self.save_call_output(pending.devices.output);
        let prepared = pending.prepared;
        self.connect_meeting(pending.join, options, pending.video, camera, prepared, cx);
    }

    pub(super) fn connect_meeting(
        &mut self,
        join: MeetingJoin,
        options: &JoinOptions,
        video: Option<(BackgroundPick, calling::VideoQuality)>,
        camera: CameraStart,
        prepared: Option<PreparedCall>,
        cx: &mut Context<Self>,
    ) {
        let demo = DemoCall::Meeting {
            guests: demo_guests(join.demo.guests),
            lobby: join.demo.lobby,
            organizer: join.demo.organizer,
        };
        let preview_bound = matches!(camera, CameraStart::Preview(_));
        let joined = match prepared.filter(|_| !self.call_elsewhere) {
            Some(prepared) => prepared
                .join(camera, self.call_camera.clone())
                .map(|(handle, click)| (handle, Some(click))),
            None => Err(camera),
        };
        let placed = joined.or_else(|camera| {
            self.place_call(CallSpec::Meeting(join.target.clone()), demo, camera, cx)
                .map(|handle| (handle, None))
                .ok_or(())
        });
        let Ok((handle, click)) = placed else {
            return;
        };
        let mut model = CallModel::meeting(&join.title, join.organizer);
        model.audio_off = options.audio_off();
        model.muted = model.audio_off || !options.mic_on;
        // Live meetings start muted; the demo audio loop starts unmuted.
        let mute_demo = self.mode.demo && model.muted && !model.audio_off;
        if let Some(tone) = join_tone(model.kind) {
            cx.emit(AppEvent::CallTone(tone));
        }
        if self.call.is_some() {
            self.park_meeting();
        }
        if let Some((background, quality)) = video {
            self.save_call_background(background);
            self.call_video_quality = quality;
            super::actions::save_video_quality(&self.store, quality);
        }
        let join_url = join.join_url.clone();
        self.begin_call_with_camera(handle, model, join.conversation_id, preview_bound, cx);
        let info = self.build_meeting_info(
            join_url.as_deref(),
            Some(&join.target),
            self.call
                .as_ref()
                .and_then(|call| call.conversation_id.as_deref()),
        );
        if let Some(call) = self.call.as_mut() {
            call.meeting_target = Some(join.target);
            call.explicit_join_url = join_url;
            call.meeting_info = info;
            if options.audio == AudioChoice::RoomAudio
                && let Some(room) = &options.room
            {
                call.pending_room = Some((room.address.clone(), room.name.clone()));
            }
        }
        if mute_demo {
            self.send_call_command(CallCommand::Mute(MuteCommand::Mute));
        }
        for command in options.commands_after_join() {
            self.send_call_command(command);
        }
        if let Some(click) = click {
            click.send();
        }
    }

    /// Resolves the Teams Room mailbox to its directory object id and invites it into the live
    /// meeting once the local device has joined without audio.
    pub(super) fn invite_room_to_call(
        &mut self,
        call_id: u64,
        address: String,
        display_name: String,
        cx: &mut Context<Self>,
    ) {
        let receiver = self.room_user_id(address.clone());
        cx.spawn(async move |this, cx| {
            let user_id = receiver.await.ok().flatten();
            this.update(cx, |state, cx| {
                if let Some(held) = state.held_call.as_mut().filter(|held| held.id == call_id) {
                    if !held.pending_leave {
                        held.pending_room = Some((address, display_name));
                    }
                    return;
                }
                let Some(call) = state.call.as_mut().filter(|call| {
                    call.id == call_id
                        && !call.pending_leave
                        && call.pending_move.is_none()
                        && call.model.ended_reason().is_none()
                }) else {
                    return;
                };
                if call.model.lobby
                    || call.model.hold == calling::HoldState::Local
                    || !matches!(call.model.state, calling::CallState::Connected { .. })
                {
                    // Entered lobby or began reconnecting while lookup was in flight: keep the
                    // room queued so it invites once connected and admitted.
                    call.pending_room = Some((address, display_name));
                    return;
                }
                let Some(user_id) = user_id else {
                    state.raise_notice(
                        app_base::ui_locale::tr_with(
                            "calls.notice.room_invite_failed",
                            &[("room", display_name.as_str())],
                        ),
                        None,
                        cx,
                    );
                    return;
                };
                let mri = if user_id.starts_with("8:") {
                    user_id.clone()
                } else {
                    format!("8:orgid:{user_id}")
                };
                let bare_id = mri.strip_prefix("8:orgid:").unwrap_or(user_id.as_str());
                if let Some(existing) = call.model.tiles.iter_mut().find(|tile| {
                    tile.mri.eq_ignore_ascii_case(&mri)
                        || tile
                            .user_id
                            .as_deref()
                            .is_some_and(|existing_id| existing_id.eq_ignore_ascii_case(bare_id))
                }) {
                    if existing.state != super::model::TileState::Left {
                        // Room is already in the meeting, waiting in the lobby, or invited.
                        return;
                    }
                    existing.state = super::model::TileState::Invited;
                    existing.invited = true;
                } else {
                    call.model
                        .tiles
                        .push(super::model::Tile::invited(&mri, &display_name));
                }
                let callee = calling::Callee { mri, display_name };
                cx.emit(AppEvent::Call);
                cx.notify();
                state.send_call_command(CallCommand::Invite {
                    callees: vec![callee],
                    group_thread: None,
                });
            })
            .ok();
        })
        .detach();
    }
}

#[cfg(test)]
mod tests {
    use gpui_kit::{AppContext as _, Entity, TestAppContext};

    use super::*;
    use crate::app_state::Mode;

    fn demo_app(cx: &mut gpui_kit::TestAppContext) -> gpui_kit::Entity<AppState> {
        cx.update(gpui_kit::init);
        let store = Arc::new(store::Store::open_in_memory().unwrap());
        let mode = Mode {
            demo: true,
            ..Mode::default()
        };
        cx.update(|cx| cx.new(|_| AppState::new(store, mode)))
    }

    #[test]
    fn a_third_attendee_mutes_the_preview_but_only_the_user_can_unmute() {
        let mut mic = PrejoinMic::default();
        mic.observe_attendance(2);
        assert!(mic.is_on(true));
        assert!(!mic.is_on(false));
        mic.observe_attendance(3);
        assert!(!mic.is_on(true));
        mic.observe_attendance(0);
        assert!(!mic.is_on(true));
        mic = PrejoinMic::Manual(true);
        mic.observe_attendance(4);
        assert!(mic.is_on(false));
    }

    #[gpui_kit::test]
    fn a_stale_preview_cannot_join_or_cancel_its_replacement(cx: &mut gpui_kit::TestAppContext) {
        let app = demo_app(cx);
        app.update(cx, |state, cx| {
            state.start_meet_now(cx);
            let first = state.prejoin.as_ref().unwrap();
            let stale_id = first.id;
            let mut replacement = first.join.clone();
            replacement.target.thread_id = "demo-replacement".into();
            state.stage_meeting_join(replacement, cx);
            let current_id = state.prejoin.as_ref().unwrap().id;
            assert_ne!(stale_id, current_id);

            let options = JoinOptions {
                camera_on: true,
                ..JoinOptions::default()
            };
            state.confirm_prejoin(stale_id, options, PrejoinMic::Manual(true), None, cx);
            assert!(state.call.is_none());
            assert_eq!(state.join_options, JoinOptions::default());
            assert_eq!(state.store.meta(OPTIONS_META_KEY).unwrap(), None);
            assert!(!state.cancel_prejoin(stale_id, cx));
            assert_eq!(state.prejoin.as_ref().unwrap().id, current_id);
            assert!(state.cancel_prejoin(current_id, cx));
            assert!(state.prejoin.is_none());
        });
    }

    #[gpui_kit::test]
    fn join_checks_the_latest_count_without_saving_an_automatic_mute(
        cx: &mut gpui_kit::TestAppContext,
    ) {
        let app = demo_app(cx);
        let (handle, mut control) = calling::call_channel();
        app.update(cx, |state, cx| {
            state.next_demo_call = Some(handle);
            state.start_meet_now(cx);
            let pending = state.prejoin.as_ref().unwrap();
            assert!(pending.attendance().count >= 3);
            state.confirm_prejoin(
                pending.id,
                JoinOptions::default(),
                PrejoinMic::Saved,
                None,
                cx,
            );
            assert!(state.call.as_ref().unwrap().model.muted);
            assert!(state.join_options.mic_on);
            assert!(load_join_options(&state.store).mic_on);
        });
        let mute_commands: Vec<_> = std::iter::from_fn(|| control.try_recv_command())
            .filter(|command| matches!(command, CallCommand::Mute(_)))
            .collect();
        assert_eq!(mute_commands, [CallCommand::Mute(MuteCommand::Mute)]);
    }

    fn live_meeting(cx: &mut TestAppContext) -> (Entity<AppState>, calling::CallControl) {
        let app = demo_app(cx);
        let (handle, mut control) = calling::call_channel();
        app.update(cx, |state, cx| {
            state.next_demo_call = Some(handle);
            state.demo_live_meetings();
            state.join_meeting_call("demo-chat-meeting-standup", cx);
            let id = state.prejoin.as_ref().unwrap().id;
            state.confirm_prejoin(id, JoinOptions::default(), PrejoinMic::Saved, None, cx);
            state.apply_call_update(
                1,
                calling::CallUpdate::State(calling::CallState::Connected {
                    since: std::time::Instant::now(),
                }),
                cx,
            );
            while control.try_recv_command().is_some() {}
        });
        (app, control)
    }

    #[gpui_kit::test]
    fn migrating_a_live_index_keeps_a_new_preview_default(cx: &mut TestAppContext) {
        use calling::DeviceChoice;
        let (app, _first) = live_meeting(cx);
        app.update(cx, |state, cx| {
            state.save_call_camera(DeviceChoice::Device("1".into()));
            state.join_chat_meeting("demo-chat-meeting-retro", cx);
            let cameras = ["front", "rear"].map(|name| calling::CameraDevice {
                key: name.into(),
                name: name.into(),
                dshow_alias: None,
            });
            let preview = state.adopt_preview_camera_list(&DeviceChoice::SystemDefault, &cameras);
            assert_eq!(preview, DeviceChoice::SystemDefault);
            assert_eq!(state.call_camera, DeviceChoice::Device("rear".into()));
            let binding = CameraBinding::for_capture("front".into()).unwrap();
            state.set_preview_devices(
                state.prejoin.as_ref().unwrap().id,
                preview,
                Some(binding.clone()),
                DeviceChoice::SystemDefault,
                DeviceChoice::SystemDefault,
            );
            assert_eq!(
                state.prejoin.as_ref().unwrap().camera_start(true),
                CameraStart::Preview(binding)
            );
        });
    }

    #[gpui_kit::test]
    fn deferred_join_keeps_the_preview_binding_and_never_replays_a_saved_pick(
        cx: &mut TestAppContext,
    ) {
        use crate::call::meeting_switch::MeetingSwitch;
        use calling::{CallUpdate, DeviceChoice, HoldState};
        let (app, mut first) = live_meeting(cx);
        let (handle, mut second) = calling::call_channel();
        app.update(cx, |state, cx| {
            state.next_demo_call = Some(handle);
            state.join_chat_meeting("demo-chat-meeting-retro", cx);
            let pending = state.prejoin.as_ref().unwrap();
            assert_eq!(pending.camera_start(true), CameraStart::Off);
            let id = pending.id;
            let binding = CameraBinding::for_capture("preview".into()).unwrap();
            let preference = DeviceChoice::Device("preview".into());
            state.set_preview_devices(
                id,
                preference.clone(),
                Some(binding.clone()),
                DeviceChoice::SystemDefault,
                DeviceChoice::SystemDefault,
            );
            state.confirm_prejoin(
                id,
                JoinOptions {
                    camera_on: true,
                    ..Default::default()
                },
                PrejoinMic::Saved,
                None,
                cx,
            );
            assert_eq!(first.try_recv_command(), Some(CallCommand::HoldForSwitch));
            state.save_call_camera(DeviceChoice::Device("replacement".into()));
            let Some(MeetingSwitch::Join { pending, .. }) = &state.meeting_switch else {
                panic!("waiting for Hold")
            };
            assert_eq!(pending.camera, CameraStart::Preview(binding));
            state.apply_call_update(1, CallUpdate::Hold(HoldState::Local), cx);
            state.apply_call_update(1, CallUpdate::HeldForSwitch, cx);
            assert_eq!(state.call_camera, preference);
            assert!(
                !std::iter::from_fn(|| second.try_recv_command())
                    .any(|cmd| matches!(cmd, CallCommand::SelectCamera(_)))
            );
        });
    }

    #[gpui_kit::test]
    fn prepared_join_respects_auto_mute_without_changing_the_saved_choice(cx: &mut TestAppContext) {
        let app = demo_app(cx);
        app.update(cx, |state, cx| {
            state.demo_live_meetings();
            state.join_meeting_call("demo-chat-meeting-standup", cx);
            let pending = state.prejoin.as_ref().unwrap();
            assert!(pending.attendance().count >= 3);
            let (prepared, mut control) = PreparedCall::new();
            pending.prepared.replace(Some(prepared));
            state.confirm_prejoin(
                pending.id,
                JoinOptions::default(),
                PrejoinMic::Saved,
                None,
                cx,
            );
            assert!(state.call.as_ref().unwrap().model.muted);
            assert!(load_join_options(&state.store).mic_on);
            let commands: Vec<_> = std::iter::from_fn(|| control.try_recv_command()).collect();
            assert!(commands.contains(&CallCommand::Mute(MuteCommand::Mute)));
            assert!(!commands.contains(&CallCommand::Mute(MuteCommand::Unmute)));
        });
    }

    #[gpui_kit::test]
    fn the_prepared_join_is_used_by_the_click_and_taken_back_by_cancel(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let app = cx.update(|cx| {
            cx.new(|_| {
                AppState::new(
                    std::sync::Arc::new(store::Store::open_in_memory().unwrap()),
                    crate::app_state::Mode {
                        demo: true,
                        ..Default::default()
                    },
                )
            })
        });
        app.update(cx, |state, cx| {
            state.demo_live_meetings();
            let open = |state: &mut AppState, cx: &mut Context<AppState>| {
                state.join_meeting_call("demo-chat-meeting-standup", cx);
                let (prepared, control) = PreparedCall::new();
                let pending = state.prejoin.as_ref().unwrap();
                assert!(pending.prepared.borrow().is_none(), "nothing in demo mode");
                pending.prepared.replace(Some(prepared));
                (pending.id, control)
            };
            let (cancel_id, mut cancelled) = open(state, cx);
            assert!(state.cancel_prejoin(cancel_id, cx));
            assert_eq!(cancelled.try_recv_command(), Some(CallCommand::Hangup));

            let (id, mut joined) = open(state, cx);
            assert!(state.prejoin.as_ref().unwrap().attendance().count >= 3);
            state.confirm_prejoin(
                id,
                JoinOptions::default(),
                PrejoinMic::Manual(true),
                None,
                cx,
            );
            assert!(state.call.is_some());
            let commands: Vec<_> = std::iter::from_fn(|| joined.try_recv_command()).collect();
            assert!(!commands.contains(&CallCommand::Hangup));
            assert!(commands.contains(&CallCommand::Mute(MuteCommand::Unmute)));
        });
    }

    #[gpui_kit::test]
    fn preview_yields_until_the_live_camera_reports_its_state(cx: &mut TestAppContext) {
        let (app, mut control) = live_meeting(cx);
        app.update(cx, |state, cx| {
            state.join_chat_meeting("demo-chat-meeting-retro", cx);
            assert!(state.prejoin.as_ref().unwrap().separate_window);
            state
                .call
                .as_mut()
                .unwrap()
                .model
                .cameras
                .push(calling::CameraDevice {
                    key: "camera".into(),
                    name: "Camera".into(),
                    dshow_alias: None,
                });
            state.toggle_call_camera(cx);
            assert_eq!(
                control.try_recv_command(),
                Some(CallCommand::SetCamera(true))
            );
            assert!(state.live_camera_starting());
            assert!(!state.call.as_ref().unwrap().model.camera_on);
            state.apply_call_update(1, calling::CallUpdate::Camera(false), cx);
            assert!(!state.live_camera_starting());
            state.toggle_call_camera(cx);
            state.apply_call_update(1, calling::CallUpdate::Camera(true), cx);
            assert!(!state.live_camera_starting());
            assert!(state.call.as_ref().unwrap().model.camera_on);
            for key in ["front", "rear"] {
                state.select_call_camera(calling::DeviceChoice::Device(key.into()), cx);
            }
            assert!(state.live_camera_starting());
            control.video.finish_camera_pick();
            assert!(state.live_camera_starting());
            control.video.finish_camera_pick();
            assert!(!state.live_camera_starting());
        });
    }

    #[gpui_kit::test]
    fn breakout_room_stays_active_to_handle_room_closure(cx: &mut TestAppContext) {
        let (app, mut control) = live_meeting(cx);
        app.update(cx, |state, cx| {
            let call = state.call.as_mut().unwrap();
            call.model.breakout = Some(crate::call::model::BreakoutState {
                main: call.meeting_target.clone(),
                main_title: "Standup".into(),
                room_name: "Room".into(),
            });
            state.join_chat_meeting("demo-chat-meeting-retro", cx);
            assert!(state.prejoin.is_none());
            assert!(!state.can_join_another_meeting());
            assert_eq!(control.try_recv_command(), None);
        });
    }

    #[test]
    fn options_survive_a_round_trip_through_the_store_text() {
        let options = JoinOptions {
            camera_on: true,
            mic_on: false,
            audio: AudioChoice::Computer,
            room: None,
        };
        assert_eq!(JoinOptions::from_meta(&options.to_meta()), options);
    }

    #[test]
    fn empty_or_garbage_text_gives_the_defaults() {
        assert_eq!(JoinOptions::from_meta(""), JoinOptions::default());
        assert_eq!(JoinOptions::from_meta("junk\nmic"), JoinOptions::default());
    }

    #[test]
    fn computer_audio_unmutes_only_when_the_mic_is_on() {
        let default = JoinOptions::default();
        assert_eq!(
            default.commands_after_join(),
            vec![CallCommand::Mute(MuteCommand::Unmute)]
        );
        let muted = JoinOptions {
            mic_on: false,
            ..default
        };
        assert_eq!(muted.commands_after_join(), Vec::<CallCommand>::new());
    }

    #[test]
    fn without_audio_only_the_audio_is_switched_off() {
        let options = JoinOptions {
            audio: AudioChoice::NoAudio,
            ..JoinOptions::default()
        };
        assert_eq!(
            options.commands_after_join(),
            vec![CallCommand::DisableAudio]
        );
    }

    #[test]
    fn room_audio_disables_local_audio_just_like_no_audio() {
        let options = JoinOptions {
            audio: AudioChoice::RoomAudio,
            ..JoinOptions::default()
        };
        assert!(options.audio_off());
        assert_eq!(
            options.commands_after_join(),
            vec![CallCommand::DisableAudio]
        );
    }

    #[gpui_kit::test]
    fn room_audio_requires_a_selected_room_and_invites_it_once_connected(cx: &mut TestAppContext) {
        let app = demo_app(cx);
        let (handle, mut control) = calling::call_channel();
        app.update(cx, |state, cx| {
            state.next_demo_call = Some(handle);
            state.demo_live_meetings();
            state.join_meeting_call("demo-chat-meeting-standup", cx);
            let pending_id = state.prejoin.as_ref().unwrap().id;

            // Without a picked room, confirm_prejoin stays on the pre-join screen.
            state.confirm_prejoin(
                pending_id,
                JoinOptions {
                    audio: AudioChoice::RoomAudio,
                    room: None,
                    ..JoinOptions::default()
                },
                PrejoinMic::Saved,
                None,
                cx,
            );
            assert!(state.call.is_none());
            assert!(state.prejoin.is_some());

            let room = crate::demo::meeting_rooms().into_iter().next().unwrap();
            state.confirm_prejoin(
                pending_id,
                JoinOptions {
                    audio: AudioChoice::RoomAudio,
                    room: Some(room.clone()),
                    ..JoinOptions::default()
                },
                PrejoinMic::Saved,
                None,
                cx,
            );
            let call = state.call.as_ref().unwrap();
            assert!(call.model.audio_off);
            assert!(call.model.muted);
            assert_eq!(
                call.pending_room.as_ref(),
                Some(&(room.address.clone(), room.name.clone()))
            );
            // Room audio is per-meeting and does not persist into future join defaults.
            assert_eq!(state.join_options.audio, AudioChoice::Computer);
            assert!(state.join_options.room.is_none());
        });

        let initial_commands: Vec<_> = std::iter::from_fn(|| control.try_recv_command()).collect();
        assert!(initial_commands.contains(&CallCommand::DisableAudio));
        assert!(
            !initial_commands
                .iter()
                .any(|command| matches!(command, CallCommand::Invite { .. }))
        );

        app.update(cx, |state, cx| {
            state.apply_call_update(
                1,
                calling::CallUpdate::State(calling::CallState::Connected {
                    since: std::time::Instant::now(),
                }),
                cx,
            );
        });
        cx.run_until_parked();

        let after_connect: Vec<_> = std::iter::from_fn(|| control.try_recv_command()).collect();
        assert_eq!(after_connect.len(), 1);
        match &after_connect[0] {
            CallCommand::Invite {
                callees,
                group_thread,
            } => {
                assert!(group_thread.is_none());
                assert_eq!(callees.len(), 1);
                assert!(callees[0].mri.starts_with("8:orgid:demo-room-"));
                assert_eq!(
                    callees[0].display_name,
                    crate::demo::meeting_rooms()[0].name
                );
            }
            other => panic!("expected room Invite command, got {other:?}"),
        }
    }

    #[gpui_kit::test]
    fn the_room_is_invited_after_the_meeting_was_on_hold(cx: &mut TestAppContext) {
        let app = demo_app(cx);
        let (handle, mut control) = calling::call_channel();
        let room = crate::demo::meeting_rooms().into_iter().next().unwrap();
        app.update(cx, |state, cx| {
            state.next_demo_call = Some(handle);
            state.demo_live_meetings();
            state.join_meeting_call("demo-chat-meeting-standup", cx);
            let pending_id = state.prejoin.as_ref().unwrap().id;
            state.confirm_prejoin(
                pending_id,
                JoinOptions {
                    audio: AudioChoice::RoomAudio,
                    room: Some(room.clone()),
                    ..JoinOptions::default()
                },
                PrejoinMic::Saved,
                None,
                cx,
            );
            state.apply_call_update(
                1,
                calling::CallUpdate::State(calling::CallState::Connected {
                    since: std::time::Instant::now(),
                }),
                cx,
            );
            // The user goes to another meeting before the room is found.
            state.held_call = state.call.take();
        });
        cx.run_until_parked();
        let invites = |control: &mut calling::CallControl| {
            std::iter::from_fn(|| control.try_recv_command())
                .filter(|command| matches!(command, CallCommand::Invite { .. }))
                .count()
        };
        assert_eq!(invites(&mut control), 0);

        app.update(cx, |state, cx| {
            state.call = state.held_call.take();
            state.apply_call_update(1, calling::CallUpdate::Hold(calling::HoldState::Local), cx);
        });
        cx.run_until_parked();
        assert_eq!(invites(&mut control), 0);

        app.update(cx, |state, cx| {
            state.apply_call_update(1, calling::CallUpdate::Hold(calling::HoldState::Active), cx);
        });
        cx.run_until_parked();
        assert_eq!(invites(&mut control), 1);
    }

    #[gpui_kit::test]
    fn room_audio_waits_for_lobby_admission_and_skips_already_present_or_left_call(
        cx: &mut TestAppContext,
    ) {
        let app = demo_app(cx);
        let (handle, mut control) = calling::call_channel();
        let room = crate::demo::meeting_rooms().into_iter().next().unwrap();
        app.update(cx, |state, cx| {
            state.next_demo_call = Some(handle);
            state.demo_live_meetings();
            state.join_meeting_call("demo-chat-meeting-standup", cx);
            let pending_id = state.prejoin.as_ref().unwrap().id;
            state.confirm_prejoin(
                pending_id,
                JoinOptions {
                    audio: AudioChoice::RoomAudio,
                    room: Some(room.clone()),
                    ..JoinOptions::default()
                },
                PrejoinMic::Saved,
                None,
                cx,
            );
            while control.try_recv_command().is_some() {}

            // Waiting in the lobby must not invite the room yet.
            state.apply_call_update(1, calling::CallUpdate::Lobby(true), cx);
            state.apply_call_update(
                1,
                calling::CallUpdate::State(calling::CallState::Connected {
                    since: std::time::Instant::now(),
                }),
                cx,
            );
        });
        cx.run_until_parked();
        assert_eq!(control.try_recv_command(), None);

        // If the room is already present in the roster when admitted, do not invite it again.
        app.update(cx, |state, cx| {
            let slug: String = room
                .address
                .chars()
                .map(|character| {
                    if character.is_ascii_alphanumeric() {
                        character.to_ascii_lowercase()
                    } else {
                        '-'
                    }
                })
                .collect();
            let room_mri = format!("8:orgid:demo-room-{slug}");
            state.apply_call_update(
                1,
                calling::CallUpdate::Roster(vec![calling::RosterEntry {
                    mri: room_mri,
                    display_name: room.name.clone(),
                    ..calling::RosterEntry::default()
                }]),
                cx,
            );
            state.apply_call_update(1, calling::CallUpdate::Lobby(false), cx);
        });
        cx.run_until_parked();
        assert_eq!(control.try_recv_command(), None);

        // Leaving before connecting clears pending_room and emits no invite.
        let (handle2, mut control2) = calling::call_channel();
        app.update(cx, |state, cx| {
            state.call = None;
            state.next_demo_call = Some(handle2);
            state.join_meeting_call("demo-chat-meeting-standup", cx);
            let pending_id = state.prejoin.as_ref().unwrap().id;
            state.confirm_prejoin(
                pending_id,
                JoinOptions {
                    audio: AudioChoice::RoomAudio,
                    room: Some(room.clone()),
                    ..JoinOptions::default()
                },
                PrejoinMic::Saved,
                None,
                cx,
            );
            while control2.try_recv_command().is_some() {}
            state.leave_call(cx);
            assert!(state.call.as_ref().unwrap().pending_room.is_none());
            state.apply_call_update(
                2,
                calling::CallUpdate::State(calling::CallState::Connected {
                    since: std::time::Instant::now(),
                }),
                cx,
            );
        });
        cx.run_until_parked();
        let commands: Vec<_> = std::iter::from_fn(|| control2.try_recv_command()).collect();
        assert_eq!(commands, [CallCommand::Hangup]);
    }
}
