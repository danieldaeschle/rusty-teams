//! Staged personal chat parity (#169). Read list/messages and send are capture-proven.

use serde_json::Value;
use session::{Request, Session};

use super::cookie_fetch::PersonalCookieTransport;
use super::hosts::{csa_updates_url, messages_url};
use super::protocol::{PersonalError, PersonalOperation, PersonalProtocol, Result};
use crate::error::{Error, Result as ChatResult};
use crate::messages::{ConversationRef, MessageTransport, Messages, ensure_success};

/// Read-only / write / realtime stages from the personal Teams plan.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ChatParityStage {
    ReadOnly,
    ControlledWrites,
    Realtime,
    ConversationState,
    Presence,
    Media,
    ComposerActivitySearch,
    NotificationsDeepLinks,
}

impl ChatParityStage {
    pub fn operations(self) -> &'static [PersonalOperation] {
        match self {
            Self::ReadOnly => &[
                PersonalOperation::ListConversations,
                PersonalOperation::ReadMessages,
            ],
            Self::ControlledWrites => &[
                PersonalOperation::SendMessage,
                PersonalOperation::EditMessage,
                PersonalOperation::DeleteMessage,
                PersonalOperation::React,
            ],
            Self::Realtime => &[PersonalOperation::RealtimeConnect],
            Self::ConversationState => {
                &[PersonalOperation::Typing, PersonalOperation::ReadReceipts]
            }
            Self::Presence => &[PersonalOperation::Presence],
            Self::Media => &[
                PersonalOperation::UploadDocument,
                PersonalOperation::UploadChatMedia,
            ],
            Self::ComposerActivitySearch => &[],
            Self::NotificationsDeepLinks => &[],
        }
    }
}

/// Returns `Ok` only when every operation in the stage is researched.
pub fn ensure_stage(protocol: &PersonalProtocol, stage: ChatParityStage) -> Result<()> {
    let ops = stage.operations();
    if ops.is_empty() {
        return Err(PersonalError::StageEmpty);
    }
    for operation in ops {
        protocol.ensure_researched(*operation)?;
    }
    Ok(())
}

/// Personal chatsvc client (page-fetch, cookie credentials on `teams.live.com`).
pub type PersonalMessages = Messages<PersonalCookieTransport>;

pub fn messages(session: &Session) -> PersonalMessages {
    Messages::for_personal(PersonalCookieTransport::new(session))
}

/// Chat ids from a CSA updates body (`chats[].id`).
pub fn chat_ids_from_updates(body: &Value) -> Vec<String> {
    body.get("chats")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|chat| chat.get("id").and_then(Value::as_str).map(str::to_owned))
        .collect()
}

/// Native message objects from a chatsvc messages list body.
pub fn native_messages_from_list(body: &Value) -> Vec<Value> {
    body.get("messages")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default()
}

/// The next delta token from a CSA updates body. `None` keeps the current token.
pub fn sync_token_from_updates(body: &Value) -> Option<String> {
    body.pointer("/metadata/syncToken")
        .and_then(Value::as_str)
        .filter(|token| !token.is_empty())
        .map(str::to_owned)
}

pub async fn fetch_updates<T: MessageTransport>(
    transport: &T,
    sync_token: Option<&str>,
) -> ChatResult<Value> {
    let answer = transport
        .send(Request::get(&csa_updates_url(sync_token)))
        .await?;
    ensure_success(&answer)?;
    Ok(answer.body)
}

pub async fn fetch_messages<T: MessageTransport>(
    transport: &T,
    conversation_id: &str,
) -> ChatResult<Vec<Value>> {
    let answer = transport
        .send(Request::get(&messages_url(conversation_id)))
        .await?;
    ensure_success(&answer)?;
    Ok(native_messages_from_list(&answer.body))
}

pub async fn post_html_message(
    messages: &PersonalMessages,
    conversation_id: &str,
    html: &str,
    display_name: &str,
) -> ChatResult<String> {
    post_html_message_with_properties(
        messages,
        conversation_id,
        html,
        display_name,
        &Value::Object(Default::default()),
    )
    .await
}

/// Quoted replies use the same chatsvc `qtdMsgs` property the work client writes.
pub async fn post_html_message_with_properties(
    messages: &PersonalMessages,
    conversation_id: &str,
    html: &str,
    display_name: &str,
    properties: &Value,
) -> ChatResult<String> {
    PersonalProtocol::new().ensure_researched(PersonalOperation::SendMessage)?;
    messages
        .post_message(
            &ConversationRef::chat(conversation_id),
            html,
            display_name,
            properties,
        )
        .await
}

pub async fn edit_html(
    messages: &PersonalMessages,
    conversation_id: &str,
    message_id: &str,
    html: &str,
) -> ChatResult<()> {
    PersonalProtocol::new().ensure_researched(PersonalOperation::EditMessage)?;
    messages
        .edit_message(&ConversationRef::chat(conversation_id), message_id, html)
        .await
}

pub async fn delete_message(
    messages: &PersonalMessages,
    conversation_id: &str,
    message_id: &str,
) -> ChatResult<()> {
    PersonalProtocol::new().ensure_researched(PersonalOperation::DeleteMessage)?;
    messages
        .soft_delete_message(&ConversationRef::chat(conversation_id), message_id)
        .await
}

pub async fn undelete_message(
    messages: &PersonalMessages,
    conversation_id: &str,
    message_id: &str,
) -> ChatResult<()> {
    PersonalProtocol::new().ensure_researched(PersonalOperation::DeleteMessage)?;
    messages
        .undelete_message(&ConversationRef::chat(conversation_id), message_id)
        .await
}

pub async fn set_reaction(
    messages: &PersonalMessages,
    conversation_id: &str,
    message_id: &str,
    reaction_type: &str,
) -> ChatResult<()> {
    PersonalProtocol::new().ensure_researched(PersonalOperation::React)?;
    messages
        .set_emotion(
            &ConversationRef::chat(conversation_id),
            message_id,
            reaction_type,
        )
        .await
}

pub async fn unset_reaction(
    messages: &PersonalMessages,
    conversation_id: &str,
    message_id: &str,
    reaction_type: &str,
) -> ChatResult<()> {
    PersonalProtocol::new().ensure_researched(PersonalOperation::React)?;
    messages
        .unset_emotion(
            &ConversationRef::chat(conversation_id),
            message_id,
            reaction_type,
        )
        .await
}

/// Maps [`PersonalError`] into the chatsvc error type for call sites that already use it.
impl From<PersonalError> for Error {
    fn from(error: PersonalError) -> Self {
        Error::UnexpectedAnswer(error.to_string())
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn read_only_stage_is_open() {
        let protocol = PersonalProtocol::new();
        assert!(ensure_stage(&protocol, ChatParityStage::ReadOnly).is_ok());
    }

    #[test]
    fn empty_stages_are_not_reported_as_list_conversations() {
        let protocol = PersonalProtocol::new();
        assert_eq!(
            ensure_stage(&protocol, ChatParityStage::ComposerActivitySearch),
            Err(PersonalError::StageEmpty)
        );
        assert_eq!(
            ensure_stage(&protocol, ChatParityStage::NotificationsDeepLinks),
            Err(PersonalError::StageEmpty)
        );
    }

    #[test]
    fn controlled_writes_are_open_after_live_capture() {
        let protocol = PersonalProtocol::new();
        assert!(ensure_stage(&protocol, ChatParityStage::ControlledWrites).is_ok());
        for operation in [
            PersonalOperation::SendMessage,
            PersonalOperation::EditMessage,
            PersonalOperation::DeleteMessage,
            PersonalOperation::React,
        ] {
            assert!(protocol.ensure_researched(operation).is_ok());
        }
    }

    #[test]
    fn chat_ids_from_updates_reads_chats_array() {
        let body = json!({
            "chats": [{"id": "48:notes"}, {"id": "19:example@thread.v2"}],
            "teams": [],
            "metadata": {"syncToken": "x"}
        });
        assert_eq!(
            chat_ids_from_updates(&body),
            vec!["48:notes".to_owned(), "19:example@thread.v2".to_owned()]
        );
    }

    #[test]
    fn sync_token_from_updates_reads_metadata_without_inventing_one() {
        let body = json!({"metadata": {"syncToken": "a+b/c="}});
        assert_eq!(sync_token_from_updates(&body).as_deref(), Some("a+b/c="));
        assert_eq!(sync_token_from_updates(&json!({"metadata": {}})), None);
        assert_eq!(sync_token_from_updates(&json!({})), None);
    }

    #[test]
    fn native_messages_keep_work_parser_fields() {
        let body = json!({
            "messages": [{
                "id": "1",
                "messagetype": "RichText/Html",
                "contenttype": "text",
                "content": "<p>hi</p>",
                "from": "https://teams.live.com/api/chatsvc/consumer/v1/users/ME/contacts/8:live:example",
                "imdisplayname": "Example",
                "composetime": "2026-11-30T01:00:00.000Z",
                "originalarrivaltime": "2026-11-30T01:00:00.000Z",
                "properties": {},
                "conversationid": "48:notes",
                "sequenceId": 1,
                "version": 1
            }],
            "tenantId": "9188040d-6c67-4c5b-b112-36a304b66dad",
            "_metadata": {}
        });
        let messages = native_messages_from_list(&body);
        assert_eq!(messages.len(), 1);
        assert_eq!(messages[0]["messagetype"], "RichText/Html");
    }
}
