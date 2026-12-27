//! Offline cache reads when Rusty Teams is closed (#1236 step 11).

use std::path::Path;
use std::sync::Arc;

use serde_json::Value;
use store::{MessageRecord, Store};
use tokio::sync::mpsc;

use mcp::{
    AgentHub, EncodedImage, MessageExtras, PresenceInfo, SourceError, SourceFuture, TeamsSource,
};

use crate::client::app_closed;
use crate::failure::Failure;

/// Whether `(noun, verb)` can be answered from the local SQLite cache while the app is closed.
pub fn supports_offline(noun: &str, verb: &str) -> bool {
    matches!(
        (noun, verb),
        ("conversation", "list" | "get")
            | ("team", "list")
            | ("member", "list")
            | ("folder", "list")
            | ("tab", "list")
            | ("draft", "get")
            | ("message", "list" | "get" | "search")
            | ("file", "list")
            | ("person", "search" | "get")
            | ("activity", "list")
            | ("recording", "list")
    )
}

pub async fn ask(noun: &str, verb: &str, asked: &Value) -> Result<Value, Failure> {
    if !supports_offline(noun, verb) {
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
    if !supports_offline(noun, verb) {
        return Err(app_closed());
    }
    let store = Arc::new(Store::open(database).map_err(Failure::internal)?);
    ask_store(store, noun, verb, asked).await
}

pub async fn ask_store(
    store: Arc<Store>,
    noun: &str,
    verb: &str,
    asked: &Value,
) -> Result<Value, Failure> {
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
        Box::pin(async { Ok(Vec::new()) })
    }

    fn message_extras(&self, _message: &MessageRecord, _my_user_id: Option<&str>) -> MessageExtras {
        MessageExtras::default()
    }

    fn reaction_supported(&self, _emoji: &str) -> bool {
        false
    }

    fn image_dimensions(&self, _bytes: &[u8]) -> Option<(u32, u32)> {
        None
    }

    fn rendered_text(&self, body: &str) -> String {
        body.to_owned()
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
        Box::pin(async { Ok(()) })
    }

    fn load_older(&self, _conversation_id: String) -> SourceFuture<'_, ()> {
        Box::pin(async { Ok(()) })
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
    use serde_json::json;

    use super::*;

    #[tokio::test]
    async fn offline_reads_allowed_conversations_from_store() {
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
        let mut policy = mcp::AgentPolicy::default();
        policy.enabled = true;
        policy.chats = mcp::Access::All;
        mcp::save_policy(&store, &policy);

        let answer = ask_store(store.clone(), "conversation", "list", &json!({}))
            .await
            .expect("offline conversation list");
        let items = answer["items"].as_array().unwrap();
        assert_eq!(items.len(), 1);
        assert_eq!(items[0]["id"], "19:chat@thread.v2");

        let denied = ask_store(store, "message", "send", &json!({}))
            .await
            .unwrap_err();
        assert_eq!(denied.code, "invalid_argument");
        assert!(!supports_offline("message", "send"));
        assert!(!supports_offline("call", "get"));
    }
}
