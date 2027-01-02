use std::collections::HashMap;

use chrono::{DateTime, TimeZone, Utc};
use rusqlite::Connection;
use store::{
    AvatarRecord, ChannelLayoutRecord, ChannelMentions, ChannelNotificationLevel,
    ChannelNotifications, ChannelReadState, ChannelRecord, ChannelTabRecord, ChatPreview,
    ChatRecord, FolderRecord, MemberRecord, MessageImportance, MessageRecord, MessageScope,
    ReadHorizonRecord, RecentScope, ReminderRecord, Store, SyncState, TeamLayoutRecord, TeamRecord,
    TeamRights, UNKNOWN_USER_NAME,
};

#[test]
fn a_system_event_keeps_the_previous_unread_state() {
    let store = Store::open_in_memory().unwrap();
    for (previous, expected) in [(true, true), (false, false)] {
        let id = format!("chat-{previous}");
        let mut seeded = chat(&id, "Planning", Some(at(5)));
        seeded.unread = previous;
        store.upsert_chats(&[seeded]).unwrap();

        let mut event = chat(&id, "Planning", Some(at(12)));
        event.unread = false;
        event.last_event_system = true;
        store.upsert_chats(&[event]).unwrap();
        assert_eq!(store.chat(&id).unwrap().unwrap().unread, expected);
    }
}

#[test]
fn a_chat_marked_as_unread_is_unread_after_any_last_event() {
    let store = Store::open_in_memory().unwrap();
    for system in [true, false] {
        let mut read = chat("chat", "Planning", Some(at(5)));
        read.last_read_at = Some(at(5));
        store.upsert_chats(&[read.clone()]).unwrap();

        read.last_read_at = Some(at(4));
        read.last_event_system = system;
        read.unread = true;
        read.marked_unread = true;
        store.upsert_chats(&[read]).unwrap();
        assert!(store.chat("chat").unwrap().unwrap().unread, "{system}");
        store.mark_chat_read("chat", at(5)).unwrap();
    }
}

#[test]
fn a_mark_as_unread_counts_from_its_message_when_a_newer_one_came_before_the_listing() {
    let store = Store::open_in_memory().unwrap();
    let mut read = chat("chat", "Planning", Some(at(11)));
    read.preview_at = Some(at(11));
    read.last_message_preview = Some("newest".into());
    read.last_read_at = Some(at(10));
    store.upsert_chats(&[read.clone()]).unwrap();

    let marked = ChatRecord {
        last_message_at: Some(at(10)),
        preview_at: Some(at(10)),
        last_message_preview: Some("older".into()),
        last_read_at: Some(at(4)),
        read_from_server: true,
        unread: true,
        marked_unread: true,
        ..read
    };
    store.upsert_chats(&[marked]).unwrap();
    let stored = store.chat("chat").unwrap().unwrap();
    assert!(stored.unread);
    assert_eq!(stored.last_read_at, Some(at(4)));
    assert_eq!(stored.last_message_preview.as_deref(), Some("newest"));
}

#[test]
fn a_system_event_keeps_an_unread_state_only_until_the_chat_was_read() {
    let store = Store::open_in_memory().unwrap();
    let seeded = |id: &str, unread: bool| {
        let mut chat = chat(id, "Planning", Some(at(5)));
        chat.unread = unread;
        chat.last_read_at = Some(at(3));
        store.upsert_chats(&[chat]).unwrap();
    };
    let call = |id: &str, read_at: u32, unread: bool| {
        let mut call = chat(id, "Planning", Some(at(12)));
        call.last_event_system = true;
        call.last_read_at = Some(at(read_at));
        call.unread = unread;
        store.upsert_chats(&[call]).unwrap();
        store.chat(id).unwrap().unwrap().unread
    };

    // Read past the message that made the chat unread, on another device: it is read.
    seeded("read", true);
    assert!(!call("read", 13, false));
    // Read before that message: it stays unread.
    seeded("unread", true);
    assert!(call("unread", 4, false));
    // A call never makes a chat unread.
    seeded("quiet", false);
    assert!(!call("quiet", 4, true));
}

#[test]
fn a_chat_picture_is_kept_until_a_source_that_knows_says_otherwise() {
    let store = Store::open_in_memory().unwrap();
    let picture =
        "https://eu-prod.asyncgw.teams.microsoft.com/v1/objects/0-a/views/avatar_fullsize";
    let mut listed = chat("chat-picture", "Planning", Some(at(5)));
    listed.picture_url = Some(picture.to_owned());
    listed.picture_known = true;
    listed.threaded = Some(true);
    listed.request = Some(true);
    store.upsert_chats(&[listed]).unwrap();
    assert_eq!(
        store
            .chat("chat-picture")
            .unwrap()
            .unwrap()
            .picture_url
            .as_deref(),
        Some(picture)
    );

    store
        .upsert_chats(&[chat("chat-picture", "Planning", Some(at(6)))])
        .unwrap();
    assert_eq!(
        store
            .chat("chat-picture")
            .unwrap()
            .unwrap()
            .picture_url
            .as_deref(),
        Some(picture)
    );

    let mut removed = chat("chat-picture", "Planning", Some(at(7)));
    removed.picture_known = true;
    store.upsert_chats(&[removed]).unwrap();
    let stored = store.chat("chat-picture").unwrap().unwrap();
    assert_eq!((stored.picture_url, stored.threaded), (None, Some(true)));
    assert_eq!(stored.request, Some(true));

    let mut accepted = chat("chat-picture", "Planning", Some(at(7)));
    accepted.request = Some(false);
    store.upsert_chats(&[accepted]).unwrap();
    let stored = store.chat("chat-picture").unwrap().unwrap();
    assert_eq!(stored.request, Some(false));
}

#[test]
fn a_call_event_keeps_the_previous_preview() {
    let store = Store::open_in_memory().unwrap();
    let mut seeded = chat("chat-call", "Planning", Some(at(5)));
    seeded.last_message_preview = Some("See you there".to_owned());
    seeded.last_message_sender_id = Some("user-ada".to_owned());
    seeded.last_message_sender_name = Some("Ada Example".to_owned());
    store.upsert_chats(&[seeded]).unwrap();

    let mut call = chat("chat-call", "Planning", Some(at(12)));
    call.last_event_system = true;
    call.keeps_stored_preview = true;
    store.upsert_chats(&[call]).unwrap();
    let stored = store.chat("chat-call").unwrap().unwrap();
    assert_eq!(
        stored.last_message_preview.as_deref(),
        Some("See you there")
    );
    assert_eq!(
        stored.last_message_sender_name.as_deref(),
        Some("Ada Example")
    );
    assert_eq!(stored.last_message_at, Some(at(12)));

    let mut recording = chat("chat-call", "Planning", Some(at(14)));
    recording.last_event_system = true;
    recording.last_message_preview = Some("Recording is ready".to_owned());
    store.upsert_chats(&[recording]).unwrap();
    let stored = store.chat("chat-call").unwrap().unwrap();
    assert_eq!(
        stored.last_message_preview.as_deref(),
        Some("Recording is ready")
    );
    assert_eq!(stored.last_message_sender_name, None);
}

fn at(minute: u32) -> DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, 10, 6, 9, minute, 0).unwrap()
}

fn chat(id: &str, title: &str, last: Option<DateTime<Utc>>) -> ChatRecord {
    ChatRecord {
        id: id.to_owned(),
        kind: "group".to_owned(),
        title: title.to_owned(),
        member_summary: "Ada Example, Bob Sample".to_owned(),
        last_message_at: last,
        last_read_at: Some(at(0)),
        unread: true,
        members: vec![
            MemberRecord {
                user_id: Some("user-ada".to_owned()),
                display_name: "Ada Example".to_owned(),
            },
            MemberRecord {
                user_id: None,
                display_name: "Bob Sample".to_owned(),
            },
        ],
        ..ChatRecord::default()
    }
}

fn message(conversation_id: &str, message_id: &str, minute: u32) -> MessageRecord {
    MessageRecord {
        conversation_id: conversation_id.to_owned(),
        message_id: message_id.to_owned(),
        reply_to_id: None,
        sender_id: Some("user-ada".to_owned()),
        sender_name: Some("Ada Example".to_owned()),
        created_at: at(minute),
        edited_at: None,
        deleted: false,
        body_html: format!("<p>message {message_id}</p>"),
        attachments_json: "[]".to_owned(),
        reactions_json: "[]".to_owned(),
        mentions_json: "[]".to_owned(),
        sender_application_id: None,
        links_json: "[]".to_owned(),
        subject: None,
        call_event_json: None,
        importance: MessageImportance::Normal,
        shared_in_main: false,
    }
}

#[test]
fn importance_round_trips_and_survives_an_upsert_without_one() {
    let store = Store::open_in_memory().unwrap();
    let urgent = MessageRecord {
        importance: MessageImportance::Urgent,
        ..message("c1", "m1", 1)
    };
    store
        .upsert_messages(std::slice::from_ref(&urgent))
        .unwrap();
    let found = store.messages_by_id("c1", &["m1".to_owned()]).unwrap();
    assert_eq!(found["m1"].importance, MessageImportance::Urgent);

    store.upsert_messages(&[message("c1", "m1", 1)]).unwrap();
    let found = store.messages_by_id("c1", &["m1".to_owned()]).unwrap();
    assert_eq!(found["m1"].importance, MessageImportance::Urgent);
}

#[test]
fn unread_marker_follows_the_last_message_from_others() {
    let store = Store::open_in_memory().unwrap();
    let important = MessageRecord {
        importance: MessageImportance::High,
        ..message("c1", "m2", 2)
    };
    store
        .upsert_messages(&[message("c1", "m1", 1), important])
        .unwrap();
    let marker = |after: Option<u32>, me: &str| {
        store
            .unread_last_message_importance("c1", after.map(at), me)
            .unwrap()
    };
    assert_eq!(marker(None, "me"), MessageImportance::High);
    assert_eq!(marker(Some(1), "me"), MessageImportance::High);
    assert_eq!(marker(Some(2), "me"), MessageImportance::Normal);
    assert_eq!(marker(None, "user-ada"), MessageImportance::Normal);

    store.upsert_messages(&[message("c1", "m3", 3)]).unwrap();
    assert_eq!(marker(None, "me"), MessageImportance::Normal);
}

#[test]
fn subject_round_trips_and_survives_an_upsert_without_one() {
    let store = Store::open_in_memory().unwrap();
    let post = MessageRecord {
        subject: Some("Release plan".to_owned()),
        ..message("c1", "m1", 1)
    };
    store.upsert_messages(std::slice::from_ref(&post)).unwrap();
    let found = store.messages_by_id("c1", &["m1".to_owned()]).unwrap();
    assert_eq!(found["m1"], post);

    store.upsert_messages(&[message("c1", "m1", 1)]).unwrap();
    let found = store.messages_by_id("c1", &["m1".to_owned()]).unwrap();
    assert_eq!(found["m1"].subject.as_deref(), Some("Release plan"));
}

#[test]
fn thread_messages_return_root_and_replies_oldest_first_beyond_any_page() {
    let store = Store::open_in_memory().unwrap();
    let reply = |id: &str, minute: u32, root: &str| MessageRecord {
        reply_to_id: Some(root.to_owned()),
        ..message("c1", id, minute)
    };
    store
        .upsert_messages(&[
            reply("r2", 30, "root"),
            message("c1", "root", 1),
            message("c1", "other", 2),
            reply("r1", 10, "root"),
            reply("o1", 11, "other"),
        ])
        .unwrap();
    let thread = store.thread_messages("c1", "root").unwrap();
    assert_eq!(ids(&thread), ["root", "r1", "r2"]);
}

#[test]
fn sender_application_round_trips() {
    let store = Store::open_in_memory().unwrap();
    let bot_message = MessageRecord {
        sender_application_id: Some("bot-guid".to_owned()),
        ..message("c1", "m1", 1)
    };
    store
        .upsert_messages(std::slice::from_ref(&bot_message))
        .unwrap();
    let found = store.messages_by_id("c1", &["m1".to_owned()]).unwrap();
    assert_eq!(found["m1"], bot_message);
}

#[test]
fn an_upsert_without_links_keeps_the_stored_links() {
    let store = Store::open_in_memory().unwrap();
    store.upsert_messages(&[message("c1", "m1", 1)]).unwrap();
    let links = r#"[{"url":"https://a.example"}]"#;
    assert!(store.set_message_links("c1", "m1", links).unwrap());
    assert!(!store.set_message_links("c1", "m1", links).unwrap());

    let edited = MessageRecord {
        body_html: "<p>edited</p>".to_owned(),
        ..message("c1", "m1", 1)
    };
    store.upsert_messages(&[edited]).unwrap();
    let found = store.messages_by_id("c1", &["m1".to_owned()]).unwrap();
    assert_eq!(found["m1"].links_json, links);
    assert_eq!(found["m1"].body_html, "<p>edited</p>");

    let replaced = MessageRecord {
        links_json: r#"[{"url":"https://b.example"}]"#.to_owned(),
        ..message("c1", "m1", 1)
    };
    store
        .upsert_messages(std::slice::from_ref(&replaced))
        .unwrap();
    let found = store.messages_by_id("c1", &["m1".to_owned()]).unwrap();
    assert_eq!(found["m1"].links_json, replaced.links_json);
}

#[test]
fn a_message_read_again_with_its_sync_state_writes_nothing_unless_it_changed() {
    let store = Store::open_in_memory().unwrap();
    let write = |messages: &[MessageRecord]| {
        store
            .upsert_messages_with_sync_state("c1", messages, false, |_, _, _| ())
            .unwrap()
            .1
    };
    let first = write(&[message("c1", "m1", 1)]);
    assert_eq!(first.added.len(), 1);
    assert!(
        store
            .set_message_links("c1", "m1", r#"[{"url":"https://a.example"}]"#)
            .unwrap()
    );

    // The read has no link previews, which the store keeps: nothing changed, though the stored
    // row no longer equals the read.
    let stored = store.messages_by_id("c1", &["m1".to_owned()]).unwrap();
    assert_ne!(stored["m1"], message("c1", "m1", 1));
    let again = write(&[message("c1", "m1", 1)]);
    assert!(again.added.is_empty() && again.updated.is_empty());

    let edited = MessageRecord {
        body_html: "<p>edited</p>".to_owned(),
        ..message("c1", "m1", 1)
    };
    let changed = write(&[edited]);
    assert!(changed.added.is_empty());
    assert_eq!(changed.updated.len(), 1);
}

#[test]
fn a_chat_write_says_whether_the_store_holds_the_chat_differently() {
    let store = Store::open_in_memory().unwrap();
    let chat = ChatRecord {
        id: "c1".to_owned(),
        title: "Plan".to_owned(),
        ..ChatRecord::default()
    };
    assert!(
        store
            .upsert_chats_changed(std::slice::from_ref(&chat))
            .unwrap()
    );
    assert!(
        !store
            .upsert_chats_changed(std::slice::from_ref(&chat))
            .unwrap()
    );
    // A picture from a listing that does not know it is not taken: nothing changed.
    let unknown_picture = ChatRecord {
        picture_url: Some("https://example.invalid/p.png".to_owned()),
        ..chat.clone()
    };
    assert!(!store.upsert_chats_changed(&[unknown_picture]).unwrap());
    let renamed = ChatRecord {
        title: "Planning".to_owned(),
        ..chat
    };
    assert!(store.upsert_chats_changed(&[renamed]).unwrap());
}

#[test]
fn an_older_page_does_not_replace_a_newer_version() {
    let store = Store::open_in_memory().unwrap();
    let edited = MessageRecord {
        edited_at: Some(at(30)),
        body_html: "<p>edited</p>".to_owned(),
        ..message("c1", "m1", 1)
    };
    let deleted = MessageRecord {
        deleted: true,
        body_html: String::new(),
        ..message("c1", "m2", 2)
    };
    store.upsert_messages(&[edited, deleted]).unwrap();

    // The older page still lists the original versions, plus one message new to the store.
    let kept = store
        .upsert_older_messages(&[
            message("c1", "m1", 1),
            message("c1", "m2", 2),
            message("c1", "m3", 3),
        ])
        .unwrap();
    let mut kept: Vec<String> = kept.into_iter().collect();
    kept.sort();
    assert_eq!(kept, ["m1", "m2"]);
    let ids_asked = ["m1".to_owned(), "m2".to_owned(), "m3".to_owned()];
    let found = store.messages_by_id("c1", &ids_asked).unwrap();
    assert_eq!(found["m1"].body_html, "<p>edited</p>");
    assert!(found["m2"].deleted);
    assert_eq!(found["m3"].body_html, "<p>message m3</p>");

    // A later edit on an older page still lands, and the plain upsert replaces as before.
    let later = MessageRecord {
        edited_at: Some(at(40)),
        body_html: "<p>edited again</p>".to_owned(),
        ..message("c1", "m1", 1)
    };
    assert!(store.upsert_older_messages(&[later]).unwrap().is_empty());
    let found = store.messages_by_id("c1", &ids_asked).unwrap();
    assert_eq!(found["m1"].body_html, "<p>edited again</p>");
    store.upsert_messages(&[message("c1", "m1", 1)]).unwrap();
    let found = store.messages_by_id("c1", &ids_asked).unwrap();
    assert_eq!(found["m1"].body_html, "<p>message m1</p>");
}

#[test]
fn new_messages_start_without_links() {
    let store = Store::open_in_memory().unwrap();
    store.upsert_messages(&[message("c1", "m1", 1)]).unwrap();
    let found = store.messages_by_id("c1", &["m1".to_owned()]).unwrap();
    assert_eq!(found["m1"].links_json, "[]");
}

fn ids(messages: &[MessageRecord]) -> Vec<&str> {
    messages
        .iter()
        .map(|message| message.message_id.as_str())
        .collect()
}

#[test]
fn chats_round_trip_with_members() {
    let store = Store::open_in_memory().unwrap();
    let original = chat("chat-1", "Planning", Some(at(5)));
    store.upsert_chats(std::slice::from_ref(&original)).unwrap();
    assert_eq!(store.chat("chat-1").unwrap(), Some(original));
    assert_eq!(store.chat("missing").unwrap(), None);
}

#[test]
fn bots_round_trip_beside_the_people_and_a_bot_chat_keeps_its_bot() {
    let store = Store::open_in_memory().unwrap();
    let mut group = chat("chat-group", "Planning", Some(at(5)));
    group.bots = vec![MemberRecord {
        user_id: Some("28:helper".to_owned()),
        display_name: "Helper".to_owned(),
    }];
    store.upsert_chats(std::slice::from_ref(&group)).unwrap();
    assert_eq!(store.chat("chat-group").unwrap(), Some(group));
    assert_eq!(store.recent_chats(10).unwrap()[0].bots.len(), 1);

    // Stored before the split, a 1:1 bot sits among the members and stays there.
    let mut direct = chat("chat-bot", "Helper", Some(at(6)));
    direct.kind = "oneOnOne".to_owned();
    direct.members.push(MemberRecord {
        user_id: Some("28:helper".to_owned()),
        display_name: "Helper".to_owned(),
    });
    store.upsert_chats(std::slice::from_ref(&direct)).unwrap();
    assert_eq!(store.chat("chat-bot").unwrap(), Some(direct));
}

#[test]
fn chat_upsert_replaces_fields_and_members() {
    let store = Store::open_in_memory().unwrap();
    store
        .upsert_chats(&[chat("chat-1", "Old", Some(at(1)))])
        .unwrap();
    let mut changed = chat("chat-1", "New", Some(at(9)));
    changed.members.truncate(1);
    changed.unread = false;
    store.upsert_chats(&[changed.clone()]).unwrap();
    assert_eq!(store.recent_chats(10).unwrap(), vec![changed]);
}

#[test]
fn chat_upsert_keeps_a_real_title_over_the_only_you_fallback() {
    let store = Store::open_in_memory().unwrap();
    store
        .upsert_chats(&[chat("chat-1", "Sample Bot", Some(at(1)))])
        .unwrap();
    store
        .upsert_chats(&[chat("chat-1", "(only you)", Some(at(2)))])
        .unwrap();
    assert_eq!(store.chat("chat-1").unwrap().unwrap().title, "Sample Bot");
    store
        .upsert_chats(&[chat("chat-2", "(only you)", Some(at(2)))])
        .unwrap();
    store
        .upsert_chats(&[chat("chat-2", "Sample Bot", Some(at(3)))])
        .unwrap();
    assert_eq!(store.chat("chat-2").unwrap().unwrap().title, "Sample Bot");
    store
        .upsert_chats(&[chat("chat-3", "?", Some(at(1)))])
        .unwrap();
    store
        .upsert_chats(&[chat("chat-3", UNKNOWN_USER_NAME, Some(at(2)))])
        .unwrap();
    assert_eq!(
        store.chat("chat-3").unwrap().unwrap().title,
        UNKNOWN_USER_NAME
    );
}

#[test]
fn recent_chats_are_newest_first_with_unknown_last() {
    let store = Store::open_in_memory().unwrap();
    store
        .upsert_chats(&[
            chat("old", "Old", Some(at(1))),
            chat("none", "None", None),
            chat("new", "New", Some(at(30))),
            chat("mid", "Mid", Some(at(10))),
        ])
        .unwrap();
    let recent = store.recent_chats(3).unwrap();
    let order: Vec<&str> = recent.iter().map(|chat| chat.id.as_str()).collect();
    assert_eq!(order, ["new", "mid", "old"]);
    assert_eq!(store.recent_chats(10).unwrap().last().unwrap().id, "none");
}

#[test]
fn messages_page_backwards_oldest_first() {
    let store = Store::open_in_memory().unwrap();
    let all: Vec<MessageRecord> = (1..=10)
        .map(|minute| message("chat-1", &format!("m{minute:02}"), minute))
        .collect();
    store.upsert_messages(&all).unwrap();
    store
        .upsert_messages(&[message("chat-2", "other", 5)])
        .unwrap();

    let newest = store.messages("chat-1", None, 4).unwrap();
    assert_eq!(ids(&newest), ["m07", "m08", "m09", "m10"]);

    let older = store
        .messages("chat-1", Some(newest[0].created_at), 4)
        .unwrap();
    assert_eq!(ids(&older), ["m03", "m04", "m05", "m06"]);

    let oldest = store
        .messages("chat-1", Some(older[0].created_at), 4)
        .unwrap();
    assert_eq!(ids(&oldest), ["m01", "m02"]);
    assert!(
        store
            .messages("chat-1", Some(oldest[0].created_at), 4)
            .unwrap()
            .is_empty()
    );
    assert_eq!(store.message_count("chat-1").unwrap(), 10);
}

#[test]
fn equal_timestamps_keep_a_stable_order() {
    let store = Store::open_in_memory().unwrap();
    store
        .upsert_messages(&[
            message("c", "b", 1),
            message("c", "a", 1),
            message("c", "c", 1),
        ])
        .unwrap();
    assert_eq!(
        ids(&store.messages("c", None, 10).unwrap()),
        ["a", "b", "c"]
    );
}

#[test]
fn message_upsert_updates_in_place() {
    let store = Store::open_in_memory().unwrap();
    let mut edited = message("c", "m1", 1);
    store
        .upsert_messages(std::slice::from_ref(&edited))
        .unwrap();
    edited.body_html = "<p>edited</p>".to_owned();
    edited.edited_at = Some(at(2));
    edited.reactions_json = r#"[{"type":"like"}]"#.to_owned();
    store
        .upsert_messages(std::slice::from_ref(&edited))
        .unwrap();

    let stored = store.messages("c", None, 10).unwrap();
    assert_eq!(stored, vec![edited.clone()]);
    let by_id = store
        .messages_by_id("c", &["m1".to_owned(), "nope".to_owned()])
        .unwrap();
    assert_eq!(by_id.len(), 1);
    assert_eq!(by_id["m1"], edited);
}

#[test]
fn deleted_flag_and_json_columns_round_trip() {
    let store = Store::open_in_memory().unwrap();
    let mut record = message("c", "m1", 1);
    record.deleted = true;
    record.reply_to_id = Some("m0".to_owned());
    record.attachments_json = r#"[{"name":"a.pdf"}]"#.to_owned();
    record.mentions_json = r#"[{"id":"u1","name":"Ada Example"}]"#.to_owned();
    store
        .upsert_messages(std::slice::from_ref(&record))
        .unwrap();
    assert_eq!(store.messages("c", None, 1).unwrap(), vec![record]);
}

#[test]
fn latest_thread_messages_return_the_root_and_the_newest_replies() {
    let store = Store::open_in_memory().unwrap();
    let message = |id: &str, reply_to: Option<&str>, minute: i64| MessageRecord {
        conversation_id: "ch".into(),
        message_id: id.into(),
        reply_to_id: reply_to.map(str::to_owned),
        created_at: chrono::DateTime::UNIX_EPOCH + chrono::Duration::minutes(minute),
        ..Default::default()
    };
    store
        .upsert_messages(&[
            message("root", None, 0),
            message("a", Some("root"), 1),
            MessageRecord {
                call_event_json: Some("{}".into()),
                ..message("ended", Some("root"), 1)
            },
            message("other", None, 2),
            message("b", Some("root"), 3),
            message("c", Some("root"), 4),
        ])
        .unwrap();
    let ids = |limit| -> Vec<String> {
        let found = store.latest_thread_messages("ch", "root", limit).unwrap();
        found.into_iter().map(|record| record.message_id).collect()
    };
    assert_eq!(ids(2), ["root", "b", "c"]);
    let notices = store.thread_call_notices("ch", "root").unwrap();
    assert_eq!(notices.len(), 1);
    assert_eq!(notices[0].message_id, "ended");
    assert_eq!(ids(10), ["root", "a", "ended", "b", "c"]);
    assert_eq!(store.reply_count("ch", "root").unwrap(), 3);
}

#[test]
fn thread_has_sender_checks_root_and_replies() {
    let store = Store::open_in_memory().unwrap();
    let mut reply = message("c", "r1", 2);
    reply.reply_to_id = Some("root".to_owned());
    reply.sender_id = Some("user-bob".to_owned());
    let mut other_reply = message("c", "r2", 3);
    other_reply.reply_to_id = Some("other".to_owned());
    other_reply.sender_id = Some("user-carl".to_owned());
    store
        .upsert_messages(&[message("c", "root", 1), reply, other_reply])
        .unwrap();
    assert!(store.thread_has_sender("c", "root", "user-ada").unwrap());
    assert!(store.thread_has_sender("c", "root", "user-bob").unwrap());
    assert!(!store.thread_has_sender("c", "root", "user-carl").unwrap());
    assert!(!store.thread_has_sender("d", "root", "user-ada").unwrap());
}

#[test]
fn sync_state_round_trip() {
    let store = Store::open_in_memory().unwrap();
    assert_eq!(store.sync_state("c").unwrap(), None);
    let state = SyncState {
        newest_seen: Some(at(9)),
        oldest_loaded: Some(at(1)),
        has_more: false,
        older_cursor: Some("https://graph.microsoft.com/v1.0/next".to_owned()),
        delta_link: Some("https://graph.microsoft.com/v1.0/delta".to_owned()),
    };
    store.set_sync_state("c", &state).unwrap();
    assert_eq!(store.sync_state("c").unwrap(), Some(state));
    let reset = SyncState {
        has_more: true,
        ..SyncState::default()
    };
    store.set_sync_state("c", &reset).unwrap();
    assert_eq!(store.sync_state("c").unwrap(), Some(reset));
}

#[test]
fn sync_state_updates_merge_concurrent_fields() {
    let store = Store::open_in_memory().unwrap();
    store.set_sync_state("c", &SyncState::default()).unwrap();
    let start = std::sync::Barrier::new(2);
    std::thread::scope(|scope| {
        let start = &start;
        let store = &store;
        scope.spawn(move || {
            start.wait();
            for _ in 0..50 {
                store
                    .update_sync_state("c", |state| {
                        state.newest_seen =
                            Some(state.newest_seen.unwrap_or(at(0)) + chrono::Duration::minutes(1));
                    })
                    .unwrap();
            }
        });
        scope.spawn(move || {
            start.wait();
            for _ in 0..50 {
                store
                    .update_sync_state("c", |state| {
                        state.oldest_loaded = Some(
                            state.oldest_loaded.unwrap_or(at(0)) - chrono::Duration::minutes(1),
                        );
                        state.older_cursor = Some("next-page".into());
                    })
                    .unwrap();
            }
        });
    });
    let state = store.sync_state("c").unwrap().unwrap();
    assert_eq!(
        state.newest_seen,
        Some(at(0) + chrono::Duration::minutes(50))
    );
    assert_eq!(
        state.oldest_loaded,
        Some(at(0) - chrono::Duration::minutes(50))
    );
    assert_eq!(state.older_cursor.as_deref(), Some("next-page"));
}

#[test]
fn sidebar_groups_channels_under_teams() {
    let store = Store::open_in_memory().unwrap();
    store
        .upsert_chats(&[chat("chat-1", "Planning", Some(at(5)))])
        .unwrap();
    store
        .upsert_teams(&[
            TeamRecord {
                id: "t2".to_owned(),
                name: "beta".to_owned(),
            },
            TeamRecord {
                id: "t1".to_owned(),
                name: "Alpha".to_owned(),
            },
        ])
        .unwrap();
    let channel = |id: &str, team_id: &str, name: &str| ChannelRecord {
        id: id.to_owned(),
        team_id: team_id.to_owned(),
        name: name.to_owned(),
        membership_type: Some("standard".to_owned()),
        last_message_at: None,
        unread: false,
    };
    store
        .upsert_channels(&[
            channel("c2", "t1", "Random"),
            channel("c1", "t1", "General"),
            channel("c3", "t2", "General"),
        ])
        .unwrap();

    let sidebar = store.sidebar().unwrap();
    assert_eq!(sidebar.chats.len(), 1);
    let team_names: Vec<&str> = sidebar
        .teams
        .iter()
        .map(|entry| entry.team.name.as_str())
        .collect();
    assert_eq!(team_names, ["Alpha", "beta"]);
    let alpha_channels: Vec<&str> = sidebar.teams[0]
        .channels
        .iter()
        .map(|entry| entry.name.as_str())
        .collect();
    assert_eq!(alpha_channels, ["General", "Random"]);
    assert_eq!(store.channel("c3").unwrap().unwrap().team_id, "t2");
}

#[test]
fn channel_upsert_keeps_known_last_message_time() {
    let store = Store::open_in_memory().unwrap();
    store
        .upsert_teams(&[TeamRecord {
            id: "t1".to_owned(),
            name: "A".to_owned(),
        }])
        .unwrap();
    let mut channel = ChannelRecord {
        id: "c1".to_owned(),
        team_id: "t1".to_owned(),
        name: "General".to_owned(),
        membership_type: None,
        last_message_at: Some(at(7)),
        unread: false,
    };
    store
        .upsert_channels(std::slice::from_ref(&channel))
        .unwrap();
    channel.last_message_at = None;
    store
        .upsert_channels(std::slice::from_ref(&channel))
        .unwrap();
    assert_eq!(
        store.channel("c1").unwrap().unwrap().last_message_at,
        Some(at(7))
    );
}

#[test]
fn channel_read_state_survives_a_metadata_refresh() {
    let store = Store::open_in_memory().unwrap();
    store
        .upsert_teams(&[TeamRecord {
            id: "t1".to_owned(),
            name: "A".to_owned(),
        }])
        .unwrap();
    let channel = ChannelRecord {
        id: "c1".to_owned(),
        team_id: "t1".to_owned(),
        name: "General".to_owned(),
        membership_type: None,
        last_message_at: None,
        unread: false,
    };
    store
        .upsert_channels(std::slice::from_ref(&channel))
        .unwrap();
    store
        .apply_channel_read_states(&[
            ChannelReadState {
                channel_id: "c1".to_owned(),
                unread: true,
                last_message_at: Some(at(9)),
                read_until: Some(at(7)),
            },
            ChannelReadState {
                channel_id: "unknown".to_owned(),
                unread: true,
                last_message_at: None,
                read_until: None,
            },
        ])
        .unwrap();
    store
        .upsert_channels(std::slice::from_ref(&channel))
        .unwrap();
    let stored = store.channel("c1").unwrap().unwrap();
    assert!(stored.unread);
    assert_eq!(stored.last_message_at, Some(at(9)));
    assert_eq!(store.channel_read_until("c1").unwrap(), Some(at(7)));
    assert_eq!(store.channel_read_until("unknown").unwrap(), None);
    assert!(store.channel("unknown").unwrap().is_none());

    store.mark_channel_read("c1").unwrap();
    assert!(!store.channel("c1").unwrap().unwrap().unread);
}

#[test]
fn pruning_removes_departed_teams_and_channels() {
    let store = Store::open_in_memory().unwrap();
    store
        .upsert_teams(&[
            TeamRecord {
                id: "t1".to_owned(),
                name: "A".to_owned(),
            },
            TeamRecord {
                id: "t2".to_owned(),
                name: "B".to_owned(),
            },
        ])
        .unwrap();
    let channel = |id: &str| ChannelRecord {
        id: id.to_owned(),
        team_id: "t1".to_owned(),
        name: id.to_owned(),
        membership_type: None,
        last_message_at: None,
        unread: false,
    };
    store
        .upsert_channels(&[channel("c1"), channel("c2")])
        .unwrap();
    store
        .upsert_messages(&[message("c1", "kept", 1), message("c2", "removed", 2)])
        .unwrap();
    assert_eq!(
        store
            .remove_channels_except("t1", &["c1".to_owned()])
            .unwrap(),
        1
    );
    assert_eq!(store.remove_teams_except(&["t1".to_owned()]).unwrap(), 1);
    let sidebar = store.sidebar().unwrap();
    assert_eq!(sidebar.teams.len(), 1);
    assert_eq!(sidebar.teams[0].channels.len(), 1);
    assert_eq!(
        ids_of(&store.search_messages("message", None, 1).unwrap()),
        ["kept"]
    );
}

#[test]
fn file_database_uses_wal_persists_and_migrates_once() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("nested").join("cache.sqlite3");
    {
        let store = Store::open(&path).unwrap();
        assert_eq!(store.schema_version().unwrap(), store::latest_version());
        store.upsert_messages(&[message("c", "m1", 1)]).unwrap();
    }
    let reopened = Store::open(&path).unwrap();
    assert_eq!(reopened.schema_version().unwrap(), store::latest_version());
    assert_eq!(reopened.message_count("c").unwrap(), 1);
    drop(reopened);
    let mode: String = rusqlite_open(&path)
        .pragma_query_value(None, "journal_mode", |row| row.get(0))
        .unwrap();
    assert_eq!(mode, "wal");
}

#[test]
fn additive_indexes_keep_the_previous_schema_version_and_stored_data() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("cache.sqlite3");
    {
        let store = Store::open(&path).unwrap();
        assert_eq!(store.schema_version().unwrap(), store::latest_version());
        store.upsert_messages(&[message("c", "m1", 1)]).unwrap();
    }
    let connection = rusqlite_open(&path);
    connection
        .execute_batch("DROP INDEX messages_by_thread; DROP INDEX messages_by_call_event; DROP INDEX messages_by_unread")
        .unwrap();
    drop(connection);
    let reopened = Store::open(&path).unwrap();
    assert_eq!(reopened.schema_version().unwrap(), store::latest_version());
    assert_eq!(reopened.message_count("c").unwrap(), 1);
    drop(reopened);
    let connection = rusqlite_open(&path);
    let indexes: i64 = connection
        .query_row(
            "SELECT count(*) FROM sqlite_master WHERE type = 'index' AND name IN ('messages_by_thread', 'messages_by_call_event', 'messages_by_unread')",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(indexes, 3);
}

#[test]
fn newer_schema_is_refused() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("cache.sqlite3");
    drop(Store::open(&path).unwrap());
    let connection = rusqlite_open(&path);
    connection
        .execute_batch("ALTER TABLE team_layout DROP COLUMN owner; ALTER TABLE team_layout DROP COLUMN add_channel; ALTER TABLE team_layout DROP COLUMN add_private_channel; ALTER TABLE team_layout DROP COLUMN edit_channel; ALTER TABLE team_layout DROP COLUMN delete_channel; ALTER TABLE team_layout DROP COLUMN add_workflow; ALTER TABLE team_layout DROP COLUMN add_shared_channel; ALTER TABLE channel_layout DROP COLUMN substrate_group_id; ALTER TABLE channel_layout DROP COLUMN threaded; ALTER TABLE team_layout DROP COLUMN leave; ALTER TABLE folders DROP COLUMN unread_only; ALTER TABLE folders DROP COLUMN sort_type; ALTER TABLE chats DROP COLUMN threaded; PRAGMA user_version = 99")
        .unwrap();
    drop(connection);
    let error = Store::open(&path).err().expect("must refuse");
    assert!(error.to_string().contains("99"), "{error}");
}

#[test]
fn old_schema_is_upgraded_in_place() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("cache.sqlite3");
    drop(Store::open(&path).unwrap());
    let connection = rusqlite_open(&path);
    connection.execute_batch("ALTER TABLE agent_proposals DROP COLUMN writer; ALTER TABLE agent_reaction_proposals DROP COLUMN writer; ALTER TABLE agent_reaction_proposals DROP COLUMN action; ALTER TABLE agent_reaction_proposals DROP COLUMN text; ALTER TABLE agent_reaction_proposals DROP COLUMN mentions; ALTER TABLE chats DROP COLUMN picture_url; ALTER TABLE team_layout DROP COLUMN owner; ALTER TABLE team_layout DROP COLUMN add_channel; ALTER TABLE team_layout DROP COLUMN add_private_channel; ALTER TABLE team_layout DROP COLUMN edit_channel; ALTER TABLE team_layout DROP COLUMN delete_channel; ALTER TABLE team_layout DROP COLUMN add_workflow; ALTER TABLE team_layout DROP COLUMN add_shared_channel; ALTER TABLE channel_layout DROP COLUMN threaded; ALTER TABLE channel_layout DROP COLUMN substrate_group_id; DROP TABLE messages; DROP TABLE sync_state; DROP TABLE chats; DROP TABLE chat_members; DROP TABLE channels; DROP TABLE teams; DROP TABLE meta; DROP TABLE avatars; DROP TABLE folder_items; DROP TABLE folders; DROP TABLE pinned_channels; DROP TABLE images; DROP TABLE search_keys; DROP TABLE message_search; DROP TABLE title_search; DROP TABLE team_layout; DROP TABLE channel_layout; DROP TABLE channel_tabs; DROP TABLE presence; DROP TABLE activity; DROP TABLE outbox; DROP TABLE drafts; DROP TABLE draft_sync; DROP TABLE attachment_images; DROP TABLE agent_reaction_proposals; DROP TABLE agent_proposals; DROP TABLE channel_shares; DROP TABLE guests; ALTER TABLE discarded_uploads DROP COLUMN agent_outbox_id; PRAGMA user_version = 0").unwrap();
    drop(connection);
    let store = Store::open(&path).unwrap();
    assert_eq!(store.schema_version().unwrap(), store::latest_version());
    store.upsert_messages(&[message("c", "m1", 1)]).unwrap();
}

fn rusqlite_open(path: &std::path::Path) -> Connection {
    Connection::open(path).unwrap()
}

#[test]
fn meta_values_and_times_round_trip() {
    let store = Store::open_in_memory().unwrap();
    assert_eq!(store.meta("k").unwrap(), None);
    store.set_meta("k", "one").unwrap();
    store.set_meta("k", "two").unwrap();
    assert_eq!(store.meta("k").unwrap().as_deref(), Some("two"));
    assert_eq!(store.meta_time("t").unwrap(), None);
    store.set_meta_time("t", at(7)).unwrap();
    assert_eq!(store.meta_time("t").unwrap(), Some(at(7)));
    store.set_meta("bad", "not a number").unwrap();
    assert_eq!(store.meta_time("bad").unwrap(), None);
}

#[test]
fn chats_can_be_pruned_and_marked_read() {
    let store = Store::open_in_memory().unwrap();
    store
        .upsert_chats(&[
            chat("a", "A", Some(at(1))),
            chat("b", "B", Some(at(2))),
            chat("c", "C", None),
        ])
        .unwrap();
    let times = store
        .chat_last_message_times(&["a".to_owned(), "c".to_owned(), "zzz".to_owned()])
        .unwrap();
    assert_eq!(times.len(), 2);
    assert_eq!(times["a"], Some(at(1)));
    assert_eq!(times["c"], None);

    assert_eq!(store.remove_chats(&["a".to_owned()]).unwrap(), 1);
    let left = store.chat_ids().unwrap();
    assert_eq!(left, ["b".to_owned(), "c".to_owned()].into());
    assert_eq!(store.remove_chats(&["c".to_owned()]).unwrap(), 1);
    assert_eq!(store.chat_count().unwrap(), 1);

    store.mark_chat_read("b", at(30)).unwrap();
    let read = store.chat("b").unwrap().unwrap();
    assert!(!read.unread);
    assert_eq!(read.last_read_at, Some(at(30)));
}

#[test]
fn migration_to_v2_keeps_existing_sync_state() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("old.sqlite3");
    {
        let connection = Connection::open(&path).unwrap();
        connection
            .execute_batch(include_str!("../src/migrations/0001_initial.sql"))
            .unwrap();
        connection.pragma_update(None, "user_version", 1).unwrap();
        connection
            .execute("INSERT INTO sync_state (conversation_id, newest_seen, has_more) VALUES ('c', 5, 1)", [])
            .unwrap();
    }
    let store = Store::open(&path).unwrap();
    let state = store.sync_state("c").unwrap().unwrap();
    assert_eq!(state.delta_link, None);
    assert_eq!(store.schema_version().unwrap(), store::latest_version());
}

#[test]
fn migration_to_v13_clears_channel_delta_links_only() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("old.sqlite3");
    {
        let store = Store::open(&path).unwrap();
        drop(store);
        let connection = Connection::open(&path).unwrap();
        connection
            .execute_batch(
                "ALTER TABLE team_layout DROP COLUMN owner; ALTER TABLE team_layout DROP COLUMN add_channel; ALTER TABLE team_layout DROP COLUMN add_private_channel; ALTER TABLE team_layout DROP COLUMN edit_channel; ALTER TABLE team_layout DROP COLUMN delete_channel; ALTER TABLE team_layout DROP COLUMN add_workflow; ALTER TABLE team_layout DROP COLUMN add_shared_channel; ALTER TABLE channel_layout DROP COLUMN threaded; ALTER TABLE channel_layout DROP COLUMN substrate_group_id; INSERT INTO teams (id, name) VALUES ('t', 'T');
                 INSERT INTO channels (id, team_id, name) VALUES ('ch', 't', 'C');
                 INSERT INTO sync_state (conversation_id, delta_link) VALUES ('ch', 'link'), ('chat', 'link');
                 ALTER TABLE messages DROP COLUMN subject;
                 DROP INDEX IF EXISTS messages_by_call_event;
                 DROP INDEX IF EXISTS messages_by_unnamed_sender;
                 DROP INDEX IF EXISTS messages_by_unread;
                 ALTER TABLE messages DROP COLUMN call_event_json;
                 ALTER TABLE messages DROP COLUMN importance;
                 ALTER TABLE folders DROP COLUMN expanded;
                 DROP TABLE channel_tabs;
                 DROP TABLE agent_reaction_proposals; DROP TABLE agent_proposals;
                 ALTER TABLE channel_layout DROP COLUMN notification_level;
                 ALTER TABLE channel_layout DROP COLUMN include_replies;
                 ALTER TABLE channels DROP COLUMN read_until;
                 ALTER TABLE chats DROP COLUMN preview_at; ALTER TABLE chats DROP COLUMN picture_url; ALTER TABLE chats DROP COLUMN listed_departure_at; ALTER TABLE chats DROP COLUMN departure_checked_at; ALTER TABLE team_layout DROP COLUMN leave; ALTER TABLE folders DROP COLUMN unread_only; ALTER TABLE folders DROP COLUMN sort_type; ALTER TABLE folders DROP COLUMN emoji; ALTER TABLE chats DROP COLUMN threaded; ALTER TABLE channels DROP COLUMN host_team_id; DROP TABLE channel_shares; ALTER TABLE chats DROP COLUMN request; ALTER TABLE chats DROP COLUMN writing; ALTER TABLE chats DROP COLUMN meeting_answer; DROP TABLE guests; ALTER TABLE channel_layout DROP COLUMN external_members; ALTER TABLE channel_layout DROP COLUMN can_leave; ALTER TABLE channel_layout DROP COLUMN post_lock; ALTER TABLE channel_layout DROP COLUMN reply_lock; ALTER TABLE channel_layout DROP COLUMN change_tabs; ALTER TABLE teams DROP COLUMN thread_id; ALTER TABLE discarded_uploads DROP COLUMN agent_outbox_id; PRAGMA user_version = 12",
            )
            .unwrap();
    }
    let store = Store::open(&path).unwrap();
    assert_eq!(
        store
            .sync_state("ch")
            .unwrap()
            .and_then(|state| state.delta_link),
        None
    );
    assert_eq!(
        store
            .sync_state("chat")
            .unwrap()
            .unwrap()
            .delta_link
            .as_deref(),
        Some("link")
    );
}

#[test]
fn preview_updates_only_for_newer_messages() {
    let store = Store::open_in_memory().unwrap();
    // As listed: a line that is not kept has the time of the listed message.
    let mut listed = chat("a", "A", Some(at(5)));
    listed.preview_at = Some(at(5));
    store.upsert_chats(&[listed]).unwrap();
    let preview = |text| ChatPreview {
        text: Some(text),
        sender_id: Some("user-ada"),
        sender_name: Some("Ada Example"),
        deleted: false,
    };
    assert!(
        !store
            .update_chat_preview("a", at(4), &preview("older"), false)
            .unwrap()
    );
    assert!(
        store
            .update_chat_preview("a", at(6), &preview("newer"), false)
            .unwrap()
    );
    let record = store.chat("a").unwrap().unwrap();
    assert_eq!(record.last_message_preview.as_deref(), Some("newer"));
    assert_eq!(
        record.last_message_sender_name.as_deref(),
        Some("Ada Example")
    );
    assert_eq!(record.last_message_at, Some(at(6)));
    assert!(!record.last_message_deleted);
}

#[test]
fn a_listed_line_that_cannot_be_read_keeps_a_known_line_of_the_same_message() {
    let store = Store::open_in_memory().unwrap();
    let unreadable = |id: &str, minute: u32| chat(id, id, Some(at(minute)));
    let mut read = chat("read", "Read", Some(at(5)));
    read.last_message_preview = Some("Sent a file".to_owned());
    read.preview_at = Some(at(5));
    let mut empty = chat("empty", "Empty", Some(at(5)));
    empty.preview_at = Some(at(5));
    let mut newer = chat("newer", "Newer", Some(at(8)));
    newer.last_message_preview = Some("Later".to_owned());
    newer.preview_at = Some(at(8));
    store.upsert_chats(&[read, empty, newer]).unwrap();

    store
        .upsert_chats(&[
            unreadable("read", 5),
            unreadable("empty", 5),
            unreadable("newer", 6),
        ])
        .unwrap();
    let read = store.chat("read").unwrap().unwrap();
    assert_eq!(read.last_message_preview.as_deref(), Some("Sent a file"));
    assert_eq!(read.preview_at, Some(at(5)));
    // A line known to be empty stays known for the same listed message.
    let empty = store.chat("empty").unwrap().unwrap();
    assert_eq!(empty.preview_at, Some(at(5)));
    let newer = store.chat("newer").unwrap().unwrap();
    assert_eq!(newer.last_message_preview.as_deref(), Some("Later"));
    assert_eq!(newer.last_message_at, Some(at(8)));
    assert!(store.chats_with_unknown_line(50).unwrap().is_empty());

    // A newer listed message the listing cannot read leaves the line unknown.
    store
        .upsert_chats(&[unreadable("read", 9), unreadable("empty", 9)])
        .unwrap();
    let read = store.chat("read").unwrap().unwrap();
    assert_eq!(read.last_message_preview, None);
    assert_eq!(read.preview_at, None);
    assert_eq!(read.last_message_at, Some(at(9)));
    assert_eq!(
        store.chats_with_unknown_line(50).unwrap(),
        vec![("empty".to_owned(), at(9)), ("read".to_owned(), at(9))]
    );
}

#[test]
fn unknown_lines_are_listed_newest_first_until_known_or_listed_empty() {
    let store = Store::open_in_memory().unwrap();
    let unknown = |id: &str, minute: u32| {
        let mut record = chat(id, id, Some(at(minute)));
        record.keeps_stored_preview = true;
        record
    };
    let mut known = chat("known", "Known", Some(at(8)));
    known.last_message_preview = Some("Hi".to_owned());
    known.preview_at = Some(at(8));
    let mut deleted = chat("deleted", "Deleted", Some(at(7)));
    deleted.last_message_deleted = true;
    deleted.preview_at = Some(at(7));
    store
        .upsert_chats(&[unknown("older", 3), unknown("newer", 6), known, deleted])
        .unwrap();
    assert_eq!(
        store.chats_with_unknown_line(50).unwrap(),
        vec![("newer".to_owned(), at(6)), ("older".to_owned(), at(3))]
    );

    // The listing names a message known to have no line (its line time set, no text).
    let mut empty = chat("newer", "newer", Some(at(6)));
    empty.preview_at = Some(at(6));
    store.upsert_chats(&[empty]).unwrap();
    let newer = store.chat("newer").unwrap().unwrap();
    assert_eq!(newer.preview_at, Some(at(6)));
    assert_eq!(newer.last_message_preview, None);
    assert_eq!(
        store.chats_with_unknown_line(50).unwrap(),
        vec![("older".to_owned(), at(3))]
    );
    // A later message fills a line known to be empty.
    let preview = ChatPreview {
        text: Some("Back again"),
        sender_id: None,
        sender_name: None,
        deleted: false,
    };
    assert!(
        store
            .update_chat_preview("newer", at(9), &preview, false)
            .unwrap()
    );
}

#[test]
fn unknown_lines_are_looked_up_only_in_the_first_rows_of_the_chat_list() {
    let store = Store::open_in_memory().unwrap();
    let unknown = |id: &str, minute: u32| {
        let mut record = chat(id, id, Some(at(minute)));
        record.keeps_stored_preview = true;
        record
    };
    let mut known = chat("known", "Known", Some(at(9)));
    known.last_message_preview = Some("Hi".to_owned());
    known.preview_at = Some(at(9));
    store
        .upsert_chats(&[
            known,
            unknown("second", 8),
            unknown("third", 7),
            unknown("fourth", 6),
        ])
        .unwrap();
    // A known line still takes a row: the cap counts chat list rows, not unknown lines.
    assert_eq!(
        store.chats_with_unknown_line(3).unwrap(),
        vec![("second".to_owned(), at(8)), ("third".to_owned(), at(7))]
    );
    assert!(store.chats_with_unknown_line(1).unwrap().is_empty());
}

#[test]
fn a_filled_line_writes_only_the_line_and_only_when_the_read_reaches_the_last_message() {
    let store = Store::open_in_memory().unwrap();
    let mut listed = chat("a", "A", Some(at(10)));
    listed.keeps_stored_preview = true;
    listed.unread = false;
    store.upsert_chats(&[listed]).unwrap();
    let preview = |text| ChatPreview {
        text: Some(text),
        sender_id: Some("user-ada"),
        sender_name: Some("Ada"),
        deleted: false,
    };

    // A read that ends before the listed last message would store an older line behind it.
    assert!(
        !store
            .fill_chat_line("a", at(9), at(8), &preview("stale"))
            .unwrap()
    );
    // A line newer than the listed last message is not this listing's line.
    assert!(
        !store
            .fill_chat_line("a", at(12), at(11), &preview("later"))
            .unwrap()
    );
    assert!(
        store
            .fill_chat_line("a", at(10), at(7), &preview("before the call"))
            .unwrap()
    );
    let record = store.chat("a").unwrap().unwrap();
    assert_eq!(
        record.last_message_preview.as_deref(),
        Some("before the call")
    );
    assert_eq!(record.preview_at, Some(at(7)));
    assert_eq!(record.last_message_at, Some(at(10)));
    assert!(!record.unread);
    // The same line again changes nothing; an older one does not replace it.
    assert!(
        !store
            .fill_chat_line("a", at(10), at(7), &preview("before the call"))
            .unwrap()
    );
    assert!(
        !store
            .fill_chat_line("a", at(10), at(6), &preview("older"))
            .unwrap()
    );
}

#[test]
fn a_line_never_known_behind_a_call_is_filled_from_an_older_message() {
    let store = Store::open_in_memory().unwrap();
    let mut call = chat("a", "A", Some(at(9)));
    call.keeps_stored_preview = true;
    call.last_event_system = true;
    store.upsert_chats(&[call]).unwrap();
    let preview = |text| ChatPreview {
        text: Some(text),
        sender_id: Some("user-ada"),
        sender_name: Some("Ada Example"),
        deleted: false,
    };
    assert!(
        store
            .update_chat_preview("a", at(5), &preview("See you there"), true)
            .unwrap()
    );
    let record = store.chat("a").unwrap().unwrap();
    assert_eq!(
        record.last_message_preview.as_deref(),
        Some("See you there")
    );
    assert_eq!(record.preview_at, Some(at(5)));
    assert_eq!(record.last_message_at, Some(at(9)));
    assert!(
        !store
            .update_chat_preview("a", at(5), &preview("See you there"), true)
            .unwrap()
    );
    assert!(
        !store
            .update_chat_preview("a", at(3), &preview("older"), true)
            .unwrap()
    );
    assert!(
        store
            .update_chat_preview("a", at(7), &preview("between"), true)
            .unwrap()
    );
    let record = store.chat("a").unwrap().unwrap();
    assert_eq!(record.last_message_preview.as_deref(), Some("between"));
    assert_eq!(record.last_message_at, Some(at(9)));
}

#[test]
fn a_line_known_to_be_empty_is_not_replaced_by_an_older_message() {
    let store = Store::open_in_memory().unwrap();
    let mut empty = chat("a", "A", Some(at(9)));
    empty.preview_at = Some(at(9));
    store.upsert_chats(&[empty]).unwrap();
    let preview = |text| ChatPreview {
        text: Some(text),
        sender_id: None,
        sender_name: None,
        deleted: false,
    };
    assert!(
        !store
            .update_chat_preview("a", at(5), &preview("older"), true)
            .unwrap()
    );
    let record = store.chat("a").unwrap().unwrap();
    assert_eq!(record.last_message_preview, None);
    assert_eq!(record.preview_at, Some(at(9)));
    assert!(
        store
            .update_chat_preview("a", at(10), &preview("newer"), true)
            .unwrap()
    );
    let record = store.chat("a").unwrap().unwrap();
    assert_eq!(record.last_message_preview.as_deref(), Some("newer"));
    assert_eq!(record.preview_at, Some(at(10)));
}

#[test]
fn a_lagging_listing_keeps_the_newer_line() {
    let store = Store::open_in_memory().unwrap();
    let listed = |minute: u32, text: &str| {
        let mut record = chat("a", "A", Some(at(minute)));
        record.preview_at = Some(at(minute));
        record.last_message_preview = Some(text.to_owned());
        record
    };
    store.upsert_chats(&[listed(9, "newer")]).unwrap();
    store.upsert_chats(&[listed(6, "older")]).unwrap();
    let record = store.chat("a").unwrap().unwrap();
    assert_eq!(record.preview_at, Some(at(9)));
    // The kept line keeps its time too, so the chat does not sort below its own line.
    assert_eq!(record.last_message_at, Some(at(9)));
    assert_eq!(record.last_message_preview.as_deref(), Some("newer"));
    let between = ChatPreview {
        text: Some("between"),
        sender_id: None,
        sender_name: None,
        deleted: false,
    };
    assert!(
        !store
            .update_chat_preview("a", at(7), &between, true)
            .unwrap()
    );

    store.upsert_chats(&[listed(12, "newest")]).unwrap();
    let record = store.chat("a").unwrap().unwrap();
    assert_eq!(record.last_message_at, Some(at(12)));
    assert_eq!(record.preview_at, Some(at(12)));
    assert_eq!(record.last_message_preview.as_deref(), Some("newest"));
}

#[test]
fn a_lagging_listing_keeps_the_chat_unread_for_the_kept_line() {
    let store = Store::open_in_memory().unwrap();
    let listed = |minute: u32, read: u32, unread: bool| {
        let mut record = chat("a", "A", Some(at(minute)));
        record.preview_at = Some(at(minute));
        record.last_read_at = Some(at(read));
        record.unread = unread;
        record
    };
    store.upsert_chats(&[listed(9, 7, true)]).unwrap();
    // The listing lags behind the message at 9: its newest message is older than the last read.
    store.upsert_chats(&[listed(6, 7, true)]).unwrap();
    let record = store.chat("a").unwrap().unwrap();
    assert_eq!(record.last_message_at, Some(at(9)));
    assert!(
        record.unread,
        "the kept message at 9 is after the last read at 7"
    );

    // Read on another device past the kept line: the chat is read.
    store.upsert_chats(&[listed(6, 10, false)]).unwrap();
    assert!(!store.chat("a").unwrap().unwrap().unread);
}

#[test]
fn a_lagging_unreadable_listing_keeps_the_time_and_unread_of_a_known_empty_line() {
    let store = Store::open_in_memory().unwrap();
    let mut empty = chat("a", "A", Some(at(9)));
    empty.preview_at = Some(at(9));
    empty.last_read_at = Some(at(7));
    empty.unread = true;
    store.upsert_chats(&[empty]).unwrap();
    // A delayed listing names an older message it cannot read: no line time, not a kept line.
    let mut lagging = chat("a", "A", Some(at(6)));
    lagging.last_read_at = Some(at(7));
    lagging.unread = false;
    store.upsert_chats(&[lagging]).unwrap();
    let record = store.chat("a").unwrap().unwrap();
    assert_eq!(record.preview_at, Some(at(9)));
    assert_eq!(record.last_message_preview, None);
    assert_eq!(record.last_message_at, Some(at(9)));
    assert!(
        record.unread,
        "the known-empty line at 9 is after the last read at 7"
    );
}

#[test]
fn a_deleted_last_message_is_not_replaced_by_an_older_line() {
    let store = Store::open_in_memory().unwrap();
    let mut deleted = chat("a", "A", Some(at(9)));
    deleted.last_message_deleted = true;
    deleted.preview_at = Some(at(9));
    store.upsert_chats(&[deleted]).unwrap();
    let older = ChatPreview {
        text: Some("older"),
        sender_id: None,
        sender_name: None,
        deleted: false,
    };
    assert!(!store.update_chat_preview("a", at(5), &older, true).unwrap());
    assert!(store.chat("a").unwrap().unwrap().last_message_deleted);
}

#[test]
fn a_call_moves_the_chat_time_and_keeps_the_line() {
    let store = Store::open_in_memory().unwrap();
    store.upsert_chats(&[chat("a", "A", Some(at(5)))]).unwrap();
    let before = store.chat("a").unwrap().unwrap().last_message_preview;
    assert!(!store.touch_chat_time("a", at(4)).unwrap());
    assert!(store.touch_chat_time("a", at(7)).unwrap());
    let record = store.chat("a").unwrap().unwrap();
    assert_eq!(record.last_message_at, Some(at(7)));
    assert_eq!(record.last_message_preview, before);
}

#[test]
fn the_kept_line_keeps_its_own_time_after_a_call() {
    let store = Store::open_in_memory().unwrap();
    let mut line = chat("a", "A", Some(at(5)));
    line.preview_at = Some(at(5));
    store.upsert_chats(&[line]).unwrap();
    store.touch_chat_time("a", at(7)).unwrap();
    let mut call_sync = chat("a", "A", Some(at(9)));
    call_sync.keeps_stored_preview = true;
    store.upsert_chats(&[call_sync]).unwrap();
    let record = store.chat("a").unwrap().unwrap();
    assert_eq!(record.last_message_at, Some(at(9)));
    assert_eq!(record.preview_at, Some(at(5)));
}

#[test]
fn avatars_round_trip_and_report_stale_ids() {
    let store = Store::open_in_memory().unwrap();
    store
        .upsert_avatar(&AvatarRecord {
            user_id: "fresh".into(),
            bytes: Some(vec![1, 2, 3]),
            content_type: "image/jpeg".into(),
            fetched_at: at(50),
        })
        .unwrap();
    store
        .upsert_avatar(&AvatarRecord {
            user_id: "missing".into(),
            bytes: None,
            content_type: String::new(),
            fetched_at: at(1),
        })
        .unwrap();
    assert_eq!(
        store.avatar("fresh").unwrap().unwrap().bytes,
        Some(vec![1, 2, 3])
    );
    assert_eq!(store.avatar("missing").unwrap().unwrap().bytes, None);
    assert!(store.avatar("unknown").unwrap().is_none());
    let ids: Vec<String> = ["fresh", "missing", "unknown"].map(String::from).to_vec();
    assert_eq!(
        store.avatar_ids_needing_fetch(&ids, at(10)).unwrap(),
        ["missing", "unknown"]
    );
}

#[test]
fn folders_and_pinned_channels_are_replaced_in_order() {
    let store = Store::open_in_memory().unwrap();
    let folder = |id: &str, kind: &str, items: &[&str]| FolderRecord {
        id: id.into(),
        name: id.into(),
        kind: kind.into(),
        expanded: kind != "MutedChats",
        unread_only: kind == "Favorites",
        sort_type: (kind == "Favorites").then(|| "MostRecent".into()),
        conversation_ids: items.iter().map(|item| item.to_string()).collect(),
        emoji: None,
    };
    let first = [
        folder("f1", "Favorites", &["b", "a"]),
        FolderRecord {
            emoji: Some("launch".into()),
            ..folder("f2", "UserCreated", &[])
        },
        folder("f4", "MutedChats", &[]),
    ];
    store
        .replace_folders(&first, &["c2".into(), "c1".into()])
        .unwrap();
    assert_eq!(store.folders().unwrap(), first);
    assert_eq!(store.pinned_channel_ids().unwrap(), ["c2", "c1"]);
    store.set_folder_expanded("f2", false).unwrap();
    assert!(!store.folders().unwrap()[1].expanded);
    store
        .replace_folders(&[folder("f3", "UserCreated", &["z"])], &[])
        .unwrap();
    assert_eq!(store.folders().unwrap().len(), 1);
    assert!(store.pinned_channel_ids().unwrap().is_empty());
}

#[test]
fn preserving_folders_keeps_the_section_icon() {
    let store = Store::open_in_memory().unwrap();
    let folder = FolderRecord {
        id: "work".into(),
        name: "Work".into(),
        kind: "UserCreated".into(),
        expanded: true,
        sort_type: None,
        unread_only: false,
        conversation_ids: Vec::new(),
        emoji: Some("rocket".into()),
    };
    store
        .replace_folders_preserving_expanded(&[folder])
        .unwrap();
    let folders = store.folders().unwrap();
    assert_eq!(folders.len(), 1);
    assert_eq!(folders[0].emoji.as_deref(), Some("rocket"));
    store.set_folder_expanded("work", false).unwrap();
    store.replace_folders_preserving_expanded(&folders).unwrap();
    let folders = store.folders().unwrap();
    assert_eq!(folders[0].emoji.as_deref(), Some("rocket"));
    assert!(!folders[0].expanded, "the local collapse is kept");
}

#[test]
fn counts_messages_after_a_time_from_others() {
    let store = Store::open_in_memory().unwrap();
    let mut mine = message("c", "m3", 3);
    mine.sender_id = Some("me".into());
    store
        .upsert_messages(&[message("c", "m1", 1), message("c", "m2", 2), mine])
        .unwrap();
    assert_eq!(
        store.count_messages_after("c", Some(at(1)), "me").unwrap(),
        1
    );
    assert_eq!(store.count_messages_after("c", None, "me").unwrap(), 2);
}

#[test]
fn a_message_leaves_the_unread_count_when_it_is_deleted() {
    let store = Store::open_in_memory().unwrap();
    let count = || store.count_messages_after("c", Some(at(1)), "me").unwrap();
    let mut unnamed = message("c", "m2", 2);
    unnamed.sender_id = None;
    let mut call = message("c", "m3", 3);
    call.call_event_json = Some("{}".into());
    let other_chat = message("other", "m4", 4);
    store
        .upsert_messages(&[message("c", "m1", 1), unnamed, call, other_chat])
        .unwrap();
    assert_eq!(count(), 1, "only the message without a sender is new");
    let mut late = message("c", "m5", 5);
    store.upsert_messages(std::slice::from_ref(&late)).unwrap();
    assert_eq!(count(), 2);
    late.deleted = true;
    store.upsert_messages(&[late]).unwrap();
    assert_eq!(count(), 1);
}

#[test]
fn messages_back_to_counts_the_page_that_reaches_a_message() {
    let store = Store::open_in_memory().unwrap();
    // Break timestamp ties by message ID.
    let all: Vec<MessageRecord> = [("m1", 1), ("m2", 2), ("m4", 3), ("m3", 3), ("m5", 4)]
        .map(|(id, minute)| message("chat-1", id, minute))
        .to_vec();
    store.upsert_messages(&all).unwrap();
    store
        .upsert_messages(&[message("chat-2", "other", 9)])
        .unwrap();

    for record in &all {
        let count = store
            .messages_back_to("chat-1", &record.message_id, 5)
            .unwrap();
        let page = store.messages("chat-1", None, count).unwrap();
        assert_eq!(page[0].message_id, record.message_id);
    }
    assert_eq!(store.messages_back_to("chat-1", "m1", 5).unwrap(), 5);
    assert_eq!(store.messages_back_to("chat-1", "m1", 4).unwrap(), 0);
    assert_eq!(store.messages_back_to("chat-1", "other", 5).unwrap(), 0);
    assert_eq!(store.messages_back_to("chat-1", "missing", 5).unwrap(), 0);
}

#[test]
fn messages_between_is_inclusive_and_oldest_first() {
    let store = Store::open_in_memory().unwrap();
    store
        .upsert_messages(&[
            message("c", "m4", 4),
            message("c", "m1", 1),
            message("c", "m3", 3),
            message("c", "m2", 2),
            message("other", "o3", 3),
        ])
        .unwrap();
    let ids: Vec<String> = store
        .messages_between("c", at(2), at(3))
        .unwrap()
        .into_iter()
        .map(|record| record.message_id)
        .collect();
    assert_eq!(ids, ["m2", "m3"]);
}

fn html_message(
    conversation_id: &str,
    message_id: &str,
    minute: u32,
    sender: &str,
    html: &str,
) -> MessageRecord {
    MessageRecord {
        sender_name: Some(sender.to_owned()),
        body_html: html.to_owned(),
        ..message(conversation_id, message_id, minute)
    }
}

fn search_store() -> Store {
    let store = Store::open_in_memory().unwrap();
    store
        .upsert_chats(&[chat("c1", "Alpha", None), chat("c2", "Beta", None)])
        .unwrap();
    store
}

#[test]
fn fts5_is_available_and_matches_prefixes_with_highlights() {
    let store = search_store();
    store
        .upsert_messages(&[
            html_message(
                "c1",
                "m1",
                1,
                "Ada Example",
                "<p>The <b>budget</b> planning is done</p>",
            ),
            html_message("c1", "m2", 2, "Bob Sample", "<p>Lunch at noon</p>"),
            html_message("c2", "m3", 3, "Bob Sample", "<p>Budget approved</p>"),
        ])
        .unwrap();
    let hits = store.search_messages("budg plan", None, 10).unwrap();
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].message_id, "m1");
    assert_eq!(hits[0].sender_name.as_deref(), Some("Ada Example"));
    assert_eq!(hits[0].created_at, at(1));
    assert!(
        hits[0].snippet.contains("\u{1}budget\u{2}"),
        "{}",
        hits[0].snippet
    );
    let all = store.search_messages("budget", None, 10).unwrap();
    assert_eq!(ids_of(&all), ["m3", "m1"]);
    let scoped = store.search_messages("budget", Some("c1"), 10).unwrap();
    assert_eq!(ids_of(&scoped), ["m1"]);
    assert_eq!(store.search_messages("budget", None, 1).unwrap().len(), 1);
}

#[test]
fn a_better_match_comes_first_and_a_newer_one_wins_between_equals() {
    let store = search_store();
    let now = chrono::Utc::now();
    let sent = |id: &str, days_ago: i64, body: &str| MessageRecord {
        created_at: now - chrono::Duration::days(days_ago),
        ..html_message("c1", id, 1, "Ada Example", body)
    };
    let long = "a long note about lunch, parking, badges and the plants that names the budget once";
    store
        .upsert_messages(&[
            sent("long", 40, long),
            sent("short-old", 60, "budget draft"),
            sent("short-new", 0, "budget final"),
            sent("other", 1, "lunch"),
        ])
        .unwrap();
    assert_eq!(
        ids_of(&store.best_messages("budget", 10).unwrap()),
        ["short-new", "short-old", "long"]
    );
    assert_eq!(
        ids_of(&store.best_messages("budget", 1).unwrap()),
        ["short-new"]
    );
    assert!(store.best_messages("b", 10).unwrap().is_empty());
}

#[test]
fn messages_sent_in_a_time_are_found_behind_newer_ones() {
    let store = search_store();
    let message_ids = ["day-1", "day-2", "day-3", "day-4"];
    let day = |day| chrono::Utc.with_ymd_and_hms(2026, 3, day, 0, 0, 0).unwrap();
    let messages = (1..).zip(message_ids).map(|(number, id)| MessageRecord {
        created_at: day(number),
        sender_id: Some("ada".to_owned()),
        ..html_message("c1", id, 1, "Ada Example", "budget")
    });
    store
        .upsert_messages(&messages.collect::<Vec<_>>())
        .unwrap();
    let sent = Some(day(2)..day(4));
    for (limit, expected) in [(1, &["day-3"][..]), (10, &["day-3", "day-2"][..])] {
        for user_id in [None, Some("ada")] {
            let sent = sent.clone();
            let best = store.best_messages_within("budget", MessageScope { user_id, sent }, limit);
            assert_eq!(ids_of(&best.unwrap()), expected);
        }
        let from_ada = store.messages_from("ada", sent.clone(), limit);
        assert_eq!(ids_of(&from_ada.unwrap()), expected);
        for conversation in [None, Some("c1")] {
            let newest = store.search_messages_sent("budget", conversation, sent.clone(), limit);
            assert_eq!(ids_of(&newest.unwrap()), expected);
        }
    }
    let elsewhere = store.search_messages_sent("budget", Some("c2"), sent, 10);
    assert!(elsewhere.unwrap().is_empty());
    assert_eq!(store.best_messages("budget", 10).unwrap().len(), 4);
}

#[test]
fn a_language_named_by_one_letter_finds_only_its_messages() {
    let store = search_store();
    let bodies = ["C# guide", "learn C++", "plan C", "coffee", "guide"];
    let messages = bodies.map(|body| html_message("c1", body, 1, "Carl Example", body));
    store.upsert_messages(&messages).unwrap();
    let found = |query| {
        let hits = store.best_messages(query, 10).unwrap();
        ids_of(&hits).join(", ")
    };
    assert_eq!(found("c#"), "C# guide");
    assert_eq!(found("(C++)"), "learn C++");
    assert_eq!(found("c# gui"), "C# guide");
    assert_eq!(found("c++ gui"), "");
}

fn ids_of(hits: &[store::SearchHit]) -> Vec<&str> {
    hits.iter().map(|hit| hit.message_id.as_str()).collect()
}

#[test]
fn system_messages_are_the_lines_about_people_and_not_calls() {
    let store = search_store();
    let event = |id: &str, minute, json: &str| MessageRecord {
        call_event_json: Some(json.to_owned()),
        ..message("c1", id, minute)
    };
    store
        .upsert_messages(&[
            message("c1", "text", 1),
            event("renamed", 2, r#"{"roster":{"change":"renamed"}}"#),
            event("call", 3, r#"{"phase":"started"}"#),
            event("added", 4, r#"{"roster":{"change":"added"}}"#),
        ])
        .unwrap();
    let ids = |limit| {
        let found = store.system_messages("c1", limit).unwrap();
        let ids = found.into_iter().map(|message| message.message_id);
        ids.collect::<Vec<_>>()
    };
    assert_eq!(ids(10), ["added", "renamed"]);
    assert_eq!(ids(1), ["added"]);
}

#[test]
fn a_blocked_message_is_found_only_by_its_sender() {
    let store = search_store();
    store.set_meta("me_user_id", "user-me").unwrap();
    let mark = |blocked: bool| {
        let content = format!("{{\"rule\":\"organization\",\"blocked\":{blocked}}}");
        serde_json::json!([{
            "content_type": "application/vnd.rusty-teams.policy-mark",
            "content": content,
        }])
        .to_string()
    };
    let marked = |id: &str, sender: &str, blocked| MessageRecord {
        sender_id: Some(sender.to_owned()),
        attachments_json: mark(blocked),
        ..html_message("c1", id, 1, "Carl Example", "secret budget")
    };
    store
        .upsert_messages(&[
            marked("theirs", "user-carl", true),
            marked("flagged", "user-carl", false),
            marked("mine", "user-me", true),
        ])
        .unwrap();
    let sorted = |hits: Vec<store::SearchHit>| {
        let mut ids: Vec<String> = hits.into_iter().map(|hit| hit.message_id).collect();
        ids.sort();
        ids
    };
    let best = store.best_messages("budget", 10).unwrap();
    assert_eq!(sorted(best), ["flagged", "mine"]);
    let newest = store.search_messages("budget", None, 10).unwrap();
    assert_eq!(sorted(newest), ["flagged", "mine"]);
    let from = store.messages_from("user-carl", None, 10).unwrap();
    assert_eq!(sorted(from), ["flagged"]);
}

#[test]
fn search_skips_removed_chats_before_the_limit_and_recovers_on_return() {
    let store = search_store();
    store
        .upsert_messages(&[message("c1", "new", 2), message("c2", "old", 1)])
        .unwrap();
    let scope = ["c1".to_owned(), "c2".to_owned()];
    let newest = || store.search_messages("message", None, 1).unwrap();
    assert_eq!(ids_of(&newest()), ["new"]);

    store.remove_chats(&scope[..1]).unwrap();
    assert_eq!(ids_of(&newest()), ["old"]);
    assert!(
        store
            .search_messages("message", Some("c1"), 1)
            .unwrap()
            .is_empty()
    );
    assert_eq!(
        ids_of(&store.search_messages_in("message", &scope, 1).unwrap()),
        ["old"]
    );

    store.remove_chats(&scope).unwrap();
    assert!(newest().is_empty());
    store.upsert_chats(&[chat("c1", "Alpha", None)]).unwrap();
    assert_eq!(ids_of(&newest()), ["new"]);
}

#[test]
fn messages_from_a_person_are_theirs_alone_newest_first() {
    let store = search_store();
    let sent = |chat: &str, id: &str, minute, sender: &str, body: &str| MessageRecord {
        sender_id: Some(sender.to_owned()),
        ..html_message(chat, id, minute, "Ada Example", body)
    };
    let mut deleted = sent("c1", "deleted", 5, "ada", "");
    deleted.deleted = true;
    store
        .upsert_messages(&[
            sent("c1", "old", 1, "ada", "<p>The <b>plan</b> is ready</p>"),
            sent("c2", "new", 3, "ada", &"long ".repeat(500)),
            sent("c1", "namesake", 2, "other-ada", "<p>hello</p>"),
            sent("removed", "hidden", 4, "ada", "<p>hello</p>"),
            deleted,
        ])
        .unwrap();
    let hits = store.messages_from("ada", None, 10).unwrap();
    assert_eq!(ids_of(&hits), ["new", "old"]);
    assert_eq!(hits[1].snippet, "The plan is ready");
    assert!(hits[0].snippet.len() < 500, "a preview, not the whole text");
    let newest = store.messages_from("ada", None, 1).unwrap();
    assert_eq!(ids_of(&newest), ["new"]);
    assert!(store.messages_from("nobody", None, 10).unwrap().is_empty());
}

#[test]
fn the_best_messages_from_a_person_ignore_all_others_before_the_limit() {
    let store = search_store();
    let sent = |id: &str, minute, sender: &str, name: &str| MessageRecord {
        sender_id: Some(sender.to_owned()),
        ..html_message("c1", id, minute, name, "<p>budget</p>")
    };
    let others: Vec<MessageRecord> = (10..30)
        .map(|minute| sent(&format!("other {minute}"), minute, "ben", "Ada Example"))
        .collect();
    store.upsert_messages(&others).unwrap();
    store
        .upsert_messages(&[
            sent("renamed", 1, "ada", "Ada Maiden"),
            sent("current", 2, "ada", "Ada Example"),
        ])
        .unwrap();
    let from_ada = |query, limit| {
        let scope = MessageScope {
            user_id: Some("ada"),
            sent: None,
        };
        store.best_messages_within(query, scope, limit).unwrap()
    };
    assert_eq!(ids_of(&from_ada("budget", 10)), ["current", "renamed"]);
    assert_eq!(ids_of(&from_ada("budget", 1)), ["current"]);
    assert!(from_ada("plan", 10).is_empty());
}

#[test]
fn search_filters_by_sender_and_ignores_unsearchable_input() {
    let store = search_store();
    store
        .upsert_messages(&[
            html_message("c1", "m1", 1, "Ada Example", "<p>report</p>"),
            html_message("c1", "m2", 2, "Bob Sample", "<p>report</p>"),
        ])
        .unwrap();
    assert_eq!(
        ids_of(&store.search_messages("from:bob report", None, 10).unwrap()),
        ["m2"]
    );
    assert!(store.search_messages("   ", None, 10).unwrap().is_empty());
    assert!(store.search_messages("\"-*", None, 10).unwrap().is_empty());
    assert!(store.search_messages("rep) OR (", None, 10).is_ok());
}

#[test]
fn search_follows_edits_and_deletes() {
    let store = search_store();
    store
        .upsert_messages(&[html_message("c1", "m1", 1, "Ada", "<p>alpha</p>")])
        .unwrap();
    store
        .upsert_messages(&[html_message("c1", "m1", 1, "Ada", "<p>beta</p>")])
        .unwrap();
    assert!(store.search_messages("alpha", None, 10).unwrap().is_empty());
    assert_eq!(store.search_messages("beta", None, 10).unwrap().len(), 1);
    let mut deleted = html_message("c1", "m1", 1, "Ada", "");
    deleted.deleted = true;
    store.upsert_messages(&[deleted]).unwrap();
    assert!(store.search_messages("beta", None, 10).unwrap().is_empty());
}

#[test]
fn title_search_follows_chat_renames() {
    let store = Store::open_in_memory().unwrap();
    store
        .upsert_chats(&[chat("c1", "Budget planning", None)])
        .unwrap();
    assert_eq!(
        store.search_conversations("budg", 10).unwrap()[0].conversation_id,
        "c1"
    );
    store.upsert_chats(&[chat("c1", "Holiday", None)]).unwrap();
    assert!(store.search_conversations("budget", 10).unwrap().is_empty());
    assert_eq!(store.search_conversations("holi", 10).unwrap().len(), 1);
    assert!(
        store
            .search_conversations("from:holi", 10)
            .unwrap()
            .is_empty()
    );
}

#[test]
fn migration_indexes_rows_that_predate_search() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("cache.sqlite3");
    {
        let store = Store::open(&path).unwrap();
        store.upsert_chats(&[chat("c1", "Old chat", None)]).unwrap();
        store
            .upsert_messages(&[html_message("c1", "m1", 1, "Ada", "<p>legacy text</p>")])
            .unwrap();
    }
    {
        let connection = Connection::open(&path).unwrap();
        connection
            .execute_batch(
                "ALTER TABLE team_layout DROP COLUMN owner; ALTER TABLE team_layout DROP COLUMN add_channel; ALTER TABLE team_layout DROP COLUMN add_private_channel; ALTER TABLE team_layout DROP COLUMN edit_channel; ALTER TABLE team_layout DROP COLUMN delete_channel; ALTER TABLE team_layout DROP COLUMN add_workflow; ALTER TABLE team_layout DROP COLUMN add_shared_channel; ALTER TABLE channel_layout DROP COLUMN threaded; ALTER TABLE channel_layout DROP COLUMN substrate_group_id; DROP TRIGGER chats_title_insert; DROP TRIGGER chats_title_update; DROP TRIGGER chats_title_delete;
                 DROP TRIGGER channels_title_insert; DROP TRIGGER channels_title_update; DROP TRIGGER channels_title_delete;
                 DROP TABLE images; DROP TABLE search_keys; DROP TABLE message_search; DROP TABLE title_search;
                 DROP TABLE team_layout; DROP TABLE channel_layout; DROP TABLE channel_tabs; DROP TABLE presence; DROP TABLE activity; DROP TABLE outbox; DROP TABLE drafts; DROP TABLE draft_sync; DROP TABLE attachment_images; DROP TABLE agent_reaction_proposals; DROP TABLE agent_proposals;
                 DROP INDEX messages_by_sender; DROP INDEX messages_by_unnamed_sender; DROP INDEX chat_members_by_user;
                 ALTER TABLE messages DROP COLUMN sender_application_id;
                 ALTER TABLE messages DROP COLUMN links_json;
                 ALTER TABLE messages DROP COLUMN subject;
                 DROP INDEX IF EXISTS messages_by_call_event;
                 DROP INDEX IF EXISTS messages_by_unread;
                 ALTER TABLE messages DROP COLUMN call_event_json;
                 ALTER TABLE messages DROP COLUMN importance;
                 ALTER TABLE chats DROP COLUMN muted;
                 ALTER TABLE folders DROP COLUMN expanded;
                 ALTER TABLE channels DROP COLUMN read_until;
                 ALTER TABLE chats DROP COLUMN preview_at; ALTER TABLE chats DROP COLUMN picture_url; ALTER TABLE chats DROP COLUMN listed_departure_at; ALTER TABLE chats DROP COLUMN departure_checked_at; ALTER TABLE folders DROP COLUMN unread_only; ALTER TABLE folders DROP COLUMN sort_type; ALTER TABLE folders DROP COLUMN emoji; ALTER TABLE chats DROP COLUMN threaded; ALTER TABLE channels DROP COLUMN host_team_id; DROP TABLE channel_shares; ALTER TABLE chats DROP COLUMN request; ALTER TABLE chats DROP COLUMN writing; ALTER TABLE chats DROP COLUMN meeting_answer; DROP TABLE guests; ALTER TABLE teams DROP COLUMN thread_id; ALTER TABLE discarded_uploads DROP COLUMN agent_outbox_id; PRAGMA user_version = 3;",
            )
            .unwrap();
    }
    let store = Store::open(&path).unwrap();
    assert_eq!(store.search_messages("legacy", None, 10).unwrap().len(), 1);
    assert_eq!(store.search_conversations("old", 10).unwrap().len(), 1);
}

fn image(key: &str, minute: u32, size: usize) -> store::ImageRecord {
    store::ImageRecord {
        key: key.to_owned(),
        bytes: vec![7; size],
        content_type: "image/png".to_owned(),
        fetched_at: at(minute),
    }
}

#[test]
fn images_round_trip_and_evict_the_oldest_over_the_cap() {
    let store = Store::open_in_memory().unwrap();
    store.put_image(&image("a", 1, 40), 100).unwrap();
    store.put_image(&image("b", 2, 40), 100).unwrap();
    assert_eq!(store.image("a").unwrap().unwrap().bytes.len(), 40);
    store.put_image(&image("c", 3, 40), 100).unwrap();
    assert!(store.image("a").unwrap().is_none());
    assert!(store.has_image("b").unwrap());
    assert!(store.has_image("c").unwrap());
    assert_eq!(store.image_cache_bytes().unwrap(), 80);
    store.put_image(&image("big", 0, 500), 100).unwrap();
    assert!(store.has_image("big").unwrap());
    assert_eq!(store.image_cache_bytes().unwrap(), 500);
}

#[test]
fn first_message_after_from_others_skips_own_and_deleted() {
    let store = Store::open_in_memory().unwrap();
    let mut own = message("c1", "own", 2);
    own.sender_id = Some("me".to_owned());
    let mut gone = message("c1", "gone", 3);
    gone.deleted = true;
    store
        .upsert_messages(&[message("c1", "old", 1), own, gone, message("c1", "new", 4)])
        .unwrap();
    assert_eq!(
        store
            .first_message_after_from_others("c1", Some(at(1)), "me")
            .unwrap()
            .as_deref(),
        Some("new")
    );
    assert_eq!(
        store
            .first_message_after_from_others("c1", None, "me")
            .unwrap()
            .as_deref(),
        Some("old")
    );
    assert!(
        store
            .first_message_after_from_others("c1", Some(at(4)), "me")
            .unwrap()
            .is_none()
    );
}

#[test]
fn a_team_is_found_by_id() {
    let store = Store::open_in_memory().unwrap();
    store
        .upsert_teams(&[TeamRecord {
            id: "t1".to_owned(),
            name: "Alpha".to_owned(),
        }])
        .unwrap();
    assert_eq!(store.team("t1").unwrap().unwrap().name, "Alpha");
    assert!(store.team("nope").unwrap().is_none());
}

#[test]
fn sync_does_not_resurrect_a_locally_read_chat() {
    let store = Store::open_in_memory().unwrap();
    store
        .upsert_chats(&[chat("chat-1", "Planning", Some(at(5)))])
        .unwrap();
    store.mark_chat_read("chat-1", at(10)).unwrap();

    store
        .upsert_chats(&[chat("chat-1", "Planning", Some(at(5)))])
        .unwrap();
    let stale = store.chat("chat-1").unwrap().unwrap();
    assert!(!stale.unread);
    assert_eq!(stale.last_read_at, Some(at(10)));

    store
        .upsert_chats(&[chat("chat-1", "Planning", Some(at(12)))])
        .unwrap();
    assert!(store.chat("chat-1").unwrap().unwrap().unread);
}

#[test]
fn a_server_read_mark_replaces_the_local_one() {
    let store = Store::open_in_memory().unwrap();
    store
        .upsert_chats(&[chat("chat-1", "Planning", Some(at(5)))])
        .unwrap();
    // Read locally, but the server never got the read mark.
    store.mark_chat_read("chat-1", at(10)).unwrap();

    let mut listed = chat("chat-1", "Planning", Some(at(5)));
    listed.last_read_at = Some(at(2));
    listed.unread = true;
    listed.read_from_server = true;
    store.upsert_chats(&[listed]).unwrap();

    let synced = store.chat("chat-1").unwrap().unwrap();
    assert!(synced.unread);
    assert_eq!(synced.last_read_at, Some(at(2)));
}

#[test]
fn an_older_server_listing_does_not_replace_a_newer_read_mark() {
    let store = Store::open_in_memory().unwrap();
    let mut current = chat("chat-1", "Planning", Some(at(10)));
    current.preview_at = Some(at(10));
    current.last_read_at = Some(at(10));
    current.read_from_server = true;
    store.upsert_chats(&[current.clone()]).unwrap();

    let mut older = current;
    older.last_message_at = Some(at(5));
    older.preview_at = Some(at(5));
    older.last_read_at = Some(at(2));
    older.unread = true;
    store.upsert_chats(&[older]).unwrap();

    let kept = store.chat("chat-1").unwrap().unwrap();
    assert!(!kept.unread);
    assert_eq!(kept.last_read_at, Some(at(10)));
}

#[test]
fn a_listing_without_a_read_mark_makes_a_locally_read_chat_unread() {
    let store = Store::open_in_memory().unwrap();
    store
        .upsert_chats(&[chat("chat-1", "Planning", Some(at(5)))])
        .unwrap();
    store.mark_chat_read("chat-1", at(10)).unwrap();

    let mut listed = chat("chat-1", "Planning", Some(at(5)));
    listed.last_read_at = None;
    listed.read_from_server = true;
    store.upsert_chats(&[listed]).unwrap();

    let never_read = store.chat("chat-1").unwrap().unwrap();
    assert!(never_read.unread);
    assert_eq!(never_read.last_read_at, None);
}

#[test]
fn a_local_record_keeps_the_later_read_time() {
    let store = Store::open_in_memory().unwrap();
    store
        .upsert_chats(&[chat("chat-1", "Planning", Some(at(5)))])
        .unwrap();
    store.mark_chat_read("chat-1", at(10)).unwrap();

    let mut renamed = store.chat("chat-1").unwrap().unwrap();
    renamed.title = "Renamed".into();
    renamed.last_read_at = Some(at(1));
    renamed.unread = true;
    store.upsert_chats(&[renamed]).unwrap();

    let kept = store.chat("chat-1").unwrap().unwrap();
    assert!(!kept.unread);
    assert_eq!(kept.last_read_at, Some(at(10)));
}

#[test]
fn mark_chat_unread_sets_the_flag_and_horizon() {
    let store = Store::open_in_memory().unwrap();
    store
        .upsert_chats(&[chat("chat-1", "Planning", Some(at(5)))])
        .unwrap();
    store.mark_chat_read("chat-1", at(10)).unwrap();

    store.mark_chat_unread("chat-1", at(4)).unwrap();
    let unread = store.chat("chat-1").unwrap().unwrap();
    assert!(unread.unread);
    assert_eq!(unread.last_read_at, Some(at(4)));
}

#[test]
fn muted_flag_survives_a_chat_refresh() {
    let store = Store::open_in_memory().unwrap();
    store
        .upsert_chats(&[chat("a", "A", Some(at(1))), chat("b", "B", Some(at(2)))])
        .unwrap();
    assert!(!store.chat("a").unwrap().unwrap().muted);

    store.set_chat_muted("a", true).unwrap();
    store
        .upsert_chats(&[chat("a", "A", Some(at(3))), chat("b", "B", Some(at(2)))])
        .unwrap();
    assert!(store.chat("a").unwrap().unwrap().muted);
    assert!(!store.chat("b").unwrap().unwrap().muted);

    store.set_chat_muted("a", false).unwrap();
    assert!(!store.chat("a").unwrap().unwrap().muted);
}

#[test]
fn muted_states_touch_only_the_listed_chats() {
    let store = Store::open_in_memory().unwrap();
    store
        .upsert_chats(&[
            chat("a", "A", Some(at(1))),
            chat("b", "B", Some(at(2))),
            chat("c", "C", Some(at(3))),
        ])
        .unwrap();
    store.set_chat_muted("a", true).unwrap();
    store.set_chat_muted("c", true).unwrap();

    store
        .apply_muted_states(
            &[("a", false), ("b", true), ("gone", true)].map(|(chat_id, muted)| {
                store::MutedState {
                    chat_id: chat_id.to_owned(),
                    muted,
                    meeting_answer: Some(store::MeetingAnswer::Accepted),
                }
            }),
        )
        .unwrap();
    assert!(!store.chat("a").unwrap().unwrap().muted);
    assert!(store.chat("b").unwrap().unwrap().muted);
    assert!(store.chat("c").unwrap().unwrap().muted);
    let answer = |chat: &str| store.chat(chat).unwrap().unwrap().meeting_answer;
    assert_eq!(answer("a"), Some(store::MeetingAnswer::Accepted));
    store.set_chat_muted("a", true).unwrap();
    assert_eq!(answer("a"), Some(store::MeetingAnswer::Accepted));
    store.set_chat_muted("a", false).unwrap();
    assert_eq!(answer("a"), Some(store::MeetingAnswer::Accepted));
    store.confirm_chat_muted("a", true).unwrap();
    assert_eq!(answer("a"), Some(store::MeetingAnswer::Accepted));
    store.confirm_chat_muted("a", false).unwrap();
    assert_eq!(answer("a"), Some(store::MeetingAnswer::Unmuted));
}

#[test]
fn presence_upsert_keeps_the_latest_availability() {
    let store = Store::open_in_memory().unwrap();
    let first = [("ada".to_owned(), "Available".to_owned())];
    store.upsert_presences(&first, at(1)).unwrap();
    let second = [
        ("ada".to_owned(), "Away".to_owned()),
        ("bob".to_owned(), "Busy".to_owned()),
    ];
    store.upsert_presences(&second, at(2)).unwrap();
    let mut presences = store.presences().unwrap();
    presences.sort();
    assert_eq!(presences, second.to_vec());
}

fn activity(id: i64, minute: u32) -> store::ActivityRecord {
    store::ActivityRecord {
        id,
        conversation_id: "c1".to_owned(),
        kind: "messages".to_owned(),
        message_id: format!("m{id}"),
        actors_json: r#"[{"user_id":"user-ada","name":"Ada Example"}]"#.to_owned(),
        preview: "hello".to_owned(),
        glyphs: String::new(),
        count: 1,
        updated_at: at(minute),
        read: false,
    }
}

#[test]
fn activity_upsert_inserts_then_updates_in_place() {
    let store = Store::open_in_memory().unwrap();
    store
        .upsert_activity(&[activity(1, 5), activity(2, 9)])
        .unwrap();
    let mut changed = activity(1, 12);
    changed.count = 3;
    changed.read = true;
    store
        .upsert_activity(std::slice::from_ref(&changed))
        .unwrap();
    let records = store.activity().unwrap();
    assert_eq!(records.len(), 2);
    assert_eq!(records[0], changed);
    assert_eq!(records[1].id, 2);
}

#[test]
fn activity_prune_drops_only_older_rows() {
    let store = Store::open_in_memory().unwrap();
    store
        .upsert_activity(&[activity(1, 5), activity(2, 9), activity(3, 20)])
        .unwrap();
    assert_eq!(store.prune_activity(at(9)).unwrap(), 1);
    let ids: Vec<i64> = store
        .activity()
        .unwrap()
        .iter()
        .map(|record| record.id)
        .collect();
    assert_eq!(ids, vec![3, 2]);
}

#[test]
fn a_looked_up_name_reaches_search_and_stays_when_the_message_arrives_again() {
    let store = Store::open_in_memory().unwrap();
    store
        .upsert_chats(&[chat("channel", "Planning", Some(at(5)))])
        .unwrap();
    let sent_by = |id: &str, user_id: &str, name: Option<&str>| MessageRecord {
        sender_id: Some(user_id.into()),
        sender_name: name.map(str::to_owned),
        body_html: "<p>Scheduled a meeting</p>".into(),
        ..message("channel", id, 1)
    };
    let posts = [
        sent_by("m1", "user-ada", Some("orgid:user-ada")),
        sent_by("m2", "user-ada", None),
        sent_by("m3", "user-sam", Some("Sam Example")),
    ];
    let bot = MessageRecord {
        sender_application_id: Some("app".into()),
        ..sent_by("m4", "user-bot", None)
    };
    let call = MessageRecord {
        call_event_json: Some("{}".into()),
        ..sent_by("m5", "user-call", None)
    };
    store
        .upsert_messages(&[
            MessageRecord {
                conversation_id: "calls".into(),
                ..bot
            },
            MessageRecord {
                conversation_id: "calls".into(),
                ..call
            },
        ])
        .unwrap();
    assert!(store.unnamed_senders("calls").unwrap().is_empty());
    store.upsert_messages(&posts).unwrap();
    assert_eq!(store.unnamed_senders("channel").unwrap(), ["user-ada"]);
    assert!(store.unnamed_senders("other").unwrap().is_empty());
    assert_eq!(
        store.conversation_people("channel", 10).unwrap(),
        [("user-sam".to_owned(), "Sam Example".to_owned())]
    );
    let hits = store.search_messages("scheduled", None, 10).unwrap();
    assert_eq!(hits.len(), 3);
    assert!(hits.iter().all(|hit| {
        hit.sender_name.is_none() || hit.sender_name.as_deref() == Some("Sam Example")
    }));

    let names = HashMap::from([("user-ada".to_owned(), "Ada Example".to_owned())]);
    assert!(store.name_senders("channel", &names).unwrap());
    assert!(!store.name_senders("channel", &names).unwrap());
    assert!(store.unnamed_senders("channel").unwrap().is_empty());
    let again = store.upsert_message_changes(&posts[1..], false).unwrap();
    assert!(again.added.is_empty() && again.updated.is_empty());
    let blank = sent_by("m2", "user-ada", Some(""));
    store.upsert_messages(&[blank]).unwrap();
    let stored = store.messages("channel", None, 10).unwrap();
    let named = |id: &str| {
        let record = stored.iter().find(|record| record.message_id == id);
        record.unwrap().sender_name.clone().unwrap()
    };
    assert_eq!(named("m1"), "Ada Example");
    assert_eq!(named("m2"), "Ada Example");
    assert_eq!(named("m3"), "Sam Example");
    assert_eq!(store.search_messages("ada", None, 10).unwrap().len(), 2);
}

#[test]
fn display_names_prefer_members_then_latest_sender_name() {
    let store = Store::open_in_memory().unwrap();
    let unnamed_member = ChatRecord {
        members: vec![MemberRecord {
            user_id: Some("user-sam".to_owned()),
            display_name: UNKNOWN_USER_NAME.to_owned(),
        }],
        ..chat("chat-2", "Review", Some(at(6)))
    };
    store
        .upsert_chats(&[chat("chat-1", "Planning", Some(at(5))), unnamed_member])
        .unwrap();
    let sent_by = |message_id: &str, minute: u32, sender: &str, name: Option<&str>| MessageRecord {
        sender_id: Some(sender.to_owned()),
        sender_name: name.map(str::to_owned),
        ..message("channel", message_id, minute)
    };
    store
        .upsert_messages(&[
            sent_by("m1", 1, "user-ada", Some("Ada Sender")),
            sent_by("m2", 2, "user-sam", Some("Sam Old")),
            sent_by("m3", 3, "user-sam", Some("Sam New")),
            sent_by("m4", 4, "user-sam", None),
            sent_by("m5", 5, "user-blank", Some("")),
            sent_by("m6", 6, "user-sam", Some("orgid:user-sam")),
        ])
        .unwrap();
    let wanted: Vec<String> = [
        "user-ada",
        "user-sam",
        "user-sam",
        "user-blank",
        "user-none",
    ]
    .map(str::to_owned)
    .to_vec();
    let names = store.display_names(&wanted).unwrap();
    assert_eq!(names.len(), 2);
    assert_eq!(names["user-ada"], "Ada Example");
    assert_eq!(names["user-sam"], "Sam New");
    let stored = store.messages("channel", None, 10).unwrap();
    let unresolved = stored.iter().find(|record| record.message_id == "m6");
    assert_eq!(unresolved.unwrap().sender_name, None);
    assert!(store.display_names(&[]).unwrap().is_empty());
    let known = store.known_names().unwrap();
    for name in ["Ada Example", "Ada Sender", "Sam New"] {
        assert!(known.iter().any(|known| known == name), "{name}");
    }
}

#[test]
fn channel_tabs_keep_their_saved_order_and_are_replaced_on_refresh() {
    let store = Store::open_in_memory().unwrap();
    let tab = |tab_id: &str, open_url: Option<&str>| ChannelTabRecord {
        tab_id: tab_id.to_owned(),
        name: format!("Tab {tab_id}"),
        definition_id: "com.microsoft.teamspace.tab.web".to_owned(),
        open_url: open_url.map(str::to_owned),
    };
    let layout = |tabs: Vec<ChannelTabRecord>| {
        vec![TeamLayoutRecord {
            copy_blocked: false,
            rights: Default::default(),
            team_id: "team".to_owned(),
            hidden: false,
            channels: vec![ChannelLayoutRecord {
                substrate_group_id: None,
                threaded: false,
                external_members: false,
                access: Default::default(),
                channel_id: "channel".to_owned(),
                general: false,
                hidden: false,
                tabs,
                notifications: ChannelNotifications::default(),
            }],
        }]
    };
    store
        .replace_team_layout(&layout(vec![
            tab("b", Some("https://b.example")),
            tab("a", None),
        ]))
        .unwrap();
    let tabs = store.channel_tabs("channel").unwrap();
    let ids: Vec<&str> = tabs.iter().map(|tab| tab.tab_id.as_str()).collect();
    assert_eq!(ids, ["b", "a"]);
    assert_eq!(tabs[0].open_url.as_deref(), Some("https://b.example"));
    assert!(store.channel_tabs("other").unwrap().is_empty());
    let mut reversed = tabs.clone();
    reversed.reverse();
    store.set_channel_tabs("channel", &reversed).unwrap();
    assert_eq!(store.channel_tabs("channel").unwrap(), reversed);
    store.replace_team_layout(&layout(Vec::new())).unwrap();
    assert!(store.channel_tabs("channel").unwrap().is_empty());
}

#[test]
fn channel_notifications_default_to_feed_and_survive_layout_and_local_writes() {
    let store = Store::open_in_memory().unwrap();
    store
        .upsert_teams(&[TeamRecord {
            id: "t1".to_owned(),
            name: "Alpha".to_owned(),
        }])
        .unwrap();
    let channel = |id: &str, name: &str| ChannelRecord {
        id: id.to_owned(),
        team_id: "t1".to_owned(),
        name: name.to_owned(),
        membership_type: None,
        last_message_at: None,
        unread: false,
    };
    store
        .upsert_channels(&[channel("c1", "General"), channel("c2", "Random")])
        .unwrap();
    let team = || store.sidebar().unwrap().teams.remove(0);
    assert_eq!(
        team().channel_notifications("c2"),
        ChannelNotifications::default()
    );

    let banner = ChannelNotifications {
        level: ChannelNotificationLevel::BannerAndFeed,
        include_replies: true,
    };
    store.set_channel_notifications("c2", banner).unwrap();
    let sidebar_team = team();
    assert_eq!(sidebar_team.channel_notifications("c2"), banner);
    assert_eq!(sidebar_team.channels[0].name, "General");

    let off = ChannelNotifications {
        level: ChannelNotificationLevel::Off,
        include_replies: false,
    };
    store
        .replace_team_layout(&[TeamLayoutRecord {
            copy_blocked: false,
            rights: Default::default(),
            team_id: "t1".to_owned(),
            hidden: false,
            channels: vec![ChannelLayoutRecord {
                substrate_group_id: None,
                threaded: false,
                external_members: false,
                access: Default::default(),
                channel_id: "c2".to_owned(),
                general: false,
                hidden: false,
                tabs: Vec::new(),
                notifications: off,
            }],
        }])
        .unwrap();
    assert_eq!(team().channel_notifications("c2"), off);
}

#[test]
fn channel_mentions_are_replaced_whole_and_cleared_per_channel() {
    let store = Store::open_in_memory().unwrap();
    store
        .upsert_teams(&[TeamRecord {
            id: "t1".to_owned(),
            name: "Alpha".to_owned(),
        }])
        .unwrap();
    let channel = |id: &str, name: &str| ChannelRecord {
        id: id.to_owned(),
        team_id: "t1".to_owned(),
        name: name.to_owned(),
        membership_type: None,
        last_message_at: None,
        unread: true,
    };
    store
        .upsert_channels(&[channel("c1", "General"), channel("c2", "Random")])
        .unwrap();
    let counts = |personal, channel, team| ChannelMentions {
        personal,
        channel,
        team,
    };
    store
        .replace_channel_mentions(&[
            ("c1".to_owned(), counts(2, 0, 1)),
            ("c2".to_owned(), counts(0, 0, 0)),
        ])
        .unwrap();
    let team = || store.sidebar().unwrap().teams.remove(0);
    assert_eq!(team().channel_mentions("c1"), counts(2, 0, 1));
    assert!(!team().mentions.contains_key("c2"));
    store
        .replace_channel_mentions(&[("c2".to_owned(), counts(0, 1, 0))])
        .unwrap();
    assert_eq!(team().channel_mentions("c1"), ChannelMentions::default());
    assert_eq!(team().channel_mentions("c2"), counts(0, 1, 0));
    store.clear_channel_mentions("c2").unwrap();
    assert!(team().mentions.is_empty());
}

#[test]
fn the_team_thread_id_is_the_general_channel_id() {
    let store = Store::open_in_memory().unwrap();
    store
        .upsert_teams(&["group-a", "group-b"].map(|id| TeamRecord {
            id: id.to_owned(),
            name: id.to_owned(),
        }))
        .unwrap();
    let channel = |id: &str, team_id: &str, name: &str| ChannelRecord {
        id: id.to_owned(),
        team_id: team_id.to_owned(),
        name: name.to_owned(),
        membership_type: None,
        last_message_at: None,
        unread: false,
    };
    store
        .upsert_channels(&[
            channel("19:a-random", "group-a", "Random"),
            channel("19:a-general", "group-a", "General"),
            channel("19:b-renamed", "group-b", "Allgemein"),
            channel("19:b-other", "group-b", "Other"),
        ])
        .unwrap();
    store
        .replace_team_layout(&[TeamLayoutRecord {
            copy_blocked: false,
            rights: Default::default(),
            team_id: "group-b".to_owned(),
            hidden: false,
            channels: vec![ChannelLayoutRecord {
                substrate_group_id: None,
                threaded: false,
                external_members: false,
                access: Default::default(),
                channel_id: "19:b-renamed".to_owned(),
                general: true,
                hidden: false,
                tabs: Vec::new(),
                notifications: ChannelNotifications::default(),
            }],
        }])
        .unwrap();
    assert_eq!(
        store.team_thread_id("group-a").unwrap().as_deref(),
        Some("19:a-general")
    );
    assert_eq!(
        store.team_thread_id("group-b").unwrap().as_deref(),
        Some("19:b-renamed")
    );
    assert_eq!(store.team_thread_id("group-c").unwrap(), None);
    assert_eq!(store.verified_team_thread_id("group-a").unwrap(), None);
    store.set_channel_hidden("19:a-general", true).unwrap();
    assert_eq!(store.verified_team_thread_id("group-a").unwrap(), None);
    assert_eq!(
        store.verified_team_thread_id("group-b").unwrap().as_deref(),
        Some("19:b-renamed")
    );
    store.replace_team_layout(&[]).unwrap();
    assert_eq!(store.verified_team_thread_id("group-b").unwrap(), None);
}

#[test]
fn verified_team_thread_id_rejects_ambiguous_or_mismatched_layouts() {
    let store = Store::open_in_memory().unwrap();
    store
        .upsert_teams(&["a", "b"].map(|id| TeamRecord {
            id: id.into(),
            name: id.into(),
        }))
        .unwrap();
    store
        .upsert_channels(&[ChannelRecord {
            id: "c".into(),
            team_id: "a".into(),
            name: "General".into(),
            membership_type: None,
            last_message_at: None,
            unread: false,
        }])
        .unwrap();
    let general = |id: &str| ChannelLayoutRecord {
        channel_id: id.into(),
        general: true,
        hidden: false,
        tabs: vec![],
        notifications: ChannelNotifications::default(),
        substrate_group_id: None,
        threaded: false,
        external_members: false,
        access: Default::default(),
    };
    let layout = |team_id: &str, channels| TeamLayoutRecord {
        copy_blocked: false,
        team_id: team_id.into(),
        hidden: false,
        rights: Default::default(),
        channels,
    };
    store
        .replace_team_layout(&[layout("a", vec![general("c"), general("missing")])])
        .unwrap();
    assert_eq!(store.verified_team_thread_id("a").unwrap(), None);
    store
        .replace_team_layout(&[layout("b", vec![general("c")])])
        .unwrap();
    assert_eq!(store.verified_team_thread_id("a").unwrap(), None);
    assert_eq!(store.verified_team_thread_id("b").unwrap(), None);
}

#[test]
fn recent_messages_run_newest_first_across_scopes_with_a_cursor() {
    let store = Store::open_in_memory().unwrap();
    let mut deleted = message("chat-a", "a3", 8);
    deleted.deleted = true;
    store
        .upsert_messages(&[
            message("chat-a", "a1", 1),
            message("chat-a", "a2", 6),
            deleted,
            message("chat-b", "b1", 5),
            message("chat-b", "b2", 7),
            message("chat-c", "c1", 9),
        ])
        .unwrap();
    let scope = |conversation_id: &str, minute: u32| RecentScope {
        conversation_id: conversation_id.to_owned(),
        after: at(minute),
    };
    let scopes = [scope("chat-a", 0), scope("chat-b", 5)];
    let ids = |messages: Vec<MessageRecord>| -> Vec<String> {
        messages
            .into_iter()
            .map(|message| message.message_id)
            .collect()
    };
    assert_eq!(
        ids(store.recent_messages(&scopes, None, 10).unwrap()),
        ["b2", "a2", "a1"]
    );
    assert_eq!(
        ids(store.recent_messages(&scopes, None, 2).unwrap()),
        ["b2", "a2"]
    );
    assert_eq!(
        ids(store
            .recent_messages(&scopes, Some((at(6), "a2", "chat-a")), 10)
            .unwrap()),
        ["a1"]
    );
    assert!(store.recent_messages(&[], None, 10).unwrap().is_empty());
}

#[test]
fn recent_messages_break_ties_by_conversation_across_the_cursor() {
    let store = Store::open_in_memory().unwrap();
    store
        .upsert_messages(&[message("chat-a", "m1", 5), message("chat-b", "m1", 5)])
        .unwrap();
    let scopes: Vec<RecentScope> = ["chat-a", "chat-b"]
        .into_iter()
        .map(|conversation_id| RecentScope {
            conversation_id: conversation_id.to_owned(),
            after: at(0),
        })
        .collect();
    let first = store.recent_messages(&scopes, None, 1).unwrap();
    assert_eq!(first[0].conversation_id, "chat-b");
    let second = store
        .recent_messages(&scopes, Some((at(5), "m1", "chat-b")), 1)
        .unwrap();
    assert_eq!(second[0].conversation_id, "chat-a");
    assert!(
        store
            .recent_messages(&scopes, Some((at(5), "m1", "chat-a")), 1)
            .unwrap()
            .is_empty()
    );
}

fn call_message(message_id: &str, minute: u32) -> MessageRecord {
    MessageRecord {
        sender_id: None,
        sender_name: None,
        body_html: String::new(),
        call_event_json: Some(r#"{"phase":"Ended"}"#.to_owned()),
        ..message("c", message_id, minute)
    }
}

#[test]
fn call_event_round_trips_and_is_not_indexed_or_unread() {
    let store = Store::open_in_memory().unwrap();
    store
        .upsert_messages(&[call_message("call", 1), message("c", "text", 2)])
        .unwrap();
    let stored = store.messages("c", None, 10).unwrap();
    assert_eq!(
        stored[0].call_event_json.as_deref(),
        Some(r#"{"phase":"Ended"}"#)
    );
    assert_eq!(stored[1].call_event_json, None);
    assert_eq!(store.count_messages_after("c", None, "me").unwrap(), 1);
    assert_eq!(
        store
            .first_message_after_from_others("c", None, "me")
            .unwrap()
            .as_deref(),
        Some("text")
    );
}

#[test]
fn migration_to_v20_adds_the_call_event_column() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("old.sqlite3");
    {
        let store = Store::open(&path).unwrap();
        store.upsert_messages(&[message("c", "old", 1)]).unwrap();
        store
            .upsert_chats(&[chat("c", "Chat", Some(at(1)))])
            .unwrap();
        store.set_sync_state("c", &SyncState::default()).unwrap();
        store
            .set_sync_state("channel", &SyncState::default())
            .unwrap();
        drop(store);
        Connection::open(&path)
            .unwrap()
            .execute_batch(
                "ALTER TABLE team_layout DROP COLUMN owner; ALTER TABLE team_layout DROP COLUMN add_channel; ALTER TABLE team_layout DROP COLUMN add_private_channel; ALTER TABLE team_layout DROP COLUMN edit_channel; ALTER TABLE team_layout DROP COLUMN delete_channel; ALTER TABLE team_layout DROP COLUMN add_workflow; ALTER TABLE team_layout DROP COLUMN add_shared_channel; ALTER TABLE channel_layout DROP COLUMN substrate_group_id; ALTER TABLE channel_layout DROP COLUMN threaded; ALTER TABLE channels DROP COLUMN read_until; DROP INDEX IF EXISTS messages_by_call_event; DROP INDEX IF EXISTS messages_by_unnamed_sender; DROP INDEX IF EXISTS messages_by_unread; ALTER TABLE messages DROP COLUMN call_event_json; ALTER TABLE messages DROP COLUMN importance; ALTER TABLE chats DROP COLUMN preview_at; ALTER TABLE chats DROP COLUMN picture_url; ALTER TABLE agent_proposals DROP COLUMN subject; ALTER TABLE agent_proposals DROP COLUMN writer; ALTER TABLE agent_reaction_proposals DROP COLUMN writer; ALTER TABLE agent_reaction_proposals DROP COLUMN action; ALTER TABLE agent_reaction_proposals DROP COLUMN text; ALTER TABLE agent_reaction_proposals DROP COLUMN mentions; ALTER TABLE chats DROP COLUMN listed_departure_at; ALTER TABLE chats DROP COLUMN departure_checked_at; ALTER TABLE team_layout DROP COLUMN leave; ALTER TABLE folders DROP COLUMN unread_only; ALTER TABLE folders DROP COLUMN sort_type; ALTER TABLE folders DROP COLUMN emoji; ALTER TABLE agent_proposals DROP COLUMN send_at; ALTER TABLE agent_proposals DROP COLUMN forward; ALTER TABLE agent_proposals DROP COLUMN messages; ALTER TABLE agent_proposals DROP COLUMN importance; ALTER TABLE agent_proposals DROP COLUMN gif; ALTER TABLE chats DROP COLUMN threaded; ALTER TABLE channels DROP COLUMN host_team_id; DROP TABLE channel_shares; ALTER TABLE chats DROP COLUMN request; ALTER TABLE chats DROP COLUMN writing; ALTER TABLE chats DROP COLUMN meeting_answer; DROP TABLE guests; ALTER TABLE channel_layout DROP COLUMN external_members; ALTER TABLE channel_layout DROP COLUMN can_leave; ALTER TABLE channel_layout DROP COLUMN post_lock; ALTER TABLE channel_layout DROP COLUMN reply_lock; ALTER TABLE channel_layout DROP COLUMN change_tabs; ALTER TABLE teams DROP COLUMN thread_id; ALTER TABLE discarded_uploads DROP COLUMN agent_outbox_id; PRAGMA user_version = 19",
            )
            .unwrap();
    }
    let store = Store::open(&path).unwrap();
    assert_eq!(store.schema_version().unwrap(), store::latest_version());
    let old = store.messages("c", None, 10).unwrap();
    assert_eq!(old[0].call_event_json, None);
    assert!(store.sync_state("c").unwrap().is_none());
    assert!(store.sync_state("channel").unwrap().is_some());
    store.upsert_messages(&[call_message("call", 2)]).unwrap();
    assert!(
        store.messages("c", None, 10).unwrap()[1]
            .call_event_json
            .is_some()
    );
}

#[test]
fn migration_to_v21_refetches_chats_and_channels_for_recordings() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("old.sqlite3");
    {
        let store = Store::open(&path).unwrap();
        store
            .upsert_chats(&[chat("c", "Chat", Some(at(1)))])
            .unwrap();
        store
            .upsert_teams(&[TeamRecord {
                id: "team".to_owned(),
                name: "Team".to_owned(),
            }])
            .unwrap();
        store
            .upsert_channels(&[ChannelRecord {
                id: "channel".to_owned(),
                team_id: "team".to_owned(),
                name: "General".to_owned(),
                membership_type: None,
                last_message_at: None,
                unread: false,
            }])
            .unwrap();
        for conversation_id in ["c", "channel", "other"] {
            store
                .set_sync_state(conversation_id, &SyncState::default())
                .unwrap();
        }
        drop(store);
        Connection::open(&path)
            .unwrap()
            .execute_batch("ALTER TABLE team_layout DROP COLUMN owner; ALTER TABLE team_layout DROP COLUMN add_channel; ALTER TABLE team_layout DROP COLUMN add_private_channel; ALTER TABLE team_layout DROP COLUMN edit_channel; ALTER TABLE team_layout DROP COLUMN delete_channel; ALTER TABLE team_layout DROP COLUMN add_workflow; ALTER TABLE team_layout DROP COLUMN add_shared_channel; ALTER TABLE channel_layout DROP COLUMN substrate_group_id; ALTER TABLE channel_layout DROP COLUMN threaded; ALTER TABLE channels DROP COLUMN read_until; ALTER TABLE messages DROP COLUMN importance; ALTER TABLE chats DROP COLUMN preview_at; ALTER TABLE chats DROP COLUMN picture_url; ALTER TABLE agent_proposals DROP COLUMN subject; ALTER TABLE agent_proposals DROP COLUMN writer; ALTER TABLE agent_reaction_proposals DROP COLUMN writer; ALTER TABLE agent_reaction_proposals DROP COLUMN action; ALTER TABLE agent_reaction_proposals DROP COLUMN text; ALTER TABLE agent_reaction_proposals DROP COLUMN mentions; ALTER TABLE chats DROP COLUMN listed_departure_at; ALTER TABLE chats DROP COLUMN departure_checked_at; ALTER TABLE team_layout DROP COLUMN leave; ALTER TABLE folders DROP COLUMN unread_only; ALTER TABLE folders DROP COLUMN sort_type; ALTER TABLE folders DROP COLUMN emoji; ALTER TABLE agent_proposals DROP COLUMN send_at; ALTER TABLE agent_proposals DROP COLUMN forward; ALTER TABLE agent_proposals DROP COLUMN messages; ALTER TABLE agent_proposals DROP COLUMN importance; ALTER TABLE agent_proposals DROP COLUMN gif; ALTER TABLE chats DROP COLUMN threaded; ALTER TABLE channels DROP COLUMN host_team_id; DROP TABLE channel_shares; ALTER TABLE chats DROP COLUMN request; ALTER TABLE chats DROP COLUMN writing; ALTER TABLE chats DROP COLUMN meeting_answer; DROP TABLE guests; ALTER TABLE channel_layout DROP COLUMN external_members; ALTER TABLE channel_layout DROP COLUMN can_leave; ALTER TABLE channel_layout DROP COLUMN post_lock; ALTER TABLE channel_layout DROP COLUMN reply_lock; ALTER TABLE channel_layout DROP COLUMN change_tabs; ALTER TABLE teams DROP COLUMN thread_id; ALTER TABLE discarded_uploads DROP COLUMN agent_outbox_id; PRAGMA user_version = 20")
            .unwrap();
    }
    let store = Store::open(&path).unwrap();
    assert_eq!(store.schema_version().unwrap(), store::latest_version());
    assert!(store.sync_state("c").unwrap().is_none());
    assert!(store.sync_state("channel").unwrap().is_none());
    assert!(store.sync_state("other").unwrap().is_some());
}

fn horizon(member_id: &str, read_minute: u32, at_minute: Option<u32>) -> ReadHorizonRecord {
    ReadHorizonRecord {
        member_id: member_id.to_owned(),
        read_until: at(read_minute),
        read_at: at_minute.map(at),
    }
}

#[test]
fn migration_to_v22_adds_read_horizons_that_survive_a_reopen() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("old.sqlite3");
    {
        let store = Store::open(&path).unwrap();
        store
            .upsert_chats(&[chat("c", "Chat", Some(at(1)))])
            .unwrap();
        drop(store);
        Connection::open(&path)
            .unwrap()
            .execute_batch("ALTER TABLE team_layout DROP COLUMN owner; ALTER TABLE team_layout DROP COLUMN add_channel; ALTER TABLE team_layout DROP COLUMN add_private_channel; ALTER TABLE team_layout DROP COLUMN edit_channel; ALTER TABLE team_layout DROP COLUMN delete_channel; ALTER TABLE team_layout DROP COLUMN add_workflow; ALTER TABLE team_layout DROP COLUMN add_shared_channel; ALTER TABLE channel_layout DROP COLUMN substrate_group_id; ALTER TABLE channel_layout DROP COLUMN threaded; ALTER TABLE channels DROP COLUMN read_until; DROP TABLE read_horizons; ALTER TABLE messages DROP COLUMN importance; ALTER TABLE chats DROP COLUMN preview_at; ALTER TABLE chats DROP COLUMN picture_url; ALTER TABLE agent_proposals DROP COLUMN subject; ALTER TABLE agent_proposals DROP COLUMN writer; ALTER TABLE agent_reaction_proposals DROP COLUMN writer; ALTER TABLE agent_reaction_proposals DROP COLUMN action; ALTER TABLE agent_reaction_proposals DROP COLUMN text; ALTER TABLE agent_reaction_proposals DROP COLUMN mentions; ALTER TABLE chats DROP COLUMN listed_departure_at; ALTER TABLE chats DROP COLUMN departure_checked_at; ALTER TABLE team_layout DROP COLUMN leave; ALTER TABLE folders DROP COLUMN unread_only; ALTER TABLE folders DROP COLUMN sort_type; ALTER TABLE folders DROP COLUMN emoji; ALTER TABLE agent_proposals DROP COLUMN send_at; ALTER TABLE agent_proposals DROP COLUMN forward; ALTER TABLE agent_proposals DROP COLUMN messages; ALTER TABLE agent_proposals DROP COLUMN importance; ALTER TABLE agent_proposals DROP COLUMN gif; ALTER TABLE chats DROP COLUMN threaded; ALTER TABLE channels DROP COLUMN host_team_id; DROP TABLE channel_shares; ALTER TABLE chats DROP COLUMN request; ALTER TABLE chats DROP COLUMN writing; ALTER TABLE chats DROP COLUMN meeting_answer; DROP TABLE guests; ALTER TABLE channel_layout DROP COLUMN external_members; ALTER TABLE channel_layout DROP COLUMN can_leave; ALTER TABLE channel_layout DROP COLUMN post_lock; ALTER TABLE channel_layout DROP COLUMN reply_lock; ALTER TABLE channel_layout DROP COLUMN change_tabs; ALTER TABLE teams DROP COLUMN thread_id; ALTER TABLE discarded_uploads DROP COLUMN agent_outbox_id; PRAGMA user_version = 21")
            .unwrap();
    }
    let store = Store::open(&path).unwrap();
    assert_eq!(store.schema_version().unwrap(), store::latest_version());
    assert!(store.read_horizons("c").unwrap().is_empty());
    let horizons = [
        horizon("8:orgid:ada", 3, Some(4)),
        horizon("8:orgid:bob", 2, None),
    ];
    store.set_read_horizons("c", &horizons).unwrap();
    drop(store);
    let reopened = Store::open(&path).unwrap();
    assert_eq!(reopened.read_horizons("c").unwrap(), horizons);
}

#[test]
fn setting_read_horizons_replaces_the_conversation_only() {
    let store = Store::open_in_memory().unwrap();
    let first = [
        horizon("8:orgid:ada", 3, None),
        horizon("8:orgid:bob", 2, None),
    ];
    store.set_read_horizons("c", &first).unwrap();
    store
        .set_read_horizons("other", &[horizon("8:orgid:cy", 1, None)])
        .unwrap();
    let second = [horizon("8:orgid:ada", 5, Some(6))];
    store.set_read_horizons("c", &second).unwrap();
    assert_eq!(store.read_horizons("c").unwrap(), second);
    assert_eq!(store.read_horizons("other").unwrap().len(), 1);
}

#[test]
fn local_show_hide_and_channel_pin_writes_reach_the_sidebar() {
    let store = Store::open_in_memory().unwrap();
    store
        .upsert_teams(&[TeamRecord {
            id: "t1".to_owned(),
            name: "Alpha".to_owned(),
        }])
        .unwrap();
    let channel = |id: &str, name: &str| ChannelRecord {
        id: id.to_owned(),
        team_id: "t1".to_owned(),
        name: name.to_owned(),
        membership_type: None,
        last_message_at: None,
        unread: false,
    };
    store
        .upsert_channels(&[channel("c1", "General"), channel("c2", "Random")])
        .unwrap();
    let team = || store.sidebar().unwrap().teams.remove(0);

    store.set_channel_hidden("c2", true).unwrap();
    store.set_team_hidden("t1", true).unwrap();
    let hidden = team();
    assert_eq!(hidden.hidden_channel_ids, vec!["c2".to_owned()]);
    assert!(hidden.hidden);
    assert_eq!(hidden.channels[0].name, "General");

    store.set_channel_hidden("c2", false).unwrap();
    store.set_team_hidden("t1", false).unwrap();
    let shown = team();
    assert!(shown.hidden_channel_ids.is_empty());
    assert!(!shown.hidden);

    store
        .replace_pinned_channels(&["c2".to_owned(), "c1".to_owned()])
        .unwrap();
    assert_eq!(store.pinned_channel_ids().unwrap(), vec!["c2", "c1"]);
}

#[test]
fn migration_to_v25_drops_copies_stored_under_a_float_id() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("old.sqlite3");
    {
        let store = Store::open(&path).unwrap();
        store
            .upsert_messages(&[
                message("c", "1793871826192.0", 1),
                message("c", "1793871826192", 1),
            ])
            .unwrap();
        drop(store);
        Connection::open(&path)
            .unwrap()
            .execute_batch("ALTER TABLE team_layout DROP COLUMN owner; ALTER TABLE team_layout DROP COLUMN add_channel; ALTER TABLE team_layout DROP COLUMN add_private_channel; ALTER TABLE team_layout DROP COLUMN edit_channel; ALTER TABLE team_layout DROP COLUMN delete_channel; ALTER TABLE team_layout DROP COLUMN add_workflow; ALTER TABLE team_layout DROP COLUMN add_shared_channel; ALTER TABLE channel_layout DROP COLUMN substrate_group_id; ALTER TABLE channel_layout DROP COLUMN threaded; ALTER TABLE channels DROP COLUMN read_until; ALTER TABLE chats DROP COLUMN preview_at; ALTER TABLE chats DROP COLUMN picture_url; ALTER TABLE agent_proposals DROP COLUMN subject; ALTER TABLE agent_proposals DROP COLUMN writer; ALTER TABLE agent_reaction_proposals DROP COLUMN writer; ALTER TABLE agent_reaction_proposals DROP COLUMN action; ALTER TABLE agent_reaction_proposals DROP COLUMN text; ALTER TABLE agent_reaction_proposals DROP COLUMN mentions; ALTER TABLE chats DROP COLUMN listed_departure_at; ALTER TABLE chats DROP COLUMN departure_checked_at; ALTER TABLE team_layout DROP COLUMN leave; ALTER TABLE folders DROP COLUMN unread_only; ALTER TABLE folders DROP COLUMN sort_type; ALTER TABLE folders DROP COLUMN emoji; ALTER TABLE agent_proposals DROP COLUMN send_at; ALTER TABLE agent_proposals DROP COLUMN forward; ALTER TABLE agent_proposals DROP COLUMN messages; ALTER TABLE agent_proposals DROP COLUMN importance; ALTER TABLE agent_proposals DROP COLUMN gif; ALTER TABLE chats DROP COLUMN threaded; ALTER TABLE channels DROP COLUMN host_team_id; DROP TABLE channel_shares; ALTER TABLE chats DROP COLUMN request; ALTER TABLE chats DROP COLUMN writing; ALTER TABLE chats DROP COLUMN meeting_answer; DROP TABLE guests; ALTER TABLE channel_layout DROP COLUMN external_members; ALTER TABLE channel_layout DROP COLUMN can_leave; ALTER TABLE channel_layout DROP COLUMN post_lock; ALTER TABLE channel_layout DROP COLUMN reply_lock; ALTER TABLE channel_layout DROP COLUMN change_tabs; ALTER TABLE teams DROP COLUMN thread_id; ALTER TABLE discarded_uploads DROP COLUMN agent_outbox_id; PRAGMA user_version = 24")
            .unwrap();
    }
    let store = Store::open(&path).unwrap();
    let ids = ["1793871826192.0".to_owned(), "1793871826192".to_owned()];
    let found = store.messages_by_id("c", &ids).unwrap();
    assert_eq!(found.len(), 1);
    assert!(found.contains_key("1793871826192"));
}

#[test]
fn team_rights_come_back_with_the_sidebar() {
    let store = Store::open_in_memory().unwrap();
    store
        .upsert_teams(&[TeamRecord {
            id: "team".to_owned(),
            name: "Team".to_owned(),
        }])
        .unwrap();
    assert_eq!(
        store.sidebar().unwrap().teams[0].rights,
        TeamRights::default()
    );
    let rights = TeamRights {
        owner: false,
        add_channel: true,
        add_private_channel: true,
        add_shared_channel: true,
        edit_channel: false,
        delete_channel: true,
        leave: true,
        add_workflow: true,
    };
    store
        .replace_team_layout(&[TeamLayoutRecord {
            copy_blocked: false,
            team_id: "team".to_owned(),
            hidden: false,
            rights,
            channels: Vec::new(),
        }])
        .unwrap();
    assert_eq!(store.sidebar().unwrap().teams[0].rights, rights);
}

#[test]
fn migration_to_v29_names_departed_people_from_their_messages() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("old.sqlite3");
    {
        let store = Store::open(&path).unwrap();
        store.upsert_chats(&[chat("c", "?", Some(at(1)))]).unwrap();
        store
            .upsert_chats(&[chat("gone", "?", Some(at(2)))])
            .unwrap();
        store.upsert_messages(&[message("c", "m1", 1)]).unwrap();
        store.set_meta("me_user_id", "user-me").unwrap();
        drop(store);
        Connection::open(&path)
            .unwrap()
            .execute_batch(
                "UPDATE chats SET kind = 'oneOnOne', member_summary = '?';
                 DELETE FROM chat_members;
                 INSERT INTO chat_members VALUES ('c', 0, 'user-me', 'Me'), ('c', 1, 'user-ada', '?');
                 INSERT INTO chat_members VALUES ('gone', 0, 'user-me', 'Me'), ('gone', 1, 'user-zed', '?');
                 ALTER TABLE chats DROP COLUMN picture_url; ALTER TABLE agent_proposals DROP COLUMN subject; ALTER TABLE agent_proposals DROP COLUMN writer; ALTER TABLE agent_reaction_proposals DROP COLUMN writer; ALTER TABLE agent_reaction_proposals DROP COLUMN action; ALTER TABLE agent_reaction_proposals DROP COLUMN text; ALTER TABLE agent_reaction_proposals DROP COLUMN mentions; ALTER TABLE chats DROP COLUMN listed_departure_at; ALTER TABLE chats DROP COLUMN departure_checked_at; ALTER TABLE team_layout DROP COLUMN leave; ALTER TABLE folders DROP COLUMN unread_only; ALTER TABLE folders DROP COLUMN sort_type; ALTER TABLE channel_layout DROP COLUMN threaded; ALTER TABLE folders DROP COLUMN emoji; ALTER TABLE agent_proposals DROP COLUMN send_at; ALTER TABLE agent_proposals DROP COLUMN forward; ALTER TABLE agent_proposals DROP COLUMN messages; ALTER TABLE agent_proposals DROP COLUMN importance; ALTER TABLE agent_proposals DROP COLUMN gif; ALTER TABLE chats DROP COLUMN threaded; ALTER TABLE channels DROP COLUMN host_team_id; DROP TABLE channel_shares; ALTER TABLE chats DROP COLUMN request; ALTER TABLE team_layout DROP COLUMN add_workflow; ALTER TABLE team_layout DROP COLUMN add_shared_channel; ALTER TABLE chats DROP COLUMN writing; ALTER TABLE chats DROP COLUMN meeting_answer; DROP TABLE guests; ALTER TABLE channel_layout DROP COLUMN external_members; ALTER TABLE channel_layout DROP COLUMN can_leave; ALTER TABLE channel_layout DROP COLUMN post_lock; ALTER TABLE channel_layout DROP COLUMN reply_lock; ALTER TABLE channel_layout DROP COLUMN change_tabs; ALTER TABLE teams DROP COLUMN thread_id; ALTER TABLE discarded_uploads DROP COLUMN agent_outbox_id; PRAGMA user_version = 28",
            )
            .unwrap();
    }
    let store = Store::open(&path).unwrap();
    let named = store.chat("c").unwrap().unwrap();
    assert_eq!(named.title, "Ada Example");
    assert_eq!(named.member_summary, "Ada Example");
    assert_eq!(
        store.chat("gone").unwrap().unwrap().title,
        UNKNOWN_USER_NAME
    );
}

#[test]
fn migration_to_v37_asks_again_for_chats_completed_without_an_older_page_link() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("old.sqlite3");
    let complete = SyncState {
        newest_seen: Some(at(9)),
        oldest_loaded: Some(at(9)),
        has_more: false,
        older_cursor: None,
        delta_link: None,
    };
    {
        let store = Store::open(&path).unwrap();
        store
            .upsert_chats(&[chat("chat", "A", Some(at(9)))])
            .unwrap();
        store.set_sync_state("chat", &complete).unwrap();
        store.set_sync_state("48:notes", &complete).unwrap();
        store
            .set_sync_state("19:channel@thread.tacv2", &complete)
            .unwrap();
        drop(store);
        Connection::open(&path)
            .unwrap()
            .execute_batch("ALTER TABLE agent_proposals DROP COLUMN writer; ALTER TABLE agent_reaction_proposals DROP COLUMN writer; ALTER TABLE agent_reaction_proposals DROP COLUMN action; ALTER TABLE agent_reaction_proposals DROP COLUMN text; ALTER TABLE agent_reaction_proposals DROP COLUMN mentions; ALTER TABLE chats DROP COLUMN listed_departure_at; ALTER TABLE chats DROP COLUMN departure_checked_at; ALTER TABLE team_layout DROP COLUMN leave; ALTER TABLE folders DROP COLUMN unread_only; ALTER TABLE folders DROP COLUMN sort_type; ALTER TABLE channel_layout DROP COLUMN threaded; ALTER TABLE folders DROP COLUMN emoji; ALTER TABLE agent_proposals DROP COLUMN send_at; ALTER TABLE agent_proposals DROP COLUMN forward; ALTER TABLE agent_proposals DROP COLUMN messages; ALTER TABLE agent_proposals DROP COLUMN importance; ALTER TABLE agent_proposals DROP COLUMN gif; ALTER TABLE chats DROP COLUMN threaded; ALTER TABLE channels DROP COLUMN host_team_id; DROP TABLE channel_shares; ALTER TABLE chats DROP COLUMN request; ALTER TABLE team_layout DROP COLUMN add_workflow; ALTER TABLE team_layout DROP COLUMN add_shared_channel; ALTER TABLE chats DROP COLUMN writing; ALTER TABLE chats DROP COLUMN meeting_answer; DROP TABLE guests; ALTER TABLE channel_layout DROP COLUMN external_members; ALTER TABLE channel_layout DROP COLUMN can_leave; ALTER TABLE channel_layout DROP COLUMN post_lock; ALTER TABLE channel_layout DROP COLUMN reply_lock; ALTER TABLE channel_layout DROP COLUMN change_tabs; ALTER TABLE teams DROP COLUMN thread_id; ALTER TABLE discarded_uploads DROP COLUMN agent_outbox_id; PRAGMA user_version = 36")
            .unwrap();
    }
    let store = Store::open(&path).unwrap();
    let chat = store.sync_state("chat").unwrap().unwrap();
    assert!(chat.has_more);
    assert_eq!(chat.older_cursor, None);
    assert_eq!(chat.oldest_loaded, Some(at(9)));
    assert!(store.sync_state("48:notes").unwrap().unwrap().has_more);
    let channel = store
        .sync_state("19:channel@thread.tacv2")
        .unwrap()
        .unwrap();
    assert!(!channel.has_more);
    assert_eq!(channel.oldest_loaded, Some(at(9)));
}

#[test]
fn a_chat_keeps_the_older_page_link_of_the_chat_service() {
    let store = Store::open_in_memory().unwrap();
    let link = "https://teams.cloud.microsoft/api/chatsvc/emea/v1/users/ME/conversations/19%3Aa%40thread.v2/messages?startTime=1&syncState=c29tZQ%3D%3D&pageSize=50";
    let state = SyncState {
        newest_seen: Some(at(9)),
        oldest_loaded: Some(at(5)),
        has_more: true,
        older_cursor: Some(link.to_owned()),
        delta_link: None,
    };
    store.set_sync_state("19:a@thread.v2", &state).unwrap();
    assert_eq!(store.sync_state("19:a@thread.v2").unwrap(), Some(state));
}

#[test]
fn the_sidebar_lists_the_channels_marked_as_threads() {
    let store = Store::open_in_memory().unwrap();
    store
        .upsert_teams(&[TeamRecord {
            id: "a".into(),
            name: "Team".into(),
        }])
        .unwrap();
    let channel = |id: &str| ChannelRecord {
        id: id.into(),
        team_id: "a".into(),
        name: id.into(),
        membership_type: None,
        last_message_at: None,
        unread: false,
    };
    store
        .upsert_channels(&[channel("threads"), channel("posts")])
        .unwrap();
    let layout = |id: &str, threaded| ChannelLayoutRecord {
        channel_id: id.into(),
        general: false,
        hidden: false,
        tabs: vec![],
        notifications: ChannelNotifications::default(),
        substrate_group_id: None,
        threaded,
        external_members: false,
        access: Default::default(),
    };
    store
        .replace_team_layout(&[TeamLayoutRecord {
            copy_blocked: false,
            team_id: "a".into(),
            hidden: false,
            rights: Default::default(),
            channels: vec![layout("threads", true), layout("posts", false)],
        }])
        .unwrap();
    assert_eq!(
        store.sidebar().unwrap().teams[0].threaded_channel_ids,
        ["threads"]
    );
}

#[test]
fn migration_to_v45_adds_the_threads_flag_and_asks_for_the_team_layout_again() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("old.sqlite3");
    {
        let store = Store::open(&path).unwrap();
        store.set_meta("team_layout_refreshed_at", "1").unwrap();
        store.set_meta("kept", "{}").unwrap();
        store
            .upsert_teams(&[TeamRecord {
                id: "a".into(),
                name: "Team".into(),
            }])
            .unwrap();
        store
            .upsert_channels(&[ChannelRecord {
                id: "c".into(),
                team_id: "a".into(),
                name: "Channel".into(),
                membership_type: None,
                last_message_at: None,
                unread: false,
            }])
            .unwrap();
        store
            .replace_team_layout(&[TeamLayoutRecord {
                copy_blocked: false,
                team_id: "a".into(),
                hidden: false,
                rights: Default::default(),
                channels: vec![ChannelLayoutRecord {
                    channel_id: "c".into(),
                    general: false,
                    hidden: true,
                    tabs: vec![],
                    notifications: ChannelNotifications::default(),
                    substrate_group_id: None,
                    threaded: false,
                    external_members: false,
                    access: Default::default(),
                }],
            }])
            .unwrap();
        drop(store);
        Connection::open(&path)
            .unwrap()
            .execute_batch(
                "ALTER TABLE channel_layout DROP COLUMN threaded;
                 ALTER TABLE team_layout DROP COLUMN leave; ALTER TABLE folders DROP COLUMN unread_only; ALTER TABLE folders DROP COLUMN emoji;
                 ALTER TABLE agent_proposals DROP COLUMN send_at; ALTER TABLE agent_proposals DROP COLUMN forward; ALTER TABLE agent_proposals DROP COLUMN messages; ALTER TABLE agent_proposals DROP COLUMN importance; ALTER TABLE agent_proposals DROP COLUMN gif; ALTER TABLE chats DROP COLUMN threaded; ALTER TABLE channels DROP COLUMN host_team_id; DROP TABLE channel_shares; ALTER TABLE chats DROP COLUMN request; ALTER TABLE team_layout DROP COLUMN add_workflow; ALTER TABLE team_layout DROP COLUMN add_shared_channel; ALTER TABLE chats DROP COLUMN writing; ALTER TABLE chats DROP COLUMN meeting_answer; DROP TABLE guests; ALTER TABLE channel_layout DROP COLUMN external_members; ALTER TABLE channel_layout DROP COLUMN can_leave; ALTER TABLE channel_layout DROP COLUMN post_lock; ALTER TABLE channel_layout DROP COLUMN reply_lock; ALTER TABLE channel_layout DROP COLUMN change_tabs; ALTER TABLE teams DROP COLUMN thread_id; ALTER TABLE discarded_uploads DROP COLUMN agent_outbox_id; PRAGMA user_version = 44;",
            )
            .unwrap();
    }
    let store = Store::open(&path).unwrap();
    assert_eq!(store.meta("team_layout_refreshed_at").unwrap(), None);
    assert_eq!(store.meta("kept").unwrap().as_deref(), Some("{}"));
    let team = &store.sidebar().unwrap().teams[0];
    assert_eq!(team.hidden_channel_ids, ["c"]);
    assert!(team.threaded_channel_ids.is_empty());
}

#[test]
fn a_shared_channel_is_listed_once_under_a_team_that_is_not_hidden() {
    let directory = tempfile::tempdir().unwrap();
    let store = Store::open(&directory.path().join("store.db")).unwrap();
    let team = |id: &str, name: &str| TeamRecord {
        id: id.to_owned(),
        name: name.to_owned(),
    };
    store
        .upsert_teams(&[team("t1", "Alpha"), team("t2", "Beta")])
        .unwrap();
    store
        .upsert_channels(&[ChannelRecord {
            id: "c".into(),
            team_id: "t1".into(),
            name: "Shared".into(),
            membership_type: Some("shared".into()),
            last_message_at: None,
            unread: false,
        }])
        .unwrap();
    store.set_channel_shares("t2", &["c".to_owned()]).unwrap();
    let layout = |team_id: &str, hidden: bool| TeamLayoutRecord {
        copy_blocked: false,
        team_id: team_id.to_owned(),
        hidden,
        rights: Default::default(),
        channels: vec![],
    };
    let listed_under = || {
        let sidebar = store.sidebar().unwrap();
        let listed: Vec<String> = (sidebar.channels_once())
            .map(|(team, _)| team.team.id.clone())
            .collect();
        listed
    };

    store
        .replace_team_layout(&[layout("t1", true), layout("t2", false)])
        .unwrap();
    assert_eq!(listed_under(), ["t2"]);

    store
        .replace_team_layout(&[layout("t1", true), layout("t2", true)])
        .unwrap();
    assert_eq!(listed_under(), ["t1"]);
}

#[test]
fn migration_to_v39_forgets_outsiders_and_the_caches_that_would_skip_relearning_them() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("old.sqlite3");
    {
        let store = Store::open(&path).unwrap();
        store
            .upsert_external_people(&[("ann".to_owned(), Some("Other Corp".to_owned()))])
            .unwrap();
        for key in [
            "chats_full_refreshed_at",
            "native_profiles",
            "native_rosters",
            "kept",
        ] {
            store.set_meta(key, "{}").unwrap();
        }
        drop(store);
        Connection::open(&path)
            .unwrap()
            .execute_batch(
                "ALTER TABLE agent_proposals DROP COLUMN writer;
                 ALTER TABLE agent_reaction_proposals DROP COLUMN writer;
                 ALTER TABLE agent_reaction_proposals DROP COLUMN action;
                 ALTER TABLE agent_reaction_proposals DROP COLUMN text;
                 ALTER TABLE agent_reaction_proposals DROP COLUMN mentions;
                 ALTER TABLE chats DROP COLUMN listed_departure_at; ALTER TABLE chats DROP COLUMN departure_checked_at; ALTER TABLE team_layout DROP COLUMN leave; ALTER TABLE folders DROP COLUMN unread_only; ALTER TABLE folders DROP COLUMN sort_type; ALTER TABLE channel_layout DROP COLUMN threaded; ALTER TABLE folders DROP COLUMN emoji; ALTER TABLE agent_proposals DROP COLUMN send_at; ALTER TABLE agent_proposals DROP COLUMN forward; ALTER TABLE agent_proposals DROP COLUMN messages; ALTER TABLE agent_proposals DROP COLUMN importance; ALTER TABLE agent_proposals DROP COLUMN gif; ALTER TABLE chats DROP COLUMN threaded; ALTER TABLE channels DROP COLUMN host_team_id; DROP TABLE channel_shares; ALTER TABLE chats DROP COLUMN request; ALTER TABLE team_layout DROP COLUMN add_workflow; ALTER TABLE team_layout DROP COLUMN add_shared_channel; ALTER TABLE chats DROP COLUMN writing; ALTER TABLE chats DROP COLUMN meeting_answer; DROP TABLE guests; ALTER TABLE channel_layout DROP COLUMN external_members; ALTER TABLE channel_layout DROP COLUMN can_leave; ALTER TABLE channel_layout DROP COLUMN post_lock; ALTER TABLE channel_layout DROP COLUMN reply_lock; ALTER TABLE channel_layout DROP COLUMN change_tabs; ALTER TABLE teams DROP COLUMN thread_id; ALTER TABLE discarded_uploads DROP COLUMN agent_outbox_id; PRAGMA user_version = 38;",
            )
            .unwrap();
    }
    let store = Store::open(&path).unwrap();
    assert!(store.external_people().unwrap().is_empty());
    for key in [
        "chats_full_refreshed_at",
        "native_profiles",
        "native_rosters",
    ] {
        assert_eq!(store.meta(key).unwrap(), None, "{key}");
    }
    assert_eq!(store.meta("kept").unwrap().as_deref(), Some("{}"));
}

#[test]
fn migration_to_v47_keeps_existing_folders_without_an_icon() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("old.sqlite3");
    {
        let store = Store::open(&path).unwrap();
        store
            .replace_folders(
                &[FolderRecord {
                    id: "work".into(),
                    name: "Work".into(),
                    kind: "UserCreated".into(),
                    expanded: true,
                    sort_type: None,
                    unread_only: false,
                    conversation_ids: Vec::new(),
                    emoji: None,
                }],
                &[],
            )
            .unwrap();
        drop(store);
        Connection::open(&path)
            .unwrap()
            .execute_batch("ALTER TABLE team_layout DROP COLUMN leave; ALTER TABLE folders DROP COLUMN unread_only; ALTER TABLE folders DROP COLUMN emoji; ALTER TABLE agent_proposals DROP COLUMN send_at; ALTER TABLE agent_proposals DROP COLUMN forward; ALTER TABLE agent_proposals DROP COLUMN messages; ALTER TABLE agent_proposals DROP COLUMN importance; ALTER TABLE agent_proposals DROP COLUMN gif; ALTER TABLE chats DROP COLUMN threaded; ALTER TABLE channels DROP COLUMN host_team_id; DROP TABLE channel_shares; ALTER TABLE chats DROP COLUMN request; ALTER TABLE team_layout DROP COLUMN add_workflow; ALTER TABLE team_layout DROP COLUMN add_shared_channel; ALTER TABLE chats DROP COLUMN writing; ALTER TABLE chats DROP COLUMN meeting_answer; DROP TABLE guests; ALTER TABLE channel_layout DROP COLUMN external_members; ALTER TABLE channel_layout DROP COLUMN can_leave; ALTER TABLE channel_layout DROP COLUMN post_lock; ALTER TABLE channel_layout DROP COLUMN reply_lock; ALTER TABLE channel_layout DROP COLUMN change_tabs; ALTER TABLE teams DROP COLUMN thread_id; ALTER TABLE discarded_uploads DROP COLUMN agent_outbox_id; PRAGMA user_version = 46")
            .unwrap();
    }
    let store = Store::open(&path).unwrap();
    let folders = store.folders().unwrap();
    assert_eq!(folders.len(), 1);
    assert_eq!(folders[0].name, "Work");
    assert_eq!(folders[0].emoji, None);
    assert_eq!(store.schema_version().unwrap(), store::latest_version());
}

#[test]
fn migration_to_v38_forgets_the_time_of_lines_older_code_could_not_read() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("old.sqlite3");
    {
        let store = Store::open(&path).unwrap();
        let mut empty = chat("empty", "A", Some(at(9)));
        empty.preview_at = Some(at(9));
        let mut deleted = chat("deleted", "B", Some(at(9)));
        deleted.preview_at = Some(at(9));
        deleted.last_message_deleted = true;
        let mut line = chat("line", "C", Some(at(9)));
        line.preview_at = Some(at(9));
        line.last_message_preview = Some("See you there".to_owned());
        store.upsert_chats(&[empty, deleted, line]).unwrap();
        drop(store);
        Connection::open(&path)
            .unwrap()
            .execute_batch("ALTER TABLE agent_proposals DROP COLUMN writer; ALTER TABLE agent_reaction_proposals DROP COLUMN writer; ALTER TABLE agent_reaction_proposals DROP COLUMN action; ALTER TABLE agent_reaction_proposals DROP COLUMN text; ALTER TABLE agent_reaction_proposals DROP COLUMN mentions; ALTER TABLE chats DROP COLUMN listed_departure_at; ALTER TABLE chats DROP COLUMN departure_checked_at; ALTER TABLE team_layout DROP COLUMN leave; ALTER TABLE folders DROP COLUMN unread_only; ALTER TABLE folders DROP COLUMN sort_type; ALTER TABLE channel_layout DROP COLUMN threaded; ALTER TABLE folders DROP COLUMN emoji; ALTER TABLE agent_proposals DROP COLUMN send_at; ALTER TABLE agent_proposals DROP COLUMN forward; ALTER TABLE agent_proposals DROP COLUMN messages; ALTER TABLE agent_proposals DROP COLUMN importance; ALTER TABLE agent_proposals DROP COLUMN gif; ALTER TABLE chats DROP COLUMN threaded; ALTER TABLE channels DROP COLUMN host_team_id; DROP TABLE channel_shares; ALTER TABLE chats DROP COLUMN request; ALTER TABLE team_layout DROP COLUMN add_workflow; ALTER TABLE team_layout DROP COLUMN add_shared_channel; ALTER TABLE chats DROP COLUMN writing; ALTER TABLE chats DROP COLUMN meeting_answer; DROP TABLE guests; ALTER TABLE channel_layout DROP COLUMN external_members; ALTER TABLE channel_layout DROP COLUMN can_leave; ALTER TABLE channel_layout DROP COLUMN post_lock; ALTER TABLE channel_layout DROP COLUMN reply_lock; ALTER TABLE channel_layout DROP COLUMN change_tabs; ALTER TABLE teams DROP COLUMN thread_id; ALTER TABLE discarded_uploads DROP COLUMN agent_outbox_id; PRAGMA user_version = 37")
            .unwrap();
    }
    let store = Store::open(&path).unwrap();
    assert_eq!(store.chat("empty").unwrap().unwrap().preview_at, None);
    let deleted = store.chat("deleted").unwrap().unwrap();
    assert!(deleted.last_message_deleted);
    assert_eq!(deleted.preview_at, Some(at(9)));
    let line = store.chat("line").unwrap().unwrap();
    assert_eq!(line.preview_at, Some(at(9)));
    assert_eq!(line.last_message_preview.as_deref(), Some("See you there"));

    let older = ChatPreview {
        text: Some("before the departure"),
        sender_id: None,
        sender_name: None,
        deleted: false,
    };
    // An older page never fills it; the newest messages of the chat do.
    assert!(
        !store
            .update_chat_preview("empty", at(5), &older, false)
            .unwrap()
    );
    assert!(
        store
            .update_chat_preview("empty", at(5), &older, true)
            .unwrap()
    );
    assert!(
        !store
            .update_chat_preview("deleted", at(5), &older, true)
            .unwrap()
    );
    assert!(
        !store
            .update_chat_preview("line", at(5), &older, true)
            .unwrap()
    );
    let filled = store.chat("empty").unwrap().unwrap();
    assert_eq!(
        filled.last_message_preview.as_deref(),
        Some("before the departure")
    );
    assert_eq!(filled.last_message_at, Some(at(9)));
}

#[test]
fn a_listed_departure_keeps_the_stored_chat_time() {
    let store = Store::open_in_memory().unwrap();
    store
        .upsert_chats(&[chat("group", "Crew", Some(at(10)))])
        .unwrap();
    let mut left = chat("group", "Crew", Some(at(11)));
    left.keeps_stored_time = true;
    store.upsert_chats(&[left.clone()]).unwrap();
    assert_eq!(
        store.chat("group").unwrap().unwrap().last_message_at,
        Some(at(10))
    );

    // Cached messages that stop short of the stored time do not lower it.
    store
        .upsert_messages(&[message("group", "older", 9)])
        .unwrap();
    store.upsert_chats(&[left]).unwrap();
    assert_eq!(
        store.chat("group").unwrap().unwrap().last_message_at,
        Some(at(10))
    );

    // A chat seen for the first time has no other time than the listed one.
    let mut first = chat("new", "New", Some(at(11)));
    first.keeps_stored_time = true;
    store.upsert_chats(&[first]).unwrap();
    assert_eq!(
        store.chat("new").unwrap().unwrap().last_message_at,
        Some(at(11))
    );
}

#[test]
fn a_listed_departure_is_checked_once_for_an_earlier_message() {
    let store = Store::open_in_memory().unwrap();
    store
        .upsert_chats(&[chat("group", "Crew", Some(at(10)))])
        .unwrap();
    assert!(store.chats_with_unchecked_departure(10).unwrap().is_empty());
    let mut left = chat("group", "Crew", Some(at(11)));
    left.keeps_stored_time = true;
    store.upsert_chats(&[left.clone()]).unwrap();
    let ids = ["group".to_owned()];
    assert_eq!(
        store.chat_listed_departures(&ids).unwrap()["group"],
        Some(at(11))
    );
    assert_eq!(
        store.chats_with_unchecked_departure(10).unwrap(),
        [("group".to_owned(), at(11))]
    );
    // The chat keeps its time; read, hidden or cleared, it goes up to the departure.
    assert_eq!(
        store.chat("group").unwrap().unwrap().last_message_at,
        Some(at(10))
    );
    assert_eq!(store.newest_listed_at("group").unwrap(), Some(at(11)));
    assert_eq!(store.newest_listed_at("missing").unwrap(), None);

    store.set_departure_checked("group", at(11)).unwrap();
    assert!(store.chats_with_unchecked_departure(10).unwrap().is_empty());
    // An older listing does not take the listed departure back.
    let mut older = left.clone();
    older.last_message_at = Some(at(10));
    store.upsert_chats(&[older]).unwrap();
    assert_eq!(
        store.chat_listed_departures(&ids).unwrap()["group"],
        Some(at(11))
    );
    // Nor does one listed without a time.
    let mut untimed = left.clone();
    untimed.last_message_at = None;
    store.upsert_chats(&[untimed]).unwrap();
    assert_eq!(
        store.chat_listed_departures(&ids).unwrap()["group"],
        Some(at(11))
    );

    // A newer departure is checked again.
    left.last_message_at = Some(at(12));
    store.upsert_chats(&[left]).unwrap();
    assert_eq!(
        store.chats_with_unchecked_departure(10).unwrap(),
        [("group".to_owned(), at(12))]
    );

    // A record that is not a listed departure and not newer keeps it: an older listing, or the
    // stored row written back after a rename.
    let stored = store.chat("group").unwrap().unwrap();
    store.upsert_chats(&[stored]).unwrap();
    store
        .upsert_chats(&[chat("group", "Crew", Some(at(9)))])
        .unwrap();
    assert_eq!(
        store.chat_listed_departures(&ids).unwrap()["group"],
        Some(at(12))
    );
    assert_eq!(
        store.chats_with_unchecked_departure(10).unwrap(),
        [("group".to_owned(), at(12))]
    );

    // A newer listed message moves the chat and ends it.
    store
        .upsert_chats(&[chat("group", "Crew", Some(at(13)))])
        .unwrap();
    assert_eq!(store.chat_listed_departures(&ids).unwrap()["group"], None);
    assert_eq!(store.newest_listed_at("group").unwrap(), Some(at(13)));
    assert!(store.chats_with_unchecked_departure(10).unwrap().is_empty());
}

#[test]
fn a_chat_without_a_last_message_keeps_the_time_of_its_last_real_activity() {
    let store = Store::open_in_memory().unwrap();
    store
        .upsert_chats(&[chat("meeting", "Review", Some(at(1)))])
        .unwrap();
    let left = MessageRecord {
        call_event_json: Some(
            r#"{"roster":{"change":"Left","member_ids":["user-bob"]}}"#.to_owned(),
        ),
        ..call_message("left", 40)
    };
    store
        .upsert_messages(&[
            MessageRecord {
                conversation_id: "meeting".to_owned(),
                ..call_message("ended", 10)
            },
            MessageRecord {
                conversation_id: "meeting".to_owned(),
                ..left
            },
        ])
        .unwrap();
    let mut bumped = chat("meeting", "Review", Some(at(40)));
    bumped.without_last_message = true;
    store.upsert_chats(&[bumped]).unwrap();
    assert_eq!(
        store.chat("meeting").unwrap().unwrap().last_message_at,
        Some(at(10))
    );

    let mut never_used = chat("empty", "Planning", Some(at(3)));
    never_used.without_last_message = true;
    store.upsert_chats(&[never_used.clone()]).unwrap();
    store.upsert_chats(&[never_used]).unwrap();
    assert_eq!(
        store.chat("empty").unwrap().unwrap().last_message_at,
        Some(at(3))
    );
}

#[test]
fn recent_chats_batches_members_in_position_order_and_sorts_null_last_message_last() {
    let store = Store::open_in_memory().unwrap();
    let member = |id: Option<&str>, name: &str| MemberRecord {
        user_id: id.map(str::to_owned),
        display_name: name.to_owned(),
    };

    let mut null_b = chat("null-b", "Null B", None);
    null_b.members = vec![
        member(Some("u-z"), "Zed"),
        member(Some("u-a"), "Ada"),
        member(None, "Guest"),
    ];
    let mut null_a = chat("null-a", "Null A", None);
    null_a.members = vec![];
    let mut tie_b = chat("tie-b", "Tie B", Some(at(10)));
    tie_b.members = vec![member(Some("u-1"), "One")];
    let mut tie_a = chat("tie-a", "Tie A", Some(at(10)));
    tie_a.members = vec![member(Some("u-3"), "Three"), member(Some("u-2"), "Two")];
    let mut newest = chat("newest", "Newest", Some(at(20)));
    newest.members = vec![
        member(Some("u-c"), "C"),
        member(Some("u-b"), "B"),
        member(Some("u-a"), "A"),
    ];

    store
        .upsert_chats(&[null_b, tie_b, null_a, newest, tie_a])
        .unwrap();

    let loaded = store.recent_chats(10).unwrap();
    let ids: Vec<&str> = loaded.iter().map(|c| c.id.as_str()).collect();
    assert_eq!(ids, ["newest", "tie-a", "tie-b", "null-a", "null-b"]);

    fn names(chat: &ChatRecord) -> Vec<&str> {
        chat.members
            .iter()
            .map(|m| m.display_name.as_str())
            .collect()
    }
    assert_eq!(names(&loaded[0]), ["C", "B", "A"]);
    assert_eq!(names(&loaded[1]), ["Three", "Two"]);
    assert_eq!(names(&loaded[2]), ["One"]);
    assert!(names(&loaded[3]).is_empty());
    assert_eq!(names(&loaded[4]), ["Zed", "Ada", "Guest"]);
}

#[test]
fn avatar_ids_needing_fetch_handles_missing_stale_boundary_and_fresh_rows() {
    let store = Store::open_in_memory().unwrap();
    let put = |id: &str, minute: u32| {
        store
            .upsert_avatar(&AvatarRecord {
                user_id: id.to_owned(),
                bytes: Some(vec![1, 2, 3]),
                content_type: "image/png".to_owned(),
                fetched_at: at(minute),
            })
            .unwrap();
    };
    put("stale", 9);
    put("boundary", 10);
    put("fresh", 15);

    assert!(
        store
            .avatar_ids_needing_fetch(&[], at(10))
            .unwrap()
            .is_empty()
    );
    let ids = vec![
        "missing".to_owned(),
        "stale".to_owned(),
        "boundary".to_owned(),
        "fresh".to_owned(),
    ];
    assert_eq!(
        store.avatar_ids_needing_fetch(&ids, at(10)).unwrap(),
        vec!["missing", "stale"]
    );
}

fn reminder(conversation_id: &str, message_id: &str, minute: u32) -> ReminderRecord {
    ReminderRecord {
        conversation_id: conversation_id.to_owned(),
        message_id: message_id.to_owned(),
        root_id: None,
        author_id: Some("ada".to_owned()),
        author_name: Some("Ada".to_owned()),
        preview: "Can you check the numbers?".to_owned(),
        remind_at: at(minute),
        created_at: at(1),
        notified: false,
    }
}

#[test]
fn a_reminder_is_kept_soonest_first_replaced_per_message_deleted_and_synced() {
    let store = Store::open_in_memory().unwrap();
    store.save_reminder(&reminder("c", "late", 30)).unwrap();
    store.save_reminder(&reminder("c", "soon", 10)).unwrap();
    let ids: Vec<_> = store
        .reminders()
        .unwrap()
        .into_iter()
        .map(|record| record.message_id)
        .collect();
    assert_eq!(ids, ["soon", "late"]);

    let mut moved = reminder("c", "soon", 40);
    moved.notified = true;
    moved.root_id = Some("post".to_owned());
    store.save_reminder(&moved).unwrap();
    let stored = store.reminders().unwrap();
    assert_eq!(stored.len(), 2);
    assert_eq!(stored[1], moved);

    store.delete_reminder("c", "late").unwrap();
    assert_eq!(store.reminders().unwrap(), [moved]);

    let synced = [reminder("d", "new", 20)];
    store.replace_reminders(&synced).unwrap();
    assert_eq!(store.reminders().unwrap(), synced);
}

#[test]
fn a_read_only_store_reads_and_changes_nothing() {
    let folder = tempfile::tempdir().unwrap();
    let path = folder.path().join("teams.db");
    Store::open(&path)
        .unwrap()
        .set_meta("greeting", "hello")
        .unwrap();
    let store = Store::open_read_only(&path).unwrap().unwrap();
    assert_eq!(store.meta("greeting").unwrap().as_deref(), Some("hello"));
    assert!(store.set_meta("greeting", "bye").is_err());
    drop(store);

    let version = |version: i64| {
        let connection = rusqlite::Connection::open(&path).unwrap();
        connection
            .pragma_update(None, "user_version", version)
            .unwrap();
    };
    let current = Store::open(&path).unwrap().schema_version().unwrap();
    version(current - 1);
    assert!(Store::open_read_only(&path).unwrap().is_none());
    version(current + 1);
    assert!(Store::open_read_only(&path).is_err());
    assert!(Store::open_read_only(&folder.path().join("missing.db")).is_err());
}

#[test]
fn the_retention_policy_takes_old_messages_and_keeps_the_chat() {
    let store = Store::open_in_memory().unwrap();
    let rows = |id: &str| -> Vec<(String, bool, String)> {
        let messages = store.messages(id, None, 10).unwrap();
        let of = |record: MessageRecord| (record.message_id, record.deleted, record.body_html);
        messages.into_iter().map(of).collect()
    };
    let found = || store.search_messages("message", None, 10).unwrap().len();
    let mut listed = chat("a", "A", Some(at(2)));
    listed.last_message_preview = Some("message m2".to_owned());
    listed.preview_at = Some(at(2));
    store.upsert_chats(std::slice::from_ref(&listed)).unwrap();
    let old = [message("a", "m1", 1), message("a", "m2", 2)];
    store.upsert_messages(&old).unwrap();
    let team = TeamRecord {
        id: "t1".to_owned(),
        name: "A".to_owned(),
    };
    store.upsert_teams(&[team]).unwrap();
    let channel = ChannelRecord {
        id: "channel".to_owned(),
        team_id: "t1".to_owned(),
        name: "General".to_owned(),
        membership_type: None,
        last_message_at: None,
        unread: false,
    };
    store.upsert_channels(&[channel]).unwrap();
    let reply = |id: &str, root: &str, minute| MessageRecord {
        reply_to_id: Some(root.to_owned()),
        ..message("channel", id, minute)
    };
    let posts = [
        message("channel", "quiet", 1),
        reply("quiet-1", "quiet", 2),
        message("channel", "busy", 1),
        reply("busy-1", "busy", 2),
        reply("busy-2", "busy", 4),
    ];
    store.upsert_messages(&posts).unwrap();

    let until = at(3).timestamp_millis();
    let policy = [("a".to_owned(), until), ("channel".to_owned(), until)];
    let mut changed = Vec::new();
    store
        .apply_retention(&policy, |id| changed.push(id.to_owned()))
        .unwrap();
    assert_eq!(changed, ["a", "channel"]);
    let left = [
        ("busy".to_owned(), true, String::new()),
        ("busy-2".to_owned(), false, posts[4].body_html.clone()),
    ];
    let holds = || {
        assert!(rows("a").is_empty());
        assert_eq!(rows("channel"), left);
        assert_eq!(found(), 1);
        let chat = store.chat("a").unwrap().unwrap();
        assert_eq!(chat.last_message_preview, None);
        assert_eq!(chat.last_message_at, Some(at(2)));
    };
    holds();
    // The service lists them again.
    store.upsert_chats(&[listed]).unwrap();
    store.upsert_messages(&old).unwrap();
    store.upsert_messages(&posts).unwrap();
    holds();
    store
        .apply_retention(&policy, |_| panic!("nothing changed"))
        .unwrap();

    // The first post is read together with its new reply.
    let answered = [posts[0].clone(), reply("quiet-2", "quiet", 5)];
    store.upsert_messages(&answered).unwrap();
    assert_eq!(rows("channel")[0].0, "busy");
    assert_eq!(
        rows("channel")[1],
        ("quiet".to_owned(), true, String::new())
    );
    assert_eq!(rows("channel").len(), 4);
    store.upsert_messages(&[message("a", "m4", 4)]).unwrap();
    assert_eq!(rows("a").len(), 1);
}

#[test]
fn a_cleared_history_goes_from_the_messages_and_the_search_and_stays_away() {
    let store = Store::open_in_memory().unwrap();
    let ids = |chat_id| -> Vec<String> {
        let messages = store.messages(chat_id, None, 10).unwrap();
        messages
            .into_iter()
            .map(|record| record.message_id)
            .collect()
    };
    let found = || {
        let hits = store.search_messages("message", None, 10).unwrap();
        let mut ids: Vec<String> = hits.into_iter().map(|hit| hit.message_id).collect();
        ids.sort();
        ids
    };
    store
        .upsert_chats(&[chat("a", "A", Some(at(3))), chat("b", "B", Some(at(1)))])
        .unwrap();
    let old = [message("a", "m1", 1), message("a", "m2", 2)];
    store.upsert_messages(&old).unwrap();
    store
        .upsert_messages(&[message("a", "m3", 3), message("b", "other", 1)])
        .unwrap();
    let state = SyncState {
        newest_seen: Some(at(1)),
        oldest_loaded: Some(at(1)),
        has_more: true,
        older_cursor: Some("older".to_owned()),
        delta_link: None,
    };
    store.set_sync_state("a", &state).unwrap();

    let until = at(2).timestamp_millis();
    let mut row = store.chat("a").unwrap().unwrap();
    row.last_message_preview = Some("message m2".to_owned());
    row.preview_at = Some(at(2));
    store.upsert_chats(&[row]).unwrap();
    assert_eq!(store.newest_known_at("a").unwrap(), Some(at(3)));
    let mut changed = Vec::new();
    store
        .clear_histories(&[("a".to_owned(), until)], |id| changed.push(id.to_owned()))
        .unwrap();
    assert_eq!(changed, ["a"]);
    let row = store.chat("a").unwrap().unwrap();
    assert_eq!((row.last_message_preview, row.preview_at), (None, None));
    assert_eq!(row.last_message_at, Some(at(3)));
    // An earlier time from a late answer brings nothing back.
    store
        .clear_histories(&[("a".to_owned(), at(1).timestamp_millis())], |_| {
            panic!("nothing changed")
        })
        .unwrap();
    assert_eq!(ids("a"), ["m3"]);
    assert_eq!(ids("b"), ["other"]);
    assert_eq!(found(), ["m3", "other"]);
    let state = store.sync_state("a").unwrap().unwrap();
    assert_eq!(state.newest_seen, Some(at(2)));
    assert!(!state.has_more);
    assert_eq!(state.older_cursor, None);

    let changes = store.upsert_message_changes(&old, false).unwrap();
    assert!(changes.added.is_empty() && changes.updated.is_empty());
    assert_eq!(ids("a"), ["m3"]);

    store.forget_history("a").unwrap();
    assert!(ids("a").is_empty());
    assert_eq!(found(), ["other"]);
    assert!(store.sync_state("a").unwrap().is_none());
}
