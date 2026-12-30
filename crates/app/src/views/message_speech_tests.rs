//! What the accessibility tree of the whole shell says about the messages of a chat or channel.

use gpui_kit::{AccessibleAction, Entity, TestAppContext, VisualTestContext, px, size};
use state::card_state::CardScope;
use teams_core::CoreEvent;

use super::chat_list_speech_tests::{change, node, nodes, offers, press, tree};
use crate::app_state::{AppState, Selection};
use crate::backend::BackendEvent;
use crate::demo;
use crate::i18n::locale_test_lock;
use crate::layout_guard::frames::mount;

const THREAD_CHAT: &str = "demo-chat-atlas";

/// The demo with this chat or channel open, in a window of this width and tall enough for all.
pub(super) fn opened(
    cx: &mut TestAppContext,
    selection: Selection,
    width: f32,
) -> (VisualTestContext, Entity<AppState>) {
    let (handle, app) = mount(cx);
    let mut visual = VisualTestContext::from_window(handle, cx);
    visual.simulate_resize(size(px(width), px(3000.)));
    visual.update(|window, _| window.activate_a11y_for_test());
    change(&mut visual, &app, |state, cx| state.select(selection, cx));
    (visual, app)
}

/// What is read for the messages with these words.
fn messages(visual: &mut VisualTestContext, words: &str) -> Vec<String> {
    let labels = nodes(visual, "ListItem", "").into_iter();
    labels
        .filter_map(|item| item["label"].as_str().map(ToOwned::to_owned))
        .filter(|label| label.contains(words))
        .collect()
}

fn message(visual: &mut VisualTestContext, words: &str) -> String {
    let mut found = messages(visual, words);
    assert_eq!(found.len(), 1, "{words:?}: {found:?}");
    found.remove(0)
}

#[gpui_kit::test]
fn the_messages_of_a_chat_are_read_out(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    for width in [1280., 700.] {
        let chat = Selection::Chat("demo-chat-release".into());
        let (mut visual, _) = opened(cx, chat, width);
        node(&mut visual, "List", "Messages");

        let own = message(&mut visual, "Build 42 is green");
        assert!(own.starts_with("Dana Demo, "), "{own}");
        assert!(
            own.ends_with("Build 42 is green, see pipeline., 👍: 5, ❤: 2, 🎉: 1, Seen"),
            "{own}"
        );
        let quote = message(&mut visual, "Got it, checking the links now.");
        assert!(
            quote.contains("Replying to Jonas Ortega, Big news:"),
            "{quote}"
        );
        let pinned = message(&mut visual, "Freeze the release branch");
        assert!(pinned.ends_with(", Pinned"), "{pinned}");
        let saved = message(&mut visual, "The old sync path is gone.");
        assert!(saved.ends_with(", Saved"), "{saved}");
    }
}

#[gpui_kit::test]
fn a_meeting_chat_reads_its_events_files_and_voice_messages(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    let chat = Selection::Chat("demo-chat-meeting-standup".into());
    let (mut visual, _) = opened(cx, chat, 1280.);
    let ended = message(&mut visual, "Meeting ended");
    assert!(
        ended.contains("Meeting ended: 9m 46s, Daily standup, "),
        "{ended}"
    );
    let files = message(&mut visual, "Standup-notes.docx");
    assert!(
        files.contains("Notes from today., Standup-notes.docx, Word document"),
        "{files}"
    );
    message(&mut visual, "🎙 Audio message");
    for name in ["Standup-notes.docx, Word document", "Meeting recording"] {
        let button = node(&mut visual, "Button", name);
        assert!(offers(&button, "Click"), "{button}");
    }
}

#[gpui_kit::test]
fn a_press_of_the_screen_reader_adds_a_reaction_and_opens_a_thread(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    let chat = Selection::Chat(THREAD_CHAT.into());
    let (mut visual, app) = opened(cx, chat, 1280.);
    let root = "I'll check with IT.";
    let in_the_chat = messages(&mut visual, root).len();
    press(
        &mut visual,
        "3 replies, New, Last reply",
        AccessibleAction::Click,
    );
    assert!(messages(&mut visual, root).len() > in_the_chat);

    let channel = Selection::Channel("demo-channel-1-1".into());
    change(&mut visual, &app, |state, cx| state.select(channel, cx));
    let laughs = node(&mut visual, "Button", "😆: 2, Priya Nair");
    assert_eq!(laughs["toggled"], "False");
    press(&mut visual, "😆: 2, Priya Nair", AccessibleAction::Click);
    let laughs = node(&mut visual, "Button", "😆: 3, ");
    assert_eq!(laughs["toggled"], "True");
}

#[gpui_kit::test]
fn the_posts_of_a_channel_are_read_out(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    let channel = Selection::Channel("demo-channel-1-1".into());
    let (mut visual, _) = opened(cx, channel, 1280.);
    let first = message(&mut visual, "Release 42 rollout");
    assert!(first.starts_with("Tobias Klein, "), "{first}");
    let new = message(&mut visual, "Build script error");
    assert!(new.starts_with("New, Tobias Klein, "), "{new}");
    let replies = nodes(&mut visual, "Button", "Reply in thread");
    assert!(replies.len() > 3 && replies.iter().all(|reply| offers(reply, "Click")));
}

/// A message in the chat with threads, `day` days ago.
fn sent(day: i64, body: &str) -> store::MessageRecord {
    store::MessageRecord {
        conversation_id: THREAD_CHAT.to_owned(),
        message_id: format!("spoken-{day}"),
        sender_id: Some(demo::PRIYA_ID.to_owned()),
        sender_name: Some("Priya Nair".to_owned()),
        created_at: demo::at(day, 10, 0),
        body_html: body.to_owned(),
        links_json: "[]".to_owned(),
        attachments_json: "[]".to_owned(),
        reactions_json: "[]".to_owned(),
        mentions_json: "[]".to_owned(),
        ..Default::default()
    }
}

fn receive(visual: &mut VisualTestContext, app: &Entity<AppState>, record: store::MessageRecord) {
    change(visual, app, |state, cx| {
        state.store.upsert_messages(&[record]).unwrap();
        let changed = CoreEvent::MessagesChanged {
            conversation_id: THREAD_CHAT.to_owned(),
        };
        state.apply(BackendEvent::Core(changed), cx);
    });
}

/// A screen reader presses the element with an id, so an id must stay with its message.
#[gpui_kit::test]
fn a_message_keeps_its_id_when_others_arrive_above_it(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    let (mut visual, app) = opened(cx, Selection::Chat(THREAD_CHAT.into()), 1280.);
    let ids = |visual: &mut VisualTestContext| {
        [
            ("ListItem", "Good morning, access is ready."),
            ("Button", "3 replies, New"),
            ("Image", "A ship"),
        ]
        .map(|(role, words)| {
            let nodes = tree(visual).into_iter();
            let mut named = nodes.map(|(_, node)| node).filter(|node| {
                let label = node["aria"]["label"].as_str();
                node["aria"]["role"] == role && label.is_some_and(|label| label.contains(words))
            });
            named.next().expect(words)["accesskit_id"].clone()
        })
    };
    let picture = r#"<p><img src="https://example.com/ship.png" alt="A ship"></p>"#;
    receive(&mut visual, &app, sent(0, picture));
    let before = ids(&mut visual);
    receive(&mut visual, &app, sent(3, "<p>An older message</p>"));
    message(&mut visual, "An older message");
    assert_eq!(ids(&mut visual), before);
}

#[gpui_kit::test]
fn a_card_is_read_with_what_its_buttons_have_shown(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    let (mut visual, app) = opened(cx, Selection::Chat(THREAD_CHAT.into()), 1280.);
    let card = serde_json::json!({"type": "AdaptiveCard", "body": [
        {"type": "TextBlock", "text": "Build failed"},
        {"type": "TextBlock", "id": "details", "isVisible": false, "text": "A file is missing"}
    ]});
    let mut record = sent(0, "");
    record.attachments_json = serde_json::json!([{
        "content_type": "application/vnd.microsoft.card.adaptive",
        "content": card.to_string()
    }])
    .to_string();
    let scope = CardScope::message(THREAD_CHAT, &record.message_id, 0);
    receive(&mut visual, &app, record);
    let hidden = message(&mut visual, "Build failed");
    assert!(!hidden.contains("A file is missing"), "{hidden}");

    change(&mut visual, &app, |state, cx| {
        let details = vec![("details".to_owned(), false, None)];
        state.toggle_card_elements(&scope, &scope.card_key(), details, cx);
    });
    let shown = message(&mut visual, "Build failed");
    assert!(shown.contains("A file is missing"), "{shown}");
}

/// Two nodes with one id panic here, and a release build loses the second.
#[gpui_kit::test]
fn a_picture_that_stands_twice_in_a_message_is_reported_twice(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    let (mut visual, app) = opened(cx, Selection::Chat(THREAD_CHAT.into()), 1280.);
    let picture = r#"<p><img src="https://example.com/ship.png" alt="A ship"></p>"#;
    let body = format!("{picture}<p>and again</p>{picture}");
    receive(&mut visual, &app, sent(0, &body));
    message(&mut visual, "and again");
    assert_eq!(nodes(&mut visual, "Image", "A ship").len(), 2);
}
