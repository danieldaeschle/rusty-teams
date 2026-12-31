use chatsvc::message_extensions::{ExtensionAnswer, ExtensionCard};
use chatsvc::{
    ChatApp, DialogLength, InvokeRequest, InvokeResponse, TaskContent, TaskContinue, TaskResponse,
};
use serde_json::{Value, json};

use crate::adaptive_card::{CardAction, ExecuteAction, ExecuteTrigger, task_value};
use crate::bot_notes::BotReaction;
use crate::card_inputs::{
    ChoiceQuery, InputChoice, SEARCH_INVOKE_NAME, parse_search_results, search_request_value,
};
use crate::engine::SyncEngine;
use crate::error::{Error, Result};
use crate::receipts::locked;
use crate::remote::Remote;

const TASK_SUBMIT_NAME: &str = "task/submit";
const FEEDBACK_FORM_NAME: &str = "message/fetchTask";
const FEEDBACK_SUBMIT_NAME: &str = "message/submitAction";
const DEFAULT_DIALOG_WIDTH: DialogLength = DialogLength::Pixels(520);
const DEFAULT_DIALOG_HEIGHT: DialogLength = DialogLength::Pixels(400);
const MAX_FAILURE_CHARS: usize = 200;

#[derive(Debug, Clone, PartialEq)]
pub enum CardActionOutcome {
    Sent,
    ReplaceCard(String),
    Dialog(TaskDialog),
    Message(String),
    Failed(String),
    /// A card for the message box.
    Composed(ExtensionCard),
    /// A page to sign in at first.
    SignIn(String),
}

#[derive(Debug, Clone, PartialEq)]
pub struct TaskDialog {
    pub title: Option<String>,
    pub width: DialogLength,
    pub height: DialogLength,
    pub kind: TaskDialogKind,
}

#[derive(Debug, Clone, PartialEq)]
pub enum TaskDialogKind {
    Url { url: String, fallback_url: String },
    Card(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DialogIdentity {
    pub user_id: String,
    pub display_name: String,
    pub tenant_id: String,
}

impl<R: Remote> SyncEngine<R> {
    /// Cached per conversation after the first successful lookup.
    pub async fn chat_apps(&self, conversation_id: &str) -> Result<Vec<ChatApp>> {
        if let Some(cached) = locked(&self.chat_apps).get(conversation_id) {
            return Ok(cached.clone());
        }
        let apps = self.remote.chat_apps(conversation_id).await?;
        // The `@` picker may have stored a fuller list meanwhile, with the member bots it found.
        Ok(locked(&self.chat_apps)
            .entry(conversation_id.to_owned())
            .or_insert(apps)
            .clone())
    }

    pub async fn user_apps(&self) -> Result<&[ChatApp]> {
        let apps = self
            .user_apps
            .get_or_try_init(|| self.remote.user_apps())
            .await?;
        Ok(apps)
    }

    pub async fn my_site_host(&self) -> Result<String> {
        self.remote.my_site_host().await
    }

    pub async fn dialog_identity(&self) -> Result<DialogIdentity> {
        let user_id = self.my_user_id().await?;
        self.ensure_display_name().await?;
        let tenant_id = self.my_tenant_id().await?;
        Ok(DialogIdentity {
            user_id,
            display_name: self.me().map(|me| me.display_name).unwrap_or_default(),
            tenant_id,
        })
    }

    pub async fn card_action(
        &self,
        conversation_id: &str,
        message_id: &str,
        card_index: usize,
        action: &CardAction,
    ) -> Result<CardActionOutcome> {
        let recipient = self
            .card_app(conversation_id, message_id, card_index)
            .await?;
        self.card_action_to(&recipient, conversation_id, message_id, action)
            .await
    }

    /// Invokes the app and bot `card_app` returned, so the caller checks the answer against the
    /// app that got the request even when the chat's apps were read again meanwhile.
    pub async fn card_action_to(
        &self,
        recipient: &(ChatApp, String),
        conversation_id: &str,
        message_id: &str,
        action: &CardAction,
    ) -> Result<CardActionOutcome> {
        let payload = action
            .invoke_payload()
            .ok_or(Error::Unsupported("this card action"))?;
        self.invoke_card_to(
            recipient,
            conversation_id,
            message_id,
            payload.name.as_deref(),
            payload.value,
        )
        .await
    }

    pub async fn card_refresh(
        &self,
        conversation_id: &str,
        message_id: &str,
        card_index: usize,
        action: &ExecuteAction,
        trigger: ExecuteTrigger,
    ) -> Result<CardActionOutcome> {
        if trigger == ExecuteTrigger::Automatic {
            let (app, _) = self
                .card_app(conversation_id, message_id, card_index)
                .await?;
            let sender = self
                .store
                .messages_by_id(conversation_id, &[message_id.to_owned()])?
                .remove(message_id)
                .and_then(|record| record.sender_application_id);
            if !sender.is_some_and(|id| app.has_bot(&id) || app.app_id.eq_ignore_ascii_case(&id)) {
                return Err(Error::Unsupported(
                    "automatic refresh from an unverified app",
                ));
            }
        }
        let payload = action.payload_for(trigger);
        self.invoke_card(
            conversation_id,
            message_id,
            card_index,
            payload.name.as_deref(),
            payload.value,
        )
        .await
    }

    pub async fn task_submit(
        &self,
        conversation_id: &str,
        message_id: &str,
        card_index: usize,
        data: Value,
    ) -> Result<CardActionOutcome> {
        let recipient = self
            .card_app(conversation_id, message_id, card_index)
            .await?;
        self.task_submit_to(&recipient, conversation_id, message_id, data)
            .await
    }

    /// A dialog's submit goes to the app and bot that opened it.
    pub async fn task_submit_to(
        &self,
        recipient: &(ChatApp, String),
        conversation_id: &str,
        message_id: &str,
        data: Value,
    ) -> Result<CardActionOutcome> {
        self.invoke_card_to(
            recipient,
            conversation_id,
            message_id,
            Some(TASK_SUBMIT_NAME),
            task_value(data),
        )
        .await
    }

    /// Asks a bot for its own form to rate its answer.
    pub async fn feedback_form(
        &self,
        recipient: &(ChatApp, String),
        conversation_id: &str,
        message_id: &str,
        reaction: BotReaction,
    ) -> Result<CardActionOutcome> {
        let value = json!({"data": {
            "actionName": "feedback",
            "actionValue": {"reaction": reaction.name()},
        }});
        let name = Some(FEEDBACK_FORM_NAME);
        self.invoke_card_to(recipient, conversation_id, message_id, name, value)
            .await
    }

    /// `form`: what the user filled in. The bot gets it as text.
    pub async fn submit_feedback(
        &self,
        recipient: &(ChatApp, String),
        conversation_id: &str,
        message_id: &str,
        reaction: BotReaction,
        form: &Value,
    ) -> Result<CardActionOutcome> {
        let value = json!({
            "actionName": "feedback",
            "actionValue": {"reaction": reaction.name(), "feedback": form.to_string()},
        });
        let name = Some(FEEDBACK_SUBMIT_NAME);
        self.invoke_card_to(recipient, conversation_id, message_id, name, value)
            .await
    }

    pub async fn card_search(
        &self,
        conversation_id: &str,
        message_id: &str,
        card_index: usize,
        query: &ChoiceQuery,
        query_text: &str,
    ) -> Result<Vec<InputChoice>> {
        let response = self
            .invoke_response(
                conversation_id,
                message_id,
                card_index,
                Some(SEARCH_INVOKE_NAME),
                search_request_value(query, query_text),
            )
            .await?;
        match response {
            InvokeResponse::Search(value) => Ok(parse_search_results(&value)),
            InvokeResponse::Failed { .. } => Err(Error::Unsupported("a search the app rejected")),
            _ => Ok(Vec::new()),
        }
    }

    async fn invoke_card(
        &self,
        conversation_id: &str,
        message_id: &str,
        card_index: usize,
        name: Option<&str>,
        value: Value,
    ) -> Result<CardActionOutcome> {
        let recipient = self
            .card_app(conversation_id, message_id, card_index)
            .await?;
        self.invoke_card_to(&recipient, conversation_id, message_id, name, value)
            .await
    }

    async fn invoke_card_to(
        &self,
        recipient: &(ChatApp, String),
        conversation_id: &str,
        message_id: &str,
        name: Option<&str>,
        value: Value,
    ) -> Result<CardActionOutcome> {
        let response = self
            .invoke_response_to(recipient, conversation_id, message_id, name, value)
            .await?;
        Ok(outcome_of(response))
    }

    async fn invoke_response(
        &self,
        conversation_id: &str,
        message_id: &str,
        card_index: usize,
        name: Option<&str>,
        value: Value,
    ) -> Result<InvokeResponse> {
        let recipient = self
            .card_app(conversation_id, message_id, card_index)
            .await?;
        self.invoke_response_to(&recipient, conversation_id, message_id, name, value)
            .await
    }

    async fn invoke_response_to(
        &self,
        (app, bot_id): &(ChatApp, String),
        conversation_id: &str,
        message_id: &str,
        name: Option<&str>,
        value: Value,
    ) -> Result<InvokeResponse> {
        self.ensure_display_name().await?;
        let display_name = self.me().map(|me| me.display_name).unwrap_or_default();
        self.remote
            .invoke_card(InvokeRequest {
                bot_id: bot_id.clone(),
                app_id: app.app_id.clone(),
                name: name.map(str::to_owned),
                value,
                display_name,
                server_message_id: Some(message_id.to_owned()),
                client_message_id: None,
                conversation_id: conversation_id.to_owned(),
            })
            .await
    }

    pub async fn card_app(
        &self,
        conversation_id: &str,
        message_id: &str,
        card_index: usize,
    ) -> Result<(ChatApp, String)> {
        let record = self
            .store
            .messages_by_id(conversation_id, &[message_id.to_owned()])?
            .remove(message_id)
            .ok_or(Error::Unsupported("a card from an unknown app"))?;
        let sender_application_id = record.sender_application_id.as_deref();
        let cards = crate::stored::adaptive_cards(&record);
        let sender_of = |apps: &[ChatApp]| {
            let sender = sender_application_id?;
            apps.iter()
                .find(|app| app.has_bot(sender) || app.app_id.eq_ignore_ascii_case(sender))
                .cloned()
        };
        let apps = self.chat_apps(conversation_id).await?;
        let mut matched = sender_of(&apps);
        if matched.is_none() && sender_application_id.is_some() {
            matched = sender_of(self.user_apps().await?);
        }
        // A message extension posts as the user, but retains its app identity on the card.
        let app = matched
            .or_else(|| {
                let id = cards.get(card_index)?.teams_app_id.as_deref()?;
                apps.iter()
                    .find(|app| app.app_id.eq_ignore_ascii_case(id))
                    .cloned()
            })
            .ok_or(Error::Unsupported("a card from an unknown app"))?;
        let bot_id = sender_application_id
            .filter(|sender| app.has_bot(sender))
            .map(str::to_owned)
            .or_else(|| app.bot_ids.first().cloned())
            .or_else(|| app.commands.first().map(|command| command.bot_id.clone()))
            .ok_or(Error::Unsupported("a card from an app without a bot"))?;
        Ok((app, bot_id))
    }
}

impl From<ExtensionAnswer> for CardActionOutcome {
    fn from(answer: ExtensionAnswer) -> Self {
        match answer {
            ExtensionAnswer::Cards { cards, .. } => (cards.into_iter().next())
                .map_or(CardActionOutcome::Sent, CardActionOutcome::Composed),
            ExtensionAnswer::Message(text) => CardActionOutcome::Message(text),
            ExtensionAnswer::SignIn { url, .. } => CardActionOutcome::SignIn(url),
            ExtensionAnswer::Dialog(response) => outcome_of(response),
            ExtensionAnswer::Nothing => CardActionOutcome::Sent,
        }
    }
}

fn outcome_of(response: InvokeResponse) -> CardActionOutcome {
    match response {
        InvokeResponse::Empty | InvokeResponse::Search(_) => CardActionOutcome::Sent,
        InvokeResponse::Card(card) => CardActionOutcome::ReplaceCard(card.to_string()),
        InvokeResponse::Message(text) | InvokeResponse::Task(TaskResponse::Message(text)) => {
            CardActionOutcome::Message(text)
        }
        InvokeResponse::Task(TaskResponse::Continue(task)) => {
            CardActionOutcome::Dialog(dialog_of(task))
        }
        InvokeResponse::Failed {
            status_code,
            message,
        } => {
            let detail: String = message.chars().take(MAX_FAILURE_CHARS).collect();
            CardActionOutcome::Failed(format!("The app answered {status_code}: {detail}"))
        }
    }
}

fn dialog_of(task: TaskContinue) -> TaskDialog {
    TaskDialog {
        title: task.title,
        width: task.width.unwrap_or(DEFAULT_DIALOG_WIDTH),
        height: task.height.unwrap_or(DEFAULT_DIALOG_HEIGHT),
        kind: match task.content {
            TaskContent::Url { url, fallback_url } => TaskDialogKind::Url {
                fallback_url: fallback_url.unwrap_or_else(|| url.clone()),
                url,
            },
            TaskContent::Card(card) => TaskDialogKind::Card(card.to_string()),
        },
    }
}
