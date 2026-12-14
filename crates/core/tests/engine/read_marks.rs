use std::sync::Arc;

use chrono::Duration;
use teams_core::SyncConfig;

use super::common::*;

/// Ada wrote at minute 10; the server has the chat read up to minute 2.
async fn unread_chat_engine(fake: &Arc<Fake>) -> teams_core::SyncEngine<Handle> {
    *fake.chats.lock().unwrap() = vec![chat(CHAT, Some("Planning"), 10, 2, "user-ada", false)];
    let engine = engine_with(fake, SyncConfig::default());
    engine.refresh_sidebar().await.unwrap();
    assert!(stored_unread(&engine));
    engine
}

fn stored_unread(engine: &teams_core::SyncEngine<Handle>) -> bool {
    engine.store().chat(CHAT).unwrap().unwrap().unread
}

#[tokio::test]
async fn a_failed_read_mark_leaves_the_chat_unread() {
    let fake = Arc::new(Fake::default());
    let engine = unread_chat_engine(&fake).await;
    *fake.read_horizon_fails.lock().unwrap() = true;

    assert!(engine.mark_read(CHAT).await.is_err());
    assert!(stored_unread(&engine));

    engine.refresh_sidebar().await.unwrap();
    assert!(stored_unread(&engine));
}

#[tokio::test]
async fn the_server_read_mark_wins_over_a_local_one_on_sync() {
    let fake = Arc::new(Fake::default());
    let engine = unread_chat_engine(&fake).await;
    // A cache row marked read locally while the server never got the read mark.
    engine
        .store()
        .mark_chat_read(CHAT, base() + Duration::minutes(20))
        .unwrap();
    assert!(!stored_unread(&engine));

    engine.refresh_sidebar().await.unwrap();

    let chat = engine.store().chat(CHAT).unwrap().unwrap();
    assert!(chat.unread);
    assert_eq!(chat.last_read_at, Some(base() + Duration::minutes(2)));
}

#[tokio::test]
async fn a_confirmed_read_survives_a_listing_that_has_not_seen_it_yet() {
    let fake = Arc::new(Fake::default());
    let engine = unread_chat_engine(&fake).await;

    engine.mark_read(CHAT).await.unwrap();
    assert!(!stored_unread(&engine));

    // The chat listing still carries the read mark from before the PUT.
    engine.refresh_sidebar().await.unwrap();
    assert!(!stored_unread(&engine));
}

#[tokio::test]
async fn a_newer_message_after_a_confirmed_read_is_unread() {
    let fake = Arc::new(Fake::default());
    let engine = unread_chat_engine(&fake).await;
    engine.mark_read(CHAT).await.unwrap();

    *fake.chats.lock().unwrap() = vec![chat(CHAT, Some("Planning"), 30, 2, "user-ada", false)];
    engine.refresh_sidebar().await.unwrap();

    assert!(stored_unread(&engine));
}

#[tokio::test]
async fn marking_unread_drops_the_confirmed_read() {
    let fake = Arc::new(Fake::default());
    let engine = unread_chat_engine(&fake).await;
    engine.mark_read(CHAT).await.unwrap();

    engine
        .mark_unread_from(CHAT, base() + Duration::minutes(10))
        .await
        .unwrap();
    engine.refresh_sidebar().await.unwrap();

    assert!(stored_unread(&engine));
}
