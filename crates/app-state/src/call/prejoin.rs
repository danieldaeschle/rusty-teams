use calling::{CallCommand, CallSpec, MeetingTarget, MuteCommand};
use gpui_kit::Context;

use super::BackgroundPick;
use super::demo::{DemoCall, demo_guests};
use super::end_screen::join_tone;
use super::model::CallModel;
use crate::app_state::{AppEvent, AppState};

const OPTIONS_META_KEY: &str = "prejoin_options";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum AudioChoice {
    #[default]
    Computer,
    NoAudio,
}

impl AudioChoice {
    pub fn label(self) -> &'static str {
        match self {
            AudioChoice::Computer => app_call_model::i18n::tr_static("calls.model.audio_computer"),
            AudioChoice::NoAudio => app_call_model::i18n::tr_static("calls.model.audio_none"),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JoinOptions {
    pub camera_on: bool,
    pub mic_on: bool,
    pub audio: AudioChoice,
}

impl Default for JoinOptions {
    fn default() -> Self {
        JoinOptions {
            camera_on: false,
            mic_on: true,
            audio: AudioChoice::Computer,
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

    pub fn commands_after_join(&self) -> Vec<CallCommand> {
        if self.audio == AudioChoice::NoAudio {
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
    pub demo: DemoMeeting,
}

#[derive(Debug, Clone)]
struct PreviewDevices {
    camera: calling::DeviceChoice,
    input: calling::DeviceChoice,
    output: calling::DeviceChoice,
}

#[derive(Debug, Clone)]
pub struct PendingJoin {
    devices: PreviewDevices,
    pub id: u64,
    pub join: MeetingJoin,
    pub separate_window: bool,
    pub background: BackgroundPick,
    pub quality: calling::VideoQuality,
}

impl AppState {
    pub fn register_preview_camera(&self, preview: &super::CameraPreview) {
        self.preview_capture
            .replace(preview.capture_handle())
            .release();
    }

    pub fn live_camera_starting(&self) -> bool {
        self.call
            .as_ref()
            .is_some_and(|call| self.camera_starting.get() == Some(call.id))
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
            self.show_call(true, cx);
            return;
        }
        self.prejoin_count += 1;
        self.call_end = None;
        self.prejoin = Some(PendingJoin {
            id: self.prejoin_count,
            join,
            separate_window: self.call.is_some(),
            devices: PreviewDevices {
                camera: self.call_camera.clone(),
                input: self.call_input.clone(),
                output: self.call_output.clone(),
            },
            background: self.call_background.clone(),
            quality: self.call_video_quality,
        });
        self.new_chat = false;
        cx.notify();
    }

    pub fn set_preview_devices(
        &mut self,
        id: u64,
        camera: calling::DeviceChoice,
        input: calling::DeviceChoice,
        output: calling::DeviceChoice,
    ) {
        if let Some(pending) = self.prejoin.as_mut().filter(|join| join.id == id) {
            pending.devices = PreviewDevices {
                camera,
                input,
                output,
            };
        }
    }

    pub fn confirm_prejoin(&mut self, id: u64, options: JoinOptions, cx: &mut Context<Self>) {
        let Some(pending) = self.prejoin.take_if(|pending| pending.id == id) else {
            return;
        };
        let _ = self.store.set_meta(OPTIONS_META_KEY, &options.to_meta());
        self.join_options = options.clone();
        if self.call.is_some() {
            if self.can_join_target(&pending.join.target) {
                self.hold_for_meeting(pending, options, cx);
            } else {
                self.show_call(true, cx);
            }
        } else {
            self.connect_pending(pending, &options, cx);
        }
    }

    pub fn cancel_pending_join(&mut self, id: u64, cx: &mut Context<Self>) -> bool {
        if self
            .prejoin
            .as_ref()
            .is_some_and(|pending| pending.id == id)
        {
            self.cancel_prejoin(cx);
            return true;
        }
        false
    }

    pub fn cancel_prejoin(&mut self, cx: &mut Context<Self>) {
        if self.prejoin.take().is_some() {
            cx.notify();
        }
    }

    pub(super) fn connect_pending(
        &mut self,
        pending: PendingJoin,
        options: &JoinOptions,
        cx: &mut Context<Self>,
    ) {
        // Apply the devices shown in this preview only after Hold is acknowledged.
        // The live meeting may have changed the defaults in the meantime.
        self.save_call_camera(pending.devices.camera);
        self.save_call_input(pending.devices.input);
        self.save_call_output(pending.devices.output);
        let video = pending
            .separate_window
            .then_some((pending.background, pending.quality));
        self.connect_meeting(pending.join, options, video, cx);
    }

    pub(super) fn connect_meeting(
        &mut self,
        join: MeetingJoin,
        options: &JoinOptions,
        video: Option<(BackgroundPick, calling::VideoQuality)>,
        cx: &mut Context<Self>,
    ) {
        let demo = DemoCall::Meeting {
            guests: demo_guests(join.demo.guests),
            lobby: join.demo.lobby,
            organizer: join.demo.organizer,
        };
        let with_video = options.camera_on;
        let Some(handle) =
            self.place_call(CallSpec::Meeting(join.target.clone()), demo, with_video, cx)
        else {
            return;
        };
        let model = CallModel::meeting(&join.title, join.organizer);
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
        self.begin_call(handle, model, join.conversation_id, cx);
        if let Some(call) = self.call.as_mut() {
            call.meeting_target = Some(join.target);
            call.model.audio_off = options.audio == AudioChoice::NoAudio;
        }
        for command in options.commands_after_join() {
            self.send_call_command(command);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui_kit::{AppContext as _, Entity, TestAppContext};

    fn live_meeting(cx: &mut TestAppContext) -> (Entity<AppState>, calling::CallControl) {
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
        let (handle, mut control) = calling::call_channel();
        app.update(cx, |state, cx| {
            state.next_demo_call = Some(handle);
            state.demo_live_meetings();
            state.join_meeting_call("demo-chat-meeting-standup", cx);
            let id = state.prejoin.as_ref().unwrap().id;
            state.confirm_prejoin(id, JoinOptions::default(), cx);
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
}
