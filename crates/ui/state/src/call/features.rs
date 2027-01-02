use std::time::Instant;

use calling::{CallCommand, CallSpec, Callee, EndKind, EndReason, HoldState, RecordingKind};
use gpui_kit::*;

use super::alone::AloneStep;
use super::background::BackgroundPick;
use super::demo::DemoCall;
use super::health::HealthBanner;
use super::model::{ActiveCall, BreakoutState, CallKind, CallModel, PendingMove};
use super::recording_menu::RecordAction;
use super::target::plan_for_chat;
use crate::app_state::{AppEvent, AppState};
use crate::data::is_one_on_one;

const DEMO_ROOM_GUESTS: usize = 3;
const SPOKEN_LANGUAGE_META_KEY: &str = "call_spoken_language";
const PICKED_LANGUAGES_META_KEY: &str = "call_spoken_languages_picked";
/// Teams keeps as many in `savedSpokenLanguages`.
const PICKED_LANGUAGES_KEPT: usize = 3;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TransferCandidate {
    pub mri: String,
    pub name: String,
    pub user_id: Option<String>,
    pub chat_id: String,
}

pub fn room_closed_move(call: &ActiveCall, reason: &EndReason) -> Option<PendingMove> {
    let room = call.model.breakout.as_ref()?;
    if call.pending_leave || *reason != EndReason::Remote(EndKind::RoomClosed) {
        return None;
    }
    return_move(room, call.explicit_join_url.clone())
}

/// `None` when the way back to the main meeting is not known.
fn return_move(room: &BreakoutState, explicit_join_url: Option<String>) -> Option<PendingMove> {
    Some(PendingMove {
        target: room.main.clone()?,
        title: room.main_title.clone(),
        breakout: None,
        explicit_join_url,
    })
}

impl AppState {
    pub fn run_call_record_action(&mut self, action: RecordAction, _cx: &mut Context<Self>) {
        let Some(call) = self
            .call
            .as_ref()
            .filter(|call| call.model.action_allowed(action))
        else {
            return;
        };
        let command = match action {
            RecordAction::Start(kind) => CallCommand::StartRecording {
                kind,
                title: call.model.title.clone(),
                language: self.call_spoken_language().to_owned(),
            },
            RecordAction::Stop(scope) => CallCommand::StopRecording { scope },
        };
        self.send_call_command(command);
    }

    pub fn open_call_transcript(&mut self, panel: AnyView, cx: &mut Context<Self>) {
        self.transcript_panel = Some(panel);
        self.breakout_panel = None;
        self.meeting_apps.open = None;
        self.show_call_transcript(cx);
    }

    pub(super) fn show_call_transcript(&mut self, cx: &mut Context<Self>) {
        let Some(call) = self.call.as_mut().filter(|call| {
            call.model.kind == CallKind::Meeting
                || call.model.captions_allowed()
                || call.model.captions_on()
        }) else {
            return;
        };
        call.chat_open = false;
        call.people_open = false;
        call.meeting_info_open = false;
        call.transcript_open = true;
        let start_captions = call.model.captions_allowed() && !call.model.captions_on();
        if start_captions {
            self.send_call_command(CallCommand::SetCaptions(true));
        }
        cx.emit(AppEvent::Call);
        cx.notify();
    }

    pub fn close_call_transcript(&mut self, cx: &mut Context<Self>) {
        if let Some(call) = self.call.as_mut() {
            call.transcript_open = false;
        }
        self.transcript_panel = None;
        cx.emit(AppEvent::Call);
        cx.notify();
    }

    pub fn choose_call_caption_language(&mut self, tag: &str, cx: &mut Context<Self>) {
        let Some(call) = self
            .call
            .as_mut()
            .filter(|call| call.model.is_active() && call.model.kind != CallKind::Test)
        else {
            return;
        };
        call.model.choose_caption_language(tag);
        let start_captions =
            call.model.captions_allowed() && !call.model.captions_on() && !call.model.transcribing;
        self.keep_spoken_language(tag);
        if start_captions {
            self.send_call_command(CallCommand::SetCaptions(true));
        }
        self.send_ready_caption_language();
        cx.notify();
    }

    fn picked_spoken_languages(&self) -> Vec<String> {
        let picked = |key| self.store.meta(key).ok().flatten();
        picked(PICKED_LANGUAGES_META_KEY)
            .or_else(|| picked(SPOKEN_LANGUAGE_META_KEY))
            .iter()
            .flat_map(|tags| tags.split(','))
            .map(str::to_owned)
            .collect()
    }

    fn keep_spoken_language(&self, tag: &str) {
        let mut picked = self.picked_spoken_languages();
        picked.retain(|earlier| earlier != tag);
        picked.insert(0, tag.to_owned());
        picked.truncate(PICKED_LANGUAGES_KEPT);
        let _ = self.store.set_meta(SPOKEN_LANGUAGE_META_KEY, tag);
        let _ = self
            .store
            .set_meta(PICKED_LANGUAGES_META_KEY, &picked.join(","));
    }

    /// Like Teams, tells the organizer and whoever started the transcript.
    pub(super) fn note_heard_language(
        &mut self,
        detection: &calling::LanguageDetection,
        transcript_is_mine: bool,
        cx: &mut Context<Self>,
    ) {
        let app = app_base::ui_locale::active_language();
        // The system knows the region, "de" of the app does not.
        let system = Some(app_base::ui_locale::os_language_tag())
            .filter(|tag| tag.split(['-', '_']).next() == Some(app.as_str()))
            .map(|tag| tag.replace('_', "-"));
        let mut known = self.picked_spoken_languages();
        known.extend(system);
        known.push(app);
        let Some(call) = self.call.as_mut() else {
            return;
        };
        let model = &mut call.model;
        if !detection.differs() {
            model.heard_language = None;
        } else if model.transcribing && (transcript_is_mine || model.organizes_meeting()) {
            // A detection can be older than the change of the language.
            model.heard_language = detection
                .offered(&known)
                .filter(|offered| model.caption_language.as_deref() != Some(*offered))
                .or(model.heard_language);
        }
        cx.notify();
    }

    pub fn close_call_language_alert(&mut self, cx: &mut Context<Self>) {
        if let Some(call) = self.call.as_mut() {
            call.model.heard_language = None;
            cx.notify();
        }
    }

    /// What Teams preselects: the language of this meeting, else the last one picked, else the
    /// language of the app.
    pub fn call_spoken_language(&self) -> &'static str {
        let meeting = self
            .call
            .as_ref()
            .and_then(|call| call.model.caption_language.clone());
        let picked = || self.store.meta(SPOKEN_LANGUAGE_META_KEY).ok().flatten();
        let app = app_base::ui_locale::active_language();
        // The system knows the region, "de" of the app does not.
        let system = Some(app_base::ui_locale::os_language_tag())
            .filter(|tag| tag.split(['-', '_']).next() == Some(app.as_str()));
        meeting
            .or_else(picked)
            .or(system)
            .and_then(|tag| calling::spoken_language(&tag))
            .or_else(|| calling::spoken_language(&app))
            .unwrap_or(calling::SPOKEN_LANGUAGES[0].0)
    }

    fn apply_recording_language(&mut self, language: &str, cx: &mut Context<Self>) {
        let Some(call) = self.call.as_mut() else {
            return;
        };
        let running = call.model.captions_on() || call.model.transcribing;
        if running && call.model.caption_language.as_deref() != Some(language) {
            self.choose_call_caption_language(language, cx);
        } else {
            call.model.caption_language = Some(language.to_owned());
            self.keep_spoken_language(language);
        }
    }

    /// Starts a recording or transcription in the language picked for it.
    pub fn start_call_recording(
        &mut self,
        kind: RecordingKind,
        language: &str,
        cx: &mut Context<Self>,
    ) {
        if self.call.is_none() {
            return;
        }
        self.apply_recording_language(language, cx);
        self.run_call_record_action(RecordAction::Start(kind), cx);
    }

    /// Loads meeting options once for Copilot-licensed organizers so the in-call Facilitator item
    /// knows whether the tenant offers it and whether it is already on.
    pub fn ensure_call_facilitator_loaded(&mut self, _cx: &mut Context<Self>) {
        if !self.copilot_available() {
            return;
        }
        let Some(call) = self.call.as_mut() else {
            return;
        };
        if call.facilitator_checked
            || call.model.facilitator.is_some()
            || call.model.kind != crate::call::CallKind::Meeting
            || !call.model.is_live()
            || call.model.lobby
            || !call.model.organizes_meeting()
            || call.meeting_target.is_none()
        {
            return;
        }
        call.facilitator_checked = true;
        self.send_call_command(CallCommand::LoadMeetingOptions);
    }

    pub fn set_call_facilitator(
        &mut self,
        enabled: bool,
        language: Option<&str>,
        cx: &mut Context<Self>,
    ) {
        if !self.copilot_available() {
            return;
        }
        let Some((title, needs_transcript_check)) = self.call.as_ref().and_then(|call| {
            (call.model.can_toggle_facilitator() && call.meeting_target.is_some())
                .then(|| (call.model.title.clone(), enabled && language.is_some()))
        }) else {
            return;
        };
        if needs_transcript_check
            && !self.call.as_ref().is_some_and(|call| {
                call.model
                    .action_allowed(RecordAction::Start(RecordingKind::TranscriptOnly))
            })
        {
            return;
        }
        if enabled && let Some(language) = language {
            self.apply_recording_language(language, cx);
        }
        self.send_call_command(CallCommand::SetFacilitator {
            enabled,
            title,
            language: language.map(str::to_owned),
        });
        cx.notify();
    }

    fn send_ready_caption_language(&mut self) {
        let language = self
            .call
            .as_mut()
            .and_then(|call| call.model.take_ready_caption_language());
        if let Some(language) = language {
            self.send_call_command(CallCommand::SetCaptionLanguage(language));
        }
    }

    pub fn accept_recording_notice(&mut self, _cx: &mut Context<Self>) {
        if self
            .call
            .as_ref()
            .is_some_and(|call| call.model.consent_required)
        {
            self.send_call_command(CallCommand::ConsentToRecording);
        }
    }

    pub fn toggle_call_hold(&mut self, _cx: &mut Context<Self>) {
        let Some(call) = self.call.as_ref() else {
            return;
        };
        let hold = match call.model.hold {
            HoldState::Local => false,
            HoldState::Active if call.model.can_hold() => true,
            _ => return,
        };
        self.send_call_command(CallCommand::Hold(hold));
    }

    pub fn set_call_incoming_video(&mut self, enabled: bool, cx: &mut Context<Self>) {
        self.send_call_command(CallCommand::SetIncomingVideo(enabled));
        cx.notify();
    }

    pub fn close_call_health_banner(&mut self, banner: HealthBanner, cx: &mut Context<Self>) {
        if let Some(call) = self.call.as_mut() {
            call.model.health.close_banner(banner);
            cx.notify();
        }
    }

    pub fn turn_off_call_effects(&mut self, cx: &mut Context<Self>) {
        self.set_call_background(BackgroundPick::None, cx);
        let effects = calling::CameraEffects {
            auto_framing: false,
            adjust_brightness: false,
            soft_focus: false,
            ..self.call_effects
        };
        self.set_call_effects(effects, cx);
    }

    pub fn open_call_content_share(&mut self, cx: &mut Context<Self>) {
        let Some(url) = self
            .call
            .as_ref()
            .filter(|call| call.model.is_live() && !call.model.lobby)
            .and_then(|call| call.model.content_share_url())
        else {
            return;
        };
        app_base::open_link::open_url(cx, &calling::whiteboard::browser_page(url));
    }

    pub fn open_call_whiteboard(&mut self, cx: &mut Context<Self>) {
        let Some(call) = self
            .call
            .as_ref()
            .filter(|call| call.model.can_open_whiteboard())
        else {
            return;
        };
        if let Some(url) = call.model.whiteboard_url() {
            app_base::open_link::open_url(cx, &calling::whiteboard::browser_page(url));
            return;
        }
        let title = call.model.title.clone();
        self.send_call_command(CallCommand::OpenWhiteboard { title });
    }

    pub fn set_meeting_timer_draft(&mut self, duration_ms: u64, cx: &mut Context<Self>) {
        if let Some(call) = self.call.as_mut() {
            call.timer_draft_ms = duration_ms.min(calling::MAX_TIMER_DURATION_MS);
            cx.notify();
        }
    }

    pub fn set_meeting_timer_setup(&mut self, open: bool, cx: &mut Context<Self>) {
        if let Some(call) = self.call.as_mut() {
            call.timer_setup_open = open && call.model.can_edit_meeting_timer();
            cx.notify();
        }
    }

    pub fn start_meeting_timer(&mut self, cx: &mut Context<Self>) {
        let Some(duration_ms) = self
            .call
            .as_ref()
            .filter(|call| call.model.can_edit_meeting_timer())
            .map(|call| call.timer_draft_ms)
            .filter(|duration_ms| *duration_ms >= calling::MIN_TIMER_DURATION_MS)
        else {
            return;
        };
        self.set_meeting_timer_setup(false, cx);
        self.send_call_command(CallCommand::MeetingTimer(
            calling::MeetingTimerAction::Start { duration_ms },
        ));
        cx.notify();
    }

    /// The first button of the timer: starts the set time, pauses it or goes on.
    pub fn run_or_pause_meeting_timer(&mut self, cx: &mut Context<Self>) {
        let has_timer = |call: &crate::call::ActiveCall| call.model.meeting_timer.is_some();
        if !self.call.as_ref().is_some_and(has_timer) {
            self.start_meeting_timer(cx);
            return;
        }
        let Some(action) = self
            .call
            .as_ref()
            .filter(|call| call.model.can_edit_meeting_timer())
            .and_then(|call| call.model.meeting_timer.as_ref())
            .and_then(|timer| match timer.status {
                calling::TimerStatus::InProgress => Some(calling::MeetingTimerAction::Pause),
                calling::TimerStatus::Paused => Some(calling::MeetingTimerAction::Resume),
                calling::TimerStatus::Cancelled => None,
            })
        else {
            return;
        };
        self.send_call_command(CallCommand::MeetingTimer(action));
        cx.notify();
    }

    pub fn reset_meeting_timer(&mut self, cx: &mut Context<Self>) {
        if self.call.as_ref().is_some_and(|call| {
            call.model.can_edit_meeting_timer() && call.model.meeting_timer.is_some()
        }) {
            self.send_call_command(CallCommand::MeetingTimer(
                calling::MeetingTimerAction::Reset,
            ));
            cx.notify();
        }
    }

    pub fn cancel_meeting_timer(&mut self, cx: &mut Context<Self>) {
        if self.call.as_ref().is_some_and(|call| {
            call.model.can_edit_meeting_timer() && call.model.meeting_timer.is_some()
        }) {
            self.send_call_command(CallCommand::MeetingTimer(
                calling::MeetingTimerAction::Cancel,
            ));
            cx.notify();
        }
    }

    /// Plays the chime when a timer seen counting down here reaches zero. Somebody who joins, or
    /// resumes it, after that hears nothing.
    pub fn check_meeting_timer_chime(&mut self, now_ms: i64, cx: &mut Context<Self>) {
        let Some(call) = self.call.as_mut() else {
            return;
        };
        let running = call
            .model
            .meeting_timer
            .as_ref()
            .filter(|timer| timer.status == calling::TimerStatus::InProgress);
        let Some(timer) = running else {
            call.timer_counting = None;
            return;
        };
        if timer.remaining_ms(now_ms) > 0 {
            call.timer_counting = Some(timer.sequence_number);
        } else if call.timer_counting.take() == Some(timer.sequence_number) {
            cx.emit(AppEvent::CallTone(
                chatsvc::sounds::CallTone::MeetingReminder,
            ));
        }
    }

    pub fn check_meeting_alerts(&mut self, now: Instant, cx: &mut Context<Self>) {
        let Some(call) = self.call.as_mut() else {
            return;
        };
        let model = &mut call.model;
        let shown = |model: &CallModel| {
            (
                model.end_alert.is_shown(),
                model.hand_alert.is_shown(),
                model.spotlight_alert.shown(),
                model.role_alert.shown(),
                model.rename_alert.shown(),
                model.lobby_mute.is_shown(),
            )
        };
        let before = shown(model);
        let end = call
            .meeting_info
            .end
            .filter(|_| call.meeting_info.all_day.is_none() && model.is_live() && !model.lobby);
        model.end_alert.step(end, chrono::Utc::now());
        let raised = model.own_hand.is_some();
        let lower = model.hand_alert.step(raised, model.local_speaking, now);
        let spotlit = model.own_spotlight.is_some();
        model.spotlight_alert.step(spotlit, now);
        let role = model.own_role.filter(|_| model.is_live() && !model.lobby);
        model.role_alert.step(role, now);
        let can_rename = model.is_live() && model.can_rename_self();
        let renamed = model.own_renamed.is_some() || model.tiles.iter().any(|tile| tile.renamed);
        model.rename_alert.step(can_rename, renamed, now);
        model.lobby_mute.step(now);
        if shown(model) != before {
            cx.notify();
        }
        if lower {
            self.toggle_call_hand(cx);
        }
    }

    /// Whether new messages show no notification during this call: the choice in the menu of the
    /// meeting, or else the setting for all calls.
    pub fn call_notifications_muted(&self) -> bool {
        (self.call.as_ref())
            .and_then(|call| call.notifications_muted)
            .unwrap_or_else(|| crate::notify::settings::load(&self.store).mute_in_calls)
    }

    /// Only for as long as this meeting runs.
    pub fn toggle_call_notifications(&mut self, cx: &mut Context<Self>) {
        let muted = !self.call_notifications_muted();
        if let Some(call) = self.call.as_mut() {
            call.notifications_muted = Some(muted);
            cx.notify();
        }
    }

    pub fn close_call_rename_alert(&mut self, cx: &mut Context<Self>) {
        if let Some(call) = self.call.as_mut() {
            call.model.rename_alert.close();
            cx.notify();
        }
    }

    pub fn close_meeting_end_alert(&mut self, cx: &mut Context<Self>) {
        if let Some(call) = self.call.as_mut() {
            call.model.end_alert.close();
            cx.notify();
        }
    }

    /// Teams: the lobby notice can be turned off for the rest of the meeting. Who waits still
    /// shows in the list of people.
    pub fn mute_call_lobby(&mut self, muted: bool, cx: &mut Context<Self>) {
        if let Some(call) = self.call.as_mut() {
            call.model.lobby_mute.set(muted, Instant::now());
            call.lobby_list_open = false;
            cx.notify();
        }
    }

    /// The language group to hear, None for the original sound.
    pub fn listen_to_call_language(&mut self, group: Option<String>, cx: &mut Context<Self>) {
        self.send_call_command(CallCommand::ListenTo(group));
        self.close_interpretation_notice(cx);
    }

    pub fn close_interpretation_notice(&mut self, cx: &mut Context<Self>) {
        if let Some(call) = self.call.as_mut() {
            call.model.interpretation_told = true;
            cx.notify();
        }
    }

    pub fn keep_call_hand_raised(&mut self, cx: &mut Context<Self>) {
        if let Some(call) = self.call.as_mut() {
            call.model.hand_alert.keep_raised();
            cx.notify();
        }
    }

    /// Asks who is the only one left in a meeting whether to stay, and leaves without an answer.
    pub fn check_alone_in_meeting(&mut self, now: Instant, cx: &mut Context<Self>) {
        let Some(call) = self.call.as_mut() else {
            return;
        };
        let model = &call.model;
        let in_room = model
            .breakout
            .as_ref()
            .is_some_and(|room| room.main.is_some());
        let applies = model.kind == CallKind::Meeting
            && model.is_live()
            && !model.lobby
            && model.hold == HoldState::Active
            && !in_room
            && !call.pending_leave;
        let step = if applies {
            let others = model.present_others() > 0;
            call.alone_watch.step(others, now)
        } else {
            call.alone_watch.pause();
            AloneStep::Wait
        };
        let minutes = match step {
            AloneStep::Ask(minutes) => Some(minutes),
            AloneStep::Wait | AloneStep::Leave => None,
        };
        if std::mem::replace(&mut call.alone_minutes, minutes) != minutes {
            cx.notify();
        }
        if step == AloneStep::Leave {
            self.leave_call(cx);
        }
    }

    pub fn stay_alone_in_meeting(&mut self, cx: &mut Context<Self>) {
        if let Some(call) = self.call.as_mut() {
            call.alone_watch.stay();
            call.alone_minutes = None;
            cx.notify();
        }
    }

    pub fn transfer_candidates(&self) -> Vec<TransferCandidate> {
        let peer = self
            .call
            .as_ref()
            .and_then(|call| call.model.tiles.first().map(|tile| tile.mri.clone()));
        self.sidebar
            .chats
            .iter()
            .filter(|chat| is_one_on_one(chat))
            .filter_map(|chat| {
                let plan = plan_for_chat(chat, self.directory.me.as_ref())?;
                let (mri, name) = plan.callees.into_iter().next()?;
                Some(TransferCandidate {
                    user_id: mri.strip_prefix("8:orgid:").map(str::to_owned),
                    mri,
                    name,
                    chat_id: chat.id.clone(),
                })
            })
            .filter(|candidate| Some(&candidate.mri) != peer.as_ref())
            .collect()
    }

    pub fn can_transfer_call(&self) -> bool {
        self.call
            .as_ref()
            .is_some_and(|call| call.model.can_transfer() && call.consult.is_none())
            && self.held_call.is_none()
            && self.meeting_switch.is_none()
    }

    pub fn open_transfer_picker(&mut self, picker: AnyView, cx: &mut Context<Self>) {
        if self.can_transfer_call() {
            self.transfer_picker = Some(picker);
            cx.notify();
        }
    }

    pub fn close_transfer_picker(&mut self, cx: &mut Context<Self>) {
        if self.transfer_picker.take().is_some() {
            cx.notify();
        }
    }

    pub fn transfer_call_blind(&mut self, target: TransferCandidate, cx: &mut Context<Self>) {
        self.close_transfer_picker(cx);
        if !self.can_transfer_call() {
            return;
        }
        let callee = Callee {
            mri: target.mri,
            display_name: target.name,
        };
        self.send_call_command(CallCommand::Transfer {
            target: callee,
            replaces: None,
        });
    }

    pub(super) fn begin_breakout_move(
        &mut self,
        moved: calling::BreakoutMove,
        cx: &mut Context<Self>,
    ) {
        // First transition wins: a confirmed Join or Resume already owns this
        // call until its hold acknowledgement. Treat it as parked for moves.
        if self.meeting_switch.is_some() {
            return;
        }
        let Some(call) = self
            .call
            .as_mut()
            .filter(|call| call.pending_move.is_none() && !call.pending_leave)
        else {
            return;
        };
        let (main, main_title) = match &call.model.breakout {
            Some(room) => (
                room.main
                    .clone()
                    .or_else(|| call.model.main_meeting.clone()),
                room.main_title.clone(),
            ),
            None => (call.meeting_target.clone(), call.model.title.clone()),
        };
        let explicit_join_url = call.explicit_join_url.clone();
        let pending = if moved.returning {
            PendingMove {
                target: moved.target,
                title: main_title,
                breakout: None,
                explicit_join_url,
            }
        } else {
            let breakout = BreakoutState {
                room_name: moved.room_name.clone(),
                main,
                main_title,
            };
            PendingMove {
                target: moved.target,
                title: moved.room_name.clone(),
                breakout: Some(breakout),
                explicit_join_url,
            }
        };
        let notice = if moved.returning {
            app_base::ui_locale::tr("calls.notice.moving_main")
        } else {
            app_base::ui_locale::tr_with(
                "calls.notice.moving_room",
                &[("room", moved.room_name.as_str())],
            )
        };
        call.pending_move = Some(pending);
        self.raise_notice(notice, None, cx);
        self.send_call_command(CallCommand::Hangup);
    }

    pub fn return_to_main_meeting(&mut self, _cx: &mut Context<Self>) {
        let Some(call) = self
            .call
            .as_mut()
            .filter(|call| call.pending_move.is_none() && !call.pending_leave)
        else {
            return;
        };
        let Some(room) = call
            .model
            .breakout
            .as_ref()
            .filter(|room| room.main.is_some())
        else {
            return;
        };
        let explicit_join_url = call.explicit_join_url.clone();
        call.pending_move = return_move(room, explicit_join_url);
        self.send_call_command(CallCommand::Hangup);
    }

    pub(super) fn join_moved_call(&mut self, moved: PendingMove, cx: &mut Context<Self>) {
        let demo = DemoCall::Meeting {
            guests: super::demo::demo_guests(DEMO_ROOM_GUESTS),
            lobby: false,
            organizer: false,
        };
        let Some(handle) = self.place_call(
            CallSpec::Meeting(moved.target.clone()),
            demo,
            calling::camera::CameraStart::Off,
            cx,
        ) else {
            return;
        };
        let info_target = moved
            .breakout
            .as_ref()
            .and_then(|room| room.main.as_ref())
            .unwrap_or(&moved.target)
            .clone();
        let explicit_join_url = moved.explicit_join_url;
        let mut model = CallModel::meeting(&moved.title, false);
        model.breakout = moved.breakout;
        self.begin_call(handle, model, Some(moved.target.thread_id.clone()), cx);
        let info = self.build_meeting_info(
            explicit_join_url.as_deref(),
            Some(&info_target),
            Some(&info_target.thread_id),
        );
        if let Some(call) = self.call.as_mut() {
            call.meeting_target = Some(moved.target);
            call.explicit_join_url = explicit_join_url;
            call.meeting_info = info;
        }
    }
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;
    use std::rc::Rc;
    use std::sync::Arc;

    use calling::{CallState, CallUpdate, MeetingRole, MeetingTimerAction};
    use gpui_kit::{AppContext as _, TestAppContext};

    use crate::app_state::{AppEvent, AppState, Mode};
    use crate::call::CallModel;

    fn target(thread: &str) -> calling::MeetingTarget {
        calling::MeetingTarget {
            organizer_id: "org-1".into(),
            tenant_id: "tenant-1".into(),
            thread_id: thread.into(),
            message_id: Some("0".into()),
            meeting_data: None,
        }
    }

    fn to_room() -> calling::BreakoutMove {
        calling::BreakoutMove {
            target: target("19:room@thread.v2"),
            room_name: "Room 1".into(),
            returning: false,
        }
    }

    const ROOM_CLOSED: calling::EndReason =
        calling::EndReason::Remote(calling::EndKind::RoomClosed);

    #[gpui_kit::test]
    fn leaving_a_breakout_room_joins_no_other_meeting(cx: &mut TestAppContext) {
        let app = connected_meeting_app(cx);
        app.update(cx, |state, cx| {
            let room = crate::call::model::BreakoutState {
                room_name: "Room 1".into(),
                main: Some(target("19:main@thread.v2")),
                main_title: "Main".into(),
            };
            state.call.as_mut().unwrap().model.breakout = Some(room);
            let call = state.call.as_ref().unwrap();
            let back = super::room_closed_move(call, &ROOM_CLOSED).unwrap();
            assert_eq!(back.target, target("19:main@thread.v2"));

            state.begin_breakout_move(to_room(), cx);
            assert!(state.call.as_ref().unwrap().pending_move.is_some());
            state.leave_call(cx);
            state.begin_breakout_move(to_room(), cx);
            state.return_to_main_meeting(cx);
            let call = state.call.as_ref().unwrap();
            assert!(call.pending_move.is_none());
            assert!(super::room_closed_move(call, &ROOM_CLOSED).is_none());
        });
    }

    #[gpui_kit::test]
    fn a_closed_room_without_a_known_main_meeting_just_ends(cx: &mut TestAppContext) {
        let app = connected_meeting_app(cx);
        app.update(cx, |state, _| {
            let call = state.call.as_mut().unwrap();
            call.model.breakout = Some(crate::call::model::BreakoutState {
                room_name: "Room 1".into(),
                main: None,
                main_title: "Main".into(),
            });
            assert!(super::room_closed_move(call, &ROOM_CLOSED).is_none());
        });
    }

    #[gpui_kit::test]
    fn what_is_muted_stays_muted_across_breakout_rooms(cx: &mut TestAppContext) {
        let app = connected_meeting_app(cx);
        app.update(cx, |state, cx| {
            state.call.as_mut().unwrap().meeting_target = Some(target("19:main@thread.v2"));
            state.mute_call_lobby(true, cx);
            state.toggle_call_notifications(cx);
            for returning in [false, true] {
                let moved = calling::BreakoutMove {
                    returning,
                    ..to_room()
                };
                state.begin_breakout_move(moved, cx);
                state.next_demo_call = Some(calling::call_channel().0);
                let call = state.call.as_ref().unwrap();
                let (before, reason) = (call.id, calling::EndReason::LocalHangup);
                let ended = CallUpdate::State(CallState::Ended { reason });
                state.apply_call_update(before, ended, cx);
                let call = state.call.as_ref().unwrap();
                assert_ne!(call.id, before);
                assert!(call.model.lobby_mute.is_muted());
                assert!(state.call_notifications_muted());
            }
        });
    }

    #[gpui_kit::test]
    fn notifications_are_muted_for_one_meeting_only(cx: &mut TestAppContext) {
        let app = connected_meeting_app(cx);
        app.update(cx, |state, cx| {
            assert!(!state.call_notifications_muted());
            state.toggle_call_notifications(cx);
            assert!(state.call_notifications_muted());
            assert!(!crate::notify::settings::load(&state.store).mute_in_calls);
            let (handle, _control) = calling::call_channel();
            state.begin_call(handle, CallModel::meeting("Next", true), None, cx);
            assert!(!state.call_notifications_muted());
        });
    }

    fn connected_meeting_app(cx: &mut TestAppContext) -> gpui_kit::Entity<AppState> {
        cx.update(gpui_kit::init);
        let store = Arc::new(store::Store::open_in_memory().unwrap());
        let app = cx.update(|cx| {
            cx.new(|_| {
                AppState::new(
                    store,
                    Mode {
                        demo: true,
                        ..Mode::default()
                    },
                )
            })
        });
        let (handle, _control) = calling::call_channel();
        app.update(cx, |state, cx| {
            let mut model = CallModel::meeting("Standup", true);
            model.own_role = Some(MeetingRole::Presenter);
            model.apply(CallUpdate::State(CallState::Connected {
                since: std::time::Instant::now(),
            }));
            state.begin_call(handle, model, None, cx);
        });
        app
    }

    #[gpui_kit::test]
    fn the_timer_starts_with_the_set_time_and_closes_its_setup(cx: &mut TestAppContext) {
        let app = connected_meeting_app(cx);
        app.update(cx, |state, cx| {
            state.set_meeting_timer_setup(true, cx);
            state.set_meeting_timer_draft(9_000_000, cx);
            let call = state.call.as_ref().unwrap();
            assert_eq!(call.timer_draft_ms, calling::MAX_TIMER_DURATION_MS);
            state.set_meeting_timer_draft(0, cx);
            state.start_meeting_timer(cx);
            assert!(
                state.call.as_ref().unwrap().timer_setup_open,
                "0:00 cannot start"
            );
            state.set_meeting_timer_draft(90_000, cx);
            state.start_meeting_timer(cx);
            assert!(!state.call.as_ref().unwrap().timer_setup_open);
        });
    }

    #[gpui_kit::test]
    fn who_is_left_alone_in_a_meeting_is_asked_and_leaves_without_an_answer(
        cx: &mut TestAppContext,
    ) {
        let app = connected_meeting_app(cx);
        let start = std::time::Instant::now();
        let minute = |count: u64| start + std::time::Duration::from_secs(count * 60);
        app.update(cx, |state, cx| {
            let minutes = |state: &AppState| state.call.as_ref().unwrap().alone_minutes;
            let guest = calling::RosterEntry {
                mri: "8:orgid:guest".into(),
                display_name: "Guest".into(),
                ..Default::default()
            };
            let roster = |state: &mut AppState, people| {
                let model = &mut state.call.as_mut().unwrap().model;
                model.apply(CallUpdate::Roster(people));
            };
            roster(state, vec![guest.clone()]);
            state.check_alone_in_meeting(start, cx);
            roster(state, Vec::new());
            state.check_alone_in_meeting(start, cx);
            state.check_alone_in_meeting(minute(9), cx);
            assert_eq!(minutes(state), None);
            state.check_alone_in_meeting(minute(11), cx);
            assert_eq!(minutes(state), Some(2));
            state.stay_alone_in_meeting(cx);
            state.check_alone_in_meeting(minute(60), cx);
            assert_eq!(minutes(state), None);
            assert!(!state.call.as_ref().unwrap().pending_leave);

            roster(state, vec![guest]);
            state.check_alone_in_meeting(minute(61), cx);
            roster(state, Vec::new());
            state.check_alone_in_meeting(minute(62), cx);
            state.check_alone_in_meeting(minute(75), cx);
            assert_eq!(minutes(state), None);
            assert!(state.call.as_ref().unwrap().pending_leave);
        });
    }

    #[gpui_kit::test]
    fn joining_after_the_end_plays_no_chime(cx: &mut TestAppContext) {
        let app = connected_meeting_app(cx);
        let chimes = Rc::new(RefCell::new(0usize));
        let heard = chimes.clone();
        cx.update(|cx| {
            cx.subscribe(&app, move |_, event: &AppEvent, _| {
                *heard.borrow_mut() += usize::from(matches!(event, AppEvent::CallTone(_)));
            })
            .detach();
        });
        let start_ms = 1_000_000i64;
        let duration_ms = 60_000;
        let ended = MeetingTimerAction::Start { duration_ms };
        app.update(cx, |state, cx| {
            state.call.as_mut().unwrap().model.meeting_timer =
                calling::meeting_timer::apply_action(None, ended, 1, start_ms);
            state.check_meeting_timer_chime(start_ms + 300_000, cx);
        });
        cx.run_until_parked();
        assert_eq!(*chimes.borrow(), 0);
    }

    #[gpui_kit::test]
    fn meeting_timer_chimes_once_at_zero_and_not_when_already_overtime(cx: &mut TestAppContext) {
        let app = connected_meeting_app(cx);
        let chimes = Rc::new(RefCell::new(0usize));
        let chimes_count = chimes.clone();
        cx.update(|cx| {
            cx.subscribe(&app, move |_, event: &AppEvent, _| {
                if matches!(
                    event,
                    AppEvent::CallTone(chatsvc::sounds::CallTone::MeetingReminder)
                ) {
                    *chimes_count.borrow_mut() += 1;
                }
            })
            .detach();
        });

        let start_ms = 1_000_000i64;
        let running = calling::meeting_timer::apply_action(
            None,
            MeetingTimerAction::Start {
                duration_ms: 60_000,
            },
            1,
            start_ms,
        )
        .unwrap();
        let paused_overtime = calling::meeting_timer::apply_action(
            Some(&running),
            MeetingTimerAction::Pause,
            2,
            start_ms + 65_000,
        )
        .unwrap();
        let resumed_overtime = calling::meeting_timer::apply_action(
            Some(&paused_overtime),
            MeetingTimerAction::Resume,
            3,
            start_ms + 70_000,
        )
        .unwrap();
        app.update(cx, |state, cx| {
            state.call.as_mut().unwrap().model.meeting_timer = Some(running);
            state.check_meeting_timer_chime(start_ms + 30_000, cx);
        });
        cx.run_until_parked();
        assert_eq!(*chimes.borrow(), 0);

        app.update(cx, |state, cx| {
            state.check_meeting_timer_chime(start_ms + 60_000, cx);
        });
        cx.run_until_parked();
        assert_eq!(*chimes.borrow(), 1);

        app.update(cx, |state, cx| {
            state.check_meeting_timer_chime(start_ms + 65_000, cx);
        });
        cx.run_until_parked();
        assert_eq!(*chimes.borrow(), 1);

        // Pausing and resuming while already in overtime (`remaining_duration_ms <= 0`) does not chime again.
        app.update(cx, |state, cx| {
            state.call.as_mut().unwrap().model.meeting_timer = Some(resumed_overtime);
            state.check_meeting_timer_chime(start_ms + 75_000, cx);
        });
        cx.run_until_parked();
        assert_eq!(*chimes.borrow(), 1);
    }
}
