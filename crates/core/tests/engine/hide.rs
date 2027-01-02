use std::sync::Arc;

use chrono::Duration;
use teams_core::{CoreEvent, Error, NOTES_CHAT_ID, SyncConfig, SyncEngine};

use super::common::*;
use super::messages::{list_notes_chat, own_note};
use super::pages::numbered_chats;

async fn first_message_reappears(engine: &SyncEngine<Handle>, fake: &Fake, id: &str) {
    assert!(engine.store().chat(id).unwrap().is_none());
    let mut first = chat(id, None, 1, 0, "user-ada", false);
    first.last_message_preview.as_mut().unwrap().body = message(1, 1, "Hello").body;
    *fake.chats.lock().unwrap() = vec![first];
    engine.refresh_sidebar().await.unwrap();
    let chats = engine.sidebar().unwrap().chats;
    assert_eq!(chats[0].id, id);
    assert_eq!(chats[0].last_message_preview.as_deref(), Some("Hello"));
}

#[tokio::test]
async fn hide_missing_one_on_one_removes_only_the_local_chat() {
    let fake = Arc::new(Fake::default());
    let engine = engine_with(&fake, small_pages());
    let id = engine.create_one_on_one("user-ada").await.unwrap();
    let mut events = engine.subscribe();
    *fake.next_hide_error.lock().unwrap() = Some(missing_thread());

    engine.hide_chat(&id).await.unwrap();
    assert_eq!(events.try_recv().unwrap(), CoreEvent::SidebarChanged);
    assert_eq!(fake.calls().last().unwrap(), &format!("hidden at {id} now"));
    first_message_reappears(&engine, &fake, &id).await;
}

#[tokio::test]
async fn clear_missing_one_on_one_removes_only_the_local_chat() {
    let fake = Arc::new(Fake::default());
    let engine = engine_with(&fake, small_pages());
    let id = engine.create_one_on_one("user-ada").await.unwrap();
    let mut events = engine.subscribe();
    *fake.next_clear_history_error.lock().unwrap() = Some(missing_thread());

    engine.remove_chat_history(&id).await.unwrap();
    assert_eq!(events.try_recv().unwrap(), CoreEvent::SidebarChanged);
    assert!(
        fake.calls()
            .last()
            .unwrap()
            .starts_with(&format!("clear history {id} "))
    );
    first_message_reappears(&engine, &fake, &id).await;
}

#[tokio::test]
async fn hide_and_clear_preserve_errors_for_existing_chats_groups_and_other_failures() {
    let fake = Arc::new(Fake::default());
    let engine = engine_with(&fake, small_pages());
    let store = engine.store();
    let empty = engine.create_one_on_one("user-ada").await.unwrap();
    let cached = engine.create_one_on_one("user-bob").await.unwrap();
    let synced = engine.create_one_on_one("user-cal").await.unwrap();
    let preview = engine.create_one_on_one("user-dan").await.unwrap();
    let deleted = "19:user-eve_user-me@unq.gbl.spaces";
    let sender = "19:user-fay_user-me@unq.gbl.spaces";
    let unstored = "19:user-gus_user-me@unq.gbl.spaces";
    store
        .upsert_messages(&[store::MessageRecord {
            conversation_id: cached.clone(),
            message_id: "first".into(),
            created_at: base(),
            ..Default::default()
        }])
        .unwrap();
    store
        .set_sync_state(&synced, &store::SyncState::default())
        .unwrap();
    let mut listed = store.chat(&preview).unwrap().unwrap();
    listed.last_message_preview = Some("Hello".into());
    store
        .upsert_chats(&[
            listed,
            store::ChatRecord {
                id: deleted.into(),
                kind: "oneOnOne".into(),
                last_message_deleted: true,
                ..Default::default()
            },
            store::ChatRecord {
                id: sender.into(),
                kind: "oneOnOne".into(),
                last_message_sender_id: Some("user-fay".into()),
                ..Default::default()
            },
            store::ChatRecord {
                id: CHAT.into(),
                kind: "group".into(),
                ..Default::default()
            },
        ])
        .unwrap();

    for id in [
        cached.as_str(),
        &synced,
        &preview,
        deleted,
        sender,
        CHAT,
        unstored,
    ] {
        *fake.next_hide_error.lock().unwrap() = Some(missing_thread());
        *fake.next_clear_history_error.lock().unwrap() = Some(missing_thread());
        assert!(engine.hide_chat(id).await.unwrap_err().is_missing_thread());
        assert!(
            engine
                .remove_chat_history(id)
                .await
                .unwrap_err()
                .is_missing_thread()
        );
        assert_eq!(store.chat(id).unwrap().is_some(), id != unstored);
    }
    let unavailable = || {
        chatsvc::Error::Session(session::Error::api(503, "chatsvc", serde_json::json!({}))).into()
    };
    *fake.next_hide_error.lock().unwrap() = Some(unavailable());
    *fake.next_clear_history_error.lock().unwrap() = Some(unavailable());
    for result in [
        engine.hide_chat(&empty).await,
        engine.remove_chat_history(&empty).await,
    ] {
        assert!(matches!(
            result,
            Err(Error::Graph(graph::Error::Session(session::Error::Api {
                status: 503,
                ..
            })))
        ));
    }
    assert!(store.chat(&empty).unwrap().is_some());
}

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

fn stored_ids(engine: &SyncEngine<Handle>) -> Vec<String> {
    let messages = engine.store().messages(CHAT, None, 100).unwrap();
    messages
        .into_iter()
        .map(|record| record.message_id)
        .collect()
}

/// The service still lists the removed messages when a newer one brings the chat back.
async fn only_a_newer_message_shows(engine: &SyncEngine<Handle>, fake: &Fake) {
    let mut messages = numbered(9);
    messages.push(message(10, 60, "<p>hello again</p>"));
    fake.set_chat_messages(messages);
    *fake.chats.lock().unwrap() = vec![chat(CHAT, Some("Planning"), 60, 5, "user-ada", false)];
    engine.refresh_sidebar_full().await.unwrap();
    engine.fetch_newer(CHAT).await.unwrap();
    assert_eq!(stored_ids(engine), ["m0010"]);
    assert!(engine.load_older(CHAT).await.unwrap().is_empty());
    assert_eq!(stored_ids(engine), ["m0010"]);
    assert!(!engine.store().sync_state(CHAT).unwrap().unwrap().has_more);
}

#[tokio::test]
async fn a_removed_history_leaves_the_computer_and_stays_away() {
    let fake = Arc::new(Fake::default());
    fake.set_chat_messages(numbered(9));
    let engine = chat_engine(&fake, small_pages()).await;
    engine.fetch_newer(CHAT).await.unwrap();
    engine.load_older(CHAT).await.unwrap();
    assert!(!stored_ids(&engine).is_empty());

    let last = base() + Duration::minutes(9);
    engine.store().touch_chat_time(CHAT, last).unwrap();
    // The menu takes the row off the list first, so the time is read before that.
    let listed_at = engine.store().newest_listed_at(CHAT).unwrap();
    engine.store().remove_chats(&[CHAT.to_owned()]).unwrap();
    let mut events = engine.subscribe();
    engine
        .remove_chat_history_until(CHAT, listed_at)
        .await
        .unwrap();
    assert_eq!(
        fake.calls().last().unwrap(),
        &format!("clear history {CHAT} {}", last.timestamp_millis() + 1)
    );
    assert_eq!(
        events.try_recv().unwrap(),
        CoreEvent::MessagesChanged {
            conversation_id: CHAT.to_owned()
        }
    );
    assert!(stored_ids(&engine).is_empty());
    only_a_newer_message_shows(&engine, &fake).await;
    *fake.window_answer.lock().unwrap() = Some(chatsvc::MessageWindow {
        message_ids: vec!["m0003".into()],
        older_cursor: Some("100".into()),
        newer_cursor: None,
    });
    let window = engine.load_window(CHAT, "m0003").await.unwrap();
    assert!(window.records.is_empty() && window.oldest.is_none());
}

#[tokio::test]
async fn a_history_removed_in_another_client_leaves_this_computer_too() {
    let fake = Arc::new(Fake::default());
    fake.set_chat_messages(numbered(9));
    let engine = chat_engine(&fake, small_pages()).await;
    engine.fetch_newer(CHAT).await.unwrap();

    let cleared = base() + Duration::minutes(9);
    fake.cleared_histories
        .lock()
        .unwrap()
        .insert(CHAT.to_owned(), cleared.timestamp_millis() + 1);
    // A chat past the listing's first page, which the refresh does not read again.
    *fake.chats.lock().unwrap() = vec![chat("19:other", Some("Other"), 70, 5, ME, false)];
    let store = engine.store();
    engine.refresh_sidebar().await.unwrap();
    assert!(store.chat(CHAT).unwrap().is_none());
    assert!(stored_ids(&engine).is_empty());
    only_a_newer_message_shows(&engine, &fake).await;
}

#[tokio::test]
async fn a_retention_policy_empties_a_chat_and_leaves_it_listed() {
    let fake = Arc::new(Fake::default());
    fake.set_chat_messages(numbered(9));
    let engine = chat_engine(&fake, small_pages()).await;
    engine.fetch_newer(CHAT).await.unwrap();
    let until = base() + Duration::minutes(9);
    fake.retention
        .lock()
        .unwrap()
        .insert(CHAT.to_owned(), until.timestamp_millis() + 1);
    engine.refresh_sidebar().await.unwrap();
    assert!(engine.store().chat(CHAT).unwrap().is_some());
    assert!(stored_ids(&engine).is_empty());
    engine.fetch_newer(CHAT).await.unwrap();
    assert!(stored_ids(&engine).is_empty());
}

#[tokio::test]
async fn the_chat_list_never_shows_a_removed_message() {
    let fake = Arc::new(Fake::default());
    fake.set_chat_messages(numbered(9));
    let engine = chat_engine(&fake, small_pages()).await;
    let store = engine.store();
    let last = base() + Duration::minutes(9);
    store.touch_chat_time(CHAT, last).unwrap();
    let mut listed = store.chat(CHAT).unwrap().unwrap();
    engine.remove_chat_history(CHAT).await.unwrap();

    // A call brings the chat back, without a line of its own.
    listed.last_message_at = Some(last);
    listed.last_message_preview = None;
    listed.preview_at = None;
    store.upsert_chats(&[listed]).unwrap();
    engine
        .fill_unknown_lines(std::time::Duration::ZERO, || true)
        .await;
    assert_eq!(
        store.chat(CHAT).unwrap().unwrap().last_message_preview,
        None
    );
}

#[tokio::test]
async fn a_history_that_could_not_be_removed_stays() {
    let fake = Arc::new(Fake::default());
    fake.set_chat_messages(numbered(3));
    let engine = chat_engine(&fake, small_pages()).await;
    engine.fetch_newer(CHAT).await.unwrap();
    let before = stored_ids(&engine);
    *fake.next_clear_history_error.lock().unwrap() = Some(
        chatsvc::Error::Session(session::Error::api(503, "chatsvc", serde_json::json!({}))).into(),
    );
    engine.remove_chat_history(CHAT).await.unwrap_err();
    assert_eq!(stored_ids(&engine), before);
}

#[tokio::test]
async fn a_left_chat_leaves_no_message_and_loads_anew_when_joined_again() {
    let fake = Arc::new(Fake::default());
    fake.set_chat_messages(numbered(3));
    let engine = chat_engine(&fake, small_pages()).await;
    engine.fetch_newer(CHAT).await.unwrap();
    let before = stored_ids(&engine);

    engine.leave_chat(CHAT).await.unwrap();
    assert!(stored_ids(&engine).is_empty());
    assert!(engine.store().sync_state(CHAT).unwrap().is_none());

    *fake.chats.lock().unwrap() = vec![chat(CHAT, Some("Planning"), 60, 5, "user-ada", false)];
    engine.refresh_sidebar_full().await.unwrap();
    engine.fetch_newer(CHAT).await.unwrap();
    assert_eq!(stored_ids(&engine), before);
}

#[tokio::test]
async fn a_chat_left_in_another_client_keeps_no_message_here() {
    for (hidden, still_listed) in [(false, true), (true, true), (false, false)] {
        let fake = Arc::new(Fake::default());
        fake.set_chat_messages(numbered(3));
        let engine = chat_engine(&fake, small_pages()).await;
        engine.fetch_newer(CHAT).await.unwrap();
        engine.refresh_sidebar_full().await.unwrap();
        assert!(!stored_ids(&engine).is_empty());

        let mut left = chat(CHAT, Some("Planning"), 60, 5, "user-ada", false);
        left.writing = Some("not_member".to_owned());
        *fake.chats.lock().unwrap() = if still_listed { vec![left] } else { Vec::new() };
        if hidden {
            engine.hide_chat(CHAT).await.unwrap();
        }
        engine.refresh_sidebar_full().await.unwrap();
        assert!(stored_ids(&engine).is_empty(), "{hidden} {still_listed}");

        if still_listed && !hidden {
            // Teams still shows what was written up to the departure.
            engine.fetch_newer(CHAT).await.unwrap();
            assert!(!stored_ids(&engine).is_empty());
        }
    }
}

#[tokio::test]
async fn a_left_chat_on_screen_and_a_hidden_one_keep_their_messages() {
    for opened in [true, false] {
        let fake = Arc::new(Fake::default());
        fake.set_chat_messages(numbered(3));
        let engine = chat_engine(&fake, small_pages()).await;
        engine.fetch_newer(CHAT).await.unwrap();
        if opened {
            engine.refresh_receipts(CHAT).await.unwrap();
            fake.chats.lock().unwrap()[0].writing = Some("not_member".to_owned());
        } else {
            engine.hide_chat(CHAT).await.unwrap();
        }
        engine.refresh_sidebar_full().await.unwrap();
        assert!(!stored_ids(&engine).is_empty(), "opened: {opened}");
    }
}

#[tokio::test]
async fn leave_removes_the_chat() {
    let fake = Arc::new(Fake::default());
    let engine = chat_engine(&fake, small_pages()).await;
    let mut events = engine.subscribe();

    engine.leave_chat(CHAT).await.unwrap();
    assert_eq!(
        fake.calls().iter().rev().nth(1).unwrap(),
        &format!("remove member {CHAT} {ME}")
    );
    assert!(
        fake.calls()
            .last()
            .unwrap()
            .starts_with(&format!("hidden at {CHAT} "))
    );
    engine.refresh_sidebar_full().await.unwrap();
    assert!(engine.sidebar().unwrap().chats.is_empty());
    assert_eq!(events.try_recv().unwrap(), CoreEvent::SidebarChanged);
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
async fn removing_the_group_picture_shows_the_default_avatar_and_a_stale_listing_keeps_it_gone() {
    let fake = Arc::new(Fake::default());
    let engine = chat_engine(&fake, small_pages()).await;
    let old = "https://eu-prod.asyncgw.teams.microsoft.com/v1/objects/0-old/views/avatar_fullsize";
    for chat in fake.chats.lock().unwrap().iter_mut() {
        chat.picture_url = Some(old.to_owned());
        chat.picture_known = true;
    }
    engine.refresh_sidebar().await.unwrap();
    let chats = engine.sidebar().unwrap().chats;
    assert_eq!(
        chats
            .iter()
            .find(|chat| chat.id == CHAT)
            .unwrap()
            .picture_url
            .as_deref(),
        Some(old)
    );

    engine.remove_chat_picture(CHAT).await.unwrap();
    assert_eq!(
        fake.calls().last().unwrap(),
        &format!("remove chat picture {CHAT}")
    );
    let chats = engine.sidebar().unwrap().chats;
    assert_eq!(
        chats
            .iter()
            .find(|chat| chat.id == CHAT)
            .unwrap()
            .picture_url,
        None
    );
    // The fake listing still carries the old picture, as one from before the removal would.
    engine.refresh_sidebar().await.unwrap();
    let chats = engine.sidebar().unwrap().chats;
    assert_eq!(
        chats
            .iter()
            .find(|chat| chat.id == CHAT)
            .unwrap()
            .picture_url,
        None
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
async fn a_notes_chat_hidden_in_teams_keeps_its_messages() {
    let fake = Arc::new(Fake::default());
    list_notes_chat(&fake, 20);
    fake.set_chat_messages(vec![own_note(1, 20, "<p>plan</p>")]);
    let engine = engine_with(&fake, small_pages());
    engine.refresh_sidebar_full().await.unwrap();
    let store = engine.store();
    let notes = || store.messages(NOTES_CHAT_ID, None, 9).unwrap().len();
    assert_eq!(notes(), 1);

    fake.read_states.lock().unwrap().clear();
    engine.refresh_sidebar_full().await.unwrap();
    assert!(store.chat(NOTES_CHAT_ID).unwrap().is_none());
    assert_eq!(notes(), 1);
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

#[tokio::test]
async fn a_copy_ban_is_remembered_until_teams_lifts_it() {
    let fake = Arc::new(Fake::default());
    let engine = chat_engine(&fake, small_pages()).await;
    let blocked = || teams_core::copy_blocked(engine.store(), CHAT);
    assert!(!engine.refresh_copy_block(CHAT).await.unwrap());
    assert!(!blocked());

    *fake.copy_blocked.lock().unwrap() = true;
    assert!(engine.refresh_copy_block(CHAT).await.unwrap());
    assert!(blocked());

    *fake.copy_blocked.lock().unwrap() = false;
    engine.refresh_copy_block(CHAT).await.unwrap();
    assert!(!blocked());
}
