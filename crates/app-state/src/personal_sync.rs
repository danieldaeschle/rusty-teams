//! Personal Teams Free sync into the store (ADR 0027 / #169).
//!
//! Uses page-fetch chatsvc/CSA on `teams.live.com`. No Graph SyncEngine.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use chatsvc::personal::{PersonalCookieTransport, fetch_messages, fetch_updates};
use chrono::Utc;
use serde_json::Value;
use session::{Session, SessionConfig, Transport};
use store::{MemberRecord, Store, UNKNOWN_USER_NAME};
use teams_core::native::{
    aggregator_members, graph_chat_from_aggregator, graph_member, graph_message,
};
use teams_core::{CoreEvent, chat_record, message_record};

use crate::backend::{BackendEvent, ConnectionState, EventSender};

const CONNECT_RETRY: Duration = Duration::from_secs(8);
const SYNC_INTERVAL: Duration = Duration::from_secs(8);
const META_USER_ID: &str = "me_user_id";
const META_DISPLAY_NAME: &str = "me_display_name";
const META_TENANT_ID: &str = "me_tenant_id";

/// The signed-in display name recorded by [`remember_me`], for the outbox's personal send
/// (`imdisplayname` on a posted message). Empty when sync has not run yet.
pub(crate) fn my_display_name(store: &Store) -> String {
    store
        .meta(META_DISPLAY_NAME)
        .ok()
        .flatten()
        .unwrap_or_default()
}

pub async fn supervise_personal(
    store: Arc<Store>,
    transport: Arc<dyn Transport>,
    events: EventSender,
) {
    let _ = events.send(BackendEvent::Connection(ConnectionState::Connecting));
    let session = loop {
        match Session::with_transport(transport.clone(), SessionConfig::for_personal()).await {
            Ok(session) => break session,
            Err(error) => {
                let _ = events.send(BackendEvent::Connection(
                    crate::backend::classify_session_error(&error),
                ));
                tokio::time::sleep(CONNECT_RETRY).await;
            }
        }
    };
    // Lets the outbox send through the same page-fetch session once it is connected.
    let _ = events.send(BackendEvent::PersonalSession(session.clone()));
    loop {
        match sync_once(&session, &store, &events).await {
            Ok(()) => {
                let _ = events.send(BackendEvent::Connection(ConnectionState::Online));
                let _ = events.send(BackendEvent::Synced(Utc::now()));
            }
            Err(error) => {
                crate::diagnostics::record(format!("personal sync: {error}"));
                let _ = events.send(BackendEvent::Connection(ConnectionState::Failed(
                    error.to_string().chars().take(120).collect(),
                )));
            }
        }
        tokio::time::sleep(SYNC_INTERVAL).await;
    }
}

async fn sync_once(session: &Session, store: &Store, events: &EventSender) -> chatsvc::Result<()> {
    let transport = PersonalCookieTransport::new(session);
    let updates = fetch_updates(&transport).await?;
    remember_me(store, &updates);
    infer_me_from_chats(store, &updates);
    let my_user_id = store.meta(META_USER_ID).ok().flatten().unwrap_or_default();
    let name_hints = name_hints_from_updates(&updates);

    let chats: Vec<_> = updates
        .get("chats")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|chat| {
            let members = aggregator_members(chat)
                .into_iter()
                .map(|mut member| {
                    if member.name.is_none() {
                        member.name = name_hints.get(&member.user_id).cloned();
                    }
                    graph_member(&member, None)
                })
                .collect();
            let graph = graph_chat_from_aggregator(chat, members)?;
            let mut record = chat_record(&graph, &my_user_id);
            keep_local_read(store, &mut record);
            Some(record)
        })
        .collect();
    // Compare against the store before upsert: after upsert the fingerprint matches and
    // every chat would look unchanged. CSA stays on syncToken=0 until a follow-up token
    // URL is captured; unchanged chats skip the per-chat messages GET.
    let refresh: Vec<_> = chats
        .iter()
        .filter(|chat| chat_needs_messages(store, chat))
        .map(|chat| chat.id.clone())
        .collect();
    if !chats.is_empty() {
        let _ = store.upsert_chats(&chats);
        let _ = events.send(BackendEvent::Core(CoreEvent::SidebarChanged));
    }

    for chat in chats
        .iter()
        .filter(|chat| refresh.iter().any(|id| id == &chat.id))
    {
        let natives = match fetch_messages(&transport, &chat.id).await {
            Ok(messages) => messages,
            Err(error) => {
                log::warn!("personal messages for {}: {error}", chat.id);
                continue;
            }
        };
        let records: Vec<_> = natives
            .iter()
            .filter_map(|native| {
                let graph = graph_message(&chat.id, native)?;
                message_record(&chat.id, &graph)
            })
            .collect();
        if !records.is_empty() {
            let _ = store.upsert_messages(&records);
            let _ = events.send(BackendEvent::Core(CoreEvent::MessagesChanged {
                conversation_id: chat.id.clone(),
            }));
        }
    }

    if enrich_titles_from_messages(store, &my_user_id) {
        let _ = events.send(BackendEvent::Core(CoreEvent::SidebarChanged));
    }
    Ok(())
}

fn remember_me(store: &Store, updates: &Value) {
    if let Some(tenant) = updates
        .pointer("/metadata/tenantId")
        .or_else(|| updates.get("tenantId"))
        .and_then(Value::as_str)
    {
        let _ = store.set_meta(META_TENANT_ID, tenant);
    }
    let Some(users) = updates.get("users").and_then(Value::as_array) else {
        return;
    };
    let me = users
        .iter()
        .find(|user| {
            user.get("isMe").and_then(Value::as_bool) == Some(true)
                || user.get("isCurrentUser").and_then(Value::as_bool) == Some(true)
        })
        .or_else(|| users.first());
    let Some(me) = me else {
        return;
    };
    if let Some(mri) = me
        .get("mri")
        .or_else(|| me.get("id"))
        .and_then(Value::as_str)
    {
        let id = chatsvc::graph_events::user_id(mri);
        if !id.is_empty() {
            let _ = store.set_meta(META_USER_ID, id);
        }
    }
    if let Some(name) = me
        .get("displayName")
        .or_else(|| me.get("friendlyName"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|name| !name.is_empty())
    {
        let _ = store.set_meta(META_DISPLAY_NAME, name);
    }
}

/// Personal CSA often omits `users[]`. A chat flagged `isLastMessageFromMe` still names us.
fn infer_me_from_chats(store: &Store, updates: &Value) {
    if store
        .meta(META_USER_ID)
        .ok()
        .flatten()
        .is_some_and(|id| !id.is_empty())
    {
        return;
    }
    let Some(chats) = updates.get("chats").and_then(Value::as_array) else {
        return;
    };
    for chat in chats {
        if chat.get("isLastMessageFromMe").and_then(Value::as_bool) != Some(true) {
            continue;
        }
        let Some(from) = chat
            .pointer("/lastMessage/from")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|from| !from.is_empty())
        else {
            continue;
        };
        let id = mri_user_id(from);
        if id.is_empty() {
            continue;
        }
        let _ = store.set_meta(META_USER_ID, &id);
        if let Some(name) = chat
            .pointer("/lastMessage/imDisplayName")
            .or_else(|| chat.pointer("/lastMessage/imdisplayname"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|name| !name.is_empty())
        {
            let _ = store.set_meta(META_DISPLAY_NAME, name);
        }
        return;
    }
}

/// CSA members usually have no friendlyName; lastMessage and users still name people.
fn name_hints_from_updates(updates: &Value) -> HashMap<String, String> {
    let mut names = HashMap::new();
    if let Some(users) = updates.get("users").and_then(Value::as_array) {
        for user in users {
            let Some(id) = user
                .get("mri")
                .or_else(|| user.get("id"))
                .and_then(Value::as_str)
                .map(mri_user_id)
                .filter(|id| !id.is_empty())
            else {
                continue;
            };
            if let Some(name) = user
                .get("displayName")
                .or_else(|| user.get("friendlyName"))
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|name| !name.is_empty())
            {
                names.insert(id, name.to_owned());
            }
        }
    }
    if let Some(chats) = updates.get("chats").and_then(Value::as_array) {
        for chat in chats {
            let Some(from) = chat
                .pointer("/lastMessage/from")
                .and_then(Value::as_str)
                .map(mri_user_id)
                .filter(|id| !id.is_empty())
            else {
                continue;
            };
            if let Some(name) = chat
                .pointer("/lastMessage/imDisplayName")
                .or_else(|| chat.pointer("/lastMessage/imdisplayname"))
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|name| !name.is_empty())
            {
                names.entry(from).or_insert_with(|| name.to_owned());
            }
        }
    }
    names
}

fn mri_user_id(mri_or_url: &str) -> String {
    let mri = mri_or_url.rsplit('/').next().unwrap_or(mri_or_url);
    chatsvc::graph_events::user_id(mri).to_owned()
}

/// CSA members ship without names; message `imdisplayname` fills them after the first fetch.
fn enrich_titles_from_messages(store: &Store, my_user_id: &str) -> bool {
    let Ok(chats) = store.recent_chats(500) else {
        return false;
    };
    let mut updated = Vec::new();
    for mut chat in chats {
        let ids: Vec<String> = chat
            .members
            .iter()
            .filter_map(|member| member.user_id.clone())
            .collect();
        let names = store.display_names(&ids).unwrap_or_default();
        let mut members_changed = false;
        for member in &mut chat.members {
            let Some(id) = member.user_id.as_deref() else {
                continue;
            };
            if !is_placeholder_name(&member.display_name) {
                continue;
            }
            if let Some(name) = names.get(id) {
                member.display_name = name.clone();
                members_changed = true;
            }
        }
        let others: Vec<&MemberRecord> = chat
            .members
            .iter()
            .filter(|member| member.user_id.as_deref() != Some(my_user_id))
            .collect();
        let member_summary = others
            .iter()
            .map(|member| member.display_name.as_str())
            .collect::<Vec<_>>()
            .join(", ");
        let retitle = needs_member_title(&chat.title, &chat.kind);
        let title = if retitle {
            if others.is_empty() {
                "(only you)".to_owned()
            } else if others
                .iter()
                .all(|member| is_placeholder_name(&member.display_name))
            {
                // upsert_chats keeps a prior title when the new one is exactly «Unknown User»;
                // clear so display_title falls back to member_summary after filtering «me».
                String::new()
            } else {
                member_summary.clone()
            }
        } else {
            chat.title.clone()
        };
        if !members_changed && title == chat.title && member_summary == chat.member_summary {
            continue;
        }
        chat.title = title;
        chat.member_summary = member_summary;
        updated.push(chat);
    }
    if updated.is_empty() {
        return false;
    }
    store.upsert_chats(&updated).is_ok()
}

fn same_millis(left: Option<chrono::DateTime<Utc>>, right: Option<chrono::DateTime<Utc>>) -> bool {
    left.map(|time| time.timestamp_millis()) == right.map(|time| time.timestamp_millis())
}

/// Personal CSA carries no read viewpoint, so [`chat_record`] falls back to «unread when the
/// last message is not mine» and every viewed chat would flip back on the next pass. A local
/// read marker that already covers the last message keeps the chat read; a newer message
/// moves `last_message_at` past the marker, so the chat goes unread again.
fn keep_local_read(store: &Store, chat: &mut store::ChatRecord) {
    let Ok(Some(stored)) = store.chat(&chat.id) else {
        return;
    };
    let Some(local_read) = stored.last_read_at else {
        return;
    };
    if chat.last_message_at.is_some_and(|at| at > local_read) {
        return;
    }
    chat.unread = false;
    chat.last_read_at = Some(
        chat.last_read_at
            .map_or(local_read, |server| server.max(local_read)),
    );
}

/// True when this chat has no stored copy, its last-message fingerprint changed, or the
/// store has the chat row but no messages yet.
fn chat_needs_messages(store: &Store, incoming: &store::ChatRecord) -> bool {
    let Some(stored) = store.chat(&incoming.id).ok().flatten() else {
        return true;
    };
    if stored.last_message_preview != incoming.last_message_preview
        || stored.last_message_deleted != incoming.last_message_deleted
        || !same_millis(stored.last_message_at, incoming.last_message_at)
    {
        return true;
    }
    store
        .messages(&incoming.id, None, 1)
        .map(|rows| rows.is_empty())
        .unwrap_or(true)
}

fn is_placeholder_name(name: &str) -> bool {
    name.is_empty() || name == "?" || name == UNKNOWN_USER_NAME
}

fn needs_member_title(title: &str, kind: &str) -> bool {
    kind.eq_ignore_ascii_case("oneOnOne")
        || title == UNKNOWN_USER_NAME
        || title == "(only you)"
        || title.split(", ").any(|part| part == UNKNOWN_USER_NAME)
}

#[cfg(test)]
mod tests {
    use serde_json::json;
    use store::{ChatRecord, MemberRecord, MessageRecord};

    use super::*;

    #[test]
    fn remember_me_reads_users_array() {
        let store = Store::open_in_memory().unwrap();
        remember_me(
            &store,
            &json!({
                "users": [{
                    "mri": "8:live:example",
                    "displayName": "Example",
                    "isMe": true
                }],
                "metadata": { "tenantId": "9188040d-6c67-4c5b-b112-36a304b66dad" }
            }),
        );
        assert_eq!(
            store.meta(META_USER_ID).unwrap().as_deref(),
            Some("example")
        );
        assert_eq!(
            store.meta(META_DISPLAY_NAME).unwrap().as_deref(),
            Some("Example")
        );
    }

    #[test]
    fn infer_me_from_last_message_from_me() {
        let store = Store::open_in_memory().unwrap();
        infer_me_from_chats(
            &store,
            &json!({
                "chats": [{
                    "isLastMessageFromMe": true,
                    "lastMessage": {
                        "from": "8:live:joe_10690",
                        "imDisplayName": "Joe Mild"
                    }
                }]
            }),
        );
        assert_eq!(
            store.meta(META_USER_ID).unwrap().as_deref(),
            Some("joe_10690")
        );
        assert_eq!(
            store.meta(META_DISPLAY_NAME).unwrap().as_deref(),
            Some("Joe Mild")
        );
    }

    #[test]
    fn enrich_retitles_one_on_one_from_message_names() {
        let store = Store::open_in_memory().unwrap();
        let _ = store.set_meta(META_USER_ID, "joe_10690");
        store
            .upsert_chats(&[ChatRecord {
                id: "19:uni01_example@thread.v2".into(),
                kind: "oneOnOne".into(),
                title: "Unknown User, Unknown User".into(),
                member_summary: "Unknown User, Unknown User".into(),
                members: vec![
                    MemberRecord {
                        user_id: Some("joe_10690".into()),
                        display_name: UNKNOWN_USER_NAME.into(),
                    },
                    MemberRecord {
                        user_id: Some("peer".into()),
                        display_name: UNKNOWN_USER_NAME.into(),
                    },
                ],
                ..ChatRecord::default()
            }])
            .unwrap();
        store
            .upsert_messages(&[MessageRecord {
                conversation_id: "19:uni01_example@thread.v2".into(),
                message_id: "1".into(),
                sender_id: Some("peer".into()),
                sender_name: Some("Ada Example".into()),
                body_html: "<p>hi</p>".into(),
                created_at: Utc::now(),
                ..MessageRecord::default()
            }])
            .unwrap();
        assert!(enrich_titles_from_messages(&store, "joe_10690"));
        let chat = store.chat("19:uni01_example@thread.v2").unwrap().unwrap();
        assert_eq!(chat.title, "Ada Example");
        assert_eq!(chat.member_summary, "Ada Example");
    }

    #[test]
    fn a_viewed_chat_stays_read_until_a_newer_message_arrives() {
        let store = Store::open_in_memory().unwrap();
        let last_message_at = Utc::now();
        let chat = ChatRecord {
            id: "19:viewed@thread.v2".into(),
            last_message_at: Some(last_message_at),
            ..ChatRecord::default()
        };
        store.upsert_chats(&[chat.clone()]).unwrap();

        // CSA has no viewpoint, so the mapper calls a chat with an incoming last message unread.
        let mut incoming = ChatRecord {
            id: chat.id.clone(),
            last_message_at: Some(last_message_at),
            unread: true,
            ..ChatRecord::default()
        };
        keep_local_read(&store, &mut incoming);
        assert!(incoming.unread, "nothing read yet");

        store
            .mark_chat_read(&chat.id, last_message_at + chrono::Duration::seconds(5))
            .unwrap();
        keep_local_read(&store, &mut incoming);
        assert!(!incoming.unread, "a local read covers the last message");

        let mut newer = incoming.clone();
        newer.last_message_at = Some(last_message_at + chrono::Duration::seconds(30));
        newer.unread = true;
        keep_local_read(&store, &mut newer);
        assert!(newer.unread, "a newer message is unread again");
    }

    #[test]
    fn unchanged_chat_with_messages_skips_a_refetch() {
        let store = Store::open_in_memory().unwrap();
        let chat = ChatRecord {
            id: "19:steady@thread.v2".into(),
            last_message_at: Some(Utc::now()),
            last_message_preview: Some("hi".into()),
            ..ChatRecord::default()
        };
        store.upsert_chats(&[chat.clone()]).unwrap();
        assert!(chat_needs_messages(&store, &chat));
        store
            .upsert_messages(&[MessageRecord {
                conversation_id: chat.id.clone(),
                message_id: "1".into(),
                body_html: "<p>hi</p>".into(),
                created_at: Utc::now(),
                ..MessageRecord::default()
            }])
            .unwrap();
        assert!(!chat_needs_messages(&store, &chat));
        let mut newer = chat.clone();
        newer.last_message_preview = Some("later".into());
        assert!(chat_needs_messages(&store, &newer));
    }
}
