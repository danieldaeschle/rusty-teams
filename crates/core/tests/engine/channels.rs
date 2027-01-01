use std::collections::HashMap;
use std::sync::Arc;

use chrono::Duration;
use graph::{Message, MessageExtras, UploadedFile};
use serde_json::json;
use store::{ChannelRecord, TeamRecord};
use teams_core::{ChannelPrivacy, CoreEvent, Error, SyncConfig, SyncEngine};

use super::common::*;
use super::folders::FakeFolders;

#[tokio::test]
async fn channel_posts_are_published_while_the_initial_delta_is_pending() {
    let fake = Arc::new(Fake::default());
    let engine = channel_engine(&fake).await;
    let gate = Arc::new(tokio::sync::Notify::new());
    *fake.channel_delta_gate.lock().unwrap() = Some(gate.clone());
    let mut events = engine.subscribe();
    let fetch = engine.fetch_newer(CHANNEL);
    tokio::pin!(fetch);

    let mut context = std::task::Context::from_waker(std::task::Waker::noop());
    assert!(std::future::Future::poll(fetch.as_mut(), &mut context).is_pending());
    assert_eq!(
        events.try_recv().unwrap(),
        CoreEvent::MessagesChanged {
            conversation_id: CHANNEL.to_owned(),
        }
    );
    assert!(!engine.open_conversation(CHANNEL).unwrap().is_empty());

    gate.notify_one();
    assert!(!fetch.await.unwrap().is_empty());
}

#[tokio::test]
async fn posts_learn_from_the_chat_service_what_graph_does_not_tell() {
    let fake = Arc::new(Fake::default());
    let engine = channel_engine(&fake).await;
    let posts = vec![thread(30, 30, 0), thread(20, 20, 0), thread(10, 10, 0)];
    *fake.channel_pages.lock().unwrap() = vec![posts.clone()];
    let limited = json!({"replyPermission": "AuthorAndOwners"});
    let email = json!({"emaildetails": {"to": [{"name": "Incidents"}]}});
    *fake.emotion_pages.lock().unwrap() = HashMap::from([
        (
            "m0030".to_owned(),
            json!({"messages": [{"id": "m0030", "properties": limited}]}),
        ),
        (
            "m0020".to_owned(),
            json!({"messages": [{"id": "m0020"}, {"id": "m0010", "properties": email}]}),
        ),
    ]);
    let marks = |engine: &SyncEngine<Handle>| -> Vec<(bool, bool)> {
        (engine.open_conversation(CHANNEL).unwrap().iter())
            .map(teams_core::attachments)
            .map(|found| {
                let email = teams_core::EmailDetails::from_attachments(&found);
                (teams_core::replies_are_limited(&found), email.is_some())
            })
            .collect()
    };
    let expected = [(false, true), (false, false), (true, false)];

    engine.fetch_newer(CHANNEL).await.unwrap();
    assert_eq!(marks(&engine), expected);

    fake.emotion_pages.lock().unwrap().clear();
    engine.refresh_message(CHANNEL, "m0030").await.ok();
    engine.fetch_newer(CHANNEL).await.unwrap();
    assert_eq!(marks(&engine), expected);
}

#[tokio::test]
async fn channel_reaction_requests_run_in_parallel_with_a_limit() {
    let fake = Arc::new(Fake::default());
    let engine = channel_engine(&fake).await;
    *fake.channel_pages.lock().unwrap() = vec![vec![
        thread(30, 30, 1),
        thread(20, 20, 1),
        thread(10, 10, 1),
    ]];
    let gate = Arc::new(tokio::sync::Semaphore::new(0));
    *fake.emotion_page_gate.lock().unwrap() = Some(gate.clone());
    let fetch = engine.fetch_newer(CHANNEL);
    tokio::pin!(fetch);
    let mut context = std::task::Context::from_waker(std::task::Waker::noop());
    let reaction_calls = || {
        fake.calls()
            .iter()
            .filter(|call| *call == "message_emotions")
            .count()
    };

    assert!(std::future::Future::poll(fetch.as_mut(), &mut context).is_pending());
    assert_eq!(reaction_calls(), 3);

    gate.add_permits(4);
    assert!(!fetch.await.unwrap().is_empty());
    assert_eq!(reaction_calls(), 4);
}

pub(crate) fn thread(id: u32, minute: i64, reply_count: u32) -> Message {
    let mut value = json!({
        "id": format!("m{id:04}"),
        "messageType": "message",
        "createdDateTime": (base() + Duration::minutes(minute)).to_rfc3339(),
        "body": {"contentType": "html", "content": "<p>root</p>"},
        "replies": (0..reply_count).map(|reply| json!({
            "id": format!("r{id:04}-{reply}"),
            "messageType": "message",
            "replyToId": format!("m{id:04}"),
            "createdDateTime": (base() + Duration::minutes(minute + 1 + i64::from(reply))).to_rfc3339(),
            "body": {"contentType": "html", "content": "<p>reply</p>"}
        })).collect::<Vec<_>>()
    });
    value["from"] = json!({"user": {"id": "user-ada", "displayName": "Ada Example"}});
    serde_json::from_value(value).unwrap()
}
#[tokio::test]
async fn an_older_page_gives_only_what_the_retention_policy_leaves() {
    for (minutes, left) in [
        (11, vec![]),
        (10, vec![("m0010", true), ("r0010-0", false)]),
    ] {
        let fake = Arc::new(Fake::default());
        *fake.teams.lock().unwrap() =
            vec![serde_json::from_value(json!({"id": "team-1", "displayName": "Squad"})).unwrap()];
        *fake.channel_pages.lock().unwrap() =
            vec![vec![thread(30, 30, 0)], vec![thread(10, 10, 1)]];
        let engine = engine_with(&fake, small_pages());
        engine.refresh_sidebar().await.unwrap();
        engine.fetch_newer(CHANNEL).await.unwrap();
        let until = (base() + Duration::minutes(minutes)).timestamp_millis();
        let policy = [(CHANNEL.to_owned(), until)];
        engine.store().apply_retention(&policy, |_| {}).unwrap();
        let older = engine.load_older(CHANNEL).await.unwrap();
        let shown: Vec<(&str, bool)> = (older.iter())
            .map(|record| (record.message_id.as_str(), record.deleted))
            .collect();
        assert_eq!(shown, left);
    }
}

#[tokio::test]
async fn channel_threads_are_flattened_and_paged_by_cursor() {
    let fake = Arc::new(Fake::default());
    *fake.teams.lock().unwrap() =
        vec![serde_json::from_value(json!({"id": "team-1", "displayName": "Squad"})).unwrap()];
    *fake.channel_pages.lock().unwrap() = vec![
        vec![thread(30, 30, 2), thread(20, 20, 0)],
        vec![thread(10, 10, 1)],
    ];
    let engine = engine_with(&fake, small_pages());
    engine.refresh_sidebar().await.unwrap();

    let delta = engine.fetch_newer(CHANNEL).await.unwrap();
    assert_eq!(delta.added.len(), 4);
    let reply = delta
        .added
        .iter()
        .find(|record| record.message_id == "r0030-1")
        .unwrap();
    assert_eq!(reply.reply_to_id.as_deref(), Some("m0030"));
    let state = engine.store().sync_state(CHANNEL).unwrap().unwrap();
    assert_eq!(state.older_cursor.as_deref(), Some("page:1"));
    assert!(state.has_more);

    let older = engine.load_older(CHANNEL).await.unwrap();
    assert_eq!(older.len(), 2);
    assert!(
        !engine
            .store()
            .sync_state(CHANNEL)
            .unwrap()
            .unwrap()
            .has_more
    );
    assert!(engine.load_older(CHANNEL).await.unwrap().is_empty());
    assert_eq!(engine.store().message_count(CHANNEL).unwrap(), 6);

    assert!(matches!(
        engine.send_message(CHANNEL, "x", None).await,
        Err(Error::Unsupported(_))
    ));
}

#[tokio::test]
async fn a_flat_send_in_a_channel_meeting_chat_goes_to_chatsvc_not_a_new_post() {
    let fake = Arc::new(Fake::default());
    *fake.teams.lock().unwrap() =
        vec![serde_json::from_value(json!({"id": "team-1", "displayName": "Squad"})).unwrap()];
    let engine = engine_with(&fake, SyncConfig::default());
    engine.refresh_sidebar().await.unwrap();
    let meeting = "19:meeting_abc@thread.v2";
    engine
        .store()
        .upsert_channels(&[store::ChannelRecord {
            id: meeting.into(),
            team_id: "team-1".into(),
            name: "Standup".into(),
            membership_type: None,
            last_message_at: None,
            unread: false,
        }])
        .unwrap();

    engine
        .send_message(meeting, "anchor test", None)
        .await
        .unwrap();

    let posts = fake.chatsvc_posts.lock().unwrap();
    assert_eq!(posts.len(), 1, "{posts:?}");
    assert_eq!(posts[0].0, meeting);
    assert!(
        fake.calls()
            .iter()
            .all(|call| !call.starts_with("post subject")),
        "{:?}",
        fake.calls()
    );
}
async fn squad_channel(fake: &Arc<Fake>, pages: Vec<Vec<Message>>) -> SyncEngine<Handle> {
    *fake.teams.lock().unwrap() =
        vec![serde_json::from_value(json!({"id": "team-1", "displayName": "Squad"})).unwrap()];
    *fake.channel_pages.lock().unwrap() = pages;
    let engine = engine_with(fake, small_pages());
    engine.refresh_sidebar().await.unwrap();
    engine.fetch_newer(CHANNEL).await.unwrap();
    engine
}
#[tokio::test]
async fn older_channel_pages_walk_past_empty_pages_a_few_at_a_time() {
    let fake = Arc::new(Fake::default());
    let mut pages = vec![vec![thread(30, 30, 0)]];
    pages.extend((0..6).map(|_| Vec::new()));
    pages.push(vec![thread(10, 10, 0)]);
    let engine = squad_channel(&fake, pages).await;

    assert!(engine.load_older(CHANNEL).await.unwrap().is_empty());
    let state = engine.store().sync_state(CHANNEL).unwrap().unwrap();
    assert_eq!(state.older_cursor.as_deref(), Some("page:6"));
    assert!(state.has_more);

    let older = engine.load_older(CHANNEL).await.unwrap();
    assert_eq!(older[0].message_id, "m0010");
    assert!(
        !engine
            .store()
            .sync_state(CHANNEL)
            .unwrap()
            .unwrap()
            .has_more
    );
}
#[tokio::test]
async fn a_channel_link_back_to_the_same_page_ends_paging() {
    let fake = Arc::new(Fake::default());
    let engine = squad_channel(&fake, vec![vec![thread(30, 30, 0)], Vec::new()]).await;
    *fake.channel_link_repeats.lock().unwrap() = true;

    assert!(engine.load_older(CHANNEL).await.unwrap().is_empty());
    let state = engine.store().sync_state(CHANNEL).unwrap().unwrap();
    assert!(!state.has_more);
    assert_eq!(state.older_cursor, None);
}
pub(crate) async fn channel_engine(fake: &Arc<Fake>) -> SyncEngine<Handle> {
    *fake.teams.lock().unwrap() =
        vec![serde_json::from_value(json!({"id": "team-1", "displayName": "Squad"})).unwrap()];
    *fake.channel_pages.lock().unwrap() = vec![vec![thread(30, 30, 1)]];
    let engine = engine_with(fake, small_pages());
    engine.refresh_sidebar().await.unwrap();
    engine
}
#[tokio::test]
async fn a_post_with_an_id_for_a_name_gets_the_name_of_its_author() {
    let fake = Arc::new(Fake::default());
    let engine = channel_engine(&fake).await;
    let mut post = message(30, 30, "<p>root</p>");
    let author = post.from.as_mut().unwrap().user.as_mut().unwrap();
    author.display_name = Some("orgid:user-ada".into());
    *fake.channel_pages.lock().unwrap() = vec![vec![post]];
    let author = || {
        engine.open_conversation(CHANNEL).unwrap()[0]
            .sender_name
            .clone()
    };

    engine.fetch_newer(CHANNEL).await.unwrap();
    assert_eq!(author(), None);

    let names = [("user-ada".to_owned(), "Ada Example".to_owned())];
    *fake.user_names.lock().unwrap() = names.into();
    let mut events = engine.subscribe();
    engine.fetch_newer(CHANNEL).await.unwrap();
    assert_eq!(author().as_deref(), Some("Ada Example"));
    let changed = CoreEvent::MessagesChanged {
        conversation_id: CHANNEL.to_owned(),
    };
    assert!(std::iter::from_fn(|| events.try_recv().ok()).any(|event| event == changed));

    engine.fetch_newer(CHANNEL).await.unwrap();
    let asked = fake
        .calls()
        .iter()
        .filter(|call| *call == "user names user-ada")
        .count();
    assert_eq!(asked, 2);
    engine
        .reply_to_with_mentions(CHANNEL, "m0030", "answer", &[])
        .await
        .unwrap();
    let (_, html, ..) = fake.chatsvc_posts.lock().unwrap().last().cloned().unwrap();
    assert!(
        html.contains("<blockquote") && html.contains(">Ada Example<"),
        "{html}"
    );
}
#[tokio::test]
async fn a_name_learned_elsewhere_reaches_an_open_channel_without_a_request() {
    let fake = Arc::new(Fake::default());
    let engine = channel_engine(&fake).await;
    let mut post = message(30, 30, "<p>root</p>");
    let author = post.from.as_mut().unwrap().user.as_mut().unwrap();
    author.display_name = Some("orgid:user-ada".into());
    *fake.channel_pages.lock().unwrap() = vec![vec![post]];
    engine.fetch_newer(CHANNEL).await.unwrap();
    let unnamed = engine.open_conversation(CHANNEL).unwrap().remove(0);
    assert_eq!(unnamed.sender_name, None);
    let requests = || {
        let calls = fake.calls();
        let names = calls.iter().filter(|call| call.starts_with("user names"));
        names.count()
    };
    let asked = requests();

    let elsewhere = store::MessageRecord {
        conversation_id: "elsewhere".into(),
        sender_name: Some("Ada Example".into()),
        ..unnamed
    };
    engine.store().upsert_messages(&[elsewhere]).unwrap();
    let mut events = engine.subscribe();
    engine.fetch_newer(CHANNEL).await.unwrap();
    let named = engine.open_conversation(CHANNEL).unwrap().remove(0);
    assert_eq!(named.sender_name.as_deref(), Some("Ada Example"));
    let changed = CoreEvent::MessagesChanged {
        conversation_id: CHANNEL.to_owned(),
    };
    assert!(std::iter::from_fn(|| events.try_recv().ok()).any(|event| event == changed));
    assert_eq!(requests(), asked);
}
#[tokio::test]
async fn the_chat_list_line_has_the_name_of_a_known_author() {
    let fake = Arc::new(Fake::default());
    let engine = chat_engine(&fake, small_pages()).await;
    let mut newest = message(30, 30, "<p>hello</p>");
    let author = newest.from.as_mut().unwrap().user.as_mut().unwrap();
    author.display_name = Some("orgid:user-ada".into());
    fake.set_chat_messages(vec![newest]);

    engine.fetch_newer(CHAT).await.unwrap();
    let chats = engine.sidebar().unwrap().chats;
    let line = chats.iter().find(|chat| chat.id == CHAT).unwrap();
    assert_eq!(line.last_message_preview.as_deref(), Some("hello"));
    assert_eq!(
        line.last_message_sender_name.as_deref(),
        Some("Ada Example")
    );
}
#[tokio::test]
async fn an_opened_post_and_a_reply_to_it_have_the_name_at_once() {
    let fake = Arc::new(Fake::default());
    let engine = channel_engine(&fake).await;
    let mut post = message(30, 30, "<p>root</p>");
    let author = post.from.as_mut().unwrap().user.as_mut().unwrap();
    author.display_name = Some("orgid:user-ada".into());
    *fake.channel_pages.lock().unwrap() = vec![vec![post]];

    let opened = engine.open_post(CHANNEL, "m0030").await.unwrap().unwrap();
    assert_eq!(opened.record.sender_name, None);
    let names = [("user-ada".to_owned(), "Ada Example".to_owned())];
    *fake.user_names.lock().unwrap() = names.into();
    engine
        .reply_to_with_mentions(CHANNEL, "m0030", "answer", &[])
        .await
        .unwrap();
    let (_, html, ..) = fake.chatsvc_posts.lock().unwrap().last().cloned().unwrap();
    assert!(
        html.contains("<blockquote") && html.contains(">Ada Example<"),
        "{html}"
    );
    let opened = engine.open_post(CHANNEL, "m0030").await.unwrap().unwrap();
    assert_eq!(opened.record.sender_name.as_deref(), Some("Ada Example"));
}
#[tokio::test]
async fn refreshing_a_thread_stores_every_reply_of_that_root() {
    let fake = Arc::new(Fake::default());
    let engine = channel_engine(&fake).await;
    engine.fetch_newer(CHANNEL).await.unwrap();
    let root_id = engine.open_conversation(CHANNEL).unwrap()[0]
        .message_id
        .clone();
    let reply = |id: u32, minute: i64, root: &str| -> Message {
        let mut reply = message(id, minute, &format!("<p>reply {id}</p>"));
        reply.reply_to_id = Some(root.to_owned());
        reply
    };
    *fake.thread_replies.lock().unwrap() = vec![
        reply(7001, 90, &root_id),
        reply(7002, 91, &root_id),
        reply(7003, 92, "other-root"),
    ];
    let delta = engine.refresh_thread(CHANNEL, &root_id).await.unwrap();
    assert_eq!(delta.added.len(), 2);
    let thread = engine.store().thread_messages(CHANNEL, &root_id).unwrap();
    assert_eq!(thread.len(), 4);
}
#[tokio::test]
async fn opening_an_uncached_post_stores_it_with_its_replies_in_one_go() {
    let fake = Arc::new(Fake::default());
    let engine = channel_engine(&fake).await;
    let root_id = fake.channel_pages.lock().unwrap()[0][0].id.clone();
    let reply = |id: u32, minute: i64| -> Message {
        let mut reply = message(id, minute, &format!("<p>reply {id}</p>"));
        reply.reply_to_id = Some(root_id.clone());
        reply
    };
    *fake.thread_replies.lock().unwrap() = vec![reply(7001, 90), reply(7002, 91)];
    let post = engine.open_post(CHANNEL, &root_id).await.unwrap().unwrap();
    assert_eq!(post.record.message_id, root_id);
    assert!(post.replies_loaded);
    let thread = engine.store().thread_messages(CHANNEL, &root_id).unwrap();
    assert_eq!(thread.len(), 3);
}
#[tokio::test]
async fn channel_meeting_opens_an_older_root_and_refreshes_its_replies_on_reopen() {
    let fake = Arc::new(Fake::default());
    let engine = channel_engine(&fake).await;
    fake.channel_pages
        .lock()
        .unwrap()
        .push(vec![thread(10, 10, 0)]);
    engine.fetch_newer(CHANNEL).await.unwrap();
    let messages = || engine.store().thread_messages(CHANNEL, "m0010").unwrap();
    assert!(messages().is_empty());

    engine.open_channel_thread(CHANNEL, "m0010").await.unwrap();
    assert_eq!(messages()[0].message_id, "m0010");
    let mut reply = message(11, 11, "<p>hello</p>");
    reply.reply_to_id = Some("m0010".into());
    fake.thread_replies.lock().unwrap().push(reply);
    engine.open_channel_thread(CHANNEL, "m0010").await.unwrap();
    assert_eq!(messages()[1].message_id, "m0011");
    assert_eq!(
        fake.calls()
            .iter()
            .filter(|call| *call == "channel_message m0010")
            .count(),
        1
    );
}

#[tokio::test]
async fn channel_meeting_quotes_cannot_redirect_a_reply_to_a_different_thread() {
    let fake = Arc::new(Fake::default());
    let engine = channel_engine(&fake).await;
    engine.fetch_newer(CHANNEL).await.unwrap();
    let extras = MessageExtras::default();
    for quotes in [
        &["m0030"][..],
        &["r0030-0"],
        &["uncached"],
        &["m0010", "m0030"],
    ] {
        let result = engine
            .reply_in_thread_with_extras(CHANNEL, quotes, Some("m0010"), "hello", &[], &extras)
            .await;
        assert!(matches!(result, Err(Error::Unsupported(_))));
    }
    assert!(
        !fake
            .calls()
            .iter()
            .any(|call| call.starts_with("chatsvc post") || call.starts_with("reply to"))
    );
    engine
        .reply_in_thread_with_extras(CHANNEL, &["m0030"], Some("m0030"), "hello", &[], &extras)
        .await
        .unwrap();
    assert!(
        fake.calls()
            .contains(&format!("chatsvc post {CHANNEL};messageid=m0030"))
    );
}

#[tokio::test]
async fn channel_delta_picks_up_new_and_edited_posts_and_stores_the_link() {
    let fake = Arc::new(Fake::default());
    let engine = channel_engine(&fake).await;
    engine.fetch_newer(CHANNEL).await.unwrap();
    let state = engine.store().sync_state(CHANNEL).unwrap().unwrap();
    assert_eq!(state.delta_link.as_deref(), Some("delta:1"));

    let mut edited = thread(30, 30, 0);
    edited.body =
        serde_json::from_value(json!({"contentType": "html", "content": "<p>edited root</p>"}))
            .unwrap();
    *fake.delta_items.lock().unwrap() = vec![edited, thread(40, 40, 0)];
    let delta = engine.fetch_newer(CHANNEL).await.unwrap();
    assert_eq!(
        delta
            .added
            .iter()
            .map(|record| record.message_id.as_str())
            .collect::<Vec<_>>(),
        ["m0040"]
    );
    assert_eq!(delta.updated.len(), 1);
    assert_eq!(delta.updated[0].body_html, "<p>edited root</p>");
    assert!(
        fake.calls()
            .iter()
            .any(|call| call == "channel_delta_at delta:1")
    );
    assert_eq!(
        engine
            .store()
            .sync_state(CHANNEL)
            .unwrap()
            .unwrap()
            .delta_link
            .as_deref(),
        Some("delta:2")
    );
}
#[tokio::test]
async fn channel_delta_preserves_metadata_from_a_reply_before_an_unchanged_copy() {
    let fake = Arc::new(Fake::default());
    let engine = channel_engine(&fake).await;
    engine.fetch_newer(CHANNEL).await.unwrap();

    let root = thread(30, 30, 1);
    let unchanged = root.replies[0].clone();
    let cached = engine
        .store()
        .messages_by_id(CHANNEL, &[unchanged.id.clone()])
        .unwrap();
    assert_eq!(cached[&unchanged.id].subject, None);
    assert_eq!(
        cached[&unchanged.id].importance,
        store::MessageImportance::Normal
    );

    let mut enriched = unchanged.clone();
    enriched.subject = Some("Important reply".to_owned());
    enriched.importance = Some("high".to_owned());

    // The delta carries the richer reply, then fetching all replies of its root
    // appends an otherwise identical copy without these optional properties.
    *fake.delta_items.lock().unwrap() = vec![root, enriched];
    *fake.thread_replies.lock().unwrap() = vec![unchanged.clone()];
    let delta = engine.fetch_newer(CHANNEL).await.unwrap();
    assert!(delta.added.is_empty());
    assert_eq!(delta.updated.len(), 1);
    assert_eq!(delta.updated[0].subject.as_deref(), Some("Important reply"));
    assert_eq!(delta.updated[0].importance, store::MessageImportance::High);

    let stored = engine
        .store()
        .messages_by_id(CHANNEL, &[unchanged.id.clone()])
        .unwrap();
    let record = &stored[&unchanged.id];
    assert_eq!(record.subject.as_deref(), Some("Important reply"));
    assert_eq!(record.importance, store::MessageImportance::High);
}

/// Post `id` is created and last changed `id` minutes after this time yesterday.
fn dated_post(id: u32) -> Message {
    let time = chrono::Utc::now() - Duration::days(1) + Duration::minutes(i64::from(id));
    let mut post = thread(id, 0, 0);
    post.created_date_time = Some(time);
    post.last_modified_date_time = Some(time);
    post
}
/// A channel with only post 1 cached, then `backlog` more posts on the server while the delta fails.
async fn channel_behind_a_failed_delta(fake: &Arc<Fake>, backlog: u32) -> SyncEngine<Handle> {
    let engine = channel_engine(fake).await;
    *fake.channel_pages.lock().unwrap() = vec![vec![dated_post(1)]];
    engine.fetch_newer(CHANNEL).await.unwrap();

    let posts: Vec<_> = (1..=backlog + 1).rev().map(dated_post).collect();
    *fake.delta_items.lock().unwrap() = posts.clone();
    *fake.channel_pages.lock().unwrap() = posts
        .chunks(small_pages().page_size)
        .map(<[Message]>::to_vec)
        .collect();
    *fake.delta_fails.lock().unwrap() = true;
    engine.fetch_newer(CHANNEL).await.unwrap();
    engine
}
#[tokio::test]
async fn posts_beyond_the_first_page_arrive_once_a_failed_delta_works_again() {
    let fake = Arc::new(Fake::default());
    let engine = channel_behind_a_failed_delta(&fake, 25).await;
    // The first page shows at once, also while the delta keeps failing.
    engine.fetch_newer(CHANNEL).await.unwrap();
    assert_eq!(engine.store().message_count(CHANNEL).unwrap(), 11);

    *fake.delta_fails.lock().unwrap() = false;
    engine.fetch_newer(CHANNEL).await.unwrap();
    assert_eq!(engine.store().message_count(CHANNEL).unwrap(), 26);
}
#[tokio::test]
async fn an_own_post_after_a_failed_delta_does_not_hide_the_missing_posts() {
    let fake = Arc::new(Fake::default());
    let engine = channel_behind_a_failed_delta(&fake, 25).await;
    *fake.sent_at.lock().unwrap() = Some(chrono::Utc::now());
    engine
        .post_to_channel(CHANNEL, "hello", None)
        .await
        .unwrap();

    *fake.delta_fails.lock().unwrap() = false;
    engine.fetch_newer(CHANNEL).await.unwrap();
    assert_eq!(engine.store().message_count(CHANNEL).unwrap(), 27);
}
#[tokio::test]
async fn a_thread_whose_replies_are_refused_does_not_stop_the_channel() {
    // A refusal is skipped; a passing failure keeps the gap open for the next refresh.
    for (status, expected) in [(403, 26), (404, 26), (429, 11), (503, 11)] {
        let fake = Arc::new(Fake::default());
        let engine = channel_behind_a_failed_delta(&fake, 25).await;
        *fake.delta_fails.lock().unwrap() = false;
        *fake.failing_replies.lock().unwrap() = Some((dated_post(2).id, status));
        engine.fetch_newer(CHANNEL).await.unwrap();
        let count = engine.store().message_count(CHANNEL).unwrap();
        assert_eq!(count, expected, "status {status}");

        *fake.failing_replies.lock().unwrap() = None;
        engine.fetch_newer(CHANNEL).await.unwrap();
        assert_eq!(engine.store().message_count(CHANNEL).unwrap(), 26);
    }
}
#[tokio::test]
async fn a_delta_cut_off_by_the_page_limit_resumes_before_its_unread_pages() {
    let fake = Arc::new(Fake::default());
    let engine = channel_engine(&fake).await;
    *fake.channel_pages.lock().unwrap() = vec![vec![dated_post(1)]];
    engine.fetch_newer(CHANNEL).await.unwrap();
    let known = engine
        .store()
        .sync_state(CHANNEL)
        .unwrap()
        .unwrap()
        .newest_seen;

    *fake.delta_items.lock().unwrap() = vec![dated_post(30)];
    *fake.delta_next.lock().unwrap() = Some("delta:more".to_owned());
    engine.fetch_newer(CHANNEL).await.unwrap();
    let state = engine.store().sync_state(CHANNEL).unwrap().unwrap();
    assert_eq!(state.delta_link.as_deref(), Some("delta:more"));
    assert_eq!(state.newest_seen, known);

    *fake.delta_next.lock().unwrap() = None;
    engine.fetch_newer(CHANNEL).await.unwrap();
    *fake.delta_items.lock().unwrap() = vec![dated_post(31)];
    engine.fetch_newer(CHANNEL).await.unwrap();
    let state = engine.store().sync_state(CHANNEL).unwrap().unwrap();
    assert!(state.newest_seen > known);
}
#[tokio::test]
async fn channel_delta_failure_falls_back_to_the_first_page() {
    let fake = Arc::new(Fake::default());
    let engine = channel_engine(&fake).await;
    engine.fetch_newer(CHANNEL).await.unwrap();

    *fake.delta_fails.lock().unwrap() = true;
    *fake.channel_pages.lock().unwrap() = vec![vec![thread(50, 50, 0), thread(30, 30, 1)]];
    let delta = engine.fetch_newer(CHANNEL).await.unwrap();
    assert_eq!(
        delta
            .added
            .iter()
            .map(|record| record.message_id.as_str())
            .collect::<Vec<_>>(),
        ["m0050"]
    );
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
#[tokio::test]
async fn an_announcement_posts_through_graph_then_adds_the_banner_card() {
    let fake = Arc::new(Fake::default());
    let engine = channel_engine(&fake).await;
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("banner.png");
    let mut png = b"\x89PNG\r\n\x1a\n\0\0\0\x0dIHDR".to_vec();
    png.extend_from_slice(&1317u32.to_be_bytes());
    png.extend_from_slice(&366u32.to_be_bytes());
    std::fs::write(&path, &png).unwrap();
    let banner = teams_core::AnnouncementBanner {
        title: "Ship it".to_owned(),
        background: teams_core::BannerBackground::LocalImage(path.to_string_lossy().into_owned()),
    };
    let record = engine
        .post_announcement(
            CHANNEL,
            "<p>hi</p>",
            Some("Topic"),
            &[],
            &MessageExtras::default(),
            &banner,
        )
        .await
        .unwrap();
    let calls: Vec<String> = fake
        .calls()
        .into_iter()
        .filter(|call| !call.starts_with("channel_delta"))
        .collect();
    assert_eq!(calls.len(), 3);
    assert!(calls[0].starts_with(&format!("ams upload {CHANNEL} MicrosoftTeams-image.png")));
    assert_eq!(calls[1], "post subject=Some(\"Topic\")");
    assert!(calls[2].starts_with(&format!("cards {CHANNEL} m9001 ")));
    assert!(calls[2].contains("\"imageHeight\":366"));
    let shown = teams_core::AnnouncementBanner::from_attachments(&teams_core::attachments(&record));
    assert_eq!(
        shown.map(|banner| banner.background),
        Some(teams_core::BannerBackground::Image(
            "https://de-prod.asyncgw.teams.microsoft.com/v1/objects/0-ams/views/imgpsh_fullsize"
                .to_owned()
        ))
    );
}
#[tokio::test]
async fn a_refused_banner_card_still_keeps_the_post() {
    let fake = Arc::new(Fake::default());
    *fake.failing_cards.lock().unwrap() = true;
    let engine = channel_engine(&fake).await;
    let banner = teams_core::AnnouncementBanner {
        title: "Ship it".to_owned(),
        background: teams_core::BannerBackground::Color("rose".to_owned()),
    };
    let posted = engine
        .post_announcement(
            CHANNEL,
            "<p>hi</p>",
            None,
            &[],
            &MessageExtras::default(),
            &banner,
        )
        .await;
    assert!(matches!(
        posted,
        Err(teams_core::Error::PostedWithoutBanner)
    ));
    let tries = fake
        .calls()
        .iter()
        .filter(|call| call.starts_with("cards "))
        .count();
    assert_eq!(tries, 3);
    let cached = engine.store().messages(CHANNEL, None, 10).unwrap();
    assert!(cached.iter().any(|record| record.message_id == "m9001"));
}
#[tokio::test]
async fn a_post_with_limited_replies_goes_through_the_chat_service() {
    let fake = Arc::new(Fake::default());
    let engine = channel_engine(&fake).await;
    let extras = MessageExtras {
        limit_replies: true,
        ..Default::default()
    };
    let record = engine
        .post_to_channel_with_extras(CHANNEL, "<p>hi</p>", Some("Topic"), &[], &extras)
        .await
        .unwrap();
    assert_eq!(record.subject.as_deref(), Some("Topic"));
    assert_eq!(record.reply_to_id, None);
    let posts = fake.chatsvc_posts.lock().unwrap();
    let [(conversation, html, _, properties)] = &posts[..] else {
        panic!("one post");
    };
    assert_eq!(
        (conversation.as_str(), html.as_str()),
        (CHANNEL, "<p>hi</p>")
    );
    assert_eq!(properties["replyPermission"], "AuthorAndOwners");
    assert_eq!(properties["subject"], "Topic");
    assert!(!fake.calls().iter().any(|call| call.starts_with("post ")));
}
#[tokio::test]
async fn a_post_goes_to_several_channels_with_all_it_has() {
    let fake = Arc::new(Fake::default());
    let engine = channel_engine(&fake).await;
    let extras = MessageExtras {
        cross_post_channels: vec![
            "19:reached@thread.tacv2".into(),
            "19:full@thread.tacv2".into(),
        ],
        links_json: Some("[]".into()),
        ..Default::default()
    };
    let banner = teams_core::AnnouncementBanner {
        title: "Ship it".into(),
        background: teams_core::BannerBackground::Color("indigo".into()),
    };
    let record = engine
        .post_announcement(CHANNEL, "<p>hi</p>", Some("Topic"), &[], &extras, &banner)
        .await
        .unwrap();
    let mark = teams_core::CrossPostMark::from_attachments(&teams_core::attachments(&record));
    let mark = mark.expect("the mark of a cross-post");
    assert_eq!(mark.id, "cross-1");
    assert_eq!(mark.failed_channels, ["19:full@thread.tacv2"]);
    assert!(mark.can_retry);
    let posts = fake.chatsvc_posts.lock().unwrap();
    let [(_, _, _, properties)] = &posts[..] else {
        panic!("one post");
    };
    assert_eq!(properties["title"], "Ship it");
    assert_eq!(properties["subject"], "Topic");
    assert_eq!(properties["links"], "[]");
    assert!(
        properties["cards"]
            .as_str()
            .is_some_and(|cards| cards.contains("colorTheme"))
    );
    let calls = fake.calls();
    assert!(
        !calls.iter().any(|call| call.starts_with("cards ")),
        "{calls:?}"
    );
}
#[tokio::test]
async fn a_post_in_several_channels_is_changed_and_deleted_in_all_of_them() {
    let fake = Arc::new(Fake::default());
    let engine = channel_engine(&fake).await;
    let extras = MessageExtras {
        cross_post_channels: vec![
            "19:reached@thread.tacv2".into(),
            "19:full@thread.tacv2".into(),
        ],
        ..Default::default()
    };
    let posted = engine
        .post_to_channel_with_extras(CHANNEL, "<p>hi</p>", None, &[], &extras)
        .await
        .unwrap();
    let id = posted.message_id.as_str();
    let stored = || {
        let mut found = (engine.store())
            .messages_by_id(CHANNEL, &[id.to_owned()])
            .unwrap();
        found.remove(id).expect("the post")
    };
    let mark = || {
        teams_core::CrossPostMark::from_attachments(&teams_core::attachments(&stored())).unwrap()
    };

    engine.retry_cross_post(CHANNEL, id).await.unwrap();
    assert!(mark().failed_channels.is_empty());

    let failed = |channels: &[&str]| chatsvc::cross_posts::FailedChannels {
        channel_ids: channels
            .iter()
            .map(|channel| (*channel).to_owned())
            .collect(),
        can_retry: true,
    };
    *fake.cross_post_failures.lock().unwrap() = failed(&["19:full@thread.tacv2"]);
    let served = Message {
        id: id.to_owned(),
        ..message(900, 900, "<p>changed</p>")
    };
    fake.channel_pages.lock().unwrap()[0].push(served);
    engine.edit_message(CHANNEL, id, "changed").await.unwrap();
    assert!(stored().body_html.contains("changed"));
    assert_eq!(mark().change, teams_core::CrossPostChange::Edit);
    assert_eq!(mark().failed_channels, ["19:full@thread.tacv2"]);
    engine.retry_cross_post(CHANNEL, id).await.unwrap();
    let repeated = format!("repeat edit cross-1 {id}");
    assert!(fake.calls().contains(&repeated));
    engine.forget_failed_channels(CHANNEL, id).unwrap();
    assert!(mark().failed_channels.is_empty());

    engine.delete_cross_post(CHANNEL, id).await.unwrap();
    assert_eq!(mark().change, teams_core::CrossPostChange::Delete);
    assert!(!stored().deleted);
    // Gone in this channel, but not in the other one.
    for message in fake.channel_pages.lock().unwrap()[0].iter_mut() {
        if message.id == id {
            message.deleted_date_time = Some(chrono::Utc::now());
        }
    }
    engine.refresh_message(CHANNEL, id).await.unwrap();
    assert!(stored().deleted);
    assert!(mark().is_left_somewhere());
    *fake.cross_post_failures.lock().unwrap() = failed(&[]);
    engine.retry_cross_post(CHANNEL, id).await.unwrap();
    assert!(!mark().is_left_somewhere());
    let deletes = fake
        .calls()
        .iter()
        .filter(|call| *call == "delete cross post cross-1")
        .count();
    assert_eq!(deletes, 2);
}

#[tokio::test]
async fn the_teams_of_the_other_channels_can_read_the_files() {
    let fake = Arc::new(Fake::default());
    let engine = engine_with(&fake, SyncConfig::default());
    store_alpha_team(&engine);
    let other = ChannelRecord {
        id: "19:other@thread.tacv2".into(),
        team_id: "beta".into(),
        name: "Other".into(),
        membership_type: Some("standard".into()),
        last_message_at: None,
        unread: false,
    };
    let beta = TeamRecord {
        id: "beta".into(),
        name: "Beta".into(),
    };
    engine.store().upsert_teams(&[beta]).unwrap();
    engine.store().upsert_channels(&[other]).unwrap();
    let file = UploadedFile {
        drive_id: "drive".into(),
        item_id: "item".into(),
        name: "plan.pdf".into(),
        web_url: "https://files.example/plan.pdf".into(),
        web_dav_url: None,
        etag: String::new(),
        home_drive: false,
    };
    let (general, secret) = ("19:general@thread.tacv2", "19:secret@thread.tacv2");
    let files = [file];
    let others = [secret.to_owned(), "19:other@thread.tacv2".to_owned()];
    (engine.share_with_teams(general, &others, &files))
        .await
        .unwrap();
    assert_eq!(fake.calls().last().unwrap(), "share item beta");

    (engine.share_with_teams(secret, &[general.to_owned()], &files))
        .await
        .unwrap();
    assert_eq!(fake.calls().last().unwrap(), "share item alpha");
}

#[tokio::test]
async fn a_post_in_several_channels_can_go_from_one_alone() {
    let fake = Arc::new(Fake::default());
    let engine = channel_engine(&fake).await;
    let extras = MessageExtras {
        cross_post_channels: vec!["19:reached@thread.tacv2".into()],
        ..Default::default()
    };
    let posted = engine
        .post_to_channel_with_extras(CHANNEL, "<p>hi</p>", None, &[], &extras)
        .await
        .unwrap();
    let id = posted.message_id.as_str();
    engine.soft_delete_confirmed(CHANNEL, id).await.unwrap();
    let deleted = format!("delete cross post cross-1 in {CHANNEL} of ");
    assert!(fake.calls().iter().any(|call| call.starts_with(&deleted)));
    let stored = (engine.store())
        .messages_by_id(CHANNEL, &[id.to_owned()])
        .unwrap();
    assert!(stored[id].deleted);
}

#[tokio::test]
async fn channel_sends_post_and_reply_through_graph() {
    let fake = Arc::new(Fake::default());
    let engine = channel_engine(&fake).await;
    engine.fetch_newer(CHANNEL).await.unwrap();

    engine
        .post_to_channel(CHANNEL, "hello", Some("Topic"))
        .await
        .unwrap();
    let reply = engine
        .send_message(CHANNEL, "answer", Some("m0030"))
        .await
        .unwrap();
    assert_eq!(reply.message_id, "m9002");
    let sends: Vec<String> = fake
        .calls()
        .into_iter()
        .filter(|call| !call.starts_with("channel_delta"))
        .collect();
    assert_eq!(sends.len(), 4, "{sends:?}");
    assert_eq!(
        sends[..2],
        ["post subject=Some(\"Topic\")", "reply to m0030"]
    );
    // Then the read markers of the thread, as Teams web writes them after a reply; a Graph reply
    // has no client message id for the end of `rclch`.
    assert!(sends[2].starts_with(&format!("thread read {CHANNEL} m0030 ch ")));
    assert!(sends[3].starts_with(&format!("rclch {CHANNEL} ")) && sends[3].ends_with(";0"));
    assert!(engine.post_to_channel(CHAT, "x", None).await.is_err());
}
#[tokio::test]
async fn create_channel_sends_the_team_thread_and_own_mailbox_then_refreshes() {
    let fake = Arc::new(Fake::default());
    let source = FakeFolders::new();
    let engine = engine_with(&fake, SyncConfig::default()).with_folder_source(source.clone());
    store_alpha_team(&engine);
    engine
        .store()
        .set_meta("me_home_tenant_id", "tenant-1")
        .unwrap();
    let mut events = engine.subscribe();

    engine
        .create_channel("alpha", "  Planning ", " Roadmap ", ChannelPrivacy::Private)
        .await
        .unwrap();
    let calls = source.calls.lock().unwrap().clone();
    assert_eq!(
        calls[0],
        format!("create 19:general@thread.tacv2 alpha Planning 'Roadmap' Private {ME}@tenant-1")
    );
    assert!(
        std::iter::from_fn(|| events.try_recv().ok())
            .any(|event| event == CoreEvent::SidebarChanged)
    );
    assert!(
        engine
            .create_channel("alpha", "   ", "", ChannelPrivacy::Standard)
            .await
            .is_err()
    );
}
#[tokio::test]
async fn create_team_sends_the_trimmed_name_and_refreshes_the_list() {
    let fake = Arc::new(Fake::default());
    let source = FakeFolders::new();
    let engine = engine_with(&fake, SyncConfig::default()).with_folder_source(source.clone());
    let mut events = engine.subscribe();
    let created = engine
        .create_team(
            "  Planning ",
            " Roadmap ",
            chatsvc::TeamPrivacy::Public,
            true,
        )
        .await
        .unwrap();
    assert!(matches!(
        created,
        chatsvc::CreateTeamOutcome::Created { .. }
    ));
    assert_eq!(
        source.calls.lock().unwrap()[0],
        "create team Planning 'Roadmap' Public true"
    );
    assert!(
        std::iter::from_fn(|| events.try_recv().ok())
            .any(|event| event == CoreEvent::SidebarChanged)
    );
    assert!(
        engine
            .create_team("   ", "", chatsvc::TeamPrivacy::Private, false)
            .await
            .is_err()
    );
}
#[tokio::test]
async fn edit_channel_sends_the_trimmed_name_and_keeps_an_unloaded_description() {
    let fake = Arc::new(Fake::default());
    let source = FakeFolders::new();
    let engine = engine_with(&fake, SyncConfig::default()).with_folder_source(source.clone());
    store_alpha_team(&engine);
    engine
        .store()
        .set_meta("me_home_tenant_id", "tenant-1")
        .unwrap();

    engine
        .edit_channel("19:secret@thread.tacv2", Some(" Renamed "), None)
        .await
        .unwrap();
    let calls = source.calls.lock().unwrap().clone();
    assert_eq!(
        calls[0],
        "edit 19:general@thread.tacv2 19:secret@thread.tacv2 None 'Renamed' None"
    );
    let renamed = engine
        .store()
        .channel("19:secret@thread.tacv2")
        .unwrap()
        .unwrap();
    assert_eq!(renamed.name, "Renamed");
    // A second editor opened before the rename finished and only edited the description.
    engine
        .edit_channel("19:secret@thread.tacv2", None, Some("After"))
        .await
        .unwrap();
    assert_eq!(
        engine
            .store()
            .channel("19:secret@thread.tacv2")
            .unwrap()
            .unwrap()
            .name,
        "Renamed"
    );
    assert!(
        engine
            .edit_channel("19:secret@thread.tacv2", Some("  "), None)
            .await
            .is_err()
    );
}
#[tokio::test]
async fn an_owner_renames_and_deletes_a_team_while_graph_still_has_the_old_state() {
    let fake = Arc::new(Fake::default());
    *fake.teams.lock().unwrap() =
        vec![serde_json::from_value(json!({"id": "team-1", "displayName": "Squad"})).unwrap()];
    let source = FakeFolders::new();
    let engine = engine_with(&fake, SyncConfig::default()).with_folder_source(source.clone());
    engine.refresh_sidebar_full().await.unwrap();
    let names = || -> Vec<String> {
        let teams = engine.store().sidebar().unwrap().teams;
        teams.into_iter().map(|team| team.team.name).collect()
    };
    let rename = chatsvc::TeamChange::Edit {
        privacy: Some(chatsvc::TeamPrivacy::Public),
        name: Some("Crew".into()),
        description: None,
        check_name: false,
    };
    engine.change_team("team-1", rename).await.unwrap();
    assert_eq!(names(), ["Crew"]);
    let privacy = engine.team_privacy("team-1").await.unwrap();
    assert_eq!(privacy, Some(chatsvc::TeamPrivacy::Public));

    let delete = chatsvc::TeamChange::Delete;
    engine.change_team("team-1", delete).await.unwrap();
    assert_eq!(
        source.calls.lock().unwrap().last().unwrap(),
        &format!("change {CHANNEL} team-1 Delete")
    );
    engine.refresh_sidebar_full().await.unwrap();
    assert!(names().is_empty());
}
#[tokio::test]
async fn a_new_team_picture_is_sent_and_shown_without_a_download() {
    let fake = Arc::new(Fake::default());
    *fake.teams.lock().unwrap() =
        vec![serde_json::from_value(json!({"id": "team-1", "displayName": "Squad"})).unwrap()];
    let source = FakeFolders::new();
    let engine = engine_with(&fake, SyncConfig::default()).with_folder_source(source.clone());
    engine.refresh_sidebar_full().await.unwrap();
    let mut chosen = std::io::Cursor::new(Vec::new());
    image::DynamicImage::new_rgb8(200, 200)
        .write_to(&mut chosen, image::ImageFormat::Png)
        .unwrap();
    let picture = teams_core::prepare_group_picture(&chosen.into_inner()).unwrap();
    let sent = format!("picture {CHANNEL} team-1 {}", picture.jpeg.len());
    engine.set_team_picture("team-1", picture).await.unwrap();
    assert_eq!(source.calls.lock().unwrap().last(), Some(&sent));
    assert!(
        engine
            .avatar(&teams_core::team_avatar_key("team-1"))
            .is_some()
    );
}
#[tokio::test]
async fn a_left_team_stays_gone_while_graph_still_lists_it() {
    let fake = Arc::new(Fake::default());
    *fake.teams.lock().unwrap() =
        vec![serde_json::from_value(json!({"id": "team-1", "displayName": "Squad"})).unwrap()];
    let source = FakeFolders::new();
    let engine = engine_with(&fake, SyncConfig::default()).with_folder_source(source.clone());
    engine.refresh_sidebar_full().await.unwrap();
    let teams = || engine.store().sidebar().unwrap().teams.len();

    let refused = engine.leave_team("team-1").await.unwrap();
    assert_eq!(refused, chatsvc::LeaveTeamOutcome::LastOwner);
    assert_eq!(teams(), 1, "the last owner stays");

    engine.leave_team("team-1").await.unwrap();
    assert_eq!(
        source.calls.lock().unwrap().last().unwrap(),
        &format!("leave {CHANNEL} team-1 {ME}")
    );
    assert_eq!(teams(), 0);
    assert!(engine.store().channel(CHANNEL).unwrap().is_none());
    engine.refresh_sidebar_full().await.unwrap();
    assert_eq!(teams(), 0);
}
#[tokio::test]
async fn a_deleted_channel_stays_gone_while_graph_still_lists_it() {
    let fake = Arc::new(Fake::default());
    *fake.teams.lock().unwrap() =
        vec![serde_json::from_value(json!({"id": "team-1", "displayName": "Squad"})).unwrap()];
    let source = FakeFolders::new();
    let engine = engine_with(&fake, SyncConfig::default()).with_folder_source(source.clone());
    engine
        .store()
        .set_meta("me_home_tenant_id", "tenant-1")
        .unwrap();
    engine.refresh_sidebar_full().await.unwrap();
    assert!(engine.store().channel(CHANNEL).unwrap().is_some());

    engine.delete_channel(CHANNEL).await.unwrap();
    assert_eq!(
        source.calls.lock().unwrap().last().unwrap(),
        &format!("delete {CHANNEL} {CHANNEL}")
    );
    assert!(engine.store().channel(CHANNEL).unwrap().is_none());
    engine.refresh_sidebar_full().await.unwrap();
    assert!(engine.store().channel(CHANNEL).unwrap().is_none());
}

#[tokio::test]
async fn folders_linked_to_a_channel_show_next_to_its_own_files() {
    let fake = Arc::new(Fake::default());
    let engine = engine_with(&fake, SyncConfig::default()).with_folder_source(FakeFolders::new());
    let root = graph::DriveFolder {
        drive_id: "drive-1".into(),
        item_id: "root".into(),
    };
    let entries = engine
        .channel_library_children(CHANNEL, &root)
        .await
        .unwrap();
    let shown: Vec<_> = entries
        .iter()
        .map(|entry| (entry.name.as_str(), entry.drive_id.as_str()))
        .collect();
    assert_eq!(
        shown,
        [("Homework", "drive-1"), ("Class Materials", "drive-2")],
        "a folder that does not open is left out"
    );
}

/// A channel never read before, with `posts` posts on the server in pages of 20.
async fn unread_channel(fake: &Arc<Fake>, posts: u32) -> SyncEngine<Handle> {
    *fake.teams.lock().unwrap() =
        vec![serde_json::from_value(json!({"id": "team-1", "displayName": "Squad"})).unwrap()];
    *fake.channel_pages.lock().unwrap() = (1..=posts)
        .rev()
        .map(dated_post)
        .collect::<Vec<_>>()
        .chunks(20)
        .map(<[Message]>::to_vec)
        .collect();
    let engine = engine_with(fake, SyncConfig::default());
    engine.refresh_sidebar().await.unwrap();
    engine
}

#[tokio::test]
async fn an_opened_channel_shows_a_small_page_first_and_fills_up_behind_it() {
    let fake = Arc::new(Fake::default());
    let engine = unread_channel(&fake, 90).await;
    let cached = || engine.store().message_count(CHANNEL).unwrap();

    engine.fetch_newer_for_view(CHANNEL).await.unwrap();
    assert_eq!(*fake.newest_page_sizes.lock().unwrap(), [20]);
    assert_eq!(cached(), 20);

    // Agents and the local search see at least the 50 posts a full page has.
    engine.fill_channel(CHANNEL).await.unwrap();
    assert_eq!(cached(), 60);

    // Scrolling up goes on from there, without a gap, until the start.
    while !engine.load_older(CHANNEL).await.unwrap().is_empty() {}
    assert_eq!(cached(), 90);
    assert_eq!(*fake.newest_page_sizes.lock().unwrap(), [20]);
}

#[tokio::test]
async fn filling_up_a_short_channel_stops_at_its_start() {
    let fake = Arc::new(Fake::default());
    let engine = unread_channel(&fake, 25).await;
    engine.fetch_newer_for_view(CHANNEL).await.unwrap();
    engine.fill_channel(CHANNEL).await.unwrap();
    assert_eq!(engine.store().message_count(CHANNEL).unwrap(), 25);
}

#[tokio::test]
async fn a_channel_read_without_a_view_and_a_chat_ask_for_a_full_page() {
    let fake = Arc::new(Fake::default());
    let engine = unread_channel(&fake, 90).await;
    engine.fetch_newer(CHANNEL).await.unwrap();
    assert_eq!(*fake.newest_page_sizes.lock().unwrap(), [50]);

    let fake = Arc::new(Fake::default());
    let engine = chat_engine(&fake, SyncConfig::default()).await;
    fake.newest_page_sizes.lock().unwrap().clear();
    engine.fetch_newer_for_view(CHAT).await.unwrap();
    assert_eq!(*fake.newest_page_sizes.lock().unwrap(), [50]);
}

#[tokio::test]
async fn a_failed_delta_of_a_cached_channel_asks_for_a_full_page() {
    let fake = Arc::new(Fake::default());
    let engine = unread_channel(&fake, 90).await;
    engine.fetch_newer_for_view(CHANNEL).await.unwrap();
    // Once with the link kept, once with a link that is no longer valid.
    for status in [503, 410] {
        *fake.delta_error_status.lock().unwrap() = Some(status);
        engine.fetch_newer_for_view(CHANNEL).await.unwrap();
    }
    assert_eq!(*fake.newest_page_sizes.lock().unwrap(), [20, 50, 50]);
}

#[tokio::test]
async fn a_fill_goes_on_over_pages_with_few_posts_up_to_a_limit() {
    for (posts_per_page, expected) in [(10, 50), (5, 30)] {
        let fake = Arc::new(Fake::default());
        let engine = unread_channel(&fake, 90).await;
        let posts: Vec<_> = fake.channel_pages.lock().unwrap().concat();
        *fake.channel_pages.lock().unwrap() = posts
            .chunks(posts_per_page)
            .map(<[Message]>::to_vec)
            .collect();
        engine.fetch_newer_for_view(CHANNEL).await.unwrap();
        engine.fill_channel(CHANNEL).await.unwrap();
        assert_eq!(engine.store().post_count(CHANNEL).unwrap(), expected);
    }
}

#[tokio::test]
async fn posts_that_fill_a_channel_get_their_link_previews() {
    let fake = Arc::new(Fake::default());
    let engine = unread_channel(&fake, 50).await;
    let older_post = {
        let mut pages = fake.channel_pages.lock().unwrap();
        let post = &mut pages[1][0];
        post.body.as_mut().unwrap().content =
            Some(r#"<p><a href="https://example.com/">example</a></p>"#.into());
        post.id.clone()
    };
    engine.fetch_newer_for_view(CHANNEL).await.unwrap();
    let links = r#"[{"url":"https://example.com/","itemid":"1"}]"#;
    *fake.link_pages.lock().unwrap() = vec![chatsvc::MessageLinks {
        message_id: older_post.clone(),
        links_json: links.into(),
    }];
    engine.fill_channel(CHANNEL).await.unwrap();
    let stored = engine
        .store()
        .messages_by_id(CHANNEL, std::slice::from_ref(&older_post));
    assert_eq!(stored.unwrap()[&older_post].links_json, links);
}

#[tokio::test]
async fn an_edit_that_arrived_before_an_older_page_stays() {
    let fake = Arc::new(Fake::default());
    let engine = unread_channel(&fake, 90).await;
    engine.fetch_newer(CHANNEL).await.unwrap();
    let mut edited = engine.load_older(CHANNEL).await.unwrap().remove(0);
    edited.body_html = "<p>edited</p>".into();
    edited.edited_at = Some(edited.created_at + chrono::Duration::hours(1));
    engine
        .store()
        .update_sync_state(CHANNEL, |state| state.older_cursor = Some("1".into()))
        .unwrap();
    engine
        .store()
        .upsert_messages(std::slice::from_ref(&edited))
        .unwrap();

    // The same page again, as it was before the edit.
    engine.load_older(CHANNEL).await.unwrap();
    let id = edited.message_id;
    let stored = engine.store().messages_by_id(CHANNEL, &[id.clone()]);
    assert_eq!(stored.unwrap()[&id].body_html, "<p>edited</p>");
}

#[tokio::test]
async fn an_interrupted_fill_goes_on_the_next_time_the_channel_opens() {
    let fake = Arc::new(Fake::default());
    let engine = unread_channel(&fake, 90).await;
    let cached = || engine.store().post_count(CHANNEL).unwrap();
    engine.fetch_newer_for_view(CHANNEL).await.unwrap();
    assert_eq!(cached(), 20);

    // The app was closed before the fill ran.
    for _ in 0..2 {
        engine.fetch_newer_for_view(CHANNEL).await.unwrap();
        engine.fill_channel(CHANNEL).await.unwrap();
        assert_eq!(cached(), 60);
    }
}

/// The team's General channel, which is not the channel under test: the feed takes the team's
/// thread id and the channel id, and the two must not be mixed up.
const GENERAL: &str = "19:general@thread.tacv2";

/// The channel is laid out as Threads in the store, as the sidebar refresh stores it from Teams.
fn make_threaded(engine: &SyncEngine<Handle>) {
    engine
        .store()
        .upsert_channels(&[store::ChannelRecord {
            id: GENERAL.into(),
            team_id: "team-1".into(),
            name: "General".into(),
            membership_type: Some("standard".into()),
            last_message_at: None,
            unread: false,
        }])
        .unwrap();
    let layout = |channel_id: &str, general, threaded| store::ChannelLayoutRecord {
        channel_id: channel_id.into(),
        general,
        hidden: false,
        tabs: Vec::new(),
        notifications: store::ChannelNotifications::default(),
        substrate_group_id: None,
        threaded,
        external_members: false,
        access: Default::default(),
    };
    engine
        .store()
        .replace_team_layout(&[store::TeamLayoutRecord {
            team_id: "team-1".into(),
            copy_blocked: false,
            hidden: false,
            rights: store::TeamRights::default(),
            channels: vec![layout(GENERAL, true, false), layout(CHANNEL, false, true)],
        }])
        .unwrap();
}

fn feed_calls(fake: &Fake) -> usize {
    fake.calls()
        .iter()
        .filter(|call| call.starts_with("channel_feed"))
        .count()
}

#[tokio::test]
async fn a_reply_the_feed_names_as_shared_is_marked_by_its_id_in_a_threads_channel() {
    let fake = Arc::new(Fake::default());
    let engine = channel_engine(&fake).await;
    make_threaded(&engine);
    *fake.feed_shared_replies.lock().unwrap() = Some(vec!["r0030-0".to_owned()]);
    let mut events = engine.subscribe();
    engine.fetch_newer(CHANNEL).await.unwrap();
    assert_eq!(
        engine.store().shared_reply_ids(CHANNEL).unwrap(),
        ["r0030-0".to_owned()].into_iter().collect()
    );
    assert!(
        fake.calls()
            .contains(&format!("channel_feed {GENERAL} {CHANNEL}")),
        "the feed is asked with the team's thread id first and the channel second"
    );
    // The view hears of it, so it builds the post.
    let mut changed = false;
    while let Ok(event) = events.try_recv() {
        changed |= event
            == CoreEvent::MessagesChanged {
                conversation_id: CHANNEL.to_owned(),
            };
    }
    assert!(changed);
}

#[tokio::test]
async fn a_failed_feed_keeps_what_is_known_and_the_sync_still_succeeds() {
    let fake = Arc::new(Fake::default());
    let engine = channel_engine(&fake).await;
    make_threaded(&engine);
    *fake.feed_shared_replies.lock().unwrap() = Some(vec!["r0030-0".to_owned()]);
    engine.fetch_newer(CHANNEL).await.unwrap();
    assert_eq!(feed_calls(&fake), 1);
    let marked = || engine.store().shared_reply_ids(CHANNEL).unwrap();
    assert_eq!(marked().len(), 1);

    // A read that fails is tried, and the sync still brings the new reply.
    *fake.feed_shared_replies.lock().unwrap() = None;
    *fake.delta_items.lock().unwrap() = vec![thread(30, 30, 2).replies[1].clone()];
    let delta = engine.fetch_newer(CHANNEL).await.unwrap();
    assert_eq!(feed_calls(&fake), 2, "the failing read was tried");
    assert_eq!(delta.added.len(), 1, "the reply arrived all the same");
    assert_eq!(marked().len(), 1, "what was known is kept");

    // A feed that no longer names the reply does not take its mark away.
    *fake.feed_shared_replies.lock().unwrap() = Some(Vec::new());
    *fake.delta_items.lock().unwrap() = vec![thread(30, 30, 3).replies[2].clone()];
    engine.fetch_newer(CHANNEL).await.unwrap();
    assert_eq!(feed_calls(&fake), 3);
    assert_eq!(marked().len(), 1);
}

#[tokio::test]
async fn the_feed_is_not_read_for_a_posts_channel() {
    let fake = Arc::new(Fake::default());
    let engine = channel_engine(&fake).await;
    *fake.feed_shared_replies.lock().unwrap() = Some(vec!["r0030-0".to_owned()]);
    engine.fetch_newer(CHANNEL).await.unwrap();
    engine.fetch_newer(CHANNEL).await.unwrap();
    assert_eq!(feed_calls(&fake), 0, "a Posts channel never asks");
    assert!(engine.store().shared_reply_ids(CHANNEL).unwrap().is_empty());
    assert!(engine.store().thread_states(CHANNEL).unwrap().is_empty());
}

/// The first page of the channel holds no post, so a sync cannot bring a reply by itself and only
/// the feed can make the view hear of something.
fn without_bootstrap_reply(fake: &Fake) {
    *fake.channel_pages.lock().unwrap() = vec![Vec::new()];
}

fn thread_state(root: &str, follow: chatsvc::FeedFollow) -> chatsvc::ThreadState {
    chatsvc::ThreadState {
        root_id: root.to_owned(),
        follow,
        seen_reply_id: Some(70),
        unread_after: Some(60),
    }
}

#[tokio::test]
async fn the_first_sync_of_a_threads_channel_reads_the_feed_once_even_without_a_reply() {
    let fake = Arc::new(Fake::default());
    let engine = channel_engine(&fake).await;
    without_bootstrap_reply(&fake);
    make_threaded(&engine);
    *fake.feed_shared_replies.lock().unwrap() = Some(Vec::new());
    *fake.delta_items.lock().unwrap() = vec![thread(40, 40, 0)];
    engine.fetch_newer(CHANNEL).await.unwrap();
    assert_eq!(feed_calls(&fake), 1, "the first open asks");
    engine.fetch_newer(CHANNEL).await.unwrap();
    assert_eq!(
        feed_calls(&fake),
        1,
        "a sync without a reply does not ask again"
    );
    *fake.delta_items.lock().unwrap() = vec![thread(40, 40, 1).replies[0].clone()];
    engine.fetch_newer(CHANNEL).await.unwrap();
    assert_eq!(feed_calls(&fake), 2, "a reply does");
}

#[tokio::test]
async fn a_feed_that_failed_is_read_again_by_the_next_sync_without_a_reply() {
    let fake = Arc::new(Fake::default());
    let engine = channel_engine(&fake).await;
    without_bootstrap_reply(&fake);
    make_threaded(&engine);
    *fake.delta_items.lock().unwrap() = vec![thread(40, 40, 0)];
    engine.fetch_newer(CHANNEL).await.unwrap();
    assert_eq!(
        feed_calls(&fake),
        1,
        "the read failed: the fake has no feed"
    );
    *fake.feed_shared_replies.lock().unwrap() = Some(Vec::new());
    engine.fetch_newer(CHANNEL).await.unwrap();
    assert_eq!(feed_calls(&fake), 2, "tried again");
    engine.fetch_newer(CHANNEL).await.unwrap();
    assert_eq!(feed_calls(&fake), 2, "and done");
}

#[tokio::test]
async fn the_state_of_the_threads_in_the_feed_is_stored_replaced_and_announced() {
    use chatsvc::FeedFollow;
    use chatsvc::PostFollowState::{ExplicitFollow, ImplicitFollow};
    let fake = Arc::new(Fake::default());
    let engine = channel_engine(&fake).await;
    without_bootstrap_reply(&fake);
    make_threaded(&engine);
    *fake.feed_shared_replies.lock().unwrap() = Some(Vec::new());
    *fake.feed_threads.lock().unwrap() = vec![
        thread_state("1100", FeedFollow::State(ImplicitFollow)),
        thread_state("1200", FeedFollow::Unknown),
    ];
    let mut events = engine.subscribe();
    engine.fetch_newer(CHANNEL).await.unwrap();
    let stored = engine.store().thread_states(CHANNEL).unwrap();
    assert_eq!(stored.len(), 2);
    assert_eq!(stored[0].root_id, "1100");
    assert_eq!(stored[0].follow, Some(2));
    assert_eq!(stored[0].unread_after, Some(60));
    assert_eq!(stored[1].follow, None);
    let mut announced = false;
    while let Ok(event) = events.try_recv() {
        announced |= event
            == CoreEvent::MessagesChanged {
                conversation_id: CHANNEL.to_owned(),
            };
    }
    assert!(announced, "the view hears of new thread state");

    // The next read replaces a thread's state and leaves one that is not on the page alone.
    *fake.feed_threads.lock().unwrap() =
        vec![thread_state("1100", FeedFollow::State(ExplicitFollow))];
    *fake.delta_items.lock().unwrap() = vec![thread(30, 30, 2).replies[1].clone()];
    engine.fetch_newer(CHANNEL).await.unwrap();
    let stored = engine.store().thread_states(CHANNEL).unwrap();
    assert_eq!(stored.len(), 2, "1200 is not on the page and is kept");
    assert_eq!(stored[0].follow, Some(1));
}

#[tokio::test]
async fn a_failed_feed_keeps_the_thread_state_that_is_known() {
    use chatsvc::FeedFollow;
    use chatsvc::PostFollowState::ImplicitFollow;
    let fake = Arc::new(Fake::default());
    let engine = channel_engine(&fake).await;
    make_threaded(&engine);
    *fake.feed_shared_replies.lock().unwrap() = Some(Vec::new());
    *fake.feed_threads.lock().unwrap() =
        vec![thread_state("1100", FeedFollow::State(ImplicitFollow))];
    engine.fetch_newer(CHANNEL).await.unwrap();
    *fake.feed_shared_replies.lock().unwrap() = None;
    *fake.delta_items.lock().unwrap() = vec![thread(30, 30, 2).replies[1].clone()];
    engine.fetch_newer(CHANNEL).await.unwrap();
    assert_eq!(engine.store().thread_states(CHANNEL).unwrap().len(), 1);
}

#[tokio::test]
async fn an_unchanged_feed_does_not_announce_again_and_a_follow_the_feed_leaves_out_is_kept() {
    use chatsvc::FeedFollow;
    use chatsvc::PostFollowState::ExplicitUnfollow;
    let fake = Arc::new(Fake::default());
    let engine = channel_engine(&fake).await;
    make_threaded(&engine);
    *fake.feed_shared_replies.lock().unwrap() = Some(Vec::new());
    *fake.feed_threads.lock().unwrap() =
        vec![thread_state("1100", FeedFollow::State(ExplicitUnfollow))];
    engine.fetch_newer(CHANNEL).await.unwrap();

    let count = |events: &mut tokio::sync::broadcast::Receiver<CoreEvent>| {
        let mut changes = 0;
        while let Ok(event) = events.try_recv() {
            changes += usize::from(
                event
                    == CoreEvent::MessagesChanged {
                        conversation_id: CHANNEL.to_owned(),
                    },
            );
        }
        changes
    };
    let mut events = engine.subscribe();

    // A sync with a reply while the feed fails: what the reply announces by itself.
    *fake.feed_shared_replies.lock().unwrap() = None;
    *fake.delta_items.lock().unwrap() = vec![thread(30, 30, 2).replies[1].clone()];
    engine.fetch_newer(CHANNEL).await.unwrap();
    let alone = count(&mut events);

    // The same with a feed that repeats the thread but makes no statement about following.
    *fake.feed_shared_replies.lock().unwrap() = Some(Vec::new());
    *fake.feed_threads.lock().unwrap() = vec![thread_state("1100", FeedFollow::Unknown)];
    *fake.delta_items.lock().unwrap() = vec![thread(30, 30, 3).replies[2].clone()];
    engine.fetch_newer(CHANNEL).await.unwrap();
    let with_feed = count(&mut events);

    let stored = engine.store().thread_states(CHANNEL).unwrap();
    assert_eq!(stored[0].follow, Some(3), "the unfollow is not forgotten");
    assert_eq!(
        with_feed, alone,
        "an unchanged feed announces nothing of its own"
    );
}

#[tokio::test]
async fn a_feed_that_fails_after_a_good_read_is_read_again_by_a_sync_without_a_reply() {
    use chatsvc::FeedFollow;
    use chatsvc::PostFollowState::ImplicitFollow;
    let fake = Arc::new(Fake::default());
    let engine = channel_engine(&fake).await;
    without_bootstrap_reply(&fake);
    make_threaded(&engine);
    *fake.feed_shared_replies.lock().unwrap() = Some(Vec::new());
    *fake.feed_threads.lock().unwrap() =
        vec![thread_state("1100", FeedFollow::State(ImplicitFollow))];
    engine.fetch_newer(CHANNEL).await.unwrap();
    assert_eq!(feed_calls(&fake), 1);

    // The next sync brings a reply and the feed fails: the state stays as it was.
    *fake.feed_shared_replies.lock().unwrap() = None;
    *fake.delta_items.lock().unwrap() = vec![thread(30, 30, 2).replies[1].clone()];
    engine.fetch_newer(CHANNEL).await.unwrap();
    assert_eq!(feed_calls(&fake), 2, "the reply made it ask, and it failed");

    // A sync after that brings nothing, and the feed is asked again because the last read failed.
    *fake.delta_items.lock().unwrap() = Vec::new();
    *fake.feed_shared_replies.lock().unwrap() = Some(Vec::new());
    *fake.feed_threads.lock().unwrap() = vec![chatsvc::ThreadState {
        unread_after: Some(99),
        ..thread_state("1100", FeedFollow::State(ImplicitFollow))
    }];
    engine.fetch_newer(CHANNEL).await.unwrap();
    assert_eq!(feed_calls(&fake), 3, "read again without a reply");
    let stored = engine.store().thread_states(CHANNEL).unwrap();
    assert_eq!(
        stored[0].unread_after,
        Some(99),
        "and the new state is stored"
    );

    engine.fetch_newer(CHANNEL).await.unwrap();
    assert_eq!(
        feed_calls(&fake),
        3,
        "once it worked, a sync without a reply leaves it"
    );
}

fn rc_calls(fake: &Fake) -> Vec<String> {
    fake.calls()
        .into_iter()
        .filter(|call| call.starts_with("rc_list"))
        .collect()
}

fn rc_list_of(
    entries: &[(&str, Option<chatsvc::PostFollowState>, Option<i64>)],
    max_lu: i64,
    has_more: bool,
) -> chatsvc::RcList {
    chatsvc::RcList {
        threads: entries
            .iter()
            .map(|(root, follow, unread_after)| chatsvc::ThreadState {
                root_id: (*root).to_owned(),
                follow: follow.map_or(chatsvc::FeedFollow::Unknown, chatsvc::FeedFollow::State),
                seen_reply_id: Some(70),
                unread_after: *unread_after,
            })
            .collect(),
        max_lu: Some(max_lu),
        has_more,
    }
}

const MIN_AGE_NEVER: std::time::Duration = std::time::Duration::from_secs(3600);

#[tokio::test]
async fn the_list_of_a_channel_is_stored_from_zero_and_then_from_its_newest_change() {
    use chatsvc::PostFollowState::{ExplicitFollow, ExplicitUnfollow, ImplicitFollow};
    let fake = Arc::new(Fake::default());
    let engine = channel_engine(&fake).await;
    // A Posts channel: not threaded, the feed read does not apply to it.
    fake.rc_lists.lock().unwrap().insert(
        CHANNEL.to_owned(),
        rc_list_of(
            &[
                ("1100", Some(ImplicitFollow), None),
                ("1200", None, Some(60)),
            ],
            5000,
            false,
        ),
    );
    engine
        .read_thread_states(CHANNEL, std::time::Duration::ZERO)
        .await;
    assert_eq!(rc_calls(&fake), vec![format!("rc_list {CHANNEL} 0")]);
    let stored = engine.store().thread_states(CHANNEL).unwrap();
    assert_eq!(
        stored
            .iter()
            .map(|row| (row.root_id.as_str(), row.follow, row.unread_after))
            .collect::<Vec<_>>(),
        vec![("1100", Some(2), None), ("1200", None, Some(60))]
    );
    assert_eq!(engine.store().thread_state_since(CHANNEL).unwrap(), 5000);

    // Another device unfollowed one and followed the other: only those come back.
    fake.rc_lists.lock().unwrap().insert(
        CHANNEL.to_owned(),
        rc_list_of(
            &[
                ("1100", Some(ExplicitUnfollow), None),
                ("1200", Some(ExplicitFollow), Some(60)),
            ],
            7000,
            false,
        ),
    );
    engine
        .read_thread_states(CHANNEL, std::time::Duration::ZERO)
        .await;
    assert_eq!(
        rc_calls(&fake).last().unwrap(),
        &format!("rc_list {CHANNEL} 5000")
    );
    let follows: Vec<_> = engine
        .store()
        .thread_states(CHANNEL)
        .unwrap()
        .into_iter()
        .map(|row| row.follow)
        .collect();
    assert_eq!(
        follows,
        vec![Some(3), Some(1)],
        "changed elsewhere, changed here"
    );
    assert_eq!(engine.store().thread_state_since(CHANNEL).unwrap(), 7000);
}

#[tokio::test]
async fn an_entry_that_says_nothing_about_following_keeps_what_is_stored() {
    use chatsvc::PostFollowState::ExplicitFollow;
    let fake = Arc::new(Fake::default());
    let engine = channel_engine(&fake).await;
    fake.rc_lists.lock().unwrap().insert(
        CHANNEL.to_owned(),
        rc_list_of(&[("1100", Some(ExplicitFollow), None)], 10, false),
    );
    engine
        .read_thread_states(CHANNEL, std::time::Duration::ZERO)
        .await;
    fake.rc_lists.lock().unwrap().insert(
        CHANNEL.to_owned(),
        rc_list_of(&[("1100", None, Some(65))], 20, false),
    );
    engine
        .read_thread_states(CHANNEL, std::time::Duration::ZERO)
        .await;
    let row = engine
        .store()
        .thread_state(CHANNEL, "1100")
        .unwrap()
        .unwrap();
    assert_eq!((row.follow, row.unread_after), (Some(1), Some(65)));
}

#[tokio::test]
async fn a_list_with_more_than_one_page_stores_what_it_has_and_keeps_the_cursor() {
    let fake = Arc::new(Fake::default());
    let engine = channel_engine(&fake).await;
    fake.rc_lists.lock().unwrap().insert(
        CHANNEL.to_owned(),
        rc_list_of(&[("1100", None, Some(60))], 9000, true),
    );
    engine
        .read_thread_states(CHANNEL, std::time::Duration::ZERO)
        .await;
    assert_eq!(engine.store().thread_states(CHANNEL).unwrap().len(), 1);
    assert_eq!(
        engine.store().thread_state_since(CHANNEL).unwrap(),
        0,
        "the older part after the page was not read: the next read starts again"
    );
}

#[tokio::test]
async fn a_list_that_failed_changes_nothing_and_is_asked_again_when_old_enough() {
    let fake = Arc::new(Fake::default());
    let engine = channel_engine(&fake).await;
    engine.read_thread_states(CHANNEL, MIN_AGE_NEVER).await;
    assert!(engine.store().thread_states(CHANNEL).unwrap().is_empty());
    assert_eq!(engine.store().thread_state_since(CHANNEL).unwrap(), 0);
    fake.rc_lists.lock().unwrap().insert(
        CHANNEL.to_owned(),
        rc_list_of(&[("1100", None, None)], 10, false),
    );
    // The failed try counts for the throttle, so a channel that always fails is not asked at
    // every sync.
    engine.read_thread_states(CHANNEL, MIN_AGE_NEVER).await;
    assert!(engine.store().thread_states(CHANNEL).unwrap().is_empty());
    engine
        .read_thread_states(CHANNEL, std::time::Duration::ZERO)
        .await;
    assert_eq!(engine.store().thread_states(CHANNEL).unwrap().len(), 1);
}

#[tokio::test]
async fn a_channel_read_a_moment_ago_is_not_read_again_until_it_is_old_enough() {
    let fake = Arc::new(Fake::default());
    let engine = channel_engine(&fake).await;
    fake.rc_lists.lock().unwrap().insert(
        CHANNEL.to_owned(),
        rc_list_of(&[("1100", None, None)], 10, false),
    );
    engine
        .read_thread_states(CHANNEL, std::time::Duration::ZERO)
        .await;
    engine.read_thread_states(CHANNEL, MIN_AGE_NEVER).await;
    assert_eq!(rc_calls(&fake).len(), 1, "read a moment ago");
    engine
        .read_thread_states(CHANNEL, std::time::Duration::ZERO)
        .await;
    assert_eq!(rc_calls(&fake).len(), 2, "old enough for a minimum of zero");
}

#[tokio::test]
async fn a_channel_is_not_read_again_while_its_list_is_on_its_way() {
    let fake = Arc::new(Fake::default());
    let engine = channel_engine(&fake).await;
    fake.rc_lists.lock().unwrap().insert(
        CHANNEL.to_owned(),
        rc_list_of(&[("1100", None, None)], 10, false),
    );
    let gate = Arc::new(tokio::sync::Notify::new());
    *fake.rc_list_gate.lock().unwrap() = Some(gate.clone());
    let zero = std::time::Duration::ZERO;
    let first = engine.read_thread_states(CHANNEL, zero);
    tokio::pin!(first);
    let mut context = std::task::Context::from_waker(std::task::Waker::noop());
    assert!(std::future::Future::poll(first.as_mut(), &mut context).is_pending());
    assert_eq!(rc_calls(&fake).len(), 1, "the first read is on its way");

    // Even with no minimum age, a second read of the channel does not start.
    engine.read_thread_states(CHANNEL, zero).await;
    assert_eq!(rc_calls(&fake).len(), 1, "no second read in flight");

    gate.notify_one();
    first.await;
    assert_eq!(engine.store().thread_states(CHANNEL).unwrap().len(), 1);
    engine.read_thread_states(CHANNEL, zero).await;
    assert_eq!(rc_calls(&fake).len(), 2, "free again once the read ended");
}

#[tokio::test]
async fn a_sync_of_any_channel_reads_its_list_once_and_announces_what_changed() {
    use chatsvc::PostFollowState::ImplicitFollow;
    let fake = Arc::new(Fake::default());
    let engine = channel_engine(&fake).await;
    without_bootstrap_reply(&fake);
    *fake.delta_items.lock().unwrap() = vec![thread(40, 40, 0)];
    fake.rc_lists.lock().unwrap().insert(
        CHANNEL.to_owned(),
        rc_list_of(&[("1100", Some(ImplicitFollow), None)], 10, false),
    );
    let mut events = engine.subscribe();
    engine.fetch_newer(CHANNEL).await.unwrap();
    engine.fetch_newer(CHANNEL).await.unwrap();
    assert_eq!(
        rc_calls(&fake).len(),
        1,
        "the second sync a moment later does not ask again"
    );
    assert_eq!(
        engine
            .store()
            .thread_state(CHANNEL, "1100")
            .unwrap()
            .unwrap()
            .follow,
        Some(2)
    );
    let mut announced = false;
    while let Ok(event) = events.try_recv() {
        announced |= event
            == CoreEvent::MessagesChanged {
                conversation_id: CHANNEL.to_owned(),
            };
    }
    assert!(announced, "the view hears of the new state");
}
