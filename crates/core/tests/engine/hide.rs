use std::sync::Arc;

use chrono::Duration;
use teams_core::{CoreEvent, NOTES_CHAT_ID, SyncConfig};

use super::common::*;
use super::messages::{list_notes_chat, own_note};
use super::pages::numbered_chats;

#[tokio::test]
async fn chatsvc_visibility_beats_the_graph_hidden_flag_and_graph_is_the_fallback() {
    let fake = Arc::new(Fake::default());
    *fake.chats.lock().unwrap() = vec![
        chat("19:graph-hidden@thread.v2", Some("Kept"), 30, 30, ME, true),
        chat(
            "19:chatsvc-hidden@thread.v2",
            Some("Dropped"),
            20,
            20,
            ME,
            false,
        ),
        chat(
            "19:unknown-hidden@thread.v2",
            Some("Unknown"),
            10,
            10,
            ME,
            true,
        ),
        chat("19:plain@thread.v2", Some("Plain"), 5, 5, ME, false),
    ];
    fake.hidden_states.lock().unwrap().extend([
        ("19:graph-hidden@thread.v2".to_owned(), false),
        ("19:chatsvc-hidden@thread.v2".to_owned(), true),
    ]);
    let engine = engine_with(&fake, SyncConfig::default());
    engine.refresh_sidebar().await.unwrap();
    let titles: Vec<String> = engine
        .sidebar()
        .unwrap()
        .chats
        .iter()
        .map(|chat| chat.title.clone())
        .collect();
    assert_eq!(titles, ["Kept", "Plain"]);
}
#[tokio::test]
async fn a_chat_hidden_in_the_app_stays_hidden_until_a_newer_message_arrives() {
    let fake = Arc::new(Fake::default());
    let engine = chat_engine(&fake, small_pages()).await;
    engine.hide_chat(CHAT).await.unwrap();

    engine.refresh_sidebar().await.unwrap();
    assert!(engine.sidebar().unwrap().chats.is_empty());
    engine.refresh_sidebar_full().await.unwrap();
    assert!(engine.sidebar().unwrap().chats.is_empty());

    *fake.chats.lock().unwrap() = vec![chat(
        CHAT,
        Some("Planning"),
        10_000_000,
        5,
        "user-ada",
        false,
    )];
    engine.refresh_sidebar().await.unwrap();
    assert_eq!(engine.sidebar().unwrap().chats.len(), 1);

    *fake.chats.lock().unwrap() = vec![chat(
        CHAT,
        Some("Planning"),
        10_000_000,
        5,
        "user-ada",
        false,
    )];
    engine.refresh_sidebar_full().await.unwrap();
    assert_eq!(engine.sidebar().unwrap().chats.len(), 1);
}
#[tokio::test]
async fn undo_after_chatsvc_reported_the_hide_keeps_the_chat_visible() {
    let fake = Arc::new(Fake::default());
    let engine = chat_engine(&fake, small_pages()).await;
    engine.hide_chat(CHAT).await.unwrap();
    fake.hidden_states
        .lock()
        .unwrap()
        .push((CHAT.to_owned(), true));
    engine.refresh_sidebar().await.unwrap();
    assert!(engine.sidebar().unwrap().chats.is_empty());

    engine.unhide_chat(CHAT).await.unwrap();
    assert_eq!(engine.sidebar().unwrap().chats.len(), 1);
    engine.refresh_sidebar().await.unwrap();
    assert_eq!(engine.sidebar().unwrap().chats.len(), 1);
}
#[tokio::test]
async fn deep_chats_that_chatsvc_reports_hidden_are_removed_on_refresh() {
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
    engine.load_older_chats().await.unwrap();
    assert_eq!(engine.store().chat_count().unwrap(), 8);

    fake.hidden_states
        .lock()
        .unwrap()
        .push(("19:c007@thread.v2".to_owned(), true));
    engine.refresh_sidebar().await.unwrap();
    assert_eq!(engine.store().chat_count().unwrap(), 7);
}
#[tokio::test]
async fn chat_state_actions_call_remote_and_update_the_store() {
    let fake = Arc::new(Fake::default());
    let engine = chat_engine(&fake, small_pages()).await;
    let mut events = engine.subscribe();

    engine.mark_unread(CHAT).await.unwrap();
    let last_message_millis = (base() + Duration::minutes(5)).timestamp_millis();
    assert!(fake.calls().last().unwrap().starts_with(&format!(
        "read bookmark {CHAT} {};",
        last_message_millis - 1
    )));
    let unread = engine.sidebar().unwrap().chats[0].clone();
    assert!(unread.unread);
    assert_eq!(
        unread.last_read_at.unwrap().timestamp_millis(),
        last_message_millis - 1
    );
    assert_eq!(events.try_recv().unwrap(), CoreEvent::SidebarChanged);

    engine.set_chat_muted(CHAT, true).await.unwrap();
    assert_eq!(fake.calls().last().unwrap(), &format!("mute {CHAT} true"));
    assert!(engine.sidebar().unwrap().chats[0].muted);
    assert_eq!(events.try_recv().unwrap(), CoreEvent::SidebarChanged);
    engine.set_chat_muted(CHAT, false).await.unwrap();
    assert!(!engine.sidebar().unwrap().chats[0].muted);
}
#[tokio::test]
async fn hide_removes_the_chat_and_unhide_brings_it_back() {
    let fake = Arc::new(Fake::default());
    let engine = chat_engine(&fake, small_pages()).await;
    let mut events = engine.subscribe();

    engine.hide_chat(CHAT).await.unwrap();
    assert_eq!(
        fake.calls().last().unwrap(),
        &format!("hidden at {CHAT} now")
    );
    assert!(engine.sidebar().unwrap().chats.is_empty());
    assert_eq!(events.try_recv().unwrap(), CoreEvent::SidebarChanged);

    engine.unhide_chat(CHAT).await.unwrap();
    assert_eq!(
        fake.calls().last().unwrap(),
        &format!("hidden at {CHAT} none")
    );
    assert_eq!(engine.sidebar().unwrap().chats.len(), 1);
    assert_eq!(events.try_recv().unwrap(), CoreEvent::SidebarChanged);
}
#[tokio::test]
async fn leave_removes_the_chat() {
    let fake = Arc::new(Fake::default());
    let engine = chat_engine(&fake, small_pages()).await;
    fake.set_chat_messages(vec![message(1, 5, "<p>confidential roadmap</p>")]);
    engine.fetch_newer(CHAT).await.unwrap();
    assert_eq!(
        engine
            .store()
            .search_messages("confidential", None, 10)
            .unwrap()
            .len(),
        1
    );
    let mut events = engine.subscribe();

    engine.leave_chat(CHAT).await.unwrap();
    assert_eq!(
        fake.calls().last().unwrap(),
        &format!("remove member {CHAT} {ME}")
    );
    assert!(engine.sidebar().unwrap().chats.is_empty());
    assert!(engine.store().messages(CHAT, None, 10).unwrap().is_empty());
    assert!(
        engine
            .store()
            .search_messages("confidential", None, 10)
            .unwrap()
            .is_empty()
    );
    assert_eq!(events.try_recv().unwrap(), CoreEvent::SidebarChanged);
}

#[tokio::test]
async fn remove_chat_history_purges_cached_messages_and_search_index() {
    let fake = Arc::new(Fake::default());
    let engine = chat_engine(&fake, small_pages()).await;
    fake.set_chat_messages(vec![message(1, 5, "<p>ephemeral secret</p>")]);
    engine.fetch_newer(CHAT).await.unwrap();
    assert_eq!(
        engine
            .store()
            .search_messages("ephemeral", None, 10)
            .unwrap()
            .len(),
        1
    );

    engine.remove_chat_history(CHAT).await.unwrap();

    assert!(engine.sidebar().unwrap().chats.is_empty());
    assert!(engine.store().messages(CHAT, None, 10).unwrap().is_empty());
    assert!(
        engine
            .store()
            .search_messages("ephemeral", None, 10)
            .unwrap()
            .is_empty()
    );
    assert!(engine.store().sync_state(CHAT).unwrap().is_none());
}
#[tokio::test]
async fn a_new_group_picture_is_uploaded_set_and_shown_without_a_download() {
    let fake = Arc::new(Fake::default());
    let engine = chat_engine(&fake, small_pages()).await;
    let mut events = engine.subscribe();
    let mut chosen = Vec::new();
    image::RgbaImage::new(800, 500)
        .write_to(
            &mut std::io::Cursor::new(&mut chosen),
            image::ImageFormat::Png,
        )
        .unwrap();

    let prepared = teams_core::prepare_group_picture(&chosen).unwrap();
    engine.set_chat_picture(CHAT, prepared).await.unwrap();
    assert_eq!(
        fake.calls().last().unwrap(),
        &format!("chat picture {CHAT}")
    );
    let (chat_id, jpeg) = fake.chat_pictures.lock().unwrap()[0].clone();
    assert_eq!(chat_id, CHAT);
    assert_eq!(
        image::guess_format(&jpeg).unwrap(),
        image::ImageFormat::Jpeg
    );
    let sent = image::load_from_memory(&jpeg).unwrap();
    assert_eq!((sent.width(), sent.height()), (400, 400));

    let picture =
        "https://de-prod.asyncgw.teams.microsoft.com/v1/objects/0-picture/views/avatar_fullsize";
    let chats = engine.sidebar().unwrap().chats;
    assert_eq!(chats[0].picture_url.as_deref(), Some(picture));
    let key = teams_core::chat_picture_key(picture);
    assert!(engine.avatar(&key).unwrap().bytes.starts_with(b"\x89PNG"));
    assert_eq!(
        events.try_recv().unwrap(),
        CoreEvent::AvatarsChanged {
            user_ids: vec![key.clone()]
        }
    );
    assert_eq!(events.try_recv().unwrap(), CoreEvent::SidebarChanged);
    engine.fetch_avatars(&[key]).await.unwrap();
    assert!(fake.hosted_requests.lock().unwrap().is_empty());
}
#[tokio::test]
async fn a_listing_from_before_the_change_keeps_the_picture_just_set() {
    let fake = Arc::new(Fake::default());
    let engine = chat_engine(&fake, small_pages()).await;
    let old = "https://eu-prod.asyncgw.teams.microsoft.com/v1/objects/0-old/views/avatar_fullsize";
    for chat in fake.chats.lock().unwrap().iter_mut() {
        chat.picture_url = Some(old.to_owned());
        chat.picture_known = true;
    }
    let mut chosen = Vec::new();
    image::RgbImage::new(40, 40)
        .write_to(
            &mut std::io::Cursor::new(&mut chosen),
            image::ImageFormat::Png,
        )
        .unwrap();
    let prepared = teams_core::prepare_group_picture(&chosen).unwrap();
    engine.set_chat_picture(CHAT, prepared).await.unwrap();
    engine.refresh_sidebar().await.unwrap();
    let chats = engine.sidebar().unwrap().chats;
    let chat = chats.iter().find(|chat| chat.id == CHAT).unwrap();
    assert_eq!(
        chat.picture_url.as_deref(),
        Some(
            "https://de-prod.asyncgw.teams.microsoft.com/v1/objects/0-picture/views/avatar_fullsize"
        )
    );
}
#[tokio::test]
async fn removing_a_member_drops_them_from_the_cached_chat() {
    let fake = Arc::new(Fake::default());
    let engine = chat_engine(&fake, small_pages()).await;
    let mut events = engine.subscribe();

    engine.remove_chat_member(CHAT, "user-ada").await.unwrap();
    assert_eq!(
        fake.calls().last().unwrap(),
        &format!("remove member {CHAT} user-ada")
    );
    let chats = engine.sidebar().unwrap().chats;
    let member_ids: Vec<Option<&str>> = chats[0]
        .members
        .iter()
        .map(|member| member.user_id.as_deref())
        .collect();
    assert_eq!(member_ids, [Some(ME)]);
    assert_eq!(events.try_recv().unwrap(), CoreEvent::SidebarChanged);
}
#[tokio::test]
async fn adding_members_writes_them_and_extends_the_cached_chat() {
    let fake = Arc::new(Fake::default());
    let engine = chat_engine(&fake, small_pages()).await;
    let mut events = engine.subscribe();
    let people = [store::MemberRecord {
        user_id: Some("user-bob".to_owned()),
        display_name: "Bob".to_owned(),
    }];

    engine
        .add_chat_members(CHAT, &people, chatsvc::HistoryShare::Days(7))
        .await
        .unwrap();
    assert_eq!(
        fake.calls().last().unwrap(),
        &format!("add members {CHAT} user-bob Days(7)")
    );
    let chats = engine.sidebar().unwrap().chats;
    assert!(
        chats[0]
            .members
            .iter()
            .any(|member| member.user_id.as_deref() == Some("user-bob"))
    );
    assert_eq!(events.try_recv().unwrap(), CoreEvent::SidebarChanged);
}
#[tokio::test]
async fn hiding_the_notes_chat_writes_the_chatsvc_hide_time_and_undo_clears_it() {
    let fake = Arc::new(Fake::default());
    list_notes_chat(&fake, 20);
    fake.set_chat_messages(vec![own_note(1, 20, "<p>plan</p>")]);
    let engine = engine_with(&fake, small_pages());
    engine.refresh_sidebar().await.unwrap();

    engine.hide_chat(NOTES_CHAT_ID).await.unwrap();
    assert!(engine.store().chat(NOTES_CHAT_ID).unwrap().is_none());
    engine.unhide_chat(NOTES_CHAT_ID).await.unwrap();

    let calls = fake.calls();
    let hides: Vec<&String> = calls
        .iter()
        .filter(|call| call.starts_with("hidden at ") || call.starts_with("hide"))
        .collect();
    assert_eq!(
        hides,
        ["hidden at 48:notes now", "hidden at 48:notes none"],
        "{calls:?}"
    );
    assert!(engine.store().chat(NOTES_CHAT_ID).unwrap().is_some());
}
