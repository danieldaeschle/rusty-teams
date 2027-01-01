use std::sync::Arc;

use chrono::{DateTime, Duration};
use graph::{Chat, Message, Team};
use serde_json::json;
use store::{ChannelLayoutRecord, ChannelRecord, Store, TeamLayoutRecord, TeamRecord};
use teams_core::{CoreEvent, RemotePage, SyncConfig, SyncEngine};

use super::channels::{channel_engine, thread};
use super::common::*;
use super::folders::FakeFolders;
use super::presence::ids;

#[tokio::test]
async fn refresh_sidebar_fills_chats_teams_and_channels() {
    let fake = Arc::new(Fake::default());
    *fake.chats.lock().unwrap() = vec![
        chat("19:read@thread.v2", Some("Read"), 10, 10, "user-ada", false),
        chat("19:unread@thread.v2", None, 30, 10, "user-ada", false),
        chat("19:mine@thread.v2", Some("Mine"), 20, 5, ME, false),
        chat(
            "19:hidden@thread.v2",
            Some("Hidden"),
            40,
            1,
            "user-ada",
            true,
        ),
    ];
    *fake.teams.lock().unwrap() =
        vec![serde_json::from_value(json!({"id": "team-1", "displayName": "Squad"})).unwrap()];
    let engine = engine_with(&fake, SyncConfig::default());
    let mut events = engine.subscribe();

    let summary = engine.refresh_sidebar().await.unwrap();
    assert_eq!(
        (
            summary.chats,
            summary.teams,
            summary.channels,
            summary.failed_teams
        ),
        (4, 1, 1, 0)
    );
    let sent: Vec<CoreEvent> = std::iter::from_fn(|| events.try_recv().ok()).collect();
    assert!(sent.contains(&CoreEvent::SidebarChanged), "{sent:?}");

    let sidebar = engine.sidebar().unwrap();
    let order: Vec<(&str, bool)> = sidebar
        .chats
        .iter()
        .map(|chat| (chat.title.as_str(), chat.unread))
        .collect();
    assert_eq!(
        order,
        [("Ada Example", true), ("Mine", false), ("Read", false)]
    );
    assert_eq!(sidebar.chats[0].kind, "oneOnOne");
    assert_eq!(sidebar.chats[1].member_summary, "Ada Example");
    assert_eq!(sidebar.teams[0].channels[0].name, "General");
}
#[tokio::test]
async fn channel_unread_comes_from_the_read_horizon_and_opening_marks_it_read() {
    let fake = Arc::new(Fake::default());
    *fake.teams.lock().unwrap() =
        vec![serde_json::from_value(json!({"id": "team-1", "displayName": "Squad"})).unwrap()];
    fake.read_states.lock().unwrap().push((
        CHANNEL.to_owned(),
        chatsvc::ReadHorizon {
            consumed_until_ms: 5,
            last_message_ms: 9,
            last_message_from: Some("8:orgid:user-ada".to_owned()),
            ..chatsvc::ReadHorizon::default()
        },
    ));
    let engine = engine_with(&fake, SyncConfig::default());
    engine.refresh_sidebar().await.unwrap();
    engine.refresh_sidebar().await.unwrap();
    let channel = engine.store().channel(CHANNEL).unwrap().unwrap();
    assert!(channel.unread);
    assert_eq!(channel.last_message_at, DateTime::from_timestamp_millis(9));

    engine.mark_read(CHANNEL).await.unwrap();

    assert!(!engine.store().channel(CHANNEL).unwrap().unwrap().unread);
    let call = (fake.calls().into_iter())
        .find(|call| call.starts_with("read horizon "))
        .unwrap();
    assert!(
        call.starts_with(&format!("read horizon {CHANNEL} 9;")),
        "{call}"
    );
    assert!(call.ends_with(";0"), "{call}");
}
#[tokio::test]
async fn a_recent_refresh_keeps_what_only_the_full_one_lists() {
    let fake = Arc::new(Fake::default());
    fake.read_states.lock().unwrap().push((
        CHANNEL.to_owned(),
        chatsvc::ReadHorizon {
            consumed_until_ms: 5,
            last_message_ms: 9,
            last_message_from: Some("8:orgid:user-ada".to_owned()),
            ..chatsvc::ReadHorizon::default()
        },
    ));
    fake.activity_feed.lock().unwrap().items = vec![chatsvc::ActivityItem {
        message_id: "1".to_owned(),
        activity_id: "1".to_owned(),
        activity_type: "mention".to_owned(),
        activity_subtype: "person".to_owned(),
        source_thread_id: CHANNEL.to_owned(),
        timestamp_ms: 8,
        version_ms: 8,
        ..chatsvc::ActivityItem::default()
    }];
    fake.old_states.lock().unwrap().push(CHANNEL.to_owned());
    let engine = channel_engine(&fake).await;
    let mentions = || {
        engine.store().sidebar().unwrap().teams[0]
            .channel_mentions(CHANNEL)
            .personal
    };
    // Nothing is known yet, so the first one reads everything.
    engine.refresh_recent_sidebar().await.unwrap();
    assert!(engine.store().channel(CHANNEL).unwrap().unwrap().unread);
    assert_eq!(mentions(), 1);
    engine.refresh_recent_sidebar().await.unwrap();
    assert!(engine.store().channel(CHANNEL).unwrap().unwrap().unread);
    assert_eq!(mentions(), 1);

    engine.mark_read(CHANNEL).await.unwrap();
    engine.refresh_recent_sidebar().await.unwrap();
    assert!(!engine.store().channel(CHANNEL).unwrap().unwrap().unread);
    assert_eq!(mentions(), 0);
}
#[tokio::test]
async fn a_listing_says_which_chats_changed_without_a_new_message() {
    let fake = Arc::new(Fake::default());
    let changed = |id: &str, minute: i64| graph::Chat {
        last_change_date_time: Some(base() + Duration::minutes(minute)),
        ..chat(id, Some("Planning"), 5, 5, ME, false)
    };
    *fake.chats.lock().unwrap() = vec![changed(CHAT, 20), changed("19:quiet@thread.v2", 5)];
    let engine = engine_with(&fake, SyncConfig::default());
    engine.refresh_sidebar().await.unwrap();
    let since = engine.chats_changed_since(base() + Duration::minutes(10));
    assert_eq!(since, [CHAT.to_owned()].into());
}

#[tokio::test]
async fn a_listing_reads_on_while_a_page_ends_with_newer_changes() {
    let fake = Arc::new(Fake::default());
    let changed = |id: &str, minute: i64| graph::Chat {
        last_change_date_time: Some(base() + Duration::minutes(minute)),
        ..chat(id, Some("Planning"), 5, 5, ME, false)
    };
    let ids = ["19:a@thread.v2", "19:b@thread.v2", "19:c@thread.v2"];
    let list = |minutes: [i64; 3]| -> Vec<_> {
        let rows = ids.iter().zip(minutes);
        rows.map(|(id, minute)| changed(id, minute)).collect()
    };
    let config = SyncConfig {
        chat_page_size: 1,
        ..SyncConfig::default()
    };
    let engine = engine_with(&fake, config);
    *fake.chats.lock().unwrap() = list([8, 7, 6]);
    assert_eq!(engine.refresh_sidebar().await.unwrap().chat_pages, 3);
    assert_eq!(engine.refresh_sidebar().await.unwrap().chat_pages, 1);

    // Two edits without a new message: the second is on the next page.
    *fake.chats.lock().unwrap() = list([21, 20, 6]);
    *fake.chats_fail.lock().unwrap() = true;
    engine.refresh_sidebar().await.unwrap_err();
    *fake.chats_fail.lock().unwrap() = false;
    assert_eq!(engine.refresh_sidebar().await.unwrap().chat_pages, 3);
    let since = engine.chats_changed_since(base() + Duration::minutes(10));
    assert_eq!(since, ids[..2].iter().map(|id| id.to_string()).collect());
}

#[tokio::test]
async fn refresh_sidebar_marks_muted_chats_and_keeps_flags_when_the_lookup_fails() {
    let fake = Arc::new(Fake::default());
    *fake.chats.lock().unwrap() = vec![chat(CHAT, Some("Planning"), 5, 5, ME, false)];
    fake.muted_states
        .lock()
        .unwrap()
        .push((CHAT.to_owned(), true));
    let engine = engine_with(&fake, SyncConfig::default());
    assert!(engine.refresh_sidebar().await.unwrap().marks_read);
    assert!(engine.sidebar().unwrap().chats[0].muted);

    *fake.muted_fails.lock().unwrap() = true;
    fake.muted_states.lock().unwrap().clear();
    let mut events = engine.subscribe();
    assert!(!engine.refresh_sidebar().await.unwrap().marks_read);
    assert!(engine.sidebar().unwrap().chats[0].muted);
    let mut reported = false;
    while let Ok(event) = events.try_recv() {
        reported |= matches!(event, CoreEvent::Error { .. });
    }
    assert!(reported);

    *fake.muted_fails.lock().unwrap() = false;
    engine.refresh_sidebar().await.unwrap();
    assert!(engine.sidebar().unwrap().chats[0].muted);

    fake.muted_states
        .lock()
        .unwrap()
        .push((CHAT.to_owned(), false));
    engine.refresh_sidebar().await.unwrap();
    assert!(!engine.sidebar().unwrap().chats[0].muted);
}
#[tokio::test]
async fn failing_channel_listing_is_reported_not_fatal() {
    let fake = Arc::new(Fake::default());
    *fake.teams.lock().unwrap() = vec![
        serde_json::from_value(json!({"id": "team-ok", "displayName": "Fine"})).unwrap(),
        serde_json::from_value(json!({"id": "team-bad", "displayName": "Broken"})).unwrap(),
    ];
    *fake.failing_team.lock().unwrap() = Some("team-bad".to_owned());
    let engine = engine_with(&fake, SyncConfig::default());
    let mut events = engine.subscribe();
    let summary = engine.refresh_sidebar().await.unwrap();
    assert_eq!(
        (summary.teams, summary.channels, summary.failed_teams),
        (2, 1, 1)
    );
    let sent: Vec<CoreEvent> = std::iter::from_fn(|| events.try_recv().ok()).collect();
    assert!(
        sent.iter()
            .any(|event| matches!(event, CoreEvent::Error { .. })),
        "{sent:?}"
    );
    assert!(sent.contains(&CoreEvent::SidebarChanged), "{sent:?}");
}
fn many_chats(count: i64) -> Vec<Chat> {
    (1..=count)
        .map(|index| {
            chat(
                &format!("19:c{index:03}@thread.v2"),
                Some("Topic"),
                index,
                index,
                "user-ada",
                false,
            )
        })
        .collect()
}
#[tokio::test]
async fn warm_refresh_stops_after_the_first_unchanged_page() {
    let fake = Arc::new(Fake::default());
    *fake.chats.lock().unwrap() = many_chats(120);
    let engine = engine_with(
        &fake,
        SyncConfig {
            chat_page_size: 25,
            ..SyncConfig::default()
        },
    );
    let cold = engine.refresh_sidebar().await.unwrap();
    assert!(cold.full_chat_refresh);
    assert_eq!(cold.chat_pages, 5);
    assert_eq!(engine.store().chat_count().unwrap(), 120);

    *fake.chat_page_calls.lock().unwrap() = 0;
    *fake.team_calls.lock().unwrap() = 0;
    let warm = engine.refresh_sidebar().await.unwrap();
    assert!(!warm.full_chat_refresh);
    assert_eq!(warm.chat_pages, 1);
    assert_eq!(*fake.chat_page_calls.lock().unwrap(), 1);
    assert_eq!(*fake.team_calls.lock().unwrap(), 0);
    assert!(!warm.teams_refreshed);
}
#[tokio::test]
async fn warm_refresh_walks_on_while_pages_hold_new_activity() {
    let fake = Arc::new(Fake::default());
    *fake.chats.lock().unwrap() = many_chats(120);
    let engine = engine_with(
        &fake,
        SyncConfig {
            chat_page_size: 25,
            ..SyncConfig::default()
        },
    );
    engine.refresh_sidebar().await.unwrap();

    let mut chats = many_chats(120);
    for chat in chats.iter_mut().take(30) {
        *chat = self::chat(&chat.id.clone(), Some("Topic"), 500, 1, "user-ada", false);
    }
    *fake.chats.lock().unwrap() = chats;
    *fake.chat_page_calls.lock().unwrap() = 0;
    let warm = engine.refresh_sidebar().await.unwrap();
    assert_eq!(warm.chat_pages, 3);
}
fn departed(chat: &mut Chat, minutes: i64) {
    let preview = chat.last_message_preview.as_mut().unwrap();
    preview.created_date_time = Some(base() + Duration::minutes(minutes));
    preview.message_type = Some("systemEventMessage".to_owned());
    preview.event_detail = Some(json!({
        "@odata.type": "#microsoft.graph.membersLeftEventMessageDetail",
        "members": [{"id": "user-ada"}],
    }));
}
#[tokio::test]
async fn warm_refresh_walks_on_once_for_a_listed_departure() {
    let fake = Arc::new(Fake::default());
    *fake.chats.lock().unwrap() = many_chats(120);
    let engine = engine_with(
        &fake,
        SyncConfig {
            chat_page_size: 25,
            ..SyncConfig::default()
        },
    );
    engine.refresh_sidebar().await.unwrap();

    let mut chats = many_chats(120);
    departed(&mut chats[0], 500);
    *fake.chats.lock().unwrap() = chats;
    // A new departure is new activity once; the store keeps the chat's time, so only the engine
    // remembers it was seen.
    for pages in [2, 1, 1] {
        *fake.chat_page_calls.lock().unwrap() = 0;
        let warm = engine.refresh_sidebar().await.unwrap();
        assert_eq!(warm.chat_pages, pages);
    }
}
#[tokio::test]
async fn warm_refresh_reaches_new_messages_behind_a_page_of_departures() {
    let fake = Arc::new(Fake::default());
    *fake.chats.lock().unwrap() = many_chats(120);
    let engine = engine_with(
        &fake,
        SyncConfig {
            chat_page_size: 25,
            ..SyncConfig::default()
        },
    );
    engine.refresh_sidebar().await.unwrap();

    let mut chats = many_chats(120);
    for chat in chats.iter_mut().take(25) {
        departed(chat, 600);
    }
    let id = chats[30].id.clone();
    chats[30] = self::chat(&id, Some("Topic"), 500, 1, "user-ada", false);
    *fake.chats.lock().unwrap() = chats;
    *fake.chat_page_calls.lock().unwrap() = 0;
    let warm = engine.refresh_sidebar().await.unwrap();
    assert_eq!(warm.chat_pages, 3);
    let stored = engine
        .store()
        .chat_last_message_times(std::slice::from_ref(&id))
        .unwrap();
    assert_eq!(stored[&id], Some(base() + Duration::minutes(500)));
    *fake.chat_page_calls.lock().unwrap() = 0;
    assert_eq!(engine.refresh_sidebar().await.unwrap().chat_pages, 1);
}
#[tokio::test]
async fn full_refresh_prunes_chats_the_user_left() {
    let fake = Arc::new(Fake::default());
    *fake.chats.lock().unwrap() = many_chats(5);
    let engine = engine_with(&fake, SyncConfig::default());
    engine.refresh_sidebar().await.unwrap();
    assert_eq!(engine.store().chat_count().unwrap(), 5);

    *fake.chats.lock().unwrap() = many_chats(3);
    engine.refresh_sidebar_full().await.unwrap();
    assert_eq!(engine.store().chat_count().unwrap(), 3);
}
#[tokio::test]
async fn teams_refresh_is_skipped_inside_the_interval() {
    let fake = Arc::new(Fake::default());
    *fake.teams.lock().unwrap() =
        vec![serde_json::from_value(json!({"id": "team-1", "displayName": "Squad"})).unwrap()];
    let engine = engine_with(&fake, SyncConfig::default());
    assert!(engine.refresh_sidebar().await.unwrap().teams_refreshed);
    assert!(!engine.refresh_sidebar().await.unwrap().teams_refreshed);
    assert!(engine.refresh_sidebar_full().await.unwrap().teams_refreshed);
    assert_eq!(*fake.team_calls.lock().unwrap(), 2);
}
#[tokio::test]
async fn a_message_in_a_channel_not_yet_listed_lists_the_teams_again() {
    let fake = Arc::new(Fake::default());
    *fake.team_threads.lock().unwrap() = vec![CHANNEL.to_owned()];
    *fake.channel_pages.lock().unwrap() = vec![vec![thread(30, 30, 1)]];
    let engine = engine_with(&fake, small_pages());
    *fake.teams.lock().unwrap() =
        vec![serde_json::from_value(json!({"id": "team-1", "displayName": "Squad"})).unwrap()];

    engine.fetch_newer(CHANNEL).await.unwrap();

    assert_eq!(*fake.team_calls.lock().unwrap(), 1);
    let sidebar = engine.sidebar().unwrap();
    assert!(sidebar.chats.iter().all(|chat| chat.id != CHANNEL));
    assert_eq!(sidebar.teams[0].channels[0].id, CHANNEL);
}
#[tokio::test]
async fn a_channel_stored_as_a_chat_leaves_the_chats_when_the_teams_list_it() {
    let fake = Arc::new(Fake::default());
    let engine = channel_engine(&fake).await;
    engine
        .store()
        .upsert_chats(&[store::ChatRecord {
            id: CHANNEL.into(),
            ..Default::default()
        }])
        .unwrap();

    engine.refresh_sidebar_full().await.unwrap();

    assert!(
        engine
            .sidebar()
            .unwrap()
            .chats
            .iter()
            .all(|chat| chat.id != CHANNEL)
    );
}
#[tokio::test]
async fn new_chats_are_cached_and_people_are_searched() {
    let fake = Arc::new(Fake::default());
    let engine = engine_with(&fake, SyncConfig::default());
    let one_on_one = engine.create_one_on_one("user-ada").await.unwrap();
    let group = engine
        .create_group(
            &["user-ada".to_owned(), "user-bob".to_owned()],
            Some("Crew"),
        )
        .await
        .unwrap();
    assert_eq!(
        (one_on_one.as_str(), group.as_str()),
        ("19:user-ada_user-me@unq.gbl.spaces", "19:group@thread.v2")
    );
    assert_eq!(engine.store().chat_count().unwrap(), 2);
    assert_eq!(
        fake.calls().last().unwrap(),
        &format!("group {ME} user-ada,user-bob Some(\"Crew\")")
    );
    assert_eq!(engine.search_people("ada").await.unwrap().len(), 1);
}
fn chat_with_preview(
    id: &str,
    minute: i64,
    content_type: &str,
    content: &str,
    deleted: bool,
) -> Chat {
    let mut chat = chat(id, Some("Planning"), minute, 0, "user-ada", false);
    let preview = chat.last_message_preview.as_mut().unwrap();
    preview.body = Some(graph::Body {
        content_type: content_type.to_owned(),
        content: Some(content.to_owned()),
    });
    preview.from =
        serde_json::from_value(json!({"user": {"id": "user-ada", "displayName": "Ada Example"}}))
            .unwrap();
    preview.message_type = Some("message".to_owned());
    if deleted {
        preview.deleted_date_time = Some(base());
    }
    chat
}
#[tokio::test]
async fn sidebar_sync_fills_the_last_message_preview() {
    let fake = Arc::new(Fake::default());
    *fake.chats.lock().unwrap() = vec![
        chat_with_preview(
            "c-html",
            5,
            "html",
            "<p>Hello <b>team</b></p><p>second</p>",
            false,
        ),
        chat_with_preview("c-gone", 4, "html", "<p>secret</p>", true),
        chat_with_preview("c-image", 3, "html", "<p><img src=\"x\"></p>", false),
        chat_with_preview("c-text", 2, "text", &"x".repeat(500), false),
    ];
    let engine = engine_with(&fake, SyncConfig::default());
    engine.refresh_sidebar().await.unwrap();
    let chats = engine.sidebar().unwrap().chats;
    let by_id = |id: &str| chats.iter().find(|chat| chat.id == id).unwrap().clone();
    let html = by_id("c-html");
    assert_eq!(
        html.last_message_preview.as_deref(),
        Some("Hello team second")
    );
    assert_eq!(
        html.last_message_sender_name.as_deref(),
        Some("Ada Example")
    );
    assert_eq!(html.last_message_sender_id.as_deref(), Some("user-ada"));
    assert!(!html.last_message_deleted);
    let gone = by_id("c-gone");
    assert!(gone.last_message_deleted);
    assert_eq!(gone.last_message_preview, None);
    assert_eq!(
        by_id("c-image").last_message_preview.as_deref(),
        Some("Sent an image")
    );
    assert_eq!(
        by_id("c-text")
            .last_message_preview
            .unwrap()
            .chars()
            .count(),
        200
    );
    assert!(
        html.members
            .iter()
            .all(|member| member.user_id.is_some() && !member.display_name.is_empty())
    );
}
#[tokio::test]
async fn a_newer_message_updates_the_preview_and_announces_the_sidebar() {
    let fake = Arc::new(Fake::default());
    fake.set_chat_messages(numbered(3));
    let engine = chat_engine(&fake, SyncConfig::default()).await;
    engine.fetch_newer(CHAT).await.unwrap();
    let mut events = engine.subscribe();
    let mut all = numbered(3);
    all.push(message(4, 40, "<p>brand <i>new</i></p>"));
    fake.set_chat_messages(all);
    engine.fetch_newer(CHAT).await.unwrap();
    let record = engine.sidebar().unwrap().chats.remove(0);
    assert_eq!(record.last_message_preview.as_deref(), Some("brand new"));
    assert_eq!(
        record.last_message_sender_name.as_deref(),
        Some("Ada Example")
    );
    assert_eq!(record.last_message_at, Some(base() + Duration::minutes(40)));
    let mut seen = Vec::new();
    while let Ok(event) = events.try_recv() {
        seen.push(event);
    }
    assert!(seen.contains(&CoreEvent::SidebarChanged));
}
#[tokio::test]
async fn a_card_line_survives_the_graph_chat_refresh() {
    let fake = Arc::new(Fake::default());
    let engine = chat_engine(&fake, SyncConfig::default()).await;
    let body = r#"<attachment id="a1"></attachment>"#;
    let card: Message = serde_json::from_value(json!({
        "id": "card", "messageType": "message",
        "createdDateTime": (base() + Duration::minutes(5)).to_rfc3339(),
        "from": {"user": {"id": "user-ada", "displayName": "Ada Example"}},
        "body": {"contentType": "html", "content": body},
        "attachments": [{
            "id": "a1", "contentType": "application/vnd.microsoft.card.adaptive",
            "content": json!({"type": "AdaptiveCard", "body": [
                {"type": "TextBlock", "text": "Ada edited Engine Notes"},
            ]}).to_string(),
        }],
    }))
    .unwrap();
    fake.set_chat_messages(vec![card]);
    engine.fetch_newer(CHAT).await.unwrap();
    let line = |engine: &SyncEngine<Handle>| {
        engine
            .sidebar()
            .unwrap()
            .chats
            .remove(0)
            .last_message_preview
    };
    assert_eq!(line(&engine).as_deref(), Some("Ada edited Engine Notes"));
    *fake.chats.lock().unwrap() = vec![chat_with_preview(CHAT, 5, "html", body, false)];
    engine.refresh_sidebar().await.unwrap();
    assert_eq!(line(&engine).as_deref(), Some("Ada edited Engine Notes"));
}
#[tokio::test]
async fn a_newer_call_event_keeps_the_line_and_moves_the_time() {
    let fake = Arc::new(Fake::default());
    let mut before = numbered(3);
    before.push(message(4, 30, "<p>before the call</p>"));
    fake.set_chat_messages(before.clone());
    let engine = chat_engine(&fake, SyncConfig::default()).await;
    engine.fetch_newer(CHAT).await.unwrap();
    let call: Message = serde_json::from_value(json!({
        "id": "call", "messageType": "systemEventMessage",
        "createdDateTime": (base() + Duration::minutes(40)).to_rfc3339(),
        "body": {"contentType": "html", "content": "<systemEventMessage/>"},
        "eventDetail": {
            "@odata.type": "#microsoft.graph.callEndedEventMessageDetail",
            "callId": "c1", "callDuration": "PT1M2S", "callEventType": "call",
            "callParticipants": [],
        },
    }))
    .unwrap();
    before.push(call);
    fake.set_chat_messages(before);
    engine.fetch_newer(CHAT).await.unwrap();
    let record = engine.sidebar().unwrap().chats.remove(0);
    assert_eq!(
        record.last_message_preview.as_deref(),
        Some("before the call")
    );
    assert_eq!(record.last_message_at, Some(base() + Duration::minutes(40)));
}
#[tokio::test]
async fn a_chat_listed_with_a_call_last_gets_its_line_when_opened() {
    let fake = Arc::new(Fake::default());
    let call = |minute: i64| -> serde_json::Value {
        json!({
            "id": format!("call-{minute}"), "messageType": "systemEventMessage",
            "createdDateTime": (base() + Duration::minutes(minute)).to_rfc3339(),
            "body": {"contentType": "html", "content": ""},
            "eventDetail": {
                "@odata.type": "#microsoft.graph.callEndedEventMessageDetail",
                "callId": "c1", "callDuration": "PT1M2S", "callEventType": "meeting",
                "callParticipants": [],
            },
        })
    };
    let mut listed = chat(CHAT, Some("Planning"), 40, 40, "user-ada", false);
    listed.last_message_preview = Some(serde_json::from_value(call(40)).unwrap());
    *fake.chats.lock().unwrap() = vec![listed];
    let engine = engine_with(&fake, SyncConfig::default());
    engine.refresh_sidebar().await.unwrap();
    let record = engine.sidebar().unwrap().chats.remove(0);
    assert_eq!(record.last_message_preview, None);
    assert_eq!(record.last_message_at, Some(base() + Duration::minutes(40)));

    let mut opened = numbered(3);
    opened.push(message(4, 30, "<p>before the call</p>"));
    opened.push(serde_json::from_value(call(40)).unwrap());
    fake.set_chat_messages(opened);
    engine.fetch_newer(CHAT).await.unwrap();
    let record = engine.sidebar().unwrap().chats.remove(0);
    assert_eq!(
        record.last_message_preview.as_deref(),
        Some("before the call")
    );
    assert_eq!(record.last_message_at, Some(base() + Duration::minutes(40)));

    engine.refresh_sidebar().await.unwrap();
    let record = engine.sidebar().unwrap().chats.remove(0);
    assert_eq!(
        record.last_message_preview.as_deref(),
        Some("before the call")
    );
}
fn ended_call(minute: i64) -> serde_json::Value {
    json!({
        "id": format!("call-{minute}"), "messageType": "systemEventMessage",
        "createdDateTime": (base() + Duration::minutes(minute)).to_rfc3339(),
        "body": {"contentType": "html", "content": ""},
        "eventDetail": {
            "@odata.type": "#microsoft.graph.callEndedEventMessageDetail",
            "callId": "c1", "callDuration": "PT1M2S", "callEventType": "meeting",
            "callParticipants": [],
        },
    })
}
fn listed_with_call(minute: i64) -> Chat {
    let mut listed = chat(CHAT, Some("Planning"), minute, minute, "user-ada", false);
    listed.last_message_preview = Some(serde_json::from_value(ended_call(minute)).unwrap());
    listed
}
#[tokio::test]
async fn a_listed_line_never_known_is_filled_without_opening_the_chat() {
    let fake = Arc::new(Fake::default());
    *fake.chats.lock().unwrap() = vec![listed_with_call(40)];
    let engine = engine_with(&fake, SyncConfig::default());
    engine.refresh_sidebar().await.unwrap();
    let unread_before = engine.sidebar().unwrap().chats[0].unread;
    fake.set_chat_messages(vec![
        message(4, 30, "<p>before the call</p>"),
        serde_json::from_value(ended_call(40)).unwrap(),
        // Arrived after the listing: not this listing's line, and the chat time stays.
        message(5, 50, "<p>after the listing</p>"),
        serde_json::from_value(ended_call(55)).unwrap(),
    ]);
    let requests_before = *fake.chat_calls.lock().unwrap();
    let mut events = engine.subscribe();

    engine
        .fill_unknown_lines(std::time::Duration::ZERO, || true)
        .await;
    // The chat list hears about the filled line at once.
    assert_eq!(events.try_recv().unwrap(), CoreEvent::SidebarChanged);
    assert!(events.try_recv().is_err());
    let record = engine.sidebar().unwrap().chats.remove(0);
    assert_eq!(
        record.last_message_preview.as_deref(),
        Some("before the call")
    );
    assert_eq!(record.last_message_at, Some(base() + Duration::minutes(40)));
    assert_eq!(record.unread, unread_before);
    assert_eq!(*fake.chat_calls.lock().unwrap(), requests_before + 1);
    // Read only: opening the chat later still starts from its own sync.
    assert!(engine.open_conversation(CHAT).unwrap().is_empty());

    engine
        .fill_unknown_lines(std::time::Duration::ZERO, || true)
        .await;
    assert_eq!(*fake.chat_calls.lock().unwrap(), requests_before + 1);
}
#[tokio::test]
async fn a_page_of_only_calls_leaves_the_line_unknown_until_a_newer_listed_message() {
    let fake = Arc::new(Fake::default());
    *fake.chats.lock().unwrap() = vec![listed_with_call(40)];
    let engine = engine_with(&fake, SyncConfig::default());
    engine.refresh_sidebar().await.unwrap();
    fake.set_chat_messages(vec![serde_json::from_value(ended_call(40)).unwrap()]);
    let requests_before = *fake.chat_calls.lock().unwrap();

    engine
        .fill_unknown_lines(std::time::Duration::ZERO, || true)
        .await;
    let record = engine.sidebar().unwrap().chats.remove(0);
    assert_eq!(record.last_message_preview, None);
    assert_eq!(record.preview_at, None);
    assert_eq!(*fake.chat_calls.lock().unwrap(), requests_before + 1);
    // Asked once for this listed message.
    engine
        .fill_unknown_lines(std::time::Duration::ZERO, || true)
        .await;
    assert_eq!(*fake.chat_calls.lock().unwrap(), requests_before + 1);

    // A newer listed message is asked for once more.
    *fake.chats.lock().unwrap() = vec![listed_with_call(60)];
    engine.refresh_sidebar().await.unwrap();
    fake.set_chat_messages(vec![
        message(6, 58, "<p>back from the call</p>"),
        serde_json::from_value(ended_call(60)).unwrap(),
    ]);
    let requests_before = *fake.chat_calls.lock().unwrap();
    engine
        .fill_unknown_lines(std::time::Duration::ZERO, || true)
        .await;
    let record = engine.sidebar().unwrap().chats.remove(0);
    assert_eq!(
        record.last_message_preview.as_deref(),
        Some("back from the call")
    );
    assert_eq!(*fake.chat_calls.lock().unwrap(), requests_before + 1);
}
#[tokio::test]
async fn a_failed_line_read_is_tried_once_more_on_a_later_run() {
    let fake = Arc::new(Fake::default());
    *fake.chats.lock().unwrap() = vec![listed_with_call(40)];
    let engine = engine_with(&fake, SyncConfig::default());
    engine.refresh_sidebar().await.unwrap();
    *fake.chat_messages_fail.lock().unwrap() = true;
    let requests_before = *fake.chat_calls.lock().unwrap();
    for _ in 0..3 {
        engine
            .fill_unknown_lines(std::time::Duration::ZERO, || true)
            .await;
    }
    assert_eq!(*fake.chat_calls.lock().unwrap(), requests_before + 2);
}
#[tokio::test]
async fn a_line_fill_stops_when_the_session_is_gone() {
    let fake = Arc::new(Fake::default());
    *fake.chats.lock().unwrap() = vec![listed_with_call(40)];
    let engine = engine_with(&fake, SyncConfig::default());
    engine.refresh_sidebar().await.unwrap();
    let requests_before = *fake.chat_calls.lock().unwrap();

    engine
        .fill_unknown_lines(std::time::Duration::ZERO, || false)
        .await;
    assert_eq!(*fake.chat_calls.lock().unwrap(), requests_before);
}
fn listed_calls(count: usize) -> Vec<Chat> {
    (0..count)
        .map(|n| {
            let minute = 100 - n as i64;
            let mut listed = chat(
                &format!("19:chat-{n}@thread.v2"),
                Some("Planning"),
                minute,
                minute,
                "user-ada",
                false,
            );
            listed.last_message_preview = Some(serde_json::from_value(ended_call(minute)).unwrap());
            listed
        })
        .collect()
}
fn no_pause() -> std::time::Duration {
    std::time::Duration::ZERO
}
#[tokio::test]
async fn a_line_fill_run_asks_for_at_most_20_chats() {
    let fake = Arc::new(Fake::default());
    *fake.chats.lock().unwrap() = listed_calls(25);
    let engine = engine_with(&fake, SyncConfig::default());
    engine.refresh_sidebar().await.unwrap();
    // An empty page leaves every line unknown.
    fake.set_chat_messages(Vec::new());
    let requests_before = *fake.chat_calls.lock().unwrap();

    engine.fill_unknown_lines(no_pause(), || true).await;
    assert_eq!(*fake.chat_calls.lock().unwrap(), requests_before + 20);
    engine.fill_unknown_lines(no_pause(), || true).await;
    assert_eq!(*fake.chat_calls.lock().unwrap(), requests_before + 25);
}
#[tokio::test]
async fn a_line_fill_asks_only_for_the_first_50_rows_of_the_chat_list() {
    let fake = Arc::new(Fake::default());
    *fake.chats.lock().unwrap() = listed_calls(60);
    let engine = engine_with(&fake, SyncConfig::default());
    engine.refresh_sidebar().await.unwrap();
    fake.set_chat_messages(Vec::new());
    let requests_before = *fake.chat_calls.lock().unwrap();

    for _ in 0..5 {
        engine.fill_unknown_lines(no_pause(), || true).await;
    }
    assert_eq!(*fake.chat_calls.lock().unwrap(), requests_before + 50);
}
#[tokio::test]
async fn a_restart_does_not_ask_again_for_the_same_listed_message() {
    let fake = Arc::new(Fake::default());
    *fake.chats.lock().unwrap() = vec![listed_with_call(40)];
    let store = Arc::new(Store::open_in_memory().unwrap());
    let engine =
        SyncEngine::with_config(Handle(fake.clone()), store.clone(), SyncConfig::default());
    engine.refresh_sidebar().await.unwrap();
    fake.set_chat_messages(vec![serde_json::from_value(ended_call(40)).unwrap()]);
    let requests_before = *fake.chat_calls.lock().unwrap();
    engine.fill_unknown_lines(no_pause(), || true).await;
    assert_eq!(*fake.chat_calls.lock().unwrap(), requests_before + 1);
    drop(engine);

    let restarted = SyncEngine::with_config(Handle(fake.clone()), store, SyncConfig::default());
    restarted.refresh_sidebar().await.unwrap();
    let requests_before = *fake.chat_calls.lock().unwrap();
    restarted.fill_unknown_lines(no_pause(), || true).await;
    assert_eq!(*fake.chat_calls.lock().unwrap(), requests_before);

    // A newer listed message is asked for once.
    *fake.chats.lock().unwrap() = vec![listed_with_call(60)];
    restarted.refresh_sidebar().await.unwrap();
    let requests_before = *fake.chat_calls.lock().unwrap();
    restarted.fill_unknown_lines(no_pause(), || true).await;
    assert_eq!(*fake.chat_calls.lock().unwrap(), requests_before + 1);
}
#[tokio::test]
async fn a_line_fill_stops_at_the_first_failed_read() {
    let fake = Arc::new(Fake::default());
    *fake.chats.lock().unwrap() = listed_calls(5);
    let engine = engine_with(&fake, SyncConfig::default());
    engine.refresh_sidebar().await.unwrap();
    *fake.chat_messages_fail.lock().unwrap() = true;
    let requests_before = *fake.chat_calls.lock().unwrap();

    engine.fill_unknown_lines(no_pause(), || true).await;
    assert_eq!(*fake.chat_calls.lock().unwrap(), requests_before + 1);
}
#[tokio::test]
async fn only_one_line_fill_runs_at_a_time() {
    let fake = Arc::new(Fake::default());
    *fake.chats.lock().unwrap() = listed_calls(25);
    let engine = engine_with(&fake, SyncConfig::default());
    engine.refresh_sidebar().await.unwrap();
    fake.set_chat_messages(Vec::new());
    let requests_before = *fake.chat_calls.lock().unwrap();

    // The second run starts while the first waits after its first page: it returns at once
    // instead of asking for the 5 chats the first run left.
    let pause = std::time::Duration::from_millis(5);
    tokio::join!(
        engine.fill_unknown_lines(pause, || true),
        engine.fill_unknown_lines(pause, || true),
    );
    assert_eq!(*fake.chat_calls.lock().unwrap(), requests_before + 20);
    // Once the first run ended, the next one starts.
    engine.fill_unknown_lines(no_pause(), || true).await;
    assert_eq!(*fake.chat_calls.lock().unwrap(), requests_before + 25);
}
fn cached(id: &str, minute: i64, body: &str) -> store::MessageRecord {
    store::MessageRecord {
        conversation_id: CHAT.into(),
        message_id: id.into(),
        sender_id: Some("user-ada".into()),
        sender_name: Some("Ada Example".into()),
        created_at: base() + Duration::minutes(minute),
        body_html: body.into(),
        attachments_json: "[]".into(),
        reactions_json: "[]".into(),
        mentions_json: "[]".into(),
        links_json: "[]".into(),
        ..Default::default()
    }
}
/// Listed with a card whose text the listing left out.
fn listed_with_card(minute: i64) -> Chat {
    let mut listed = chat(CHAT, Some("Planning"), minute, minute, "user-ada", false);
    listed.last_message_preview = Some(
        serde_json::from_value(json!({
            "id": format!("m{minute}"), "messageType": "message",
            "createdDateTime": (base() + Duration::minutes(minute)).to_rfc3339(),
            "from": {"user": {"id": "user-ada", "displayName": "Ada Example"}},
            "body": {"contentType": "html", "content": "<attachment id=\"1\"></attachment>"},
        }))
        .unwrap(),
    );
    listed
}
#[tokio::test]
async fn a_line_in_the_cache_is_filled_without_a_request_or_a_pause() {
    let fake = Arc::new(Fake::default());
    *fake.chats.lock().unwrap() = vec![listed_with_card(40)];
    let engine = engine_with(&fake, SyncConfig::default());
    engine.refresh_sidebar().await.unwrap();
    assert_eq!(engine.sidebar().unwrap().chats[0].preview_at, None);
    // Cached after the listing, e.g. by a sync of the chat that did not touch the row.
    engine
        .store()
        .upsert_messages(&[cached("m40", 40, "<p>the card's text</p>")])
        .unwrap();
    let requests_before = *fake.chat_calls.lock().unwrap();

    // A pause after a cached line would hold the run for an hour.
    let hour = std::time::Duration::from_secs(3600);
    tokio::time::timeout(
        std::time::Duration::from_secs(10),
        engine.fill_unknown_lines(hour, || true),
    )
    .await
    .expect("no pause after a cached line");
    let record = engine.sidebar().unwrap().chats.remove(0);
    assert_eq!(
        record.last_message_preview.as_deref(),
        Some("the card's text")
    );
    assert_eq!(*fake.chat_calls.lock().unwrap(), requests_before);
}
/// Lists the chat with a call at minute 40, then caches a message at minute 30 and a sync boundary
/// at `newest_seen`, as a sync that read the newest messages (the call row not stored) leaves them.
async fn cached_short_of_the_listed_call(fake: &Arc<Fake>, newest_seen: i64) -> SyncEngine<Handle> {
    *fake.chats.lock().unwrap() = vec![listed_with_call(40)];
    let engine = engine_with(fake, SyncConfig::default());
    engine.refresh_sidebar().await.unwrap();
    assert_eq!(
        engine.sidebar().unwrap().chats[0].last_message_preview,
        None
    );
    engine
        .store()
        .upsert_messages(&[cached("m30", 30, "<p>before the call</p>")])
        .unwrap();
    engine
        .store()
        .set_sync_state(
            CHAT,
            &store::SyncState {
                newest_seen: Some(base() + Duration::minutes(newest_seen)),
                ..Default::default()
            },
        )
        .unwrap();
    engine
}
#[tokio::test]
async fn a_sync_boundary_at_the_listed_time_fills_the_line_from_the_cache() {
    let fake = Arc::new(Fake::default());
    let engine = cached_short_of_the_listed_call(&fake, 40).await;
    let requests_before = *fake.chat_calls.lock().unwrap();

    tokio::time::timeout(
        std::time::Duration::from_secs(10),
        engine.fill_unknown_lines(std::time::Duration::from_secs(3600), || true),
    )
    .await
    .expect("no pause after a cached line");
    let record = engine.sidebar().unwrap().chats.remove(0);
    assert_eq!(
        record.last_message_preview.as_deref(),
        Some("before the call")
    );
    assert_eq!(record.last_message_at, Some(base() + Duration::minutes(40)));
    assert_eq!(*fake.chat_calls.lock().unwrap(), requests_before);
}
#[tokio::test]
async fn a_sync_boundary_before_the_listed_time_leaves_the_line_unknown() {
    let fake = Arc::new(Fake::default());
    let engine = cached_short_of_the_listed_call(&fake, 35).await;
    let requests_before = *fake.chat_calls.lock().unwrap();

    engine.refresh_sidebar().await.unwrap();
    let record = engine.sidebar().unwrap().chats.remove(0);
    assert_eq!(record.last_message_preview, None);
    assert_eq!(record.preview_at, None);
    assert_eq!(*fake.chat_calls.lock().unwrap(), requests_before);
}
#[tokio::test]
async fn a_listed_line_that_cannot_be_read_is_filled_from_the_cache_by_the_sync() {
    let fake = Arc::new(Fake::default());
    *fake.chats.lock().unwrap() = vec![listed_with_card(40)];
    let engine = engine_with(&fake, SyncConfig::default());
    engine
        .store()
        .upsert_messages(&[
            cached("m30", 30, "<p>before</p>"),
            cached("m40", 40, "<p>the card's text</p>"),
        ])
        .unwrap();
    let requests_before = *fake.chat_calls.lock().unwrap();

    engine.refresh_sidebar().await.unwrap();
    let record = engine.sidebar().unwrap().chats.remove(0);
    assert_eq!(
        record.last_message_preview.as_deref(),
        Some("the card's text")
    );
    assert_eq!(record.preview_at, Some(base() + Duration::minutes(40)));
    assert_eq!(*fake.chat_calls.lock().unwrap(), requests_before);
}
#[tokio::test]
async fn a_kept_line_fills_from_the_cache_only_when_it_reaches_the_listed_time() {
    let fake = Arc::new(Fake::default());
    let call = json!({
        "id": "call-40", "messageType": "systemEventMessage",
        "createdDateTime": (base() + Duration::minutes(40)).to_rfc3339(),
        "body": {"contentType": "html", "content": ""},
        "eventDetail": {
            "@odata.type": "#microsoft.graph.callEndedEventMessageDetail",
            "callId": "c1", "callDuration": "PT1M2S", "callEventType": "meeting",
            "callParticipants": [],
        },
    });
    let mut listed = chat(CHAT, Some("Planning"), 40, 40, "user-ada", false);
    listed.last_message_preview = Some(serde_json::from_value(call.clone()).unwrap());
    *fake.chats.lock().unwrap() = vec![listed];
    let engine = engine_with(&fake, SyncConfig::default());
    engine.refresh_sidebar().await.unwrap();

    // A window around an older message is not the newest page: its newest row is not the line.
    let mut messages = numbered(3);
    messages.push(message(4, 30, "<p>before the call</p>"));
    messages.push(serde_json::from_value(call).unwrap());
    fake.set_chat_messages(messages);
    *fake.window_answer.lock().unwrap() = Some(chatsvc::MessageWindow {
        message_ids: vec!["m0003".into(), "m0002".into(), "m0001".into()],
        older_cursor: None,
        newer_cursor: Some("4".into()),
    });
    engine.load_window(CHAT, "m0002").await.unwrap();
    engine.refresh_sidebar().await.unwrap();
    let record = engine.sidebar().unwrap().chats.remove(0);
    assert_eq!(record.last_message_preview, None);
    assert_eq!(record.last_message_at, Some(base() + Duration::minutes(40)));

    // A window that reaches the listed call holds the newest messages.
    *fake.window_answer.lock().unwrap() = Some(chatsvc::MessageWindow {
        message_ids: vec!["call-40".into(), "m0004".into()],
        older_cursor: Some("3".into()),
        newer_cursor: None,
    });
    engine.load_window(CHAT, "call-40").await.unwrap();
    engine.refresh_sidebar().await.unwrap();
    let record = engine.sidebar().unwrap().chats.remove(0);
    assert_eq!(
        record.last_message_preview.as_deref(),
        Some("before the call")
    );
    assert_eq!(record.last_message_at, Some(base() + Duration::minutes(40)));
}
#[tokio::test]
async fn a_departed_partner_keeps_their_name_from_the_chat_history() {
    let fake = Arc::new(Fake::default());
    let departed = "19:user-ada_user-me@unq.gbl.spaces";
    let mut alone = chat(departed, None, 5, 5, ME, false);
    alone
        .members
        .retain(|member| member.user_id.as_deref() == Some(ME));
    *fake.chats.lock().unwrap() = vec![alone];
    let engine = engine_with(&fake, SyncConfig::default());
    engine.refresh_sidebar().await.unwrap();
    assert_eq!(engine.sidebar().unwrap().chats[0].title, "Unknown User");
    fake.set_chat_messages(numbered(1));
    engine.fetch_newer(departed).await.unwrap();
    engine.refresh_sidebar().await.unwrap();
    assert_eq!(engine.sidebar().unwrap().chats[0].title, "Ada Example");
}
#[tokio::test]
async fn a_partner_graph_lists_as_question_mark_keeps_their_name_from_the_chat_history() {
    let fake = Arc::new(Fake::default());
    let departed = "19:user-ada_user-me@unq.gbl.spaces";
    let mut unnamed = chat(departed, None, 5, 5, ME, false);
    for member in &mut unnamed.members {
        if member.user_id.as_deref() == Some("user-ada") {
            member.display_name = Some("?".to_owned());
        }
    }
    *fake.chats.lock().unwrap() = vec![unnamed];
    let engine = engine_with(&fake, SyncConfig::default());
    engine.refresh_sidebar().await.unwrap();
    assert_eq!(engine.sidebar().unwrap().chats[0].title, "Unknown User");
    fake.set_chat_messages(numbered(1));
    engine.fetch_newer(departed).await.unwrap();
    engine.refresh_sidebar().await.unwrap();
    assert_eq!(engine.sidebar().unwrap().chats[0].title, "Ada Example");
}
#[tokio::test]
async fn an_edited_old_message_leaves_the_preview_alone() {
    let fake = Arc::new(Fake::default());
    fake.set_chat_messages(numbered(3));
    let engine = chat_engine(&fake, SyncConfig::default()).await;
    engine.fetch_newer(CHAT).await.unwrap();
    let before = engine.sidebar().unwrap().chats.remove(0);
    let mut all = numbered(3);
    all[0] = message(1, 1, "<p>edited early</p>");
    fake.set_chat_messages(all);
    engine.fetch_newer(CHAT).await.unwrap();
    assert_eq!(engine.sidebar().unwrap().chats.remove(0), before);
}
#[tokio::test]
async fn me_is_known_after_the_first_sync() {
    let fake = Arc::new(Fake::default());
    let engine = engine_with(&fake, SyncConfig::default());
    assert_eq!(engine.me(), None);
    *fake.chats.lock().unwrap() = vec![chat(CHAT, Some("Planning"), 5, 5, ME, false)];
    engine.refresh_sidebar().await.unwrap();
    let me = engine.me().unwrap();
    assert_eq!(me.user_id, ME);
    assert_eq!(me.display_name, "Me Myself");
}
#[tokio::test]
async fn unread_count_uses_cached_messages_after_the_read_time() {
    let fake = Arc::new(Fake::default());
    *fake.chats.lock().unwrap() = vec![chat(CHAT, Some("Planning"), 10, 2, "user-ada", false)];
    fake.set_chat_messages(numbered(5));
    let engine = engine_with(&fake, SyncConfig::default());
    engine.refresh_sidebar().await.unwrap();
    assert_eq!(engine.unread_count(CHAT), 1);
    engine.fetch_newer(CHAT).await.unwrap();
    assert_eq!(engine.unread_count(CHAT), 3);
    let counts = engine.unread_counts(&engine.store().sidebar().unwrap().chats);
    assert_eq!(counts.get(CHAT), Some(&3));
    assert_eq!(engine.unread_count("unknown"), 0);
    engine.mark_read(CHAT).await.unwrap();
    assert_eq!(engine.unread_count(CHAT), 0);
}
#[tokio::test]
async fn team_order_follows_teams_order_and_survives_a_failing_order_lookup() {
    let fake = Arc::new(Fake::default());
    let mut source = FakeFolders::new();
    let team = |id: &str| TeamLayoutRecord {
        copy_blocked: false,
        rights: Default::default(),
        team_id: id.into(),
        hidden: false,
        channels: Vec::new(),
    };
    Arc::get_mut(&mut source).unwrap().layout = vec![team("a"), team("b"), team("c")];
    *source.team_order.lock().unwrap() = Some(vec![("c".to_owned(), 0), ("b".to_owned(), 1)]);
    let engine = engine_with(
        &fake,
        SyncConfig {
            team_layout_refresh_interval: Duration::zero(),
            ..SyncConfig::default()
        },
    )
    .with_folder_source(source.clone());
    let record = |id: &str| TeamRecord {
        id: id.into(),
        name: id.into(),
    };
    engine
        .store()
        .upsert_teams(&[record("a"), record("b"), record("c")])
        .unwrap();
    let order = |engine: &SyncEngine<Handle>| -> Vec<String> {
        let teams = engine.store().sidebar().unwrap().teams;
        teams.into_iter().map(|entry| entry.team.id).collect()
    };

    engine.refresh_folders().await.unwrap();
    assert_eq!(order(&engine), ["c", "b", "a"]);

    *source.team_order.lock().unwrap() = None;
    let mut events = engine.subscribe();
    engine.refresh_folders().await.unwrap();
    assert_eq!(order(&engine), ["c", "b", "a"]);
    let mut reported = false;
    while let Ok(event) = events.try_recv() {
        reported |= matches!(event, CoreEvent::Error { .. });
    }
    assert!(reported);
}
#[tokio::test]
async fn team_layout_from_teams_orders_and_hides_the_sidebar() {
    let fake = Arc::new(Fake::default());
    let mut source = FakeFolders::new();
    Arc::get_mut(&mut source).unwrap().layout = vec![
        TeamLayoutRecord {
            copy_blocked: false,
            rights: Default::default(),
            team_id: "zeta".into(),
            hidden: false,
            channels: vec![ChannelLayoutRecord {
                substrate_group_id: None,
                threaded: false,
                external_members: false,
                access: Default::default(),
                channel_id: "zeta-old".into(),
                general: false,
                hidden: true,
                tabs: Vec::new(),
                notifications: Default::default(),
            }],
        },
        TeamLayoutRecord {
            copy_blocked: false,
            rights: Default::default(),
            team_id: "alpha".into(),
            hidden: true,
            channels: Vec::new(),
        },
    ];
    let engine = engine_with(&fake, SyncConfig::default()).with_folder_source(source.clone());
    let team = |id: &str| TeamRecord {
        id: id.into(),
        name: id.into(),
    };
    engine
        .store()
        .upsert_teams(&[team("alpha"), team("zeta")])
        .unwrap();
    let channel = |id: &str, name: &str| ChannelRecord {
        id: id.into(),
        team_id: "zeta".into(),
        name: name.into(),
        membership_type: None,
        last_message_at: None,
        unread: false,
    };
    engine
        .store()
        .upsert_channels(&[
            channel("zeta-old", "Archiv"),
            channel("zeta-general", "General"),
        ])
        .unwrap();
    let mut events = engine.subscribe();

    engine.refresh_folders().await.unwrap();

    let teams = engine.store().sidebar().unwrap().teams;
    let order: Vec<&str> = teams.iter().map(|entry| entry.team.id.as_str()).collect();
    assert_eq!(order, ["zeta", "alpha"]);
    assert!(teams[1].hidden);
    assert_eq!(teams[0].channels[0].id, "zeta-general");
    assert_eq!(teams[0].hidden_channel_ids, ids(&["zeta-old"]));
    let received: Vec<CoreEvent> = std::iter::from_fn(|| events.try_recv().ok()).collect();
    assert!(received.contains(&CoreEvent::SidebarChanged));
}
#[tokio::test]
async fn first_unread_is_the_first_message_from_others_after_the_read_time() {
    let fake = Arc::new(Fake::default());
    *fake.chats.lock().unwrap() = vec![chat(CHAT, Some("Planning"), 10, 2, "user-ada", false)];
    fake.set_chat_messages(numbered(5));
    let engine = engine_with(&fake, SyncConfig::default());
    engine.refresh_sidebar().await.unwrap();
    engine.fetch_newer(CHAT).await.unwrap();
    assert_eq!(
        engine.first_unread_message_id(CHAT).as_deref(),
        Some("m0003")
    );
    assert!(engine.first_unread_message_id("unknown").is_none());
    assert_eq!(
        engine.chat_read_until(CHAT),
        Some(base() + Duration::minutes(2))
    );
    assert!(engine.chat_read_until("unknown").is_none());
    engine.mark_read(CHAT).await.unwrap();
    assert!(engine.first_unread_message_id(CHAT).is_none());
    assert!(engine.chat_read_until(CHAT) >= Some(base() + Duration::minutes(5)));
}
#[tokio::test]
async fn my_last_message_reads_a_chat_and_a_later_call_does_not() {
    let fake = Arc::new(Fake::default());
    *fake.chats.lock().unwrap() = vec![chat(CHAT, Some("Planning"), 30, 1, "user-me", false)];
    fake.set_chat_messages(numbered(5));
    let engine = engine_with(&fake, SyncConfig::default());
    engine.refresh_sidebar().await.unwrap();
    engine.fetch_newer(CHAT).await.unwrap();
    let mut mine = engine.store().messages(CHAT, None, 1).unwrap().remove(0);
    mine.message_id = "mine".into();
    mine.sender_id = engine.store().meta("me_user_id").unwrap();
    assert_eq!(mine.sender_id.as_deref(), Some("user-me"));
    mine.created_at = base() + Duration::minutes(3);
    let mut call = mine.clone();
    call.message_id = "my-call".into();
    call.created_at = base() + Duration::minutes(4);
    call.call_event_json = Some("{}".into());
    engine.store().upsert_messages(&[mine, call]).unwrap();
    assert_eq!(
        engine.chat_read_until(CHAT),
        Some(base() + Duration::minutes(3)),
        "the last activity at minute 30 is not my message"
    );
}
#[tokio::test]
async fn a_read_chat_has_no_first_unread_message() {
    let fake = Arc::new(Fake::default());
    *fake.chats.lock().unwrap() = vec![chat(CHAT, Some("Planning"), 10, 10, "user-ada", false)];
    fake.set_chat_messages(numbered(5));
    let engine = engine_with(&fake, SyncConfig::default());
    engine.refresh_sidebar().await.unwrap();
    engine.fetch_newer(CHAT).await.unwrap();
    assert!(engine.first_unread_message_id(CHAT).is_none());
}

#[tokio::test]
async fn reading_a_chat_stores_the_time_its_receipt_sends() {
    let fake = Arc::new(Fake::default());
    let engine = chat_engine(&fake, small_pages()).await;
    fake.set_chat_messages(vec![
        message(1, 5, "<p>old</p>"),
        message(2, 7, "<p>new</p>"),
    ]);
    engine.fetch_newer(CHAT).await.unwrap();
    engine.refresh_sidebar().await.unwrap();

    engine.mark_read(CHAT).await.unwrap();

    let newest = base() + Duration::minutes(7);
    let calls = fake.calls();
    assert!(
        calls.iter().any(|call| call.starts_with(&format!(
            "read horizon {CHAT} {};",
            newest.timestamp_millis()
        ))),
        "{calls:?}"
    );
    let chat = engine.store().chat(CHAT).unwrap().unwrap();
    assert_eq!(chat.last_read_at, Some(newest));
}

#[tokio::test]
async fn mark_unread_from_a_message_backs_up_one_millisecond() {
    let fake = Arc::new(Fake::default());
    let engine = chat_engine(&fake, small_pages()).await;
    let created_at = base() + Duration::minutes(2);
    engine.mark_unread_from(CHAT, created_at).await.unwrap();
    assert!(fake.calls().last().unwrap().starts_with(&format!(
        "read bookmark {CHAT} {};",
        created_at.timestamp_millis() - 1
    )));
}

fn guest_listing() -> Vec<chatsvc::ListedTeam> {
    vec![chatsvc::ListedTeam {
        id: "group-1".to_owned(),
        name: "Host team".to_owned(),
        thread_id: None,
        channel_only: false,
        channels: vec![
            chatsvc::ListedChannel {
                id: "19:general@thread.tacv2".to_owned(),
                name: "General".to_owned(),
                membership_type: "standard".to_owned(),
            },
            chatsvc::ListedChannel {
                id: "19:design@thread.tacv2".to_owned(),
                name: "Design".to_owned(),
                membership_type: "shared".to_owned(),
            },
        ],
    }]
}

fn folders_with_listing() -> Arc<FakeFolders> {
    let mut folders = Arc::into_inner(FakeFolders::new()).unwrap();
    folders.listing = guest_listing();
    Arc::new(folders)
}

#[tokio::test]
async fn a_guest_refused_by_graph_gets_the_teams_teams_lists() {
    for status in [403, 401] {
        let fake = Arc::new(Fake::default());
        *fake.teams_status.lock().unwrap() = Some(status);
        let engine =
            engine_with(&fake, SyncConfig::default()).with_folder_source(folders_with_listing());

        let summary = engine.refresh_sidebar().await.unwrap();
        assert_eq!(
            (summary.teams, summary.channels, summary.failed_teams),
            (1, 2, 0),
            "{status}"
        );
        let sidebar = engine.sidebar().unwrap();
        assert_eq!(sidebar.teams[0].team.name, "Host team");
        let channels: Vec<&str> = sidebar.teams[0]
            .channels
            .iter()
            .map(|channel| channel.name.as_str())
            .collect();
        assert_eq!(channels, ["General", "Design"]);
    }
}

#[tokio::test]
async fn shared_channels_of_a_team_the_user_is_not_in_are_listed() {
    let fake = Arc::new(Fake::default());
    let mut folders = Arc::into_inner(FakeFolders::new()).unwrap();
    let mut shared = guest_listing().remove(0);
    shared.channel_only = true;
    shared.channels.remove(0);
    let mut joined = guest_listing().remove(0);
    joined.id = "group-2".to_owned();
    folders.listing = vec![shared, joined];
    let engine = engine_with(&fake, SyncConfig::default()).with_folder_source(Arc::new(folders));
    let teams = || -> Vec<(String, Vec<String>)> {
        (engine.sidebar().unwrap().teams.iter())
            .map(|team| {
                let channels = team.channels.iter().map(|channel| channel.name.clone());
                (team.team.name.clone(), channels.collect())
            })
            .collect()
    };
    let before = teams();

    engine.refresh_sidebar().await.unwrap();
    let after = teams();
    let host = ("Host team".to_owned(), vec!["Design".to_owned()]);
    assert!(after.contains(&host), "{after:?}");
    assert_eq!(
        after.iter().filter(|(name, _)| name == "Host team").count(),
        1,
        "a joined team comes from Graph, before {before:?}"
    );
}

#[tokio::test]
async fn a_channel_shared_with_a_joined_team_is_listed_and_read_from_its_host() {
    let fake = Arc::new(Fake::default());
    fake.teams.lock().unwrap().push(Team {
        id: "group-1".to_owned(),
        display_name: "Guest team".to_owned(),
    });
    let shared = "19:partners@thread.tacv2";
    *fake.incoming.lock().unwrap() = vec![json!({
        "@odata.id": format!("https://graph.microsoft.com/v1.0/tenants/t/teams/group-host/channels/{shared}"),
        "id": shared,
        "displayName": "Partners",
    })];
    let engine = engine_with(&fake, SyncConfig::default());
    let names = || -> Vec<String> {
        let sidebar = engine.sidebar().unwrap();
        (sidebar.teams[0].channels.iter())
            .map(|channel| channel.name.clone())
            .collect()
    };

    engine.refresh_sidebar_full().await.unwrap();
    assert_eq!(names(), ["General", "Partners"]);
    assert_eq!(
        engine.store().channel_host(shared).unwrap().as_deref(),
        Some("group-host")
    );

    engine.prefetch_channel_mentions(shared).await;
    let calls = fake.calls().join("\n");
    for call in [
        format!("roster group-host {shared}"),
        "tags group-host".to_owned(),
    ] {
        assert!(calls.contains(&call), "{calls}");
    }

    *fake.incoming_fails.lock().unwrap() = true;
    engine.refresh_sidebar_full().await.unwrap();
    assert_eq!(names(), ["General", "Partners"], "kept when unreadable");

    *fake.incoming_fails.lock().unwrap() = false;
    fake.incoming.lock().unwrap().clear();
    engine.refresh_sidebar_full().await.unwrap();
    assert_eq!(names(), ["General"], "no longer shared");
}

#[tokio::test]
async fn a_post_is_pinned_in_a_channel_of_a_team_the_user_is_not_in() {
    let fake = Arc::new(Fake::default());
    let mut folders = Arc::into_inner(FakeFolders::new()).unwrap();
    let mut shared = guest_listing().remove(0);
    shared.channel_only = true;
    shared.thread_id = Some("19:host-general@thread.tacv2".to_owned());
    shared.channels.remove(0);
    folders.listing = vec![shared];
    let engine = engine_with(&fake, SyncConfig::default()).with_folder_source(Arc::new(folders));
    engine.refresh_sidebar().await.unwrap();
    let channel = "19:design@thread.tacv2";

    engine.pin_message(channel, "30").await.unwrap();
    engine.pinbar(channel).await.unwrap();

    let calls = fake.calls().join("\n");
    for call in [
        format!("post pin 19:host-general@thread.tacv2 {channel} 30 true"),
        format!("channel pins 19:host-general@thread.tacv2 {channel}"),
    ] {
        assert!(calls.contains(&call), "{calls}");
    }
}

#[tokio::test]
async fn a_host_team_only_graph_knows_is_listed_with_its_shared_channel() {
    let fake = Arc::new(Fake::default());
    fake.associated.lock().unwrap().push(Team {
        id: "group-host".to_owned(),
        display_name: "Partner team".to_owned(),
    });
    let engine = engine_with(&fake, SyncConfig::default());

    engine.refresh_sidebar_full().await.unwrap();
    let sidebar = engine.sidebar().unwrap();
    let team = (sidebar.teams.iter())
        .find(|team| team.team.name == "Partner team")
        .expect("the host team is listed");
    let channels: Vec<&str> = (team.channels.iter())
        .map(|channel| channel.name.as_str())
        .collect();
    assert_eq!(channels, ["Hosted"]);
}

#[tokio::test]
async fn graph_adds_the_shared_channel_that_teams_left_out() {
    let fake = Arc::new(Fake::default());
    fake.associated.lock().unwrap().push(Team {
        id: "group-host".to_owned(),
        display_name: "Partner team".to_owned(),
    });
    let mut folders = Arc::into_inner(FakeFolders::new()).unwrap();
    let mut shared = guest_listing().remove(0);
    shared.id = "group-host".to_owned();
    shared.channel_only = true;
    shared.channels.remove(0);
    folders.listing = vec![shared];
    let engine = engine_with(&fake, SyncConfig::default()).with_folder_source(Arc::new(folders));

    engine.refresh_sidebar_full().await.unwrap();
    let sidebar = engine.sidebar().unwrap();
    let mut channels: Vec<&str> = (sidebar.teams.iter())
        .filter(|team| team.team.id == "group-host")
        .flat_map(|team| &team.channels)
        .map(|channel| channel.name.as_str())
        .collect();
    channels.sort_unstable();
    assert_eq!(channels, ["Design", "Hosted"]);
}

#[tokio::test]
async fn a_channel_also_shared_with_a_joined_team_shows_under_both_teams() {
    let fake = Arc::new(Fake::default());
    for (teams, id, name) in [
        (&fake.teams, "group-1", "Guest team"),
        (&fake.associated, "group-host", "Partner team"),
    ] {
        teams.lock().unwrap().push(Team {
            id: id.to_owned(),
            display_name: name.to_owned(),
        });
    }
    *fake.incoming.lock().unwrap() = vec![json!({
        "@odata.id": "https://graph.microsoft.com/v1.0/tenants/t/teams/group-host/channels/c",
        "id": "19:hosted@thread.tacv2",
        "displayName": "Hosted",
    })];
    let engine = engine_with(&fake, SyncConfig::default());

    engine.refresh_sidebar_full().await.unwrap();
    let sidebar = engine.sidebar().unwrap();
    let under: Vec<&str> = (sidebar.teams.iter())
        .filter(|team| team.channels.iter().any(|channel| channel.name == "Hosted"))
        .map(|team| team.team.name.as_str())
        .collect();
    assert_eq!(under, ["Guest team", "Partner team"]);
    let listed = (sidebar.channels_once())
        .filter(|(_, channel)| channel.name == "Hosted")
        .count();
    assert_eq!(listed, 1);
}

#[tokio::test]
async fn a_channel_leaves_only_the_team_it_is_no_longer_shared_with() {
    for unread in ["group-1", "group-2"] {
        let fake = Arc::new(Fake::default());
        for id in ["group-1", "group-2"] {
            fake.teams.lock().unwrap().push(Team {
                id: id.to_owned(),
                display_name: id.to_owned(),
            });
        }
        *fake.incoming.lock().unwrap() = vec![json!({
            "@odata.id": "https://graph.microsoft.com/v1.0/tenants/t/teams/group-host/channels/c",
            "id": "19:hosted@thread.tacv2",
            "displayName": "Hosted",
        })];
        let engine = engine_with(&fake, SyncConfig::default());
        let under = || -> Vec<String> {
            (engine.sidebar().unwrap().teams.iter())
                .filter(|team| team.channels.iter().any(|channel| channel.name == "Hosted"))
                .map(|team| team.team.id.clone())
                .collect()
        };
        engine.refresh_sidebar_full().await.unwrap();
        assert_eq!(under(), ["group-1", "group-2"]);

        fake.incoming.lock().unwrap().clear();
        *fake.incoming_fails_for.lock().unwrap() = Some(unread.to_owned());
        engine.refresh_sidebar_full().await.unwrap();
        assert_eq!(under(), [unread], "the other team no longer has it");
        let host = engine.store().channel_host("19:hosted@thread.tacv2");
        assert_eq!(host.unwrap().as_deref(), Some("group-host"));
    }
}

#[tokio::test]
async fn other_team_failures_do_not_switch_to_the_teams_listing() {
    let fake = Arc::new(Fake::default());
    *fake.teams_status.lock().unwrap() = Some(500);
    let engine =
        engine_with(&fake, SyncConfig::default()).with_folder_source(folders_with_listing());

    let summary = engine.refresh_sidebar().await.unwrap();
    assert_eq!((summary.teams, summary.channels), (0, 0));
    assert!(engine.sidebar().unwrap().teams.is_empty());
}

fn departure(id: u32, minute: i64) -> Message {
    serde_json::from_value(json!({
        "id": format!("m{id:04}"), "messageType": "systemEventMessage",
        "createdDateTime": (base() + Duration::minutes(minute)).to_rfc3339(),
        "body": {"contentType": "html", "content": ""},
        "eventDetail": {"@odata.type": "#microsoft.graph.membersLeftEventMessageDetail",
            "members": [{"id": "user-ada"}], "initiator": {"user": {"id": "user-ada"}}},
    }))
    .unwrap()
}
fn listed_with_departure(minute: i64) -> Chat {
    let mut listed = chat(CHAT, Some("Planning"), minute, 5, "user-ada", false);
    let preview = listed.last_message_preview.as_mut().unwrap();
    preview.message_type = Some("systemEventMessage".to_owned());
    preview.event_detail = Some(
        json!({"@odata.type": "#microsoft.graph.membersLeftEventMessageDetail",
        "members": [{"id": "user-ada"}], "initiator": {"user": {"id": "user-ada"}}}),
    );
    listed
}
#[tokio::test]
async fn a_message_sent_before_a_listed_departure_moves_the_chat_once_read() {
    let fake = Arc::new(Fake::default());
    fake.set_chat_messages(numbered(5));
    let engine = chat_engine(&fake, SyncConfig::default()).await;
    engine.fetch_newer(CHAT).await.unwrap();
    // While the app was not listening, someone wrote and then Ada left: the listing names only
    // the departure.
    let mut messages = numbered(5);
    messages.push(message(6, 40, "<p>before she left</p>"));
    messages.push(departure(7, 50));
    fake.set_chat_messages(messages);
    *fake.chats.lock().unwrap() = vec![listed_with_departure(50)];
    engine.refresh_sidebar().await.unwrap();
    let record = engine.sidebar().unwrap().chats.remove(0);
    assert_eq!(record.last_message_at, Some(base() + Duration::minutes(5)));

    let requests = *fake.chat_calls.lock().unwrap();
    engine
        .fill_unknown_lines(std::time::Duration::ZERO, || true)
        .await;
    let record = engine.sidebar().unwrap().chats.remove(0);
    assert_eq!(record.last_message_at, Some(base() + Duration::minutes(40)));
    assert_eq!(
        record.last_message_preview.as_deref(),
        Some("before she left")
    );
    assert_eq!(*fake.chat_calls.lock().unwrap(), requests + 1);

    // Read once: the next refresh and fill ask nothing more.
    engine.refresh_sidebar().await.unwrap();
    engine
        .fill_unknown_lines(std::time::Duration::ZERO, || true)
        .await;
    assert_eq!(*fake.chat_calls.lock().unwrap(), requests + 1);
}
#[tokio::test]
async fn a_departure_check_reads_on_past_an_edited_older_message() {
    let fake = Arc::new(Fake::default());
    fake.set_chat_messages(numbered(5));
    let engine = chat_engine(&fake, small_pages()).await;
    engine.fetch_newer(CHAT).await.unwrap();
    *fake.chats.lock().unwrap() = vec![listed_with_departure(50)];
    engine.refresh_sidebar().await.unwrap();
    // The chat service lists by last change: a message from minute 20 edited at 45 comes on the
    // first page, the newer message from minute 40 on the second.
    let mut edited = message(6, 20, "<p>edited</p>");
    edited.last_edited_date_time = Some(base() + Duration::minutes(45));
    let page = |items, next_link: Option<&str>, oldest_minute| RemotePage {
        items,
        next_link: next_link.map(str::to_owned),
        older_unfollowed: false,
        oldest_at: Some(base() + Duration::minutes(oldest_minute)),
    };
    fake.chat_pages.lock().unwrap().extend([
        page(vec![departure(8, 50), edited], Some("older"), 45),
        page(vec![message(7, 40, "<p>newest</p>")], Some("oldest"), 40),
    ]);
    engine.fill_unknown_lines(no_pause(), || true).await;
    let record = engine.sidebar().unwrap().chats.remove(0);
    assert_eq!(record.last_message_at, Some(base() + Duration::minutes(40)));
    assert_eq!(record.last_message_preview.as_deref(), Some("newest"));
    // The second page covers the line found: the third is not asked for.
    assert_eq!(
        *fake.chat_links.lock().unwrap().last().unwrap(),
        Some("older".to_owned())
    );
}
#[tokio::test]
async fn a_departure_check_takes_the_newest_copy_of_a_message_read_twice() {
    let fake = Arc::new(Fake::default());
    fake.set_chat_messages(numbered(5));
    let engine = chat_engine(&fake, small_pages()).await;
    engine.fetch_newer(CHAT).await.unwrap();
    *fake.chats.lock().unwrap() = vec![listed_with_departure(50)];
    engine.refresh_sidebar().await.unwrap();
    // The message from minute 40 is edited at 46 between the two reads: the first page has the
    // edit, the second the copy from before it. Neither is cached.
    let mut edited = message(6, 40, "<p>edited</p>");
    edited.last_edited_date_time = Some(base() + Duration::minutes(46));
    let page = |items, next_link: Option<&str>, oldest_minute| RemotePage {
        items,
        next_link: next_link.map(str::to_owned),
        older_unfollowed: false,
        oldest_at: Some(base() + Duration::minutes(oldest_minute)),
    };
    fake.chat_pages.lock().unwrap().extend([
        page(vec![departure(8, 50), edited], Some("older"), 46),
        page(vec![message(6, 40, "<p>original</p>")], Some("oldest"), 40),
    ]);
    engine.fill_unknown_lines(no_pause(), || true).await;
    let record = engine.sidebar().unwrap().chats.remove(0);
    assert_eq!(record.last_message_at, Some(base() + Duration::minutes(40)));
    assert_eq!(record.last_message_preview.as_deref(), Some("edited"));
}
#[tokio::test]
async fn a_departure_check_reads_on_to_the_line_it_writes() {
    let fake = Arc::new(Fake::default());
    fake.set_chat_messages(numbered(5));
    let engine = chat_engine(&fake, small_pages()).await;
    engine.fetch_newer(CHAT).await.unwrap();
    // A call at minute 30 moved the chat and kept the line of minute 5.
    engine
        .store()
        .touch_chat_time(CHAT, base() + Duration::minutes(30))
        .unwrap();
    *fake.chats.lock().unwrap() = vec![listed_with_departure(50)];
    engine.refresh_sidebar().await.unwrap();
    // By last change: the departure, a message from minute 10 edited at 45 and the call cover
    // the chat's time, but the message from minute 20 waits on the second page.
    let mut edited = message(6, 10, "<p>edited</p>");
    edited.last_edited_date_time = Some(base() + Duration::minutes(45));
    let page = |items, next_link: Option<&str>, oldest_minute| RemotePage {
        items,
        next_link: next_link.map(str::to_owned),
        older_unfollowed: false,
        oldest_at: Some(base() + Duration::minutes(oldest_minute)),
    };
    fake.chat_pages.lock().unwrap().extend([
        page(
            vec![
                departure(8, 50),
                edited,
                serde_json::from_value(ended_call(30)).unwrap(),
            ],
            Some("older"),
            30,
        ),
        page(
            vec![message(7, 20, "<p>before the call</p>")],
            Some("oldest"),
            20,
        ),
    ]);
    engine.fill_unknown_lines(no_pause(), || true).await;
    let record = engine.sidebar().unwrap().chats.remove(0);
    assert_eq!(record.last_message_at, Some(base() + Duration::minutes(30)));
    assert_eq!(
        record.last_message_preview.as_deref(),
        Some("before the call")
    );
}
#[tokio::test]
async fn a_departure_check_keeps_what_it_covered_past_a_page_without_times() {
    let fake = Arc::new(Fake::default());
    fake.set_chat_messages(numbered(5));
    let engine = chat_engine(&fake, small_pages()).await;
    engine.fetch_newer(CHAT).await.unwrap();
    engine
        .store()
        .touch_chat_time(CHAT, base() + Duration::minutes(30))
        .unwrap();
    *fake.chats.lock().unwrap() = vec![listed_with_departure(50)];
    engine.refresh_sidebar().await.unwrap();
    // The first page covers the chat's time and finds a missed call; the line is older, and the
    // pages after it carry no times.
    let mut edited = message(6, 10, "<p>edited</p>");
    edited.last_edited_date_time = Some(base() + Duration::minutes(45));
    let page = |items, next_link: &str, oldest_minute: Option<i64>| RemotePage {
        items,
        next_link: Some(next_link.to_owned()),
        older_unfollowed: false,
        oldest_at: oldest_minute.map(|minute| base() + Duration::minutes(minute)),
    };
    fake.chat_pages.lock().unwrap().extend([
        page(
            vec![
                departure(8, 50),
                serde_json::from_value(ended_call(40)).unwrap(),
                edited,
            ],
            "older",
            Some(30),
        ),
        page(vec![], "more", None),
        page(vec![], "most", None),
    ]);
    engine.fill_unknown_lines(no_pause(), || true).await;
    let record = engine.sidebar().unwrap().chats.remove(0);
    // The call raises the time; the line the read did not reach stays.
    assert_eq!(record.last_message_at, Some(base() + Duration::minutes(40)));
    assert_eq!(record.preview_at, Some(base() + Duration::minutes(5)));
}
#[tokio::test]
async fn a_failed_line_read_is_tried_again_when_a_call_is_as_new_as_the_departure() {
    let fake = Arc::new(Fake::default());
    fake.set_chat_messages(numbered(5));
    let engine = chat_engine(&fake, small_pages()).await;
    engine.fetch_newer(CHAT).await.unwrap();
    engine
        .store()
        .touch_chat_time(CHAT, base() + Duration::minutes(30))
        .unwrap();
    *fake.chats.lock().unwrap() = vec![listed_with_departure(50)];
    engine.refresh_sidebar().await.unwrap();
    let edited = |text: &str, edited_minute| {
        let mut edited = message(6, 10, text);
        edited.last_edited_date_time = Some(base() + Duration::minutes(edited_minute));
        edited
    };
    let first_page = || RemotePage {
        items: vec![
            departure(8, 50),
            serde_json::from_value(ended_call(50)).unwrap(),
            edited("<p>newest edit</p>", 45),
        ],
        next_link: Some("older".to_owned()),
        older_unfollowed: false,
        oldest_at: Some(base() + Duration::minutes(30)),
    };
    fake.chat_pages.lock().unwrap().push_back(first_page());
    *fake.refused_chat_links.lock().unwrap() = Some(429);
    engine.fill_unknown_lines(no_pause(), || true).await;
    let record = engine.sidebar().unwrap().chats.remove(0);
    assert_eq!(record.preview_at, Some(base() + Duration::minutes(5)));

    // The next page still holds the message as it was before its last edit.
    *fake.refused_chat_links.lock().unwrap() = None;
    fake.chat_pages.lock().unwrap().extend([
        first_page(),
        RemotePage {
            items: vec![edited("<p>older edit</p>", 44)],
            next_link: None,
            older_unfollowed: false,
            oldest_at: Some(base() + Duration::minutes(7)),
        },
    ]);
    engine.fill_unknown_lines(no_pause(), || true).await;
    let record = engine.sidebar().unwrap().chats.remove(0);
    assert_eq!(record.last_message_at, Some(base() + Duration::minutes(50)));
    assert_eq!(record.last_message_preview.as_deref(), Some("newest edit"));
}
#[tokio::test]
async fn a_departure_check_keeps_the_time_when_a_page_read_for_the_line_fails() {
    let fake = Arc::new(Fake::default());
    fake.set_chat_messages(numbered(5));
    let engine = chat_engine(&fake, small_pages()).await;
    engine.fetch_newer(CHAT).await.unwrap();
    engine
        .store()
        .touch_chat_time(CHAT, base() + Duration::minutes(30))
        .unwrap();
    *fake.chats.lock().unwrap() = vec![listed_with_departure(50)];
    engine.refresh_sidebar().await.unwrap();
    let mut edited = message(6, 10, "<p>edited</p>");
    edited.last_edited_date_time = Some(base() + Duration::minutes(45));
    fake.chat_pages.lock().unwrap().push_back(RemotePage {
        items: vec![
            departure(8, 50),
            serde_json::from_value(ended_call(40)).unwrap(),
            edited,
        ],
        next_link: Some("older".to_owned()),
        older_unfollowed: false,
        oldest_at: Some(base() + Duration::minutes(30)),
    });
    // The second page, read only for the line, is refused.
    *fake.refused_chat_links.lock().unwrap() = Some(429);
    engine.fill_unknown_lines(no_pause(), || true).await;
    let record = engine.sidebar().unwrap().chats.remove(0);
    assert_eq!(record.last_message_at, Some(base() + Duration::minutes(40)));
    assert_eq!(record.preview_at, Some(base() + Duration::minutes(5)));
    // A later run reads the line again, and then the check is done.
    *fake.refused_chat_links.lock().unwrap() = None;
    let mut edited = message(6, 10, "<p>edited</p>");
    edited.last_edited_date_time = Some(base() + Duration::minutes(45));
    fake.chat_pages.lock().unwrap().extend([
        RemotePage {
            items: vec![
                departure(8, 50),
                serde_json::from_value(ended_call(40)).unwrap(),
                edited,
            ],
            next_link: Some("older".to_owned()),
            older_unfollowed: false,
            oldest_at: Some(base() + Duration::minutes(30)),
        },
        RemotePage {
            items: vec![message(9, 7, "<p>older</p>")],
            next_link: None,
            older_unfollowed: false,
            oldest_at: Some(base() + Duration::minutes(7)),
        },
    ]);
    engine.fill_unknown_lines(no_pause(), || true).await;
    let record = engine.sidebar().unwrap().chats.remove(0);
    assert_eq!(record.last_message_preview.as_deref(), Some("edited"));
    assert_eq!(record.preview_at, Some(base() + Duration::minutes(10)));
    let asked = fake.chat_links.lock().unwrap().len();
    engine.fill_unknown_lines(no_pause(), || true).await;
    assert_eq!(fake.chat_links.lock().unwrap().len(), asked);
}

#[tokio::test]
async fn a_chat_hidden_before_its_listed_departure_keeps_its_row() {
    let fake = Arc::new(Fake::default());
    let engine = chat_engine(&fake, small_pages()).await;
    *fake.chats.lock().unwrap() = vec![listed_with_departure(50)];
    engine.refresh_sidebar().await.unwrap();
    // Another client hid the chat at minute 30, after its message and before the departure.
    let hidden_at = base() + Duration::minutes(30);
    *fake.timed_hides.lock().unwrap() = vec![(CHAT.to_owned(), hidden_at.timestamp_millis())];
    engine.refresh_sidebar().await.unwrap();
    // As the listing counts the departure, the chat stays, at its own time.
    let record = engine.store().chat(CHAT).unwrap().unwrap();
    assert_eq!(record.last_message_at, Some(base() + Duration::minutes(5)));
}

#[tokio::test]
async fn a_chat_hidden_before_a_departure_listed_with_the_hide_keeps_its_row() {
    let fake = Arc::new(Fake::default());
    let engine = chat_engine(&fake, small_pages()).await;
    // The departure and a hide at minute 30, after the stored message, arrive in one refresh.
    *fake.chats.lock().unwrap() = vec![listed_with_departure(50)];
    let hidden_at = base() + Duration::minutes(30);
    *fake.timed_hides.lock().unwrap() = vec![(CHAT.to_owned(), hidden_at.timestamp_millis())];
    engine.refresh_sidebar().await.unwrap();
    let record = engine.store().chat(CHAT).unwrap().unwrap();
    assert_eq!(record.last_message_at, Some(base() + Duration::minutes(5)));
}

#[tokio::test]
async fn a_departure_check_writes_the_line_of_a_message_with_a_finer_time() {
    let fake = Arc::new(Fake::default());
    fake.set_chat_messages(numbered(5));
    let engine = chat_engine(&fake, SyncConfig::default()).await;
    engine.fetch_newer(CHAT).await.unwrap();
    let mut missed = message(6, 40, "<p>before she left</p>");
    // Read with a time finer than the millisecond the store keeps.
    missed.created_date_time = Some(base() + Duration::minutes(40) + Duration::microseconds(500));
    let mut messages = numbered(5);
    messages.extend([missed, departure(7, 50)]);
    fake.set_chat_messages(messages);
    *fake.chats.lock().unwrap() = vec![listed_with_departure(50)];
    engine.refresh_sidebar().await.unwrap();
    engine
        .fill_unknown_lines(std::time::Duration::ZERO, || true)
        .await;
    let record = engine.sidebar().unwrap().chats.remove(0);
    assert_eq!(record.last_message_at, Some(base() + Duration::minutes(40)));
    assert_eq!(
        record.last_message_preview.as_deref(),
        Some("before she left")
    );
}

fn read_gate() -> (Arc<tokio::sync::Notify>, Arc<tokio::sync::Notify>) {
    (
        Arc::new(tokio::sync::Notify::new()),
        Arc::new(tokio::sync::Notify::new()),
    )
}

/// Message 6 at minute 20 is the stored line; Ada leaves at minute 50, and the check's one page
/// holds the departure and message 6 as the server had it.
async fn departure_check_paused_on_its_read(fake: &Arc<Fake>) -> SyncEngine<Handle> {
    let mut messages = numbered(5);
    messages.push(message(6, 20, "<p>before they left</p>"));
    fake.set_chat_messages(messages);
    let engine = chat_engine(fake, small_pages()).await;
    engine.fetch_newer(CHAT).await.unwrap();
    *fake.chats.lock().unwrap() = vec![listed_with_departure(50)];
    engine.refresh_sidebar().await.unwrap();
    fake.chat_pages.lock().unwrap().push_back(RemotePage {
        items: vec![departure(8, 50), message(6, 20, "<p>before they left</p>")],
        next_link: None,
        older_unfollowed: false,
        oldest_at: Some(base() + Duration::minutes(20)),
    });
    engine
}

#[tokio::test]
async fn a_departure_check_keeps_a_deletion_stored_while_it_reads() {
    let fake = Arc::new(Fake::default());
    let engine = departure_check_paused_on_its_read(&fake).await;
    let (entered, release) = read_gate();
    *fake.pause_newest_chat_fetch.lock().unwrap() = Some((entered.clone(), release.clone()));
    let at = base() + Duration::minutes(20);
    tokio::join!(engine.fill_unknown_lines(no_pause(), || true), async {
        entered.notified().await;
        // A sync stores the deletion of message 6 and its line while the read waits.
        let store = engine.store();
        let mut deleted = store
            .messages_by_id(CHAT, &["m0006".to_owned()])
            .unwrap()
            .remove("m0006")
            .unwrap();
        deleted.deleted = true;
        deleted.body_html.clear();
        deleted.edited_at = Some(base() + Duration::minutes(55));
        store.upsert_messages(&[deleted]).unwrap();
        let line = store::ChatPreview {
            text: None,
            sender_id: Some("user-ada"),
            sender_name: Some("Ada Example"),
            deleted: true,
        };
        assert!(store.fill_chat_line(CHAT, at, at, &line).unwrap());
        release.notify_one();
    });
    let record = engine.sidebar().unwrap().chats.remove(0);
    assert!(record.last_message_deleted);
    assert_eq!(record.last_message_preview, None);
}

#[tokio::test]
async fn a_departure_check_writes_nothing_to_a_chat_cleared_while_it_reads() {
    let fake = Arc::new(Fake::default());
    let engine = departure_check_paused_on_its_read(&fake).await;
    let (entered, release) = read_gate();
    *fake.pause_newest_chat_fetch.lock().unwrap() = Some((entered.clone(), release.clone()));
    tokio::join!(engine.fill_unknown_lines(no_pause(), || true), async {
        entered.notified().await;
        // The history is cleared, and a sync makes the row again from a call at minute 45,
        // which gives the chat no line of its own.
        let mut replacement = engine.store().chat(CHAT).unwrap().unwrap();
        engine.remove_chat_history(CHAT).await.unwrap();
        replacement.last_message_at = Some(base() + Duration::minutes(45));
        replacement.last_message_preview = None;
        replacement.last_message_sender_id = None;
        replacement.last_message_sender_name = None;
        replacement.preview_at = None;
        engine.store().upsert_chats(&[replacement]).unwrap();
        release.notify_one();
    });
    let record = engine.store().chat(CHAT).unwrap().unwrap();
    assert_eq!(record.last_message_preview, None);
    assert_eq!(record.preview_at, None);
}
#[tokio::test]
async fn a_departure_check_stops_at_the_stored_line() {
    let fake = Arc::new(Fake::default());
    let mut messages = numbered(5);
    messages.push(message(6, 25, "<p>kept</p>"));
    fake.set_chat_messages(messages);
    let engine = chat_engine(&fake, small_pages()).await;
    engine.fetch_newer(CHAT).await.unwrap();
    engine
        .store()
        .touch_chat_time(CHAT, base() + Duration::minutes(30))
        .unwrap();
    *fake.chats.lock().unwrap() = vec![listed_with_departure(50)];
    engine.refresh_sidebar().await.unwrap();
    // The first page reaches the stored line of minute 25: nothing older replaces it.
    let mut edited = message(7, 10, "<p>edited</p>");
    edited.last_edited_date_time = Some(base() + Duration::minutes(45));
    fake.chat_pages.lock().unwrap().extend([
        RemotePage {
            items: vec![departure(8, 50), edited],
            next_link: Some("older".to_owned()),
            older_unfollowed: false,
            oldest_at: Some(base() + Duration::minutes(25)),
        },
        RemotePage {
            items: vec![message(9, 20, "<p>older</p>")],
            next_link: None,
            older_unfollowed: false,
            oldest_at: Some(base() + Duration::minutes(20)),
        },
    ]);
    engine.fill_unknown_lines(no_pause(), || true).await;
    let record = engine.sidebar().unwrap().chats.remove(0);
    assert_eq!(record.last_message_preview.as_deref(), Some("kept"));
    assert_eq!(*fake.chat_links.lock().unwrap().last().unwrap(), None);
}
#[tokio::test]
async fn a_departure_check_reads_the_server_when_a_sync_cached_only_the_departures() {
    let fake = Arc::new(Fake::default());
    let engine = chat_engine(&fake, small_pages()).await;
    let mut messages = numbered(5);
    messages.push(message(6, 30, "<p>before they left</p>"));
    messages.extend((7..=21).map(|id| departure(id, 31 + i64::from(id))));
    fake.set_chat_messages(messages);
    *fake.chats.lock().unwrap() = vec![listed_with_departure(52)];
    engine.refresh_sidebar().await.unwrap();
    // The chat's first sync reads its newest page: departures only, past the listed one.
    engine.fetch_newer(CHAT).await.unwrap();
    let store = engine.store();
    assert!(
        store.sync_state(CHAT).unwrap().unwrap().newest_seen
            >= Some(base() + Duration::minutes(52))
    );
    let cached = store.messages(CHAT, None, 100).unwrap();
    assert!(cached.iter().all(|record| record.message_id != "m0006"));

    engine.fill_unknown_lines(no_pause(), || true).await;
    let record = engine.sidebar().unwrap().chats.remove(0);
    assert_eq!(record.last_message_at, Some(base() + Duration::minutes(30)));
    assert_eq!(
        record.last_message_preview.as_deref(),
        Some("before they left")
    );
}
#[tokio::test]
async fn a_departure_check_that_does_not_cover_the_line_leaves_the_line_unknown() {
    let fake = Arc::new(Fake::default());
    let engine = chat_engine(&fake, small_pages()).await;
    // The chat's line is not known, as when the listing named a call last.
    let mut record = engine.store().chat(CHAT).unwrap().unwrap();
    record.preview_at = None;
    record.last_message_preview = None;
    engine.store().upsert_chats(&[record]).unwrap();
    *fake.chats.lock().unwrap() = vec![listed_with_departure(50)];
    engine.refresh_sidebar().await.unwrap();
    let chat = engine.store().chat(CHAT).unwrap().unwrap();
    assert_eq!((chat.preview_at, chat.last_message_preview), (None, None));
    // Three pages of departures, and a message edited lately on the first: the read stops at its
    // page limit before it covers the line, and a newer message may wait past it.
    let mut edited = message(6, 30, "<p>edited lately</p>");
    edited.last_edited_date_time = Some(base() + Duration::minutes(49));
    let page = |items, minute| RemotePage {
        items,
        next_link: Some(format!("before-{minute}")),
        older_unfollowed: false,
        oldest_at: Some(base() + Duration::minutes(minute)),
    };
    fake.chat_pages.lock().unwrap().extend([
        page(vec![departure(9, 50), edited], 48),
        page(vec![departure(8, 47)], 46),
        page(vec![departure(7, 45)], 44),
    ]);
    engine.fill_unknown_lines(no_pause(), || true).await;
    let chat = engine.store().chat(CHAT).unwrap().unwrap();
    assert_eq!(chat.last_message_at, Some(base() + Duration::minutes(5)));
    assert_eq!(chat.last_message_preview, None);
}
#[tokio::test]
async fn a_departure_check_behind_an_unfollowed_link_keeps_the_chat() {
    let fake = Arc::new(Fake::default());
    fake.set_chat_messages(numbered(5));
    let engine = chat_engine(&fake, small_pages()).await;
    engine.fetch_newer(CHAT).await.unwrap();
    *fake.chats.lock().unwrap() = vec![listed_with_departure(50)];
    engine.refresh_sidebar().await.unwrap();
    let mut edited = message(6, 20, "<p>edited lately</p>");
    edited.last_edited_date_time = Some(base() + Duration::minutes(49));
    // No link to follow, but older history behind one this client does not follow.
    fake.chat_pages.lock().unwrap().push_back(RemotePage {
        items: vec![departure(8, 50), edited],
        next_link: None,
        older_unfollowed: true,
        oldest_at: Some(base() + Duration::minutes(48)),
    });
    engine.fill_unknown_lines(no_pause(), || true).await;
    let record = engine.sidebar().unwrap().chats.remove(0);
    assert_eq!(record.last_message_at, Some(base() + Duration::minutes(5)));
    assert_eq!(record.last_message_preview.as_deref(), Some("n5"));
}
#[tokio::test]
async fn a_departure_check_writes_nothing_after_a_sign_out_during_its_read() {
    let fake = Arc::new(Fake::default());
    fake.set_chat_messages(numbered(5));
    let engine = chat_engine(&fake, SyncConfig::default()).await;
    engine.fetch_newer(CHAT).await.unwrap();
    let mut messages = numbered(5);
    messages.push(message(6, 40, "<p>before she left</p>"));
    messages.push(departure(7, 50));
    fake.set_chat_messages(messages);
    *fake.chats.lock().unwrap() = vec![listed_with_departure(50)];
    engine.refresh_sidebar().await.unwrap();
    // Live when the check starts, signed out once its page is read.
    let asked = std::sync::atomic::AtomicUsize::new(0);
    engine
        .fill_unknown_lines(no_pause(), || {
            asked.fetch_add(1, std::sync::atomic::Ordering::SeqCst) == 0
        })
        .await;
    let record = engine.sidebar().unwrap().chats.remove(0);
    assert_eq!(record.last_message_at, Some(base() + Duration::minutes(5)));
    assert_eq!(record.last_message_preview.as_deref(), Some("n5"));
    assert_eq!(
        engine
            .store()
            .chats_with_unchecked_departure(20)
            .unwrap()
            .len(),
        1
    );
}
#[tokio::test]
async fn a_departure_check_writes_the_line_when_the_time_was_raised_before() {
    let fake = Arc::new(Fake::default());
    fake.set_chat_messages(numbered(5));
    let engine = chat_engine(&fake, SyncConfig::default()).await;
    engine.fetch_newer(CHAT).await.unwrap();
    let mut messages = numbered(5);
    messages.push(message(6, 40, "<p>before she left</p>"));
    messages.push(departure(7, 50));
    fake.set_chat_messages(messages);
    *fake.chats.lock().unwrap() = vec![listed_with_departure(50)];
    engine.refresh_sidebar().await.unwrap();
    // An earlier try raised the time and failed before the line.
    engine
        .store()
        .touch_chat_time(CHAT, base() + Duration::minutes(40))
        .unwrap();
    engine.fill_unknown_lines(no_pause(), || true).await;
    let record = engine.sidebar().unwrap().chats.remove(0);
    assert_eq!(record.last_message_at, Some(base() + Duration::minutes(40)));
    assert_eq!(
        record.last_message_preview.as_deref(),
        Some("before she left")
    );
}
/// Read, hidden or cleared up to the listed departure, which the chat list shows at the earlier
/// message's time: the same listing does not bring the chat back.
#[tokio::test]
async fn read_hide_and_remove_history_reach_a_listed_departure() {
    let departed_ms = (base() + Duration::minutes(50)).timestamp_millis();
    for action in ["read", "hide", "remove history"] {
        let fake = Arc::new(Fake::default());
        fake.set_chat_messages(numbered(5));
        let engine = chat_engine(&fake, SyncConfig::default()).await;
        engine.fetch_newer(CHAT).await.unwrap();
        *fake.chats.lock().unwrap() = vec![listed_with_departure(50)];
        engine.refresh_sidebar().await.unwrap();
        match action {
            "read" => {
                engine.mark_read(CHAT).await.unwrap();
                let calls = fake.calls();
                assert!(
                    calls.iter().any(
                        |call| call.starts_with(&format!("read horizon {CHAT} {departed_ms};"))
                    ),
                    "{calls:?}"
                );
                continue;
            }
            "hide" => engine.hide_chat(CHAT).await.unwrap(),
            _ => {
                engine.remove_chat_history(CHAT).await.unwrap();
                assert!(
                    fake.calls()
                        .contains(&format!("clear history {CHAT} {}", departed_ms + 1))
                );
            }
        }
        engine.refresh_sidebar().await.unwrap();
        assert!(engine.sidebar().unwrap().chats.is_empty(), "{action}");
    }
}
#[tokio::test]
async fn a_restart_neither_walks_on_nor_reads_again_for_a_listed_departure() {
    let fake = Arc::new(Fake::default());
    *fake.chats.lock().unwrap() = many_chats(120);
    let store = Arc::new(Store::open_in_memory().unwrap());
    let config = SyncConfig {
        chat_page_size: 25,
        ..SyncConfig::default()
    };
    let engine = SyncEngine::with_config(Handle(fake.clone()), store.clone(), config.clone());
    engine.refresh_sidebar().await.unwrap();
    let mut chats = many_chats(120);
    departed(&mut chats[0], 500);
    *fake.chats.lock().unwrap() = chats;
    engine.refresh_sidebar().await.unwrap();
    engine.fill_unknown_lines(no_pause(), || true).await;
    assert!(store.chats_with_unchecked_departure(20).unwrap().is_empty());
    drop(engine);

    let restarted = SyncEngine::with_config(Handle(fake.clone()), store.clone(), config);
    *fake.chat_page_calls.lock().unwrap() = 0;
    assert_eq!(restarted.refresh_sidebar().await.unwrap().chat_pages, 1);
    // The departure stays checked: nothing to read for it again.
    assert!(store.chats_with_unchecked_departure(20).unwrap().is_empty());
}
#[tokio::test]
async fn a_departure_check_that_keeps_failing_is_given_up() {
    let fake = Arc::new(Fake::default());
    fake.set_chat_messages(numbered(5));
    let engine = chat_engine(&fake, SyncConfig::default()).await;
    engine.fetch_newer(CHAT).await.unwrap();
    *fake.chats.lock().unwrap() = vec![listed_with_departure(50)];
    engine.refresh_sidebar().await.unwrap();
    *fake.chat_messages_fail.lock().unwrap() = true;
    let requests = *fake.chat_calls.lock().unwrap();
    for _ in 0..3 {
        engine.fill_unknown_lines(no_pause(), || true).await;
    }
    assert_eq!(*fake.chat_calls.lock().unwrap(), requests + 2);
    let record = engine.sidebar().unwrap().chats.remove(0);
    assert_eq!(record.last_message_at, Some(base() + Duration::minutes(5)));
}
#[tokio::test]
async fn a_departure_check_that_fails_across_a_restart_is_given_up() {
    let fake = Arc::new(Fake::default());
    fake.set_chat_messages(numbered(5));
    let engine = chat_engine(&fake, SyncConfig::default()).await;
    let store = engine.store().clone();
    engine.fetch_newer(CHAT).await.unwrap();
    *fake.chats.lock().unwrap() = vec![listed_with_departure(50)];
    engine.refresh_sidebar().await.unwrap();
    *fake.chat_messages_fail.lock().unwrap() = true;
    let requests = *fake.chat_calls.lock().unwrap();
    engine.fill_unknown_lines(no_pause(), || true).await;
    drop(engine);

    let restarted = SyncEngine::with_config(Handle(fake.clone()), store, SyncConfig::default());
    for _ in 0..2 {
        restarted.fill_unknown_lines(no_pause(), || true).await;
    }
    // One try before the restart and one after: then the check is given up.
    assert_eq!(*fake.chat_calls.lock().unwrap(), requests + 2);
}
#[tokio::test]
async fn a_message_before_more_departures_than_a_page_is_found_on_an_older_page() {
    let fake = Arc::new(Fake::default());
    fake.set_chat_messages(numbered(5));
    let engine = chat_engine(&fake, small_pages()).await;
    engine.fetch_newer(CHAT).await.unwrap();
    let mut messages = numbered(5);
    messages.push(message(6, 30, "<p>before they left</p>"));
    // More departures than one page of 10.
    messages.extend((7..=21).map(|id| departure(id, 31 + i64::from(id))));
    fake.set_chat_messages(messages);
    *fake.chats.lock().unwrap() = vec![listed_with_departure(52)];
    engine.refresh_sidebar().await.unwrap();
    let requests = *fake.chat_calls.lock().unwrap();
    engine.fill_unknown_lines(no_pause(), || true).await;
    let record = engine.sidebar().unwrap().chats.remove(0);
    assert_eq!(record.last_message_at, Some(base() + Duration::minutes(30)));
    assert_eq!(
        record.last_message_preview.as_deref(),
        Some("before they left")
    );
    assert_eq!(*fake.chat_calls.lock().unwrap(), requests + 2);
}
#[tokio::test]
async fn a_listed_departure_with_no_message_before_it_keeps_the_chat_time() {
    let fake = Arc::new(Fake::default());
    fake.set_chat_messages(numbered(5));
    let engine = chat_engine(&fake, SyncConfig::default()).await;
    engine.fetch_newer(CHAT).await.unwrap();
    let mut messages = numbered(5);
    messages.push(departure(6, 50));
    fake.set_chat_messages(messages);
    *fake.chats.lock().unwrap() = vec![listed_with_departure(50)];
    engine.refresh_sidebar().await.unwrap();
    engine
        .fill_unknown_lines(std::time::Duration::ZERO, || true)
        .await;
    let record = engine.sidebar().unwrap().chats.remove(0);
    assert_eq!(record.last_message_at, Some(base() + Duration::minutes(5)));
    assert_eq!(record.last_message_preview.as_deref(), Some("n5"));
}
#[tokio::test]
async fn a_listed_departure_or_rename_keeps_the_chat_at_its_last_message() {
    for detail in [
        json!({"@odata.type": "#microsoft.graph.membersLeftEventMessageDetail",
            "members": [{"id": "user-ada"}], "initiator": {"user": {"id": "user-ada"}}}),
        json!({"@odata.type": "#microsoft.graph.chatRenamedEventMessageDetail", "chatDisplayName": "Daily"}),
    ] {
        let fake = Arc::new(Fake::default());
        fake.set_chat_messages(numbered(5));
        let engine = chat_engine(&fake, SyncConfig::default()).await;
        engine.fetch_newer(CHAT).await.unwrap();
        let mut listed = chat(CHAT, Some("Planning"), 50, 5, "user-ada", false);
        let preview = listed.last_message_preview.as_mut().unwrap();
        preview.message_type = Some("systemEventMessage".to_owned());
        preview.event_detail = Some(detail.clone());
        *fake.chats.lock().unwrap() = vec![listed];
        engine.refresh_sidebar().await.unwrap();
        let record = engine.sidebar().unwrap().chats.remove(0);
        assert_eq!(
            record.last_message_at,
            Some(base() + Duration::minutes(5)),
            "{detail}"
        );
        assert_eq!(record.last_message_preview.as_deref(), Some("n5"));
    }
}

fn squad_with_an_unread_channel(fake: &Fake) {
    *fake.teams.lock().unwrap() =
        vec![serde_json::from_value(json!({"id": "team-1", "displayName": "Squad"})).unwrap()];
    fake.read_states.lock().unwrap().push((
        CHANNEL.to_owned(),
        chatsvc::ReadHorizon {
            consumed_until_ms: 5,
            last_message_ms: 9,
            last_message_from: Some("8:orgid:user-ada".to_owned()),
            ..chatsvc::ReadHorizon::default()
        },
    ));
}

fn sidebar_changes(events: &mut tokio::sync::broadcast::Receiver<CoreEvent>) -> usize {
    std::iter::from_fn(|| events.try_recv().ok())
        .filter(|event| *event == CoreEvent::SidebarChanged)
        .count()
}

/// Fails instead of waiting forever when the change only comes at the end of the sync.
async fn next_sidebar_change(events: &mut tokio::sync::broadcast::Receiver<CoreEvent>) {
    tokio::time::timeout(std::time::Duration::from_secs(10), async {
        while events.recv().await.unwrap() != CoreEvent::SidebarChanged {}
    })
    .await
    .expect("the window hears of the chats before the sync ends");
}

fn pages_of_two() -> SyncConfig {
    SyncConfig {
        chat_page_size: 2,
        ..SyncConfig::default()
    }
}

#[tokio::test]
async fn the_first_sync_shows_the_first_page_with_its_states_while_the_rest_loads() {
    let fake = Arc::new(Fake::default());
    *fake.chats.lock().unwrap() = many_chats(5);
    fake.muted_states
        .lock()
        .unwrap()
        .push(("19:c005@thread.v2".to_owned(), true));
    fake.hidden_states
        .lock()
        .unwrap()
        .push(("19:c004@thread.v2".to_owned(), true));
    squad_with_an_unread_channel(&fake);
    let (channels_asked, release_channels) = read_gate();
    *fake.pause_channels.lock().unwrap() = Some((channels_asked.clone(), release_channels.clone()));
    let (entered, release) = read_gate();
    *fake.pause_chats_at.lock().unwrap() = Some((entered.clone(), release.clone()));
    let engine = engine_with(&fake, pages_of_two());
    let mut events = engine.subscribe();

    let (summary, ()) = tokio::join!(engine.refresh_sidebar(), async {
        channels_asked.notified().await;
        entered.notified().await;
        next_sidebar_change(&mut events).await;
        let sidebar = engine.sidebar().unwrap();
        // Not a team without its channels.
        assert!(sidebar.teams.is_empty());
        let shown: Vec<(&str, bool)> = sidebar
            .chats
            .iter()
            .map(|chat| (chat.id.as_str(), chat.muted))
            .collect();
        assert_eq!(shown, [("19:c005@thread.v2", true)]);

        // The teams end while the next page still loads.
        release_channels.notify_one();
        next_sidebar_change(&mut events).await;
        let sidebar = engine.sidebar().unwrap();
        assert_eq!(sidebar.chats.len(), 1);
        assert!(sidebar.teams[0].channels[0].unread);
        release.notify_one();
    });

    assert_eq!(summary.unwrap().chat_pages, 3);
    assert!(sidebar_changes(&mut events) > 0);
    let sidebar = engine.sidebar().unwrap();
    assert!(
        !sidebar
            .chats
            .iter()
            .any(|chat| chat.id == "19:c004@thread.v2")
    );
    assert!(sidebar.chats.len() >= 4);
}

#[tokio::test]
async fn slow_notes_do_not_hold_back_the_chats() {
    let fake = Arc::new(Fake::default());
    *fake.chats.lock().unwrap() = many_chats(1);
    fake.read_states.lock().unwrap().push((
        teams_core::NOTES_CHAT_ID.to_owned(),
        chatsvc::ReadHorizon {
            last_message_ms: 9,
            ..chatsvc::ReadHorizon::default()
        },
    ));
    let (entered, release) = read_gate();
    *fake.pause_newest_chat_fetch.lock().unwrap() = Some((entered.clone(), release.clone()));
    let engine = engine_with(&fake, SyncConfig::default());
    let mut events = engine.subscribe();

    let (summary, ()) = tokio::join!(engine.refresh_sidebar(), async {
        entered.notified().await;
        next_sidebar_change(&mut events).await;
        assert!(engine.store().chat("19:c001@thread.v2").unwrap().is_some());
        release.notify_one();
    });
    summary.unwrap();
}

#[tokio::test]
async fn slow_teams_do_not_hold_back_the_chats() {
    let fake = Arc::new(Fake::default());
    *fake.chats.lock().unwrap() = many_chats(1);
    squad_with_an_unread_channel(&fake);
    let (entered, release) = read_gate();
    *fake.pause_channels.lock().unwrap() = Some((entered.clone(), release.clone()));
    let engine = engine_with(&fake, SyncConfig::default());
    let mut events = engine.subscribe();

    let (summary, ()) = tokio::join!(engine.refresh_sidebar(), async {
        entered.notified().await;
        next_sidebar_change(&mut events).await;
        let sidebar = engine.sidebar().unwrap();
        assert!(
            sidebar
                .chats
                .iter()
                .any(|chat| chat.id == "19:c001@thread.v2")
        );
        release.notify_one();
    });

    summary.unwrap();
    assert!(sidebar_changes(&mut events) > 0);
    assert!(engine.sidebar().unwrap().teams[0].channels[0].unread);
}

#[tokio::test]
async fn a_first_sync_that_breaks_off_shows_what_it_read_and_the_next_one_reads_all() {
    let fake = Arc::new(Fake::default());
    *fake.chats.lock().unwrap() = many_chats(5);
    *fake.chats_fail.lock().unwrap() = true;
    let engine = engine_with(&fake, pages_of_two());
    let mut events = engine.subscribe();

    engine.refresh_sidebar().await.unwrap_err();
    assert!(sidebar_changes(&mut events) > 0);
    assert_eq!(engine.sidebar().unwrap().chats.len(), 2);

    *fake.chats_fail.lock().unwrap() = false;
    let summary = engine.refresh_sidebar().await.unwrap();
    assert!(summary.full_chat_refresh);
    assert_eq!(summary.chat_pages, 3);
}

#[tokio::test]
async fn a_sync_without_news_tells_the_window_once() {
    let fake = Arc::new(Fake::default());
    *fake.chats.lock().unwrap() = many_chats(5);
    let engine = engine_with(&fake, pages_of_two());
    engine.refresh_sidebar().await.unwrap();
    let mut events = engine.subscribe();

    engine.refresh_sidebar().await.unwrap();
    assert_eq!(sidebar_changes(&mut events), 1);
}

#[tokio::test]
async fn what_the_user_does_during_the_first_sync_outlives_it() {
    let fake = Arc::new(Fake::default());
    *fake.chats.lock().unwrap() = many_chats(5);
    fake.muted_states
        .lock()
        .unwrap()
        .push(("19:c005@thread.v2".to_owned(), false));
    let (entered, release) = read_gate();
    *fake.pause_chats_at.lock().unwrap() = Some((entered.clone(), release.clone()));
    let engine = engine_with(&fake, pages_of_two());

    let (summary, ()) = tokio::join!(engine.refresh_sidebar(), async {
        entered.notified().await;
        engine
            .set_chat_muted("19:c005@thread.v2", true)
            .await
            .unwrap();
        // A chat started now is on no page of the listing.
        let mut started = engine.store().chat("19:c005@thread.v2").unwrap().unwrap();
        started.id = "19:started@thread.v2".to_owned();
        engine.store().upsert_chats(&[started]).unwrap();
        release.notify_one();
    });

    summary.unwrap();
    let store = engine.store();
    assert!(store.chat("19:c005@thread.v2").unwrap().unwrap().muted);
    assert!(store.chat("19:started@thread.v2").unwrap().is_some());
}

#[tokio::test]
async fn a_muted_chat_stays_muted_when_the_next_states_cannot_be_read() {
    let fake = Arc::new(Fake::default());
    *fake.chats.lock().unwrap() = vec![chat(CHAT, Some("Planning"), 5, 5, ME, false)];
    fake.muted_states
        .lock()
        .unwrap()
        .push((CHAT.to_owned(), false));
    let engine = engine_with(&fake, SyncConfig::default());
    engine.refresh_sidebar().await.unwrap();
    engine.set_chat_muted(CHAT, true).await.unwrap();

    *fake.muted_fails.lock().unwrap() = true;
    engine.refresh_sidebar().await.unwrap();
    assert!(engine.store().chat(CHAT).unwrap().unwrap().muted);
}

#[tokio::test]
async fn the_app_bar_follows_the_account_only_when_the_order_changed_there() {
    use chatsvc::app_bar::{
        ACTIVITY_APP_ID, CALENDAR_APP_ID, CALLS_APP_ID, CHAT_APP_ID, TEAMS_APP_ID,
    };

    let pinned = |ids: [&str; 5]| -> Vec<chatsvc::PinnedApp> {
        (1..)
            .zip(ids)
            .map(|(order, app_id)| chatsvc::PinnedApp {
                app_id: app_id.to_owned(),
                order: f64::from(order),
            })
            .collect()
    };
    let fake = Arc::new(Fake::default());
    *fake.app_bar_pinned.lock().unwrap() = pinned([
        CALLS_APP_ID,
        ACTIVITY_APP_ID,
        CHAT_APP_ID,
        TEAMS_APP_ID,
        CALENDAR_APP_ID,
    ]);
    let engine = engine_with(&fake, SyncConfig::default());
    let stored = || engine.store().meta(teams_core::META_RAIL_ORDER).unwrap();

    assert_eq!(
        engine.refresh_app_bar_order().await.unwrap().as_deref(),
        Some("calls,activity,chat,teams,calendar,agents"),
        "nothing was sorted here yet"
    );

    let sorted_here = "activity,agents,chat,teams,calendar,calls";
    engine
        .store()
        .set_meta(teams_core::META_RAIL_ORDER, sorted_here)
        .unwrap();
    assert_eq!(engine.refresh_app_bar_order().await.unwrap(), None);
    assert_eq!(stored().as_deref(), Some(sorted_here));

    *fake.app_bar_pinned.lock().unwrap() = pinned([
        CHAT_APP_ID,
        CALLS_APP_ID,
        ACTIVITY_APP_ID,
        TEAMS_APP_ID,
        CALENDAR_APP_ID,
    ]);
    let changed = "chat,agents,calls,activity,teams,calendar";
    assert_eq!(
        engine.refresh_app_bar_order().await.unwrap().as_deref(),
        Some(changed)
    );

    *fake.app_bar_pinned_fail.lock().unwrap() = true;
    assert!(engine.refresh_app_bar_order().await.is_err());
    assert_eq!(stored().as_deref(), Some(changed));
}

#[tokio::test]
async fn an_order_sorted_here_before_the_first_read_stays() {
    use chatsvc::app_bar::{ACTIVITY_APP_ID, CHAT_APP_ID};

    let fake = Arc::new(Fake::default());
    *fake.app_bar_pinned.lock().unwrap() = vec![
        chatsvc::PinnedApp {
            app_id: ACTIVITY_APP_ID.to_owned(),
            order: 1.,
        },
        chatsvc::PinnedApp {
            app_id: CHAT_APP_ID.to_owned(),
            order: 2.,
        },
    ];
    let engine = engine_with(&fake, SyncConfig::default());
    let sorted_here = "chat,activity,teams,calendar,calls,agents";
    engine
        .store()
        .set_meta(teams_core::META_RAIL_ORDER, sorted_here)
        .unwrap();
    assert_eq!(engine.refresh_app_bar_order().await.unwrap(), None);
    assert_eq!(
        engine
            .store()
            .meta(teams_core::META_RAIL_ORDER)
            .unwrap()
            .as_deref(),
        Some(sorted_here)
    );
}

#[tokio::test]
async fn saving_app_bar_order_preserves_other_pinned_apps_and_skips_agents_only_moves() {
    use chatsvc::app_bar::{
        ACTIVITY_APP_ID, CALENDAR_APP_ID, CALLS_APP_ID, CHAT_APP_ID, FILES_APP_ID, TEAMS_APP_ID,
    };

    let fake = Arc::new(Fake::default());
    *fake.app_bar_pinned.lock().unwrap() = vec![
        chatsvc::PinnedApp {
            app_id: ACTIVITY_APP_ID.to_owned(),
            order: 1.0,
        },
        chatsvc::PinnedApp {
            app_id: FILES_APP_ID.to_owned(),
            order: 2.0,
        },
        chatsvc::PinnedApp {
            app_id: CHAT_APP_ID.to_owned(),
            order: 3.0,
        },
        chatsvc::PinnedApp {
            app_id: TEAMS_APP_ID.to_owned(),
            order: 4.0,
        },
        chatsvc::PinnedApp {
            app_id: CALENDAR_APP_ID.to_owned(),
            order: 5.0,
        },
        chatsvc::PinnedApp {
            app_id: CALLS_APP_ID.to_owned(),
            order: 6.0,
        },
    ];
    let engine = engine_with(&fake, SyncConfig::default());
    engine.refresh_app_bar_order().await.unwrap();

    // Moving only Agents does not write to Teams.
    assert!(
        !engine
            .save_app_bar_order("activity,agents,chat,teams,calendar,calls", &[])
            .await
            .unwrap()
    );
    assert!(fake.saved_app_bar_pinned.lock().unwrap().is_empty());

    // Moving Calls to the front writes all pinned apps, keeping Files in slot 2.
    assert!(
        engine
            .save_app_bar_order("calls,agents,activity,chat,teams,calendar", &[])
            .await
            .unwrap()
    );
    let saved = fake.saved_app_bar_pinned.lock().unwrap();
    assert_eq!(saved.len(), 1);
    let ids: Vec<_> = saved[0].iter().map(|app| app.app_id.as_str()).collect();
    assert_eq!(
        ids,
        [
            CALLS_APP_ID,
            FILES_APP_ID,
            ACTIVITY_APP_ID,
            CHAT_APP_ID,
            TEAMS_APP_ID,
            CALENDAR_APP_ID,
        ]
    );
    drop(saved);

    // An incomplete pinned list fails strict read and does not write anything.
    *fake.app_bar_pinned_strict_fail.lock().unwrap() = true;
    assert!(
        engine
            .save_app_bar_order("activity,chat,teams,calendar,calls,agents", &[])
            .await
            .is_err()
    );
    assert_eq!(fake.saved_app_bar_pinned.lock().unwrap().len(), 1);
}

#[tokio::test]
async fn apps_of_the_user_are_pinned_moved_and_unpinned_beside_the_parts_of_teams() {
    use chatsvc::app_bar::{ACTIVITY_APP_ID, CHAT_APP_ID, FILES_APP_ID, TEAMS_APP_ID};

    let fake = Arc::new(Fake::default());
    let engine = engine_with(&fake, SyncConfig::default());
    let pinned = |ids: &[&str]| -> Vec<chatsvc::PinnedApp> {
        (ids.iter().enumerate())
            .map(|(index, id)| chatsvc::PinnedApp {
                app_id: (*id).to_owned(),
                order: (index + 1) as f64,
            })
            .collect()
    };
    let app = |id: &str, pinned_at| chatsvc::PersonalApp {
        app: chatsvc::ChatApp {
            app_id: id.into(),
            name: id.into(),
            short_description: None,
            bot_ids: Vec::new(),
            icon_url: None,
            accent_color: None,
            web_application_resource: None,
            valid_domains: Vec::new(),
            tabs: Vec::new(),
            commands: Vec::new(),
        },
        outline_url: None,
        pinned_at,
    };
    *fake.app_bar_pinned.lock().unwrap() = pinned(&[
        ACTIVITY_APP_ID,
        CHAT_APP_ID,
        FILES_APP_ID,
        "tasks",
        TEAMS_APP_ID,
    ]);
    *fake.personal_apps.lock().unwrap() = vec![app("tasks", Some(4.)), app("polls", None)];

    let (apps, _) = engine.bar_apps().await.unwrap();
    let places: Vec<_> = (apps.iter())
        .map(|it| (it.app.app_id.as_str(), it.pinned, it.after))
        .collect();
    assert_eq!(
        places,
        [("tasks", true, Some("chat")), ("polls", false, None)]
    );

    let now = || -> Vec<String> {
        let apps = fake.app_bar_pinned.lock().unwrap();
        apps.iter().map(|app| app.app_id.clone()).collect()
    };
    engine.pin_app("polls", true).await.unwrap();
    assert_eq!(now().last().map(String::as_str), Some("polls"));
    engine
        .move_pinned_app("polls", &ids(&["calls", "teams"]), true)
        .await
        .unwrap();
    engine
        .move_pinned_app("tasks", &ids(&["chat"]), true)
        .await
        .unwrap();
    assert_eq!(
        now(),
        [
            ACTIVITY_APP_ID,
            "tasks",
            CHAT_APP_ID,
            FILES_APP_ID,
            "polls",
            TEAMS_APP_ID
        ]
    );
    engine.pin_app("TASKS", false).await.unwrap();
    assert_eq!(
        now(),
        [
            ACTIVITY_APP_ID,
            CHAT_APP_ID,
            FILES_APP_ID,
            "polls",
            TEAMS_APP_ID
        ]
    );
}
