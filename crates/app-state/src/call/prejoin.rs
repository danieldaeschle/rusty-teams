use std::sync::Arc;

use calling::call::prejoin::{Attendance, Attendee};
use calling::{CallCommand, CallSpec, MeetingTarget, MuteCommand};
use gpui_kit::Context;
use tokio::sync::watch;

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
pub struct PendingJoin {
    pub id: u64,
    pub join: MeetingJoin,
    attendance: watch::Receiver<Arc<Attendance>>,
}

impl PendingJoin {
    pub fn attendance(&self) -> Arc<Attendance> {
        self.attendance.borrow().clone()
    }
}

impl AppState {
    pub(super) fn stage_meeting_join(&mut self, join: MeetingJoin, cx: &mut Context<Self>) {
        if self.call_elsewhere {
            self.raise_notice(
                app_base::ui_locale::tr("calls.notice.call_elsewhere"),
                None,
                cx,
            );
            return;
        }
        if self.call.is_some() {
            self.show_call(true, cx);
            return;
        }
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
            attendance,
        });
        self.new_chat = false;
        cx.notify();
    }

    pub fn confirm_prejoin(
        &mut self,
        pending_id: u64,
        mut options: JoinOptions,
        mut mic: PrejoinMic,
        cx: &mut Context<Self>,
    ) {
        let Some(pending) = self.prejoin.take_if(|pending| pending.id == pending_id) else {
            return;
        };
        // The roster can arrive between the last preview frame and Join now.
        mic.observe_attendance(pending.attendance().count);
        drop(pending.attendance);
        if let PrejoinMic::Manual(on) = mic {
            options.mic_on = on;
        }
        let _ = self.store.set_meta(OPTIONS_META_KEY, &options.to_meta());
        self.join_options = options.clone();
        options.mic_on = mic.is_on(options.mic_on);
        self.start_meeting(pending.join, Some(&options), cx);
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

    pub(super) fn start_meeting(
        &mut self,
        join: MeetingJoin,
        options: Option<&JoinOptions>,
        cx: &mut Context<Self>,
    ) {
        if self.call.is_some() {
            self.show_call(true, cx);
            return;
        }
        let demo = DemoCall::Meeting {
            guests: demo_guests(join.demo.guests),
            lobby: join.demo.lobby,
            organizer: join.demo.organizer,
        };
        let with_video = options.is_some_and(|options| options.camera_on);
        let Some(handle) =
            self.place_call(CallSpec::Meeting(join.target.clone()), demo, with_video, cx)
        else {
            return;
        };
        let mut model = CallModel::meeting(&join.title, join.organizer);
        model.audio_off = options.is_some_and(|options| options.audio == AudioChoice::NoAudio);
        model.muted = model.audio_off || options.is_some_and(|options| !options.mic_on);
        // Live meetings start muted; the demo audio loop starts unmuted.
        let mute_demo = self.mode.demo && model.muted && !model.audio_off;
        if let Some(tone) = join_tone(model.kind) {
            cx.emit(AppEvent::CallTone(tone));
        }
        self.begin_call(handle, model, join.conversation_id, cx);
        if let Some(call) = self.call.as_mut() {
            call.meeting_target = Some(join.target);
        }
        if mute_demo {
            self.send_call_command(CallCommand::Mute(MuteCommand::Mute));
        }
        for command in options
            .map(JoinOptions::commands_after_join)
            .unwrap_or_default()
        {
            self.send_call_command(command);
        }
    }
}

#[cfg(test)]
mod tests {
    use gpui_kit::AppContext as _;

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
            state.confirm_prejoin(stale_id, options, PrejoinMic::Manual(true), cx);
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
            state.confirm_prejoin(pending.id, JoinOptions::default(), PrejoinMic::Saved, cx);
            assert!(state.call.as_ref().unwrap().model.muted);
            assert!(state.join_options.mic_on);
            assert!(load_join_options(&state.store).mic_on);
        });
        let mute_commands: Vec<_> = std::iter::from_fn(|| control.try_recv_command())
            .filter(|command| matches!(command, CallCommand::Mute(_)))
            .collect();
        assert_eq!(mute_commands, [CallCommand::Mute(MuteCommand::Mute)]);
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
