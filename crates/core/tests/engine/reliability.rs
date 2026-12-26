use std::sync::Arc;
use std::time::Duration;

use serde_json::json;
use teams_core::SyncConfig;
use tokio::sync::Notify;

use super::channels::{channel_engine, thread};
use super::common::*;

fn gate() -> (Arc<Notify>, Arc<Notify>) {
    (Arc::new(Notify::new()), Arc::new(Notify::new()))
}

#[tokio::test]
async fn cancelling_fetch_avatars_mid_flight_releases_claimed_ids() {
    let fake = Arc::new(Fake::default());
    fake.photos
        .lock()
        .unwrap()
        .insert("user-ada".to_owned(), b"jpeg-bytes".to_vec());
    let (entered, release) = gate();
    *fake.pause_user_photos.lock().unwrap() = Some((entered.clone(), release));
    let engine = Arc::new(engine_with(&fake, SyncConfig::default()));

    let first = {
        let engine = engine.clone();
        tokio::spawn(async move { engine.fetch_avatars(&["user-ada".to_owned()]).await })
    };
    entered.notified().await;
    first.abort();
    let _ = first.await;

    // If `avatars_in_flight` were not released by the RAII guard, this second call would skip
    // `user-ada` and leave the avatar uncached.
    engine
        .fetch_avatars(&["user-ada".to_owned()])
        .await
        .unwrap();
    assert_eq!(
        engine.avatar("user-ada").map(|a| a.bytes),
        Some(b"jpeg-bytes".to_vec())
    );
}

#[tokio::test]
async fn cancelling_refresh_activity_mid_flight_resets_refreshing_flag() {
    let fake = Arc::new(Fake::default());
    let (entered, release) = gate();
    *fake.pause_activity_feed.lock().unwrap() = Some((entered.clone(), release));
    let engine = Arc::new(engine_with(&fake, SyncConfig::default()));

    let first = {
        let engine = engine.clone();
        tokio::spawn(async move { engine.refresh_activity().await })
    };
    entered.notified().await;
    first.abort();
    let _ = first.await;

    // A second refresh must run instead of seeing a stuck `refreshing == true` flag.
    engine.refresh_activity().await;
    assert_eq!(*fake.activity_feed_calls.lock().unwrap(), 1);
}

#[tokio::test]
async fn overlapping_activity_refresh_requests_one_follow_up() {
    let fake = Arc::new(Fake::default());
    let (entered, release) = gate();
    *fake.pause_activity_feed.lock().unwrap() = Some((entered.clone(), release.clone()));
    let engine = Arc::new(engine_with(&fake, SyncConfig::default()));

    let first = {
        let engine = engine.clone();
        tokio::spawn(async move { engine.refresh_activity().await })
    };
    entered.notified().await;
    engine.refresh_activity().await;
    release.notify_one();
    first.await.unwrap();
    assert_eq!(*fake.activity_feed_calls.lock().unwrap(), 2);
}

#[tokio::test]
async fn cancelling_load_older_chats_mid_flight_clears_loading_flag() {
    let fake = Arc::new(Fake::default());
    *fake.chats.lock().unwrap() = vec![
        chat("19:c1@thread.v2", Some("One"), 30, 30, ME, false),
        chat("19:c2@thread.v2", Some("Two"), 20, 20, ME, false),
        chat("19:c3@thread.v2", Some("Three"), 10, 10, ME, false),
    ];
    let config = SyncConfig {
        chat_limit: 2,
        chat_page_size: 2,
        ..SyncConfig::default()
    };
    let engine = Arc::new(engine_with(&fake, config));
    engine.refresh_sidebar_full().await.unwrap();
    assert!(engine.has_older_chats());

    let (entered, release) = gate();
    *fake.pause_chats_at.lock().unwrap() = Some((entered.clone(), release));
    let first = {
        let engine = engine.clone();
        tokio::spawn(async move { engine.load_older_chats().await })
    };
    entered.notified().await;
    assert!(engine.is_loading_older_chats());
    first.abort();
    let _ = first.await;

    assert!(!engine.is_loading_older_chats());
    let loaded = engine.load_older_chats().await.unwrap();
    assert_eq!(loaded, 1);
    assert!(!engine.has_older_chats());
}

#[tokio::test]
async fn cancelling_debounced_receipt_refresh_releases_pending_entry() {
    let fake = Arc::new(Fake::default());
    *fake.chats.lock().unwrap() = vec![chat(CHAT, None, 5, 5, ME, false)];
    let engine = engine_with(&fake, small_pages()).with_receipt_debounce(Duration::from_millis(60));
    engine.refresh_sidebar().await.unwrap();

    let cancelled = tokio::time::timeout(
        Duration::from_millis(10),
        engine.refresh_receipts_debounced(CHAT),
    )
    .await;
    assert!(cancelled.is_err());
    assert_eq!(*fake.horizon_calls.lock().unwrap(), 0);

    // Must not be stuck in `receipts.pending`.
    engine.refresh_receipts_debounced(CHAT).await.unwrap();
    assert_eq!(*fake.horizon_calls.lock().unwrap(), 1);
}

#[tokio::test]
async fn fetch_newer_chat_preserves_concurrent_load_older_sync_state() {
    let fake = Arc::new(Fake::default());
    fake.set_chat_messages(numbered(25));
    let engine = Arc::new(chat_engine(&fake, small_pages()).await);

    // Initial load fetches messages 16..=25 (oldest_loaded = m0016, has_more = true).
    engine.fetch_newer(CHAT).await.unwrap();
    let before = engine.store().sync_state(CHAT).unwrap().unwrap();
    assert!(before.has_more);
    assert!(before.older_cursor.is_some());

    // Add a new message (26) and pause `fetch_newer` mid-network before it writes sync_state.
    fake.chat_messages
        .lock()
        .unwrap()
        .push(message(26, 26, "<p>n26</p>"));
    let (entered, release) = gate();
    *fake.pause_newest_chat_fetch.lock().unwrap() = Some((entered.clone(), release.clone()));

    let newer_task = {
        let engine = engine.clone();
        tokio::spawn(async move { engine.fetch_newer(CHAT).await })
    };
    entered.notified().await;

    // While `fetch_newer` is in flight, `load_older` loads two older pages down to message 1
    // (updating `oldest_loaded`, `older_cursor`, and `has_more = false`).
    let older1 = engine.load_older(CHAT).await.unwrap();
    assert_eq!(older1.len(), 10);
    let older2 = engine.load_older(CHAT).await.unwrap();
    assert_eq!(older2.len(), 5);
    let after_older = engine.store().sync_state(CHAT).unwrap().unwrap();
    assert!(!after_older.has_more);
    assert_eq!(after_older.older_cursor, None);
    assert!(after_older.oldest_loaded < before.oldest_loaded);

    // Resume `fetch_newer`: it must advance `newest_seen` without clobbering `load_older`.
    release.notify_one();
    newer_task.await.unwrap().unwrap();

    let final_state = engine.store().sync_state(CHAT).unwrap().unwrap();
    assert_eq!(final_state.oldest_loaded, after_older.oldest_loaded);
    assert_eq!(final_state.older_cursor, None);
    assert!(!final_state.has_more);
    assert!(final_state.newest_seen > before.newest_seen);
}

#[tokio::test]
async fn fetch_newer_channel_preserves_concurrent_load_older_sync_state() {
    let fake = Arc::new(Fake::default());
    *fake.teams.lock().unwrap() =
        vec![serde_json::from_value(json!({"id": "team-1", "displayName": "Squad"})).unwrap()];
    *fake.channel_pages.lock().unwrap() = vec![vec![thread(30, 30, 0)], vec![thread(10, 10, 0)]];
    let engine = Arc::new(engine_with(&fake, small_pages()));
    engine.refresh_sidebar().await.unwrap();
    engine.fetch_newer(CHANNEL).await.unwrap();
    let before = engine.store().sync_state(CHANNEL).unwrap().unwrap();
    assert_eq!(before.delta_link.as_deref(), Some("delta:1"));
    assert!(before.has_more);
    assert_eq!(before.older_cursor.as_deref(), Some("page:1"));

    // Pause delta fetch mid-network while `load_older` advances channel paging to exhaustion.
    *fake.delta_items.lock().unwrap() = vec![thread(40, 40, 0)];
    let (entered, release) = gate();
    *fake.pause_channel_delta.lock().unwrap() = Some((entered.clone(), release.clone()));
    let newer_task = {
        let engine = engine.clone();
        tokio::spawn(async move { engine.fetch_newer(CHANNEL).await })
    };
    entered.notified().await;

    let older = engine.load_older(CHANNEL).await.unwrap();
    assert_eq!(older.len(), 1);
    let after_older = engine.store().sync_state(CHANNEL).unwrap().unwrap();
    assert!(!after_older.has_more);
    assert_eq!(after_older.older_cursor, None);

    release.notify_one();
    newer_task.await.unwrap().unwrap();

    let final_state = engine.store().sync_state(CHANNEL).unwrap().unwrap();
    assert_eq!(final_state.oldest_loaded, after_older.oldest_loaded);
    assert_eq!(final_state.older_cursor, None);
    assert!(!final_state.has_more);
    assert_eq!(final_state.delta_link.as_deref(), Some("delta:2"));
    assert!(final_state.newest_seen > before.newest_seen);
}

#[tokio::test]
async fn transient_channel_delta_errors_preserve_delta_link_while_rejected_token_resets_it() {
    let fake = Arc::new(Fake::default());
    let engine = channel_engine(&fake).await;
    engine.fetch_newer(CHANNEL).await.unwrap();
    assert_eq!(
        engine
            .store()
            .sync_state(CHANNEL)
            .unwrap()
            .unwrap()
            .delta_link
            .as_deref(),
        Some("delta:1")
    );

    // Transient failures (network status 0, throttling 429, server 503) must NOT wipe
    // `delta_link`, but the first page is still refreshed so the channel does not freeze.
    // The bootstrap delta also fails, so the stored link can only be the preserved one.
    *fake.delta_fails.lock().unwrap() = true;
    for (fresh, status) in [(60, 0), (61, 429), (62, 503)] {
        *fake.delta_error_status.lock().unwrap() = Some(status);
        *fake.channel_pages.lock().unwrap() = vec![vec![thread(fresh, i64::from(fresh), 0)]];
        let delta = engine.fetch_newer(CHANNEL).await.unwrap();
        assert!(
            delta
                .added
                .iter()
                .any(|m| m.message_id == format!("m{fresh:04}")),
            "status {status} must still refresh the first page"
        );
        assert_eq!(
            engine
                .store()
                .sync_state(CHANNEL)
                .unwrap()
                .unwrap()
                .delta_link
                .as_deref(),
            Some("delta:1"),
            "status {status} must preserve delta_link"
        );
    }

    // A rejected/expired delta token (HTTP 410 Gone) clears `delta_link` and falls back to
    // first-page refresh.
    *fake.delta_error_status.lock().unwrap() = Some(410);
    *fake.channel_pages.lock().unwrap() = vec![vec![thread(50, 50, 0), thread(30, 30, 1)]];
    // Prevent bootstrap delta from succeeding so we can inspect the cleared delta_link.
    *fake.delta_fails.lock().unwrap() = true;
    let delta = engine.fetch_newer(CHANNEL).await.unwrap();
    assert!(delta.added.iter().any(|m| m.message_id == "m0050"));
    assert_eq!(
        engine
            .store()
            .sync_state(CHANNEL)
            .unwrap()
            .unwrap()
            .delta_link,
        None
    );
}
