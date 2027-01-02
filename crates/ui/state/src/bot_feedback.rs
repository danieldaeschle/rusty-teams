//! The thumbs under the answer of a bot, and the form they open.
use app_base::ui_locale::{tr, tr_with};
use chatsvc::DialogLength;
use gpui_kit::Context;
use teams_core::{BotReaction, CardActionOutcome, FeedbackForm, TaskDialog, TaskDialogKind};

use crate::app_state::AppState;
use crate::card_actions::{CardAnswer, CardTask, DialogPurpose, cancelled, not_connected};
use crate::card_state::{ActionPhase, CardScope};

/// Teams leaves an empty text out.
pub(crate) const FEEDBACK_TEXT: &str = "feedbackText";
const FORM_WIDTH: u32 = 600;
const FORM_HEIGHT: u32 = 270;

pub(crate) fn feedback_arrived(answer: &CardAnswer) -> bool {
    !matches!(answer, Err(_) | Ok((CardActionOutcome::Failed(_), _)))
}

pub fn feedback_key(message_id: &str) -> String {
    format!("{message_id}-feedback")
}

/// The form of Teams, with its texts.
fn teams_form(reaction: BotReaction) -> String {
    let question = match reaction {
        BotReaction::Like => "message_row.feedback_liked",
        BotReaction::Dislike => "message_row.feedback_disliked",
    };
    serde_json::json!({
        "type": "AdaptiveCard",
        "version": "1.5",
        "body": [
            {
                "type": "Input.Text",
                "id": FEEDBACK_TEXT,
                "label": tr(question),
                "placeholder": tr("message_row.feedback_placeholder"),
                "isMultiline": true,
            },
            {
                "type": "TextBlock",
                "text": tr("message_row.feedback_shared"),
                "wrap": true,
                "size": "Small",
                "weight": "Bolder",
            },
        ],
        "actions": [
            {"type": "Action.Submit", "title": tr("message_row.feedback_submit"), "style": "positive"},
        ],
    })
    .to_string()
}

impl AppState {
    pub fn rate_bot_answer(
        &mut self,
        conversation_id: &str,
        message_id: &str,
        application_id: Option<&str>,
        author: &str,
        form: FeedbackForm,
        reaction: BotReaction,
        cx: &mut Context<Self>,
    ) {
        let scope = CardScope::message(conversation_id, message_id, 0);
        let bot = application_id.and_then(|id| self.bot_identity(conversation_id, id));
        let app = bot.map_or_else(|| author.to_owned(), |bot| bot.name);
        let dialog = |kind| TaskDialog {
            title: Some(tr_with("message_row.feedback_title", &[("app", &app)])),
            width: DialogLength::Pixels(FORM_WIDTH),
            height: DialogLength::Pixels(FORM_HEIGHT),
            kind,
        };
        if form == FeedbackForm::Teams {
            let dialog = dialog(TaskDialogKind::Card(teams_form(reaction)));
            self.open_task_dialog(&scope, dialog, None, DialogPurpose::Feedback(reaction), cx);
            return;
        }
        let key = feedback_key(message_id);
        if self.cards.is_busy(&key) {
            return;
        }
        let title = dialog(TaskDialogKind::Card(String::new())).title;
        self.cards.set_phase(&key, ActionPhase::Busy);
        self.announce_cards(&scope, cx);
        let answer = self.card_answer(&scope, CardTask::FeedbackForm(reaction), None);
        cx.spawn(async move |this, cx| {
            let answer = match answer {
                Some(receiver) => receiver.await.unwrap_or_else(|_| Err(cancelled())),
                None => Err(not_connected()),
            };
            this.update(cx, |state, cx| {
                state.cards.set_phase(&key, ActionPhase::Done);
                state.cards.clear_done(&key);
                state.announce_cards(&scope, cx);
                match answer {
                    Ok((CardActionOutcome::Dialog(mut form), app)) => {
                        form.title = form.title.or(title);
                        state.open_task_dialog(
                            &scope,
                            form,
                            app,
                            DialogPurpose::Feedback(reaction),
                            cx,
                        );
                    }
                    Ok((CardActionOutcome::Message(text), _)) => state.raise_notice(text, None, cx),
                    Ok((CardActionOutcome::Failed(reason), _)) | Err(reason) => {
                        state.raise_notice(reason, None, cx)
                    }
                    Ok(_) => state.raise_notice(tr("state.card.unreadable"), None, cx),
                }
            })
            .ok();
        })
        .detach();
    }

    /// `dialog` is the number of the dialog that sent it. One opened since stays open.
    pub(crate) fn finish_feedback(
        &mut self,
        scope: &CardScope,
        reaction: BotReaction,
        dialog: u64,
        cx: &mut Context<Self>,
    ) {
        self.cards.set_rating(scope, reaction);
        let shown = self.task_dialog.as_ref();
        let is_its_own = dialog == self.task_dialogs_opened;
        if is_its_own && shown.is_some_and(|shown| shown.scope.message_id == scope.message_id) {
            self.close_task_dialog(cx);
        }
        self.announce_cards(scope, cx);
        self.raise_notice(tr("message_row.feedback_sent"), None, cx);
    }

    /// A page is gone once it has sent its answer, so an error shows as a notice.
    pub(crate) fn finish_feedback_page(
        &mut self,
        scope: &CardScope,
        reaction: BotReaction,
        answer: CardAnswer,
        cx: &mut Context<Self>,
    ) {
        match answer {
            Ok((CardActionOutcome::Failed(reason), _)) | Err(reason) => {
                self.raise_notice(reason, None, cx)
            }
            Ok(_) => self.finish_feedback(scope, reaction, self.task_dialogs_opened, cx),
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use gpui_kit::{AppContext as _, Entity, TestAppContext};
    use store::Store;
    use teams_core::{BotReaction, CardActionOutcome, FeedbackForm};

    use crate::app_state::{AppState, Mode};
    use crate::card_actions::{CardTask, DialogPurpose};

    fn rated(cx: &mut TestAppContext) -> Entity<AppState> {
        let store = Arc::new(Store::open_in_memory().unwrap());
        let state = cx.update(|cx| cx.new(|_| AppState::new(store, Mode::default())));
        cx.update(|cx| {
            state.update(cx, |state, cx| {
                state.rate_bot_answer(
                    "chat",
                    "m1",
                    None,
                    "Helper",
                    FeedbackForm::Teams,
                    BotReaction::Like,
                    cx,
                )
            })
        });
        state
    }

    #[gpui_kit::test]
    fn the_form_opens_and_a_sent_one_marks_the_thumb(cx: &mut TestAppContext) {
        let state = rated(cx);
        cx.update(|cx| {
            state.update(cx, |state, cx| {
                let dialog = state.task_dialog.clone().unwrap();
                assert!(dialog.title.contains("Helper"));
                assert_eq!(dialog.purpose, DialogPurpose::Feedback(BotReaction::Like));
                assert_eq!(dialog.card.actions.len(), 1);
                assert_eq!(state.cards.rating("chat", "m1"), None);
                let asked = state.task_dialogs_opened;
                state.finish_feedback(&dialog.scope, BotReaction::Like, asked - 1, cx);
                assert!(state.task_dialog.is_some(), "the answer to an older form");
                state.finish_feedback(&dialog.scope, BotReaction::Like, asked, cx);
                assert!(state.task_dialog.is_none());
                assert_eq!(state.cards.rating("chat", "m1"), Some(BotReaction::Like));
            })
        });
    }

    #[gpui_kit::test]
    fn a_page_that_failed_does_not_mark_the_thumb(cx: &mut TestAppContext) {
        let state = rated(cx);
        cx.update(|cx| {
            state.update(cx, |state, cx| {
                let scope = state.task_dialog.clone().unwrap().scope;
                let answer = Ok((CardActionOutcome::Failed("No".into()), None));
                state.finish_feedback_page(&scope, BotReaction::Like, answer, cx);
                assert_eq!(state.cards.rating("chat", "m1"), None);
                assert!(state.notice.is_some());
            })
        });
    }

    #[test]
    fn an_empty_text_is_left_out_but_not_the_fields_of_a_bot() {
        let data = serde_json::json!({"feedbackText": "", "comment": ""});
        let task = CardTask::of_dialog(DialogPurpose::Feedback(BotReaction::Dislike), data);
        let CardTask::Feedback(BotReaction::Dislike, form) = task else {
            panic!("not feedback")
        };
        assert_eq!(form.to_string(), r#"{"comment":""}"#);
    }
}
