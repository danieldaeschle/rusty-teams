use calling::camera::CameraStart;
use calling::meeting::LiveMeeting;
use calling::{AcceptMode, CallCommand, CallSpec, HoldState, MeetingTarget};
use gpui_kit::Context;

use super::actions::drop_stopped_media;
use super::consult::send_to;
use super::demo::DemoCall;
use super::prejoin::{ConfirmedJoin, JoinOptions};
use super::{ActiveCall, CallKind, CallModel};
use crate::app_state::AppState;

pub(crate) struct PendingOutgoing {
    pub spec: CallSpec,
    pub demo: DemoCall,
    pub camera: CameraStart,
    pub model: CallModel,
    pub conversation_id: Option<String>,
    pub user_ids: Vec<String>,
    pub demo_video: bool,
    /// The user had not put the active call on hold before; the switch did.
    pub hold_is_ours: bool,
}

pub(crate) struct PendingIncoming {
    pub ring_id: u64,
    pub mode: AcceptMode,
    pub hold_is_ours: bool,
}

/// The destination must not open its microphone until the current media loop
/// has acknowledged the hold. There is at most one switch in flight.
pub(crate) enum MeetingSwitch {
    Join {
        pending: ConfirmedJoin,
        options: JoinOptions,
        hold_is_ours: bool,
    },
    Outgoing(PendingOutgoing),
    Incoming(PendingIncoming),
    /// Keeps the switch guard held while the engine answers an incoming ring asynchronously.
    Accepting {
        call_id: u64,
    },
    Resume {
        id: u64,
        hold_is_ours: bool,
    },
}

fn switchable(call: &ActiveCall) -> bool {
    matches!(
        call.model.kind,
        CallKind::Meeting | CallKind::Direct | CallKind::Group | CallKind::Test
    ) && call.model.is_live()
        && !call.model.lobby
        // A closed room needs the active call's return-to-main handler.
        && call.model.breakout.is_none()
        && call.pending_move.is_none()
        && !call.pending_leave
        && call.consult.is_none()
}

/// The meeting of this call and, in a breakout room, its main meeting.
fn meetings_of(call: &ActiveCall) -> impl Iterator<Item = &MeetingTarget> {
    let room = call.model.breakout.as_ref();
    [
        call.meeting_target.as_ref(),
        room.and_then(|room| room.main.as_ref()),
        call.model.main_meeting.as_ref(),
    ]
    .into_iter()
    .flatten()
}

/// Also true in a breakout room of that meeting.
fn is_call_of(call: &ActiveCall, target: &MeetingTarget) -> bool {
    if meetings_of(call).next().is_none() {
        return call.conversation_id.as_ref() == Some(&target.thread_id);
    }
    let post = |meeting: &MeetingTarget| meeting.message_id.clone().unwrap_or_else(|| "0".into());
    meetings_of(call)
        .any(|current| current.thread_id == target.thread_id && post(current) == post(target))
}

/// For a chat without a listed meeting. Also true in a breakout room of its meeting.
fn is_call_of_chat(call: &ActiveCall, conversation_id: &str) -> bool {
    call.chat_thread() == Some(conversation_id)
        || meetings_of(call).any(|meeting| meeting.thread_id == conversation_id)
}

impl AppState {
    pub(super) fn can_join_another_meeting(&self) -> bool {
        self.meeting_switch.is_none()
            && self.held_call.is_none()
            && self.call.as_ref().is_some_and(switchable)
    }

    pub(super) fn can_join_target(&self, target: &MeetingTarget) -> bool {
        self.can_join_another_meeting() && !self.is_in_meeting(target)
    }

    pub(super) fn is_in_meeting(&self, target: &MeetingTarget) -> bool {
        let call = self.call.as_ref();
        call.is_some_and(|call| is_call_of(call, target))
    }

    /// The call I am in, active or on hold, that the Join button of this chat or channel offers.
    fn meeting_call_of(&self, conversation_id: &str) -> Option<&ActiveCall> {
        let target = self
            .running_meeting(conversation_id)
            .and_then(LiveMeeting::target);
        [&self.call, &self.held_call]
            .into_iter()
            .flatten()
            .filter(|call| matches!(call.model.kind, CallKind::Meeting | CallKind::Group))
            .find(|call| match &target {
                Some(target) => is_call_of(call, target),
                None => is_call_of_chat(call, conversation_id),
            })
    }

    pub fn is_in_meeting_of(&self, conversation_id: &str) -> bool {
        self.meeting_call_of(conversation_id).is_some()
    }

    /// Goes back to the meeting of this chat or channel, and takes it off hold. False when I am
    /// not in it.
    pub fn return_to_meeting_of(&mut self, conversation_id: &str, cx: &mut Context<Self>) -> bool {
        let Some(id) = self.meeting_call_of(conversation_id).map(|call| call.id) else {
            return false;
        };
        let is_held = self.held_call.as_ref().is_some_and(|held| held.id == id);
        let already_resuming = matches!(
            &self.meeting_switch,
            Some(MeetingSwitch::Resume { id: switching, .. }) if *switching == id
        );
        if is_held && !already_resuming && !self.can_resume_meeting(id) {
            // The other call can't be put on hold now, or another switch is in flight.
            self.refuse_second_call(cx);
            return true;
        }
        self.resume_meeting(id, cx);
        self.return_to_call(cx);
        true
    }

    pub(super) fn hold_for_meeting(
        &mut self,
        join: ConfirmedJoin,
        options: JoinOptions,
        cx: &mut Context<Self>,
    ) {
        let hold_is_ours = self.switch_adds_hold();
        self.switch_meeting(
            MeetingSwitch::Join {
                pending: join,
                options,
                hold_is_ours,
            },
            cx,
        );
    }

    /// Whether a hold for a switch would be the only hold of this side. The other side holding
    /// the call does not change that.
    fn switch_adds_hold(&self) -> bool {
        self.call
            .as_ref()
            .is_some_and(|call| call.model.hold != HoldState::Local)
    }

    pub(super) fn hold_for_outgoing(
        &mut self,
        mut pending: PendingOutgoing,
        cx: &mut Context<Self>,
    ) {
        pending.hold_is_ours = self.switch_adds_hold();
        self.switch_meeting(MeetingSwitch::Outgoing(pending), cx);
    }

    pub(super) fn hold_for_incoming(
        &mut self,
        ring_id: u64,
        mode: AcceptMode,
        cx: &mut Context<Self>,
    ) {
        let hold_is_ours = self.switch_adds_hold();
        self.switch_meeting(
            MeetingSwitch::Incoming(PendingIncoming {
                ring_id,
                mode,
                hold_is_ours,
            }),
            cx,
        );
    }

    pub fn can_resume_meeting(&self, id: u64) -> bool {
        self.meeting_switch.is_none()
            && !self.merging_calls()
            && self.call.as_ref().is_some_and(switchable)
            && self.held_call.as_ref().is_some_and(|held| {
                held.id == id && switchable(held) && held.model.hold == HoldState::Local
            })
    }

    pub fn resume_meeting(&mut self, id: u64, cx: &mut Context<Self>) {
        if self.can_resume_meeting(id) {
            let hold_is_ours = self.switch_adds_hold();
            self.switch_meeting(MeetingSwitch::Resume { id, hold_is_ours }, cx);
        }
    }

    pub fn call_switch_in_flight(&self) -> bool {
        self.meeting_switch.is_some()
    }

    pub fn leave_held_meeting(&mut self, id: u64) {
        if let Some(held) = self.held_call.as_mut().filter(|held| {
            held.id == id
                && !held.pending_leave
                && self.meeting_switch.is_none()
                && self.call.as_ref().is_none_or(|call| call.merging.is_none())
        }) {
            held.pending_leave = send_to(held, CallCommand::Hangup);
        }
    }

    fn switch_meeting(&mut self, destination: MeetingSwitch, cx: &mut Context<Self>) {
        self.release_push_to_talk(cx);
        self.meeting_switch = Some(destination);
        // Even a displayed hold may already have a Resume in the command queue.
        self.send_call_command(CallCommand::HoldForSwitch);
        cx.notify();
    }

    pub(super) fn park_meeting(&mut self) {
        let Some(mut call) = self.call.take() else {
            return;
        };
        call.transcript_open = false;
        call.meeting_info_open = false;
        call.join_info_copied_at = None;
        self.transcript_panel = None;
        self.breakout_panel = None;
        call.share_menu_open = false;
        call.share_camera_open = false;
        call.share_stage.popped = false;
        self.held_call = Some(call);
    }

    /// Restore the stage without opening the microphone. Only an explicit
    /// Resume requests media, after the system mute has been applied.
    pub(super) fn restore_held_call(&mut self, mut call: ActiveCall, cx: &mut Context<Self>) {
        // The video hub sends no further VideoReady until we drain held frames.
        call.pictures.apply(&call.video, cx);
        drop_stopped_media(&mut call, cx);
        call.viewing = true;
        let meeting = call.model.kind == CallKind::Meeting;
        self.call_background = call.model.background.clone();
        self.call_video_quality = call.model.video_quality;
        let speaker = call.speaker;
        self.call = Some(call);
        // The other call left its own level on the shared output.
        self.play_at(speaker);
        self.follow_system_mic(cx);
        if !meeting {
            // Only the consult call received mic settings changed during the consult.
            self.send_call_command(CallCommand::SetMicSettings(self.call_mic));
        }
    }

    /// The second call was refused, so the first one is still the active call.
    fn end_unused_hold(&mut self, source: Option<u64>, hold_is_ours: bool) {
        if hold_is_ours && self.call.as_ref().map(|call| call.id) == source {
            self.send_call_command(CallCommand::Hold(false));
        }
    }

    pub(super) fn finish_meeting_switch(&mut self, cx: &mut Context<Self>) {
        let Some(destination) = self.meeting_switch.take() else {
            return;
        };
        if self
            .call
            .as_ref()
            .is_none_or(|call| call.pending_move.is_some())
        {
            return;
        }
        match destination {
            MeetingSwitch::Join {
                pending,
                options,
                hold_is_ours,
            } => {
                let source = self.call.as_ref().map(|call| call.id);
                self.connect_pending(pending, &options, None, cx);
                self.end_unused_hold(source, hold_is_ours);
            }
            MeetingSwitch::Outgoing(pending) => {
                let source = self.call.as_ref().map(|call| call.id);
                let hold_is_ours = pending.hold_is_ours;
                self.connect_outgoing(pending, cx);
                self.end_unused_hold(source, hold_is_ours);
            }
            MeetingSwitch::Incoming(pending) => {
                let Some(entry) = self.rings.get(pending.ring_id).cloned() else {
                    // The incoming call ended while the active call was holding.
                    if pending.hold_is_ours {
                        self.send_call_command(CallCommand::Hold(false));
                    }
                    return;
                };
                let call_id = self.call.as_ref().map(|call| call.id);
                if let Some(call_id) = call_id
                    && !entry.demo
                {
                    self.meeting_switch = Some(MeetingSwitch::Accepting { call_id });
                }
                self.accept_ring_now(
                    pending.ring_id,
                    entry,
                    pending.mode,
                    true,
                    pending.hold_is_ours,
                    cx,
                );
            }
            MeetingSwitch::Accepting { .. } => {
                // Re-arming the guard is only for awaiting accept_ring; never consume it here.
                self.meeting_switch = Some(destination);
            }
            MeetingSwitch::Resume { id, hold_is_ours } => {
                let Some(next) = self.held_call.take_if(|held| held.id == id) else {
                    // The destination ended while the source was silencing its media.
                    // Consume this hold acknowledgement before allowing another switch.
                    if hold_is_ours {
                        self.send_call_command(CallCommand::Hold(false));
                    }
                    return;
                };
                self.park_meeting();
                self.restore_held_call(next, cx);
                self.send_call_command(CallCommand::Hold(false));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::time::Instant;

    use calling::{
        BackgroundChoice, CallControl, CallState, CallUpdate, EndReason, VideoQuality, call_channel,
    };
    use gpui_kit::{AppContext as _, Entity, TestAppContext};

    use super::*;
    use crate::app_state::Mode;
    use crate::call::prejoin::PrejoinMic;
    use crate::call::{BackgroundPick, CallModel};

    fn connected() -> CallUpdate {
        CallUpdate::State(CallState::Connected {
            since: Instant::now(),
        })
    }

    fn join_preview(state: &mut AppState, cx: &mut Context<AppState>) {
        let id = state.prejoin.as_ref().unwrap().id;
        state.confirm_prejoin(id, JoinOptions::default(), PrejoinMic::Saved, None, cx);
    }

    fn in_meeting(cx: &mut TestAppContext) -> (Entity<AppState>, CallControl) {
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
        let (handle, mut control) = call_channel();
        app.update(cx, |state, cx| {
            state.next_demo_call = Some(handle);
            state.demo_live_meetings();
            state.join_meeting_call("demo-chat-meeting-standup", cx);
            join_preview(state, cx);
            state.apply_call_update(1, connected(), cx);
            while control.try_recv_command().is_some() {}
        });
        (app, control)
    }

    #[gpui_kit::test]
    fn preview_and_cancel_keep_the_first_meeting_live(cx: &mut TestAppContext) {
        let (app, mut first) = in_meeting(cx);
        app.update(cx, |state, cx| {
            state.join_chat_meeting("demo-chat-meeting-standup", cx);
            assert!(state.prejoin.is_none());
            state.join_chat_meeting("demo-chat-meeting-retro", cx);
            let pending = state.prejoin.as_ref().unwrap();
            assert!(pending.separate_window);
            let id = pending.id;
            let camera = state.call.as_ref().unwrap().model.camera.clone();
            state.save_call_camera(calling::DeviceChoice::Device("preview-camera".into()));
            state.save_call_input(calling::DeviceChoice::Device("preview-mic".into()));
            state.pick_camera_background(Some(id), BackgroundPick::Blur, cx);
            state.pick_camera_quality(Some(id), VideoQuality::P1080, cx);
            assert!(state.cancel_prejoin(id, cx));
            state.pick_camera_background(Some(id), BackgroundPick::Custom("late.jpg".into()), cx);
            assert_eq!(state.call_background, BackgroundPick::None);
            assert_eq!(state.call_video_quality, VideoQuality::Auto);
            assert_eq!(state.call.as_ref().unwrap().model.camera, camera);
            assert_eq!(state.call.as_ref().unwrap().id, 1);
            assert!(state.held_call.is_none());
            assert_eq!(first.try_recv_command(), None);
        });
    }

    #[gpui_kit::test]
    fn a_muted_speaker_stays_muted_when_its_meeting_comes_back(cx: &mut TestAppContext) {
        use crate::call::SpeakerLevel;

        let (app, mut first) = in_meeting(cx);
        let (handle, _second) = call_channel();
        app.update(cx, |state, cx| {
            state.set_call_speaker(SpeakerLevel::at(40).toggled(), cx);
            state.next_demo_call = Some(handle);
            state.join_chat_meeting("demo-chat-meeting-retro", cx);
            join_preview(state, cx);
            state.set_call_speaker(SpeakerLevel::at(90), cx);
            assert_eq!(state.call_speaker().heard(), 0, "not during the switch");
            state.apply_call_update(1, CallUpdate::Hold(HoldState::Local), cx);
            state.apply_call_update(1, CallUpdate::HeldForSwitch, cx);
            assert_eq!(state.call_speaker(), SpeakerLevel::at(40));
            while first.try_recv_command().is_some() {}
            let held = state.held_call.take().unwrap();
            state.restore_held_call(held, cx);
            assert_eq!(state.call_speaker().heard(), 0);
        });
        assert_eq!(
            first.try_recv_command(),
            Some(CallCommand::SetSpeakerVolume(0))
        );
    }

    #[gpui_kit::test]
    fn system_unmute_follows_the_meeting_it_muted_across_resume(cx: &mut TestAppContext) {
        check_system_unmute(cx, false);
    }

    #[gpui_kit::test]
    fn a_breakout_move_keeps_system_mute_ownership_of_the_parked_meeting(cx: &mut TestAppContext) {
        check_system_unmute(cx, true);
    }

    fn check_system_unmute(cx: &mut TestAppContext, move_to_room: bool) {
        use calling::MuteCommand;

        let (app, mut first) = in_meeting(cx);
        let (handle, mut second) = call_channel();
        app.update(cx, |state, cx| {
            state.apply_call_update(1, CallUpdate::Muted(false), cx);
            state.apply_system_mic(true, true);
            let mute = Some(CallCommand::Mute(MuteCommand::Mute));
            assert_eq!(first.try_recv_command(), mute);
            state.apply_call_update(1, CallUpdate::Muted(true), cx);

            state.next_demo_call = Some(handle);
            state.join_chat_meeting("demo-chat-meeting-retro", cx);
            join_preview(state, cx);
            assert_eq!(first.try_recv_command(), Some(CallCommand::HoldForSwitch));
            state.apply_call_update(1, CallUpdate::Hold(HoldState::Local), cx);
            state.apply_call_update(1, CallUpdate::HeldForSwitch, cx);
            state.apply_call_update(2, connected(), cx);
            state.apply_call_update(2, CallUpdate::Muted(false), cx);
            let active = if move_to_room {
                let mut target = state.call.as_ref().unwrap().meeting_target.clone().unwrap();
                target.thread_id = "19:meeting_room@thread.v2".into();
                state.begin_breakout_move(
                    calling::BreakoutMove {
                        target,
                        room_name: "Room 1".into(),
                        returning: false,
                    },
                    cx,
                );
                let (handle, _room) = call_channel();
                state.next_demo_call = Some(handle);
                let ended = || {
                    CallUpdate::State(CallState::Ended {
                        reason: EndReason::Dropped,
                    })
                };
                state.apply_call_update(2, ended(), cx);
                state.apply_call_update(3, connected(), cx);
                assert!(state.call.as_ref().unwrap().model.breakout.is_some());
                // Only the main meeting can be parked to resume the first one.
                state.return_to_main_meeting(cx);
                let (handle, main) = call_channel();
                state.next_demo_call = Some(handle);
                state.apply_call_update(3, ended(), cx);
                second = main;
                state.apply_call_update(4, connected(), cx);
                4
            } else {
                2
            };
            while second.try_recv_command().is_some() {}

            state.resume_meeting(1, cx);
            state.apply_call_update(active, CallUpdate::Hold(HoldState::Local), cx);
            state.apply_call_update(active, CallUpdate::HeldForSwitch, cx);
            assert_eq!(first.try_recv_command(), mute);
            assert_eq!(first.try_recv_command(), Some(CallCommand::Hold(false)));
            state.apply_call_update(1, CallUpdate::Muted(true), cx);
            state.apply_call_update(1, CallUpdate::Hold(HoldState::Active), cx);
            state.apply_system_mic(false, true);
            assert_eq!(
                first.try_recv_command(),
                Some(CallCommand::Mute(MuteCommand::Unmute))
            );
            assert_eq!(second.try_recv_command(), Some(CallCommand::HoldForSwitch));
            assert_eq!(second.try_recv_command(), None);
        });
    }

    #[gpui_kit::test]
    fn the_second_meeting_uses_the_preview_devices_even_if_live_defaults_change(
        cx: &mut TestAppContext,
    ) {
        let (app, _first) = in_meeting(cx);
        let (handle, mut second) = call_channel();
        app.update(cx, |state, cx| {
            state.next_demo_call = Some(handle);
            state.join_chat_meeting("demo-chat-meeting-retro", cx);
            let id = state.prejoin.as_ref().unwrap().id;
            let device = |name: &str| calling::DeviceChoice::Device(name.into());
            state.set_preview_devices(
                id,
                device("camera-b"),
                None,
                device("mic-b"),
                device("speaker-b"),
            );
            join_preview(state, cx);
            state.save_call_camera(device("camera-a"));
            state.save_call_input(device("mic-a"));
            state.save_call_output(device("speaker-a"));
            state.apply_call_update(1, CallUpdate::Hold(HoldState::Local), cx);
            state.apply_call_update(1, CallUpdate::HeldForSwitch, cx);
            let commands: Vec<_> = std::iter::from_fn(|| second.try_recv_command()).collect();
            assert!(commands.contains(&CallCommand::SelectCamera(device("camera-b"))));
            assert!(commands.contains(&CallCommand::SelectInput(device("mic-b"))));
            assert!(commands.contains(&CallCommand::SelectOutput(device("speaker-b"))));
        });
    }

    #[gpui_kit::test]
    fn removing_a_mask_in_preview_only_changes_the_new_meeting(cx: &mut TestAppContext) {
        let (app, mut first) = in_meeting(cx);
        let (handle, mut second) = call_channel();
        app.update(cx, |state, cx| {
            state.set_call_background(BackgroundPick::Blur, cx);
            assert_eq!(
                first.try_recv_command(),
                Some(CallCommand::SetBackground(BackgroundChoice::Blur))
            );
            state.next_demo_call = Some(handle);
            state.join_chat_meeting("demo-chat-meeting-retro", cx);
            let id = state.prejoin.as_ref().unwrap().id;
            state.pick_camera_background(Some(id), BackgroundPick::None, cx);
            state.pick_camera_quality(Some(id), VideoQuality::P1080, cx);
            join_preview(state, cx);
            assert_eq!(state.call_background, BackgroundPick::Blur);
            assert_eq!(first.try_recv_command(), Some(CallCommand::HoldForSwitch));
            state.apply_call_update(1, CallUpdate::Hold(HoldState::Local), cx);
            state.apply_call_update(1, CallUpdate::HeldForSwitch, cx);
            assert_eq!(first.try_recv_command(), None);
            let commands: Vec<_> = std::iter::from_fn(|| second.try_recv_command()).collect();
            assert!(commands.contains(&CallCommand::SetBackground(BackgroundChoice::None)));
            assert!(commands.contains(&CallCommand::SetVideoQuality(VideoQuality::P1080)));
            state.apply_call_update(2, connected(), cx);
            state.resume_meeting(1, cx);
            state.apply_call_update(2, CallUpdate::Hold(HoldState::Local), cx);
            state.apply_call_update(2, CallUpdate::HeldForSwitch, cx);
            assert_eq!(state.call_background, BackgroundPick::Blur);
            assert_eq!(state.call_video_quality, VideoQuality::Auto);
            assert_eq!(first.try_recv_command(), Some(CallCommand::Hold(false)));
        });
    }

    fn destination_ends_during_resume(cx: &mut TestAppContext, prior: HoldState) {
        let (app, _first) = in_meeting(cx);
        let (handle, mut second) = call_channel();
        app.update(cx, |state, cx| {
            state.next_demo_call = Some(handle);
            state.join_chat_meeting("demo-chat-meeting-retro", cx);
            join_preview(state, cx);
            state.apply_call_update(1, CallUpdate::Hold(HoldState::Local), cx);
            state.apply_call_update(1, CallUpdate::HeldForSwitch, cx);
            state.apply_call_update(2, connected(), cx);
            state.apply_call_update(2, CallUpdate::Hold(prior), cx);
            while second.try_recv_command().is_some() {}
            state.resume_meeting(1, cx);
            assert_eq!(second.try_recv_command(), Some(CallCommand::HoldForSwitch));
            state.apply_call_update(
                1,
                CallUpdate::State(CallState::Ended {
                    reason: EndReason::Dropped,
                }),
                cx,
            );
            assert_eq!(second.try_recv_command(), None);
            state.apply_call_update(2, CallUpdate::Hold(HoldState::Local), cx);
            state.apply_call_update(2, CallUpdate::HeldForSwitch, cx);
            assert_eq!(state.call.as_ref().unwrap().id, 2);
            assert!(state.meeting_switch.is_none());
            assert_eq!(
                second.try_recv_command(),
                (prior == HoldState::Active).then_some(CallCommand::Hold(false))
            );
        });
    }

    #[gpui_kit::test]
    fn losing_the_resume_destination_reactivates_the_source(cx: &mut TestAppContext) {
        destination_ends_during_resume(cx, HoldState::Active);
    }

    #[gpui_kit::test]
    fn losing_the_resume_destination_preserves_an_existing_hold(cx: &mut TestAppContext) {
        destination_ends_during_resume(cx, HoldState::Local);
    }

    #[gpui_kit::test]
    fn stale_local_hold_cannot_finish_a_switch(cx: &mut TestAppContext) {
        let (app, mut first) = in_meeting(cx);
        let (handle, mut second) = call_channel();
        app.update(cx, |state, cx| {
            state.next_demo_call = Some(handle);
            state.apply_call_update(1, CallUpdate::Hold(HoldState::Local), cx);
            state.toggle_call_hold(cx);
            assert_eq!(first.try_recv_command(), Some(CallCommand::Hold(false)));
            state.join_chat_meeting("demo-chat-meeting-retro", cx);
            join_preview(state, cx);
            assert_eq!(first.try_recv_command(), Some(CallCommand::HoldForSwitch));
            state.apply_call_update(1, CallUpdate::Hold(HoldState::Local), cx);
            assert_eq!(state.call.as_ref().unwrap().id, 1);
            assert_eq!(second.try_recv_command(), None);
            state.apply_call_update(1, CallUpdate::HeldForSwitch, cx);
            assert_eq!(state.call.as_ref().unwrap().id, 2);
        });
    }

    #[gpui_kit::test]
    fn join_and_resume_wait_for_media_and_leave_targets_only_the_held_meeting(
        cx: &mut TestAppContext,
    ) {
        let (app, mut first) = in_meeting(cx);
        let (handle, mut second) = call_channel();
        app.update(cx, |state, cx| {
            state.next_demo_call = Some(handle);
            state.join_chat_meeting("demo-chat-meeting-retro", cx);
            join_preview(state, cx);
            assert_eq!(first.try_recv_command(), Some(CallCommand::HoldForSwitch));
            assert_eq!(second.try_recv_command(), None);
            assert_eq!(state.call.as_ref().unwrap().id, 1);
            state.apply_call_update(1, CallUpdate::Hold(HoldState::Local), cx);
            state.apply_call_update(1, CallUpdate::HeldForSwitch, cx);
            assert_eq!(state.call.as_ref().unwrap().id, 2);
            assert_eq!(state.held_call.as_ref().unwrap().id, 1);
            state.apply_call_update(2, connected(), cx);
            while second.try_recv_command().is_some() {}
            state.start_meet_now(cx);
            assert!(state.prejoin.is_none());
            state.resume_meeting(1, cx);
            state.resume_meeting(1, cx);
            state.run_remote_command("resume", cx);
            assert_eq!(second.try_recv_command(), Some(CallCommand::HoldForSwitch));
            assert_eq!(second.try_recv_command(), None);
            assert_eq!(first.try_recv_command(), None);
            state.apply_call_update(2, CallUpdate::Hold(HoldState::Local), cx);
            state.apply_call_update(2, CallUpdate::HeldForSwitch, cx);
            assert_eq!(first.try_recv_command(), Some(CallCommand::Hold(false)));
            assert_eq!(state.call.as_ref().unwrap().id, 1);
            assert_eq!(state.held_call.as_ref().unwrap().id, 2);
            state.apply_call_update(1, CallUpdate::Hold(HoldState::Active), cx);
            state.resume_meeting(2, cx);
            assert_eq!(first.try_recv_command(), Some(CallCommand::HoldForSwitch));
            assert_eq!(second.try_recv_command(), None);
            state.apply_call_update(1, CallUpdate::Hold(HoldState::Local), cx);
            state.apply_call_update(1, CallUpdate::HeldForSwitch, cx);
            assert_eq!(second.try_recv_command(), Some(CallCommand::Hold(false)));
            state.apply_call_update(2, CallUpdate::Hold(HoldState::Active), cx);
            assert_eq!(state.call.as_ref().unwrap().id, 2);
            assert_eq!(state.held_call.as_ref().unwrap().id, 1);
            state.leave_held_meeting(2);
            assert!(state.can_resume_meeting(1));
            state.leave_held_meeting(1);
            assert_eq!(first.try_recv_command(), Some(CallCommand::Hangup));
            assert!(!state.can_resume_meeting(1));
            state.resume_meeting(1, cx);
            state.leave_held_meeting(1);
            assert_eq!(second.try_recv_command(), None);
            assert_eq!(first.try_recv_command(), None);
            assert!(state.meeting_switch.is_none());
            state.apply_call_update(
                1,
                CallUpdate::State(CallState::Ended {
                    reason: EndReason::LocalHangup,
                }),
                cx,
            );
            assert_eq!(state.call.as_ref().unwrap().id, 2);
            assert!(state.held_call.is_none());
            assert_eq!(second.try_recv_command(), None);
        });
    }

    /// The app in a running call of each kind that can't make room for another call.
    fn in_calls_without_room(cx: &mut TestAppContext) -> Vec<(&'static str, Entity<AppState>)> {
        let kinds = [
            "lobby",
            "breakout",
            "pending move",
            "consult",
            "another on hold",
        ];
        kinds
            .into_iter()
            .map(|kind| {
                let (app, _control) = in_meeting(cx);
                app.update(cx, |state, _| {
                    let call = state.call.as_mut().unwrap();
                    match kind {
                        "lobby" => call.model.lobby = true,
                        "breakout" => {
                            call.model.breakout = Some(crate::call::model::BreakoutState {
                                room_name: "Room 1".into(),
                                main: None,
                                main_title: "Standup".into(),
                            });
                        }
                        "pending move" => {
                            call.pending_move = Some(crate::call::model::PendingMove {
                                target: MeetingTarget {
                                    thread_id: "19:meeting_room@thread.v2".into(),
                                    organizer_id: "o".into(),
                                    tenant_id: "t".into(),
                                    message_id: None,
                                    meeting_data: None,
                                },
                                title: "Room 1".into(),
                                breakout: None,
                                explicit_join_url: None,
                            });
                        }
                        "consult" => {
                            call.consult = Some(crate::call::model::ConsultCall::new(
                                ("8:orgid:cy".into(), "Cy".into()),
                                "Bea".into(),
                            ));
                        }
                        _ => {
                            let (handle, _control) = call_channel();
                            state.held_call = Some(ActiveCall::new(
                                2,
                                CallModel::meeting("Held", false),
                                handle.commands,
                                None,
                                handle.video,
                            ));
                        }
                    }
                });
                (kind, app)
            })
            .collect()
    }

    type Start = fn(&mut AppState, &mut Context<AppState>);

    #[gpui_kit::test]
    fn a_second_call_says_you_are_in_one_and_brings_it_to_the_front(cx: &mut TestAppContext) {
        let starts: [(&str, Start); 8] = [
            ("chat", |state, cx| {
                state.join_chat_meeting("demo-chat-meeting-retro", cx)
            }),
            ("link", |state, cx| {
                state.join_meeting_link(
                    "https://teams.microsoft.com/l/meetup-join/19%3ameeting_x%40thread.v2/0?context=%7b%22Tid%22%3a%22t%22%2c%22Oid%22%3a%22o%22%7d",
                    cx,
                )
            }),
            ("code", |state, cx| {
                state.join_meeting_link("https://teams.microsoft.com/meet/123456789?p=abc", cx)
            }),
            ("id", |state, cx| {
                state.join_meeting_by_id("234 567 890", "abc", cx).unwrap()
            }),
            ("meet now", |state, cx| state.start_meet_now(cx)),
            ("channel", |state, cx| {
                state.start_channel_meeting("demo-channel-1-2", cx)
            }),
            ("chat call", |state, cx| {
                state.start_chat_call("demo-chat-mara", cx)
            }),
            ("test call", |state, cx| state.start_test_call(cx)),
        ];
        for viewing in [true, false] {
            for (start_name, start) in starts {
                for (kind, app) in in_calls_without_room(cx) {
                    if (start_name, kind) == ("test call", "test") {
                        continue;
                    }
                    app.update(cx, |state, cx| {
                        state.show_call(viewing, cx);
                        start(state, cx);
                        let name = format!("{start_name} during {kind}, shown: {viewing}");
                        let notice = state.notice.as_ref().map(|notice| notice.text.as_ref());
                        assert_eq!(notice, Some("You're already in a call"), "{name}");
                        assert!(state.prejoin.is_none(), "{name}");
                        let call = state.call.as_ref().unwrap();
                        assert!(call.id == 1 && call.viewing, "{name}");
                        assert!(state.raise_call_window, "{name}");
                    });
                }
            }
        }
    }

    #[gpui_kit::test]
    fn joining_the_running_meeting_again_brings_it_to_the_front(cx: &mut TestAppContext) {
        for (viewing, lobby, listed) in [
            (true, false, true),
            (false, false, true),
            (true, true, true),
            (true, false, false),
        ] {
            let (app, mut control) = in_meeting(cx);
            app.update(cx, |state, cx| {
                state.call.as_mut().unwrap().model.lobby = lobby;
                if !listed {
                    state.live_meetings.clear();
                }
                state.show_call(viewing, cx);
                assert!(state.is_in_meeting_of("demo-chat-meeting-standup"));
                assert!(!state.is_in_meeting_of("demo-chat-meeting-retro"));
                state.join_chat_meeting("demo-chat-meeting-standup", cx);
                assert!(state.notice.is_none() && state.prejoin.is_none());
                assert!(state.call.as_ref().unwrap().viewing && state.raise_call_window);
            });
            assert_eq!(control.try_recv_command(), None);
        }
    }

    #[gpui_kit::test]
    fn the_main_meeting_of_a_room_and_a_held_meeting_are_still_mine(cx: &mut TestAppContext) {
        const STANDUP: &str = "demo-chat-meeting-standup";
        let (app, mut first) = in_meeting(cx);
        app.update(cx, |state, cx| {
            let call = state.call.as_mut().unwrap();
            let main = call.meeting_target.take();
            call.meeting_target = main.clone().map(|main| MeetingTarget {
                thread_id: "19:meeting_room@thread.v2".into(),
                ..main
            });
            call.model.breakout = Some(crate::call::model::BreakoutState {
                room_name: "Room 1".into(),
                main: main.clone(),
                main_title: "Standup".into(),
            });
            assert!(state.return_to_meeting_of(STANDUP, cx));
            assert!(state.raise_call_window);
            let listed = std::mem::take(&mut state.live_meetings);
            assert!(state.is_in_meeting_of(STANDUP), "the list expired");
            state.live_meetings = listed;

            let call = state.call.as_mut().unwrap();
            call.model.breakout = None;
            call.meeting_target = main;
        });
        assert_eq!(first.try_recv_command(), None, "the room goes on");

        let (handle, mut second) = call_channel();
        app.update(cx, |state, cx| {
            state.next_demo_call = Some(handle);
            state.join_chat_meeting("demo-chat-meeting-retro", cx);
            join_preview(state, cx);
            state.apply_call_update(1, CallUpdate::Hold(HoldState::Local), cx);
            state.apply_call_update(1, CallUpdate::HeldForSwitch, cx);
            state.apply_call_update(2, connected(), cx);
            while second.try_recv_command().is_some() {}
            assert_eq!(state.held_call.as_ref().unwrap().id, 1);

            state.call.as_mut().unwrap().model.lobby = true;
            state.join_chat_meeting(STANDUP, cx);
            assert_eq!(second.try_recv_command(), None);
            assert!(state.notice.take().is_some(), "the lobby can't be held");

            state.call.as_mut().unwrap().model.lobby = false;
            state.raise_call_window = false;
            for _ in 0..2 {
                state.join_chat_meeting(STANDUP, cx);
            }
            assert_eq!(second.try_recv_command(), Some(CallCommand::HoldForSwitch));
            assert_eq!(second.try_recv_command(), None);
            assert!(state.notice.is_none() && state.prejoin.is_none());
            state.apply_call_update(2, CallUpdate::Hold(HoldState::Local), cx);
            state.apply_call_update(2, CallUpdate::HeldForSwitch, cx);
            assert_eq!(state.call.as_ref().unwrap().id, 1);
            assert!(
                state.raise_call_window,
                "the resumed meeting comes to the front"
            );
        });
    }

    #[gpui_kit::test]
    fn a_group_call_belongs_to_its_chat(cx: &mut TestAppContext) {
        const STANDUP: &str = "demo-chat-meeting-standup";
        for (kind, listed, mine) in [
            (CallKind::Group, true, true),
            (CallKind::Group, false, true),
            (CallKind::Direct, false, false),
            (CallKind::Test, false, false),
        ] {
            let (app, _control) = in_meeting(cx);
            app.update(cx, |state, _| {
                let call = state.call.as_mut().unwrap();
                call.model.kind = kind;
                call.meeting_target = None;
                call.conversation_id = Some(STANDUP.into());
                if !listed {
                    state.live_meetings.clear();
                }
                assert_eq!(state.is_in_meeting_of(STANDUP), mine, "{kind:?} {listed}");
            });
        }
    }

    #[gpui_kit::test]
    fn a_second_press_on_test_call_shows_the_running_one(cx: &mut TestAppContext) {
        let (app, _control) = in_meeting(cx);
        app.update(cx, |state, cx| {
            state.call.as_mut().unwrap().model.kind = CallKind::Test;
            state.start_test_call(cx);
            assert!(state.notice.is_none());
            assert!(state.raise_call_window);
        });
    }

    #[gpui_kit::test]
    fn failed_join_returns_to_the_first_meeting_without_opening_its_mic(cx: &mut TestAppContext) {
        let (app, mut first) = in_meeting(cx);
        let (handle, _second) = call_channel();
        app.update(cx, |state, cx| {
            state.next_demo_call = Some(handle);
            state.show_call(false, cx);
            state.start_meet_now(cx);
            join_preview(state, cx);
            assert_eq!(first.try_recv_command(), Some(CallCommand::HoldForSwitch));
            state.apply_call_update(1, CallUpdate::Hold(HoldState::Local), cx);
            state.apply_call_update(1, CallUpdate::HeldForSwitch, cx);
            state.apply_call_update(
                2,
                CallUpdate::State(CallState::Ended {
                    reason: EndReason::Failed("join failed".into()),
                }),
                cx,
            );
            assert!(state.call_end.is_none());
            assert_eq!(state.call.as_ref().unwrap().id, 1);
            assert!(state.call.as_ref().unwrap().viewing);
            assert_eq!(state.call.as_ref().unwrap().model.hold, HoldState::Local);
            assert_eq!(first.try_recv_command(), None);
            state.toggle_call_hold(cx);
            assert_eq!(first.try_recv_command(), Some(CallCommand::Hold(false)));
        });
    }

    #[gpui_kit::test]
    fn direct_group_and_test_calls_can_hold_for_a_meeting_and_return_on_failure(
        cx: &mut TestAppContext,
    ) {
        for kind in [CallKind::Direct, CallKind::Group, CallKind::Test] {
            let (app, mut first) = in_meeting(cx);
            let (handle, _second) = call_channel();
            app.update(cx, |state, cx| {
                let call = state.call.as_mut().unwrap();
                call.model.kind = kind;
                call.meeting_target = None;
                state.next_demo_call = Some(handle);
                state.join_chat_meeting("demo-chat-meeting-retro", cx);
                assert!(state.prejoin.is_some(), "{kind:?} should open prejoin");
                join_preview(state, cx);
                assert_eq!(
                    first.try_recv_command(),
                    Some(CallCommand::HoldForSwitch),
                    "{kind:?}"
                );
                assert_eq!(state.call.as_ref().unwrap().id, 1, "{kind:?}");
                state.apply_call_update(1, CallUpdate::Hold(HoldState::Local), cx);
                state.apply_call_update(1, CallUpdate::HeldForSwitch, cx);
                assert_eq!(state.call.as_ref().unwrap().id, 2, "{kind:?}");
                assert_eq!(state.held_call.as_ref().unwrap().id, 1, "{kind:?}");
                assert_eq!(state.held_call.as_ref().unwrap().model.kind, kind);

                // If joining the meeting fails, the held call returns on local hold.
                state.apply_call_update(
                    2,
                    CallUpdate::State(CallState::Ended {
                        reason: EndReason::Failed("join failed".into()),
                    }),
                    cx,
                );
                assert_eq!(state.call.as_ref().unwrap().id, 1, "{kind:?}");
                assert!(state.call.as_ref().unwrap().viewing, "{kind:?}");
                assert_eq!(state.call.as_ref().unwrap().model.hold, HoldState::Local);
                assert_eq!(
                    first.try_recv_command(),
                    Some(CallCommand::SetMicSettings(state.call_mic))
                );
                assert_eq!(first.try_recv_command(), None);
            });
        }
    }

    #[gpui_kit::test]
    fn outgoing_chat_and_test_calls_hold_the_active_call_and_stay_resumable_on_failure(
        cx: &mut TestAppContext,
    ) {
        let starts: [(&str, Start); 2] = [
            ("chat call", |state, cx| {
                state.start_chat_call("demo-chat-mara", cx)
            }),
            ("test call", |state, cx| state.start_test_call(cx)),
        ];
        for (name, start) in starts {
            let (app, mut first) = in_meeting(cx);
            let (handle, mut second) = call_channel();
            app.update(cx, |state, cx| {
                state.directory.me = Some(crate::data::Person {
                    user_id: "me-id".into(),
                    display_name: "Me".into(),
                });
                state.sidebar.chats = vec![store::ChatRecord {
                    id: "demo-chat-mara".into(),
                    kind: "oneOnOne".into(),
                    members: vec![
                        store::MemberRecord {
                            user_id: Some("me-id".into()),
                            display_name: "Me".into(),
                        },
                        store::MemberRecord {
                            user_id: Some("demo-mara".into()),
                            display_name: "Mara Lindqvist".into(),
                        },
                    ],
                    ..Default::default()
                }];
                state.call.as_mut().unwrap().model.kind = CallKind::Direct;
                state.call.as_mut().unwrap().meeting_target = None;
                state.show_call(false, cx);
                state.next_demo_call = Some(handle);
                start(state, cx);
                assert!(state.notice.is_none(), "{name}");
                assert_eq!(first.try_recv_command(), Some(CallCommand::HoldForSwitch));
                assert_eq!(second.try_recv_command(), None, "{name}");
                assert_eq!(state.call.as_ref().unwrap().id, 1, "{name}");
                state.apply_call_update(1, CallUpdate::Hold(HoldState::Local), cx);
                state.apply_call_update(1, CallUpdate::HeldForSwitch, cx);
                assert_eq!(state.call.as_ref().unwrap().id, 2, "{name}");
                assert_eq!(state.held_call.as_ref().unwrap().id, 1, "{name}");

                state.apply_call_update(
                    2,
                    CallUpdate::State(CallState::Ended {
                        reason: EndReason::Failed("dial failed".into()),
                    }),
                    cx,
                );
                assert_eq!(state.call.as_ref().unwrap().id, 1, "{name}");
                assert!(state.call.as_ref().unwrap().viewing, "{name}");
                assert_eq!(state.call.as_ref().unwrap().model.hold, HoldState::Local);
            });
        }
    }

    #[gpui_kit::test]
    fn accept_ring_holds_a_switchable_call_and_stays_resumable_on_failure(cx: &mut TestAppContext) {
        let (app, mut first) = in_meeting(cx);
        let (handle, _second) = call_channel();
        app.update(cx, |state, cx| {
            state.call.as_mut().unwrap().model.kind = CallKind::Direct;
            state.call.as_mut().unwrap().meeting_target = None;
            state.show_call(false, cx);
            let ring = calling::IncomingRing {
                ring_id: 42,
                ..crate::call::demo::demo_ring()
            };
            state.push_ring(ring, true, cx);
            state.next_demo_call = Some(handle);
            state.accept_ring(42, calling::AcceptMode::Audio, cx);
            assert_eq!(first.try_recv_command(), Some(CallCommand::HoldForSwitch));
            assert_eq!(state.call.as_ref().unwrap().id, 1);
            assert!(state.rings.get(42).is_some(), "ring stays until hold ack");
            state.apply_call_update(1, CallUpdate::Hold(HoldState::Local), cx);
            state.apply_call_update(1, CallUpdate::HeldForSwitch, cx);
            assert_eq!(state.call.as_ref().unwrap().id, 2);
            assert_eq!(state.held_call.as_ref().unwrap().id, 1);
            assert!(state.rings.get(42).is_none());

            state.apply_call_update(
                2,
                CallUpdate::State(CallState::Ended {
                    reason: EndReason::Failed("answer failed".into()),
                }),
                cx,
            );
            assert_eq!(state.call.as_ref().unwrap().id, 1);
            assert!(state.call.as_ref().unwrap().viewing);
            assert_eq!(state.call.as_ref().unwrap().model.hold, HoldState::Local);
        });
    }

    #[gpui_kit::test]
    fn accept_ring_during_unswitchable_call_keeps_it_alive_and_keeps_ringing(
        cx: &mut TestAppContext,
    ) {
        for (kind, app) in in_calls_without_room(cx) {
            app.update(cx, |state, cx| {
                let ring = calling::IncomingRing {
                    ring_id: 77,
                    ..crate::call::demo::demo_ring()
                };
                state.push_ring(ring, true, cx);
                state.accept_ring(77, calling::AcceptMode::Audio, cx);
                assert_eq!(
                    state.call.as_ref().unwrap().id,
                    1,
                    "{kind}: active call must stay"
                );
                assert!(
                    state.rings.get(77).is_some(),
                    "{kind}: incoming call must keep ringing"
                );
                assert!(
                    state.meeting_switch.is_none(),
                    "{kind}: must not queue a switch"
                );
                assert_eq!(
                    state.notice.as_ref().map(|notice| notice.text.as_ref()),
                    Some("You're already in a call"),
                    "{kind}"
                );
            });
        }
    }

    #[gpui_kit::test]
    fn ring_ending_during_hold_wait_resumes_the_active_call(cx: &mut TestAppContext) {
        let (app, mut first) = in_meeting(cx);
        app.update(cx, |state, cx| {
            let ring = calling::IncomingRing {
                ring_id: 88,
                ..crate::call::demo::demo_ring()
            };
            state.push_ring(ring, true, cx);
            state.accept_ring(88, calling::AcceptMode::Audio, cx);
            assert_eq!(first.try_recv_command(), Some(CallCommand::HoldForSwitch));
            state.decline_ring(88, cx);
            state.apply_call_update(1, CallUpdate::Hold(HoldState::Local), cx);
            state.apply_call_update(1, CallUpdate::HeldForSwitch, cx);
            assert_eq!(state.call.as_ref().unwrap().id, 1);
            assert!(state.held_call.is_none());
            assert_eq!(first.try_recv_command(), Some(CallCommand::Hold(false)));
        });
    }

    /// The other side holds the call, and the switch adds a hold of ours. It ends again when the
    /// second call does not come about.
    #[gpui_kit::test]
    fn a_switch_that_fails_leaves_no_hold_of_ours(cx: &mut TestAppContext) {
        for (prior, resumed) in [
            (HoldState::Active, true),
            (HoldState::Remote, true),
            (HoldState::Local, false),
        ] {
            for start in ["ring", "call", "meeting"] {
                let (app, mut first) = in_meeting(cx);
                app.update(cx, |state, cx| {
                    let call = state.call.as_mut().unwrap();
                    call.model.kind = CallKind::Direct;
                    call.meeting_target = None;
                    state.apply_call_update(1, CallUpdate::Hold(prior), cx);
                    match start {
                        "ring" => {
                            let ring = calling::IncomingRing {
                                ring_id: 89,
                                ..crate::call::demo::demo_ring()
                            };
                            state.push_ring(ring, true, cx);
                            state.accept_ring(89, calling::AcceptMode::Audio, cx);
                            state.decline_ring(89, cx);
                        }
                        "call" => state.start_test_call(cx),
                        _ => {
                            state.join_chat_meeting("demo-chat-meeting-retro", cx);
                            join_preview(state, cx);
                        }
                    }
                    state.call_elsewhere = start != "ring";
                    assert_eq!(first.try_recv_command(), Some(CallCommand::HoldForSwitch));
                    state.apply_call_update(1, CallUpdate::Hold(HoldState::Local), cx);
                    state.apply_call_update(1, CallUpdate::HeldForSwitch, cx);
                    assert_eq!(state.call.as_ref().unwrap().id, 1);
                    assert_eq!(
                        first.try_recv_command(),
                        resumed.then_some(CallCommand::Hold(false)),
                        "{prior:?}, {start}"
                    );
                });
            }
        }
    }

    #[gpui_kit::test]
    fn a_direct_call_comes_back_with_its_own_camera_settings_and_the_system_mute(
        cx: &mut TestAppContext,
    ) {
        let (app, mut first) = in_meeting(cx);
        let (handle, _second) = call_channel();
        app.update(cx, |state, cx| {
            let call = state.call.as_mut().unwrap();
            call.model.kind = CallKind::Direct;
            call.meeting_target = None;
            state.apply_call_update(1, CallUpdate::Muted(false), cx);
            state.next_demo_call = Some(handle);
            state.join_chat_meeting("demo-chat-meeting-retro", cx);
            let id = state.prejoin.as_ref().unwrap().id;
            state.pick_camera_background(Some(id), BackgroundPick::Blur, cx);
            state.pick_camera_quality(Some(id), VideoQuality::P1080, cx);
            join_preview(state, cx);
            state.apply_call_update(1, CallUpdate::Hold(HoldState::Local), cx);
            state.apply_call_update(1, CallUpdate::HeldForSwitch, cx);
            state.apply_call_update(2, connected(), cx);
            assert_eq!(state.call_background, BackgroundPick::Blur);
            state.apply_system_mic(true, true);
            while first.try_recv_command().is_some() {}

            state.resume_meeting(1, cx);
            state.apply_call_update(2, CallUpdate::Hold(HoldState::Local), cx);
            state.apply_call_update(2, CallUpdate::HeldForSwitch, cx);
            assert_eq!(state.call.as_ref().unwrap().id, 1);
            assert_eq!(state.call_background, BackgroundPick::None);
            assert_eq!(state.call_video_quality, VideoQuality::Auto);
            assert_eq!(
                first.try_recv_command(),
                Some(CallCommand::Mute(calling::MuteCommand::Mute))
            );
            assert_eq!(
                first.try_recv_command(),
                Some(CallCommand::SetMicSettings(state.call_mic))
            );
            assert_eq!(first.try_recv_command(), Some(CallCommand::Hold(false)));
        });
    }

    #[gpui_kit::test]
    fn leave_held_meeting_hangs_up_a_held_non_meeting_call(cx: &mut TestAppContext) {
        let (app, mut first) = in_meeting(cx);
        let (handle, _second) = call_channel();
        app.update(cx, |state, cx| {
            state.call.as_mut().unwrap().model.kind = CallKind::Direct;
            state.call.as_mut().unwrap().meeting_target = None;
            state.next_demo_call = Some(handle);
            state.start_test_call(cx);
            assert_eq!(first.try_recv_command(), Some(CallCommand::HoldForSwitch));
            state.apply_call_update(1, CallUpdate::Hold(HoldState::Local), cx);
            state.apply_call_update(1, CallUpdate::HeldForSwitch, cx);
            assert_eq!(
                state.held_call.as_ref().unwrap().model.kind,
                CallKind::Direct
            );
            state.leave_held_meeting(1);
            assert_eq!(first.try_recv_command(), Some(CallCommand::Hangup));
        });
    }

    #[gpui_kit::test]
    fn accepting_guard_blocks_resume_consult_and_another_switch(cx: &mut TestAppContext) {
        let (app, mut first) = in_meeting(cx);
        app.update(cx, |state, cx| {
            state.apply_call_update(1, CallUpdate::Hold(HoldState::Local), cx);
            state.meeting_switch = Some(MeetingSwitch::Accepting { call_id: 1 });
            assert!(state.call_switch_in_flight());
            assert!(!state.can_join_another_meeting());
            assert!(!state.can_transfer_call());
            state.toggle_call_hold(cx);
            assert_eq!(first.try_recv_command(), None);
            state.send_call_command(CallCommand::Hold(false));
            assert_eq!(first.try_recv_command(), None);
        });
    }

    #[gpui_kit::test]
    fn outgoing_call_does_not_hold_when_not_connected(cx: &mut TestAppContext) {
        let (app, mut first) = in_meeting(cx);
        app.update(cx, |state, cx| {
            state.mode.demo = false;
            state.call_launcher = None;
            state.start_test_call(cx);
            assert_eq!(first.try_recv_command(), None);
            assert!(state.meeting_switch.is_none());
            assert!(state.notice.is_some());
        });
    }

    #[gpui_kit::test]
    fn return_to_held_meeting_refuses_while_another_switch_is_in_flight(cx: &mut TestAppContext) {
        const STANDUP: &str = "demo-chat-meeting-standup";
        let (app, mut first) = in_meeting(cx);
        let (handle, mut second) = call_channel();
        app.update(cx, |state, cx| {
            state.next_demo_call = Some(handle);
            state.join_chat_meeting("demo-chat-meeting-retro", cx);
            join_preview(state, cx);
            state.apply_call_update(1, CallUpdate::Hold(HoldState::Local), cx);
            state.apply_call_update(1, CallUpdate::HeldForSwitch, cx);
            state.apply_call_update(2, connected(), cx);
            while first.try_recv_command().is_some() {}
            while second.try_recv_command().is_some() {}

            state.meeting_switch = Some(MeetingSwitch::Accepting { call_id: 2 });
            state.raise_call_window = false;
            assert!(state.return_to_meeting_of(STANDUP, cx));
            assert_eq!(second.try_recv_command(), None);
            assert!(state.notice.is_some());
        });
    }
}
