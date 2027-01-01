//! Starting an app from the message box or from a message, and the card it makes.

use std::time::Duration;

use gpui_kit::{Context, EntityId};
use serde_json::Value;
use teams_core::{
    AdaptiveCard, AppCommand, CardActionOutcome, ChatApp, CommandOrigin, CommandPlace, CommandStep,
    ExtensionAnswer, ExtensionCard, OutgoingCard, apps_with_commands,
};
use tokio::sync::oneshot;

use crate::app_state::{AppEvent, AppState};
use crate::card_actions::{CardAnswer, CardTask, DialogPurpose, cancelled, not_connected};
use crate::card_state::{CardScope, short_reason};
use crate::runtime;

const MESSAGE_APPS_RETRY: Duration = Duration::from_secs(60);

/// One command of an app, and the message box its card goes to.
#[derive(Debug, Clone, PartialEq)]
pub struct CommandRun {
    pub app: ChatApp,
    pub command: AppCommand,
    pub origin: CommandOrigin,
    /// The message box that asked.
    pub composer: EntityId,
    /// The thread it writes in.
    pub thread_root: Option<String>,
}

impl CommandRun {
    pub fn recipient(&self) -> (ChatApp, String) {
        (self.app.clone(), self.command.bot_id.clone())
    }

    fn scope(&self) -> CardScope {
        let message_id = self.origin.message_id.as_deref().unwrap_or_default();
        CardScope::message(&self.origin.conversation_id, message_id, 0)
    }

    pub fn outgoing_card(&self, card: &ExtensionCard) -> OutgoingCard {
        OutgoingCard {
            id: uuid::Uuid::new_v4().simple().to_string(),
            app_id: self.app.app_id.clone(),
            app_name: self.app.name.clone(),
            app_icon: self.app.icon_url.clone(),
            content_type: card.content_type.clone(),
            content: card.content.to_string(),
        }
    }
}

/// The card of a message as it is drawn.
pub fn shown_card(card: &OutgoingCard) -> Option<AdaptiveCard> {
    let mut shown = AdaptiveCard::parse(&card.content)?;
    shown.teams_app_id = Some(card.app_id.clone());
    Some(shown)
}

/// A result as the list of an app's search shows it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ResultPreview {
    pub title: String,
    pub detail: String,
    pub image: Option<String>,
}

impl ResultPreview {
    pub fn of(card: &ExtensionCard) -> Self {
        let shown = card.preview.as_ref().unwrap_or(&card.content);
        let words = |key: &str| {
            let plain = store::plain_text(shown[key].as_str().unwrap_or_default());
            plain.split_whitespace().collect::<Vec<_>>().join(" ")
        };
        let mut lines = ["title", "subtitle", "text"]
            .map(words)
            .into_iter()
            .filter(|line| !line.is_empty());
        let title = lines.next();
        let detail = lines.collect::<Vec<_>>().join(", ");
        let image = shown["images"][0]["url"]
            .as_str()
            .filter(|url| url.starts_with("https://"));
        let text = || {
            let card = AdaptiveCard::parse(&card.content.to_string())?;
            card.plain_text()?.lines().next().map(str::to_owned)
        };
        ResultPreview {
            title: title.or_else(text).unwrap_or_default(),
            detail,
            image: image.map(str::to_owned),
        }
    }
}

pub(crate) fn shown_theme() -> String {
    let dark = crate::theme::custom::is_dark(crate::theme::background_hex());
    if dark { "dark" } else { "default" }.to_owned()
}

fn known<T>(answer: T) -> oneshot::Receiver<T> {
    let (sender, receiver) = oneshot::channel();
    let _ = sender.send(answer);
    receiver
}

impl AppState {
    pub fn command_apps(
        &self,
        conversation_id: &str,
        place: CommandPlace,
    ) -> oneshot::Receiver<Result<Vec<ChatApp>, String>> {
        if self.mode.demo {
            return known(Ok(apps_with_commands(crate::demo_apps::apps(), place)));
        }
        let Some(engine) = self.engine.clone() else {
            return known(Err(not_connected()));
        };
        let conversation_id = conversation_id.to_owned();
        runtime::spawn(async move {
            let apps = engine.command_apps(&conversation_id).await;
            apps.map(|apps| apps_with_commands(apps, place))
                .map_err(|error| short_reason(&error.to_string()))
        })
    }

    /// A search or a picked result: what the picker shows itself.
    pub fn ask_command(
        &self,
        run: &CommandRun,
        step: CommandStep,
    ) -> oneshot::Receiver<Result<ExtensionAnswer, String>> {
        if self.mode.demo {
            return runtime::spawn(crate::demo_apps::answer(step));
        }
        let (engine, run) = (self.engine.clone(), run.clone());
        runtime::spawn(async move {
            let engine = engine.ok_or_else(not_connected)?;
            engine
                .run_command(&run.app, &run.command, &run.origin, step)
                .await
                .map_err(|error| short_reason(&error.to_string()))
        })
    }

    /// Opens the dialog of an action command.
    pub fn start_app_action(&mut self, run: CommandRun, cx: &mut Context<Self>) {
        let step = CommandStep::Open {
            theme: shown_theme(),
        };
        let run = Box::new(run);
        let task = CardTask::Command(run.clone(), step);
        let answer = self.card_answer(&run.scope(), task, Some(run.recipient()));
        cx.spawn(async move |this, cx| {
            let answer = match answer {
                Some(receiver) => receiver.await.unwrap_or_else(|_| Err(cancelled())),
                None => Err(not_connected()),
            };
            this.update(cx, |state, cx| state.finish_app_action(run, answer, cx))
                .ok();
        })
        .detach();
    }

    fn finish_app_action(
        &mut self,
        run: Box<CommandRun>,
        answer: CardAnswer,
        cx: &mut Context<Self>,
    ) {
        match answer {
            Ok((CardActionOutcome::Dialog(dialog), app)) => {
                let scope = run.scope();
                self.open_task_dialog(&scope, dialog, app, DialogPurpose::Command(run), cx);
            }
            Ok((CardActionOutcome::Composed(card), _)) => self.compose_app_card(&run, &card, cx),
            Ok((CardActionOutcome::SignIn(url), _)) => app_base::open_link::open_url(cx, &url),
            Ok((CardActionOutcome::Message(text), _))
            | Ok((CardActionOutcome::Failed(text), _))
            | Err(text) => self.raise_notice(text, None, cx),
            Ok((CardActionOutcome::Sent | CardActionOutcome::ReplaceCard(_), _)) => {}
        }
    }

    /// Asks the app for the final card of a picked result.
    pub fn pick_app_result(
        &mut self,
        run: CommandRun,
        picked: Value,
        shown: ExtensionCard,
        cx: &mut Context<Self>,
    ) {
        let run = Box::new(run);
        let step = CommandStep::Pick(picked);
        let task = CardTask::Command(run.clone(), step);
        let answer = self.card_answer(&run.scope(), task, Some(run.recipient()));
        cx.spawn(async move |this, cx| {
            let answer = match answer {
                Some(receiver) => receiver.await.unwrap_or_else(|_| Err(cancelled())),
                None => Err(not_connected()),
            };
            this.update(cx, |state, cx| match answer {
                Ok((CardActionOutcome::Sent, _)) => state.compose_app_card(&run, &shown, cx),
                answer => state.finish_app_action(run, answer, cx),
            })
            .ok();
        })
        .detach();
    }

    /// Reads which apps have an action for the messages of a conversation, once.
    pub fn request_message_apps(&mut self, conversation_id: &str, cx: &mut Context<Self>) {
        let ready = self.mode.demo || (self.engine.is_some() && !self.mode.read_only);
        if !ready || self.message_apps.contains_key(conversation_id) {
            return;
        }
        let conversation_id = conversation_id.to_owned();
        self.message_apps.insert(conversation_id.clone(), None);
        let apps = self.command_apps(&conversation_id, CommandPlace::Message);
        cx.spawn(async move |this, cx| {
            let Ok(Ok(apps)) = apps.await else {
                cx.background_executor().timer(MESSAGE_APPS_RETRY).await;
                this.update(cx, |state, _| state.message_apps.remove(&conversation_id))
                    .ok();
                return;
            };
            this.update(cx, |state, cx| {
                state.message_apps.insert(conversation_id, Some(apps));
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// Hands the card to the message box the command belongs to.
    pub fn compose_app_card(
        &mut self,
        run: &CommandRun,
        card: &ExtensionCard,
        cx: &mut Context<Self>,
    ) {
        cx.emit(AppEvent::AppCard {
            run: Box::new(run.clone()),
            card: run.outgoing_card(card),
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_result_shows_its_preview_or_the_first_words_of_its_card() {
        let card = |preview| ExtensionCard {
            content_type: "application/vnd.microsoft.card.adaptive".to_owned(),
            content: serde_json::json!({
                "type": "AdaptiveCard",
                "body": [{"type": "TextBlock", "text": "Plan"}],
            }),
            preview,
        };
        let shown = ResultPreview::of(&card(Some(serde_json::json!({
            "title": "Release <b>plan</b>",
            "text": "Open",
            "images": [{"url": "http://example.com/a.png"}],
        }))));
        assert_eq!(shown.title, "Release plan");
        assert_eq!(shown.detail, "Open");
        assert_eq!(shown.image, None);
        assert_eq!(ResultPreview::of(&card(None)).title, "Plan");
    }
}
