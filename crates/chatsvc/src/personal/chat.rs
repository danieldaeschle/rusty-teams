//! Staged personal chat parity (#169). Read list/messages and send are capture-proven.

use serde_json::Value;
use session::{Request, Session};

use super::cookie_fetch::PersonalCookieTransport;
use super::hosts::{
    CSA_FOLDERS_URL, conversations_backward_url, csa_updates_url, messages_backward_url,
    messages_page_url, messages_url, thread_url,
};
use super::protocol::{PersonalError, PersonalOperation, PersonalProtocol, Result};
use crate::chat_listing::ConversationPage;
use crate::error::{Error, Result as ChatResult};
use crate::messages::{ConversationRef, EditChanges, MessageTransport, Messages, ensure_success};
use crate::pins::{Folders, parse_folders};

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

pub async fn fetch_folders<T: MessageTransport>(transport: &T) -> ChatResult<Folders> {
    let answer = transport.send(Request::get(CSA_FOLDERS_URL)).await?;
    ensure_success(&answer)?;
    parse_folders(&answer.body)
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

const MESSAGES_PAGE_SIZE: usize = 50;

/// One page of personal chatsvc messages plus the `_metadata.backwardLink` cursor for the next
/// older page (kept on `teams.live.com`).
#[derive(Debug, Clone, Default)]
pub struct MessagesPage {
    pub messages: Vec<Value>,
    pub next_url: Option<String>,
    /// Every message that changed since is in this page or a newer one: pages list by last change.
    pub covered_from_ms: Option<i64>,
}

/// Fetches a single page of messages for `conversation_id`. Pass `None` for the newest page or
/// a previous page's `next_url` to load older messages on demand.
pub async fn fetch_messages_page<T: MessageTransport>(
    transport: &T,
    conversation_id: &str,
    url: Option<&str>,
) -> ChatResult<MessagesPage> {
    let target = match url {
        Some(cursor) => {
            messages_backward_url(conversation_id, cursor).unwrap_or_else(|| cursor.to_owned())
        }
        None => messages_page_url(conversation_id, MESSAGES_PAGE_SIZE),
    };
    let answer = transport.send(Request::get(&target)).await?;
    ensure_success(&answer)?;
    let messages = native_messages_from_list(&answer.body);
    let next_url = answer
        .body
        .pointer("/_metadata/backwardLink")
        .and_then(Value::as_str)
        .and_then(|link| messages_backward_url(conversation_id, link))
        .filter(|link| link != &target);
    let covered_from_ms = messages
        .iter()
        .filter_map(crate::chat_listing::change_ms)
        .min();
    Ok(MessagesPage {
        messages,
        next_url,
        covered_from_ms,
    })
}

/// Fetches messages using the legacy `messages_url` window so outbox reconciliation keeps the
/// same coverage as before. Older pages for scrolling are loaded via [`fetch_messages_page`].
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

/// One page of personal chatsvc conversations, with `_metadata.backwardLink` kept on `teams.live.com`.
pub async fn fetch_conversations_page<T: MessageTransport>(
    transport: &T,
    url: &str,
) -> ChatResult<ConversationPage> {
    let answer = transport.send(Request::get(url)).await?;
    ensure_success(&answer)?;
    parse_conversations_page(&answer.body, url)
}

pub fn parse_conversations_page(body: &Value, current_url: &str) -> ChatResult<ConversationPage> {
    let conversations = body
        .get("conversations")
        .and_then(Value::as_array)
        .cloned()
        .ok_or_else(|| Error::UnexpectedAnswer("no conversations list".into()))?;
    let next_url = body
        .pointer("/_metadata/backwardLink")
        .and_then(Value::as_str)
        .and_then(conversations_backward_url)
        .filter(|link| link != current_url && !conversations.is_empty());
    Ok(ConversationPage {
        conversations,
        next_url,
    })
}

/// Thread details and member roster for a personal `19:…` conversation.
pub async fn fetch_thread<T: MessageTransport>(
    transport: &T,
    thread_id: &str,
) -> ChatResult<Value> {
    let answer = transport.send(Request::get(&thread_url(thread_id))).await?;
    ensure_success(&answer)?;
    Ok(answer.body)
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
    edit_html_with_quotes(messages, conversation_id, message_id, html, None, None).await
}

pub async fn edit_html_with_quotes<T: MessageTransport>(
    messages: &Messages<T>,
    conversation_id: &str,
    message_id: &str,
    html: &str,
    qtd_msgs: Option<&str>,
    mentions: Option<&str>,
) -> ChatResult<()> {
    PersonalProtocol::new().ensure_researched(PersonalOperation::EditMessage)?;
    messages
        .edit_message_with(
            &ConversationRef::chat(conversation_id),
            message_id,
            html,
            &EditChanges {
                qtd_msgs,
                mentions,
                ..EditChanges::default()
            },
        )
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

/// The emotion keys that add a reaction. Teams names a reaction by its emoticon id (`fire`, `ok`),
/// and the Teams client looks that id up when it draws the pill: a glyph sent as the key has no
/// picture there. A glyph the emoticon catalog has no id for goes as it is.
fn emotion_keys_to_add(reaction_type: &str) -> Vec<String> {
    let mut keys = crate::reaction_keys_to_send(reaction_type);
    if keys.is_empty() {
        keys.push(reaction_type.to_owned());
    }
    keys
}

/// The emotion keys that remove a reaction: the ids [`crate::reaction_keys`] names (for a skin tone
/// the toned id and the plain ones), and the glyph itself, which is the key a reaction was stored
/// under before the ids were sent.
fn emotion_keys_to_remove(reaction_type: &str) -> Vec<String> {
    let mut keys = crate::reaction_keys(reaction_type);
    if !keys.iter().any(|key| key.as_str() == reaction_type) {
        keys.push(reaction_type.to_owned());
    }
    keys
}

pub async fn set_reaction<T: MessageTransport>(
    messages: &Messages<T>,
    conversation_id: &str,
    message_id: &str,
    reaction_type: &str,
) -> ChatResult<()> {
    PersonalProtocol::new().ensure_researched(PersonalOperation::React)?;
    messages
        .set_first_accepted_emotion(
            &ConversationRef::chat(conversation_id),
            message_id,
            &emotion_keys_to_add(reaction_type),
        )
        .await
}

pub async fn unset_reaction<T: MessageTransport>(
    messages: &Messages<T>,
    conversation_id: &str,
    message_id: &str,
    reaction_type: &str,
) -> ChatResult<()> {
    PersonalProtocol::new().ensure_researched(PersonalOperation::React)?;
    let keys = emotion_keys_to_remove(reaction_type);
    messages
        .unset_emotions(
            &ConversationRef::chat(conversation_id),
            message_id,
            &keys.iter().map(String::as_str).collect::<Vec<_>>(),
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
    fn a_reaction_is_sent_under_its_emoticon_id() {
        assert_eq!(emotion_keys_to_add("\u{1F525}"), ["fire"]);
        assert_eq!(emotion_keys_to_add("\u{1F44C}"), ["ok"]);
        assert_eq!(emotion_keys_to_add("\u{1F44D}"), ["like", "yes"]);
        assert_eq!(
            emotion_keys_to_add("\u{2764}\u{FE0F}"),
            ["heart", "rainbowheart2", "cactuslove"]
        );
        assert_eq!(emotion_keys_to_add("\u{1F44D}\u{1F3FB}"), ["yes-tone1"]);
    }

    #[test]
    fn a_glyph_without_an_emoticon_id_is_sent_as_itself() {
        assert_eq!(emotion_keys_to_add("\u{1FAE9}"), ["\u{1FAE9}"]);
    }

    #[test]
    fn removing_a_reaction_also_clears_the_glyph_it_was_stored_under() {
        assert_eq!(emotion_keys_to_remove("\u{1F525}"), ["fire", "\u{1F525}"]);
        assert_eq!(
            emotion_keys_to_remove("\u{1F44D}\u{1F3FB}"),
            ["yes-tone1", "like", "yes", "\u{1F44D}\u{1F3FB}"]
        );
        assert_eq!(emotion_keys_to_remove("\u{1FAE9}"), ["\u{1FAE9}"]);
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

    #[test]
    fn personal_folders_reuse_csa_folder_parser() {
        let body = json!({
            "folderHierarchyVersion": 7,
            "conversationFolderOrder": ["fav-1", "custom-1", "recent-1"],
            "conversationFolders": [
                {
                    "id": "recent-1",
                    "name": "Recent",
                    "folderType": "RecentChats",
                    "isDeleted": false,
                    "isExpanded": true,
                    "conversationFolderItems": []
                },
                {
                    "id": "custom-1",
                    "name": "Projects",
                    "folderType": "UserCreated",
                    "isDeleted": false,
                    "isExpanded": false,
                    "conversationFolderItems": [
                        {"conversationId": "19:project-a@thread.v2"}
                    ]
                },
                {
                    "id": "fav-1",
                    "name": "Favorites",
                    "folderType": "Favorites",
                    "isDeleted": false,
                    "isExpanded": true,
                    "conversationFolderItems": [
                        {"conversationId": "19:fav-a@thread.v2"},
                        {"conversationId": "48:notes"}
                    ]
                },
                {
                    "id": "teams-1",
                    "name": "Teams and channels",
                    "folderType": "TeamsAndChannels",
                    "isDeleted": false,
                    "isExpanded": true,
                    "conversationFolderItems": []
                }
            ]
        });
        let parsed = parse_folders(&body).unwrap();
        assert_eq!(parsed.hierarchy_version, 7);
        assert_eq!(parsed.folders.len(), 3);
        assert_eq!(parsed.folders[0].id, "fav-1");
        assert_eq!(
            parsed.folders[0].conversation_ids,
            vec!["19:fav-a@thread.v2".to_owned(), "48:notes".to_owned()]
        );
        assert_eq!(parsed.folders[1].id, "custom-1");
        assert!(!parsed.folders[1].expanded);
        assert_eq!(
            parsed.folders[1].conversation_ids,
            vec!["19:project-a@thread.v2".to_owned()]
        );
        assert_eq!(parsed.folders[2].id, "recent-1");
    }

    #[test]
    fn conversations_page_rewrites_backward_link_onto_teams_live() {
        let current = crate::personal::conversations_page_url(200);
        let body = json!({
            "conversations": [{"id": "19:uni01_example@thread.v2"}],
            "_metadata": {
                "backwardLink": "https://msgapi.teams.live.com/v1/users/ME/conversations?startTime=42&pageSize=200"
            }
        });
        let page = parse_conversations_page(&body, &current).unwrap();
        assert_eq!(page.conversations.len(), 1);
        assert_eq!(
            page.next_url.as_deref(),
            Some(
                "https://teams.live.com/api/chatsvc/consumer/v1/users/ME/conversations?startTime=42&pageSize=200"
            )
        );
    }
}
