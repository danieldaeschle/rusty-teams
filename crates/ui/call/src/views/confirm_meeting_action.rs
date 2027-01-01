use calling::MeetingRole;
use gpui_kit::component::WindowExt as _;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::dialog::DialogFooter;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::app_state::AppState;
use crate::i18n::tr;

/// What Teams asks about first, because it changes the meeting for everybody.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MeetingAction {
    Start,
    End,
    MuteAll,
    LowerHands,
    AdmitAll,
    Lock,
    Spotlight(String),
    TogetherForAll,
    Role(String, MeetingRole),
}

impl MeetingAction {
    fn keys(&self) -> (&'static str, Option<&'static str>, &'static str) {
        match self {
            Self::Start => (
                "calls.confirm.start_title",
                None,
                "calls.chrome.start_meeting",
            ),
            Self::End => (
                "calls.confirm.end_title",
                Some("calls.confirm.end_detail"),
                "calls.chrome.end_meeting_for_all",
            ),
            Self::MuteAll => (
                "calls.confirm.mute_title",
                Some("calls.confirm.mute_detail"),
                "calls.people.mute_all",
            ),
            Self::LowerHands => ("calls.confirm.lower_title", None, "calls.people.lower_all"),
            Self::AdmitAll => ("calls.confirm.admit_title", None, "calls.people.admit_all"),
            Self::Lock => (
                "calls.confirm.lock_title",
                Some("calls.confirm.lock_detail"),
                "calls.people.lock_meeting",
            ),
            Self::Spotlight(_) => (
                "calls.confirm.spotlight_title",
                Some("calls.confirm.spotlight_detail"),
                "calls.organizer.spotlight_all",
            ),
            Self::TogetherForAll => (
                "calls.together.confirm_title",
                Some("calls.together.confirm_detail"),
                "calls.together.turn_on",
            ),
            Self::Role(_, MeetingRole::Attendee) => (
                "calls.confirm.role_title",
                None,
                "calls.organizer.make_attendee",
            ),
            Self::Role(..) => (
                "calls.confirm.role_title",
                None,
                "calls.organizer.make_presenter",
            ),
        }
    }

    fn run(self, state: &mut AppState, cx: &mut Context<AppState>) {
        match self {
            Self::Start => state.start_meeting_for_all(),
            Self::End => state.end_meeting_for_all(cx),
            Self::MuteAll => state.mute_all_call(cx),
            Self::LowerHands => state.lower_all_call_hands(cx),
            Self::AdmitAll => state.admit_all_call_guests(cx),
            Self::Lock => state.set_call_lock(true, cx),
            Self::Spotlight(mri) => {
                let spotlighted =
                    (state.call.as_ref()).is_some_and(|call| call.model.is_spotlighted(&mri));
                if !spotlighted {
                    state.toggle_call_spotlight(mri, cx);
                }
            }
            Self::TogetherForAll => state.set_together_for_all(true),
            Self::Role(mri, role) => state.set_call_role(mri, role, cx),
        }
    }
}

pub fn confirm_meeting_action(
    app: &Entity<AppState>,
    action: MeetingAction,
    window: &mut Window,
    cx: &mut App,
) {
    let app = app.clone();
    let call_id = app.read(cx).call.as_ref().map(|call| call.id);
    window.open_alert_dialog(cx, move |alert, _, _| {
        let (title, detail, label) = action.keys();
        let (app, action) = (app.clone(), action.clone());
        let ends = action == MeetingAction::End;
        let cancel = Button::new("meeting-action-cancel")
            .label(tr("common.cancel"))
            .on_click(|_, window, cx| window.close_dialog(cx));
        let confirm = Button::new("meeting-action-confirm")
            .debug_selector(|| CONFIRM_TAG.into())
            .label(tr(label))
            .map(|button| match ends {
                true => button.danger(),
                false => button.primary(),
            })
            .on_click(move |_, window, cx| {
                app.update(cx, |state, cx| {
                    // Another call may have taken over while the question was open.
                    if state.call.as_ref().map(|call| call.id) == call_id {
                        action.clone().run(state, cx);
                    }
                });
                window.close_dialog(cx);
            });
        alert
            .title(tr(title))
            .when_some(detail, |alert, detail| alert.description(tr(detail)))
            .footer(DialogFooter::new().child(cancel).child(confirm))
            .on_ok(|_, _, _| false)
    });
}

const CONFIRM_TAG: &str = "meeting-action-confirm";

#[cfg(test)]
mod tests {
    use calling::MeetingRole;

    use super::MeetingAction;
    use crate::i18n::{locale_test_lock, tr};

    #[test]
    fn every_question_has_its_texts() {
        let _lock = locale_test_lock();
        let person = || "8:orgid:a".to_owned();
        for action in [
            MeetingAction::Start,
            MeetingAction::End,
            MeetingAction::MuteAll,
            MeetingAction::LowerHands,
            MeetingAction::AdmitAll,
            MeetingAction::Lock,
            MeetingAction::Spotlight(person()),
            MeetingAction::TogetherForAll,
            MeetingAction::Role(person(), MeetingRole::Attendee),
            MeetingAction::Role(person(), MeetingRole::Presenter),
        ] {
            let (title, detail, label) = action.keys();
            for key in [Some(title), detail, Some(label)].into_iter().flatten() {
                assert_ne!(tr(key), key, "{action:?}");
            }
        }
    }
}
