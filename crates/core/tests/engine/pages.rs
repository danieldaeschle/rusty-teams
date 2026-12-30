use std::sync::Arc;

use chrono::Duration;
use graph::Chat;
use store::Store;
use teams_core::{CoreEvent, SyncConfig, SyncEngine};

use super::common::*;

const MAX_EMPTY_OLDER_PAGES: usize = 5;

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
#[tokio::test]
async fn load_older_follows_the_stored_older_page_link() {
    let fake = Arc::new(Fake::default());
    fake.set_chat_messages(numbered(25));
    let engine = chat_engine(&fake, small_pages()).await;
    engine.fetch_newer(CHAT).await.unwrap();
    let state = engine.store().sync_state(CHAT).unwrap().unwrap();
    let link = format!(
        "{CHAT_LINK_PREFIX}{}",
        (base() + Duration::minutes(16)).to_rfc3339()
    );
    assert_eq!(state.older_cursor.as_deref(), Some(link.as_str()));
    assert!(state.has_more);

    let older = engine.load_older(CHAT).await.unwrap();
    assert_eq!(older.first().unwrap().message_id, "m0006");
    assert_eq!(fake.chat_links.lock().unwrap().last(), Some(&Some(link)));
    let state = engine.store().sync_state(CHAT).unwrap().unwrap();
    assert!(state.older_cursor.unwrap().starts_with(CHAT_LINK_PREFIX));
}
#[tokio::test]
async fn a_page_without_an_older_link_ends_the_history() {
    let fake = Arc::new(Fake::default());
    fake.set_chat_messages(numbered(5));
    let engine = chat_engine(&fake, small_pages()).await;
    engine.fetch_newer(CHAT).await.unwrap();
    let state = engine.store().sync_state(CHAT).unwrap().unwrap();
    assert!(!state.has_more);
    assert_eq!(state.older_cursor, None);

    *fake.chat_calls.lock().unwrap() = 0;
    assert!(engine.load_older(CHAT).await.unwrap().is_empty());
    assert_eq!(*fake.chat_calls.lock().unwrap(), 0);
}
#[tokio::test]
async fn a_chat_stored_without_a_link_walks_from_the_newest_page_to_its_oldest_message() {
    let fake = Arc::new(Fake::default());
    fake.set_chat_messages(numbered(25));
    let engine = chat_engine(&fake, small_pages()).await;
    engine.fetch_newer(CHAT).await.unwrap();
    let state = engine.store().sync_state(CHAT).unwrap().unwrap();
    engine
        .store()
        .set_sync_state(
            CHAT,
            &store::SyncState {
                older_cursor: None,
                has_more: true,
                ..state
            },
        )
        .unwrap();
    fake.chat_links.lock().unwrap().clear();

    let older = engine.load_older(CHAT).await.unwrap();
    let ids: Vec<&str> = older
        .iter()
        .map(|record| record.message_id.as_str())
        .collect();
    assert_eq!(ids.first(), Some(&"m0006"));
    assert_eq!(ids.len(), 10);
    let links = fake.chat_links.lock().unwrap().clone();
    assert_eq!(links.len(), 2);
    assert_eq!(links[0], None);
    let state = engine.store().sync_state(CHAT).unwrap().unwrap();
    assert!(state.has_more);
    assert!(state.older_cursor.is_some());
    assert_eq!(state.oldest_loaded, Some(base() + Duration::minutes(6)));
}
#[tokio::test]
async fn an_edited_old_message_keeps_its_newest_version_and_does_not_move_the_boundary() {
    let fake = Arc::new(Fake::default());
    let engine = chat_engine(&fake, small_pages()).await;
    fake.chat_pages
        .lock()
        .unwrap()
        .push_back(teams_core::RemotePage {
            items: vec![message(20, 20, "<p>new</p>"), message(3, 3, "<p>v1</p>")],
            next_link: Some("link-2".into()),
            older_unfollowed: false,
            oldest_at: Some(base() + Duration::minutes(20)),
        });
    engine.fetch_newer(CHAT).await.unwrap();
    let state = engine.store().sync_state(CHAT).unwrap().unwrap();
    assert_eq!(state.oldest_loaded, Some(base() + Duration::minutes(20)));
    assert_eq!(state.older_cursor.as_deref(), Some("link-2"));

    // The catch-up lists the newest change first: the second edit, then the old version again.
    fake.chat_links.lock().unwrap().clear();
    fake.chat_pages.lock().unwrap().extend([
        teams_core::RemotePage {
            items: vec![message(21, 21, "<p>newer</p>"), message(3, 3, "<p>v2</p>")],
            next_link: Some("link-3".into()),
            older_unfollowed: false,
            oldest_at: Some(base() + Duration::minutes(21)),
        },
        teams_core::RemotePage {
            items: vec![message(3, 3, "<p>v1</p>"), message(20, 20, "<p>new</p>")],
            next_link: Some("link-4".into()),
            older_unfollowed: false,
            oldest_at: Some(base() + Duration::minutes(19)),
        },
    ]);
    let delta = engine.fetch_newer(CHAT).await.unwrap();
    assert_eq!(delta.added.len(), 1);
    let stored = engine.open_conversation(CHAT).unwrap();
    let edited = stored
        .iter()
        .find(|record| record.message_id == "m0003")
        .unwrap();
    assert_eq!(edited.body_html, "<p>v2</p>");
    let state = engine.store().sync_state(CHAT).unwrap().unwrap();
    assert_eq!(state.oldest_loaded, Some(base() + Duration::minutes(20)));
    assert_eq!(state.older_cursor.as_deref(), Some("link-2"));
    assert_eq!(
        *fake.chat_links.lock().unwrap(),
        [None, Some("link-3".to_owned())]
    );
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
fn chat_page(
    items: Vec<graph::Message>,
    next_link: Option<&str>,
    oldest_minute: Option<i64>,
) -> teams_core::RemotePage {
    teams_core::RemotePage {
        items,
        next_link: next_link.map(str::to_owned),
        older_unfollowed: false,
        oldest_at: oldest_minute.map(|minute| base() + Duration::minutes(minute)),
    }
}
fn edited(id: u32, minute: i64, edit_minute: i64, body: &str) -> graph::Message {
    let mut message = message(id, minute, body);
    message.last_edited_date_time = Some(base() + Duration::minutes(edit_minute));
    message
}
fn stored_body(engine: &SyncEngine<Handle>, message_id: &str) -> String {
    engine
        .store()
        .messages_by_id(CHAT, &[message_id.to_owned()])
        .unwrap()[message_id]
        .body_html
        .clone()
}
#[tokio::test]
async fn an_older_link_the_client_does_not_follow_keeps_the_history_open_without_spinning() {
    let fake = Arc::new(Fake::default());
    let engine = chat_engine(&fake, small_pages()).await;
    let unfollowed = teams_core::RemotePage {
        older_unfollowed: true,
        ..chat_page(vec![message(20, 20, "<p>new</p>")], None, Some(20))
    };
    fake.chat_pages
        .lock()
        .unwrap()
        .extend([unfollowed.clone(), unfollowed]);
    engine.fetch_newer(CHAT).await.unwrap();
    let state = engine.store().sync_state(CHAT).unwrap().unwrap();
    assert!(state.has_more);
    assert_eq!(state.older_cursor, None);

    fake.chat_links.lock().unwrap().clear();
    assert!(engine.load_older(CHAT).await.unwrap().is_empty());
    // One walk from the newest page; nothing moved, so the load stops instead of rereading it.
    assert_eq!(*fake.chat_links.lock().unwrap(), [None]);
    assert!(engine.store().sync_state(CHAT).unwrap().unwrap().has_more);
}
#[tokio::test]
async fn an_older_link_cycle_ends_the_load() {
    let fake = Arc::new(Fake::default());
    let engine = chat_engine(&fake, small_pages()).await;
    fake.chat_pages.lock().unwrap().extend([
        chat_page(
            vec![message(20, 20, "<p>new</p>")],
            Some("link-a"),
            Some(20),
        ),
        // Empty pages with a link are not the end, but a link back to one read is a cycle.
        chat_page(Vec::new(), Some("link-b"), None),
        chat_page(Vec::new(), Some("link-a"), None),
    ]);
    engine.fetch_newer(CHAT).await.unwrap();
    fake.chat_links.lock().unwrap().clear();

    assert!(engine.load_older(CHAT).await.unwrap().is_empty());
    assert_eq!(
        *fake.chat_links.lock().unwrap(),
        [Some("link-a".to_owned()), Some("link-b".to_owned())]
    );
    let state = engine.store().sync_state(CHAT).unwrap().unwrap();
    assert!(!state.has_more);
    assert_eq!(state.older_cursor, None);
}
#[tokio::test]
async fn an_older_page_keeps_a_newer_stored_version_and_returns_a_message_at_the_boundary() {
    let fake = Arc::new(Fake::default());
    let engine = chat_engine(&fake, small_pages()).await;
    fake.chat_pages.lock().unwrap().extend([
        chat_page(
            vec![message(20, 20, "<p>new</p>"), edited(3, 3, 25, "<p>v2</p>")],
            Some("link-a"),
            Some(20),
        ),
        chat_page(
            vec![
                message(19, 20, "<p>same minute</p>"),
                message(3, 3, "<p>v1</p>"),
            ],
            None,
            Some(3),
        ),
    ]);
    engine.fetch_newer(CHAT).await.unwrap();

    let older = engine.load_older(CHAT).await.unwrap();
    let ids: Vec<&str> = older
        .iter()
        .map(|record| record.message_id.as_str())
        .collect();
    // m0003 was stored before (the view shows it already) and keeps its newer version.
    assert_eq!(ids, ["m0019"]);
    assert_eq!(stored_body(&engine, "m0003"), "<p>v2</p>");
}
#[tokio::test]
async fn a_walk_without_a_stored_link_stores_the_pages_it_walks_past() {
    let fake = Arc::new(Fake::default());
    let engine = chat_engine(&fake, small_pages()).await;
    fake.chat_pages.lock().unwrap().push_back(chat_page(
        vec![message(20, 20, "<p>new</p>")],
        Some("link-a"),
        Some(20),
    ));
    engine.fetch_newer(CHAT).await.unwrap();
    let state = engine.store().sync_state(CHAT).unwrap().unwrap();
    engine
        .store()
        .set_sync_state(
            CHAT,
            &store::SyncState {
                older_cursor: None,
                ..state
            },
        )
        .unwrap();

    // The newest page lists an old message edited since; the walk passes it on the way back.
    fake.chat_pages.lock().unwrap().extend([
        chat_page(
            vec![
                edited(3, 3, 25, "<p>edited</p>"),
                message(20, 20, "<p>new</p>"),
            ],
            Some("link-b"),
            Some(20),
        ),
        chat_page(vec![message(10, 10, "<p>old</p>")], None, Some(10)),
    ]);
    let older = engine.load_older(CHAT).await.unwrap();
    let ids: Vec<&str> = older
        .iter()
        .map(|record| record.message_id.as_str())
        .collect();
    assert_eq!(ids, ["m0003", "m0010"]);
    assert_eq!(stored_body(&engine, "m0003"), "<p>edited</p>");
}
#[tokio::test]
async fn an_expired_older_link_is_dropped_and_the_history_walks_from_the_newest_page() {
    let fake = Arc::new(Fake::default());
    fake.set_chat_messages(numbered(25));
    let engine = chat_engine(&fake, small_pages()).await;
    engine.fetch_newer(CHAT).await.unwrap();
    let link = engine
        .store()
        .sync_state(CHAT)
        .unwrap()
        .unwrap()
        .older_cursor
        .unwrap();
    *fake.expired_chat_link.lock().unwrap() = Some(link.clone());
    fake.chat_links.lock().unwrap().clear();

    let older = engine.load_older(CHAT).await.unwrap();
    assert_eq!(older.first().unwrap().message_id, "m0006");
    assert_eq!(older.len(), 10);
    // The link refused, then a walk from the newest page, which hands out a fresh link.
    assert_eq!(
        *fake.chat_links.lock().unwrap(),
        [Some(link.clone()), None, Some(link)]
    );
    let state = engine.store().sync_state(CHAT).unwrap().unwrap();
    assert!(state.has_more);
    assert!(state.older_cursor.is_some());
}
#[tokio::test]
async fn a_failure_that_is_not_a_client_error_keeps_the_older_link() {
    let fake = Arc::new(Fake::default());
    fake.set_chat_messages(numbered(25));
    let engine = chat_engine(&fake, small_pages()).await;
    engine.fetch_newer(CHAT).await.unwrap();
    let state = engine.store().sync_state(CHAT).unwrap().unwrap();
    *fake.expired_chat_link.lock().unwrap() = state.older_cursor.clone();
    // A failure that is not a client error keeps the link.
    *fake.chat_messages_fail.lock().unwrap() = true;
    assert!(engine.load_older(CHAT).await.is_err());
    assert_eq!(
        engine
            .store()
            .sync_state(CHAT)
            .unwrap()
            .unwrap()
            .older_cursor,
        state.older_cursor
    );
    *fake.chat_messages_fail.lock().unwrap() = false;
    assert_eq!(engine.load_older(CHAT).await.unwrap().len(), 10);
}
#[tokio::test]
async fn a_cycle_longer_than_one_load_ends_on_a_later_scroll() {
    let fake = Arc::new(Fake::default());
    let engine = chat_engine(&fake, small_pages()).await;
    fake.chat_pages.lock().unwrap().push_back(chat_page(
        vec![message(20, 20, "<p>new</p>")],
        Some("link-0"),
        Some(20),
    ));
    engine.fetch_newer(CHAT).await.unwrap();
    // Seven empty pages, the last one linking back to the first: longer than one load walks.
    let cycle =
        |index: usize| chat_page(Vec::new(), Some(&format!("link-{}", (index + 1) % 7)), None);
    fake.chat_pages.lock().unwrap().extend((0..14).map(cycle));
    fake.chat_links.lock().unwrap().clear();

    assert!(engine.load_older(CHAT).await.unwrap().is_empty());
    assert_eq!(fake.chat_links.lock().unwrap().len(), MAX_EMPTY_OLDER_PAGES);
    assert!(engine.store().sync_state(CHAT).unwrap().unwrap().has_more);

    // The next scroll reads the two pages left and stops at the link back to link-0.
    assert!(engine.load_older(CHAT).await.unwrap().is_empty());
    let links = fake.chat_links.lock().unwrap().clone();
    assert_eq!(links.len(), 7);
    assert_eq!(links.last(), Some(&Some("link-6".to_owned())));
    let state = engine.store().sync_state(CHAT).unwrap().unwrap();
    assert!(!state.has_more);
    assert_eq!(state.older_cursor, None);
    assert!(engine.load_older(CHAT).await.unwrap().is_empty());
    assert_eq!(fake.chat_links.lock().unwrap().len(), 7);
}
#[tokio::test]
async fn an_older_page_returns_only_the_messages_it_added() {
    let fake = Arc::new(Fake::default());
    let engine = chat_engine(&fake, small_pages()).await;
    fake.chat_pages.lock().unwrap().push_back(chat_page(
        vec![
            message(20, 20, "<p>new</p>"),
            edited(5, 5, 21, "<p>edited</p>"),
        ],
        Some("link-a"),
        Some(20),
    ));
    engine.fetch_newer(CHAT).await.unwrap();
    assert_eq!(engine.store().message_count(CHAT).unwrap(), 2);

    // m0005 was stored by the catch-up; the older page lists it again with m0010.
    fake.chat_pages.lock().unwrap().push_back(chat_page(
        vec![
            message(10, 10, "<p>old</p>"),
            edited(5, 5, 21, "<p>edited</p>"),
        ],
        None,
        Some(5),
    ));
    let older = engine.load_older(CHAT).await.unwrap();
    let ids: Vec<&str> = older
        .iter()
        .map(|record| record.message_id.as_str())
        .collect();
    assert_eq!(ids, ["m0010"]);
    assert_eq!(engine.store().message_count(CHAT).unwrap(), 3);
}
#[tokio::test]
async fn a_walk_reaching_its_page_cap_stores_the_link_to_go_on_from() {
    let fake = Arc::new(Fake::default());
    fake.set_chat_messages(numbered(150));
    let engine = chat_engine(&fake, small_pages()).await;
    // State from before chats kept the link: loaded back to minute 6, no link.
    let loaded: Vec<store::MessageRecord> = (6..=150)
        .map(|minute| store::MessageRecord {
            conversation_id: CHAT.into(),
            message_id: format!("m{minute:04}"),
            created_at: base() + Duration::minutes(minute),
            body_html: format!("<p>n{minute}</p>"),
            ..Default::default()
        })
        .collect();
    engine.store().upsert_messages(&loaded).unwrap();
    engine
        .store()
        .set_sync_state(
            CHAT,
            &store::SyncState {
                newest_seen: Some(base() + Duration::minutes(150)),
                oldest_loaded: Some(base() + Duration::minutes(6)),
                has_more: true,
                older_cursor: None,
                delta_link: None,
            },
        )
        .unwrap();
    fake.chat_links.lock().unwrap().clear();

    // Ten pages walked from the newest (minutes 150 down to 51) do not reach minute 6.
    assert!(engine.load_older(CHAT).await.unwrap().is_empty());
    let links = fake.chat_links.lock().unwrap().clone();
    assert_eq!(links[0], None);
    assert_eq!(links.len(), 10 + MAX_EMPTY_OLDER_PAGES - 1);
    let state = engine.store().sync_state(CHAT).unwrap().unwrap();
    assert!(state.has_more);
    assert_eq!(
        state.older_cursor,
        Some(format!(
            "{CHAT_LINK_PREFIX}{}",
            (base() + Duration::minutes(11)).to_rfc3339()
        ))
    );

    // The next load goes on from the stored link instead of walking again.
    fake.chat_links.lock().unwrap().clear();
    let older = engine.load_older(CHAT).await.unwrap();
    assert_eq!(fake.chat_links.lock().unwrap().len(), 1);
    let ids: Vec<&str> = older
        .iter()
        .map(|record| record.message_id.as_str())
        .collect();
    let expected: Vec<String> = (1..=5).map(|minute| format!("m{minute:04}")).collect();
    assert_eq!(ids, expected);
    assert!(!engine.store().sync_state(CHAT).unwrap().unwrap().has_more);
}
fn ids_of(records: &[store::MessageRecord]) -> Vec<&str> {
    records
        .iter()
        .map(|record| record.message_id.as_str())
        .collect()
}
fn shown(engine: &SyncEngine<Handle>) -> Vec<String> {
    let state = engine.store().sync_state(CHAT).unwrap().unwrap();
    let records = engine.store().messages(CHAT, None, 100).unwrap();
    let mut ids: Vec<String> = teams_core::without_islands(records, state.oldest_loaded)
        .into_iter()
        .map(|record| record.message_id)
        .collect();
    ids.sort();
    ids
}
#[tokio::test]
async fn an_old_message_edited_recently_stays_in_view_and_older_paging_goes_on() {
    let fake = Arc::new(Fake::default());
    let engine = chat_engine(&fake, small_pages()).await;
    fake.chat_pages.lock().unwrap().extend([
        // The list is ordered by last change: m0003, edited at minute 25, is on the newest page.
        chat_page(
            vec![
                message(20, 20, "<p>new</p>"),
                edited(3, 3, 25, "<p>edited</p>"),
            ],
            Some("link-a"),
            Some(20),
        ),
        chat_page(
            vec![message(15, 15, "<p>mid</p>"), message(10, 10, "<p>old</p>")],
            Some("link-b"),
            Some(10),
        ),
        chat_page(vec![message(2, 2, "<p>first</p>")], None, Some(2)),
    ]);
    engine.fetch_newer(CHAT).await.unwrap();
    let state = engine.store().sync_state(CHAT).unwrap().unwrap();
    // The boundary stays at the page's oldest change; the edit keeps m0003 in view.
    assert_eq!(state.oldest_loaded, Some(base() + Duration::minutes(20)));
    assert_eq!(state.older_cursor.as_deref(), Some("link-a"));
    assert_eq!(shown(&engine), ["m0003", "m0020"]);

    // Older pages still follow the link; the messages between are new to the view.
    let older = engine.load_older(CHAT).await.unwrap();
    assert_eq!(ids_of(&older), ["m0010", "m0015"]);
    let state = engine.store().sync_state(CHAT).unwrap().unwrap();
    assert_eq!(state.older_cursor.as_deref(), Some("link-b"));
    assert!(state.has_more);
    assert_eq!(state.oldest_loaded, Some(base() + Duration::minutes(10)));
    assert_eq!(shown(&engine), ["m0003", "m0010", "m0015", "m0020"]);

    let older = engine.load_older(CHAT).await.unwrap();
    assert_eq!(ids_of(&older), ["m0002"]);
    let state = engine.store().sync_state(CHAT).unwrap().unwrap();
    assert!(!state.has_more);
    assert_eq!(state.oldest_loaded, Some(base() + Duration::minutes(2)));
    assert_eq!(shown(&engine).len(), 5);
    assert_eq!(stored_body(&engine, "m0003"), "<p>edited</p>");
}
#[tokio::test]
async fn the_catch_up_follows_an_empty_page_with_a_link() {
    let fake = Arc::new(Fake::default());
    let engine = chat_engine(&fake, small_pages()).await;
    fake.chat_pages.lock().unwrap().push_back(chat_page(
        vec![message(10, 10, "<p>known</p>")],
        Some("link-0"),
        Some(10),
    ));
    engine.fetch_newer(CHAT).await.unwrap();

    fake.chat_links.lock().unwrap().clear();
    fake.chat_pages.lock().unwrap().extend([
        chat_page(
            vec![message(20, 20, "<p>new</p>")],
            Some("link-a"),
            Some(20),
        ),
        // No boundary on an empty page: not the known message, so the catch-up goes on.
        chat_page(Vec::new(), Some("link-b"), None),
        chat_page(
            vec![
                message(11, 11, "<p>gap</p>"),
                message(10, 10, "<p>known</p>"),
            ],
            Some("link-c"),
            Some(10),
        ),
    ]);
    let delta = engine.fetch_newer(CHAT).await.unwrap();
    assert_eq!(ids_of(&delta.added), ["m0011", "m0020"]);
    assert_eq!(
        *fake.chat_links.lock().unwrap(),
        [None, Some("link-a".to_owned()), Some("link-b".to_owned())]
    );
    let state = engine.store().sync_state(CHAT).unwrap().unwrap();
    assert_eq!(state.older_cursor.as_deref(), Some("link-0"));
}
#[tokio::test]
async fn a_catch_up_ending_on_a_cycle_keeps_the_gap_open() {
    let fake = Arc::new(Fake::default());
    let engine = chat_engine(&fake, small_pages()).await;
    fake.chat_pages.lock().unwrap().push_back(chat_page(
        vec![message(10, 10, "<p>known</p>")],
        Some("link-0"),
        Some(10),
    ));
    engine.fetch_newer(CHAT).await.unwrap();

    fake.chat_pages.lock().unwrap().extend([
        chat_page(
            vec![message(20, 20, "<p>new</p>")],
            Some("link-a"),
            Some(20),
        ),
        chat_page(Vec::new(), Some("link-b"), None),
        chat_page(Vec::new(), Some("link-a"), None),
    ]);
    engine.fetch_newer(CHAT).await.unwrap();
    // The walk never got back to minute 10: the history stays open from the newest page.
    let state = engine.store().sync_state(CHAT).unwrap().unwrap();
    assert!(state.has_more);
    assert_eq!(state.older_cursor, None);
    assert_eq!(state.oldest_loaded, Some(base() + Duration::minutes(20)));

    fake.chat_links.lock().unwrap().clear();
    fake.chat_pages.lock().unwrap().extend([
        chat_page(
            vec![message(20, 20, "<p>new</p>")],
            Some("link-a"),
            Some(20),
        ),
        chat_page(
            vec![message(15, 15, "<p>gap</p>"), message(11, 11, "<p>gap</p>")],
            None,
            Some(11),
        ),
    ]);
    let older = engine.load_older(CHAT).await.unwrap();
    assert_eq!(ids_of(&older), ["m0011", "m0015"]);
    assert_eq!(
        *fake.chat_links.lock().unwrap(),
        [None, Some("link-a".to_owned())]
    );
}
#[tokio::test]
async fn a_service_refusing_every_older_link_drops_one_and_then_answers_an_error() {
    let fake = Arc::new(Fake::default());
    fake.set_chat_messages(numbered(25));
    let engine = chat_engine(&fake, small_pages()).await;
    engine.fetch_newer(CHAT).await.unwrap();
    *fake.refused_chat_links.lock().unwrap() = Some(404);
    fake.chat_links.lock().unwrap().clear();

    // The stored link, the newest page, and the fresh link, refused too: no second drop.
    assert!(engine.load_older(CHAT).await.is_err());
    assert_eq!(fake.chat_links.lock().unwrap().len(), 3);
    let state = engine.store().sync_state(CHAT).unwrap().unwrap();
    assert!(state.has_more);
    assert_eq!(state.older_cursor, None);

    // Each later scroll costs the walk to the refused link, not a run of walks.
    fake.chat_links.lock().unwrap().clear();
    assert!(engine.load_older(CHAT).await.is_err());
    assert_eq!(fake.chat_links.lock().unwrap().len(), 2);

    *fake.refused_chat_links.lock().unwrap() = None;
    assert_eq!(engine.load_older(CHAT).await.unwrap().len(), 10);
}
#[tokio::test]
async fn a_forbidden_older_link_is_kept() {
    let fake = Arc::new(Fake::default());
    fake.set_chat_messages(numbered(25));
    let engine = chat_engine(&fake, small_pages()).await;
    engine.fetch_newer(CHAT).await.unwrap();
    let link = engine
        .store()
        .sync_state(CHAT)
        .unwrap()
        .unwrap()
        .older_cursor;
    *fake.refused_chat_links.lock().unwrap() = Some(403);
    fake.chat_links.lock().unwrap().clear();

    assert!(engine.load_older(CHAT).await.is_err());
    assert_eq!(fake.chat_links.lock().unwrap().len(), 1);
    let state = engine.store().sync_state(CHAT).unwrap().unwrap();
    assert_eq!(state.older_cursor, link);
}
#[tokio::test]
async fn a_link_the_client_no_longer_follows_is_dropped_as_stale() {
    let fake = Arc::new(Fake::default());
    fake.set_chat_messages(numbered(25));
    let engine = chat_engine(&fake, small_pages()).await;
    engine.fetch_newer(CHAT).await.unwrap();
    let link = engine
        .store()
        .sync_state(CHAT)
        .unwrap()
        .unwrap()
        .older_cursor;
    // As a link refused by validation, or a page answered without a message list.
    *fake.refused_chat_links.lock().unwrap() = Some(0);
    fake.chat_links.lock().unwrap().clear();

    assert!(matches!(
        engine.load_older(CHAT).await,
        Err(teams_core::Error::StaleOlderLink)
    ));
    assert_eq!(fake.chat_links.lock().unwrap()[..2], [link, None]);
    assert_eq!(
        engine
            .store()
            .sync_state(CHAT)
            .unwrap()
            .unwrap()
            .older_cursor,
        None
    );

    *fake.refused_chat_links.lock().unwrap() = None;
    let older = engine.load_older(CHAT).await.unwrap();
    assert_eq!(older.first().unwrap().message_id, "m0006");
}
#[tokio::test]
async fn a_catch_up_short_of_the_stored_messages_keeps_them_apart_from_an_edited_old_message() {
    let fake = Arc::new(Fake::default());
    let engine = chat_engine(&fake, small_pages()).await;
    fake.chat_pages.lock().unwrap().push_back(chat_page(
        vec![message(10, 10, "<p>known</p>")],
        Some("link-0"),
        Some(10),
    ));
    engine.fetch_newer(CHAT).await.unwrap();

    // The catch-up ends on a cycle before minute 10; its newest page lists m0005, edited since.
    fake.chat_pages.lock().unwrap().extend([
        chat_page(
            vec![
                message(30, 30, "<p>new</p>"),
                edited(5, 5, 31, "<p>edited</p>"),
            ],
            Some("link-a"),
            Some(30),
        ),
        chat_page(
            vec![message(25, 25, "<p>new</p>")],
            Some("link-a"),
            Some(25),
        ),
    ]);
    engine.fetch_newer(CHAT).await.unwrap();
    let state = engine.store().sync_state(CHAT).unwrap().unwrap();
    assert!(state.has_more);
    assert_eq!(state.oldest_loaded, Some(base() + Duration::minutes(25)));
    // m0010 is behind the gap, so it is not shown as if it followed m0025.
    assert_eq!(shown(&engine), ["m0005", "m0025", "m0030"]);
}
#[tokio::test]
async fn stored_islands_stay_hidden_after_an_edited_old_message_arrives() {
    let fake = Arc::new(Fake::default());
    let engine = chat_engine(&fake, small_pages()).await;
    fake.chat_pages.lock().unwrap().push_back(chat_page(
        vec![message(20, 20, "<p>known</p>")],
        Some("link-0"),
        Some(20),
    ));
    engine.fetch_newer(CHAT).await.unwrap();
    // A row stored around a pinned message, older than the loaded history.
    engine
        .store()
        .upsert_messages(&[store::MessageRecord {
            conversation_id: CHAT.into(),
            message_id: "m0012".into(),
            created_at: base() + Duration::minutes(12),
            body_html: "<p>island</p>".into(),
            ..Default::default()
        }])
        .unwrap();

    fake.chat_pages.lock().unwrap().push_back(chat_page(
        vec![
            message(21, 21, "<p>new</p>"),
            edited(3, 3, 22, "<p>edited</p>"),
            message(20, 20, "<p>known</p>"),
        ],
        Some("link-x"),
        Some(20),
    ));
    engine.fetch_newer(CHAT).await.unwrap();
    let state = engine.store().sync_state(CHAT).unwrap().unwrap();
    assert_eq!(state.oldest_loaded, Some(base() + Duration::minutes(20)));
    assert_eq!(state.older_cursor.as_deref(), Some("link-0"));
    assert_eq!(shown(&engine), ["m0003", "m0020", "m0021"]);
}
#[tokio::test]
async fn a_second_stale_link_is_dropped_after_progress() {
    let fake = Arc::new(Fake::default());
    fake.set_chat_messages(numbered(25));
    let engine = chat_engine(&fake, small_pages()).await;
    engine.fetch_newer(CHAT).await.unwrap();
    let cursor = |engine: &SyncEngine<Handle>| {
        engine
            .store()
            .sync_state(CHAT)
            .unwrap()
            .unwrap()
            .older_cursor
    };
    *fake.expired_chat_link.lock().unwrap() = cursor(&engine);
    assert_eq!(engine.load_older(CHAT).await.unwrap().len(), 10);

    let link = cursor(&engine);
    *fake.expired_chat_link.lock().unwrap() = link.clone();
    fake.chat_links.lock().unwrap().clear();
    let older = engine.load_older(CHAT).await.unwrap();
    assert_eq!(
        ids_of(&older),
        ["m0001", "m0002", "m0003", "m0004", "m0005"]
    );
    assert_eq!(fake.chat_links.lock().unwrap()[..2], [link, None]);
}
#[tokio::test]
async fn the_drop_allowance_returns_once_a_stored_link_answers() {
    let fake = Arc::new(Fake::default());
    let engine = chat_engine(&fake, small_pages()).await;
    fake.chat_pages.lock().unwrap().push_back(chat_page(
        vec![message(20, 20, "<p>known</p>")],
        Some("link-a"),
        Some(20),
    ));
    engine.fetch_newer(CHAT).await.unwrap();

    // link-a is refused and dropped; the walk finds only stored messages; the link it stored
    // answers, with pages that hold nothing for us.
    *fake.expired_chat_link.lock().unwrap() = Some("link-a".into());
    fake.chat_pages.lock().unwrap().extend([
        chat_page(
            vec![message(20, 20, "<p>known</p>")],
            Some("link-b"),
            Some(19),
        ),
        chat_page(Vec::new(), Some("link-c"), None),
        chat_page(Vec::new(), Some("link-d"), None),
        chat_page(Vec::new(), Some("link-e"), None),
    ]);
    assert!(engine.load_older(CHAT).await.unwrap().is_empty());
    let state = engine.store().sync_state(CHAT).unwrap().unwrap();
    assert_eq!(state.older_cursor.as_deref(), Some("link-e"));

    // A later expired link is dropped again instead of failing.
    *fake.expired_chat_link.lock().unwrap() = Some("link-e".into());
    fake.chat_pages.lock().unwrap().push_back(chat_page(
        vec![message(30, 30, "<p>new</p>")],
        None,
        Some(30),
    ));
    let older = engine.load_older(CHAT).await.unwrap();
    assert_eq!(ids_of(&older), ["m0030"]);
}
#[tokio::test]
async fn a_bad_request_or_gone_older_link_is_stale() {
    for status in [400, 410] {
        let fake = Arc::new(Fake::default());
        fake.set_chat_messages(numbered(25));
        let engine = chat_engine(&fake, small_pages()).await;
        engine.fetch_newer(CHAT).await.unwrap();
        *fake.refused_chat_links.lock().unwrap() = Some(status);
        fake.chat_links.lock().unwrap().clear();

        // Dropped, then the walk reaches the refused link again and answers the error.
        assert!(engine.load_older(CHAT).await.is_err(), "{status}");
        assert_eq!(fake.chat_links.lock().unwrap().len(), 3, "{status}");
        let state = engine.store().sync_state(CHAT).unwrap().unwrap();
        assert_eq!(state.older_cursor, None, "{status}");
        assert!(state.has_more, "{status}");
    }
}
#[tokio::test]
async fn a_different_refused_link_is_dropped_in_a_later_load() {
    let fake = Arc::new(Fake::default());
    let engine = chat_engine(&fake, small_pages()).await;
    fake.chat_pages.lock().unwrap().push_back(chat_page(
        vec![message(20, 20, "<p>known</p>")],
        Some("link-a"),
        Some(20),
    ));
    engine.fetch_newer(CHAT).await.unwrap();

    // link-a is dropped; the walk brings nothing new and stores link-b, refused too: the load
    // ends on the error with link-b kept.
    *fake.refused_chat_links.lock().unwrap() = Some(404);
    fake.chat_links.lock().unwrap().clear();
    fake.chat_pages.lock().unwrap().push_back(chat_page(
        vec![message(20, 20, "<p>known</p>")],
        Some("link-b"),
        Some(19),
    ));
    assert!(engine.load_older(CHAT).await.is_err());
    assert_eq!(
        *fake.chat_links.lock().unwrap(),
        [Some("link-a".to_owned()), None, Some("link-b".to_owned())]
    );
    let state = engine.store().sync_state(CHAT).unwrap().unwrap();
    assert_eq!(state.older_cursor.as_deref(), Some("link-b"));

    // A later scroll: link-b is not the link dropped before, so it is dropped and walked past.
    fake.chat_pages.lock().unwrap().push_back(chat_page(
        vec![message(30, 30, "<p>new</p>")],
        None,
        Some(30),
    ));
    let older = engine.load_older(CHAT).await.unwrap();
    assert_eq!(ids_of(&older), ["m0030"]);
}
#[tokio::test]
async fn a_catch_up_without_any_boundary_keeps_the_stored_messages_in_view() {
    let fake = Arc::new(Fake::default());
    let engine = chat_engine(&fake, small_pages()).await;
    fake.chat_pages.lock().unwrap().push_back(chat_page(
        vec![message(10, 10, "<p>known</p>")],
        Some("link-0"),
        Some(10),
    ));
    engine.fetch_newer(CHAT).await.unwrap();

    // The newest page is empty and names an older page through a link this client does not follow.
    fake.chat_pages
        .lock()
        .unwrap()
        .push_back(teams_core::RemotePage {
            older_unfollowed: true,
            ..chat_page(Vec::new(), None, None)
        });
    engine.fetch_newer(CHAT).await.unwrap();
    let state = engine.store().sync_state(CHAT).unwrap().unwrap();
    assert!(state.has_more);
    assert_eq!(state.oldest_loaded, Some(base() + Duration::minutes(10)));
    assert_eq!(shown(&engine), ["m0010"]);
}

#[tokio::test]
async fn folder_chats_load_once_without_advancing_recent_pages() {
    let fake = Arc::new(Fake::default());
    *fake.chats.lock().unwrap() = numbered_chats(10);
    let engine = engine_with(
        &fake,
        SyncConfig {
            chat_limit: 5,
            chat_page_size: 5,
            ..Default::default()
        },
    );
    engine.refresh_sidebar().await.unwrap();
    let id = "19:older@unq.gbl.spaces";
    fake.fetchable_chats
        .lock()
        .unwrap()
        .push(chat(id, Some("Older"), 1, 0, ME, false));
    engine
        .store()
        .replace_folders(
            &[store::FolderRecord {
                id: "folder".into(),
                name: "Folder".into(),
                kind: "UserCreated".into(),
                expanded: true,
                sort_type: None,
                unread_only: false,
                conversation_ids: vec![id.into(), id.into(), "19:channel@thread.tacv2".into()],
                emoji: None,
            }],
            &[],
        )
        .unwrap();
    engine.fill_folder_chats().await.unwrap();
    engine.fill_folder_chats().await.unwrap();
    assert!(engine.store().chat(id).unwrap().is_some());
    assert_eq!(*fake.single_chat_calls.lock().unwrap(), 1);
    assert_eq!(engine.load_older_chats().await.unwrap(), 5);
}

#[tokio::test]
async fn a_chat_beyond_the_list_loads_by_its_id() {
    let fake = Arc::new(Fake::default());
    *fake.chats.lock().unwrap() = numbered_chats(10);
    let engine = engine_with(
        &fake,
        SyncConfig {
            chat_limit: 5,
            chat_page_size: 5,
            ..Default::default()
        },
    );
    engine.refresh_sidebar().await.unwrap();
    let id = "19:older@unq.gbl.spaces";
    fake.fetchable_chats
        .lock()
        .unwrap()
        .push(chat(id, Some("Older"), 1, 0, ME, false));
    let ids = vec![id.to_owned(), "19:foreign@unq.gbl.spaces".to_owned()];
    let found = engine.chats_outside_the_list(ids).await;
    assert_eq!(found.len(), 1);
    assert_eq!((&*found[0].id, &*found[0].title), (id, "Older"));
    assert!(
        engine.store().chat(id).unwrap().is_none(),
        "it stays hidden"
    );
    *fake.single_chat_calls.lock().unwrap() = 0;
    assert!(engine.load_chat(id).await.unwrap());
    assert!(engine.load_chat(id).await.unwrap());
    assert!(engine.store().chat(id).unwrap().is_some());
    assert_eq!(*fake.single_chat_calls.lock().unwrap(), 1);
    assert!(!matches!(
        engine.load_chat("19:foreign@unq.gbl.spaces").await,
        Ok(true)
    ));
}

#[tokio::test]
async fn folder_chat_missing_from_lookup_uses_history() {
    let fake = Arc::new(Fake::default());
    let id = "19:older@unq.gbl.spaces";
    let mut chats = numbered_chats(15);
    chats[8].id = id.into();
    *fake.chats.lock().unwrap() = chats;
    let engine = engine_with(
        &fake,
        SyncConfig {
            chat_limit: 5,
            chat_page_size: 5,
            ..Default::default()
        },
    );
    engine.refresh_sidebar().await.unwrap();
    engine
        .store()
        .replace_folders(
            &[store::FolderRecord {
                id: "folder".into(),
                name: "Folder".into(),
                kind: "UserCreated".into(),
                expanded: true,
                sort_type: None,
                unread_only: false,
                conversation_ids: vec![id.into(), id.into(), "19:channel@thread.tacv2".into()],
                emoji: None,
            }],
            &[],
        )
        .unwrap();
    engine.fill_folder_chats().await.unwrap();
    engine.fill_folder_chats().await.unwrap();
    assert!(engine.store().chat(id).unwrap().is_some());
    assert_eq!(*fake.single_chat_calls.lock().unwrap(), 1);
    assert_eq!(engine.load_older_chats().await.unwrap(), 5);
}

#[tokio::test]
async fn folder_group_chat_loads_and_a_channel_does_not() {
    let fake = Arc::new(Fake::default());
    *fake.chats.lock().unwrap() = numbered_chats(5);
    let engine = engine_with(&fake, SyncConfig::default());
    engine.refresh_sidebar().await.unwrap();
    let id = "19:group@thread.v2";
    fake.fetchable_chats
        .lock()
        .unwrap()
        .push(chat(id, Some("Group"), 1, 0, ME, false));
    engine
        .store()
        .replace_folders(
            &[store::FolderRecord {
                id: "folder".into(),
                name: "Folder".into(),
                kind: "Favorites".into(),
                expanded: true,
                sort_type: None,
                unread_only: false,
                conversation_ids: vec![id.into(), "19:channel@thread.tacv2".into()],
                emoji: None,
            }],
            &[],
        )
        .unwrap();
    engine.fill_folder_chats().await.unwrap();
    engine.fill_folder_chats().await.unwrap();
    assert!(engine.store().chat(id).unwrap().is_some());
    assert!(
        engine
            .store()
            .chat("19:channel@thread.tacv2")
            .unwrap()
            .is_none()
    );
    assert_eq!(*fake.single_chat_calls.lock().unwrap(), 1);
}

#[tokio::test]
async fn folder_chat_on_a_later_page_is_not_forgotten_after_the_first_page() {
    let fake = Arc::new(Fake::default());
    let id = "19:later@unq.gbl.spaces";
    let mut chats = numbered_chats(15);
    chats[12].id = id.into();
    *fake.chats.lock().unwrap() = chats;
    let engine = engine_with(
        &fake,
        SyncConfig {
            chat_limit: 5,
            chat_page_size: 5,
            ..Default::default()
        },
    );
    engine.refresh_sidebar().await.unwrap();
    engine
        .store()
        .replace_folders(
            &[store::FolderRecord {
                id: "folder".into(),
                name: "Folder".into(),
                kind: "UserCreated".into(),
                expanded: true,
                sort_type: None,
                unread_only: false,
                conversation_ids: vec![id.into()],
                emoji: None,
            }],
            &[],
        )
        .unwrap();
    assert!(!engine.fill_folder_chats().await.unwrap());
    assert!(engine.store().chat(id).unwrap().is_none());
    assert_eq!(*fake.single_chat_calls.lock().unwrap(), 1);
    engine.fill_folder_chats().await.unwrap();
    assert!(engine.store().chat(id).unwrap().is_some());
    assert_eq!(*fake.single_chat_calls.lock().unwrap(), 2);
    assert_eq!(engine.load_older_chats().await.unwrap(), 5);
    engine.fill_folder_chats().await.unwrap();
    assert_eq!(*fake.single_chat_calls.lock().unwrap(), 2);
}

#[tokio::test]
async fn folder_chat_waits_out_an_older_page_already_in_flight() {
    let fake = Arc::new(Fake::default());
    let id = "19:later@unq.gbl.spaces";
    let mut chats = numbered_chats(15);
    chats[12].id = id.into();
    *fake.chats.lock().unwrap() = chats;
    let engine = Arc::new(engine_with(
        &fake,
        SyncConfig {
            chat_limit: 5,
            chat_page_size: 5,
            ..Default::default()
        },
    ));
    engine.refresh_sidebar().await.unwrap();
    engine
        .store()
        .replace_folders(
            &[store::FolderRecord {
                id: "folder".into(),
                name: "Folder".into(),
                kind: "UserCreated".into(),
                expanded: true,
                sort_type: None,
                unread_only: false,
                conversation_ids: vec![id.into()],
                emoji: None,
            }],
            &[],
        )
        .unwrap();
    let gate = Arc::new(tokio::sync::Notify::new());
    *fake.pause_older_pages.lock().unwrap() = Some(gate.clone());
    let loading = {
        let engine = engine.clone();
        tokio::spawn(async move { engine.load_older_chats().await })
    };
    while !engine.is_loading_older_chats() {
        tokio::task::yield_now().await;
    }
    engine.fill_folder_chats().await.unwrap();
    assert!(engine.store().chat(id).unwrap().is_none());
    *fake.pause_older_pages.lock().unwrap() = None;
    gate.notify_one();
    loading.await.unwrap().unwrap();
    engine.fill_folder_chats().await.unwrap();
    engine.fill_folder_chats().await.unwrap();
    assert!(
        engine.store().chat(id).unwrap().is_some(),
        "an in-flight page must not count as a finished search"
    );
}

#[tokio::test]
async fn a_generic_folder_chat_403_is_retried_once_it_clears() {
    let fake = Arc::new(Fake::default());
    *fake.chats.lock().unwrap() = numbered_chats(5);
    let engine = engine_with(&fake, SyncConfig::default());
    engine.refresh_sidebar().await.unwrap();
    let id = "19:held@unq.gbl.spaces";
    fake.chat_failures
        .lock()
        .unwrap()
        .insert(id.to_owned(), 403);
    engine
        .store()
        .replace_folders(
            &[store::FolderRecord {
                id: "folder".into(),
                name: "Folder".into(),
                kind: "UserCreated".into(),
                expanded: true,
                sort_type: None,
                unread_only: false,
                conversation_ids: vec![id.into()],
                emoji: None,
            }],
            &[],
        )
        .unwrap();
    assert!(engine.fill_folder_chats().await.is_err());
    fake.chat_failures.lock().unwrap().remove(id);
    fake.fetchable_chats
        .lock()
        .unwrap()
        .push(chat(id, Some("Held"), 1, 0, ME, false));
    engine.fill_folder_chats().await.unwrap();
    assert!(engine.store().chat(id).unwrap().is_some());
    assert_eq!(*fake.single_chat_calls.lock().unwrap(), 2);
}

#[tokio::test]
async fn a_failed_folder_history_page_is_read_again() {
    let fake = Arc::new(Fake::default());
    let id = "19:older@unq.gbl.spaces";
    let mut chats = numbered_chats(15);
    chats[8].id = id.into();
    *fake.chats.lock().unwrap() = chats;
    let engine = engine_with(
        &fake,
        SyncConfig {
            chat_limit: 5,
            chat_page_size: 5,
            ..Default::default()
        },
    );
    engine.refresh_sidebar().await.unwrap();
    engine
        .store()
        .replace_folders(
            &[store::FolderRecord {
                id: "folder".into(),
                name: "Folder".into(),
                kind: "UserCreated".into(),
                expanded: true,
                sort_type: None,
                unread_only: false,
                conversation_ids: vec![id.into()],
                emoji: None,
            }],
            &[],
        )
        .unwrap();
    *fake.chats_fail.lock().unwrap() = true;
    assert!(engine.fill_folder_chats().await.is_err());
    *fake.chats_fail.lock().unwrap() = false;
    assert!(engine.fill_folder_chats().await.unwrap());
    assert!(engine.store().chat(id).unwrap().is_some());
}
