//! Offline cache reads when Rusty Teams is closed (#1236 step 11).

use std::path::Path;
use std::sync::Arc;

use serde_json::Value;
use store::{MessageRecord, Store};
use teams_core::{FileKind, ImageKind as CoreImageKind, MentionTarget};
use tokio::sync::mpsc;

use mcp::{
    AgentHub, EncodedImage, FileInfo, ForwardedInfo, ImageInfo, ImageKind, LinkInfo, MentionInfo,
    MessageExtras, PresenceInfo, QuoteInfo, ReactionInfo, SourceError, SourceFuture, TeamsSource,
};

use crate::client::app_closed;
use crate::failure::Failure;

/// Whether `(noun, verb)` with `asked` can be answered from the local SQLite cache while the app
/// is closed.
pub fn supports_offline(noun: &str, verb: &str, asked: &Value) -> bool {
    match (noun, verb) {
        ("conversation", "list" | "get")
        | ("team", "list")
        | ("folder", "list")
        | ("tab", "list")
        | ("message", "get" | "search")
        | ("file", "list")
        | ("person", "search")
        | ("recording", "list") => true,
        ("member", "list") => !asked["presence"].as_bool().unwrap_or(false),
        ("message", "list") => {
            !asked["saved"].as_bool().unwrap_or(false)
                && !asked["pinned"].as_bool().unwrap_or(false)
                && asked["state"].as_str() != Some("scheduled")
        }
        _ => false,
    }
}

pub async fn ask(noun: &str, verb: &str, asked: &Value) -> Result<Value, Failure> {
    if !supports_offline(noun, verb, asked) {
        return Err(app_closed());
    }
    let path =
        store::default_database_path(store::account::process()).map_err(Failure::internal)?;
    if !path.is_file() {
        return Err(app_closed());
    }
    ask_database(&path, noun, verb, asked).await
}

pub async fn ask_database(
    database: &Path,
    noun: &str,
    verb: &str,
    asked: &Value,
) -> Result<Value, Failure> {
    if !supports_offline(noun, verb, asked) {
        return Err(app_closed());
    }
    let store = Arc::new(Store::open(database).map_err(Failure::internal)?);
    ask_store(store, noun, verb, asked).await
}

pub(crate) async fn ask_store(
    store: Arc<Store>,
    noun: &str,
    verb: &str,
    asked: &Value,
) -> Result<Value, Failure> {
    if !supports_offline(noun, verb, asked) {
        return Err(app_closed());
    }
    let policy = mcp::load_policy(&store);
    if !policy.enabled {
        return Err(Failure::new(
            "access_off",
            "local access is off, turn it on in Rusty Teams Settings > MCP and CLI",
        ));
    }
    let (ui_tx, _ui_rx) = mpsc::unbounded_channel();
    let hub = AgentHub::new(store.clone(), policy, ui_tx);
    let source = Arc::new(OfflineSource { store });
    mcp::dispatch(hub, source, noun, verb, &asked.to_string())
        .await
        .map_err(|(code, message)| Failure::new(code, message))
}

struct OfflineSource {
    store: Arc<Store>,
}

impl TeamsSource for OfflineSource {
    fn store(&self) -> Result<Arc<Store>, SourceError> {
        Ok(self.store.clone())
    }

    fn me_id(&self) -> Option<String> {
        self.store.meta("me_user_id").ok().flatten()
    }

    fn connected(&self) -> bool {
        false
    }

    fn presences<'a>(&'a self, _people: &'a [String]) -> SourceFuture<'a, Vec<PresenceInfo>> {
        Box::pin(async { Err(SourceError::NotConnected) })
    }

    fn message_extras(&self, record: &MessageRecord, my_user_id: Option<&str>) -> MessageExtras {
        let images = teams_core::images(record)
            .into_iter()
            .map(|image| ImageInfo {
                kind: match image.kind() {
                    CoreImageKind::Inline => ImageKind::Inline,
                    CoreImageKind::Gif => ImageKind::Gif,
                    CoreImageKind::Sticker => ImageKind::Sticker,
                },
                image_id: image.id,
                alt: image.alt,
            })
            .collect();
        let reactions = teams_core::reaction_summaries(record, my_user_id)
            .into_iter()
            .map(|summary| ReactionInfo {
                emoji: summary.emoji,
                count: summary.count,
                mine: summary.mine,
            })
            .collect();
        let mentions = teams_core::editable_mention_inputs(record)
            .into_iter()
            .filter_map(|input| match input.target {
                MentionTarget::User { user_id } => Some(MentionInfo {
                    user_id: Some(user_id),
                    name: input.text,
                }),
                _ => None,
            })
            .collect();
        let files = teams_core::attachments(record)
            .iter()
            .flat_map(|attachment| {
                teams_core::files_from_attachments(std::slice::from_ref(attachment))
                    .into_iter()
                    .map(|file| {
                        let file_id = attachment
                            .id
                            .clone()
                            .filter(|_| file.kind != FileKind::Loop);
                        FileInfo {
                            file_id,
                            name: file.name,
                            size: file.size,
                            file_type: Some(format!("{:?}", file.kind).to_lowercase()),
                            link: file.open_url,
                        }
                    })
            })
            .collect();
        MessageExtras {
            text: teams_core::readable_text(record),
            images,
            reactions,
            mentions,
            files,
            quote: teams_core::message_quote(record).map(|quote| QuoteInfo {
                message_id: quote.message_id,
                sender: quote.sender_name,
                text: quote.preview,
            }),
            forwarded: teams_core::forwards(record)
                .into_iter()
                .map(|forward| ForwardedInfo {
                    text: forward.text(),
                    message_id: forward.message_id,
                    conversation_id: forward.conversation_id,
                    sender: forward.sender_name,
                    sender_id: forward.sender_id,
                    time: forward.sent_at.map(|time| time.to_rfc3339()),
                })
                .collect(),
            cards: teams_core::card_texts(record),
            links: teams_core::link_preview(record)
                .into_iter()
                .map(|preview| LinkInfo {
                    url: preview.url,
                    title: preview.title,
                })
                .collect(),
        }
    }

    fn reaction_supported(&self, _emoji: &str) -> bool {
        false
    }

    fn image_dimensions(&self, _bytes: &[u8]) -> Option<(u32, u32)> {
        None
    }

    fn rendered_text(&self, body: &str) -> String {
        teams_core::Draft::from_markdown(body).text().to_owned()
    }

    fn plain_mention_spans(
        &self,
        _body: &str,
        _names: &[String],
        _has_mentions: bool,
    ) -> Vec<Vec<std::ops::Range<usize>>> {
        Vec::new()
    }

    fn refresh_recent(&self, _conversations: Vec<String>) -> SourceFuture<'_, ()> {
        Box::pin(async { Err(SourceError::NotConnected) })
    }

    fn load_older(&self, _conversation_id: String) -> SourceFuture<'_, ()> {
        Box::pin(async { Err(SourceError::NotConnected) })
    }

    fn image<'a>(
        &'a self,
        _message: &'a MessageRecord,
        _image_id: &'a str,
        _max_edge: u32,
    ) -> SourceFuture<'a, EncodedImage> {
        Box::pin(async { Err(SourceError::Unsupported("images require the running app")) })
    }
}

#[cfg(test)]
mod tests {
    use chrono::Utc;
    use serde_json::json;

    use super::*;

    #[tokio::test]
    async fn offline_reads_allowed_conversations_and_messages_from_store() {
        let store = Arc::new(Store::open_in_memory().unwrap());
        store.set_meta("me_user_id", "user-me").unwrap();
        let chat = store::ChatRecord {
            id: "19:chat@thread.v2".to_owned(),
            kind: "group".to_owned(),
            title: "Project Sync".to_owned(),
            members: vec![store::MemberRecord {
                user_id: Some("user-me".to_owned()),
                display_name: "Me".to_owned(),
            }],
            ..Default::default()
        };
        store.upsert_chats(&[chat]).unwrap();
        let message = MessageRecord {
            conversation_id: "19:chat@thread.v2".to_owned(),
            message_id: "1700000000000".to_owned(),
            sender_id: Some("user-me".to_owned()),
            sender_name: Some("Me".to_owned()),
            created_at: Utc::now(),
            body_html: "<p>Hello offline</p>".to_owned(),
            ..Default::default()
        };
        store.upsert_messages(&[message]).unwrap();
        let mut policy = mcp::AgentPolicy::default();
        policy.enabled = true;
        policy.chats = mcp::Access::All;
        mcp::save_policy(&store, &policy);

        let chats = ask_store(store.clone(), "conversation", "list", &json!({}))
            .await
            .expect("offline conversation list");
        assert_eq!(chats["items"].as_array().unwrap().len(), 1);

        let messages = ask_store(
            store.clone(),
            "message",
            "list",
            &json!({"conversation": "19:chat@thread.v2"}),
        )
        .await
        .expect("offline message list");
        assert_eq!(messages["items"][0]["text"], "Hello offline");

        for (noun, verb, body) in [
            ("message", "send", json!({})),
            ("message", "list", json!({"saved": true})),
            ("member", "list", json!({"presence": true})),
            ("call", "get", json!({})),
        ] {
            let denied = ask_store(store.clone(), noun, verb, &body)
                .await
                .unwrap_err();
            assert_eq!(denied.code, "app_closed", "{noun} {verb}");
        }
    }
}
