use calling::{CallCommand, CallHandle, CallSpec, CallUpdate, Callee, HoldState, VideoKey};
use gpui_kit::*;

use super::demo::{DemoCall, start_demo_call};
use super::features::TransferCandidate;
use super::model::{ActiveCall, CallModel, ConsultCall, ConsultTransfer};
use crate::app_state::{AppEvent, AppState};

const CONSULT_REPORT_NOTE: &str = "consult call, the first call is on hold";

pub(super) fn send_to(call: &ActiveCall, command: CallCommand) -> bool {
    if let Some(report) = &call.report {
        report.borrow_mut().command(&command);
    }
    call.commands.send(command).is_ok()
}

impl AppState {
    pub fn start_consult(&mut self, target: TransferCandidate, cx: &mut Context<Self>) {
        self.close_transfer_picker(cx);
        if !self.can_transfer_call() {
            return;
        }
        let handle = if self.mode.demo {
            Some(start_demo_call(DemoCall::People(vec![(
                target.mri.clone(),
                target.name.clone(),
            )])))
        } else {
            self.call_launcher.clone().map(|launcher| {
                launcher.start_consult(CallSpec::People {
                    callees: vec![Callee {
                        mri: target.mri.clone(),
                        display_name: target.name.clone(),
                    }],
                    thread_id: target.chat_id.clone(),
                })
            })
        };
        let Some(handle) = handle else {
            self.raise_notice(
                app_base::ui_locale::tr("calls.notice.not_connected"),
                None,
                cx,
            );
            return;
        };
        self.begin_consult(target, handle, cx);
    }

    fn begin_consult(
        &mut self,
        target: TransferCandidate,
        handle: CallHandle,
        cx: &mut Context<Self>,
    ) {
        let callee = (target.mri.clone(), target.name.clone());
        self.note_call_feature("consult", format!("start with {}", target.mri));
        self.send_call_command(CallCommand::Hold(true));
        let Some(held) = self.call.take() else {
            return;
        };
        let held_name = held.model.peer_name.clone();
        self.held_call = Some(held);
        if let Some(user_id) = target.user_id.clone() {
            self.request_avatars(vec![user_id], cx);
        }
        let model = CallModel::people(&target.name, std::slice::from_ref(&callee));
        self.begin_call(handle, model, Some(target.chat_id), cx);
        if let Some(call) = self.call.as_mut() {
            call.consult = Some(ConsultCall::new(callee, held_name));
        }
        self.note_call_feature("consult", CONSULT_REPORT_NOTE.to_owned());
        cx.notify();
    }

    pub fn transfer_consulted(&mut self, cx: &mut Context<Self>) {
        let (Some(call), Some(held)) = (self.call.as_mut(), self.held_call.as_ref()) else {
            return;
        };
        if !call.ready_to_transfer() {
            return;
        }
        let replaces = call.replacement.clone();
        let Some(consult) = call.consult.as_mut() else {
            return;
        };
        consult.transfer = ConsultTransfer::Pending;
        let (mri, display_name) = consult.target.clone();
        send_to(
            held,
            CallCommand::Transfer {
                target: Callee { mri, display_name },
                replaces,
            },
        );
        cx.notify();
    }

    pub fn resume_held_call(&mut self, _cx: &mut Context<Self>) {
        let (Some(call), Some(held)) = (self.call.as_ref(), self.held_call.as_ref()) else {
            return;
        };
        if call.consult.is_none() || call.merging.is_some() {
            return;
        }
        // Mic settings changed during the consult call reached only that call.
        send_to(held, CallCommand::SetMicSettings(self.call_mic));
        send_to(held, CallCommand::Hold(false));
        send_to(call, CallCommand::Hangup);
    }

    pub(super) fn is_held_call(&self, call_id: u64) -> bool {
        self.held_call
            .as_ref()
            .is_some_and(|held| held.id == call_id)
    }

    pub(super) fn apply_held_call_update(&mut self, update: CallUpdate, cx: &mut Context<Self>) {
        let Some(held) = self.held_call.as_mut() else {
            return;
        };
        match update {
            CallUpdate::Notice(text) => {
                self.raise_notice(app_base::ui_locale::localize_notice(&text), None, cx);
                return;
            }
            CallUpdate::TransferResult { succeeded } => {
                self.settle_consult_transfer(succeeded);
                self.end_consult_without_hold();
                cx.notify();
                return;
            }
            CallUpdate::ReplacementLink(replacement) => {
                held.replacement = Some(replacement);
                cx.notify();
                return;
            }
            CallUpdate::VideoReady
            | CallUpdate::Caption(_)
            | CallUpdate::Levels { .. }
            | CallUpdate::Stats { .. }
            | CallUpdate::Sample(_)
            | CallUpdate::Health(_) => return,
            CallUpdate::VideoStopped(key) => {
                held.pictures.forget(&key, cx);
                return;
            }
            other => {
                let sharer_before = held.model.screen_sharer.clone();
                let hold_before = held.model.hold;
                held.model.apply(other);
                let hold_changed = hold_before != held.model.hold;
                if held.model.screen_sharer != sharer_before {
                    // `VideoReady` is ignored while held, so the old sharer's
                    // frame may still wait in the hub to be drained on resume.
                    held.video.forget(&VideoKey::Screen);
                    held.pictures.forget(&VideoKey::Screen, cx);
                }
                super::actions::drop_stopped_media(held, cx);
                if hold_changed {
                    self.end_consult_without_hold();
                }
            }
        }
        if self
            .held_call
            .as_ref()
            .is_some_and(|held| held.model.ended_reason().is_none())
        {
            self.sync_call_presence();
            return;
        }
        let Some(mut ended) = self.held_call.take() else {
            return;
        };
        self.stop_system_mic();
        if let Some(thread) = ended.chat_thread() {
            cx.emit(AppEvent::CaptionsEnded {
                thread: thread.to_owned(),
                call_id: ended.id,
            });
        }
        self.sync_call_presence();
        ended.pictures.clear(cx);
        let consult = self.call.as_mut().and_then(|call| {
            // The person on hold left that call because the open one took them over.
            if call.merging.is_some() {
                call.consult = None;
            }
            let transferred = call
                .consult
                .as_ref()
                .is_some_and(|consult| consult.transfer == ConsultTransfer::Done);
            if transferred {
                None
            } else {
                call.consult.take()
            }
        });
        if let Some(consult) = consult {
            self.raise_notice(
                app_base::ui_locale::tr_with(
                    "calls.notice.consult_hung_up",
                    &[("name", consult.held_name.as_str())],
                ),
                None,
                cx,
            );
        }
        self.refresh_call_history_after_call(cx);
        cx.emit(AppEvent::Call);
        cx.notify();
    }

    /// The hold of the first call failed, so that person would hear the consultation. A pending
    /// transfer still needs the consult call.
    fn end_consult_without_hold(&self) {
        let (Some(call), Some(held)) = (self.call.as_ref(), self.held_call.as_ref()) else {
            return;
        };
        let idle = call
            .consult
            .as_ref()
            .is_some_and(|consult| consult.transfer == ConsultTransfer::Idle);
        if idle && call.merging.is_none() && held.model.hold == HoldState::Active {
            send_to(call, CallCommand::Hangup);
        }
    }

    fn settle_consult_transfer(&mut self, succeeded: bool) {
        let Some(call) = self.call.as_mut() else {
            return;
        };
        let Some(consult) = call.consult.as_mut() else {
            return;
        };
        consult.transfer = if succeeded {
            ConsultTransfer::Done
        } else {
            ConsultTransfer::Idle
        };
        if succeeded {
            send_to(call, CallCommand::Hangup);
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::time::Instant;

    use calling::{
        CallCommand, CallControl, CallState, CallUpdate, Callee, EndReason, HoldState, Replacement,
        call_channel,
    };
    use gpui_kit::{AppContext as _, Entity, TestAppContext};
    use store::Store;

    use super::{ActiveCall, CallModel, ConsultCall, TransferCandidate};
    use crate::app_state::{AppState, Mode};

    const HELD_ID: u64 = 7;
    const CONSULT_ID: u64 = 8;

    fn connected(name: &str, mri: &str) -> CallModel {
        let mut model = CallModel::people(name, &[(mri.into(), name.into())]);
        model.apply(CallUpdate::State(CallState::Connected {
            since: Instant::now(),
        }));
        model
    }

    #[gpui_kit::test]
    fn quitting_hangs_up_the_held_call_too(cx: &mut TestAppContext) {
        let (app, mut held, mut consult) = consulting(cx);
        cx.update(|cx| app.update(cx, |state, cx| state.hang_up_all(cx)));
        assert_eq!(consult.try_recv_command(), Some(CallCommand::Hangup));
        assert_eq!(held.try_recv_command(), Some(CallCommand::Hangup));
    }

    fn consulting(cx: &mut TestAppContext) -> (Entity<AppState>, CallControl, CallControl) {
        cx.update(gpui_kit::init);
        let store = Arc::new(Store::open_in_memory().unwrap());
        let app = cx.update(|cx| cx.new(|_| AppState::new(store, Mode::default())));
        let (held_handle, held_control) = call_channel();
        let (consult_handle, consult_control) = call_channel();
        cx.update(|cx| {
            app.update(cx, |state, _| {
                let mut held_model = connected("Chris", "8:orgid:chris");
                held_model.apply(CallUpdate::Hold(HoldState::Local));
                state.held_call = Some(ActiveCall::new(
                    HELD_ID,
                    held_model,
                    held_handle.commands,
                    None,
                    held_handle.video,
                ));
                let mut consult = ActiveCall::new(
                    CONSULT_ID,
                    connected("Ana", "8:orgid:ana"),
                    consult_handle.commands,
                    None,
                    consult_handle.video,
                );
                consult.consult = Some(ConsultCall::new(
                    ("8:orgid:ana".into(), "Ana".into()),
                    "Chris".into(),
                ));
                state.call = Some(consult);
            })
        });
        (app, held_control, consult_control)
    }

    fn ended() -> CallUpdate {
        CallUpdate::State(CallState::Ended {
            reason: EndReason::LocalHangup,
        })
    }

    fn leg() -> Replacement {
        Replacement {
            link: "https://cc/ana/replacement".into(),
            participant_id: Some("leg-ana".into()),
        }
    }

    #[gpui_kit::test]
    fn consulting_holds_the_first_call_and_shows_the_consult_call(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let store = Arc::new(Store::open_in_memory().unwrap());
        let app = cx.update(|cx| cx.new(|_| AppState::new(store, Mode::default())));
        let (held_handle, mut held_control) = call_channel();
        let (consult_handle, _consult_control) = call_channel();
        let target = TransferCandidate {
            mri: "8:orgid:ana".into(),
            name: "Ana".into(),
            user_id: Some("ana".into()),
            chat_id: "19:ana".into(),
        };
        cx.update(|cx| {
            app.update(cx, |state, cx| {
                state.call = Some(ActiveCall::new(
                    HELD_ID,
                    connected("Chris", "8:orgid:chris"),
                    held_handle.commands,
                    None,
                    held_handle.video,
                ));
                state.begin_consult(target, consult_handle, cx);
                assert_eq!(state.held_call.as_ref().unwrap().id, HELD_ID);
                let call = state.call.as_ref().unwrap();
                assert_ne!(call.id, HELD_ID);
                assert_eq!(call.model.peer_name, "Ana");
                assert_eq!(
                    call.consult.as_ref().unwrap().banner_text(),
                    "Chris is on hold"
                );
            })
        });
        assert_eq!(
            held_control.try_recv_command(),
            Some(CallCommand::Hold(true))
        );
    }

    #[gpui_kit::test]
    fn the_transfer_goes_to_the_held_call_with_the_consulted_persons_leg(cx: &mut TestAppContext) {
        let (app, mut held_control, mut consult_control) = consulting(cx);
        cx.update(|cx| {
            app.update(cx, |state, cx| {
                state.transfer_consulted(cx);
                state.apply_call_update(CONSULT_ID, CallUpdate::ReplacementLink(leg()), cx);
                state.transfer_consulted(cx);
                state.transfer_consulted(cx);
            })
        });
        assert_eq!(
            held_control.try_recv_command(),
            Some(CallCommand::Transfer {
                target: Callee {
                    mri: "8:orgid:ana".into(),
                    display_name: "Ana".into()
                },
                replaces: Some(leg()),
            })
        );
        assert_eq!(held_control.try_recv_command(), None);
        assert_eq!(consult_control.try_recv_command(), None);
    }

    #[gpui_kit::test]
    fn a_failed_transfer_can_be_tried_again_and_a_completed_one_ends_both_calls(
        cx: &mut TestAppContext,
    ) {
        let (app, mut held_control, mut consult_control) = consulting(cx);
        cx.update(|cx| {
            app.update(cx, |state, cx| {
                state.apply_call_update(CONSULT_ID, CallUpdate::ReplacementLink(leg()), cx);
                state.transfer_consulted(cx);
                state.apply_call_update(
                    HELD_ID,
                    CallUpdate::TransferResult { succeeded: false },
                    cx,
                );
                state.transfer_consulted(cx);
                state.apply_call_update(
                    HELD_ID,
                    CallUpdate::TransferResult { succeeded: true },
                    cx,
                );
                state.apply_call_update(HELD_ID, ended(), cx);
                assert!(state.held_call.is_none());
                assert!(state.call.as_ref().unwrap().consult.is_some());
                state.apply_call_update(CONSULT_ID, ended(), cx);
                assert!(state.call.is_none());
                assert_eq!(
                    state.notice.as_ref().unwrap().text,
                    "Call transferred to Ana"
                );
            })
        });
        assert!(matches!(
            held_control.try_recv_command(),
            Some(CallCommand::Transfer { .. })
        ));
        assert!(matches!(
            held_control.try_recv_command(),
            Some(CallCommand::Transfer { .. })
        ));
        assert_eq!(
            consult_control.try_recv_command(),
            Some(CallCommand::Hangup)
        );
    }

    #[gpui_kit::test]
    fn the_consult_call_keeps_going_when_the_held_caller_hangs_up(cx: &mut TestAppContext) {
        let (app, _held_control, mut consult_control) = consulting(cx);
        cx.update(|cx| {
            app.update(cx, |state, cx| {
                state.apply_call_update(HELD_ID, ended(), cx);
                assert!(state.held_call.is_none());
                let call = state.call.as_ref().expect("consult call stays");
                assert_eq!(call.id, CONSULT_ID);
                assert!(call.consult.is_none());
                assert!(call.model.is_active());
                assert_eq!(state.notice.as_ref().unwrap().text, "Chris hung up");
            })
        });
        assert_eq!(consult_control.try_recv_command(), None);
    }

    #[gpui_kit::test]
    fn the_held_call_comes_back_when_the_consult_ends_and_resume_ends_the_consult(
        cx: &mut TestAppContext,
    ) {
        let (app, mut held_control, mut consult_control) = consulting(cx);
        cx.update(|cx| {
            app.update(cx, |state, cx| {
                state.resume_held_call(cx);
                state.apply_call_update(CONSULT_ID, ended(), cx);
                let call = state.call.as_ref().expect("held call is back");
                assert_eq!(call.id, HELD_ID);
                assert!(state.held_call.is_none());
                assert_eq!(
                    state.notice.as_ref().unwrap().text,
                    "The consultation ended"
                );
            })
        });
        assert_eq!(
            held_control.try_recv_command(),
            Some(CallCommand::SetMicSettings(calling::MicSettings::default()))
        );
        assert_eq!(
            held_control.try_recv_command(),
            Some(CallCommand::Hold(false))
        );
        assert_eq!(
            consult_control.try_recv_command(),
            Some(CallCommand::Hangup)
        );
    }

    #[gpui_kit::test]
    fn mic_settings_changed_during_the_consult_reach_the_held_call_when_it_is_back(
        cx: &mut TestAppContext,
    ) {
        let (app, mut held_control, mut consult_control) = consulting(cx);
        let changed = calling::MicSettings {
            auto_gain: false,
            ..calling::MicSettings::default()
        };
        cx.update(|cx| app.update(cx, |state, cx| state.set_call_mic(changed, cx)));
        assert_eq!(
            consult_control.try_recv_command(),
            Some(CallCommand::SetMicSettings(changed))
        );
        assert_eq!(held_control.try_recv_command(), None);
        cx.update(|cx| {
            app.update(cx, |state, cx| {
                state.apply_call_update(CONSULT_ID, ended(), cx)
            })
        });
        assert_eq!(
            held_control.try_recv_command(),
            Some(CallCommand::SetMicSettings(changed))
        );
    }

    #[gpui_kit::test]
    fn video_that_came_while_held_shows_once_the_call_is_back(cx: &mut TestAppContext) {
        let (app, _held_control, _consult_control) = consulting(cx);
        // A hub whose `VideoReady` notices the test can read.
        let (mut held_media, _) = calling::call_channel();
        let hub = held_media.video.clone();
        let key = calling::VideoKey::Person("8:orgid:chris".into());
        cx.update(|cx| {
            app.update(cx, |state, cx| {
                state.held_call.as_mut().unwrap().video = hub.clone();
                hub.publish(key.clone(), calling::VideoPicture::solid(4, 4, 10, 20, 30));
                assert_eq!(held_media.updates.try_recv(), Ok(CallUpdate::VideoReady));
                state.apply_call_update(HELD_ID, CallUpdate::VideoReady, cx);
                state.apply_call_update(CONSULT_ID, ended(), cx);
                let call = state.call.as_ref().expect("held call is back");
                assert_eq!(call.id, HELD_ID);
                assert!(call.pictures.live(&key, Instant::now()).is_some());
            })
        });
        // The next frame of the call that is back announces itself again.
        hub.publish(key, calling::VideoPicture::solid(4, 4, 40, 50, 60));
        assert_eq!(held_media.updates.try_recv(), Ok(CallUpdate::VideoReady));
    }

    #[gpui_kit::test]
    fn a_share_that_stopped_while_held_is_gone_once_the_call_is_back(cx: &mut TestAppContext) {
        let (app, _held_control, _consult_control) = consulting(cx);
        let key = calling::VideoKey::Screen;
        cx.update(|cx| {
            app.update(cx, |state, cx| {
                let held = state.held_call.as_mut().unwrap();
                held.model
                    .apply(CallUpdate::ScreenShare(Some("8:orgid:chris".into())));
                held.video
                    .publish(key.clone(), calling::VideoPicture::solid(4, 4, 10, 20, 30));
                held.pictures.apply(&held.video, cx);
                held.stage_fullscreen = true;
                held.share_stage.popped = true;
                state.apply_call_update(HELD_ID, CallUpdate::ScreenShare(None), cx);
                state.apply_call_update(CONSULT_ID, ended(), cx);
                let call = state.call.as_ref().expect("held call is back");
                assert_eq!(call.id, HELD_ID);
                assert!(call.pictures.live(&key, Instant::now()).is_none());
                assert!(!call.stage_fullscreen);
                assert!(!call.share_stage.popped);
            })
        });
    }

    #[gpui_kit::test]
    fn a_new_sharer_while_held_does_not_show_the_old_share(cx: &mut TestAppContext) {
        let (app, _held_control, _consult_control) = consulting(cx);
        let key = calling::VideoKey::Screen;
        cx.update(|cx| {
            app.update(cx, |state, cx| {
                let held = state.held_call.as_mut().unwrap();
                held.model
                    .apply(CallUpdate::ScreenShare(Some("8:orgid:chris".into())));
                held.video
                    .publish(key.clone(), calling::VideoPicture::solid(4, 4, 10, 20, 30));
                held.pictures.apply(&held.video, cx);
                let new_sharer = CallUpdate::ScreenShare(Some("8:orgid:dana".into()));
                state.apply_call_update(HELD_ID, new_sharer, cx);
                state.apply_call_update(CONSULT_ID, ended(), cx);
                let call = state.call.as_ref().expect("held call is back");
                assert_eq!(call.model.screen_sharer.as_deref(), Some("8:orgid:dana"));
                assert!(call.pictures.live(&key, Instant::now()).is_none());
            })
        });
    }

    #[gpui_kit::test]
    fn a_new_sharer_while_held_does_not_show_the_old_sharers_pending_frame(
        cx: &mut TestAppContext,
    ) {
        let (app, _held_control, _consult_control) = consulting(cx);
        let key = calling::VideoKey::Screen;
        cx.update(|cx| {
            app.update(cx, |state, cx| {
                let held = state.held_call.as_mut().unwrap();
                held.model
                    .apply(CallUpdate::ScreenShare(Some("8:orgid:chris".into())));
                // Arrives while held, so it is never drained.
                held.video
                    .publish(key.clone(), calling::VideoPicture::solid(4, 4, 10, 20, 30));
                state.apply_call_update(HELD_ID, CallUpdate::VideoReady, cx);
                let new_sharer = CallUpdate::ScreenShare(Some("8:orgid:dana".into()));
                state.apply_call_update(HELD_ID, new_sharer, cx);
                state.apply_call_update(CONSULT_ID, ended(), cx);
                let call = state.call.as_ref().expect("held call is back");
                assert_eq!(call.model.screen_sharer.as_deref(), Some("8:orgid:dana"));
                assert!(call.pictures.live(&key, Instant::now()).is_none());
            })
        });
    }

    #[gpui_kit::test]
    fn a_share_stopped_and_started_again_while_held_comes_back_unzoomed(cx: &mut TestAppContext) {
        let (app, _held_control, _consult_control) = consulting(cx);
        let chris = || CallUpdate::ScreenShare(Some("8:orgid:chris".into()));
        cx.update(|cx| {
            app.update(cx, |state, cx| {
                let held = state.held_call.as_mut().unwrap();
                held.model.apply(chris());
                held.stage_fullscreen = true;
                held.share_stage.popped = true;
                held.share_stage
                    .view
                    .zoom_around(2., (0., 0.), (100., 100.));
                assert!(held.share_stage.view.is_zoomed());
                state.apply_call_update(HELD_ID, CallUpdate::ScreenShare(None), cx);
                state.apply_call_update(HELD_ID, chris(), cx);
                state.apply_call_update(CONSULT_ID, ended(), cx);
                let call = state.call.as_ref().expect("held call is back");
                assert_eq!(call.model.screen_sharer.as_deref(), Some("8:orgid:chris"));
                assert!(!call.stage_fullscreen);
                assert!(!call.share_stage.popped);
                assert!(!call.share_stage.view.is_zoomed());
            })
        });
    }

    #[gpui_kit::test]
    fn a_video_that_stopped_while_held_is_gone_once_the_call_is_back(cx: &mut TestAppContext) {
        let (app, _held_control, _consult_control) = consulting(cx);
        let key = calling::VideoKey::Person("8:orgid:chris".into());
        cx.update(|cx| {
            app.update(cx, |state, cx| {
                let held = state.held_call.as_mut().unwrap();
                held.video
                    .publish(key.clone(), calling::VideoPicture::solid(4, 4, 10, 20, 30));
                held.pictures.apply(&held.video, cx);
                state.apply_call_update(HELD_ID, CallUpdate::VideoStopped(key.clone()), cx);
                let held = state.held_call.as_ref().unwrap();
                assert!(held.pictures.live(&key, Instant::now()).is_none());
                state.apply_call_update(CONSULT_ID, ended(), cx);
                let call = state.call.as_ref().expect("held call is back");
                assert!(call.pictures.live(&key, Instant::now()).is_none());
            })
        });
    }

    #[gpui_kit::test]
    fn held_call_updates_never_reach_the_visible_consult_call(cx: &mut TestAppContext) {
        let (app, _held_control, _consult_control) = consulting(cx);
        cx.update(|cx| {
            app.update(cx, |state, cx| {
                state.apply_call_update(HELD_ID, CallUpdate::Hold(HoldState::Active), cx);
                assert_eq!(
                    state.held_call.as_ref().unwrap().model.hold,
                    HoldState::Active
                );
                assert_eq!(state.call.as_ref().unwrap().model.hold, HoldState::Active);
                assert_eq!(state.call.as_ref().unwrap().model.peer_name, "Ana");
                assert!(!state.can_transfer_call());
            })
        });
    }

    #[gpui_kit::test]
    fn a_failed_hold_of_the_first_call_ends_the_consult(cx: &mut TestAppContext) {
        let (app, mut held_control, mut consult_control) = consulting(cx);
        cx.update(|cx| {
            app.update(cx, |state, cx| {
                state.apply_call_update(HELD_ID, CallUpdate::Hold(HoldState::Local), cx);
                assert_eq!(consult_control.try_recv_command(), None);
                state.apply_call_update(HELD_ID, CallUpdate::Hold(HoldState::Active), cx);
                assert_eq!(
                    consult_control.try_recv_command(),
                    Some(CallCommand::Hangup)
                );
                state.apply_call_update(CONSULT_ID, ended(), cx);
                assert_eq!(state.call.as_ref().unwrap().id, HELD_ID);
                assert!(state.held_call.is_none());
            })
        });
        assert_eq!(
            held_control.try_recv_command(),
            Some(CallCommand::SetMicSettings(calling::MicSettings::default()))
        );
        assert_eq!(held_control.try_recv_command(), None);
    }

    #[gpui_kit::test]
    fn a_failed_hold_ends_the_consult_only_after_a_pending_transfer_fails(cx: &mut TestAppContext) {
        let (app, _held_control, mut consult_control) = consulting(cx);
        cx.update(|cx| {
            app.update(cx, |state, cx| {
                state.apply_call_update(CONSULT_ID, CallUpdate::ReplacementLink(leg()), cx);
                state.transfer_consulted(cx);
                state.apply_call_update(HELD_ID, CallUpdate::Hold(HoldState::Active), cx);
                assert_eq!(consult_control.try_recv_command(), None);
                state.apply_call_update(
                    HELD_ID,
                    CallUpdate::TransferResult { succeeded: false },
                    cx,
                );
            })
        });
        assert_eq!(
            consult_control.try_recv_command(),
            Some(CallCommand::Hangup)
        );
    }
}
