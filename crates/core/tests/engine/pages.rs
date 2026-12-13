use std::sync::Arc;

use chrono::Duration;
use graph::Chat;
use store::Store;
use teams_core::{CoreEvent, SyncConfig, SyncEngine};

use super::common::*;

pub(crate) fn numbered_chats(count: usize) -> Vec<Chat> {
    (0..count)
        .map(|index| {
            chat(
                &format!("19:c{index:03}@thread.v2"),
                Some(&format!("Chat {index:03}")),
                (count - index) as i64,
                0,
                ME,
                false,
            )
        })
        .collect()
}
#[tokio::test]
async fn older_chats_load_page_by_page_until_the_list_ends() {
    let fake = Arc::new(Fake::default());
    *fake.chats.lock().unwrap() = numbered_chats(25);
    let engine = engine_with(
        &fake,
        SyncConfig {
            chat_limit: 10,
            chat_page_size: 5,
            ..SyncConfig::default()
        },
    );
    engine.refresh_sidebar().await.unwrap();
    assert_eq!(engine.sidebar().unwrap().chats.len(), 10);
    assert!(engine.has_older_chats());
    assert!(!engine.is_loading_older_chats());

    let mut loaded = Vec::new();
    while engine.has_older_chats() {
        loaded.push(engine.load_older_chats().await.unwrap());
    }
    assert_eq!(loaded, [5, 5, 5]);
    assert_eq!(engine.sidebar().unwrap().chats.len(), 25);
    assert_eq!(engine.load_older_chats().await.unwrap(), 0);
}
#[tokio::test]
async fn the_older_chat_continuation_survives_a_restart() {
    let fake = Arc::new(Fake::default());
    *fake.chats.lock().unwrap() = numbered_chats(12);
    let store = Arc::new(Store::open_in_memory().unwrap());
    let config = SyncConfig {
        chat_limit: 4,
        chat_page_size: 4,
        ..SyncConfig::default()
    };
    let engine = SyncEngine::with_config(Handle(fake.clone()), store.clone(), config.clone());
    engine.refresh_sidebar().await.unwrap();
    engine.load_older_chats().await.unwrap();
    assert_eq!(store.chat_count().unwrap(), 8);

    let restarted = SyncEngine::with_config(Handle(fake.clone()), store.clone(), config);
    assert!(restarted.has_older_chats());
    assert_eq!(restarted.load_older_chats().await.unwrap(), 4);
    assert!(!restarted.has_older_chats());
    assert_eq!(store.chat_count().unwrap(), 12);
}
#[tokio::test]
async fn a_failed_older_page_drops_the_link_and_the_next_refresh_records_a_fresh_one() {
    let fake = Arc::new(Fake::default());
    *fake.chats.lock().unwrap() = numbered_chats(8);
    let engine = engine_with(
        &fake,
        SyncConfig {
            chat_limit: 4,
            chat_page_size: 4,
            ..SyncConfig::default()
        },
    );
    engine.refresh_sidebar().await.unwrap();
    *fake.chats_fail.lock().unwrap() = true;
    assert!(engine.load_older_chats().await.is_err());
    assert!(!engine.is_loading_older_chats());
    assert!(!engine.has_older_chats());
    assert_eq!(engine.load_older_chats().await.unwrap(), 0);

    *fake.chats_fail.lock().unwrap() = false;
    engine.refresh_sidebar().await.unwrap();
    assert!(engine.has_older_chats());
    assert_eq!(engine.load_older_chats().await.unwrap(), 4);
}
#[tokio::test]
async fn older_pages_use_fresh_chat_states_when_none_were_loaded_yet() {
    let fake = Arc::new(Fake::default());
    *fake.chats.lock().unwrap() = numbered_chats(8);
    fake.hidden_states
        .lock()
        .unwrap()
        .push(("19:c005@thread.v2".to_owned(), true));
    let store = Arc::new(Store::open_in_memory().unwrap());
    store.set_meta("chats_next_link", "chats:4:4").unwrap();
    let engine = SyncEngine::with_config(Handle(fake.clone()), store.clone(), small_pages());

    assert_eq!(engine.load_older_chats().await.unwrap(), 4);
    assert_eq!(store.chat_count().unwrap(), 3);
}
#[tokio::test]
async fn cold_open_then_delta() {
    let fake = Arc::new(Fake::default());
    fake.set_chat_messages(numbered(25));
    let engine = chat_engine(&fake, small_pages()).await;
    let mut events = engine.subscribe();

    assert!(engine.open_conversation(CHAT).unwrap().is_empty());
    let first = engine.fetch_newer(CHAT).await.unwrap();
    assert_eq!(first.added.len(), 10);
    assert!(first.updated.is_empty());
    assert_eq!(
        events.try_recv().unwrap(),
        CoreEvent::MessagesChanged {
            conversation_id: CHAT.to_owned()
        }
    );

    let cached = engine.open_conversation(CHAT).unwrap();
    assert_eq!(cached.len(), 10);
    assert_eq!(cached.first().unwrap().message_id, "m0016");
    assert_eq!(cached.last().unwrap().message_id, "m0025");
    *fake.chat_calls.lock().unwrap() = 0;

    let mut all = numbered(25);
    all.extend((26..=28).map(|index| message(index, i64::from(index), "<p>fresh</p>")));
    all[24] = message(25, 25, "<p>edited</p>");
    fake.set_chat_messages(all);
    let delta = engine.fetch_newer(CHAT).await.unwrap();
    let added: Vec<&str> = delta
        .added
        .iter()
        .map(|record| record.message_id.as_str())
        .collect();
    assert_eq!(added, ["m0026", "m0027", "m0028"]);
    assert_eq!(delta.updated.len(), 1);
    assert_eq!(delta.updated[0].body_html, "<p>edited</p>");
    assert_eq!(*fake.chat_calls.lock().unwrap(), 1);

    while events.try_recv().is_ok() {}
    let unchanged = engine.fetch_newer(CHAT).await.unwrap();
    assert!(unchanged.is_empty());
    assert!(events.try_recv().is_err());
}
#[tokio::test]
async fn catch_up_walks_several_pages_until_the_known_message() {
    let fake = Arc::new(Fake::default());
    fake.set_chat_messages(numbered(5));
    let engine = chat_engine(&fake, small_pages()).await;
    engine.fetch_newer(CHAT).await.unwrap();

    fake.set_chat_messages(numbered(35));
    *fake.chat_calls.lock().unwrap() = 0;
    let delta = engine.fetch_newer(CHAT).await.unwrap();
    assert_eq!(delta.added.len(), 30);
    assert_eq!(*fake.chat_calls.lock().unwrap(), 4);
    assert_eq!(engine.store().message_count(CHAT).unwrap(), 35);
}
#[tokio::test]
async fn load_older_pages_back_to_the_start() {
    let fake = Arc::new(Fake::default());
    fake.set_chat_messages(numbered(25));
    let engine = chat_engine(&fake, small_pages()).await;

    let older = engine.load_older(CHAT).await.unwrap();
    assert_eq!(older.len(), 10);
    assert_eq!(older[0].message_id, "m0006");

    let older = engine.load_older(CHAT).await.unwrap();
    assert_eq!(older.first().unwrap().message_id, "m0001");
    assert_eq!(older.len(), 5);
    assert!(!engine.store().sync_state(CHAT).unwrap().unwrap().has_more);
    assert_eq!(engine.store().message_count(CHAT).unwrap(), 25);

    *fake.chat_calls.lock().unwrap() = 0;
    assert!(engine.load_older(CHAT).await.unwrap().is_empty());
    assert_eq!(*fake.chat_calls.lock().unwrap(), 0);
}
fn hidden_event(minute: u32) -> graph::Message {
    serde_json::from_value(serde_json::json!({
        "id": format!("e{minute:04}"), "messageType": "systemEventMessage",
        "createdDateTime": (base() + Duration::minutes(i64::from(minute))).to_rfc3339(),
        "body": {"contentType": "html", "content": "<systemEventMessage/>"}
    }))
    .unwrap()
}
#[tokio::test]
async fn load_older_walks_past_pages_of_hidden_events() {
    let fake = Arc::new(Fake::default());
    let mut all = numbered(3);
    all.extend((4..=63).map(hidden_event));
    all.extend((64..=73).map(|index| message(index, i64::from(index), "<p>new</p>")));
    fake.set_chat_messages(all);
    let engine = chat_engine(&fake, small_pages()).await;
    engine.fetch_newer(CHAT).await.unwrap();
    *fake.chat_calls.lock().unwrap() = 0;

    assert!(engine.load_older(CHAT).await.unwrap().is_empty());
    assert_eq!(*fake.chat_calls.lock().unwrap(), 5);
    assert!(engine.store().sync_state(CHAT).unwrap().unwrap().has_more);

    let older = engine.load_older(CHAT).await.unwrap();
    let ids: Vec<&str> = older
        .iter()
        .map(|record| record.message_id.as_str())
        .collect();
    assert_eq!(ids, ["m0001", "m0002", "m0003"]);
    assert!(!engine.store().sync_state(CHAT).unwrap().unwrap().has_more);
}
#[tokio::test]
async fn a_failed_older_page_can_be_retried() {
    let fake = Arc::new(Fake::default());
    fake.set_chat_messages(numbered(25));
    let engine = chat_engine(&fake, small_pages()).await;
    engine.fetch_newer(CHAT).await.unwrap();

    *fake.chat_messages_fail.lock().unwrap() = true;
    assert!(engine.load_older(CHAT).await.is_err());
    assert!(engine.store().sync_state(CHAT).unwrap().unwrap().has_more);

    *fake.chat_messages_fail.lock().unwrap() = false;
    let older = engine.load_older(CHAT).await.unwrap();
    assert_eq!(older.first().unwrap().message_id, "m0006");
}
#[tokio::test]
async fn load_window_ingests_found_messages_oldest_first_and_keeps_cursors() {
    let fake = Arc::new(Fake::default());
    let engine = chat_engine(&fake, small_pages()).await;
    fake.set_chat_messages(vec![message(3, 3, "<p>c</p>"), message(1, 1, "<p>a</p>")]);
    *fake.window_answer.lock().unwrap() = Some(chatsvc::MessageWindow {
        message_ids: vec!["m0003".into(), "m0002".into(), "m0001".into()],
        older_cursor: Some("100".into()),
        newer_cursor: None,
    });

    let page = engine.load_window(CHAT, "m0003").await.unwrap();

    let ids: Vec<&str> = page
        .records
        .iter()
        .map(|record| record.message_id.as_str())
        .collect();
    assert_eq!(ids, ["m0001", "m0003"]);
    assert_eq!(page.oldest, Some(base() + Duration::minutes(1)));
    assert_eq!(page.newest, Some(base() + Duration::minutes(3)));
    assert_eq!(page.older_cursor.as_deref(), Some("100"));
    assert_eq!(page.newer_cursor, None);
    assert_eq!(engine.store().message_count(CHAT).unwrap(), 2);
    assert_eq!(
        *fake.window_requests.lock().unwrap(),
        [("m0003".to_owned(), chatsvc::WindowDirection::Bidirectional)]
    );
}
#[tokio::test]
async fn fetch_chat_message_does_not_store_the_message() {
    let fake = Arc::new(Fake::default());
    let engine = chat_engine(&fake, small_pages()).await;
    fake.set_chat_messages(vec![message(7, 7, "<p>pinned</p>")]);

    let record = engine
        .fetch_chat_message(CHAT, "m0007")
        .await
        .unwrap()
        .unwrap();

    assert_eq!(record.message_id, "m0007");
    assert_eq!(engine.store().message_count(CHAT).unwrap(), 0);
}
