use std::sync::Arc;

use chrono::Duration;
use graph::{HostedImage, Message, MessageExtras, User};
use serde_json::json;
use store::Store;
use teams_core::{
    CoreEvent, Error, MentionCandidate, MentionInput, MentionTarget, NOTES_CHAT_ID, PersonSource,
    SyncConfig, SyncEngine, substrate_search,
};

use super::cards::chat_app;
use super::channels::{channel_engine, thread};
use super::common::*;
use super::receipts::read_event;

#[tokio::test]
async fn missing_one_on_one_retries_and_caches_only_under_the_provisioned_id() {
    let old = format!("19:user-ada_{ME}@unq.gbl.spaces");
    let new = format!("19:{ME}_user-ada@unq.gbl.spaces");
    let fake = Arc::new(Fake::default());
    let engine = engine_with(&fake, small_pages());
    assert_eq!(engine.create_one_on_one("user-ada").await.unwrap(), old);
    let probes =
        [&old, &new].map(|id| format!("GET {}", chatsvc::conversations::thread_url("emea", id)));
    assert_eq!(fake.calls(), probes);

    *fake.created_one_on_one_id.lock().unwrap() = Some(new.clone());
    *fake.next_post_error.lock().unwrap() = Some(missing_thread());
    let mut events = engine.subscribe();
    let sent = engine
        .send_message_with_rekey(&old, "hello", None, &[], &MessageExtras::default())
        .await
        .unwrap();

    assert_eq!(sent.record.conversation_id, new);
    assert!(engine.store().chat(&old).unwrap().is_none());
    assert_eq!(engine.open_conversation(&new).unwrap().len(), 1);
    assert_eq!(
        &fake.calls()[2..],
        [
            format!("chatsvc post {old}"),
            probes[0].clone(),
            probes[1].clone(),
            format!("POST {}", chatsvc::members::threads_url("emea")),
            format!("chatsvc post {new}"),
        ]
    );
    assert_eq!(fake.chatsvc_posts.lock().unwrap()[0].0, new);
    assert_eq!(
        events.try_recv().unwrap(),
        CoreEvent::ChatRekeyed {
            old_id: old,
            new_id: new,
            kept_target_draft: false,
        }
    );
}

#[tokio::test]
async fn first_image_upload_only_targets_the_provisioned_one_on_one() {
    let fake = Arc::new(Fake::default());
    let engine = engine_with(&fake, small_pages());
    let old = engine.create_one_on_one("user-ada").await.unwrap();
    let new = format!("19:{ME}_user-ada@unq.gbl.spaces");
    *fake.created_one_on_one_id.lock().unwrap() = Some(new.clone());
    let extras = MessageExtras {
        images: vec![HostedImage {
            content_type: "image/png".into(),
            bytes: Arc::new(vec![9]),
        }],
        ..MessageExtras::default()
    };
    let sent = engine
        .send_message_with_extras(&old, "look", None, &[], &extras)
        .await
        .unwrap();
    assert_eq!(sent.conversation_id, new);
    let calls = fake.calls();
    let upload = format!("ams upload {new} image.png 1");
    assert_eq!(
        calls
            .iter()
            .filter(|call| call.starts_with("ams upload"))
            .collect::<Vec<_>>(),
        [&upload]
    );
    assert!(calls.ends_with(&[
        format!("POST {}", chatsvc::members::threads_url("emea")),
        upload.clone(),
        format!("chatsvc post {new}"),
    ]));

    // The cached send confirms the thread even before a history sync.
    engine
        .send_message_with_extras(&new, "again", None, &[], &extras)
        .await
        .unwrap();
    assert_eq!(
        &fake.calls()[calls.len()..],
        [upload, format!("chatsvc post {new}")]
    );
}

#[tokio::test]
async fn a_reply_in_a_chat_thread_goes_to_the_thread() {
    let fake = Arc::new(Fake::default());
    let engine = chat_engine(&fake, small_pages()).await;
    let sent = engine
        .send_message(CHAT, "yes", Some("1700"))
        .await
        .unwrap();
    assert_eq!(sent.reply_to_id.as_deref(), Some("1700"));
    assert_eq!(sent.conversation_id, CHAT);
    let posts = fake.chatsvc_posts.lock().unwrap();
    assert_eq!(posts[0].0, format!("{CHAT};messageid=1700"));
}

#[tokio::test]
async fn a_reply_to_thread_and_chat_is_flagged_and_marked() {
    let fake = Arc::new(Fake::default());
    let engine = chat_engine(&fake, small_pages()).await;
    let extras = MessageExtras {
        share_in_main: true,
        ..Default::default()
    };
    let mut sent = Vec::new();
    for root in [Some("1700"), None] {
        let message = engine
            .send_message_with_extras(CHAT, "<p>yes</p>", root, &[], &extras)
            .await
            .unwrap();
        sent.push(message.message_id);
    }
    let posts = fake.chatsvc_posts.lock().unwrap();
    assert_eq!(posts[0].0, format!("{CHAT};messageid=1700"));
    assert_eq!(posts[0].3["isSharedInMain"], true);
    assert!(posts[1].3.get("isSharedInMain").is_none(), "not a reply");
    let shared = engine.store().shared_reply_ids(CHAT).unwrap();
    assert_eq!(shared.into_iter().collect::<Vec<_>>(), sent[..1]);
}

#[tokio::test]
async fn a_reply_to_thread_and_channel_goes_through_chatsvc_flagged_and_marked() {
    let fake = Arc::new(Fake::default());
    let engine = channel_engine(&fake).await;
    engine.fetch_newer(CHANNEL).await.unwrap();
    let shared = MessageExtras {
        share_in_main: true,
        ..Default::default()
    };
    let sent = engine
        .send_message_with_extras(CHANNEL, "<p>yes</p>", Some("m0030"), &[], &shared)
        .await
        .unwrap();
    assert!(
        !fake.calls().contains(&"reply to m0030".to_owned()),
        "Graph has no flag for it"
    );
    {
        let posts = fake.chatsvc_posts.lock().unwrap();
        assert_eq!(posts.len(), 1);
        assert_eq!(posts[0].0, format!("{CHANNEL};messageid=m0030"));
        assert_eq!(posts[0].3["isSharedInMain"], true);
    }
    let marked = engine.store().shared_reply_ids(CHANNEL).unwrap();
    assert_eq!(marked.into_iter().collect::<Vec<_>>(), [sent.message_id]);

    // Only for the thread it stays a Graph reply, as before.
    engine
        .send_message_with_extras(
            CHANNEL,
            "<p>no</p>",
            Some("m0030"),
            &[],
            &MessageExtras::default(),
        )
        .await
        .unwrap();
    assert!(fake.calls().contains(&"reply to m0030".to_owned()));
    assert_eq!(fake.chatsvc_posts.lock().unwrap().len(), 1);
}

#[tokio::test]
async fn a_shared_channel_reply_with_a_mention_chatsvc_cannot_write_is_refused() {
    let fake = Arc::new(Fake::default());
    let engine = channel_engine(&fake).await;
    engine.fetch_newer(CHANNEL).await.unwrap();
    let shared = MessageExtras {
        share_in_main: true,
        ..Default::default()
    };
    let squad = [MentionInput::team("team-1", "Squad")];
    let sent = engine
        .send_message_with_extras(CHANNEL, "@Squad", Some("m0030"), &squad, &shared)
        .await;
    assert!(matches!(sent, Err(Error::Unsupported(_))), "{sent:?}");
    assert!(fake.chatsvc_posts.lock().unwrap().is_empty());
    assert!(!fake.calls().contains(&"reply to m0030".to_owned()));
}

#[tokio::test]
async fn a_quoted_reply_to_thread_and_channel_is_flagged_and_never_falls_back_to_graph() {
    let fake = Arc::new(Fake::default());
    let engine = channel_engine(&fake).await;
    engine.fetch_newer(CHANNEL).await.unwrap();
    let shared = MessageExtras {
        share_in_main: true,
        ..Default::default()
    };
    let sent = engine
        .reply_to_with_extras(CHANNEL, "m0030", "<p>answer</p>", &[], &shared)
        .await
        .unwrap();
    assert!(!fake.calls().contains(&"reply to m0030".to_owned()));
    {
        let posts = fake.chatsvc_posts.lock().unwrap();
        assert_eq!(posts.len(), 1);
        assert_eq!(posts[0].0, format!("{CHANNEL};messageid=m0030"));
        assert_eq!(posts[0].3["isSharedInMain"], true);
    }
    assert!(
        engine
            .store()
            .shared_reply_ids(CHANNEL)
            .unwrap()
            .contains(&sent.message_id)
    );

    // What chatsvc cannot write for a channel is refused: Graph would drop the flag.
    let picture = HostedImage {
        content_type: "image/png".into(),
        bytes: Arc::new(vec![9]),
    };
    let with_picture = MessageExtras {
        images: vec![picture],
        ..shared.clone()
    };
    let squad = [MentionInput::team("team-1", "Squad")];
    let refused = [
        engine
            .reply_to_with_extras(CHANNEL, "m0030", "<p>look</p>", &[], &with_picture)
            .await,
        engine
            .reply_to_with_extras(CHANNEL, "m0030", "@Squad", &squad, &shared)
            .await,
    ];
    for result in refused {
        assert!(matches!(result, Err(Error::Unsupported(_))), "{result:?}");
    }
    assert!(!fake.calls().contains(&"reply to m0030".to_owned()));
    assert_eq!(
        fake.chatsvc_posts.lock().unwrap().len(),
        1,
        "nothing else was sent"
    );
}

#[tokio::test]
async fn a_picture_in_a_reply_to_thread_and_channel_is_refused_not_sent_for_the_thread_alone() {
    let fake = Arc::new(Fake::default());
    let engine = channel_engine(&fake).await;
    engine.fetch_newer(CHANNEL).await.unwrap();
    let extras = MessageExtras {
        share_in_main: true,
        images: vec![HostedImage {
            content_type: "image/png".into(),
            bytes: Arc::new(vec![9]),
        }],
        ..Default::default()
    };
    let sent = engine
        .send_message_with_extras(CHANNEL, "<p>look</p>", Some("m0030"), &[], &extras)
        .await;
    assert!(matches!(sent, Err(Error::Unsupported(_))), "{sent:?}");
    assert!(fake.chatsvc_posts.lock().unwrap().is_empty());
    assert!(!fake.calls().contains(&"reply to m0030".to_owned()));
}

#[tokio::test]
async fn a_first_voice_message_makes_the_chat_before_the_upload() {
    let fake = Arc::new(Fake::default());
    let engine = engine_with(&fake, small_pages());
    let old = engine.create_one_on_one("user-ada").await.unwrap();
    let new = format!("19:{ME}_user-ada@unq.gbl.spaces");
    *fake.created_one_on_one_id.lock().unwrap() = Some(new.clone());
    let sent = engine.send_voice_note(&old, &[1, 2], 4).await.unwrap();
    assert_eq!(sent.conversation_id, new);
    assert!(fake.calls().ends_with(&[
        format!("ams voice {new} voice_message.m4a 2"),
        format!("chatsvc post {new}"),
    ]));
    let cards = fake.chatsvc_posts.lock().unwrap()[0].3["cards"].clone();
    assert!(cards.as_str().unwrap().contains("PT4S"), "{cards}");
    assert_eq!(engine.open_conversation(&new).unwrap().len(), 1);
}

#[tokio::test]
async fn a_first_video_clip_makes_the_chat_before_the_upload() {
    let fake = Arc::new(Fake::default());
    let engine = engine_with(&fake, small_pages());
    let old = engine.create_one_on_one("user-ada").await.unwrap();
    let new = format!("19:{ME}_user-ada@unq.gbl.spaces");
    *fake.created_one_on_one_id.lock().unwrap() = Some(new.clone());
    let clip = teams_core::ClipUpload {
        video: vec![1, 2, 3],
        thumbnail: vec![4],
        language: "en-us".to_owned(),
    };
    let uploaded = engine.upload_clip(&old, &clip).await.unwrap();
    assert_eq!(uploaded.conversation_id, new);
    assert!(uploaded.thumbnail_url.ends_with("/views/thumbnail"));
    assert!(fake.calls().ends_with(&[format!("ams clip {new} 3")]));
    assert!(fake.chatsvc_posts.lock().unwrap().is_empty());
}

#[tokio::test]
async fn unknown_one_on_one_sends_and_caches_under_the_canonical_id() {
    let old = format!("19:{ME}_user-ada@unq.gbl.spaces");
    let new = format!("19:user-ada_{ME}@unq.gbl.spaces");
    let fake = Arc::new(Fake::default());
    *fake.created_one_on_one_id.lock().unwrap() = Some(new.clone());
    let engine = engine_with(&fake, small_pages());
    let mut events = engine.subscribe();
    let sent = engine.send_message(&old, "hello", None).await.unwrap();
    assert_eq!(sent.conversation_id, new);
    assert!(fake.calls().ends_with(&[
        format!("POST {}", chatsvc::members::threads_url("emea")),
        format!("chatsvc post {new}"),
    ]));
    assert_eq!(fake.chatsvc_posts.lock().unwrap()[0].0, new);
    assert_eq!(engine.open_conversation(&new).unwrap().len(), 1);
    assert_eq!(
        events.try_recv().unwrap(),
        CoreEvent::ChatRekeyed {
            old_id: old,
            new_id: new,
            kept_target_draft: false,
        }
    );
}

#[tokio::test]
async fn outbox_retry_uses_the_rekeyed_id_even_after_a_failed_send() {
    let old = format!("19:user-ada_{ME}@unq.gbl.spaces");
    let new = format!("19:{ME}_user-ada@unq.gbl.spaces");
    let fake = Arc::new(Fake::default());
    *fake.created_one_on_one_id.lock().unwrap() = Some(new.clone());
    let engine = engine_with(&fake, small_pages());
    engine
        .store()
        .put_outbox(&store::OutboxRecord {
            id: "queued".into(),
            conversation_id: old.clone(),
            target: store::OutboxTarget::Flat,
            thread_root_id: None,
            payload: "{}".into(),
            images: Vec::new(),
            state: store::OutboxState::Sending,
            last_error: None,
            created_at: base(),
        })
        .unwrap();

    let error = engine.fetch_newer(&old).await.unwrap_err();
    let chat = engine.recover_one_on_one(&old, error).await.unwrap();
    assert_eq!(chat.conversation_id, new);
    engine.fetch_newer(&new).await.unwrap();
    *fake.next_post_error.lock().unwrap() = Some(Error::Unsupported("refused"));
    assert!(matches!(
        engine.send_message(&new, "hello", None).await,
        Err(Error::Unsupported("refused"))
    ));
    let retry_id = engine
        .store()
        .outbox_conversation("queued")
        .unwrap()
        .unwrap();
    assert_eq!(retry_id, new);
    engine.send_message(&retry_id, "hello", None).await.unwrap();
    assert_eq!(fake.chatsvc_posts.lock().unwrap()[0].0, new);
    assert_eq!(
        fake.calls()
            .iter()
            .filter(|call| call.starts_with("POST "))
            .count(),
        1
    );
}

#[tokio::test]
async fn an_invalid_message_does_not_provision_an_unknown_one_on_one() {
    let fake = Arc::new(Fake::default());
    let engine = engine_with(&fake, small_pages());
    let id = format!("19:user-ada_{ME}@unq.gbl.spaces");
    let result = engine
        .send_message_with_mentions(&id, "@Squad", None, &[MentionInput::team("t", "Squad")])
        .await;
    assert!(matches!(result, Err(Error::Unsupported(_))));
    assert!(fake.calls().is_empty());
}

#[tokio::test]
async fn recovery_never_provisions_a_group_self_chat_or_unrelated_pair() {
    let fake = Arc::new(Fake::default());
    let engine = chat_engine(&fake, small_pages()).await;
    for id in [
        CHAT,
        &format!("19:{ME}_{ME}@unq.gbl.spaces"),
        "19:ann_bob@unq.gbl.spaces",
    ] {
        assert!(matches!(
            engine.recover_one_on_one(id, Error::UnknownConversation(id.into())).await,
            Err(Error::UnknownConversation(unknown)) if unknown == id
        ));
    }
    assert!(!fake.calls().iter().any(|call| call.starts_with("POST ")));
}

#[tokio::test]
async fn messages_are_published_while_link_previews_are_pending() {
    let fake = Arc::new(Fake::default());
    let engine = chat_engine(&fake, small_pages()).await;
    let gate = Arc::new(tokio::sync::Notify::new());
    *fake.link_page_gate.lock().unwrap() = Some(gate.clone());
    let preview =
        r#"[{"url":"https://example.com/","preview":{"title":"Example"},"previewenabled":true}]"#;
    *fake.link_pages.lock().unwrap() = vec![chatsvc::MessageLinks {
        message_id: "m0001".into(),
        links_json: preview.into(),
    }];
    fake.set_chat_messages(vec![message(
        1,
        1,
        r#"<p><a href="https://example.com/">a link</a></p>"#,
    )]);
    let mut events = engine.subscribe();
    let fetch = engine.fetch_newer(CHAT);
    tokio::pin!(fetch);

    let mut context = std::task::Context::from_waker(std::task::Waker::noop());
    assert!(std::future::Future::poll(fetch.as_mut(), &mut context).is_pending());
    assert_eq!(fake.link_page_calls.lock().unwrap().len(), 1);
    assert_eq!(
        events.try_recv().unwrap(),
        CoreEvent::MessagesChanged {
            conversation_id: CHAT.to_owned(),
        }
    );
    assert_eq!(
        engine.open_conversation(CHAT).unwrap()[0].message_id,
        "m0001"
    );

    gate.notify_one();
    let delta = fetch.await.unwrap();
    assert_eq!(delta.added[0].links_json, preview);
    assert!(
        std::iter::from_fn(|| events.try_recv().ok()).any(|event| matches!(
            event,
            CoreEvent::MessagesChanged { conversation_id } if conversation_id == CHAT
        ))
    );
}

#[tokio::test]
async fn a_deleted_message_shows_deleted_while_teams_still_serves_it() {
    let fake = Arc::new(Fake::default());
    let engine = chat_engine(&fake, small_pages()).await;
    fake.set_chat_messages(vec![message(1, 1, "<p>oops</p>")]);
    engine.fetch_newer(CHAT).await.unwrap();
    let mut events = engine.subscribe();
    engine.soft_delete_confirmed(CHAT, "m0001").await.unwrap();
    let stored = engine
        .store()
        .messages_by_id(CHAT, &["m0001".to_owned()])
        .unwrap()
        .remove("m0001")
        .unwrap();
    assert!(stored.deleted);
    assert!(stored.body_html.is_empty());
    let events: Vec<_> = std::iter::from_fn(|| events.try_recv().ok()).collect();
    assert!(events.contains(&CoreEvent::SidebarChanged), "{events:?}");
    assert!(events.into_iter().any(|event| matches!(
        event,
        CoreEvent::MessagesChanged { conversation_id } if conversation_id == CHAT
    )));
}

#[tokio::test]
async fn system_messages_are_not_cached() {
    let fake = Arc::new(Fake::default());
    let system: Message = serde_json::from_value(json!({
        "id": "sys", "messageType": "systemEventMessage",
        "createdDateTime": (base() + Duration::minutes(50)).to_rfc3339(),
        "body": {"contentType": "html", "content": "<systemEventMessage/>"}
    }))
    .unwrap();
    fake.set_chat_messages(vec![message(1, 1, "<p>a</p>"), system]);
    let engine = chat_engine(&fake, small_pages()).await;
    let delta = engine.fetch_newer(CHAT).await.unwrap();
    assert_eq!(delta.added.len(), 1);
}
#[tokio::test]
async fn deleted_and_text_messages_are_normalised() {
    let fake = Arc::new(Fake::default());
    let deleted: Message = serde_json::from_value(json!({
        "id": "gone", "messageType": "message",
        "createdDateTime": (base() + Duration::minutes(1)).to_rfc3339(),
        "deletedDateTime": (base() + Duration::minutes(2)).to_rfc3339(),
        "body": {"contentType": "html", "content": "<p>secret</p>"}
    }))
    .unwrap();
    let text: Message = serde_json::from_value(json!({
        "id": "plain", "messageType": "message",
        "createdDateTime": (base() + Duration::minutes(3)).to_rfc3339(),
        "from": {"application": {"id": "bot", "displayName": "Build Bot"}},
        "body": {"contentType": "text", "content": " a < b\nnext "}
    }))
    .unwrap();
    fake.set_chat_messages(vec![deleted, text]);
    let engine = chat_engine(&fake, small_pages()).await;
    engine.fetch_newer(CHAT).await.unwrap();
    let cached = engine.open_conversation(CHAT).unwrap();
    assert!(cached[0].deleted);
    assert_eq!(cached[0].body_html, "");
    assert_eq!(cached[1].body_html, "a &lt; b<br>next");
    assert_eq!(cached[1].sender_name.as_deref(), Some("Build Bot"));
    assert_eq!(cached[1].sender_id, None);
}
#[tokio::test]
async fn send_message_converts_markdown_and_caches_the_answer() {
    let fake = Arc::new(Fake::default());
    fake.set_chat_messages(numbered(3));
    let engine = chat_engine(&fake, small_pages()).await;
    engine.fetch_newer(CHAT).await.unwrap();
    let mut events = engine.subscribe();

    let record = engine
        .send_message(CHAT, "hi **there** <x>", None)
        .await
        .unwrap();
    assert_eq!(
        fake.chatsvc_posts.lock().unwrap()[0].1,
        "<p>hi <b>there</b> &lt;x&gt;</p>"
    );
    assert_eq!(record.message_id, "1727203440000");
    assert_eq!(engine.store().message_count(CHAT).unwrap(), 4);
    assert_eq!(
        events.try_recv().unwrap(),
        CoreEvent::MessagesChanged {
            conversation_id: CHAT.to_owned()
        }
    );
}
#[tokio::test]
async fn sending_before_a_chat_caught_up_keeps_the_missed_messages() {
    let fake = Arc::new(Fake::default());
    fake.set_chat_messages(numbered(3));
    let engine = chat_engine(&fake, small_pages()).await;
    engine.fetch_newer(CHAT).await.unwrap();

    fake.set_chat_messages(numbered(38));
    *fake.sent_at.lock().unwrap() = Some(base() + Duration::days(1));
    engine.send_message(CHAT, "hi", None).await.unwrap();
    engine.fetch_newer(CHAT).await.unwrap();
    while !engine.load_older(CHAT).await.unwrap().is_empty() {}
    assert_eq!(engine.store().message_count(CHAT).unwrap(), 39);
}
#[tokio::test]
async fn unknown_chat_is_fetched_stored_and_resolves() {
    let fake = Arc::new(Fake::default());
    let meeting_chat = "19:meeting_abc@thread.v2";
    *fake.fetchable_chats.lock().unwrap() =
        vec![chat(meeting_chat, Some("Standup"), 5, 5, ME, false)];
    fake.set_chat_messages(vec![message(1, 1, "<p>hello</p>")]);
    let engine = engine_with(&fake, SyncConfig::default());
    let delta = engine.fetch_newer(meeting_chat).await.unwrap();
    assert_eq!(delta.added.len(), 1);
    engine.fetch_newer(meeting_chat).await.unwrap();
    assert_eq!(*fake.single_chat_calls.lock().unwrap(), 1);
    engine.send_message(meeting_chat, "hi", None).await.unwrap();
}
#[tokio::test]
async fn unknown_chat_missing_remotely_stays_an_error() {
    let fake = Arc::new(Fake::default());
    let engine = engine_with(&fake, SyncConfig::default());
    assert!(matches!(
        engine.fetch_newer("19:meeting_gone@thread.v2").await,
        Err(Error::UnknownConversation(_))
    ));
    assert!(matches!(
        engine
            .send_message("19:meeting_gone@thread.v2", "hi", None)
            .await,
        Err(Error::UnknownConversation(_))
    ));
}
#[tokio::test]
async fn unknown_conversation_is_an_error() {
    let fake = Arc::new(Fake::default());
    let engine = engine_with(&fake, SyncConfig::default());
    assert!(matches!(
        engine.fetch_newer("nope").await,
        Err(Error::UnknownConversation(_))
    ));
}
#[tokio::test]
async fn the_notes_chat_takes_every_write_without_a_graph_chat_lookup() {
    let fake = Arc::new(Fake::default());
    let engine = chat_engine(&fake, small_pages()).await;
    let extras = MessageExtras {
        new_file_count: 0,
        placed_pictures: Vec::new(),
        removed_files: Vec::new(),
        cards: Vec::new(),
        kept: Vec::new(),
        images: vec![HostedImage {
            content_type: "image/png".into(),
            bytes: Arc::new(vec![9]),
        }],
        files: Vec::new(),
        importance: None,
        links_json: None,
        share_in_main: false,
        limit_replies: false,
        cross_post_channels: Vec::new(),
        client_message_id: None,
    };

    let sent = engine
        .send_message_with_extras(NOTES_CHAT_ID, "note to self", None, &[], &extras)
        .await
        .unwrap();
    let mut sent_note = message(9000, 500, "<p>note to self</p>");
    sent_note.id = sent.message_id.clone();
    fake.set_chat_messages(vec![sent_note]);
    engine
        .reply_to_with_extras(
            NOTES_CHAT_ID,
            &sent.message_id,
            "again",
            &[],
            &MessageExtras::default(),
        )
        .await
        .unwrap();
    engine
        .edit_message_html(NOTES_CHAT_ID, &sent.message_id, "edited", &[])
        .await
        .unwrap();
    engine
        .set_reaction(NOTES_CHAT_ID, &sent.message_id, "\u{1f44d}")
        .await
        .unwrap();
    engine
        .unset_reaction(NOTES_CHAT_ID, &sent.message_id, "\u{1f44d}")
        .await
        .unwrap();
    engine
        .upload_attachment(NOTES_CHAT_ID, "plan.txt", b"plan", |_| {})
        .await
        .unwrap();
    engine
        .soft_delete_message(NOTES_CHAT_ID, &sent.message_id)
        .await
        .unwrap();

    assert_eq!(*fake.single_chat_calls.lock().unwrap(), 0);
    assert!(
        fake.chatsvc_posts.lock().unwrap()[0]
            .1
            .starts_with("note to self")
    );
    let calls = fake.calls();
    for expected in [
        "chatsvc post 48:notes",
        "set_reaction 1727203440000 \u{1f44d}",
        "unset_reaction 1727203440000 \u{1f44d}",
        "upload chat-files plan.txt 4",
        "soft_delete user-me 1727203440000",
    ] {
        assert!(
            calls.iter().any(|call| call == expected),
            "{expected} in {calls:?}"
        );
    }
    let edit = calls
        .iter()
        .find(|call| call.starts_with("edit 1727203440000 "))
        .unwrap_or_else(|| panic!("edit call in {calls:?}"));
    assert!(edit.contains("<blockquote"), "{edit}");
    assert!(edit.ends_with("edited"), "{edit}");
    assert!(
        calls
            .iter()
            .any(|call| call.starts_with("share ") && call.ends_with(' ')),
        "{calls:?}"
    );
}
#[tokio::test]
async fn refresh_message_upserts_an_edit_older_than_the_newest_cached() {
    let fake = Arc::new(Fake::default());
    fake.set_chat_messages(numbered(5));
    let engine = chat_engine(&fake, small_pages()).await;
    engine.fetch_newer(CHAT).await.unwrap();
    let mut events = engine.subscribe();

    let mut changed = numbered(5);
    changed[1] = message(2, 2, "<p>old but edited</p>");
    fake.set_chat_messages(changed);
    let record = engine
        .refresh_message(CHAT, "m0002")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(record.body_html, "<p>old but edited</p>");
    assert_eq!(
        engine.open_conversation(CHAT).unwrap()[1].body_html,
        "<p>old but edited</p>"
    );
    assert_eq!(
        events.try_recv().unwrap(),
        CoreEvent::MessagesChanged {
            conversation_id: CHAT.to_owned()
        }
    );

    assert!(engine.refresh_message(CHAT, "m0999").await.is_err());
}
#[tokio::test]
async fn missing_messages_are_loaded_or_named_as_an_error() {
    let fake = Arc::new(Fake::default());
    let engine = chat_engine(&fake, small_pages()).await;
    fake.set_chat_messages(vec![message(1, 1, "<p>question</p>")]);
    let wanted = ["m0001".to_owned()];
    engine.load_missing_messages(CHAT, &wanted).await.unwrap();
    let store = engine.store();
    assert!(
        store
            .messages_by_id(CHAT, &wanted)
            .unwrap()
            .contains_key("m0001")
    );
    fake.set_chat_messages(Vec::new());
    engine.load_missing_messages(CHAT, &wanted).await.unwrap();
    let unknown = ["m0999".to_owned()];
    assert!(engine.load_missing_messages(CHAT, &unknown).await.is_err());
}

#[tokio::test]
async fn refresh_message_marks_a_message_it_stores_first_as_late() {
    let fake = Arc::new(Fake::default());
    fake.set_chat_messages(numbered(3));
    let engine = chat_engine(&fake, small_pages()).await;
    engine.fetch_newer(CHAT).await.unwrap();
    let mut reacted = message(4, 4, "<p>PR link</p>");
    reacted.reactions = serde_json::from_value(json!([
        {"reactionType": "like", "user": {"user": {"id": ME}}}
    ]))
    .unwrap();
    fake.chat_messages.lock().unwrap().push(reacted);
    let mut events = engine.subscribe();

    engine.refresh_message(CHAT, "m0004").await.unwrap();
    assert_eq!(
        events.try_recv().unwrap(),
        CoreEvent::MessagesStoredLate {
            conversation_id: CHAT.to_owned(),
            message_ids: vec!["m0004".to_owned()],
        }
    );
    assert_eq!(
        events.try_recv().unwrap(),
        CoreEvent::MessagesChanged {
            conversation_id: CHAT.to_owned()
        }
    );

    engine.refresh_message(CHAT, "m0004").await.unwrap();
    while let Ok(event) = events.try_recv() {
        assert!(!matches!(event, CoreEvent::MessagesStoredLate { .. }));
    }
}
#[tokio::test]
async fn fetch_until_cached_retries_while_graph_lags_behind_the_push() {
    let fake = Arc::new(Fake::default());
    fake.set_chat_messages(numbered(3));
    let engine = chat_engine(&fake, small_pages()).await;
    engine.fetch_newer(CHAT).await.unwrap();
    let calls_before = *fake.chat_calls.lock().unwrap();
    *fake.lagging_message.lock().unwrap() = Some((calls_before + 2, message(4, 4, "<p>neu</p>")));
    let delays = [std::time::Duration::ZERO; 3];

    assert!(engine.fetch_newer(CHAT).await.unwrap().added.is_empty());
    let delta = engine
        .fetch_until_cached(CHAT, "m0004", &delays)
        .await
        .unwrap();
    assert_eq!(delta.added.len(), 1);
    assert_eq!(delta.added[0].message_id, "m0004");
    assert_eq!(*fake.chat_calls.lock().unwrap(), calls_before + 2);

    let delta = engine
        .fetch_until_cached(CHAT, "m0004", &delays)
        .await
        .unwrap();
    assert!(delta.is_empty());
    assert_eq!(*fake.chat_calls.lock().unwrap(), calls_before + 2);
}
#[tokio::test]
async fn fetch_until_cached_gives_up_after_the_last_delay() {
    let fake = Arc::new(Fake::default());
    fake.set_chat_messages(numbered(3));
    let engine = chat_engine(&fake, small_pages()).await;
    engine.fetch_newer(CHAT).await.unwrap();
    let calls_before = *fake.chat_calls.lock().unwrap();

    let delta = engine
        .fetch_until_cached(CHAT, "m0099", &[std::time::Duration::ZERO; 3])
        .await
        .unwrap();
    assert!(delta.is_empty());
    assert_eq!(*fake.chat_calls.lock().unwrap(), calls_before + 3);
}
#[tokio::test]
async fn send_typing_addresses_chats_channels_and_threads() {
    let chat_fake = Arc::new(Fake::default());
    let chat_engine = chat_engine(&chat_fake, small_pages()).await;
    chat_engine.send_typing(CHAT, None).await.unwrap();
    assert!(
        chat_engine
            .send_typing("19:unknown@thread.v2", None)
            .await
            .is_err()
    );
    assert_eq!(chat_fake.calls(), [format!("typing {CHAT}")]);

    let channel_fake = Arc::new(Fake::default());
    let channel_engine = channel_engine(&channel_fake).await;
    channel_engine.send_typing(CHANNEL, None).await.unwrap();
    channel_engine
        .send_typing(CHANNEL, Some("m0042"))
        .await
        .unwrap();
    assert_eq!(
        channel_fake.calls(),
        [
            format!("typing {CHANNEL}"),
            format!("typing {CHANNEL};messageid=m0042"),
        ]
    );
}
#[tokio::test]
async fn chat_actions_call_the_remote_with_the_right_ids() {
    let fake = Arc::new(Fake::default());
    fake.set_chat_messages(numbered(3));
    let engine = chat_engine(&fake, small_pages()).await;
    engine.fetch_newer(CHAT).await.unwrap();

    engine.mark_read(CHAT).await.unwrap();
    engine.set_reaction(CHAT, "m0001", "like").await.unwrap();
    engine.unset_reaction(CHAT, "m0001", "like").await.unwrap();
    engine
        .edit_message(CHAT, "m0002", "new **text**")
        .await
        .unwrap();
    engine.soft_delete_message(CHAT, "m0003").await.unwrap();
    engine
        .undo_soft_delete_message(CHAT, "m0003")
        .await
        .unwrap();
    let calls = fake.calls();
    assert!(calls[0].starts_with(&format!("read horizon {CHAT} ")));
    assert!(calls.contains(&"set_reaction m0001 like".to_owned()));
    assert!(calls.contains(&"unset_reaction m0001 like".to_owned()));
    assert!(calls.contains(&"edit m0002 <p>new <b>text</b></p>".to_owned()));
    assert!(calls.contains(&format!("soft_delete {ME} m0003")));
    assert!(calls.contains(&format!("undo_soft_delete {ME} m0003")));
    assert!(!engine.sidebar().unwrap().chats[0].unread);
}
#[tokio::test]
async fn local_search_finds_cached_messages_and_titles() {
    let fake = Arc::new(Fake::default());
    fake.set_chat_messages(vec![
        message(1, 1, "<p>quarterly <b>budget</b> review</p>"),
        message(2, 2, "<p>lunch?</p>"),
    ]);
    let engine = chat_engine(&fake, small_pages()).await;
    engine.fetch_newer(CHAT).await.unwrap();
    let hits = engine.search_messages("budg", 10).unwrap();
    assert_eq!(hits.len(), 1);
    assert_eq!(
        (
            hits[0].conversation_id.as_str(),
            hits[0].message_id.as_str()
        ),
        (CHAT, "m0001")
    );
    assert!(hits[0].snippet.contains("\u{1}budget\u{2}"));
    assert_eq!(
        engine.search_messages_in(CHAT, "lunch", 10).unwrap().len(),
        1
    );
    assert!(
        engine
            .search_messages_in("other", "lunch", 10)
            .unwrap()
            .is_empty()
    );
    assert_eq!(
        engine.search_conversations("plann", 10).unwrap()[0].conversation_id,
        CHAT
    );
}
#[tokio::test]
async fn a_saved_change_is_no_failure_when_reading_it_again_fails() {
    let fake = Arc::new(Fake::default());
    fake.set_chat_messages(numbered(2));
    let engine = chat_engine(&fake, small_pages()).await;
    engine.fetch_newer(CHAT).await.unwrap();
    fake.set_chat_messages(Vec::new());
    assert!(engine.refresh_message(CHAT, "m0001").await.is_err());
    engine.edit_message(CHAT, "m0001", "new").await.unwrap();
    engine.set_reaction(CHAT, "m0001", "like").await.unwrap();
    engine.unset_reaction(CHAT, "m0001", "like").await.unwrap();
}

#[tokio::test]
async fn an_edit_adds_a_file_and_a_picture_once() {
    let fake = Arc::new(Fake::default());
    fake.set_chat_messages(numbered(2));
    let engine = chat_engine(&fake, small_pages()).await;
    engine.fetch_newer(CHAT).await.unwrap();
    let file = graph::FileReference {
        attachment_id: "f1".into(),
        content_url: "https://files.example/plan.pdf".into(),
        name: "plan.pdf".into(),
    };
    let added = MessageExtras {
        files: vec![file],
        images: vec![graph::HostedImage {
            content_type: "image/png".into(),
            bytes: Arc::new(vec![1]),
        }],
        importance: Some("high"),
        ..MessageExtras::default()
    };
    // The app shows the file in the cached message before Teams answers.
    let mut cached = engine.store().messages(CHAT, None, 10).unwrap();
    let mut cached = cached.remove(0);
    let message_id = cached.message_id.clone();
    teams_core::add_files(&mut cached, &added.files);
    assert_eq!(teams_core::files(&cached).len(), 1);
    engine.store().upsert_messages(&[cached]).unwrap();
    let html = "<p>new</p><img src=\"../hostedContents/1/$value\">";
    engine
        .edit_post_with(CHAT, &message_id, html, &[], None, &added)
        .await
        .unwrap();
    let sent = fake.extras_sent.lock().unwrap().last().unwrap().clone();
    assert_eq!(sent.files.len(), 1);
    assert_eq!(sent.new_files(), &added.files[..]);
    assert_eq!(sent.importance, Some("high"));
    let edit = fake
        .calls()
        .into_iter()
        .find(|call| call.starts_with("edit "));
    let edit = edit.unwrap();
    assert!(!edit.contains("hostedContents"), "{edit}");
    assert_eq!(edit.matches("<img").count(), 1);
}
#[tokio::test]
async fn an_edit_takes_a_file_out_of_the_message() {
    let fake = Arc::new(Fake::default());
    fake.set_chat_messages(numbered(2));
    let engine = chat_engine(&fake, small_pages()).await;
    engine.fetch_newer(CHAT).await.unwrap();
    let files = ["f1", "f2"].map(|id| graph::FileReference {
        attachment_id: id.into(),
        content_url: format!("https://files.example/{id}.pdf"),
        name: format!("{id}.pdf"),
    });
    let mut cached = engine.store().messages(CHAT, None, 10).unwrap().remove(0);
    let message_id = cached.message_id.clone();
    teams_core::add_files(&mut cached, &files);
    engine.store().upsert_messages(&[cached.clone()]).unwrap();
    let added = MessageExtras {
        removed_files: vec!["f1".into()],
        ..MessageExtras::default()
    };
    engine
        .edit_post_with(CHAT, &message_id, "<p>new</p>", &[], None, &added)
        .await
        .unwrap();
    let sent = fake.extras_sent.lock().unwrap().last().unwrap().clone();
    assert_eq!(sent.files, [files[1].clone()]);
    assert_eq!(sent.removed_files, ["f1"]);
    assert!(sent.new_files().is_empty());
    teams_core::remove_files(&mut cached, &added.removed_files);
    let left: Vec<_> = teams_core::files(&cached)
        .into_iter()
        .map(|file| file.name)
        .collect();
    assert_eq!(left, ["f2.pdf"]);
}
#[tokio::test]
async fn an_edit_leaves_the_pictures_its_text_places_alone() {
    let fake = Arc::new(Fake::default());
    fake.set_chat_messages(numbered(2));
    let engine = chat_engine(&fake, small_pages()).await;
    engine.fetch_newer(CHAT).await.unwrap();
    let mut cached = engine.store().messages(CHAT, None, 10).unwrap().remove(0);
    let message_id = cached.message_id.clone();
    cached.body_html = r#"<p><img src="https://pictures.example/a"></p><p><img src="https://pictures.example/b"></p>"#.into();
    engine.store().upsert_messages(&[cached]).unwrap();
    let added = MessageExtras {
        placed_pictures: vec![
            "https://pictures.example/a".into(),
            "https://pictures.example/b".into(),
        ],
        ..MessageExtras::default()
    };
    engine
        .edit_post_with(
            CHAT,
            &message_id,
            r#"<p>one</p><p><img src="https://pictures.example/b"></p><p>two</p>"#,
            &[],
            None,
            &added,
        )
        .await
        .unwrap();
    let calls = fake.calls();
    let edit = calls.iter().find(|call| call.starts_with("edit ")).unwrap();
    assert!(!edit.contains("pictures.example/a"), "{edit}");
    assert_eq!(edit.matches("pictures.example/b").count(), 1, "{edit}");
    assert!(
        edit.contains(r#"one</p><p><img src="https://pictures.example/b"></p><p>two"#),
        "{edit}"
    );
}
#[tokio::test]
async fn editing_a_reply_keeps_its_reference_before_and_after_sync() {
    let fake = Arc::new(Fake::default());
    fake.set_chat_messages(numbered(2));
    let engine = chat_engine(&fake, small_pages()).await;
    engine.fetch_newer(CHAT).await.unwrap();
    let sent = engine.reply_to(CHAT, "m0001", "answer").await.unwrap();
    let mut synced = message(2, 2, r#"<attachment id="m0001"></attachment>answer"#);
    synced.attachments = serde_json::from_value(json!([{
        "id":"m0001", "contentType":"messageReference",
        "content":json!({"messageId":"m0001","messagePreview":"n1","messageSender":{"user":{"id":"user-ada","displayName":"Ada Example"}}}).to_string()
    }])).unwrap();
    let mut fresh = message(3, 3, &sent.body_html);
    fresh.id = sent.message_id.clone();
    fake.set_chat_messages(vec![synced, fresh]);
    engine.refresh_message(CHAT, "m0002").await.unwrap();
    for id in [&sent.message_id[..], "m0002"] {
        engine.edit_message(CHAT, id, "changed").await.unwrap();
        let edits = fake.extras_sent.lock().unwrap();
        let kept = &edits.last().unwrap().kept;
        let calls = fake.calls();
        let body = calls
            .iter()
            .find_map(|call| call.strip_prefix(&format!("edit {id} ")))
            .unwrap();
        let (html, quoted) = teams_core::chatsvc_kept_html(kept, body, "8:orgid:");
        assert_eq!(html.matches("<blockquote").count(), 1);
        assert!(html.contains(r#"itemprop="preview">n1</p>"#));
        assert!(!html.contains("<attachment"));
        assert!(html.ends_with("<p>changed</p>"));
        let quoted: serde_json::Value = serde_json::from_str(&quoted.unwrap()).unwrap();
        assert_eq!(quoted[0]["messageId"], "m0001");
        assert_eq!(quoted[0]["sender"], "8:orgid:user-ada");
    }
}

#[tokio::test]
async fn chat_reply_quotes_and_channel_reply_uses_the_thread_root() {
    let fake = Arc::new(Fake::default());
    fake.set_chat_messages(numbered(2));
    let engine = chat_engine(&fake, small_pages()).await;
    engine.fetch_newer(CHAT).await.unwrap();
    let sent = engine
        .reply_to(CHAT, "m0001", "answer **bold**")
        .await
        .unwrap();
    assert_eq!(sent.message_id, "1727203440000");
    assert!(fake.calls().contains(&format!("chatsvc post {CHAT}")));
    assert!(
        !fake
            .calls()
            .iter()
            .any(|call| call.starts_with("quote_reply"))
    );

    let channel_fake = Arc::new(Fake::default());
    let channel = channel_engine(&channel_fake).await;
    channel.fetch_newer(CHANNEL).await.unwrap();
    channel.reply_to(CHANNEL, "m0030", "hi").await.unwrap();
    assert!(
        channel_fake
            .calls()
            .contains(&format!("chatsvc post {CHANNEL};messageid=m0030"))
    );
    assert!(engine.reply_to("unknown", "m1", "x").await.is_err());
}
#[tokio::test]
async fn one_message_quotes_several_others_in_order() {
    let fake = Arc::new(Fake::default());
    fake.set_chat_messages(numbered(3));
    let engine = chat_engine(&fake, small_pages()).await;
    engine.fetch_newer(CHAT).await.unwrap();
    engine
        .reply_in_thread_with_extras(
            CHAT,
            &["m0002", "m0001"],
            None,
            "<p>both</p>",
            &[],
            &MessageExtras::default(),
        )
        .await
        .unwrap();
    let (_, html, _, properties) = fake.chatsvc_posts.lock().unwrap()[0].clone();
    assert_eq!(html.matches("<blockquote").count(), 2);
    assert!(html.find("m0002") < html.find("m0001"));
    assert!(html.ends_with("</blockquote><p>both</p>"));
    let quoted: serde_json::Value =
        serde_json::from_str(properties["qtdMsgs"].as_str().unwrap()).unwrap();
    assert_eq!(quoted[0]["messageId"], "m0002");
    assert_eq!(quoted[1]["messageId"], "m0001");
}

#[tokio::test]
async fn a_channel_edit_keeps_a_picture_read_through_graph_as_its_teams_image() {
    use base64::Engine as _;

    let fake = Arc::new(Fake::default());
    let engine = channel_engine(&fake).await;
    engine.fetch_newer(CHANNEL).await.unwrap();
    let ams = "https://eu-api.asm.skype.com/v1/objects/0-neu-d5-abc/views/imgpsh_fullsize";
    let id = base64::engine::general_purpose::STANDARD.encode(format!("id=x,type=1,url={ams}"));
    let picture = format!(
        "<img src=\"https://graph.microsoft.com/v1.0/teams/team-1/channels/c/messages/m0030/hostedContents/{id}/$value\">"
    );
    let mut record = engine
        .store()
        .messages_by_id(CHANNEL, &["m0030".to_owned()])
        .unwrap()
        .remove("m0030")
        .unwrap();
    record.body_html = format!("<p>before</p><p>{picture}</p>");
    engine.store().upsert_messages(&[record]).unwrap();
    engine
        .edit_post_html(CHANNEL, "m0030", "<p>after</p>", &[], None)
        .await
        .unwrap();
    let calls = fake.calls();
    let body = calls
        .iter()
        .find_map(|call| call.strip_prefix("edit "))
        .unwrap();
    assert!(
        body.contains("src=\"https://eu-api.asm.skype.com/v1/objects/0-neu-d5-abc/views/imgo\" itemid=\"0-neu-d5-abc\""),
        "{body}"
    );
    assert!(!body.contains("graph.microsoft.com"), "{body}");
}

#[tokio::test]
async fn a_channel_edit_through_graph_keeps_the_graph_picture_as_it_is() {
    use base64::Engine as _;

    let fake = Arc::new(Fake::default());
    let engine = channel_engine(&fake).await;
    engine.fetch_newer(CHANNEL).await.unwrap();
    let ams = "https://eu-api.asm.skype.com/v1/objects/0-neu-d5-abc/views/imgo";
    let id = base64::engine::general_purpose::STANDARD.encode(format!("id=x,type=1,url={ams}"));
    let link = format!(
        "https://graph.microsoft.com/v1.0/teams/team-1/channels/c/messages/m0030/hostedContents/{id}/$value"
    );
    let picture = format!("<img src=\"{link}\">");
    let mut record = engine
        .store()
        .messages_by_id(CHANNEL, &["m0030".to_owned()])
        .unwrap()
        .remove("m0030")
        .unwrap();
    record.body_html = format!("<p>before</p><p>{picture}</p>");
    engine.store().upsert_messages(&[record]).unwrap();
    // A team mention sends the edit through Graph, which knows its own links.
    engine
        .edit_post_html(
            CHANNEL,
            "m0030",
            "<p>@Squad</p>",
            &[MentionInput::team("team-1", "Squad")],
            None,
        )
        .await
        .unwrap();
    let calls = fake.calls();
    let body = calls
        .iter()
        .find_map(|call| call.strip_prefix("edit "))
        .unwrap();
    assert!(body.contains(&link), "{body}");
    assert!(!body.contains("itemid=\"0-neu-d5-abc\""), "{body}");
}

#[tokio::test]
async fn can_edit_and_delete_need_an_own_live_chat_message() {
    let fake = Arc::new(Fake::default());
    let mut own = message(1, 1, "<p>mine</p>");
    own.from =
        serde_json::from_value(json!({"user": {"id": ME, "displayName": "Me Myself"}})).unwrap();
    fake.set_chat_messages(vec![own, message(2, 2, "<p>theirs</p>")]);
    let engine = chat_engine(&fake, small_pages()).await;
    engine.fetch_newer(CHAT).await.unwrap();
    let records = engine.open_conversation(CHAT).unwrap();
    assert!(engine.can_edit(&records[0]) && engine.can_delete(&records[0]));
    assert!(!engine.can_edit(&records[1]) && !engine.can_delete(&records[1]));
    let mut deleted = records[0].clone();
    deleted.deleted = true;
    assert!(!engine.can_edit(&deleted));
    assert!(teams_core::can_edit(&records[0], ME));
    assert!(!teams_core::can_delete(&deleted, ME));
}
#[tokio::test]
async fn channel_posts_and_replies_can_be_reacted_edited_and_deleted() {
    let fake = Arc::new(Fake::default());
    let engine = channel_engine(&fake).await;
    engine.fetch_newer(CHANNEL).await.unwrap();
    let reply_id = engine
        .open_conversation(CHANNEL)
        .unwrap()
        .into_iter()
        .find(|record| record.reply_to_id.is_some())
        .unwrap()
        .message_id;

    engine.set_reaction(CHANNEL, "m0030", "like").await.unwrap();
    engine
        .unset_reaction(CHANNEL, &reply_id, "like")
        .await
        .unwrap();
    engine
        .edit_message(CHANNEL, &reply_id, "new **text**")
        .await
        .unwrap();
    engine.edit_message(CHANNEL, "m0030", "root").await.unwrap();
    engine
        .soft_delete_message(CHANNEL, &reply_id)
        .await
        .unwrap();
    engine.soft_delete_message(CHANNEL, "m0030").await.unwrap();

    let calls = fake.calls();
    assert!(calls.contains(&"set_reaction channel:-:m0030 like".to_owned()));
    assert!(calls.contains(&format!("unset_reaction channel:m0030:{reply_id} like")));
    assert!(calls.contains(&format!(
        "edit channel:m0030:{reply_id} <p>new <b>text</b></p>"
    )));
    assert!(calls.contains(&"edit channel:-:m0030 <p>root</p>".to_owned()));
    assert!(calls.contains(&format!("soft_delete {ME} channel:m0030:{reply_id}")));
    assert!(calls.contains(&format!("soft_delete {ME} channel:-:m0030")));
    assert!(engine.set_reaction("unknown", "m1", "like").await.is_err());
}
#[tokio::test]
async fn editing_a_post_keeps_or_replaces_its_subject() {
    let fake = Arc::new(Fake::default());
    let engine = channel_engine(&fake).await;
    engine.fetch_newer(CHANNEL).await.unwrap();
    let mut root = engine
        .open_conversation(CHANNEL)
        .unwrap()
        .into_iter()
        .find(|record| record.message_id == "m0030")
        .unwrap();
    root.subject = Some("Release plan".to_owned());
    engine.store().upsert_messages(&[root.clone()]).unwrap();

    engine.edit_message(CHANNEL, "m0030", "body").await.unwrap();
    engine.store().upsert_messages(&[root.clone()]).unwrap();
    engine
        .edit_post_html(CHANNEL, "m0030", "<p>body</p>", &[], Some(" New plan "))
        .await
        .unwrap();
    engine.store().upsert_messages(&[root.clone()]).unwrap();
    engine
        .edit_post_html(CHANNEL, "m0030", "<p>body</p>", &[], Some(""))
        .await
        .unwrap();
    let cleared = engine
        .store()
        .messages_by_id(CHANNEL, &["m0030".to_owned()])
        .unwrap()
        .remove("m0030")
        .unwrap();
    assert_eq!(cleared.subject, None);
    let reply_id = engine
        .open_conversation(CHANNEL)
        .unwrap()
        .into_iter()
        .find(|record| record.reply_to_id.is_some())
        .unwrap()
        .message_id;
    engine
        .edit_post_html(CHANNEL, &reply_id, "<p>body</p>", &[], Some(""))
        .await
        .unwrap();

    assert_eq!(
        *fake.subjects_sent.lock().unwrap(),
        [
            Some("Release plan".to_owned()),
            Some("New plan".to_owned()),
            Some(String::new()),
            None,
        ]
    );
}
#[tokio::test]
async fn channel_messages_of_mine_are_editable_and_deletable() {
    let fake = Arc::new(Fake::default());
    let engine = channel_engine(&fake).await;
    engine.fetch_newer(CHANNEL).await.unwrap();
    let mut record = engine.open_conversation(CHANNEL).unwrap().remove(0);
    assert!(!engine.can_edit(&record));
    record.sender_id = Some(ME.to_owned());
    assert!(engine.can_edit(&record) && engine.can_delete(&record));
}
#[tokio::test]
async fn chat_mentions_become_at_tags_and_a_mentions_array() {
    let fake = Arc::new(Fake::default());
    let engine = chat_engine(&fake, small_pages()).await;
    engine
        .send_message_with_mentions(
            CHAT,
            "hi @Ada Example & co",
            None,
            &[MentionInput::user("user-ada", "Ada Example")],
        )
        .await
        .unwrap();
    let posts = fake.chatsvc_posts.lock().unwrap().clone();
    assert!(posts[0].1.contains("Ada Example</span>"), "{}", posts[0].1);
    assert!(posts[0].1.ends_with(" &amp; co</p>"), "{}", posts[0].1);
    let mentions: serde_json::Value =
        serde_json::from_str(posts[0].3["mentions"].as_str().unwrap()).unwrap();
    assert_eq!(mentions.as_array().unwrap().len(), 1);
    assert_eq!(mentions[0]["mri"], "8:orgid:user-ada");
    assert!(
        engine
            .send_message_with_mentions(CHAT, "@Squad", None, &[MentionInput::team("t", "Squad")])
            .await
            .is_err()
    );
}
#[tokio::test]
async fn channel_mentions_cover_users_channel_and_team_on_post_reply_and_edit() {
    let fake = Arc::new(Fake::default());
    let engine = channel_engine(&fake).await;
    engine.fetch_newer(CHANNEL).await.unwrap();
    let everyone = [
        MentionInput::user("user-ada", "Ada Example"),
        MentionInput::channel(CHANNEL, "General"),
        MentionInput::team("team-1", "Squad"),
    ];
    let text = "@Ada Example @General @Squad";
    engine
        .post_to_channel_with_mentions(CHANNEL, text, None, &everyone)
        .await
        .unwrap();
    engine
        .reply_to_with_mentions(CHANNEL, "m0030", text, &everyone)
        .await
        .unwrap();
    engine
        .edit_message_with_mentions(CHANNEL, "m0030", text, &everyone)
        .await
        .unwrap();
    for mentions in fake.mentions_sent.lock().unwrap().iter() {
        assert_eq!(mentions.len(), 3);
        assert_eq!(
            mentions
                .iter()
                .map(|mention| mention.id)
                .collect::<Vec<_>>(),
            [0, 1, 2]
        );
        assert!(matches!(mentions[1].target, MentionTarget::Channel { .. }));
        assert!(matches!(mentions[2].target, MentionTarget::Team { .. }));
    }
    assert_eq!(fake.mentions_sent.lock().unwrap().len(), 3);
}
fn candidate_names(candidates: &[MentionCandidate]) -> Vec<&str> {
    candidates
        .iter()
        .map(|candidate| candidate.display_name())
        .collect()
}
#[tokio::test]
async fn a_bot_of_the_chat_is_offered_and_sent_as_a_bot_mention() {
    let fake = Arc::new(Fake::default());
    *fake.apps.lock().unwrap() = vec![
        chat_app("app-tabs", "Adam Tabs", &[]),
        chat_app("app-wiki", "My Ada Wiki", &["bot-1"]),
    ];
    let engine = chat_engine(&fake, small_pages()).await;
    let all = engine.mention_candidates(CHAT, "", 10).await.unwrap();
    assert_eq!(
        candidate_names(&all),
        ["My Ada Wiki", "Ada Example", "Everyone"]
    );
    let better_match_first = engine.mention_candidates(CHAT, "ada", 10).await.unwrap();
    assert_eq!(
        candidate_names(&better_match_first),
        ["Ada Example", "My Ada Wiki", "Everyone"]
    );
    assert_eq!(*fake.app_calls.lock().unwrap(), 1);

    let mention = all[0].to_mention();
    engine
        .send_message_with_mentions(CHAT, "@My Ada Wiki hello", None, &[mention])
        .await
        .unwrap();
    let posts = fake.chatsvc_posts.lock().unwrap().clone();
    let mentions: serde_json::Value =
        serde_json::from_str(posts[0].3["mentions"].as_str().unwrap()).unwrap();
    assert_eq!(mentions[0]["mri"], "28:bot-1");
    assert_eq!(mentions[0]["appId"], "app-wiki");
    assert_eq!(mentions[0]["mentionType"], "bot");
}
#[tokio::test]
async fn a_chat_list_full_of_members_and_apps_does_not_search_the_directory() {
    let fake = Arc::new(Fake::default());
    *fake.apps.lock().unwrap() = vec![chat_app("app-wiki", "My Ada Wiki", &["bot-1"])];
    let engine = chat_engine(&fake, small_pages()).await;
    // Directory hits go between the app and Everyone, so a three-row list has no room for them.
    let full = engine.mention_candidates(CHAT, "ada", 3).await.unwrap();
    assert_eq!(
        candidate_names(&full),
        ["Ada Example", "My Ada Wiki", "Everyone"]
    );
    assert!(!fake.calls().contains(&"search ada".to_owned()));
    // With a row left, the directory is still searched.
    engine.mention_candidates(CHAT, "ada", 4).await.unwrap();
    assert!(fake.calls().contains(&"search ada".to_owned()));
}
#[tokio::test]
async fn the_partner_of_a_bot_chat_is_offered_once_as_a_bot() {
    let fake = Arc::new(Fake::default());
    *fake.apps.lock().unwrap() = vec![chat_app("app-wiki", "Wiki", &["bot-1"])];
    let engine = chat_engine(&fake, small_pages()).await;
    let mut record = engine.store().chat(CHAT).unwrap().unwrap();
    record.kind = "oneOnOne".into();
    record.members = vec![store::MemberRecord {
        user_id: Some("28:bot-1".into()),
        display_name: "Wiki".into(),
    }];
    engine.store().upsert_chats(&[record]).unwrap();
    let found = engine.mention_candidates(CHAT, "wiki", 10).await.unwrap();
    assert_eq!(found.len(), 1);
    assert!(matches!(&found[0], MentionCandidate::Bot { .. }));
}
#[tokio::test]
async fn a_member_without_a_name_takes_it_from_their_messages() {
    let fake = Arc::new(Fake::default());
    fake.set_chat_messages(vec![message(1, 1, "<p>a</p>")]);
    let engine = chat_engine(&fake, small_pages()).await;
    engine.fetch_newer(CHAT).await.unwrap();
    let mut record = engine.store().chat(CHAT).unwrap().unwrap();
    record.kind = "oneOnOne".into();
    record.members = vec![store::MemberRecord {
        user_id: Some("user-ada".into()),
        display_name: graph::UNKNOWN_USER_NAME.into(),
    }];
    engine.store().upsert_chats(&[record]).unwrap();
    let found = engine.mention_candidates(CHAT, "", 10).await.unwrap();
    assert_eq!(candidate_names(&found), ["Ada Example"]);
    let found = engine.mention_candidates(CHAT, "ada", 10).await.unwrap();
    assert_eq!(candidate_names(&found), ["Ada Example"]);
}
#[tokio::test]
async fn an_edit_sends_the_app_id_of_a_bot_mention() {
    let fake = Arc::new(Fake::default());
    *fake.apps.lock().unwrap() = vec![chat_app("app-wiki", "Wiki", &["bot-1"])];
    fake.set_chat_messages(vec![message(1, 1, "<p>a</p>")]);
    let engine = chat_engine(&fake, small_pages()).await;
    engine.fetch_newer(CHAT).await.unwrap();
    let stored_mention = MentionInput::bot("bot-1", None, "Wiki");
    engine
        .edit_message_with_mentions(CHAT, "m0001", "@Wiki hi", &[stored_mention])
        .await
        .unwrap();
    assert_eq!(
        fake.mentions_sent.lock().unwrap()[0][0].target,
        MentionTarget::Bot {
            bot_id: "bot-1".into(),
            app_id: Some("app-wiki".into()),
        }
    );
}
#[tokio::test]
async fn a_slow_or_failed_app_lookup_keeps_people_and_the_known_bots() {
    let fake = Arc::new(Fake::default());
    let engine = chat_engine(&fake, small_pages()).await;
    tokio::time::pause();
    let calls = || *fake.app_calls.lock().unwrap();
    *fake.apps.lock().unwrap() = vec![chat_app("app-wiki", "Wiki", &["bot-1"])];
    *fake.apps_fail.lock().unwrap() = true;
    for _ in 0..2 {
        let people = engine.mention_candidates(CHAT, "", 10).await.unwrap();
        assert_eq!(candidate_names(&people), ["Ada Example", "Everyone"]);
        assert_eq!(calls(), 1, "a failed lookup is not repeated on every key");
    }

    *fake.apps_fail.lock().unwrap() = false;
    tokio::time::advance(std::time::Duration::from_secs(31)).await;
    let with_bot = ["Wiki", "Ada Example", "Everyone"];
    let found = engine.mention_candidates(CHAT, "", 10).await.unwrap();
    assert_eq!(candidate_names(&found), with_bot);

    *fake.apps_delay.lock().unwrap() = std::time::Duration::from_secs(60);
    tokio::time::advance(std::time::Duration::from_secs(301)).await;
    let started = tokio::time::Instant::now();
    let found = engine.mention_candidates(CHAT, "", 10).await.unwrap();
    assert_eq!(candidate_names(&found), with_bot);
    assert_eq!(
        started.elapsed(),
        std::time::Duration::ZERO,
        "a known list shows at once"
    );
    assert_eq!(
        calls(),
        2,
        "the picker itself does not read a known list again"
    );

    engine.refresh_chat_apps(CHAT).await;
    assert_eq!(calls(), 3);
    let found = engine.mention_candidates(CHAT, "", 10).await.unwrap();
    assert_eq!(
        candidate_names(&found),
        with_bot,
        "a slow refresh keeps the list"
    );

    *fake.apps_delay.lock().unwrap() = std::time::Duration::ZERO;
    fake.apps
        .lock()
        .unwrap()
        .push(chat_app("app-notes", "Notes Agent", &["bot-2"]));
    engine.refresh_chat_apps(CHAT).await;
    assert_eq!(calls(), 3, "a failed refresh waits before the next try");
    tokio::time::advance(std::time::Duration::from_secs(31)).await;
    engine.refresh_chat_apps(CHAT).await;
    let found = engine.mention_candidates(CHAT, "notes", 10).await.unwrap();
    assert_eq!(candidate_names(&found), ["Notes Agent", "Everyone"]);
}
#[tokio::test]
async fn a_slow_app_lookup_in_one_chat_does_not_hold_up_another() {
    let fake = Arc::new(Fake::default());
    let other = "19:other@thread.v2";
    *fake.chats.lock().unwrap() = vec![
        chat(CHAT, Some("Planning"), 5, 5, ME, false),
        chat(other, Some("Other"), 5, 5, ME, false),
    ];
    let engine = engine_with(&fake, small_pages());
    engine.refresh_sidebar().await.unwrap();
    *fake.apps.lock().unwrap() = vec![chat_app("app-wiki", "Wiki", &["bot-1"])];
    *fake.apps_delay.lock().unwrap() = std::time::Duration::from_secs(60);
    *fake.apps_slow_chat.lock().unwrap() = Some(CHAT.to_owned());
    tokio::time::pause();
    let start = tokio::time::Instant::now();
    let slow = engine.mention_candidates(CHAT, "", 10);
    let fast = async {
        let found = engine.mention_candidates(other, "wiki", 10).await.unwrap();
        (found, start.elapsed())
    };
    let (_, (found, waited)) = tokio::join!(slow, fast);
    assert_eq!(candidate_names(&found), ["Wiki", "Everyone"]);
    assert!(
        waited < std::time::Duration::from_secs(1),
        "waited {waited:?}"
    );
}
#[tokio::test]
async fn a_bot_member_missing_from_the_chat_apps_is_found_among_the_user_apps() {
    let fake = Arc::new(Fake::default());
    *fake.apps.lock().unwrap() = vec![chat_app("app-wiki", "Wiki", &["bot-1"])];
    *fake.user_apps.lock().unwrap() = vec![
        chat_app("app-helper", "Helper", &["bot-2"]),
        chat_app("app-unrelated", "Unrelated", &["bot-3"]),
    ];
    let engine = chat_engine(&fake, small_pages()).await;
    let mut record = engine.store().chat(CHAT).unwrap().unwrap();
    record.members.push(store::MemberRecord {
        user_id: Some("28:bot-2".into()),
        display_name: "Helper".into(),
    });
    engine.store().upsert_chats(&[record]).unwrap();
    let found = engine.mention_candidates(CHAT, "", 10).await.unwrap();
    let bots: Vec<&str> = found
        .iter()
        .filter(|candidate| matches!(candidate, MentionCandidate::Bot { .. }))
        .map(|candidate| candidate.display_name())
        .collect();
    assert_eq!(bots, ["Wiki", "Helper"]);
}
fn add_bot_member(engine: &SyncEngine<Handle>, bot_id: &str, name: &str) {
    let mut record = engine.store().chat(CHAT).unwrap().unwrap();
    record.members.push(store::MemberRecord {
        user_id: Some(bot_id.into()),
        display_name: name.into(),
    });
    engine.store().upsert_chats(&[record]).unwrap();
}
#[tokio::test]
async fn a_bot_member_without_a_known_app_is_still_offered_as_a_bot() {
    let fake = Arc::new(Fake::default());
    *fake.apps_fail.lock().unwrap() = true;
    let engine = chat_engine(&fake, small_pages()).await;
    add_bot_member(&engine, "28:bot-2", "Helper");
    let found = engine.mention_candidates(CHAT, "helper", 10).await.unwrap();
    assert_eq!(candidate_names(&found), ["Helper", "Everyone"]);
    assert_eq!(
        found[0].to_mention().target,
        MentionTarget::Bot {
            bot_id: "bot-2".into(),
            app_id: None,
        }
    );

    *fake.apps_fail.lock().unwrap() = false;
    *fake.apps.lock().unwrap() = vec![chat_app("app-helper", "Helper App", &["bot-2"])];
    tokio::time::pause();
    tokio::time::advance(std::time::Duration::from_secs(31)).await;
    engine
        .send_message_with_mentions(CHAT, "@Helper hi", None, &[found[0].to_mention()])
        .await
        .unwrap();
    let posts = fake.chatsvc_posts.lock().unwrap().clone();
    let mentions: serde_json::Value =
        serde_json::from_str(posts[0].3["mentions"].as_str().unwrap()).unwrap();
    assert_eq!(mentions[0]["mri"], "28:bot-2");
    assert_eq!(
        mentions[0]["appId"], "app-helper",
        "a send looks the app id up, as an edit does"
    );
}
#[tokio::test]
async fn a_slow_user_apps_lookup_keeps_the_chat_apps_and_tries_again_soon() {
    let fake = Arc::new(Fake::default());
    *fake.apps.lock().unwrap() = vec![chat_app("app-wiki", "Wiki", &["bot-1"])];
    *fake.user_apps.lock().unwrap() = vec![chat_app("app-helper", "Helper", &["bot-2"])];
    *fake.user_apps_delay.lock().unwrap() = std::time::Duration::from_secs(60);
    let engine = chat_engine(&fake, small_pages()).await;
    add_bot_member(&engine, "28:bot-2", "Helper");
    tokio::time::pause();
    let found = engine.mention_candidates(CHAT, "wiki", 10).await.unwrap();
    assert_eq!(candidate_names(&found), ["Wiki", "Everyone"]);

    *fake.user_apps_delay.lock().unwrap() = std::time::Duration::ZERO;
    tokio::time::advance(std::time::Duration::from_secs(31)).await;
    assert!(engine.refresh_chat_apps(CHAT).await);
    let found = engine.mention_candidates(CHAT, "helper", 10).await.unwrap();
    assert_eq!(candidate_names(&found), ["Helper", "Everyone"]);
}
#[tokio::test]
async fn a_failed_user_apps_lookup_is_tried_again_after_thirty_seconds() {
    let fake = Arc::new(Fake::default());
    *fake.apps.lock().unwrap() = vec![chat_app("app-wiki", "Wiki", &["bot-1"])];
    *fake.user_apps.lock().unwrap() = vec![chat_app("app-helper", "Helper", &["bot-2"])];
    *fake.user_apps_fail.lock().unwrap() = true;
    let engine = chat_engine(&fake, small_pages()).await;
    add_bot_member(&engine, "28:bot-2", "Helper");
    tokio::time::pause();
    assert!(engine.refresh_chat_apps(CHAT).await);
    *fake.user_apps_fail.lock().unwrap() = false;
    tokio::time::advance(std::time::Duration::from_secs(31)).await;
    assert!(
        engine.refresh_chat_apps(CHAT).await,
        "due again after 30 seconds, not five minutes"
    );
    let found = engine.mention_candidates(CHAT, "helper", 10).await.unwrap();
    assert_eq!(candidate_names(&found), ["Helper", "Everyone"]);
}
#[tokio::test]
async fn a_refresh_says_whether_the_chat_apps_changed() {
    let fake = Arc::new(Fake::default());
    *fake.apps.lock().unwrap() = vec![chat_app("app-wiki", "Wiki", &["bot-1"])];
    let engine = chat_engine(&fake, small_pages()).await;
    tokio::time::pause();
    assert!(
        engine.refresh_chat_apps(CHAT).await,
        "the first list is a change"
    );
    assert!(!engine.refresh_chat_apps(CHAT).await, "not due yet");
    tokio::time::advance(std::time::Duration::from_secs(301)).await;
    assert!(!engine.refresh_chat_apps(CHAT).await, "the same list again");
    fake.apps
        .lock()
        .unwrap()
        .push(chat_app("app-notes", "Notes", &["bot-2"]));
    tokio::time::advance(std::time::Duration::from_secs(301)).await;
    assert!(engine.refresh_chat_apps(CHAT).await);
}
fn directory_user(id: &str, name: &str) -> User {
    serde_json::from_value(
        json!({"id": id, "displayName": name, "mail": format!("{id}@example.test")}),
    )
    .unwrap()
}
#[tokio::test]
async fn people_candidates_are_the_members_of_the_chat_without_duplicates() {
    let fake = Arc::new(Fake::default());
    *fake.directory_users.lock().unwrap() = vec![
        directory_user("user-me", "Me Myself"),
        directory_user("user-ada", "Ada Example"),
        directory_user("user-adam", "Adam Directory"),
    ];
    let engine = chat_engine(&fake, small_pages()).await;

    let all = engine.mention_candidates(CHAT, "", 10).await.unwrap();
    assert_eq!(all.len(), 2);
    assert!(matches!(&all[1], MentionCandidate::Everyone { chat_id } if chat_id == CHAT));
    assert_eq!(
        all[1].to_mention(),
        MentionInput::everyone(CHAT, "Everyone")
    );
    assert_eq!(all[0].display_name(), "Ada Example");
    let cut = engine.mention_candidates(CHAT, "", 1).await.unwrap();
    assert!(matches!(cut[..], [MentionCandidate::Everyone { .. }]));
    assert!(!fake.calls().iter().any(|call| call.starts_with("search")));

    let found = engine.mention_candidates(CHAT, "@ada", 10).await.unwrap();
    let names: Vec<&str> = found
        .iter()
        .map(|candidate| candidate.display_name())
        .collect();
    assert_eq!(names, ["Ada Example", "Everyone"]);
    assert!(
        matches!(&found[0], MentionCandidate::Person(person) if person.source == PersonSource::Member)
    );

    engine.mention_candidates(CHAT, "ada", 10).await.unwrap();
    engine.search_people("ADA").await.unwrap();
    let searches = fake
        .calls()
        .into_iter()
        .filter(|call| call.starts_with("search"))
        .count();
    assert_eq!(searches, 1);

    let cut = engine.mention_candidates(CHAT, "ada", 2).await.unwrap();
    assert_eq!(candidate_names(&cut), ["Ada Example", "Everyone"]);
    assert!(engine.mention_candidates("unknown", "a", 5).await.is_err());

    // Fake::search_people ignores the query.
    *fake.directory_users.lock().unwrap() = vec![directory_user("user-adam", "Adam Directory")];
    let outsider = engine.mention_candidates(CHAT, "adam", 10).await.unwrap();
    assert_eq!(candidate_names(&outsider), ["Everyone"]);
}
#[tokio::test]
async fn everyone_is_last_in_group_and_meeting_chats_whatever_is_typed() {
    let fake = Arc::new(Fake::default());
    let engine = chat_engine(&fake, small_pages()).await;
    let mut chat = engine.store().chat(CHAT).unwrap().unwrap();
    for (kind, offered) in [("group", true), ("meeting", true), ("oneOnOne", false)] {
        chat.kind = kind.to_owned();
        engine.store().upsert_chats(&[chat.clone()]).unwrap();
        for query in ["", "ada", "ev", "nobody"] {
            let found = engine.mention_candidates(CHAT, query, 10).await.unwrap();
            let is_everyone =
                |row: &MentionCandidate| matches!(row, MentionCandidate::Everyone { .. });
            assert_eq!(
                found.last().is_some_and(is_everyone),
                offered,
                "{kind} {query:?}"
            );
            let rows = found.iter().filter(|row| is_everyone(row)).count();
            assert_eq!(rows, usize::from(offered), "{kind} {query:?}");
        }
    }
}
#[tokio::test]
async fn an_everyone_mention_is_sent_in_a_meeting_chat() {
    let fake = Arc::new(Fake::default());
    let engine = chat_engine(&fake, small_pages()).await;
    let mut chat = engine.store().chat(CHAT).unwrap().unwrap();
    chat.kind = "meeting".to_owned();
    engine.store().upsert_chats(&[chat]).unwrap();
    let found = engine.mention_candidates(CHAT, "ev", 10).await.unwrap();
    let everyone = found.last().unwrap().to_mention();
    engine
        .send_message_with_mentions(CHAT, "@Everyone hello", None, &[everyone])
        .await
        .unwrap();
    let posts = fake.chatsvc_posts.lock().unwrap().clone();
    let mentions: serde_json::Value =
        serde_json::from_str(posts[0].3["mentions"].as_str().unwrap()).unwrap();
    assert_eq!(mentions[0]["mri"], CHAT);
    assert_eq!(mentions[0]["mentionType"], "everyone");
}
#[tokio::test]
async fn directory_hits_are_offered_only_where_the_members_are_unknown() {
    let fake = Arc::new(Fake::default());
    *fake.directory_users.lock().unwrap() = vec![directory_user("user-adam", "Adam Directory")];
    let engine = chat_engine(&fake, small_pages()).await;
    let mut chat = engine.store().chat(CHAT).unwrap().unwrap();
    let member = |user_id: &str| store::MemberRecord {
        user_id: Some(user_id.to_owned()),
        display_name: user_id.to_owned(),
    };
    for (members, offered) in [
        (vec![], true),
        (vec![member("user-bob")], true),
        (vec![member(ME)], false),
    ] {
        chat.members = members;
        engine.store().upsert_chats(&[chat.clone()]).unwrap();
        let found = engine.mention_candidates(CHAT, "adam", 10).await.unwrap();
        let names = candidate_names(&found);
        assert_eq!(names.contains(&"Adam Directory"), offered, "{names:?}");
    }
}
#[tokio::test]
async fn directory_accounts_without_an_email_address_are_not_offered() {
    let fake = Arc::new(Fake::default());
    let admin = |mail: serde_json::Value| -> User {
        serde_json::from_value(json!({
            "id": format!("user-admin-{mail}"),
            "displayName": "Adam Directory (Admin)",
            "mail": mail,
            "userPrincipalName": "adm-adam@example.test",
        }))
        .unwrap()
    };
    *fake.directory_users.lock().unwrap() = vec![
        admin(serde_json::Value::Null),
        admin(json!(" ")),
        directory_user("user-adam", "Adam Directory"),
    ];
    let engine = chat_engine(&fake, small_pages()).await;
    // Without its members a chat offers people from the directory.
    let mut chat = engine.store().chat(CHAT).unwrap().unwrap();
    let members = std::mem::take(&mut chat.members);
    engine.store().upsert_chats(&[chat.clone()]).unwrap();
    let found = engine.mention_candidates(CHAT, "adam", 10).await.unwrap();
    let names: Vec<&str> = found
        .iter()
        .map(|candidate| candidate.display_name())
        .collect();
    assert_eq!(names, ["Adam Directory", "Everyone"]);

    // A typed address keeps its hit.
    let by_address = engine
        .mention_candidates(CHAT, "adm-adam@example.test", 10)
        .await
        .unwrap();
    assert!(
        by_address
            .iter()
            .any(|candidate| candidate.display_name() == "Adam Directory (Admin)")
    );

    // The chat member holds no address locally and stays.
    chat.members = members;
    engine.store().upsert_chats(&[chat]).unwrap();
    let member = engine.mention_candidates(CHAT, "ada ex", 10).await.unwrap();
    assert_eq!(member[0].display_name(), "Ada Example");
}
#[tokio::test]
async fn chat_members_are_found_by_directory_id_and_alias() {
    let fake = Arc::new(Fake::default());
    let member_with_alias: User = serde_json::from_value(json!({
        "id": "user-member-cjk",
        "displayName": "林偉",
        "mail": "w.lin@example.test",
        "userPrincipalName": "linwei@example.test",
    }))
    .unwrap();
    let member_without_mail: User = serde_json::from_value(json!({
        "id": "user-member-nomail",
        "displayName": "陳安",
        "mail": null,
        "userPrincipalName": "an-chen@example.test",
    }))
    .unwrap();
    let outsider = directory_user("user-outsider", "Lin Outsider");
    let engine = chat_engine(&fake, small_pages()).await;
    let mut chat = engine.store().chat(CHAT).unwrap().unwrap();
    chat.members = vec![
        store::MemberRecord {
            user_id: Some(ME.to_owned()),
            display_name: "Me Myself".to_owned(),
        },
        store::MemberRecord {
            user_id: Some("user-member-cjk".to_owned()),
            display_name: "林偉".to_owned(),
        },
        store::MemberRecord {
            user_id: Some("user-member-nomail".to_owned()),
            display_name: "陳安".to_owned(),
        },
    ];
    engine.store().upsert_chats(&[chat]).unwrap();

    // Neither the name nor the mail of the member has the query ("li"). The other person whose
    // name has it is not in the chat.
    *fake.directory_users.lock().unwrap() = vec![outsider, member_with_alias.clone()];
    let by_alias = engine.mention_candidates(CHAT, "@li", 10).await.unwrap();
    let names: Vec<&str> = by_alias
        .iter()
        .map(|candidate| candidate.display_name())
        .collect();
    assert_eq!(names, ["林偉", "Everyone"]);
    assert!(
        matches!(&by_alias[0], MentionCandidate::Person(person) if person.source == PersonSource::Member)
    );

    // A member without a mail address still matches by query because they belong to the chat.
    let outsider_without_mail: User = serde_json::from_value(json!({
        "id": "user-outsider-nomail",
        "displayName": "An Outsider",
        "mail": null,
        "userPrincipalName": "an-outsider@example.test",
    }))
    .unwrap();
    *fake.directory_users.lock().unwrap() = vec![outsider_without_mail, member_without_mail];
    let without_mail = engine.mention_candidates(CHAT, "@an", 10).await.unwrap();
    assert_eq!(candidate_names(&without_mail), ["陳安", "Everyone"]);
    assert!(
        matches!(&without_mail[0], MentionCandidate::Person(person) if person.source == PersonSource::Member)
    );

    // Matching by display name still returns the member once (no directory duplicate).
    *fake.directory_users.lock().unwrap() = vec![member_with_alias];
    let by_name = engine.mention_candidates(CHAT, "@林偉", 10).await.unwrap();
    assert_eq!(candidate_names(&by_name), ["林偉", "Everyone"]);
}
#[tokio::test]
async fn chat_member_found_by_alias_comes_before_everyone() {
    let fake = Arc::new(Fake::default());
    let member: User = serde_json::from_value(json!({
        "id": "user-every-member",
        "displayName": "王小華",
        "mail": "h.wang@example.test",
        "userPrincipalName": "every-user@example.test",
    }))
    .unwrap();
    let outsider = directory_user("user-outsider", "Every Outsider");
    *fake.directory_users.lock().unwrap() = vec![outsider, member];
    let engine = chat_engine(&fake, small_pages()).await;
    let mut chat = engine.store().chat(CHAT).unwrap().unwrap();
    chat.kind = "group".to_owned();
    chat.members = vec![
        store::MemberRecord {
            user_id: Some(ME.to_owned()),
            display_name: "Me Myself".to_owned(),
        },
        store::MemberRecord {
            user_id: Some("user-every-member".to_owned()),
            display_name: "王小華".to_owned(),
        },
    ];
    engine.store().upsert_chats(&[chat]).unwrap();

    // Run the limit=1 check before caching "@every" so a wasted directory lookup would show up.
    let before = fake
        .calls()
        .into_iter()
        .filter(|call| call.starts_with("search "))
        .count();
    let limited = engine.mention_candidates(CHAT, "@every", 1).await.unwrap();
    assert!(matches!(
        limited.as_slice(),
        [MentionCandidate::Everyone { .. }]
    ));
    let after = fake
        .calls()
        .into_iter()
        .filter(|call| call.starts_with("search "))
        .count();
    assert_eq!(after, before);

    let found = engine.mention_candidates(CHAT, "@every", 10).await.unwrap();
    assert!(matches!(
        found.as_slice(),
        [
            MentionCandidate::Person(member),
            MentionCandidate::Everyone { .. },
        ] if member.user_id == "user-every-member" && member.source == PersonSource::Member
    ));
}
fn confirm_team_thread(engine: &SyncEngine<Handle>) {
    engine
        .store()
        .replace_team_layout(&[store::TeamLayoutRecord {
            copy_blocked: false,
            team_id: "team-1".into(),
            hidden: false,
            rights: Default::default(),
            channels: vec![store::ChannelLayoutRecord {
                channel_id: CHANNEL.into(),
                general: true,
                hidden: false,
                tabs: vec![],
                notifications: Default::default(),
                substrate_group_id: None,
                threaded: false,
                external_members: false,
                access: Default::default(),
            }],
        }])
        .unwrap();
}

#[tokio::test]
async fn channel_mentions_never_infer_the_parent_from_a_channel_name() {
    let mut fake = Fake::default();
    fake.missing_mention_scopes = true;
    let fake = Arc::new(fake);
    let engine = channel_engine(&fake).await;
    let mut channel = engine.store().channel(CHANNEL).unwrap().unwrap();
    channel.id = "standard".into();
    channel.name = "Studio".into();
    channel.membership_type = Some("standard".into());
    engine.store().upsert_channels(&[channel]).unwrap();
    engine.mention_candidates("standard", "", 8).await.unwrap();
    let calls = fake.calls();
    assert!(calls.iter().any(|call| call == "full roster standard"));
    assert!(
        !calls
            .iter()
            .any(|call| call == &format!("full roster {CHANNEL}") || call.starts_with("cards "))
    );
}

#[tokio::test]
async fn channel_mentions_use_team_cards_and_the_exact_thread_when_graph_needs_login() {
    use base64::{Engine as _, engine::general_purpose::STANDARD};

    let mut fake = Fake::default();
    fake.missing_mention_scopes = true;
    let fake = Arc::new(fake);
    let engine = channel_engine(&fake).await;
    confirm_team_thread(&engine);
    let mut private = engine.store().channel(CHANNEL).unwrap().unwrap();
    private.id = "private".into();
    private.name = "Studio".into();
    private.membership_type = Some("private".into());
    engine.store().upsert_channels(&[private]).unwrap();

    let bare = engine.mention_candidates("private", "@", 8).await.unwrap();
    assert_eq!(
        bare[0].to_mention(),
        MentionInput::user("quiet", "Ada Artist")
    );
    assert!(
        !bare
            .iter()
            .any(|c| matches!(c, MentionCandidate::Person(p) if p.user_id == ME))
    );
    let tags = engine
        .mention_candidates("private", "@artists", 8)
        .await
        .unwrap();
    let MentionCandidate::Tag {
        tag_id,
        member_count: Some(3),
        ..
    } = &tags[0]
    else {
        panic!("expected a tag");
    };
    assert_eq!(STANDARD.decode(tag_id).unwrap(), b"tenant-1##team-1##short");
    let people = engine
        .mention_candidates("private", "ada", 8)
        .await
        .unwrap();
    assert_eq!(
        people[0].to_mention(),
        MentionInput::user("quiet", "Ada Artist")
    );
    let calls = fake.calls();
    assert!(calls.contains(&format!("cards {CHANNEL}")));
    assert_eq!(
        calls
            .iter()
            .filter(|c| c.starts_with("full roster "))
            .collect::<Vec<_>>(),
        ["full roster private"]
    );
    assert!(!calls.iter().any(|call| call.starts_with("search ")));
}

#[tokio::test]
async fn channel_mentions_offer_the_bots_of_the_team() {
    let fake = Arc::new(Fake::default());
    *fake.apps.lock().unwrap() = vec![
        chat_app("app-wiki", "Wiki helper", &["bot-1"]),
        chat_app("app-tab", "Wiki tab", &[]),
    ];
    let engine = channel_engine(&fake).await;
    confirm_team_thread(&engine);
    let found = engine
        .mention_candidates(CHANNEL, "@wiki", 8)
        .await
        .unwrap();
    let bots: Vec<_> = found
        .iter()
        .filter(|found| matches!(found, MentionCandidate::Bot { .. }))
        .collect();
    let [bot] = bots.as_slice() else {
        panic!("one bot: {found:?}");
    };
    assert_eq!(bot.display_name(), "Wiki helper");
    assert!(matches!(
        &bot.to_mention().target,
        graph::MentionTarget::Bot { bot_id, app_id: Some(app) } if bot_id == "bot-1" && app == "app-wiki"
    ));
}

#[tokio::test]
async fn channel_mentions_use_the_parent_roster_only_for_standard_channels() {
    let mut fake = Fake::default();
    fake.missing_mention_scopes = true;
    let fake = Arc::new(fake);
    let engine = channel_engine(&fake).await;
    confirm_team_thread(&engine);
    for kind in ["standard", "shared", "private", "unknown"] {
        let mut channel = engine.store().channel(CHANNEL).unwrap().unwrap();
        channel.id = kind.into();
        channel.membership_type = (kind != "unknown").then(|| kind.to_owned());
        engine.store().upsert_channels(&[channel]).unwrap();
        let found = engine.mention_candidates(kind, "artist", 8).await.unwrap();
        assert!(
            found
                .iter()
                .any(|entry| entry.to_mention() == MentionInput::user("quiet", "Ada Artist"))
        );
    }
    let calls = fake.calls();
    let rosters: Vec<_> = calls
        .iter()
        .filter_map(|call| call.strip_prefix("full roster "))
        .collect();
    assert_eq!(rosters, [CHANNEL, "shared", "private", "unknown"]);
}

#[tokio::test]
async fn channel_mentions_never_restore_recent_authors_after_denial_or_missing_names() {
    for denied_roster in [true, false] {
        let mut fake = Fake::default();
        fake.denied_roster = denied_roster;
        *fake.channel_roster.lock().unwrap() = Some(vec![
            serde_json::from_value(json!({"userId":"unknown","displayName":null})).unwrap(),
        ]);
        let fake = Arc::new(fake);
        let engine = channel_engine(&fake).await;
        engine.fetch_newer(CHANNEL).await.unwrap();
        let found = engine.mention_candidates(CHANNEL, "", 10).await.unwrap();
        assert!(!found.iter().any(|entry| matches!(
            entry,
            MentionCandidate::Person(_)
                | MentionCandidate::Tag {
                    member_count: Some(0),
                    ..
                }
        )));
    }
}

#[tokio::test]
async fn channel_mentions_restore_known_names_only_for_confirmed_member_ids() {
    let fake = Arc::new(Fake::default());
    let engine = channel_engine(&fake).await;
    engine.fetch_newer(CHANNEL).await.unwrap();
    *fake.channel_roster.lock().unwrap() = Some(vec![
        serde_json::from_value(json!({"userId":"user-ada","displayName":null})).unwrap(),
        serde_json::from_value(json!({"userId":"quiet","displayName":"Other Member"})).unwrap(),
    ]);
    let found = engine.mention_candidates(CHANNEL, "ada", 8).await.unwrap();
    assert!(matches!(found.as_slice(), [MentionCandidate::Person(p)] if p.user_id == "user-ada"));
    assert!(!fake.calls().iter().any(|call| call.starts_with("search ")));
}

#[tokio::test(start_paused = true)]
async fn channel_mentions_deliver_the_final_roster_to_a_replacement_query() {
    use std::time::Duration;
    let mut fake = Fake::default();
    fake.roster_delay = Duration::from_secs(8);
    let fake = Arc::new(fake);
    let engine = channel_engine(&fake).await;
    *fake.channel_roster.lock().unwrap() = Some(vec![
        serde_json::from_value(json!({"userId":"quiet","displayName":"Design Studio"})).unwrap(),
    ]);
    let (sender, preview) = tokio::sync::oneshot::channel();
    let first = engine.mention_candidates(CHANNEL, "d", 8);
    let current = engine.mention_candidates_with_preview(CHANNEL, "des", 8, Some(sender));
    let started = tokio::time::Instant::now();
    let check = async {
        let rows = preview.await.unwrap();
        assert_eq!(started.elapsed(), Duration::from_secs(3));
        assert!(matches!(rows.as_slice(), [MentionCandidate::Tag { .. }]));
    };
    let (_, final_rows, _) = tokio::join!(biased; first, current, check);
    assert!(
        final_rows
            .unwrap()
            .iter()
            .any(|row| row.to_mention() == MentionInput::user("quiet", "Design Studio"))
    );
    assert_eq!(
        fake.calls()
            .iter()
            .filter(|c| c.starts_with("roster "))
            .count(),
        1
    );
}

#[tokio::test(start_paused = true)]
async fn channel_mention_prefetch_retries_partial_names_after_fifteen_seconds() {
    let fake = Arc::new(Fake::default());
    let engine = channel_engine(&fake).await;
    *fake.channel_roster.lock().unwrap() = Some(vec![
        serde_json::from_value(json!({"userId":"quiet","displayName":"Ada Artist"})).unwrap(),
        serde_json::from_value(json!({"userId":"unknown","displayName":null})).unwrap(),
    ]);
    engine.prefetch_channel_mentions(CHANNEL).await;
    *fake.channel_roster.lock().unwrap() = Some(vec![
        serde_json::from_value(json!({"userId":"unknown","displayName":"Recovered"})).unwrap(),
    ]);
    assert!(
        engine
            .mention_candidates(CHANNEL, "recovered", 8)
            .await
            .unwrap()
            .is_empty()
    );
    tokio::time::advance(std::time::Duration::from_secs(15)).await;
    let found = engine
        .mention_candidates(CHANNEL, "recovered", 8)
        .await
        .unwrap();
    assert!(matches!(found.as_slice(), [MentionCandidate::Person(p)] if p.user_id == "unknown"));
}

#[tokio::test]
async fn channel_mention_prefetch_warms_both_sources_before_typing() {
    let fake = Arc::new(Fake::default());
    let engine = channel_engine(&fake).await;
    *fake.channel_roster.lock().unwrap() = Some(vec![
        serde_json::from_value(json!({"userId":"quiet","displayName":"Ada Artist"})).unwrap(),
    ]);
    engine.prefetch_channel_mentions(CHANNEL).await;
    let requests = || {
        fake.calls()
            .into_iter()
            .filter(|c| c.starts_with("roster ") || c.starts_with("tags "))
            .count()
    };
    assert_eq!(requests(), 2);
    for query in ["@", "a", "ada"] {
        let found = engine.mention_candidates(CHANNEL, query, 8).await.unwrap();
        assert!(
            found
                .iter()
                .any(|c| c.to_mention() == MentionInput::user("quiet", "Ada Artist"))
        );
    }
    assert_eq!(requests(), 2);
}

#[tokio::test]
async fn channel_mentions_match_aliases_only_for_confirmed_members() {
    let fake = Arc::new(Fake::default());
    let engine = channel_engine(&fake).await;
    *fake.channel_roster.lock().unwrap() = Some(vec![
        serde_json::from_value(
            json!({"userId":"quiet","displayName":"Ada Artist","email":"ada@example.test"}),
        )
        .unwrap(),
    ]);
    *fake.directory_users.lock().unwrap() = vec![
        serde_json::from_value(json!({"id":"outside","displayName":"Other","userPrincipalName":"paint@example.test"})).unwrap(),
        serde_json::from_value(json!({"id":"quiet","displayName":"Directory Name","userPrincipalName":"painter@example.test"})).unwrap(),
    ];
    let results = engine
        .mention_candidates(CHANNEL, "paint", 8)
        .await
        .unwrap();
    assert_eq!(results.len(), 1);
    assert_eq!(
        results[0].to_mention(),
        MentionInput::user("quiet", "Ada Artist")
    );
}

#[tokio::test]
async fn channel_mentions_search_aliases_when_only_a_keyword_matches() {
    let fake = Arc::new(Fake::default());
    let engine = channel_engine(&fake).await;
    *fake.channel_roster.lock().unwrap() = Some(vec![
        serde_json::from_value(json!({"userId":"quiet","displayName":"Ada Artist"})).unwrap(),
    ]);
    *fake.directory_users.lock().unwrap() = vec![
        serde_json::from_value(
            json!({"id":"quiet","displayName":"Directory Name","userPrincipalName":"teal@example.test"}),
        )
        .unwrap(),
    ];
    // `tea` finds the team only by its keyword, so the member's alias is still looked up.
    let found = engine.mention_candidates(CHANNEL, "tea", 8).await.unwrap();
    let found: Vec<_> = found.iter().map(|c| c.to_mention()).collect();
    assert_eq!(
        found,
        [
            MentionInput::user("quiet", "Ada Artist"),
            MentionInput::team("team-1", "Squad")
        ]
    );
}

#[tokio::test]
async fn channel_mentions_offer_recent_bots_only_once_as_bots() {
    let fake = Arc::new(Fake::default());
    let engine = channel_engine(&fake).await;
    engine.fetch_newer(CHANNEL).await.unwrap();
    let mut row = engine.open_conversation(CHANNEL).unwrap().remove(0);
    row.sender_id = Some("28:bot-2".into());
    row.sender_name = Some("Helper".into());
    let mut other = row.clone();
    other.message_id = "other-bot-message".into();
    engine.store().upsert_messages(&[row, other]).unwrap();
    let found = engine.mention_candidates(CHANNEL, "help", 8).await.unwrap();
    assert!(
        matches!(found.as_slice(), [MentionCandidate::Bot { bot_id, app_id, .. }] if bot_id == "bot-2" && app_id.is_empty())
    );
}

#[tokio::test]
async fn channel_mentions_find_tags_and_quiet_members_before_searching_aliases() {
    let fake = Arc::new(Fake::default());
    let engine = channel_engine(&fake).await;
    engine.fetch_newer(CHANNEL).await.unwrap();
    *fake.channel_roster.lock().unwrap() = Some(vec![
        serde_json::from_value(json!({"userId":"quiet","displayName":"Design Studio"})).unwrap(),
        serde_json::from_value(json!({"userId":ME,"displayName":"Design Lead"})).unwrap(),
    ]);
    *fake.directory_users.lock().unwrap() = vec![
        serde_json::from_value(
            json!({"id":"outside","displayName":"Design External","mail":"outside@example.test"}),
        )
        .unwrap(),
    ];
    let (prefix, full) = tokio::join!(
        engine.mention_candidates(CHANNEL, "@des", 1),
        engine.mention_candidates(CHANNEL, "@designers", 10),
    );
    let tag = MentionInput::tag("tag-design", "Designers");
    let studio = MentionInput::user("quiet", "Design Studio");
    // The people's limit leaves the tag its own room, below them.
    let prefix: Vec<_> = prefix.unwrap().iter().map(|c| c.to_mention()).collect();
    assert_eq!(prefix, [studio.clone(), tag.clone()]);
    assert_eq!(full.unwrap()[0].to_mention(), tag);
    let results = engine
        .mention_candidates(CHANNEL, "design", 10)
        .await
        .unwrap();
    let results: Vec<_> = results.iter().map(|c| c.to_mention()).collect();
    assert_eq!(results, [studio, tag]);
    assert!(
        engine
            .mention_candidates(CHANNEL, "ada", 10)
            .await
            .unwrap()
            .is_empty()
    );
    let calls = fake.calls();
    assert_eq!(
        calls
            .iter()
            .filter(|call| call.starts_with("search "))
            .collect::<Vec<_>>(),
        ["search ada"]
    );
    assert_eq!(
        calls
            .iter()
            .filter(|call| call.starts_with("roster "))
            .count(),
        1
    );
    assert_eq!(
        calls
            .iter()
            .filter(|call| call.starts_with("tags "))
            .count(),
        1
    );
}

#[tokio::test]
async fn channel_candidates_list_people_then_the_team_the_channel_and_tags() {
    let fake = Arc::new(Fake::default());
    let engine = channel_engine(&fake).await;
    engine.fetch_newer(CHANNEL).await.unwrap();
    // `@` alone lists people only.
    let all = engine.mention_candidates(CHANNEL, "", 10).await.unwrap();
    assert!(
        matches!(all.as_slice(), [MentionCandidate::Person(person)] if person.user_id == "user-ada")
    );
    let names = |found: Vec<MentionCandidate>| -> Vec<MentionInput> {
        found.iter().map(|c| c.to_mention()).collect()
    };
    let ada = MentionInput::user("user-ada", "Ada Example");
    let team = MentionInput::team("team-1", "Squad");
    let general = MentionInput::channel(CHANNEL, "General");
    let designers = MentionInput::tag("tag-design", "Designers");
    let found = engine.mention_candidates(CHANNEL, "a", 10).await.unwrap();
    assert_eq!(names(found), [ada.clone(), team.clone(), general.clone()]);
    let found = engine
        .mention_candidates(CHANNEL, "desi", 10)
        .await
        .unwrap();
    assert_eq!(names(found), [designers]);
    let found = engine.mention_candidates(CHANNEL, "squ", 10).await.unwrap();
    assert_eq!(names(found), [team.clone()]);
    // The keywords find the channel and the team whatever their names.
    for (query, expected) in [
        ("channel", &general),
        ("@chan", &general),
        ("team", &team),
        ("Te", &team),
    ] {
        let found = engine.mention_candidates(CHANNEL, query, 10).await.unwrap();
        assert_eq!(names(found), [expected.clone()], "{query}");
    }
    let tag_loads = fake
        .calls()
        .into_iter()
        .filter(|call| call.starts_with("tags"))
        .count();
    assert_eq!(tag_loads, 1);
    assert!(!fake.calls().iter().any(|call| call.starts_with("search ")));
}

#[tokio::test]
async fn channel_candidates_keep_the_team_and_the_channel_below_a_full_list_of_people() {
    let fake = Arc::new(Fake::default());
    let engine = channel_engine(&fake).await;
    *fake.channel_roster.lock().unwrap() = Some(
        (1..=9)
            .map(|index| {
                serde_json::from_value(json!({"userId": format!("user-{index}"), "displayName": format!("Alex {index}")}))
                    .unwrap()
            })
            .collect(),
    );
    let all = engine.mention_candidates(CHANNEL, "", 8).await.unwrap();
    assert_eq!(all.len(), 8);
    assert!(
        all.iter()
            .all(|candidate| matches!(candidate, MentionCandidate::Person(_)))
    );
    let found = engine.mention_candidates(CHANNEL, "a", 8).await.unwrap();
    assert_eq!(found.len(), 10);
    assert!(
        found[..8]
            .iter()
            .all(|candidate| matches!(candidate, MentionCandidate::Person(_)))
    );
    assert!(matches!(&found[8], MentionCandidate::Team { .. }));
    assert!(matches!(&found[9], MentionCandidate::Channel { .. }));
}

#[tokio::test]
async fn channel_candidates_offer_the_team_only_in_a_standard_channel() {
    let fake = Arc::new(Fake::default());
    let engine = channel_engine(&fake).await;
    for (kind, offered) in [
        (Some("standard"), true),
        (None, true),
        (Some("unknown"), true),
        (Some("Private"), false),
        (Some("private"), false),
        (Some("shared"), false),
    ] {
        let mut channel = engine.store().channel(CHANNEL).unwrap().unwrap();
        channel.membership_type = kind.map(str::to_owned);
        engine.store().upsert_channels(&[channel]).unwrap();
        let found = engine.mention_candidates(CHANNEL, "team", 8).await.unwrap();
        let team = found
            .iter()
            .any(|candidate| matches!(candidate, MentionCandidate::Team { .. }));
        assert_eq!(team, offered, "{kind:?}");
        let found = engine
            .mention_candidates(CHANNEL, "channel", 8)
            .await
            .unwrap();
        assert!(
            matches!(found.as_slice(), [MentionCandidate::Channel { .. }]),
            "{kind:?}"
        );
    }
}
#[tokio::test]
async fn schedule_message_recovers_unknown_and_missing_one_on_ones() {
    let old = format!("19:user-ada_{ME}@unq.gbl.spaces");
    let new = format!("19:{ME}_user-ada@unq.gbl.spaces");
    let send_at = base() + Duration::days(1);
    for opened in [false, true] {
        let fake = Arc::new(Fake::default());
        let engine = engine_with(&fake, small_pages());
        *fake.created_one_on_one_id.lock().unwrap() = Some(new.clone());
        if opened {
            assert_eq!(engine.create_one_on_one("user-ada").await.unwrap(), old);
            *fake.next_schedule_error.lock().unwrap() = Some(missing_thread());
        }
        let draft = engine
            .schedule_message(&old, None, "later", &[], send_at)
            .await
            .unwrap();
        assert_eq!(draft.inner_thread_id, new);
        let created = fake.scheduled.lock().unwrap();
        let ids: Vec<_> = created.iter().map(|call| &call.0).collect();
        assert_eq!(ids, if opened { vec![&old, &new] } else { vec![&new] });
        assert_eq!(draft.send_at, send_at);
        assert_eq!(draft.html, "later");
    }
}

#[tokio::test]
async fn schedule_message_resolves_the_inner_thread_id() {
    let fake = Arc::new(Fake::default());
    *fake.teams.lock().unwrap() =
        vec![serde_json::from_value(json!({"id": "team-1", "displayName": "Squad"})).unwrap()];
    *fake.chats.lock().unwrap() = vec![chat(CHAT, Some("Planning"), 5, 5, ME, false)];
    let engine = engine_with(&fake, small_pages());
    engine.refresh_sidebar().await.unwrap();
    let send_at = base() + Duration::days(1);

    let draft = engine
        .schedule_message(CHAT, None, "<p>a</p>", &[], send_at)
        .await
        .unwrap();
    assert_eq!(draft.id, "d1");
    engine
        .schedule_message(CHANNEL, None, "<p>b</p>", &[], send_at)
        .await
        .unwrap();
    engine
        .schedule_message(CHANNEL, Some("m0030"), "<p>c</p>", &[], send_at)
        .await
        .unwrap();

    let created = fake.scheduled.lock().unwrap().clone();
    let thread_ids: Vec<&str> = created.iter().map(|entry| entry.0.as_str()).collect();
    assert_eq!(
        thread_ids,
        [CHAT, CHANNEL, "19:channel@thread.tacv2;messageid=m0030"]
    );
    assert_eq!(created[0].4, "Me Myself");
}

#[tokio::test]
async fn schedule_message_writes_mentions_to_draft_properties() {
    let fake = Arc::new(Fake::default());
    let engine = chat_engine(&fake, small_pages()).await;
    let send_at = base() + Duration::days(1);
    let mentions = [teams_core::MentionInput::user("ada", "Ada")];

    let draft = engine
        .schedule_message(CHAT, None, "<p>hi @Ada</p>", &mentions, send_at)
        .await
        .unwrap();

    assert_eq!(
        draft.html,
        r#"<p>hi <span itemscope="" itemtype="http://schema.skype.com/Mention" itemid="0">Ada</span></p>"#
    );
    let stored_mentions: serde_json::Value =
        serde_json::from_str(draft.properties["mentions"].as_str().unwrap()).unwrap();
    assert_eq!(stored_mentions[0]["mri"], "8:orgid:ada");
    assert_eq!(stored_mentions[0]["mentionType"], "person");
    assert_eq!(stored_mentions[0]["displayName"], "Ada");

    assert!(matches!(
        engine
            .schedule_message(
                CHAT,
                None,
                "<p>hi @General</p>",
                &[teams_core::MentionInput::channel(CHANNEL, "General")],
                send_at,
            )
            .await,
        Err(Error::Unsupported(_))
    ));
}
#[tokio::test]
async fn a_scheduled_post_sent_at_once_gets_the_team_and_tag_ids_of_graph_back() {
    use base64::Engine as _;
    let fake = Arc::new(Fake::default());
    let engine = channel_engine(&fake).await;
    let team = engine.store().channel(CHANNEL).unwrap().unwrap().team_id;
    let target = |target| {
        let mut mention = teams_core::MentionInput::user("ada", "x");
        mention.target = target;
        mention
    };
    let graph_tag =
        base64::engine::general_purpose::STANDARD.encode(format!("tenant-1##{team}##tag-1"));
    let restored = engine
        .with_graph_ids(
            CHANNEL,
            &[
                target(MentionTarget::Team {
                    team_id: "19:general@thread.tacv2".to_owned(),
                }),
                target(MentionTarget::Tag {
                    tag_id: "tag-1".to_owned(),
                }),
                target(MentionTarget::Tag {
                    tag_id: graph_tag.clone(),
                }),
            ],
        )
        .await
        .unwrap();
    let targets: Vec<_> = restored.into_iter().map(|mention| mention.target).collect();
    assert_eq!(
        targets,
        [
            MentionTarget::Team { team_id: team },
            MentionTarget::Tag {
                tag_id: graph_tag.clone()
            },
            MentionTarget::Tag { tag_id: graph_tag },
        ]
    );
}

#[tokio::test]
async fn schedule_message_rejects_notes_and_chat_threads() {
    let fake = Arc::new(Fake::default());
    let engine = chat_engine(&fake, small_pages()).await;
    let send_at = base();
    assert!(matches!(
        engine
            .schedule_message(teams_core::NOTES_CHAT_ID, None, "<p>a</p>", &[], send_at)
            .await,
        Err(Error::Unsupported(_))
    ));
    assert!(matches!(
        engine
            .schedule_message(CHAT, Some("m1"), "<p>a</p>", &[], send_at)
            .await,
        Err(Error::Unsupported(_))
    ));
    assert!(fake.scheduled.lock().unwrap().is_empty());
}

#[tokio::test]
async fn schedule_message_writes_quoted_replies_to_draft_properties_and_preserves_on_update() {
    let fake = Arc::new(Fake::default());
    let engine = chat_engine(&fake, small_pages()).await;
    fake.set_chat_messages(vec![message(1, 1, "<p>original question</p>")]);
    engine.fetch_newer(CHAT).await.unwrap();

    let send_at = base();
    let (draft, recovered) = engine
        .schedule_message_with_extras(
            CHAT,
            None,
            "<p>scheduled answer</p>",
            &[],
            teams_core::ScheduledExtras {
                quoted_ids: &["m0001".to_owned()],
                ..Default::default()
            },
            send_at,
        )
        .await
        .unwrap();
    assert!(recovered.is_none());
    assert!(draft.html.contains("http://schema.skype.com/Reply"));
    assert!(draft.html.contains("original question"));
    assert!(draft.html.contains("scheduled answer"));
    let qtd_msgs: Vec<serde_json::Value> =
        serde_json::from_str(draft.properties["qtdMsgs"].as_str().unwrap()).unwrap();
    assert_eq!(qtd_msgs.len(), 1);
    assert_eq!(qtd_msgs[0]["messageId"], "m0001");

    let updated = engine
        .update_scheduled_with_quotes(&draft, "<p>edited answer</p>", &[], &["m0001".to_owned()])
        .await
        .unwrap();
    assert!(updated.html.contains("http://schema.skype.com/Reply"));
    assert!(updated.html.contains("edited answer"));
    let updated_qtd: Vec<serde_json::Value> =
        serde_json::from_str(updated.properties["qtdMsgs"].as_str().unwrap()).unwrap();
    assert_eq!(updated_qtd[0]["messageId"], "m0001");

    // Written on another device, about a message this app never loaded.
    let mut elsewhere = draft.clone();
    elsewhere.html = draft.html.replace("m0001", "m0999");
    let updated = engine
        .update_scheduled_with_quotes(&elsewhere, "<p>new</p>", &[], &["m0999".to_owned()])
        .await
        .unwrap();
    assert!(
        updated.html.contains("original question"),
        "{}",
        updated.html
    );
    assert!(
        updated.properties["qtdMsgs"]
            .as_str()
            .unwrap()
            .contains("m0999")
    );
}

#[tokio::test]
async fn schedule_message_writes_files_to_draft_properties_and_preserves_on_update() {
    let fake = Arc::new(Fake::default());
    let engine = chat_engine(&fake, small_pages()).await;
    let file = teams_core::FileReference {
        attachment_id: "f1".to_owned(),
        content_url: "https://contoso.sharepoint.com/plan.docx".to_owned(),
        name: "plan.docx".to_owned(),
    };

    let (draft, recovered) = engine
        .schedule_message_with_extras(
            CHAT,
            None,
            "<p>see attached</p>",
            &[],
            teams_core::ScheduledExtras {
                files: std::slice::from_ref(&file),
                ..Default::default()
            },
            base(),
        )
        .await
        .unwrap();
    assert!(recovered.is_none());
    let files: Vec<serde_json::Value> =
        serde_json::from_str(draft.properties["files"].as_str().unwrap()).unwrap();
    assert_eq!(files.len(), 1);
    assert_eq!(files[0]["id"], "f1");
    assert_eq!(files[0]["fileName"], "plan.docx");

    let updated = engine
        .update_scheduled(&draft, "<p>updated</p>", &[])
        .await
        .unwrap();
    assert!(updated.html.contains("updated"));
    assert_eq!(updated.properties["files"], draft.properties["files"]);
}

/// A post scheduled in Teams has more than this app can schedule.
#[tokio::test]
async fn an_edit_of_a_scheduled_post_keeps_its_subject_headline_importance_and_previews() {
    let fake = Arc::new(Fake::default());
    let engine = channel_engine(&fake).await;
    let links = json!([
        {"itemid": "0", "url": "https://example.com/plan?a=1&b=2", "title": "Plan"},
        {"itemid": "https://example.com/old", "title": "Old"},
    ]);
    let quoted = json!([{"messageId": "m0001"}]).to_string();
    let mentioned = json!([{"itemid": "0", "mri": "8:orgid:ada", "mentionType": "person"}]);
    let draft = teams_core::ScheduledDraft {
        id: "d1".to_owned(),
        client_message_id: "c1".to_owned(),
        inner_thread_id: CHANNEL.to_owned(),
        send_at: base(),
        html: "<p>old text</p>".to_owned(),
        properties: json!({
            "subject": "Release 43",
            "title": "Code freeze",
            "importance": "high",
            "links": links.to_string(),
            "mentions": mentioned.to_string(),
            "qtdMsgs": quoted,
        }),
        delivery_state: None,
    };

    let html = r#"<p><a href="https://example.com/plan?a=1&amp;b=2">plan</a></p>"#;
    let updated = engine.update_scheduled(&draft, html, &[]).await.unwrap();

    let sent = fake.scheduled.lock().unwrap().last().unwrap().2.clone();
    assert_eq!(sent, updated.properties);
    assert_eq!(sent["subject"], "Release 43");
    assert_eq!(sent["title"], "Code freeze");
    assert_eq!(sent["importance"], "high");
    let previews: serde_json::Value =
        serde_json::from_str(sent["links"].as_str().unwrap()).unwrap();
    assert_eq!(previews, json!([links[0]]), "only for links still there");
    // What the edit took out of the text stays out.
    assert_eq!(sent["mentions"], "[]");
    assert_eq!(sent["qtdMsgs"], "[]");
}

#[tokio::test]
async fn pictures_of_a_scheduled_message_are_uploaded_and_survive_an_edit_and_send_now() {
    let fake = Arc::new(Fake::default());
    let engine = chat_engine(&fake, small_pages()).await;
    let image = teams_core::HostedImage {
        content_type: "image/png".to_owned(),
        bytes: Arc::new(vec![1, 2, 3]),
    };
    let (draft, _) = engine
        .schedule_message_with_extras(
            CHAT,
            None,
            "<p>look <img src=\"../hostedContents/1/$value\"> here</p>",
            &[],
            teams_core::ScheduledExtras {
                images: std::slice::from_ref(&image),
                ..Default::default()
            },
            base(),
        )
        .await
        .unwrap();
    assert!(draft.html.contains("0-ams"), "{}", draft.html);
    assert!(!draft.html.contains("hostedContents"), "{}", draft.html);

    let updated = engine
        .update_scheduled(&draft, "<p>new text</p>", &[])
        .await
        .unwrap();
    assert!(
        updated.html.starts_with("<p>new text</p><p><img"),
        "{}",
        updated.html
    );
    assert_eq!(updated.html.matches("<img").count(), 1);

    *fake.fail_cancel_scheduled.lock().unwrap() = true;
    engine.send_scheduled_as_stored(&draft).await.unwrap_err();
    engine.send_scheduled_as_stored(&draft).await.unwrap();
    let posts = fake.chatsvc_posts.lock().unwrap();
    assert_eq!(posts.len(), 1, "the second try only cancels");
    assert_eq!((posts[0].0.as_str(), &posts[0].1), (CHAT, &draft.html));
}

#[tokio::test]
async fn forward_converts_the_comment_and_fetches_the_target() {
    let fake = Arc::new(Fake::default());
    let engine = chat_engine(&fake, small_pages()).await;
    fake.set_chat_messages(vec![message(1, 1, "<p>one</p>")]);
    let ids = vec!["m0001".to_owned(), "m0002".to_owned()];
    let result = engine
        .forward_messages("19:source@thread.v2", CHAT, &ids, "**fyi**")
        .await
        .unwrap();
    assert_eq!(result.message_id, "99");
    assert_eq!(
        fake.calls().last().unwrap(),
        &format!("forward 19:source@thread.v2 {CHAT} m0001,m0002 <p><b>fyi</b></p>")
    );
    assert_eq!(engine.open_conversation(CHAT).unwrap().len(), 1);
    engine
        .forward_messages("19:source@thread.v2", CHAT, &ids, "")
        .await
        .unwrap();
    assert_eq!(
        fake.calls().last().unwrap(),
        &format!("forward 19:source@thread.v2 {CHAT} m0001,m0002 ")
    );
}
#[tokio::test]
async fn save_uses_the_message_id_as_root_in_chats() {
    let fake = Arc::new(Fake::default());
    let engine = chat_engine(&fake, small_pages()).await;
    engine.set_saved(CHAT, "5", None, true).await.unwrap();
    assert_eq!(
        fake.calls().last().unwrap(),
        &format!("save {CHAT} 5 5 true")
    );
    engine
        .set_saved(CHANNEL, "7", Some("3"), false)
        .await
        .unwrap();
    assert_eq!(
        fake.calls().last().unwrap(),
        &format!("save {CHANNEL} 3 7 false")
    );
}
#[tokio::test]
async fn post_follow_writes_as_the_signed_in_user() {
    let fake = Arc::new(Fake::default());
    let engine = channel_engine(&fake).await;
    let stored = |root_id: &str| engine.store().thread_state(CHANNEL, root_id).unwrap();
    engine
        .store()
        .upsert_thread_states(
            CHANNEL,
            &[store::ThreadStateRecord {
                root_id: "3".into(),
                follow: Some(2),
                seen_reply_id: Some(9),
                unread_after: None,
            }],
        )
        .unwrap();
    engine.set_post_followed(CHANNEL, "3", false).await.unwrap();
    let kept = stored("3").unwrap();
    assert_eq!((kept.follow, kept.seen_reply_id), (Some(3), Some(9)));
    assert_eq!(
        fake.calls().last().unwrap(),
        &format!("follow {ME} {CHANNEL} 3 false")
    );
    engine.set_post_followed(CHANNEL, "4", true).await.unwrap();
    assert_eq!(
        stored("4"),
        Some(store::ThreadStateRecord {
            root_id: "4".into(),
            follow: Some(1),
            seen_reply_id: None,
            unread_after: None,
        }),
        "a thread the lists never told of keeps the change made here"
    );
}
fn thread_state(
    root: &str,
    seen: Option<i64>,
    unread_after: Option<i64>,
) -> store::ThreadStateRecord {
    store::ThreadStateRecord {
        root_id: root.into(),
        follow: Some(2),
        seen_reply_id: seen,
        unread_after,
    }
}

fn thread_calls(fake: &Fake) -> Vec<String> {
    fake.calls()
        .into_iter()
        .filter(|call| call.starts_with("thread read ") || call.starts_with("rclch "))
        .collect()
}

#[tokio::test]
async fn opening_a_thread_writes_what_teams_web_writes_and_stores_it() {
    let fake = Arc::new(Fake::default());
    let engine = channel_engine(&fake).await;
    let states = [
        thread_state("1", Some(9), Some(40)),
        thread_state("2", Some(50), Some(40)),
        thread_state("3", Some(50), None),
        thread_state("4", Some(9), None),
    ];
    engine
        .store()
        .upsert_thread_states(CHANNEL, &states)
        .unwrap();

    // Marked unread and a newer reply: both in one request, no `rclch`.
    engine.mark_thread_read(CHANNEL, "1", 50).await.unwrap();
    assert_eq!(
        thread_calls(&fake),
        [format!("thread read {CHANNEL} 1 ch 50 chb 0")]
    );
    let kept = engine.store().thread_state(CHANNEL, "1").unwrap().unwrap();
    assert_eq!(
        (kept.seen_reply_id, kept.unread_after, kept.follow),
        (Some(50), None, Some(2))
    );

    // Marked unread and nothing newer: `{chb: 0}` alone.
    engine.mark_thread_read(CHANNEL, "2", 50).await.unwrap();
    assert_eq!(thread_calls(&fake).len(), 2);
    assert_eq!(
        thread_calls(&fake)[1],
        format!("thread read {CHANNEL} 2 chb 0")
    );
    assert_eq!(
        engine
            .store()
            .thread_state(CHANNEL, "2")
            .unwrap()
            .unwrap()
            .unread_after,
        None
    );

    // Read already: Teams web sends nothing.
    engine.mark_thread_read(CHANNEL, "3", 50).await.unwrap();
    assert_eq!(thread_calls(&fake).len(), 2);

    // A newer reply and no mark: the marker moves to it.
    engine.mark_thread_read(CHANNEL, "4", 60).await.unwrap();
    assert_eq!(thread_calls(&fake).len(), 3);
    assert_eq!(
        thread_calls(&fake)[2],
        format!("thread read {CHANNEL} 4 ch 60")
    );
    assert_eq!(
        engine
            .store()
            .thread_state(CHANNEL, "4")
            .unwrap()
            .unwrap()
            .seen_reply_id,
        Some(60)
    );
}

#[tokio::test]
async fn a_read_that_comes_while_one_is_being_written_is_repeated_for_the_newer_reply() {
    let fake = Arc::new(Fake::default());
    let engine = channel_engine(&fake).await;
    engine
        .store()
        .upsert_thread_states(CHANNEL, &[thread_state("1", Some(9), Some(40))])
        .unwrap();
    let gate = Arc::new(tokio::sync::Notify::new());
    *fake.thread_read_gate.lock().unwrap() = Some(gate.clone());

    let first = engine.mark_thread_read(CHANNEL, "1", 50);
    let second = async {
        engine.mark_thread_read(CHANNEL, "1", 70).await.unwrap();
        gate.notify_one();
    };
    let (first, ()) = tokio::join!(first, second);
    first.unwrap();

    let stored = engine.store().thread_state(CHANNEL, "1").unwrap().unwrap();
    assert_eq!(
        (stored.seen_reply_id, stored.unread_after),
        (Some(70), None)
    );
}

#[tokio::test]
async fn a_failed_thread_read_write_stores_nothing_and_the_next_open_tries_again() {
    let fake = Arc::new(Fake::default());
    let engine = channel_engine(&fake).await;
    engine
        .store()
        .upsert_thread_states(CHANNEL, &[thread_state("1", Some(9), Some(40))])
        .unwrap();
    *fake.next_thread_read_error.lock().unwrap() = Some(Error::Unsupported("refused"));
    assert!(engine.mark_thread_read(CHANNEL, "1", 50).await.is_err());
    let stored = engine.store().thread_state(CHANNEL, "1").unwrap().unwrap();
    assert_eq!(
        (stored.seen_reply_id, stored.unread_after),
        (Some(9), Some(40))
    );

    engine.mark_thread_read(CHANNEL, "1", 50).await.unwrap();
    let stored = engine.store().thread_state(CHANNEL, "1").unwrap().unwrap();
    assert_eq!(
        (stored.seen_reply_id, stored.unread_after),
        (Some(50), None)
    );
}

#[tokio::test]
async fn a_reply_sent_to_a_thread_of_a_channel_moves_its_markers_like_teams_web() {
    let fake = Arc::new(Fake::default());
    let engine = channel_engine(&fake).await;
    make_threaded(&engine);
    engine.fetch_newer(CHANNEL).await.unwrap();
    *fake.store_probe.lock().unwrap() = Some(engine.store().clone());
    let stored_before = engine.store().message_count(CHANNEL).unwrap();

    // For the thread and the channel: through chatsvc, `rclch` ends with the id it was sent with.
    let shared = MessageExtras {
        share_in_main: true,
        ..Default::default()
    };
    let sent = engine
        .send_message_with_extras(CHANNEL, "<p>yes</p>", Some("m0030"), &[], &shared)
        .await
        .unwrap();
    let sent_with = fake.chatsvc_client_ids.lock().unwrap()[0].clone().unwrap();
    let calls = thread_calls(&fake);
    assert_eq!(calls.len(), 2, "{calls:?}");
    assert!(calls[0].starts_with(&format!("thread read {CHANNEL} m0030 ch ")));
    let horizon = calls[1].strip_prefix(&format!("rclch {CHANNEL} ")).unwrap();
    assert_eq!(horizon.split(';').nth(2), Some(sent_with.as_str()));
    let stored = engine
        .store()
        .thread_state(CHANNEL, "m0030")
        .unwrap()
        .unwrap();
    assert!(stored.seen_reply_id.is_some() && stored.unread_after.is_none());
    assert_eq!(
        sent.message_id.parse::<i64>().ok().or(stored.seen_reply_id),
        stored.seen_reply_id
    );
    // The markers went out before the reply was stored, so it is never shown twice.
    assert_eq!(
        fake.stored_at_reply_chain_write.lock().unwrap().first(),
        Some(&stored_before)
    );
    // The reply is a post of the channel too: its horizon moves past it, as Teams web does.
    let channel_horizon = fake
        .calls()
        .into_iter()
        .find(|call| call.starts_with(&format!("read horizon {CHANNEL} ")))
        .expect("the channel horizon is written");
    let parts: Vec<&str> = channel_horizon
        .rsplit(' ')
        .next()
        .unwrap()
        .split(';')
        .collect();
    assert_eq!(parts[2], sent_with);
    let reply_at = engine
        .store()
        .messages_by_id(CHANNEL, std::slice::from_ref(&sent.message_id))
        .unwrap()[&sent.message_id]
        .created_at
        .timestamp_millis();
    assert_eq!(parts[0], (reply_at + 1).to_string());

    // A caller's own client message id is the one Teams gets.
    let own = MessageExtras {
        share_in_main: true,
        client_message_id: Some("own-id".into()),
        ..Default::default()
    };
    engine
        .send_message_with_extras(CHANNEL, "<p>again</p>", Some("m0030"), &[], &own)
        .await
        .unwrap();
    assert!(thread_calls(&fake).last().unwrap().ends_with(";own-id"));

    // For the thread only: through Graph, which has no id for the third part.
    engine
        .send_message_with_extras(
            CHANNEL,
            "<p>no</p>",
            Some("m0030"),
            &[],
            &MessageExtras::default(),
        )
        .await
        .unwrap();
    assert!(fake.calls().contains(&"reply to m0030".to_owned()));
    assert!(thread_calls(&fake).last().unwrap().ends_with(";0"));
    assert_eq!(
        fake.calls()
            .iter()
            .filter(|call| call.starts_with("read horizon "))
            .count(),
        2,
        "the two replies that went to the channel; the Graph one writes none"
    );
}

#[tokio::test]
async fn a_quoted_reply_in_a_threads_channel_moves_the_markers_too() {
    let fake = Arc::new(Fake::default());
    let engine = channel_engine(&fake).await;
    make_threaded(&engine);
    engine.fetch_newer(CHANNEL).await.unwrap();

    // Quoted, for the thread only: `{ch}` and `rclch` with the id it was sent with.
    engine
        .reply_in_thread_with_extras(
            CHANNEL,
            &["m0030"],
            Some("m0030"),
            "hello",
            &[],
            &MessageExtras::default(),
        )
        .await
        .unwrap();
    let calls = thread_calls(&fake);
    assert_eq!(calls.len(), 2, "{calls:?}");
    assert!(calls[0].starts_with(&format!("thread read {CHANNEL} m0030 ch ")));
    let sent_with = fake.chatsvc_client_ids.lock().unwrap()[0].clone().unwrap();
    assert!(calls[1].ends_with(&format!(";{sent_with}")));
    assert!(
        fake.calls()
            .iter()
            .all(|call| !call.starts_with("read horizon "))
    );

    // Quoted, for thread and channel: the channel horizon as well.
    let shared = MessageExtras {
        share_in_main: true,
        ..Default::default()
    };
    engine
        .reply_in_thread_with_extras(CHANNEL, &["m0030"], Some("m0030"), "again", &[], &shared)
        .await
        .unwrap();
    assert!(
        fake.calls()
            .iter()
            .any(|call| call.starts_with("read horizon "))
    );
}

#[tokio::test]
async fn a_quoted_reply_in_a_posts_channel_writes_no_thread_marker() {
    let fake = Arc::new(Fake::default());
    let engine = channel_engine(&fake).await;
    engine.fetch_newer(CHANNEL).await.unwrap();
    engine
        .reply_in_thread_with_extras(
            CHANNEL,
            &["m0030"],
            Some("m0030"),
            "hello",
            &[],
            &MessageExtras::default(),
        )
        .await
        .unwrap();
    assert!(thread_calls(&fake).is_empty());
}

#[tokio::test]
async fn a_failed_marker_write_after_a_reply_keeps_the_send_successful() {
    let fake = Arc::new(Fake::default());
    let engine = channel_engine(&fake).await;
    make_threaded(&engine);
    engine.fetch_newer(CHANNEL).await.unwrap();
    *fake.next_thread_read_error.lock().unwrap() = Some(Error::Unsupported("refused"));
    let sent = engine
        .send_message_with_extras(
            CHANNEL,
            "<p>yes</p>",
            Some("m0030"),
            &[],
            &MessageExtras::default(),
        )
        .await;
    assert!(sent.is_ok(), "{sent:?}");
    assert!(thread_calls(&fake).is_empty());
    assert_eq!(engine.store().thread_state(CHANNEL, "m0030").unwrap(), None);
}

#[tokio::test]
async fn a_reply_in_a_chat_thread_writes_no_read_marker() {
    let fake = Arc::new(Fake::default());
    let engine = chat_engine(&fake, small_pages()).await;
    engine
        .send_message(CHAT, "yes", Some("1700"))
        .await
        .unwrap();
    let shared = MessageExtras {
        share_in_main: true,
        ..Default::default()
    };
    engine
        .send_message_with_extras(CHAT, "<p>yes</p>", Some("1700"), &[], &shared)
        .await
        .unwrap();
    assert!(thread_calls(&fake).is_empty(), "{:?}", fake.calls());
}
#[tokio::test]
async fn pinning_announces_in_chats() {
    let fake = Arc::new(Fake::default());
    let engine = channel_engine(&fake).await;
    *fake.chats.lock().unwrap() = vec![chat(CHAT, Some("Planning"), 5, 5, ME, false)];
    engine.refresh_sidebar().await.unwrap();
    let mut events = engine.subscribe();
    engine.pin_message(CHAT, "5").await.unwrap();
    assert_eq!(
        events.try_recv().unwrap(),
        CoreEvent::PinsChanged {
            conversation_id: CHAT.to_owned()
        }
    );
    engine
        .unpin_message(CHAT, "5", Some("folder-1"))
        .await
        .unwrap();
    assert_eq!(
        fake.calls().last().unwrap(),
        &format!("unpin {CHAT} 5 Some(\"folder-1\")")
    );
}
#[tokio::test]
async fn channel_pins_use_the_post_pin_routes_of_the_team_thread() {
    let fake = Arc::new(Fake::default());
    let engine = channel_engine(&fake).await;
    engine.fetch_newer(CHANNEL).await.unwrap();
    let pins = engine.pinbar(CHANNEL).await.unwrap().messages;
    assert_eq!(pins[0].message_id, "30");
    assert_eq!(
        fake.calls().last().unwrap(),
        &format!("channel pins {CHANNEL} {CHANNEL}")
    );
    let mut events = engine.subscribe();
    engine.pin_message(CHANNEL, "30").await.unwrap();
    assert_eq!(
        fake.calls().last().unwrap(),
        &format!("post pin {CHANNEL} {CHANNEL} 30 true")
    );
    assert_eq!(
        events.try_recv().unwrap(),
        CoreEvent::PinsChanged {
            conversation_id: CHANNEL.to_owned()
        }
    );
    engine.unpin_message(CHANNEL, "30", None).await.unwrap();
    assert_eq!(
        fake.calls().last().unwrap(),
        &format!("post pin {CHANNEL} {CHANNEL} 30 false")
    );
}
#[tokio::test]
async fn channel_mentions_follow_the_activity_feed_and_mark_all_as_read() {
    let fake = Arc::new(Fake::default());
    let newer_activity = chrono::Utc::now().timestamp_millis() + 60_000;
    fake.read_states.lock().unwrap().push((
        CHANNEL.to_owned(),
        chatsvc::ReadHorizon {
            consumed_until_ms: 5,
            last_message_ms: newer_activity,
            last_message_from: Some("8:orgid:user-ada".to_owned()),
            ..chatsvc::ReadHorizon::default()
        },
    ));
    let mention = |activity_id: &str, subtype: &str, timestamp_ms| chatsvc::ActivityItem {
        message_id: activity_id.to_owned(),
        activity_id: activity_id.to_owned(),
        activity_type: "mention".to_owned(),
        activity_subtype: subtype.to_owned(),
        source_thread_id: CHANNEL.to_owned(),
        timestamp_ms,
        version_ms: timestamp_ms,
        ..chatsvc::ActivityItem::default()
    };
    fake.activity_feed.lock().unwrap().items = vec![
        mention("1", "person", 8),
        mention("2", "team", newer_activity),
    ];
    let engine = channel_engine(&fake).await;
    engine.refresh_sidebar().await.unwrap();
    let mentions = engine.store().sidebar().unwrap().teams[0].channel_mentions(CHANNEL);
    assert_eq!((mentions.personal, mentions.team), (1, 1));

    engine.mark_all_channels_read().await.unwrap();

    assert_eq!(fake.calls().last().unwrap(), "mark all channels read");
    assert!(engine.store().channel(CHANNEL).unwrap().unwrap().unread);
    let mentions = engine.store().sidebar().unwrap().teams[0].channel_mentions(CHANNEL);
    assert_eq!((mentions.personal, mentions.team), (0, 1));
    engine.refresh_sidebar().await.unwrap();
    assert!(engine.store().channel(CHANNEL).unwrap().unwrap().unread);
    let mentions = engine.store().sidebar().unwrap().teams[0].channel_mentions(CHANNEL);
    assert_eq!((mentions.personal, mentions.team), (0, 1));
}
#[tokio::test]
async fn activity_feed_is_stored_and_marked_read_like_teams() {
    let fake = Arc::new(Fake::default());
    let engine = channel_engine(&fake).await;
    let mut events = engine.subscribe();
    *fake.activity_feed.lock().unwrap() = chatsvc::ActivitySnapshot {
        items: vec![chatsvc::ActivityItem {
            message_id: "1791368000001".to_owned(),
            activity_type: "reactionInChat".to_owned(),
            source_thread_id: CHAT.to_owned(),
            timestamp_ms: 20,
            version_ms: 20,
            ..chatsvc::ActivityItem::default()
        }],
        horizons: chatsvc::ActivityHorizons {
            seen_ms: 10,
            bookmark_ms: 5,
        },
    };
    engine.refresh_sidebar().await.unwrap();
    assert!(
        std::iter::from_fn(|| events.try_recv().ok())
            .any(|event| event == CoreEvent::ActivityChanged)
    );
    let stored = teams_core::stored_activity_feed(engine.store()).unwrap();
    assert!(stored.counts_for_bell(&stored.items[0]));

    engine.mark_activity_read("1791368000001").await.unwrap();
    assert_eq!(fake.calls().last().unwrap(), "activity read 1791368000001");
    let stored = teams_core::stored_activity_feed(engine.store()).unwrap();
    assert!(stored.is_read(&stored.items[0]));
    engine.refresh_sidebar().await.unwrap();
    let stored = teams_core::stored_activity_feed(engine.store()).unwrap();
    assert!(
        stored.is_read(&stored.items[0]),
        "a fetch from before the PUT keeps the local mark"
    );

    stored_feed_unread(&fake, &engine).await;
    engine.mark_all_activity_read().await.unwrap();
    assert_eq!(fake.calls().last().unwrap(), "activity all read");
    let stored = teams_core::stored_activity_feed(engine.store()).unwrap();
    assert!(stored.is_read(&stored.items[0]));

    engine.mark_activity_unread("1791368000001").await.unwrap();
    let stored = teams_core::stored_activity_feed(engine.store()).unwrap();
    assert!(!stored.is_read(&stored.items[0]));
    engine.remove_activity("1791368000001").await.unwrap();
    assert_eq!(
        fake.calls().last().unwrap(),
        "activity removed 1791368000001"
    );
    engine.refresh_sidebar().await.unwrap();
    let stored = teams_core::stored_activity_feed(engine.store()).unwrap();
    assert!(
        stored.items.is_empty(),
        "a fetch from before the DELETE does not bring it back"
    );
}

#[tokio::test]
async fn deleting_a_call_names_all_its_messages() {
    let fake = Arc::new(Fake::default());
    let engine = channel_engine(&fake).await;
    let messages = ["1".to_owned(), "2".to_owned()];
    engine.delete_call_log(&messages).await.unwrap();
    assert_eq!(fake.calls().last().unwrap(), "call deleted 1 2");
}

async fn stored_feed_unread(fake: &Arc<Fake>, engine: &SyncEngine<Handle>) {
    fake.activity_feed.lock().unwrap().items[0].read_flag = true;
    engine.refresh_sidebar().await.unwrap();
    fake.activity_feed.lock().unwrap().items[0].read_flag = false;
    engine.refresh_sidebar().await.unwrap();
    let stored = teams_core::stored_activity_feed(engine.store()).unwrap();
    assert!(!stored.is_read(&stored.items[0]));
}
#[tokio::test]
async fn pin_events_become_core_events() {
    let fake = Arc::new(Fake::default());
    let engine = chat_engine(&fake, small_pages()).await;
    let mut events = engine.subscribe();
    let mut event = read_event(Some(CHAT));
    engine.handle_pin_event(&event);
    assert!(events.try_recv().is_err());
    event.kind = chatsvc::EventKind::PinsChanged;
    engine.handle_pin_event(&event);
    assert_eq!(
        events.try_recv().unwrap(),
        CoreEvent::PinsChanged {
            conversation_id: CHAT.to_owned()
        }
    );
}
#[tokio::test]
async fn message_links_resolve_chat_notes_and_channel() {
    let fake = Arc::new(Fake::default());
    let engine = channel_engine(&fake).await;
    *fake.chats.lock().unwrap() = vec![chat(CHAT, Some("Planning"), 5, 5, ME, false)];
    engine.refresh_sidebar().await.unwrap();
    assert_eq!(
        engine.message_link(CHAT, "5").await.unwrap(),
        teams_core::chat_message_link(CHAT, "5", None)
    );
    engine.fetch_newer(CHANNEL).await.unwrap();
    let root = engine.open_conversation(CHANNEL).unwrap()[0].clone();
    assert_eq!(
        engine
            .message_link(CHANNEL, &root.message_id)
            .await
            .unwrap(),
        teams_core::channel_message_link(&teams_core::ChannelLinkInput {
            tenant_id: "tenant-1".into(),
            group_id: "team-1".into(),
            channel_id: CHANNEL.into(),
            team_name: "Squad".into(),
            channel_name: "General".into(),
            root_id: root.message_id.clone(),
            message_id: root.message_id.clone(),
            created_ms: root.created_at.timestamp_millis(),
        })
    );
}
#[tokio::test]
async fn chat_translation_goes_out_in_batches_of_thirty() {
    let fake = Arc::new(Fake::default());
    let engine = chat_engine(&fake, small_pages()).await;
    fake.set_chat_messages(vec![message(1, 1, "<p>eins</p>")]);
    engine.fetch_newer(CHAT).await.unwrap();
    let ids: Vec<String> = (0..31).map(|index| format!("m{index:04}")).collect();
    let translations = engine
        .translate_messages(CHAT, &ids, "en", &teams_core::TranslationTrigger::OnDemand)
        .await
        .unwrap();
    assert_eq!(translations.len(), 31);
    assert_eq!(
        *fake.translate_calls.lock().unwrap(),
        [format!("chat {CHAT} en 30"), format!("chat {CHAT} en 1")]
    );
}
#[tokio::test]
async fn channel_translation_groups_messages_by_thread_root() {
    let fake = Arc::new(Fake::default());
    let engine = channel_engine(&fake).await;
    engine.fetch_newer(CHANNEL).await.unwrap();
    let root_id = engine.open_conversation(CHANNEL).unwrap()[0]
        .message_id
        .clone();
    let translations = engine
        .translate_messages(
            CHANNEL,
            std::slice::from_ref(&root_id),
            "fr",
            &teams_core::TranslationTrigger::OnDemand,
        )
        .await
        .unwrap();
    assert_eq!(translations.len(), 1);
    assert_eq!(
        *fake.translate_calls.lock().unwrap(),
        // The service names the team by its thread id, the General channel's id, not the group id.
        [format!("channel {CHANNEL} {CHANNEL} {root_id} fr 1")]
    );
}
#[tokio::test]
async fn channel_translation_names_the_team_by_its_general_channel() {
    const OTHER: &str = "19:other@thread.tacv2";
    let fake = Arc::new(Fake::default());
    let engine = channel_engine(&fake).await;
    engine
        .store()
        .upsert_channels(&[store::ChannelRecord {
            id: OTHER.to_owned(),
            team_id: "team-1".to_owned(),
            name: "Design".to_owned(),
            membership_type: Some("standard".to_owned()),
            last_message_at: None,
            unread: false,
        }])
        .unwrap();
    let message = teams_core::message_record(OTHER, &thread(30, 30, 1)).unwrap();
    let message_id = message.message_id.clone();
    engine.store().upsert_messages(&[message]).unwrap();

    engine
        .translate_messages(
            OTHER,
            std::slice::from_ref(&message_id),
            "fr",
            &teams_core::TranslationTrigger::OnDemand,
        )
        .await
        .unwrap();
    assert_eq!(
        *fake.translate_calls.lock().unwrap(),
        [format!("channel {CHANNEL} {OTHER} {message_id} fr 1")]
    );
}
#[tokio::test]
async fn translating_in_an_unknown_conversation_fails() {
    let fake = Arc::new(Fake::default());
    let engine = chat_engine(&fake, small_pages()).await;
    let outcome = engine
        .translate_messages(
            "19:nope@thread.v2",
            &["m1".to_owned()],
            "en",
            &teams_core::TranslationTrigger::OnDemand,
        )
        .await;
    assert!(matches!(
        outcome,
        Err(teams_core::Error::UnknownConversation(_))
    ));
}
fn forwarded_message(id: &str, minute: i64) -> Message {
    let content = json!({
        "originalMessageId": "orig-1",
        "originalMessageContent": "<p>original words</p>",
        "originalConversationId": "19:origin@thread.v2",
        "originalSentDateTime": base().to_rfc3339(),
        "originalMessageSender": {"user": {"id": "user-cleo", "displayName": null}},
    });
    serde_json::from_value(json!({
        "id": id,
        "messageType": "message",
        "createdDateTime": (base() + Duration::minutes(minute)).to_rfc3339(),
        "from": {"user": {"id": ME, "displayName": null}},
        "body": {"contentType": "html", "content": "<attachment id=\"orig-1\"></attachment>"},
        "attachments": [{
            "id": "orig-1",
            "contentType": "forwardedMessageReference",
            "content": content.to_string(),
        }],
    }))
    .unwrap()
}
#[tokio::test]
async fn a_forward_cached_without_its_content_is_read_again_once() {
    let fake = Arc::new(Fake::default());
    *fake.chats.lock().unwrap() = vec![chat(CHAT, Some("Planning"), 5, 5, ME, false)];
    let store = Arc::new(Store::open_in_memory().unwrap());
    let engine = SyncEngine::with_config(Handle(fake.clone()), store.clone(), small_pages());
    engine.refresh_sidebar().await.unwrap();
    let mut messages = numbered(11);
    messages.push(forwarded_message("m0000", 0));
    fake.set_chat_messages(messages);
    let mut stale = teams_core::message_record(CHAT, &forwarded_message("m0000", 0)).unwrap();
    stale.attachments_json = r#"[{"content_type":"forwardedMessageReference","name":null,"url":null,"text":null,"size":null,"quote":null,"id":"orig-1","content":null}]"#.to_owned();
    store.upsert_messages(&[stale]).unwrap();

    engine.fetch_newer(CHAT).await.unwrap();

    let healed = store
        .messages_by_id(CHAT, &["m0000".to_owned()])
        .unwrap()
        .remove("m0000")
        .unwrap();
    assert_eq!(teams_core::forwarded_texts(&healed), ["original words"]);
    let reads = |fake: &Fake| {
        fake.calls()
            .iter()
            .filter(|call| *call == "chat_message m0000")
            .count()
    };
    assert_eq!(reads(&fake), 1);
    engine.fetch_newer(CHAT).await.unwrap();
    assert_eq!(reads(&fake), 1);
}
#[tokio::test]
async fn server_search_is_anchored_to_my_user_and_tenant() {
    let fake = Arc::new(Fake::default());
    let engine = chat_engine(&fake, SyncConfig::default()).await;
    let search_session = substrate_search::SearchSession::new();
    engine
        .server_suggestions(&search_session, "ada")
        .await
        .unwrap();
    engine
        .server_suggestions(&search_session, "adam")
        .await
        .unwrap();
    let identities = fake.search_identities.lock().unwrap().clone();
    let expected = substrate_search::SearchIdentity {
        user_id: ME.to_owned(),
        tenant_id: "tenant-1".to_owned(),
    };
    assert_eq!(identities, [expected.clone(), expected]);
}
#[tokio::test]
async fn a_complete_email_finds_only_the_person_who_has_it() {
    let fake = Arc::new(Fake::default());
    let mut ada = directory_user("user-ada", "Ada Example");
    ada.mail = Some("ada@other.example".to_owned());
    let adam = directory_user("user-adam", "Adam Example");
    *fake.directory_users.lock().unwrap() = vec![adam, ada];
    let engine = chat_engine(&fake, SyncConfig::default()).await;
    let session = substrate_search::SearchSession::new();
    let ids = |people: Vec<substrate_search::SearchPerson>| -> Vec<_> {
        people.into_iter().map(|person| person.user_id).collect()
    };
    let ada_id = Some("user-ada".to_owned());
    // A mail contact without a user id does not stop the lookup.
    let contact = substrate_search::SearchPerson {
        email_addresses: vec!["ada@other.example".to_owned()],
        ..Default::default()
    };
    *fake.suggested_people.lock().unwrap() = vec![contact];

    let email = "Ada@Other.example ";
    assert_eq!(
        ids(engine.people_with_email(email).await.unwrap()),
        std::slice::from_ref(&ada_id)
    );
    let suggestions = engine.server_suggestions(&session, email).await.unwrap();
    assert_eq!(ids(suggestions.people), [ada_id, None]);
}
const STALE_FORWARD: &str = r#"[{"content_type":"forwardedMessageReference","name":null,"url":null,"text":null,"size":null,"quote":null,"id":"orig-1","content":null}]"#;
fn stale_forward(conversation_id: &str, message_id: &str, minute: i64) -> store::MessageRecord {
    let mut stale =
        teams_core::message_record(conversation_id, &forwarded_message(message_id, minute))
            .unwrap();
    stale.attachments_json = STALE_FORWARD.to_owned();
    stale
}
fn forwarded_message_without_original(id: &str, minute: i64) -> Message {
    let mut message = forwarded_message(id, minute);
    message.attachments[0].content = None;
    message
}
fn forward_state(
    store: &Store,
    conversation_id: &str,
    message_id: &str,
) -> teams_core::ForwardState {
    let record = store
        .messages_by_id(conversation_id, &[message_id.to_owned()])
        .unwrap()
        .remove(message_id)
        .unwrap();
    teams_core::forwards(&record)[0].state
}
#[tokio::test]
async fn a_forward_graph_returns_without_its_original_is_not_read_again() {
    let fake = Arc::new(Fake::default());
    *fake.chats.lock().unwrap() = vec![chat(CHAT, Some("Planning"), 5, 5, ME, false)];
    let store = Arc::new(Store::open_in_memory().unwrap());
    let engine = SyncEngine::with_config(Handle(fake.clone()), store.clone(), small_pages());
    engine.refresh_sidebar().await.unwrap();
    let mut messages = numbered(11);
    messages.push(forwarded_message_without_original("m0000", 0));
    fake.set_chat_messages(messages);
    store
        .upsert_messages(&[stale_forward(CHAT, "m0000", 0)])
        .unwrap();
    assert_eq!(
        forward_state(&store, CHAT, "m0000"),
        teams_core::ForwardState::Loading
    );

    engine.fetch_newer(CHAT).await.unwrap();

    assert_eq!(
        forward_state(&store, CHAT, "m0000"),
        teams_core::ForwardState::Unavailable
    );
    let next_session = SyncEngine::with_config(Handle(fake.clone()), store.clone(), small_pages());
    next_session.fetch_newer(CHAT).await.unwrap();
    let reads = fake
        .calls()
        .iter()
        .filter(|call| *call == "chat_message m0000")
        .count();
    assert_eq!(reads, 1);
}
#[tokio::test]
async fn the_background_heal_reads_the_newest_chat_first_and_skips_healthy_chats() {
    const OLDER: &str = "19:older@thread.v2";
    const HEALTHY: &str = "19:healthy@thread.v2";
    let fake = Arc::new(Fake::default());
    *fake.chats.lock().unwrap() = vec![
        chat(OLDER, Some("Older"), 2, 2, ME, false),
        chat(CHAT, Some("Newer"), 9, 9, ME, false),
        chat(HEALTHY, Some("Healthy"), 12, 12, ME, false),
    ];
    let store = Arc::new(Store::open_in_memory().unwrap());
    let engine = SyncEngine::with_config(Handle(fake.clone()), store.clone(), small_pages());
    engine.refresh_sidebar().await.unwrap();
    fake.set_chat_messages(vec![
        forwarded_message("f-older", 1),
        forwarded_message("f-newer", 8),
    ]);
    let healthy = teams_core::message_record(HEALTHY, &forwarded_message("f-healthy", 11)).unwrap();
    store
        .upsert_messages(&[
            stale_forward(OLDER, "f-older", 1),
            stale_forward(CHAT, "f-newer", 8),
            healthy,
        ])
        .unwrap();
    let mut events = engine.subscribe();

    engine.heal_all_forwards(std::time::Duration::ZERO).await;

    let reads: Vec<String> = fake
        .calls()
        .into_iter()
        .filter(|call| call.starts_with("chat_message "))
        .collect();
    assert_eq!(reads, ["chat_message f-newer", "chat_message f-older"]);
    assert_eq!(
        forward_state(&store, OLDER, "f-older"),
        teams_core::ForwardState::Ready
    );
    let mut changed = Vec::new();
    while let Ok(event) = events.try_recv() {
        if let CoreEvent::MessagesChanged { conversation_id } = event {
            changed.push(conversation_id);
        }
    }
    assert_eq!(changed, [CHAT, OLDER]);
}
pub(crate) fn own_note(id: u32, minute: i64, body: &str) -> Message {
    serde_json::from_value(json!({
        "id": format!("m{id:04}"),
        "messageType": "message",
        "createdDateTime": (base() + Duration::minutes(minute)).to_rfc3339(),
        "from": {"user": {"id": ME, "displayName": "Me Myself"}},
        "body": {"contentType": "html", "content": body},
    }))
    .unwrap()
}
pub(crate) fn list_notes_chat(fake: &Fake, last_minute: i64) {
    let last_message_ms = (base() + Duration::minutes(last_minute)).timestamp_millis();
    *fake.read_states.lock().unwrap() = vec![(
        NOTES_CHAT_ID.to_owned(),
        chatsvc::ReadHorizon {
            consumed_until_ms: last_message_ms,
            last_message_ms,
            last_message_from: Some(format!("8:orgid:{ME}")),
            ..chatsvc::ReadHorizon::default()
        },
    )];
}
#[tokio::test]
async fn the_notes_chat_comes_from_chatsvc_with_its_newest_message_sorted_by_time() {
    let fake = Arc::new(Fake::default());
    *fake.chats.lock().unwrap() = vec![
        chat("19:old@thread.v2", Some("Old"), 5, 5, "user-ada", false),
        chat("19:new@thread.v2", Some("New"), 50, 50, "user-ada", false),
    ];
    list_notes_chat(&fake, 20);
    fake.set_chat_messages(vec![
        own_note(1, 10, "<p>first</p>"),
        own_note(2, 20, "<p>plan</p>"),
    ]);
    let engine = engine_with(&fake, small_pages());

    engine.refresh_sidebar().await.unwrap();

    let sidebar = engine.sidebar().unwrap();
    let order: Vec<&str> = sidebar.chats.iter().map(|chat| chat.id.as_str()).collect();
    assert_eq!(
        order,
        ["19:new@thread.v2", NOTES_CHAT_ID, "19:old@thread.v2"]
    );
    let notes = &sidebar.chats[1];
    assert_eq!(notes.title, "Me Myself (You)");
    assert_eq!(notes.kind, "oneOnOne");
    assert_eq!(notes.last_message_preview.as_deref(), Some("plan"));
    assert_eq!(notes.last_message_sender_id.as_deref(), Some(ME));
    assert!(!notes.unread);
    assert_eq!(notes.members.len(), 1);
    assert_eq!(notes.members[0].user_id.as_deref(), Some(ME));
    assert_eq!(engine.open_conversation(NOTES_CHAT_ID).unwrap().len(), 2);
    assert_eq!(*fake.single_chat_calls.lock().unwrap(), 0);

    let message_reads = *fake.chat_calls.lock().unwrap();
    engine.refresh_sidebar_full().await.unwrap();
    let notes = engine.store().chat(NOTES_CHAT_ID).unwrap().unwrap();
    assert_eq!(notes.last_message_preview.as_deref(), Some("plan"));
    assert_eq!(*fake.chat_calls.lock().unwrap(), message_reads);
}
#[tokio::test]
async fn a_new_note_refreshes_the_line_and_an_unlisted_notes_chat_leaves_the_sidebar() {
    let fake = Arc::new(Fake::default());
    *fake.notes_placeholder.lock().unwrap() = true;
    list_notes_chat(&fake, 20);
    fake.set_chat_messages(vec![own_note(1, 20, "<p>plan</p>")]);
    let engine = engine_with(&fake, small_pages());
    engine.refresh_sidebar().await.unwrap();

    list_notes_chat(&fake, 30);
    fake.set_chat_messages(vec![
        own_note(1, 20, "<p>plan</p>"),
        own_note(2, 30, "<p>later</p>"),
    ]);
    engine.refresh_sidebar().await.unwrap();
    let notes = engine.store().chat(NOTES_CHAT_ID).unwrap().unwrap();
    assert_eq!(notes.last_message_preview.as_deref(), Some("later"));

    fake.read_states.lock().unwrap().clear();
    engine.refresh_sidebar().await.unwrap();
    let placeholder = engine.store().chat(NOTES_CHAT_ID).unwrap().unwrap();
    assert_eq!(placeholder.title, "Me Myself (You)");
    assert_eq!(placeholder.last_message_at, None);
    assert_eq!(placeholder.last_message_preview, None);

    fake.hidden_states
        .lock()
        .unwrap()
        .push((NOTES_CHAT_ID.to_owned(), true));
    engine.refresh_sidebar().await.unwrap();
    assert!(engine.store().chat(NOTES_CHAT_ID).unwrap().is_none());
}
#[tokio::test]
async fn marking_an_own_note_unread_sets_the_chatsvc_bookmark_and_reading_clears_it() {
    let fake = Arc::new(Fake::default());
    *fake.chats.lock().unwrap() = vec![chat(CHAT, Some("Planning"), 5, 5, ME, false)];
    list_notes_chat(&fake, 20);
    fake.set_chat_messages(vec![own_note(1, 20, "<p>plan</p>")]);
    let engine = engine_with(&fake, small_pages());
    engine.refresh_sidebar().await.unwrap();

    engine.mark_unread(NOTES_CHAT_ID).await.unwrap();
    engine.mark_read(NOTES_CHAT_ID).await.unwrap();

    let arrived_ms = (base() + Duration::minutes(20)).timestamp_millis();
    let calls = fake.calls();
    let bookmarks: Vec<&String> = calls
        .iter()
        .filter(|call| call.starts_with("read bookmark "))
        .collect();
    assert_eq!(bookmarks.len(), 2, "{calls:?}");
    let marked = bookmarks[0]
        .strip_prefix("read bookmark 48:notes ")
        .unwrap();
    let fields: Vec<&str> = marked.split(';').collect();
    assert_eq!(fields[0], (arrived_ms - 1).to_string());
    assert_eq!(fields[2], "m0001");
    let cleared = bookmarks[1]
        .strip_prefix("read bookmark 48:notes ")
        .unwrap();
    assert!(
        cleared.starts_with("0;") && cleared.ends_with(";0"),
        "{cleared}"
    );
    assert!(
        !calls.iter().any(|call| call.starts_with("mark_unread")),
        "{calls:?}"
    );
}
#[tokio::test]
async fn marking_the_notes_chat_read_writes_its_read_horizon() {
    let fake = Arc::new(Fake::default());
    *fake.chats.lock().unwrap() = vec![chat(CHAT, Some("Planning"), 5, 5, ME, false)];
    list_notes_chat(&fake, 20);
    fake.set_chat_messages(vec![own_note(1, 20, "<p>plan</p>")]);
    let engine = engine_with(&fake, small_pages());
    engine.refresh_sidebar().await.unwrap();

    engine.mark_read(NOTES_CHAT_ID).await.unwrap();

    let calls = fake.calls();
    assert!(
        calls
            .iter()
            .any(|call| call.starts_with(&format!("read horizon {NOTES_CHAT_ID} "))),
        "{calls:?}"
    );
}
#[tokio::test]
async fn a_quoted_chat_reply_is_written_through_chatsvc_in_the_teams_shape() {
    let fake = Arc::new(Fake::default());
    fake.set_chat_messages(numbered(2));
    let engine = chat_engine(&fake, small_pages()).await;
    engine.fetch_newer(CHAT).await.unwrap();
    let extras = MessageExtras {
        importance: Some("high"),
        ..MessageExtras::default()
    };
    let sent = engine
        .reply_to_with_extras(
            CHAT,
            "m0001",
            "<p>thanks @Ada Example</p>",
            &[MentionInput::user("user-ada", "Ada Example")],
            &extras,
        )
        .await
        .unwrap();
    let (conversation_id, html, display_name, properties) =
        fake.chatsvc_posts.lock().unwrap().last().cloned().unwrap();
    assert_eq!(conversation_id, CHAT);
    assert_eq!(display_name, "Me Myself");
    let time = (base() + Duration::minutes(1)).timestamp_millis();
    let quote = format!(
        "<blockquote itemscope=\"\" itemtype=\"http://schema.skype.com/Reply\" itemid=\"m0001\"><strong itemprop=\"mri\" itemid=\"8:orgid:user-ada\">Ada Example</strong><span itemprop=\"time\" itemid=\"{time}\"></span><p itemprop=\"preview\">n1</p></blockquote>"
    );
    assert_eq!(
        html,
        format!(
            "{quote}<p>thanks <span itemscope=\"\" itemtype=\"http://schema.skype.com/Mention\" itemid=\"0\">Ada Example</span></p>"
        )
    );
    let mentions = json!([{
        "@type": "http://schema.skype.com/Mention",
        "itemid": "0",
        "mri": "8:orgid:user-ada",
        "mentionType": "person",
        "displayName": "Ada Example",
    }]);
    let quoted = json!([{"messageId": "m0001", "sender": "8:orgid:user-ada", "time": time}]);
    assert_eq!(
        properties,
        json!({
            "importance": "high",
            "links": "[]",
            "mentions": mentions.to_string(),
            "onbehalfof": null,
            "files": "[]",
            "qtdMsgs": quoted.to_string(),
            "formatVariant": "TEAMS",
        })
    );
    assert_eq!(sent.message_id, "1727203440000");
    assert_eq!(sent.reply_to_id, None);
    assert_eq!(sent.importance, store::MessageImportance::High);
    assert!(sent.body_html.starts_with(&quote));
    assert!(
        !fake
            .calls()
            .iter()
            .any(|call| call.starts_with("quote_reply"))
    );
}
#[tokio::test]
async fn a_reply_to_an_image_only_message_keeps_its_quote() {
    let fake = Arc::new(Fake::default());
    fake.set_chat_messages(vec![message(
        1,
        1,
        r#"<p><img src="https://graph.microsoft.com/v1.0/chats/x/messages/1/hostedContents/aWQ9/$value" alt="image"></p>"#,
    )]);
    let engine = chat_engine(&fake, small_pages()).await;
    engine.fetch_newer(CHAT).await.unwrap();
    engine
        .reply_to_with_extras(CHAT, "m0001", "<p>^</p>", &[], &MessageExtras::default())
        .await
        .unwrap();
    let (_, html, _, properties) = fake.chatsvc_posts.lock().unwrap().last().cloned().unwrap();
    assert!(
        html.contains("<p itemprop=\"preview\">\u{1F4F7}</p></blockquote><p>^</p>"),
        "{html}"
    );
    assert!(properties["qtdMsgs"].as_str().unwrap().contains("m0001"));
}
#[tokio::test]
async fn a_quoted_chat_reply_with_an_image_goes_through_chatsvc() {
    let fake = Arc::new(Fake::default());
    fake.set_chat_messages(numbered(2));
    let engine = chat_engine(&fake, small_pages()).await;
    engine.fetch_newer(CHAT).await.unwrap();
    let extras = MessageExtras {
        images: vec![HostedImage {
            content_type: "image/png".into(),
            bytes: Arc::new(vec![9]),
        }],
        ..MessageExtras::default()
    };
    engine
        .reply_to_with_extras(CHAT, "m0001", "look", &[], &extras)
        .await
        .unwrap();
    let posts = fake.chatsvc_posts.lock().unwrap();
    assert!(posts[0].1.starts_with("<blockquote"), "{}", posts[0].1);
    assert!(posts[0].1.contains("0-ams"));
}
#[tokio::test]
async fn a_reply_to_an_unknown_message_is_sent_without_a_quote() {
    let fake = Arc::new(Fake::default());
    fake.set_chat_messages(numbered(2));
    let engine = chat_engine(&fake, small_pages()).await;
    engine.fetch_newer(CHAT).await.unwrap();
    engine.reply_to(CHAT, "m7777", "hi").await.unwrap();
    assert_eq!(fake.chatsvc_posts.lock().unwrap()[0].1, "<p>hi</p>");
}
#[tokio::test]
async fn a_quoted_channel_reply_is_written_through_chatsvc_in_the_teams_quote_shape() {
    let fake = Arc::new(Fake::default());
    let engine = channel_engine(&fake).await;
    engine.fetch_newer(CHANNEL).await.unwrap();
    let sent = engine
        .reply_to_with_mentions(CHANNEL, "m0030", "answer", &[])
        .await
        .unwrap();
    assert!(!fake.calls().contains(&"reply to m0030".to_owned()));
    let (conversation_id, html, display_name, properties) =
        fake.chatsvc_posts.lock().unwrap().last().cloned().unwrap();
    assert_eq!(conversation_id, format!("{CHANNEL};messageid=m0030"));
    assert_eq!(display_name, "Me Myself");
    let time = (base() + Duration::minutes(30)).timestamp_millis();
    let quote = format!(
        "<blockquote itemscope=\"\" itemtype=\"http://schema.skype.com/Reply\" itemid=\"m0030\"><strong itemprop=\"mri\" itemid=\"8:orgid:user-ada\">Ada Example</strong><span itemprop=\"time\" itemid=\"{time}\"></span><p itemprop=\"preview\">root</p></blockquote>"
    );
    assert_eq!(html, format!("{quote}<p>answer</p>"));
    let quoted: serde_json::Value =
        serde_json::from_str(properties["qtdMsgs"].as_str().unwrap()).unwrap();
    assert_eq!(
        quoted,
        json!([{"messageId": "m0030", "sender": "8:orgid:user-ada", "time": time}])
    );
    assert_eq!(sent.message_id, "1727203440000");
    assert_eq!(sent.reply_to_id.as_deref(), Some("m0030"));
    assert!(sent.body_html.starts_with(&quote));
}

#[tokio::test]
async fn a_sent_message_is_cached_with_its_link_preview_at_once() {
    let fake = Arc::new(Fake::default());
    fake.set_chat_messages(numbered(2));
    let engine = chat_engine(&fake, small_pages()).await;
    engine.fetch_newer(CHAT).await.unwrap();
    let links_json = teams_core::LinkPreview {
        url: "https://example.com".to_owned(),
        title: Some("Example".to_owned()),
        description: Some("An example page".to_owned()),
        image_url: None,
        image_width: None,
        image_height: None,
    }
    .links_json();
    let extras = MessageExtras {
        links_json: Some(links_json.clone()),
        ..MessageExtras::default()
    };
    let sent = engine
        .send_message_with_extras(
            CHAT,
            "<p><a href=\"https://example.com\">https://example.com</a></p>",
            None,
            &[],
            &extras,
        )
        .await
        .unwrap();
    let cached = engine
        .store()
        .messages_by_id(CHAT, std::slice::from_ref(&sent.message_id))
        .unwrap()
        .remove(&sent.message_id)
        .unwrap();
    assert_eq!(cached.links_json, links_json);
    assert!(teams_core::link_preview(&cached).is_some());
}

#[tokio::test]
async fn a_notes_chat_without_a_thread_on_the_server_is_an_empty_history() {
    let fake = Arc::new(Fake::default());
    let engine = chat_engine(&fake, small_pages()).await;
    *fake.chat_thread_missing.lock().unwrap() = true;

    assert!(engine.load_older(NOTES_CHAT_ID).await.unwrap().is_empty());
    let state = engine.store().sync_state(NOTES_CHAT_ID).unwrap().unwrap();
    assert!(!state.has_more);
    // Any other chat still reports the failed read.
    assert!(engine.load_older(CHAT).await.is_err());
}

#[tokio::test]
async fn a_notes_chat_with_stored_history_keeps_it_open_when_the_thread_is_not_located() {
    let fake = Arc::new(Fake::default());
    let engine = chat_engine(&fake, small_pages()).await;
    fake.set_chat_messages(numbered(25));
    engine.fetch_newer(NOTES_CHAT_ID).await.unwrap();
    let before = engine.store().sync_state(NOTES_CHAT_ID).unwrap().unwrap();
    assert!(before.has_more);
    *fake.chat_thread_missing.lock().unwrap() = true;
    *fake.refused_chat_links.lock().unwrap() = Some(404);

    // The stored link is refused and dropped, then the walk from the newest page fails too.
    let _ = engine.load_older(NOTES_CHAT_ID).await;
    assert!(engine.load_older(NOTES_CHAT_ID).await.is_err());
    let after = engine.store().sync_state(NOTES_CHAT_ID).unwrap().unwrap();
    assert!(after.has_more);
}

#[tokio::test]
async fn a_cached_sent_note_keeps_a_failed_first_history_read_retryable() {
    let fake = Arc::new(Fake::default());
    let engine = chat_engine(&fake, small_pages()).await;
    engine
        .store()
        .upsert_messages(&[store::MessageRecord {
            conversation_id: NOTES_CHAT_ID.to_owned(),
            message_id: "sent-note".to_owned(),
            body_html: "<p>Saved note</p>".to_owned(),
            created_at: base(),
            ..store::MessageRecord::default()
        }])
        .unwrap();
    assert!(engine.store().sync_state(NOTES_CHAT_ID).unwrap().is_none());
    *fake.chat_thread_missing.lock().unwrap() = true;
    assert!(engine.load_older(NOTES_CHAT_ID).await.is_err());
}
