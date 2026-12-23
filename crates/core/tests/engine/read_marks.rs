use std::sync::Arc;

use chrono::Duration;
use teams_core::SyncConfig;

use super::channels::channel_engine;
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
async fn a_new_message_from_someone_else_is_unread_before_the_next_listing() {
    let fake = Arc::new(Fake::default());
    let engine = chat_engine(&fake, SyncConfig::default()).await;
    assert!(!stored_unread(&engine));

    let older = message(1, 4, "<p>already read</p>");
    let mut own = message(2, 6, "<p>mine</p>");
    own.from = serde_json::from_value(serde_json::json!({"user": {"id": ME}})).unwrap();
    fake.set_chat_messages(vec![older.clone(), own.clone()]);
    engine.fetch_newer(CHAT).await.unwrap();
    assert!(!stored_unread(&engine));

    fake.set_chat_messages(vec![older, own, message(3, 8, "<p>new</p>")]);
    engine.fetch_newer(CHAT).await.unwrap();
    assert!(stored_unread(&engine));
}

#[tokio::test]
async fn an_older_message_read_again_after_my_reply_does_not_mark_the_chat_unread() {
    let fake = Arc::new(Fake::default());
    *fake.chats.lock().unwrap() = vec![chat(CHAT, Some("Planning"), 10, 2, ME, false)];
    let engine = engine_with(&fake, SyncConfig::default());
    engine.refresh_sidebar().await.unwrap();
    assert!(!stored_unread(&engine));

    fake.set_chat_messages(vec![message(1, 4, "<p>edited</p>")]);
    engine.fetch_newer(CHAT).await.unwrap();

    assert!(!stored_unread(&engine));
}

#[tokio::test]
async fn a_new_bot_message_is_unread_before_the_next_listing() {
    let fake = Arc::new(Fake::default());
    let engine = chat_engine(&fake, SyncConfig::default()).await;

    let mut bot = message(1, 8, "<p>build done</p>");
    bot.from = serde_json::from_value(
        serde_json::json!({"application": {"id": "bot", "displayName": "Build Bot"}}),
    )
    .unwrap();
    fake.set_chat_messages(vec![bot]);
    engine.fetch_newer(CHAT).await.unwrap();

    assert!(stored_unread(&engine));
}

#[tokio::test]
async fn a_message_up_to_the_read_mark_does_not_mark_the_chat_unread() {
    let fake = Arc::new(Fake::default());
    let engine = chat_engine(&fake, SyncConfig::default()).await;

    fake.set_chat_messages(vec![message(1, 5, "<p>already read</p>")]);
    engine.fetch_newer(CHAT).await.unwrap();

    assert!(!stored_unread(&engine));
}

#[tokio::test]
async fn an_added_member_does_not_mark_the_chat_unread() {
    let fake = Arc::new(Fake::default());
    let engine = chat_engine(&fake, SyncConfig::default()).await;

    let added = serde_json::from_value(serde_json::json!({
        "id": "added", "messageType": "systemEventMessage",
        "createdDateTime": (base() + Duration::minutes(8)).to_rfc3339(),
        "body": {"contentType": "html", "content": "<systemEventMessage/>"},
        "eventDetail": {
            "@odata.type": "#microsoft.graph.membersAddedEventMessageDetail",
            "initiator": {"user": {"id": "user-ada", "displayName": "Ada Example"}},
            "members": [{"id": "user-bob", "displayName": "Bob Example"}],
        },
    }))
    .unwrap();
    fake.set_chat_messages(vec![added]);
    engine.fetch_newer(CHAT).await.unwrap();

    let chat = engine.store().chat(CHAT).unwrap().unwrap();
    assert_eq!(chat.last_message_at, Some(base() + Duration::minutes(8)));
    assert!(!chat.unread);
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

#[tokio::test]
async fn a_failed_read_mark_leaves_the_channel_unread() {
    let fake = Arc::new(Fake::default());
    let engine = channel_engine(&fake).await;
    engine
        .store()
        .apply_channel_read_states(&[store::ChannelReadState {
            channel_id: CHANNEL.into(),
            unread: true,
            last_message_at: None,
            read_until: None,
        }])
        .unwrap();
    let unread = || engine.store().channel(CHANNEL).unwrap().unwrap().unread;
    assert!(unread());

    *fake.read_horizon_fails.lock().unwrap() = true;
    assert!(engine.mark_read(CHANNEL).await.is_err());
    assert!(unread());

    *fake.read_horizon_fails.lock().unwrap() = false;
    engine.mark_read(CHANNEL).await.unwrap();
    assert!(!unread());
}

/// The newest post in the channel is the reply at minute 31; the listing has the channel read up to `read` with its newest
/// post at `last_message`.
fn list_channel(fake: &Fake, last_message: i64, read: i64) {
    let ms = |minute| (base() + Duration::minutes(minute)).timestamp_millis();
    *fake.read_states.lock().unwrap() = vec![(
        CHANNEL.to_owned(),
        chatsvc::ReadHorizon {
            consumed_until_ms: ms(read),
            last_message_ms: ms(last_message),
            last_message_from: Some("8:orgid:user-ada".to_owned()),
            ..chatsvc::ReadHorizon::default()
        },
    )];
}

/// As from the notification of a live post, which shows before the next sidebar refresh.
#[tokio::test]
async fn a_channel_marked_read_before_the_next_refresh_is_read_up_to_the_new_post() {
    let fake = Arc::new(Fake::default());
    let engine = channel_engine(&fake).await;
    list_channel(&fake, 20, 20);
    engine.refresh_sidebar().await.unwrap();
    engine.fetch_newer(CHANNEL).await.unwrap();

    engine.mark_read(CHANNEL).await.unwrap();

    let new_post = base() + Duration::minutes(31);
    let call = fake.calls().last().unwrap().clone();
    assert!(
        call.starts_with(&format!(
            "read horizon {CHANNEL} {};",
            new_post.timestamp_millis()
        )),
        "{call}"
    );
}

#[tokio::test]
async fn a_refresh_under_way_does_not_undo_a_channel_read_mark() {
    let fake = Arc::new(Fake::default());
    let engine = Arc::new(channel_engine(&fake).await);
    let unread = || engine.store().channel(CHANNEL).unwrap().unwrap().unread;
    let mentions = || engine.store().sidebar().unwrap().teams[0].channel_mentions(CHANNEL);
    fake.activity_feed.lock().unwrap().items = vec![chatsvc::ActivityItem {
        activity_id: "1".into(),
        activity_type: "mention".into(),
        activity_subtype: "person".into(),
        source_thread_id: CHANNEL.into(),
        timestamp_ms: (base() + Duration::minutes(31)).timestamp_millis(),
        version_ms: (base() + Duration::minutes(31)).timestamp_millis(),
        ..chatsvc::ActivityItem::default()
    }];
    list_channel(&fake, 31, 20);
    engine.refresh_sidebar().await.unwrap();
    assert!(unread());
    assert_eq!(mentions().personal, 1);

    // The refresh has the channel's state from before the read mark and waits for the feed.
    let entered = Arc::new(tokio::sync::Notify::new());
    let release = Arc::new(tokio::sync::Notify::new());
    *fake.pause_activity_feed.lock().unwrap() = Some((entered.clone(), release.clone()));
    let refresh = tokio::spawn({
        let engine = engine.clone();
        async move { engine.refresh_sidebar().await }
    });
    entered.notified().await;
    engine.mark_read(CHANNEL).await.unwrap();
    list_channel(&fake, 31, 31);
    release.notify_one();
    refresh.await.unwrap().unwrap();

    assert!(!unread());
    assert_eq!(mentions().personal, 0);
}

#[tokio::test]
async fn a_newer_post_after_a_channel_read_mark_is_unread() {
    let fake = Arc::new(Fake::default());
    let engine = channel_engine(&fake).await;
    list_channel(&fake, 31, 20);
    engine.refresh_sidebar().await.unwrap();
    engine.mark_read(CHANNEL).await.unwrap();

    list_channel(&fake, 40, 20);
    engine.refresh_sidebar().await.unwrap();

    assert!(engine.store().channel(CHANNEL).unwrap().unwrap().unread);
}
