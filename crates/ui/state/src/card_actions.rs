use gpui_kit::*;
use serde_json::Value;
use teams_core::{
    AdaptiveCard, BotReaction, CardAction, CardActionOutcome, CardInput, ChatApp, CommandStep,
    TaskDialog, TaskDialogKind, adaptive_cards,
};
use tokio::sync::oneshot;

use crate::app_commands::{CommandRun, shown_theme};
use crate::app_state::{AppEvent, AppState};
use crate::bot_feedback::{FEEDBACK_TEXT, feedback_arrived};
use crate::card_state::{
    ActionPhase, BotIdentity, CardOverride, CardScope, DONE_HOLD, Surface, TaskDialogState,
    short_reason,
};
use crate::data::{is_one_on_one, others};
use crate::runtime;
use crate::task_dialog::{UrlDialog, UrlDialogNext};

pub(crate) fn not_connected() -> String {
    app_base::ui_locale::tr("state.card.not_connected")
}
fn read_only() -> String {
    app_base::ui_locale::tr("state.card.read_only")
}
pub(crate) fn cancelled() -> String {
    app_base::ui_locale::tr("state.card.cancelled")
}
const DIALOG_MESSAGE_HOLD: std::time::Duration = std::time::Duration::from_millis(2200);

pub enum CardTask {
    Action(CardAction),
    Submit(Value),
    FeedbackForm(BotReaction),
    Feedback(BotReaction, Value),
    Command(Box<CommandRun>, CommandStep),
}

/// What a dialog was opened for; its answer goes there.
#[derive(Debug, Clone, Default, PartialEq)]
pub enum DialogPurpose {
    #[default]
    Card,
    /// It rates the answer of a bot.
    Feedback(BotReaction),
    Command(Box<CommandRun>),
}

impl CardTask {
    /// What a dialog sends that was filled in.
    pub fn of_dialog(purpose: DialogPurpose, mut data: Value) -> CardTask {
        if matches!(purpose, DialogPurpose::Feedback(_))
            && let Some(form) = data.as_object_mut()
        {
            form.retain(|id, value| id != FEEDBACK_TEXT || value.as_str() != Some(""));
        }
        match purpose {
            DialogPurpose::Feedback(reaction) => CardTask::Feedback(reaction, data),
            DialogPurpose::Command(run) => {
                let theme = shown_theme();
                CardTask::Command(run, CommandStep::Submit { theme, data })
            }
            DialogPurpose::Card => CardTask::Submit(data),
        }
    }
}

impl CardTask {
    /// The purpose of a dialog that answers this task with another one.
    fn purpose(&self) -> DialogPurpose {
        match self {
            CardTask::Command(run, _) => DialogPurpose::Command(run.clone()),
            _ => DialogPurpose::Card,
        }
    }
}

pub type CardAnswer = Result<(CardActionOutcome, Option<(ChatApp, String)>), String>;

impl AppState {
    pub fn card_source_name(&self, conversation_id: &str, card: &AdaptiveCard) -> Option<String> {
        let apps = self.bot_apps.get(conversation_id)?;
        let id = card.teams_app_id.as_deref()?;
        Some(
            apps.iter()
                .find(|app| app.app_id.eq_ignore_ascii_case(id))
                .map(|app| app.name.clone())
                .unwrap_or_else(|| app_base::ui_locale::tr("card.unknown_app")),
        )
    }

    pub fn run_card_action(
        &mut self,
        scope: CardScope,
        action_key: String,
        action: CardAction,
        inputs: Vec<CardInput>,
        cx: &mut Context<Self>,
    ) {
        if self.cards.is_busy(&action_key) {
            return;
        }
        let Some(task) = self.card_task(&scope, action, &inputs, cx) else {
            return;
        };
        self.cards.set_phase(&action_key, ActionPhase::Busy);
        self.cards.clear_note(&scope.card_key());
        self.announce_cards(&scope, cx);
        // An action in a card dialog goes to the app that opened the dialog.
        let (recipient, purpose) = match (&scope.surface, &self.task_dialog) {
            (Surface::Dialog, Some(dialog)) => (dialog.recipient.clone(), dialog.purpose.clone()),
            _ => (None, DialogPurpose::Card),
        };
        let task = match task {
            CardTask::Submit(data) => CardTask::of_dialog(purpose, data),
            task => task,
        };
        let rating = match &task {
            CardTask::Feedback(reaction, _) => Some(*reaction),
            _ => None,
        };
        let purpose = task.purpose();
        let dialog = self.task_dialogs_opened;
        let answer = self.card_answer(&scope, task, recipient);
        cx.spawn(async move |this, cx| {
            let answer = match answer {
                Some(receiver) => receiver.await.unwrap_or_else(|_| Err(cancelled())),
                None => Err(not_connected()),
            };
            this.update(cx, |state, cx| match rating {
                Some(reaction) if feedback_arrived(&answer) => {
                    state.finish_feedback(&scope, reaction, dialog, cx)
                }
                _ => state.finish_card_task(scope, action_key, purpose, dialog, answer, cx),
            })
            .ok();
        })
        .detach();
    }

    /// Without a `recipient` the card's app is read once, and the same app gets the request
    /// and decides which urls its answer may open.
    pub(crate) fn card_answer(
        &self,
        scope: &CardScope,
        task: CardTask,
        recipient: Option<(ChatApp, String)>,
    ) -> Option<oneshot::Receiver<CardAnswer>> {
        if self.mode.demo {
            return Some(runtime::spawn(crate::demo::card_answer(task)));
        }
        if self.mode.read_only {
            return Some(runtime::spawn(async { Err(read_only()) }));
        }
        let engine = self.engine.clone()?;
        let (conversation_id, message_id) =
            (scope.conversation_id.clone(), scope.message_id.clone());
        let card_index = scope.card_index;
        Some(runtime::spawn(async move {
            let recipient = match recipient {
                Some(recipient) => recipient,
                None => engine
                    .card_app(&conversation_id, &message_id, card_index)
                    .await
                    .map_err(|error| short_reason(&error.to_string()))?,
            };
            let outcome = match task {
                CardTask::Action(action) => {
                    engine
                        .card_action_to(&recipient, &conversation_id, &message_id, &action)
                        .await
                }
                CardTask::Submit(data) => {
                    engine
                        .task_submit_to(&recipient, &conversation_id, &message_id, data)
                        .await
                }
                CardTask::FeedbackForm(reaction) => {
                    engine
                        .feedback_form(&recipient, &conversation_id, &message_id, reaction)
                        .await
                }
                CardTask::Command(run, step) => engine
                    .run_command(&run.app, &run.command, &run.origin, step)
                    .await
                    .map(CardActionOutcome::from),
                CardTask::Feedback(reaction, form) => {
                    engine
                        .submit_feedback(&recipient, &conversation_id, &message_id, reaction, &form)
                        .await
                }
            }
            .map_err(|error| short_reason(&error.to_string()))?;
            Ok((outcome, Some(recipient)))
        }))
    }

    fn finish_card_task(
        &mut self,
        scope: CardScope,
        action_key: String,
        purpose: DialogPurpose,
        dialog: u64,
        answer: CardAnswer,
        cx: &mut Context<Self>,
    ) {
        let in_dialog = scope.surface == Surface::Dialog;
        // All dialogs share their keys, so a late answer would change the one opened since.
        if in_dialog && dialog != self.task_dialogs_opened {
            match (answer, purpose) {
                (Ok((CardActionOutcome::Composed(card), _)), DialogPurpose::Command(run)) => {
                    self.compose_app_card(&run, &card, cx)
                }
                (Ok((CardActionOutcome::SignIn(url), _)), _) => {
                    app_base::open_link::open_url(cx, &url)
                }
                (
                    Ok((CardActionOutcome::Message(text) | CardActionOutcome::Failed(text), _)),
                    _,
                )
                | (Err(text), _) => self.raise_notice(text, None, cx),
                _ => {}
            }
            return;
        }
        let (outcome, app) = match answer {
            Ok(answer) => answer,
            Err(reason) => {
                self.fail_card_action(&scope, &action_key, reason, cx);
                return;
            }
        };
        match outcome {
            CardActionOutcome::Sent => {
                self.mark_done(&scope, &action_key, cx);
                if in_dialog {
                    self.close_task_dialog(cx);
                }
            }
            CardActionOutcome::Composed(card) => {
                self.mark_done(&scope, &action_key, cx);
                if let DialogPurpose::Command(run) = &purpose {
                    self.close_task_dialog(cx);
                    self.compose_app_card(run, &card, cx);
                }
            }
            CardActionOutcome::SignIn(url) => {
                self.mark_done(&scope, &action_key, cx);
                app_base::open_link::open_url(cx, &url);
            }
            CardActionOutcome::ReplaceCard(json) => {
                if self.replace_card(&scope, &json, cx) {
                    self.mark_done(&scope, &action_key, cx);
                } else {
                    self.fail_card_action(
                        &scope,
                        &action_key,
                        app_base::ui_locale::tr("state.card.unreadable"),
                        cx,
                    );
                }
            }
            CardActionOutcome::Message(text) => {
                self.mark_done(&scope, &action_key, cx);
                self.note_card(&scope, text, cx);
                if in_dialog {
                    self.close_task_dialog_later(cx);
                }
            }
            CardActionOutcome::Dialog(dialog) => {
                self.mark_done(&scope, &action_key, cx);
                self.open_task_dialog(&scope, dialog, app, purpose, cx);
            }
            CardActionOutcome::Failed(reason) => {
                self.fail_card_action(&scope, &action_key, reason, cx)
            }
        }
    }

    #[cfg_attr(not(windows), allow(dead_code))]
    pub fn submit_url_dialog(
        &mut self,
        scope: CardScope,
        recipient: Option<(ChatApp, String)>,
        task: CardTask,
        cx: &mut Context<Self>,
    ) -> Task<UrlDialogNext> {
        // A page opened from a menu has no card and no bot that waits for its answer.
        if scope.message_id.is_empty() && !matches!(task, CardTask::Command(..)) {
            return Task::ready(UrlDialogNext::Close);
        }
        let rating = match &task {
            CardTask::Feedback(reaction, _) => Some(*reaction),
            _ => None,
        };
        let purpose = task.purpose();
        let answer = self.card_answer(&scope, task, recipient);
        cx.spawn(async move |this, cx| {
            let answer = match answer {
                Some(receiver) => receiver.await.unwrap_or_else(|_| Err(cancelled())),
                None => Err(not_connected()),
            };
            this.update(cx, |state, cx| match rating {
                Some(reaction) => {
                    state.finish_feedback_page(&scope, reaction, answer, cx);
                    UrlDialogNext::Close
                }
                None => state.finish_url_dialog_submit(&scope, purpose, answer, cx),
            })
            .unwrap_or(UrlDialogNext::Close)
        })
    }

    #[cfg_attr(not(windows), allow(dead_code))]
    fn finish_url_dialog_submit(
        &mut self,
        scope: &CardScope,
        purpose: DialogPurpose,
        answer: CardAnswer,
        cx: &mut Context<Self>,
    ) -> UrlDialogNext {
        let (outcome, app) = match answer {
            Ok(answer) => answer,
            Err(reason) => (CardActionOutcome::Failed(reason), None),
        };
        match outcome {
            CardActionOutcome::Sent => {}
            CardActionOutcome::Composed(card) => {
                if let DialogPurpose::Command(run) = &purpose {
                    self.compose_app_card(run, &card, cx);
                }
            }
            CardActionOutcome::SignIn(url) => app_base::open_link::open_url(cx, &url),
            CardActionOutcome::ReplaceCard(json) => {
                self.replace_card(scope, &json, cx);
            }
            CardActionOutcome::Message(text) => self.tell_page_answer(scope, &purpose, text, cx),
            CardActionOutcome::Failed(reason) => {
                self.tell_page_answer(scope, &purpose, short_reason(&reason), cx)
            }
            CardActionOutcome::Dialog(dialog) => {
                if let TaskDialogKind::Url { url, .. } = &dialog.kind {
                    if !app
                        .as_ref()
                        .is_some_and(|(app, _)| app.allows_task_url(url))
                    {
                        self.diagnostics.record(
                            "task dialog: refused an unknown app or URL outside its domains",
                        );
                        return UrlDialogNext::Close;
                    }
                    return UrlDialogNext::Navigate {
                        url: url.clone(),
                        width: dialog.width,
                        height: dialog.height,
                    };
                }
                self.open_task_dialog(scope, dialog, app, purpose, cx);
            }
        }
        UrlDialogNext::Close
    }

    /// A command has no card that a note could stand on.
    fn tell_page_answer(
        &mut self,
        scope: &CardScope,
        purpose: &DialogPurpose,
        text: String,
        cx: &mut Context<Self>,
    ) {
        match purpose {
            DialogPurpose::Command(_) => self.raise_notice(text, None, cx),
            _ => self.note_card(scope, text, cx),
        }
    }

    fn note_card(&mut self, scope: &CardScope, text: String, cx: &mut Context<Self>) {
        self.cards.set_note(&scope.card_key(), text);
        self.announce_cards(scope, cx);
    }

    fn fail_card_action(
        &mut self,
        scope: &CardScope,
        action_key: &str,
        reason: String,
        cx: &mut Context<Self>,
    ) {
        self.cards
            .set_phase(action_key, ActionPhase::Failed(short_reason(&reason)));
        self.announce_cards(scope, cx);
    }

    fn mark_done(&mut self, scope: &CardScope, action_key: &str, cx: &mut Context<Self>) {
        self.cards.set_phase(action_key, ActionPhase::Done);
        self.announce_cards(scope, cx);
        let (scope, action_key) = (scope.clone(), action_key.to_owned());
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(DONE_HOLD).await;
            this.update(cx, |state, cx| {
                state.cards.clear_done(&action_key);
                state.announce_cards(&scope, cx);
            })
            .ok();
        })
        .detach();
    }

    pub fn announce_cards(&mut self, scope: &CardScope, cx: &mut Context<Self>) {
        cx.emit(AppEvent::Cards(scope.conversation_id.clone()));
        cx.notify();
    }

    pub fn replace_card(&mut self, scope: &CardScope, json: &str, cx: &mut Context<Self>) -> bool {
        let Some(mut card) = AdaptiveCard::parse(json) else {
            return false;
        };
        self.cards.clear_card(&scope.card_key());
        if scope.surface == Surface::Dialog {
            if self.task_dialog.is_some() {
                self.request_card_images(std::slice::from_ref(&card), cx);
            }
            if let Some(dialog) = self.task_dialog.as_mut() {
                card.teams_app_id = dialog.card.teams_app_id.clone();
                dialog.card = card;
            }
            self.announce_cards(scope, cx);
            return true;
        }
        let Some(record) = self
            .store
            .messages_by_id(
                &scope.conversation_id,
                std::slice::from_ref(&scope.message_id),
            )
            .ok()
            .and_then(|mut records| records.remove(&scope.message_id))
        else {
            return false;
        };
        let mut cards = adaptive_cards(&record);
        match cards.get_mut(scope.card_index) {
            Some(slot) => {
                card.teams_app_id = slot.teams_app_id.clone();
                *slot = card;
            }
            None => cards.push(card),
        }
        self.cards.set_override(
            &scope.conversation_id,
            &scope.message_id,
            CardOverride {
                basis: record.attachments_json,
                cards,
            },
        );
        self.announce_cards(scope, cx);
        true
    }

    pub(crate) fn open_task_dialog(
        &mut self,
        scope: &CardScope,
        dialog: TaskDialog,
        app: Option<(ChatApp, String)>,
        purpose: DialogPurpose,
        cx: &mut Context<Self>,
    ) {
        let app_name = app.as_ref().map(|(app, _)| app.name.clone());
        let app_icon = app.as_ref().and_then(|(app, _)| app.icon_url.clone());
        let title = dialog
            .title
            .clone()
            .or(app_name.clone())
            .unwrap_or_default();
        let in_dialog = scope.surface == Surface::Dialog;
        match dialog.kind {
            TaskDialogKind::Card(json) => {
                let Some(mut card) = AdaptiveCard::parse(&json) else {
                    return;
                };
                card.teams_app_id = app.as_ref().map(|(app, _)| app.app_id.clone());
                self.cards.clear_card(&CardScope::dialog_key());
                self.request_card_images(std::slice::from_ref(&card), cx);
                self.task_dialogs_opened += 1;
                self.task_dialog = Some(TaskDialogState {
                    title,
                    card,
                    scope: CardScope {
                        surface: Surface::Dialog,
                        ..scope.clone()
                    },
                    width: dialog.width,
                    height: dialog.height,
                    recipient: app,
                    purpose,
                });
                cx.emit(AppEvent::TaskDialog);
                cx.notify();
            }
            TaskDialogKind::Url { url, fallback_url } => {
                let Some((app, bot_id)) = app else {
                    self.diagnostics
                        .record("task dialog: refused an unknown app");
                    return;
                };
                if !app.allows_task_url(&url) {
                    self.diagnostics
                        .record("task dialog: refused a url outside the app's domains");
                    return;
                }
                let fallback_url = allowed_fallback(&url, fallback_url, |candidate| {
                    app.allows_task_url(candidate)
                });
                let web_application_resource = app.own_sso_resource(&url);
                let recipient = Some((app.clone(), bot_id.clone()));
                let url_dialog = UrlDialog {
                    title,
                    url,
                    fallback_url,
                    width: dialog.width,
                    height: dialog.height,
                    app_id: app.app_id,
                    bot_id,
                    scope: scope.clone(),
                    web_application_resource,
                    valid_domains: app.valid_domains,
                    recipient,
                    app_name,
                    app_icon,
                    purpose,
                };
                self.show_url_dialog(url_dialog, cx);
                if in_dialog {
                    self.close_task_dialog(cx);
                }
            }
        }
    }

    pub fn close_task_dialog(&mut self, cx: &mut Context<Self>) {
        if self.task_dialog.take().is_some() {
            self.cards.clear_card(&CardScope::dialog_key());
            cx.emit(AppEvent::TaskDialog);
            cx.notify();
        }
    }

    /// Closes the URL dialog drawn in the main window, with its page.
    pub fn close_url_dialog(&mut self, cx: &mut Context<Self>) {
        let Some(frame) = self.url_dialog.take() else {
            return;
        };
        #[cfg(windows)]
        crate::task_dialog::hosted::close_embed(frame.id, cx);
        #[cfg(not(windows))]
        let _ = frame;
        cx.emit(AppEvent::TaskDialog);
        cx.notify();
    }

    fn close_task_dialog_later(&mut self, cx: &mut Context<Self>) {
        let dialog = self.task_dialogs_opened;
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(DIALOG_MESSAGE_HOLD).await;
            this.update(cx, |state, cx| {
                if dialog == state.task_dialogs_opened {
                    state.close_task_dialog(cx);
                }
            })
            .ok();
        })
        .detach();
    }

    pub fn toggle_card_elements(
        &mut self,
        scope: &CardScope,
        root_key: &str,
        elements: Vec<(String, bool, Option<bool>)>,
        cx: &mut Context<Self>,
    ) {
        for (element_id, initial, forced) in elements {
            self.cards
                .toggle_visibility(&format!("{root_key}/{element_id}"), initial, forced);
        }
        self.announce_cards(scope, cx);
    }

    pub fn toggle_show_card(
        &mut self,
        scope: &CardScope,
        actions_key: &str,
        index: usize,
        cx: &mut Context<Self>,
    ) {
        self.cards.toggle_open_card(actions_key, index);
        self.announce_cards(scope, cx);
    }

    pub fn set_card_slot(
        &mut self,
        scope: &CardScope,
        slot_key: &str,
        value: usize,
        cx: &mut Context<Self>,
    ) {
        self.cards.set_slot(slot_key, value);
        self.announce_cards(scope, cx);
    }

    pub fn run_card_commands(
        &mut self,
        scope: &CardScope,
        action: &teams_core::RunCommandsAction,
        cx: &mut Context<Self>,
    ) {
        let dialog_card;
        let stored_cards;
        let card = if scope.surface == Surface::Dialog {
            let Some(dialog) = self.task_dialog.as_ref() else {
                return;
            };
            dialog_card = dialog.card.clone();
            &dialog_card
        } else {
            let Some(record) = self
                .store
                .messages_by_id(
                    &scope.conversation_id,
                    std::slice::from_ref(&scope.message_id),
                )
                .ok()
                .and_then(|mut records| records.remove(&scope.message_id))
            else {
                return;
            };
            stored_cards = self
                .cards
                .card_override(&scope.conversation_id, &scope.message_id)
                .filter(|over| over.basis == record.attachments_json)
                .map(|over| over.cards.clone())
                .unwrap_or_else(|| adaptive_cards(&record));
            let Some(slot) = stored_cards.get(scope.card_index) else {
                return;
            };
            slot
        };

        let mut inputs = serde_json::Map::new();
        for input in card.all_inputs() {
            let value = self.cards.input_text(&scope.input_key(&input.id), cx);
            inputs.insert(input.id, serde_json::Value::String(value));
        }
        let context_type = if self.is_channel(&scope.conversation_id) {
            "channel"
        } else {
            "chat"
        };
        let cmd_ctx = teams_core::CommandContext {
            inputs: serde_json::Value::Object(inputs),
            root: serde_json::json!({
                "contextId": scope.conversation_id,
                "contextType": context_type,
                "appId": card.teams_app_id.as_deref().unwrap_or(""),
            }),
        };

        let changes = card.run_commands(action, &cmd_ctx);
        self.cards.change_card(&scope.card_key(), card, changes);
        self.announce_cards(scope, cx);
    }

    pub fn bot_identity(&self, conversation_id: &str, application_id: &str) -> Option<BotIdentity> {
        let sender = |app: &&ChatApp| app.has_bot(application_id) || app.app_id == application_id;
        let app = self
            .bot_apps
            .get(conversation_id)?
            .iter()
            .find(sender)
            .or_else(|| self.user_apps.iter().flatten().find(sender))?;
        Some(BotIdentity {
            name: app.name.clone(),
            // An AMS icon needs the account; without one the stored bot avatar, fetched with it, shows.
            icon_url: app
                .icon_url
                .clone()
                .filter(|url| !chatsvc::is_ams_object_url(url)),
        })
    }

    /// A call for a chat whose apps are in means the bot is not among them.
    pub fn request_chat_apps(&mut self, conversation_id: &str, cx: &mut Context<Self>) {
        if self.bot_apps.contains_key(conversation_id) {
            self.request_user_apps(cx);
            return;
        }
        if self.bot_apps_pending.contains(conversation_id) {
            return;
        }
        let Some(engine) = self.engine.clone() else {
            return;
        };
        self.bot_apps_pending.insert(conversation_id.to_owned());
        let conversation_id = conversation_id.to_owned();
        let receiver = {
            let conversation_id = conversation_id.clone();
            runtime::spawn(async move { engine.chat_apps(&conversation_id).await })
        };
        cx.spawn(async move |this, cx| {
            let apps = receiver.await.ok().and_then(Result::ok).unwrap_or_default();
            this.update(cx, |state, cx| {
                state.bot_apps_pending.remove(&conversation_id);
                state.bot_apps.insert(conversation_id, apps);
                state.apply_bot_titles();
                cx.emit(AppEvent::Sidebar);
                cx.emit(AppEvent::Directory);
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    fn request_user_apps(&mut self, cx: &mut Context<Self>) {
        if self.user_apps.is_some() {
            return;
        }
        let Some(engine) = self.engine.clone() else {
            return;
        };
        self.user_apps = Some(Vec::new());
        let receiver = runtime::spawn(async move { engine.user_apps().await.map(<[_]>::to_vec) });
        cx.spawn(async move |this, cx| {
            let apps = receiver.await.ok().and_then(Result::ok).unwrap_or_default();
            this.update(cx, |state, cx| {
                state.user_apps = Some(apps);
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    pub fn apply_bot_titles(&mut self) {
        let me = self.directory.me.clone();
        for chat in self.sidebar.chats.iter_mut() {
            let Some(apps) = self.bot_apps.get(&chat.id) else {
                continue;
            };
            if !is_one_on_one(chat) || !others(chat, me.as_ref()).is_empty() {
                continue;
            }
            let mut with_bots = apps.iter().filter(|app| !app.bot_ids.is_empty());
            if let (Some(app), None) = (with_bots.next(), with_bots.next()) {
                chat.title = app.name.clone();
            }
        }
    }
}

/// The fallback is what opens outside a web view, so it meets the same domains as the url.
fn allowed_fallback(url: &str, fallback_url: String, allowed: impl Fn(&str) -> bool) -> String {
    if allowed(&fallback_url) {
        fallback_url
    } else {
        url.to_owned()
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use gpui_kit::{AppContext as _, Entity, TestAppContext};
    use store::Store;
    use teams_core::{AdaptiveCard, CardActionOutcome, Span, TaskDialog, TaskDialogKind};

    use super::{CardAnswer, DialogPurpose, allowed_fallback};
    use crate::app_state::{AppState, Mode};
    use crate::card_state::{ActionChanges, CardScope};
    use crate::task_dialog::UrlDialogNext;

    fn app(id: &str, name: &str, bot_ids: &[&str]) -> teams_core::ChatApp {
        teams_core::ChatApp {
            app_id: id.into(),
            name: name.into(),
            short_description: None,
            bot_ids: bot_ids.iter().map(|bot| (*bot).into()).collect(),
            icon_url: None,
            accent_color: None,
            web_application_resource: None,
            valid_domains: Vec::new(),
            tabs: Vec::new(),
            commands: Vec::new(),
        }
    }

    #[gpui_kit::test]
    fn a_bot_missing_from_the_chat_apps_takes_its_name_from_the_user_apps(cx: &mut TestAppContext) {
        let store = Arc::new(Store::open_in_memory().unwrap());
        let app_state = cx.update(|cx| cx.new(|_| AppState::new(store, Mode::default())));
        let chat = "19:me_bot@unq.gbl.spaces";
        let cdn = "https://res.cdn.office.net/teamsappdata/polls.png";
        let ams = "https://eu-api.asyncgw.teams.microsoft.com/v1/objects/0-x/views/imgpsh_fullsize";
        let (before, notices, polls) = cx.update(|cx| {
            app_state.update(cx, |state, _| {
                let mut polls = app("app-polls", "Polls", &["bot-polls"]);
                polls.icon_url = Some(cdn.into());
                state.bot_apps.insert(chat.into(), vec![polls]);
                let before = state.bot_identity(chat, "28:bot-notices");
                let mut notices = app("app-notices", "Notices", &["bot-notices"]);
                notices.icon_url = Some(ams.into());
                state.user_apps = Some(vec![app("app-other", "Other", &["bot-polls"]), notices]);
                (
                    before,
                    state.bot_identity(chat, "28:bot-notices").unwrap(),
                    state.bot_identity(chat, "28:bot-polls").unwrap(),
                )
            })
        });
        assert!(before.is_none());
        assert_eq!(notices.name, "Notices");
        assert_eq!(notices.icon_url, None);
        assert_eq!(polls.name, "Polls");
        assert_eq!(polls.icon_url.as_deref(), Some(cdn));
    }

    /// Opening a URL dialog happens while the app state is being updated: nothing on that path
    /// may read the state again. It uses the org that opened it, not the shown org's global
    /// handle, which is left unset here. Without WebView2 the page opens in the browser.
    #[gpui_kit::test]
    fn a_url_dialog_opens_from_inside_a_state_update(cx: &mut TestAppContext) {
        let store = Arc::new(Store::open_in_memory().unwrap());
        let state = cx.update(|cx| cx.new(|_| AppState::new(store, Mode::default())));
        let scope = CardScope::message("19:chat@thread.v2", "m1", 0);
        let mut bot = app("app-page", "Pages", &["bot-page"]);
        bot.valid_domains = vec!["bot.example".into()];
        let page = "https://bot.example/page";
        cx.update(|cx| {
            state.update(cx, |state, cx| {
                let CardActionOutcome::Dialog(dialog) = dialog(TaskDialogKind::Url {
                    url: page.into(),
                    fallback_url: page.into(),
                }) else {
                    unreachable!()
                };
                state.open_task_dialog(
                    &scope,
                    dialog,
                    Some((bot, "28:bot-page".into())),
                    DialogPurpose::Card,
                    cx,
                );
            })
        });
        cx.run_until_parked();
        assert_eq!(cx.opened_url().as_deref(), Some(page));
        assert!(cx.update(|cx| state.read(cx).url_dialog.is_none()));
    }

    fn finish(cx: &mut TestAppContext, answer: CardAnswer) -> (UrlDialogNext, Option<String>) {
        let store = Arc::new(Store::open_in_memory().unwrap());
        let app = cx.update(|cx| cx.new(|_| AppState::new(store, Mode::default())));
        let scope = CardScope::message("19:chat@thread.v2", "m1", 0);
        cx.update(|cx| {
            app.update(cx, |state, cx| {
                let next = state.finish_url_dialog_submit(&scope, DialogPurpose::Card, answer, cx);
                (next, state.cards.note(&scope.card_key()).map(str::to_owned))
            })
        })
    }

    #[gpui_kit::test]
    fn the_answer_to_a_page_of_a_command_is_shown(cx: &mut TestAppContext) {
        let store = Arc::new(Store::open_in_memory().unwrap());
        let app = cx.update(|cx| cx.new(|_| AppState::new(store, Mode::default())));
        let tasks = crate::demo_apps::apps().remove(0);
        let run = crate::app_commands::CommandRun {
            command: tasks.commands[0].clone(),
            app: tasks,
            origin: teams_core::CommandOrigin {
                conversation_id: "19:chat@thread.v2".into(),
                message_id: None,
            },
            composer: app.entity_id(),
            thread_root: None,
        };
        let scope = CardScope::message("19:chat@thread.v2", "", 0);
        cx.update(|cx| {
            app.update(cx, |state, cx| {
                let purpose = DialogPurpose::Command(Box::new(run));
                state.finish_url_dialog_submit(&scope, purpose, Err("No access".into()), cx);
                let notice = state.notice.as_ref().expect("a notice");
                assert!(notice.text.contains("No access"));
                assert!(state.cards.note(&scope.card_key()).is_none());
            })
        });
    }

    fn dialog(kind: TaskDialogKind) -> CardActionOutcome {
        CardActionOutcome::Dialog(TaskDialog {
            title: None,
            width: chatsvc::DialogLength::Pixels(640),
            height: chatsvc::DialogLength::Pixels(300),
            kind,
        })
    }

    #[test]
    fn card_sources_use_row_metadata_and_wait_for_the_apps_to_load() {
        let mut state = AppState::new(Arc::new(Store::open_in_memory().unwrap()), Mode::default());
        let mut card =
            teams_core::AdaptiveCard::parse(r#"{"body":[{"type":"TextBlock","text":"Card"}]}"#)
                .unwrap();
        card.teams_app_id = Some("APP-WIKI".to_owned());
        assert_eq!(state.card_source_name("chat", &card), None);
        state.bot_apps.insert(
            "chat".to_owned(),
            vec![chatsvc::ChatApp {
                app_id: "app-wiki".into(),
                name: "Wiki".into(),
                bot_ids: vec!["bot".into()],
                icon_url: None,
                short_description: None,
                accent_color: None,
                web_application_resource: None,
                valid_domains: Vec::new(),
                tabs: Vec::new(),
                commands: Vec::new(),
            }],
        );
        assert_eq!(
            state.card_source_name("chat", &card).as_deref(),
            Some("Wiki")
        );
        card.teams_app_id = None;
        assert_eq!(state.card_source_name("chat", &card), None);
    }

    #[gpui_kit::test]
    fn a_sent_submit_closes_the_url_dialog(cx: &mut TestAppContext) {
        let (next, note) = finish(cx, Ok((CardActionOutcome::Sent, None)));
        assert_eq!(next, UrlDialogNext::Close);
        assert_eq!(note, None);
    }

    #[gpui_kit::test]
    fn a_message_answer_is_shown_on_the_card_and_closes_the_dialog(cx: &mut TestAppContext) {
        let (next, note) = finish(cx, Ok((CardActionOutcome::Message("Saved".into()), None)));
        assert_eq!(next, UrlDialogNext::Close);
        assert_eq!(note.as_deref(), Some("Saved"));
    }

    #[gpui_kit::test]
    fn a_failed_submit_is_shown_on_the_card(cx: &mut TestAppContext) {
        let (next, note) = finish(cx, Err("Not connected".into()));
        assert_eq!(next, UrlDialogNext::Close);
        assert_eq!(note.as_deref(), Some("Not connected"));
    }

    const TYPED: &str = "task-dialog/room";

    /// An open dialog that waits for an answer, and which one it is.
    fn asked_dialog(cx: &mut TestAppContext) -> (Entity<AppState>, CardScope, u64) {
        let store = Arc::new(Store::open_in_memory().unwrap());
        let app = cx.update(|cx| cx.new(|_| AppState::new(store, Mode::default())));
        let first = open_card(cx, &app);
        let asked = app.read_with(cx, |state, _| state.task_dialogs_opened);
        (app, first, asked)
    }

    fn open_card(cx: &mut TestAppContext, app: &Entity<AppState>) -> CardScope {
        let CardActionOutcome::Dialog(dialog) = dialog(TaskDialogKind::Card(ROOM_CARD.into()))
        else {
            unreachable!()
        };
        app.update(cx, |state, cx| {
            let scope = CardScope::message("19:chat@thread.v2", "m1", 0);
            state.close_task_dialog(cx);
            state.open_task_dialog(&scope, dialog, None, DialogPurpose::Card, cx);
            state.cards.set_input_value(TYPED, "Typed".into());
            state.task_dialog.clone().unwrap().scope
        })
    }

    const ROOM_CARD: &str =
        r#"{"type":"AdaptiveCard","body":[{"type":"TextBlock","text":"Room"}]}"#;
    const OTHER_CARD: &str =
        r#"{"type":"AdaptiveCard","body":[{"type":"TextBlock","text":"Other"}]}"#;

    fn answer_dialog(
        cx: &mut TestAppContext,
        app: &Entity<AppState>,
        (scope, asked): (&CardScope, u64),
        answer: CardAnswer,
    ) {
        app.update(cx, |state, cx| {
            let (scope, key) = (scope.clone(), "task-dialog/send".to_owned());
            state.finish_card_task(scope, key, DialogPurpose::Card, asked, answer, cx)
        });
    }

    #[gpui_kit::test]
    fn a_late_answer_leaves_a_newer_dialog_alone(cx: &mut TestAppContext) {
        type Answer = fn() -> CardAnswer;
        let answers: [(&str, Answer); 5] = [
            ("sent", || Ok((CardActionOutcome::Sent, None))),
            ("replaced", || {
                Ok((CardActionOutcome::ReplaceCard(OTHER_CARD.into()), None))
            }),
            ("next", || {
                Ok((dialog(TaskDialogKind::Card(OTHER_CARD.into())), None))
            }),
            ("message", || {
                Ok((CardActionOutcome::Message("Saved".into()), None))
            }),
            ("failed", || Err("No access".into())),
        ];
        let mut changed = Vec::new();
        for (name, answer) in answers {
            let (app, scope, asked) = asked_dialog(cx);
            open_card(cx, &app);
            let before = app.read_with(cx, |state, _| state.task_dialog.clone());
            answer_dialog(cx, &app, (&scope, asked), answer());
            cx.executor().advance_clock(super::DIALOG_MESSAGE_HOLD * 2);
            cx.run_until_parked();
            app.read_with(cx, |state, _| {
                let untouched = state.task_dialog == before
                    && state.cards.input_value(TYPED) == "Typed"
                    && state.cards.note("task-dialog").is_none()
                    && state.cards.phase("task-dialog/send").is_none();
                if !untouched {
                    changed.push(name);
                }
            });
        }
        assert!(changed.is_empty(), "changed by: {changed:?}");
    }

    #[gpui_kit::test]
    fn a_message_closes_only_the_dialog_it_was_shown_in(cx: &mut TestAppContext) {
        for reopen in [false, true] {
            let (app, scope, asked) = asked_dialog(cx);
            let message = Ok((CardActionOutcome::Message("Saved".into()), None));
            answer_dialog(cx, &app, (&scope, asked), message);
            if reopen {
                open_card(cx, &app);
            }
            cx.executor().advance_clock(super::DIALOG_MESSAGE_HOLD * 2);
            cx.run_until_parked();
            let open = app.read_with(cx, |state, _| state.task_dialog.is_some());
            assert_eq!(open, reopen);
        }
    }

    #[gpui_kit::test]
    fn a_sent_answer_closes_its_own_dialog(cx: &mut TestAppContext) {
        let (app, scope, asked) = asked_dialog(cx);
        answer_dialog(
            cx,
            &app,
            (&scope, asked),
            Ok((CardActionOutcome::Sent, None)),
        );
        assert!(app.read_with(cx, |state, _| state.task_dialog.is_none()));
    }

    #[test]
    fn a_fallback_outside_the_apps_domains_opens_the_checked_url_instead() {
        let app = chatsvc::ChatApp {
            app_id: "a".into(),
            name: "Bot".into(),
            bot_ids: Vec::new(),
            icon_url: None,
            short_description: None,
            accent_color: None,
            web_application_resource: None,
            valid_domains: vec!["bot.example".into()],
            tabs: Vec::new(),
            commands: Vec::new(),
        };
        let allowed = |candidate: &str| app.allows_task_url(candidate);
        let url = "https://bot.example/ok";
        assert_eq!(
            allowed_fallback(url, "https://other.example/x".into(), allowed),
            url
        );
        assert_eq!(
            allowed_fallback(url, "https://bot.example/web".into(), allowed),
            "https://bot.example/web"
        );
    }

    #[gpui_kit::test]
    fn a_continued_url_task_from_an_unknown_app_is_refused(cx: &mut TestAppContext) {
        let (next, _) = finish(
            cx,
            Ok((
                dialog(TaskDialogKind::Url {
                    url: "https://bot.example/next".into(),
                    fallback_url: "https://bot.example/next".into(),
                }),
                None,
            )),
        );
        assert_eq!(next, UrlDialogNext::Close);
    }

    #[gpui_kit::test]
    fn a_continued_url_task_navigates_the_open_dialog(cx: &mut TestAppContext) {
        let kind = TaskDialogKind::Url {
            url: "https://bot.example/next".into(),
            fallback_url: "https://bot.example/next".into(),
        };
        let app = chatsvc::ChatApp {
            app_id: "app".into(),
            name: "Bot".into(),
            bot_ids: vec!["bot".into()],
            icon_url: None,
            short_description: None,
            accent_color: None,
            web_application_resource: None,
            valid_domains: vec!["bot.example".into()],
            tabs: Vec::new(),
            commands: Vec::new(),
        };
        let (next, _) = finish(cx, Ok((dialog(kind), Some((app, "bot".into())))));
        assert_eq!(
            next,
            UrlDialogNext::Navigate {
                url: "https://bot.example/next".into(),
                width: chatsvc::DialogLength::Pixels(640),
                height: chatsvc::DialogLength::Pixels(300)
            }
        );
    }

    #[gpui_kit::test]
    fn run_card_commands_applies_property_changes_in_card_state(cx: &mut TestAppContext) {
        let card = serde_json::json!({
            "type": "AdaptiveCard",
            "body": [
                { "type": "TextBlock", "id": "greeting", "text": "Hi" },
                { "type": "Input.Text", "id": "name" },
                { "type": "Container", "id": "form", "items": [
                    { "type": "TextBlock", "text": "Inner" }
                ]}
            ],
            "actions": [
                {
                    "type": "Action.RunCommands",
                    "id": "run",
                    "title": "Run",
                    "commands": [
                        "inputs := getInputs()",
                        "setProperty('greeting:text', 'Hello ' + $var.inputs.name)",
                        "setProperty('form:isVisible', false)",
                        "setProperty('submit:isEnabled', false)",
                        "setProperty('submit:title', 'Updated')",
                        "setProperty('submit:tooltip', 'Tip')"
                    ]
                },
                { "type": "Action.Submit", "id": "submit", "title": "Submit", "data": {} }
            ]
        });
        let attachments_json = serde_json::json!([{
            "content_type": "application/vnd.microsoft.card.adaptive",
            "name": null,
            "url": null,
            "text": null,
            "content": card.to_string(),
        }])
        .to_string();

        let store = Arc::new(Store::open_in_memory().unwrap());
        store
            .upsert_messages(&[store::MessageRecord {
                conversation_id: "19:chat@thread.v2".into(),
                message_id: "m1".into(),
                attachments_json,
                ..Default::default()
            }])
            .unwrap();

        let app = cx.update(|cx| cx.new(|_| AppState::new(store, Mode::default())));
        let scope = CardScope::message("19:chat@thread.v2", "m1", 0);
        let card_key = scope.card_key();
        let action = teams_core::RunCommandsAction {
            commands: vec![
                "inputs := getInputs()".into(),
                "setProperty('greeting:text', 'Hello ' + $var.inputs.name)".into(),
                "setProperty('form:isVisible', false)".into(),
                "setProperty('submit:isEnabled', false)".into(),
                "setProperty('submit:title', 'Updated')".into(),
                "setProperty('submit:tooltip', 'Tip')".into(),
            ],
            on_failure: None,
        };

        cx.update(|cx| {
            app.update(cx, |state, cx| {
                state
                    .cards
                    .seed_input(scope.input_key("name"), "Ada".into(), None);
                state.run_card_commands(&scope, &action, cx);
                assert!(
                    state
                        .cards
                        .card_override("19:chat@thread.v2", "m1")
                        .is_none()
                );
                let shown = AdaptiveCard::parse(&card.to_string()).unwrap();
                let changes = state.cards.changes(&card_key, &shown).unwrap();
                assert_eq!(
                    changes.text("greeting"),
                    Some(&[Span::Text("Hello Ada".into())][..])
                );
                assert!(!state.cards.is_visible(&format!("{card_key}/form"), true));
                let submit = changes.action("submit");
                let changed = ActionChanges {
                    enabled: Some(false),
                    title: Some("Updated".into()),
                    tooltip: Some("Tip".into()),
                };
                assert_eq!(submit, Some(&changed));
                let edited = card.to_string().replace("Hi", "Good morning");
                let edited = AdaptiveCard::parse(&edited).unwrap();
                assert!(state.cards.changes(&card_key, &edited).is_none());

                state.cards.forget_changes_of_another(&card_key, &shown);
                assert!(state.cards.changes(&card_key, &shown).is_some());
                state.cards.forget_changes_of_another(&card_key, &edited);
                assert!(state.cards.is_visible(&format!("{card_key}/form"), true));
                assert!(state.cards.changes(&card_key, &shown).is_none());
            });
        });
    }
}
