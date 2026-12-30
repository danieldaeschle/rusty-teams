//! Offline cache reads when Rusty Teams is closed (#1236 step 11).

use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use serde_json::Value;
use store::{MessageRecord, Store};
use tokio::sync::mpsc;

use mcp::{
    AgentHub, EncodedImage, MessageExtras, PresenceInfo, SourceError, SourceFuture, TeamsSource,
};

use crate::client::app_closed;
use crate::failure::Failure;

static ANSWERED: AtomicBool = AtomicBool::new(false);

/// Whether something printed came from the store of the closed app.
pub fn answered() -> bool {
    ANSWERED.load(Ordering::Relaxed)
}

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
                && !asked["scheduled"].as_bool().unwrap_or(false)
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
    let Some(store) = Store::open_read_only(database).map_err(Failure::internal)? else {
        return Err(Failure::new(
            "app_closed",
            "Rusty Teams was updated. Start it once, then the command can read what it stored",
        ));
    };
    let mut answer = ask_store(Arc::new(store), noun, verb, asked).await?;
    if !ANSWERED.swap(true, Ordering::Relaxed) {
        eprintln!("Rusty Teams is closed. This is what it stored last, without anything newer");
    }
    if let Some(answer) = answer.as_object_mut() {
        answer.insert("offline".to_owned(), Value::Bool(true));
    }
    Ok(answer)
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
    // Nothing will be read here, so nobody has to wait for it.
    hub.set_chat_list_read(true);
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
        mcp::extras::message_extras_with_names(&self.store, record, my_user_id)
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

    fn loads_older(&self) -> bool {
        false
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
        mcp::save_policy(&store, &policy).unwrap();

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
            ("message", "list", json!({"scheduled": true})),
            ("member", "list", json!({"presence": true})),
            ("call", "get", json!({})),
        ] {
            let denied = ask_store(store.clone(), noun, verb, &body)
                .await
                .unwrap_err();
            assert_eq!(denied.code, "app_closed", "{noun} {verb}");
        }
    }

    /// A file as the app leaves it: 150 messages stored, and more of them at Teams.
    fn database(folder: &Path, policy: mcp::AgentPolicy) -> std::path::PathBuf {
        let path = folder.join("teams.db");
        let store = Store::open(&path).unwrap();
        let chat = |id: &str| store::ChatRecord {
            id: id.to_owned(),
            kind: "group".to_owned(),
            title: id.to_owned(),
            ..Default::default()
        };
        store
            .upsert_chats(&[chat("19:open@thread.v2"), chat("19:closed@thread.v2")])
            .unwrap();
        let start = Utc::now() - chrono::Duration::hours(5);
        let messages: Vec<_> = (0..150)
            .map(|index| MessageRecord {
                conversation_id: "19:open@thread.v2".to_owned(),
                message_id: (1_700_000_000_000_i64 + index).to_string(),
                sender_id: Some("user-ada".to_owned()),
                sender_name: Some("Ada".to_owned()),
                created_at: start + chrono::Duration::minutes(index),
                body_html: format!("<p>{index}</p>"),
                ..Default::default()
            })
            .collect();
        store.upsert_messages(&messages).unwrap();
        mcp::save_policy(&store, &policy).unwrap();
        path
    }

    fn policy(chats: mcp::Access) -> mcp::AgentPolicy {
        mcp::AgentPolicy {
            enabled: true,
            chats,
            ..Default::default()
        }
    }

    #[tokio::test]
    async fn everything_stored_is_read_to_its_end_and_marked() {
        let folder = tempfile::tempdir().unwrap();
        let path = database(folder.path(), policy(mcp::Access::All));
        let mut read = 0;
        let mut cursor = Value::Null;
        for _ in 0..10 {
            let asked = json!({
                "conversation": "19:open@thread.v2", "limit": 50, "cursor": cursor,
            });
            let page = ask_database(&path, "message", "list", &asked)
                .await
                .unwrap();
            assert_eq!(page["offline"], true);
            read += page["items"].as_array().unwrap().len();
            cursor = page["next_cursor"].clone();
            if cursor.is_null() {
                break;
            }
        }
        assert_eq!((read, cursor), (150, Value::Null));
        assert!(answered());
    }

    #[tokio::test]
    async fn the_choices_in_the_settings_hold_without_the_app_too() {
        let folder = tempfile::tempdir().unwrap();
        let only = mcp::Access::Selected(["19:open@thread.v2".to_owned()].into());
        let path = database(folder.path(), policy(only));
        let read = |id: &str| json!({"conversation": id});
        let ask = |asked: Value| {
            let path = path.clone();
            async move { ask_database(&path, "message", "list", &asked).await }
        };
        assert!(ask(read("19:open@thread.v2")).await.is_ok());
        assert_eq!(
            ask(read("19:closed@thread.v2")).await.unwrap_err().code,
            "not_found"
        );
        let chats = ask_database(&path, "conversation", "list", &json!({}))
            .await
            .unwrap();
        assert_eq!(chats["items"].as_array().unwrap().len(), 1);

        let off = tempfile::tempdir().unwrap();
        let path = database(off.path(), mcp::AgentPolicy::default());
        let refused = ask_database(&path, "conversation", "list", &json!({})).await;
        assert_eq!(refused.unwrap_err().code, "access_off");
    }
}
