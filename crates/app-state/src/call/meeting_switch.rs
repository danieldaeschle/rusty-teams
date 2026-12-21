use calling::{CallCommand, HoldState, MeetingTarget};
use gpui_kit::Context;

use super::actions::drop_stopped_media;
use super::consult::send_to;
use super::prejoin::{JoinOptions, PendingJoin};
use super::{ActiveCall, CallKind};
use crate::app_state::AppState;

/// The destination must not open its microphone until the current media loop
/// has acknowledged the hold. There is at most one switch in flight.
pub(crate) enum MeetingSwitch {
    Join(PendingJoin, JoinOptions),
    Resume { id: u64, was_active: bool },
}

fn switchable(call: &ActiveCall) -> bool {
    call.model.kind == CallKind::Meeting
        && call.model.is_live()
        && !call.model.lobby
        // A closed room needs the active call's return-to-main handler.
        && call.model.breakout.is_none()
        && call.pending_move.is_none()
        && !call.pending_leave
        && call.consult.is_none()
}

impl AppState {
    pub(super) fn can_join_another_meeting(&self) -> bool {
        self.meeting_switch.is_none()
            && self.held_call.is_none()
            && self.call.as_ref().is_some_and(switchable)
    }

    pub(super) fn can_join_target(&self, target: &MeetingTarget) -> bool {
        self.can_join_another_meeting()
            && self.call.as_ref().is_some_and(|call| {
                let Some(current) = &call.meeting_target else {
                    return call.conversation_id.as_ref() != Some(&target.thread_id);
                };
                current.thread_id != target.thread_id
                    || current.message_id.as_deref().unwrap_or("0")
                        != target.message_id.as_deref().unwrap_or("0")
            })
    }

    pub(super) fn hold_for_meeting(
        &mut self,
        join: PendingJoin,
        options: JoinOptions,
        cx: &mut Context<Self>,
    ) {
        self.switch_meeting(MeetingSwitch::Join(join, options), cx);
    }

    pub fn can_resume_meeting(&self, id: u64) -> bool {
        self.meeting_switch.is_none()
            && self.call.as_ref().is_some_and(switchable)
            && self.held_call.as_ref().is_some_and(|held| {
                held.id == id && switchable(held) && held.model.hold == HoldState::Local
            })
    }

    pub fn resume_meeting(&mut self, id: u64, cx: &mut Context<Self>) {
        if self.can_resume_meeting(id) {
            let was_active = self
                .call
                .as_ref()
                .is_some_and(|call| call.model.hold == HoldState::Active);
            self.switch_meeting(MeetingSwitch::Resume { id, was_active }, cx);
        }
    }

    pub fn leave_held_meeting(&mut self, id: u64) {
        if let Some(held) = self.held_call.as_mut().filter(|held| {
            held.id == id
                && held.model.kind == CallKind::Meeting
                && !held.pending_leave
                && self.meeting_switch.is_none()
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
        self.transcript_panel = None;
        call.share_menu_open = false;
        call.share_stage.popped = false;
        self.held_call = Some(call);
    }

    /// Restore the stage without opening the microphone. Only an explicit
    /// Resume requests media, after the system mute has been applied.
    pub(super) fn restore_held_call(&mut self, mut call: ActiveCall, cx: &mut Context<Self>) {
        // The video hub sends no further VideoReady until we drain held frames.
        call.pictures.apply(&call.video, cx);
        drop_stopped_media(&mut call, cx);
        let meeting = call.model.kind == CallKind::Meeting;
        if meeting {
            call.viewing = true;
            self.call_background = call.model.background.clone();
            self.call_video_quality = call.model.video_quality;
        }
        self.call = Some(call);
        if meeting {
            self.follow_system_mic(cx);
        } else {
            if let Some(call) = self.call.as_ref() {
                self.system_mic.show_mute(call.model.muted);
            }
            // Only the consult call received mic settings changed during the consult.
            self.send_call_command(CallCommand::SetMicSettings(self.call_mic));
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
            MeetingSwitch::Join(pending, options) => self.connect_pending(pending, &options, cx),
            MeetingSwitch::Resume { id, was_active } => {
                let Some(next) = self.held_call.take_if(|held| held.id == id) else {
                    // The destination ended while the source was silencing its media.
                    // Consume this hold acknowledgement before allowing another switch.
                    if was_active {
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
    use crate::call::BackgroundPick;

    fn connected() -> CallUpdate {
        CallUpdate::State(CallState::Connected {
            since: Instant::now(),
        })
    }

    fn join_preview(state: &mut AppState, cx: &mut Context<AppState>) {
        let id = state.prejoin.as_ref().unwrap().id;
        state.confirm_prejoin(id, JoinOptions::default(), cx);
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
            assert!(state.cancel_pending_join(id, cx));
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
}
