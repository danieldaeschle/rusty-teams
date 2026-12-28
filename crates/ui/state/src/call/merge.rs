use std::time::Duration;

use calling::{CallCommand, Callee, HoldState, Replacement};
use gpui_kit::*;

use super::consult::send_to;
use super::model::{ActiveCall, CallKind};
use crate::app_state::{AppEvent, AppState};
use crate::runtime;

/// The service answers a merge with a callback. Without one the calls must not stay locked.
const MERGE_ANSWER_TIMEOUT: Duration = Duration::from_secs(30);

struct Merge {
    callee: Callee,
    replaces: Replacement,
    /// Two one-to-one calls need a group chat of everybody first, as in Teams.
    group_with: Option<[String; 2]>,
}

/// The other person of a one-to-one call and their user id.
fn peer_of(call: &ActiveCall) -> Option<(Callee, String)> {
    let peer = call.model.tiles.first()?;
    let callee = Callee {
        mri: peer.mri.clone(),
        display_name: peer.name.clone(),
    };
    Some((callee, peer.user_id.clone()?))
}

impl AppState {
    fn merge_plan(&self) -> Option<Merge> {
        let (call, held) = (self.call.as_ref()?, self.held_call.as_ref()?);
        let consult_idle = call
            .consult
            .as_ref()
            .is_none_or(|consult| consult.transfer == super::model::ConsultTransfer::Idle);
        let ready = call.model.is_live()
            && !call.model.lobby
            && call.merging.is_none()
            && !call.pending_leave
            && consult_idle
            && self.meeting_switch.is_none()
            && held.model.is_live()
            && held.model.kind == CallKind::Direct
            && held.model.hold == HoldState::Local
            && !held.pending_leave;
        if !ready {
            return None;
        }
        let replaces = held.replacement.clone()?;
        let (callee, held_user) = peer_of(held)?;
        let group_with = match call.model.kind {
            CallKind::Direct => Some([peer_of(call)?.1, held_user]),
            CallKind::Group => None,
            CallKind::Meeting | CallKind::Test => return None,
        };
        Some(Merge {
            callee,
            replaces,
            group_with,
        })
    }

    pub fn can_merge_calls(&self) -> bool {
        self.merge_plan().is_some()
    }

    pub fn merging_calls(&self) -> bool {
        self.call
            .as_ref()
            .is_some_and(|call| call.merging.is_some())
    }

    /// Takes the person on hold into the call that is open. The call on hold ends once they are in.
    pub fn merge_calls(&mut self, cx: &mut Context<Self>) {
        let Some(plan) = self.merge_plan() else {
            return;
        };
        let Some(call) = self.call.as_mut() else {
            return;
        };
        let call_id = call.id;
        call.merging = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(MERGE_ANSWER_TIMEOUT).await;
            this.update(cx, |state, cx| {
                if state.call.as_ref().is_some_and(|call| call.id == call_id) {
                    state.settle_merge(false, cx);
                }
            })
            .ok();
        }));
        cx.emit(AppEvent::Call);
        cx.notify();
        let (true, Some(members)) = (!self.mode.demo, plan.group_with.as_ref()) else {
            self.send_merge(plan, None);
            return;
        };
        let Some(engine) = self.engine.clone() else {
            self.settle_merge(false, cx);
            return;
        };
        let members = members.clone();
        let receiver = runtime::spawn(async move { engine.create_group(&members, None).await });
        cx.spawn(async move |this, cx| {
            let created = receiver.await.ok().and_then(Result::ok);
            this.update(cx, |state, cx| {
                let waits = |call: &ActiveCall| call.id == call_id && call.merging.is_some();
                if !state.call.as_ref().is_some_and(waits) {
                    return;
                }
                match created {
                    Some(thread_id) if state.held_call.is_some() => {
                        state.send_merge(plan, Some(thread_id))
                    }
                    _ => state.settle_merge(false, cx),
                }
            })
            .ok();
        })
        .detach();
    }

    fn send_merge(&mut self, plan: Merge, group_thread: Option<String>) {
        self.send_call_command(CallCommand::Merge {
            callee: plan.callee,
            replaces: plan.replaces,
            group_thread,
        });
    }

    pub(super) fn settle_merge(&mut self, succeeded: bool, cx: &mut Context<Self>) {
        let Some(call) = self.call.as_mut().filter(|call| call.merging.is_some()) else {
            return;
        };
        call.merging = None;
        if succeeded {
            call.consult = None;
            if let Some(held) = self.held_call.as_mut() {
                held.pending_leave = send_to(held, CallCommand::Hangup);
            }
        } else if self.held_call.is_some() {
            self.raise_notice(
                app_base::ui_locale::tr("calls.notice.merge_failed"),
                None,
                cx,
            );
        }
        cx.emit(AppEvent::Call);
        cx.notify();
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::time::Instant;

    use calling::{
        CallCommand, CallControl, CallState, CallUpdate, EndReason, HoldState, Replacement,
        call_channel,
    };
    use gpui_kit::{AppContext as _, Entity, TestAppContext};
    use store::Store;

    use super::MERGE_ANSWER_TIMEOUT;
    use crate::app_state::{AppState, Mode};
    use crate::call::{ActiveCall, CallKind, CallModel};

    const HELD_ID: u64 = 7;
    const ACTIVE_ID: u64 = 8;

    fn call(id: u64, name: &str, mri: &str) -> (ActiveCall, CallControl) {
        let (handle, control) = call_channel();
        let mut model = CallModel::people(name, &[(mri.into(), name.into())]);
        model.apply(CallUpdate::State(CallState::Connected {
            since: Instant::now(),
        }));
        (
            ActiveCall::new(id, model, handle.commands, None, handle.video),
            control,
        )
    }

    fn two_calls(cx: &mut TestAppContext) -> (Entity<AppState>, CallControl, CallControl) {
        cx.update(gpui_kit::init);
        let store = Arc::new(Store::open_in_memory().unwrap());
        let mode = Mode {
            demo: true,
            ..Mode::default()
        };
        let app = cx.update(|cx| cx.new(|_| AppState::new(store, mode)));
        let (mut held, held_control) = call(HELD_ID, "Chris", "8:orgid:chris");
        held.model.apply(CallUpdate::Hold(HoldState::Local));
        let (active, active_control) = call(ACTIVE_ID, "Ana", "8:orgid:ana");
        cx.update(|cx| {
            app.update(cx, |state, _| {
                state.held_call = Some(held);
                state.call = Some(active);
            })
        });
        (app, held_control, active_control)
    }

    fn leg() -> Replacement {
        Replacement {
            link: "https://cc/chris/replacement".into(),
            participant_id: Some("leg-chris".into()),
        }
    }

    fn update(app: &Entity<AppState>, cx: &mut TestAppContext, id: u64, update: CallUpdate) {
        cx.update(|cx| app.update(cx, |state, cx| state.apply_call_update(id, update, cx)));
    }

    fn start_merge(app: &Entity<AppState>, cx: &mut TestAppContext) {
        update(app, cx, HELD_ID, CallUpdate::ReplacementLink(leg()));
        cx.update(|cx| app.update(cx, |state, cx| state.merge_calls(cx)));
    }

    #[gpui_kit::test]
    fn merging_takes_the_held_person_over_and_then_ends_the_held_call(cx: &mut TestAppContext) {
        let (app, mut held, mut active) = two_calls(cx);
        assert!(!cx.update(|cx| app.read(cx).can_merge_calls()));
        start_merge(&app, cx);
        let Some(CallCommand::Merge {
            callee, replaces, ..
        }) = active.try_recv_command()
        else {
            panic!("a merge command");
        };
        assert_eq!(callee.mri, "8:orgid:chris");
        assert_eq!(replaces, leg());
        assert!(!cx.update(|cx| app.read(cx).can_merge_calls()));
        assert!(!cx.update(|cx| app.read(cx).can_resume_meeting(HELD_ID)));
        assert_eq!(held.try_recv_command(), None);
        update(
            &app,
            cx,
            ACTIVE_ID,
            CallUpdate::MergeResult { succeeded: true },
        );
        assert_eq!(held.try_recv_command(), Some(CallCommand::Hangup));
        update(
            &app,
            cx,
            HELD_ID,
            CallUpdate::State(CallState::Ended {
                reason: EndReason::LocalHangup,
            }),
        );
        cx.update(|cx| {
            let state = app.read(cx);
            assert!(state.held_call.is_none());
            assert_eq!(state.call.as_ref().unwrap().id, ACTIVE_ID);
            assert!(!state.merging_calls());
        });
        assert_eq!(active.try_recv_command(), None);
    }

    #[gpui_kit::test]
    fn a_refused_merge_keeps_both_calls(cx: &mut TestAppContext) {
        let (app, mut held, _active) = two_calls(cx);
        start_merge(&app, cx);
        update(
            &app,
            cx,
            ACTIVE_ID,
            CallUpdate::MergeResult { succeeded: false },
        );
        assert_eq!(held.try_recv_command(), None);
        assert!(cx.update(|cx| app.read(cx).can_merge_calls()));
    }

    #[gpui_kit::test]
    fn a_merge_without_an_answer_frees_the_calls_again(cx: &mut TestAppContext) {
        let (app, _held, _active) = two_calls(cx);
        start_merge(&app, cx);
        cx.executor().advance_clock(MERGE_ANSWER_TIMEOUT);
        cx.run_until_parked();
        assert!(cx.update(|cx| app.read(cx).can_merge_calls()));
    }

    #[gpui_kit::test]
    fn only_a_one_to_one_call_on_our_hold_merges(cx: &mut TestAppContext) {
        let (app, _held, _active) = two_calls(cx);
        update(&app, cx, HELD_ID, CallUpdate::ReplacementLink(leg()));
        let merges = |change: fn(&mut AppState)| {
            cx.update(|cx| {
                app.update(cx, |state, _| {
                    change(state);
                    state.can_merge_calls()
                })
            })
        };
        assert!(merges(|_| {}));
        assert!(merges(|state| {
            state.call.as_mut().unwrap().model.kind = CallKind::Group
        }));
        assert!(!merges(|state| {
            state.call.as_mut().unwrap().model.kind = CallKind::Meeting
        }));
        assert!(!merges(|state| {
            state.call.as_mut().unwrap().model.kind = CallKind::Direct;
            state.held_call.as_mut().unwrap().model.kind = CallKind::Group;
        }));
        assert!(!merges(|state| {
            let held = &mut state.held_call.as_mut().unwrap().model;
            held.kind = CallKind::Direct;
            held.hold = HoldState::Active;
        }));
    }
}
