//! The commands apps offer in the message box and on a message.

use chatsvc::message_extensions::{AppCommand, CommandCaller, CommandPlace, ExtensionAnswer};
use serde_json::{Value, json};
use store::MessageRecord;

use crate::ChatApp;
use crate::engine::{Conversation, SyncEngine};
use crate::error::{Error, Result};
use crate::remote::Remote;

/// What the user does next with a command.
#[derive(Debug, Clone, PartialEq)]
pub enum CommandStep {
    Search { typed: String, skip: usize },
    Pick(Value),
    Open { theme: String },
    Submit { theme: String, data: Value },
}

/// Where a command was started, with the message when it is about one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommandOrigin {
    pub conversation_id: String,
    pub message_id: Option<String>,
}

impl CommandOrigin {
    fn place(&self) -> CommandPlace {
        match self.message_id {
            Some(_) => CommandPlace::Message,
            None => CommandPlace::Compose,
        }
    }
}

/// Only the apps with a command for `place`, by name.
pub fn apps_with_commands(apps: Vec<ChatApp>, place: CommandPlace) -> Vec<ChatApp> {
    let mut offered: Vec<ChatApp> = Vec::new();
    for mut app in apps {
        app.commands.retain(|command| command.stands_in(place));
        let known = offered.iter().any(|other| other.app_id == app.app_id);
        if !app.commands.is_empty() && !known {
            offered.push(app);
        }
    }
    offered.sort_by_key(|app| app.name.to_lowercase());
    offered
}

impl<R: Remote> SyncEngine<R> {
    /// The apps of the chat or team, then those the user has for themselves.
    pub async fn command_apps(&self, conversation_id: &str) -> Result<Vec<ChatApp>> {
        let mut apps = match self.resolve(conversation_id).await? {
            Conversation::Chat => self.chat_apps(conversation_id).await,
            Conversation::Channel { team_id } => {
                match self.store.verified_team_thread_id(&team_id)? {
                    Some(thread) => self.remote.team_apps(&thread).await,
                    None => Err(Error::Unsupported("apps of an unknown team")),
                }
            }
        };
        let own = self.user_apps().await;
        if let (Err(_), Ok(own)) = (&apps, &own) {
            apps = Ok(own.to_vec());
        } else if let (Ok(apps), Ok(own)) = (&mut apps, &own) {
            apps.extend(own.iter().cloned());
        }
        apps
    }

    pub async fn run_command(
        &self,
        app: &ChatApp,
        command: &AppCommand,
        origin: &CommandOrigin,
        step: CommandStep,
    ) -> Result<ExtensionAnswer> {
        self.ensure_display_name().await?;
        let caller = CommandCaller {
            app_id: app.app_id.clone(),
            conversation_id: origin.conversation_id.clone(),
            display_name: self.me().map(|me| me.display_name).unwrap_or_default(),
        };
        let place = origin.place();
        let message = match (&step, &origin.message_id) {
            (CommandStep::Open { .. } | CommandStep::Submit { .. }, Some(message_id)) => {
                let record = self
                    .store
                    .messages_by_id(&origin.conversation_id, std::slice::from_ref(message_id))?
                    .remove(message_id)
                    .ok_or(Error::Unsupported("an app action on an unknown message"))?;
                Some(message_payload(&record))
            }
            _ => None,
        };
        let message = message.as_ref();
        let request = match step {
            CommandStep::Search { typed, skip } => caller.search(command, &typed, skip),
            CommandStep::Pick(picked) => caller.pick(command, picked),
            CommandStep::Open { theme } => caller.open_action(command, place, message, &theme),
            CommandStep::Submit { theme, data } => {
                caller.submit_action(command, place, message, &theme, data)
            }
        };
        self.remote.ask_extension(request).await
    }
}

/// What the app gets to see of a message.
fn message_payload(record: &MessageRecord) -> Value {
    let time = |time: chrono::DateTime<chrono::Utc>| {
        time.to_rfc3339_opts(chrono::SecondsFormat::Millis, true)
    };
    let attachments: Vec<Value> = crate::stored::attachments(record)
        .into_iter()
        .map(|attachment| {
            json!({
                "id": attachment.id,
                "contentType": attachment.content_type,
                "contentUrl": attachment.url,
                "name": attachment.name,
            })
        })
        .collect();
    json!({
        "id": record.message_id,
        "replyToId": record.reply_to_id,
        "createdDateTime": time(record.created_at),
        "lastModifiedDateTime": record.edited_at.map(time),
        "deleted": false,
        "subject": record.subject,
        "importance": record.importance.stored().unwrap_or("normal"),
        "locale": "en-us",
        "body": {"contentType": "html", "content": record.body_html},
        "from": {"user": {
            "userIdentityType": "aadUser",
            "id": record.sender_id,
            "displayName": record.sender_name,
        }},
        "attachments": attachments,
    })
}
