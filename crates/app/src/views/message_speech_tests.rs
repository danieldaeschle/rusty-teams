//! What the accessibility tree of the whole shell says about the messages of a chat or channel.

use std::time::Duration;

use chrono::TimeDelta;
use gpui_kit::{AccessibleAction, Entity, TestAppContext, VisualTestContext, px, size};
use serde_json::{Value, json};
use state::card_state::{CardScope, Surface, TaskDialogState};
use teams_core::CoreEvent;

use super::chat_list_speech_tests::{change, node, nodes, offers, press, spoken_texts, tree};
use crate::app_state::{AppEvent, AppState, MessageJump, Selection};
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
fn a_post_that_came_by_email_says_who_got_it_and_offers_the_original(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    let channel = Selection::Channel("demo-channel-1-1".into());
    let (mut visual, _) = opened(cx, channel, 1280.);
    let mail = message(&mut visual, "The disk of build-07");
    let recipients = "To: Incidents, Mara Lindqvist, Jonas Ortega, and 2 others";
    assert!(mail.contains(recipients), "{mail}");
    node(&mut visual, "Button", "View original email");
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

    let component = node(&mut visual, "Group", "Loop component");
    assert!(offers(&component, "Click"), "{component}");
    node(&mut visual, "Link", "Priya Nair");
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
        let conversation_id = record.conversation_id.clone();
        state.store.upsert_messages(&[record]).unwrap();
        let changed = CoreEvent::MessagesChanged { conversation_id };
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

/// A chat with a message that has only this card, and where its state is kept.
fn opened_with_card(
    cx: &mut TestAppContext,
    card: Value,
) -> (VisualTestContext, Entity<AppState>, CardScope) {
    let (mut visual, app) = opened(cx, Selection::Chat(THREAD_CHAT.into()), 1280.);
    let mut record = sent(0, "");
    record.attachments_json = json!([{
        "content_type": "application/vnd.microsoft.card.adaptive",
        "content": card.to_string()
    }])
    .to_string();
    let scope = CardScope::message(THREAD_CHAT, &record.message_id, 0);
    receive(&mut visual, &app, record);
    (visual, app, scope)
}

#[gpui_kit::test]
fn a_card_is_read_with_what_its_buttons_have_shown(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    let card = json!({"type": "AdaptiveCard", "body": [
        {"type": "TextBlock", "text": "Build failed"},
        {"type": "TextBlock", "id": "details", "isVisible": false, "text": "A file is missing"}
    ]});
    let (mut visual, app, scope) = opened_with_card(cx, card);
    let hidden = message(&mut visual, "Build failed");
    assert!(!hidden.contains("A file is missing"), "{hidden}");

    change(&mut visual, &app, |state, cx| {
        let details = vec![("details".to_owned(), false, None)];
        state.toggle_card_elements(&scope, &scope.card_key(), details, cx);
    });
    let shown = message(&mut visual, "Build failed");
    assert!(shown.contains("A file is missing"), "{shown}");
}

#[gpui_kit::test]
fn the_buttons_of_a_card_are_named_and_can_be_pressed(cx: &mut TestAppContext) {
    use AccessibleAction::{Click, Expand};
    let _english = locale_test_lock();
    let text = |words: &str| json!({"type": "TextBlock", "text": words});
    let page = |words: &str| json!({"type": "CarouselPage", "items": [text(words)]});
    let toggle = json!({"type": "Action.ToggleVisibility", "targetElements": ["owner"]});
    let log: Vec<String> = (1..=12).map(|line| format!("step {line}")).collect();
    let card = json!({
        "type": "AdaptiveCard",
        "body": [
            text("Build failed"),
            {"type": "Container", "items": [text("Who broke it"), text("Click")], "selectAction": toggle},
            {"type": "TextBlock", "id": "owner", "isVisible": false, "text": "Mara did"},
            {"type": "Carousel", "pages": [page("On Linux"), page("On Windows")]},
            {"type": "CodeBlock", "codeSnippet": log.join("\n")}
        ],
        "actions": [
            {"type": "Action.ShowCard", "title": "Log", "card": {"body": [text("A file is missing")]}},
            {"type": "Action.Submit", "title": "Retry", "isEnabled": false, "tooltip": "Only once a day"},
            {"type": "Action.ShowCard", "title": "Audit", "isEnabled": false, "tooltip": "Only for admins", "card": {"body": []}},
            {"type": "Action.OpenUrl", "title": "Ask Jonas", "mode": "secondary", "url": "https://example.com"}
        ]
    });
    let (mut visual, ..) = opened_with_card(cx, card);
    // Windows asks a button that opens something to expand and never clicks it.
    for (button, action, told) in [
        ("Who broke it, Click", Click, "Mara did"),
        ("Log", Expand, "A file is missing"),
        ("Next page", Click, "On Windows"),
        ("Expand (2 more lines)", Click, "step 12"),
    ] {
        let before = message(&mut visual, "Build failed");
        assert!(!before.contains(told), "{before}");
        assert!(offers(&node(&mut visual, "Button", button), "Click"));
        press(&mut visual, button, action);
        let after = message(&mut visual, "Build failed");
        assert!(after.contains(told), "{button}: {after}");
    }
    assert_eq!(node(&mut visual, "Button", "Log")["expanded"], true);
    assert_eq!(node(&mut visual, "Tab", "2/2")["selected"], true);
    for refused in [
        "Next page",
        "Retry, Only once a day",
        "Audit, Only for admins",
    ] {
        let button = node(&mut visual, "Button", refused);
        assert_eq!(button["disabled"], true, "{button}");
    }

    press(&mut visual, "More actions", Expand);
    node(&mut visual, "Button", "Ask Jonas");
    press(&mut visual, "More actions", AccessibleAction::Collapse);
    assert!(nodes(&mut visual, "Button", "Ask Jonas").is_empty());
}

#[gpui_kit::test]
fn the_links_and_mentions_of_a_message_can_be_pressed(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    let (mut visual, app) = opened(cx, Selection::Chat(THREAD_CHAT.into()), 1280.);
    let body = r#"<p><at id="0">Zoe Example</at> see <a href="https://example.com/a">the <b>new</b> plan</a></p>"#;
    let mut record = sent(0, body);
    record.mentions_json =
        json!([{"user_id": "demo-zoe", "name": "Zoe Example", "id": 0}]).to_string();
    receive(&mut visual, &app, record);

    change(&mut visual, &app, |state, _| {
        state
            .profiles
            .entry("demo-zoe".to_owned())
            .or_default()
            .fetching = true;
    });
    let link = node(&mut visual, "Link", "the new plan");
    assert!(offers(&link, "Click"), "{link}");
    press(&mut visual, "@Zoe Example", AccessibleAction::Click);
    let card = visual.debug_bounds("profile-card").expect("a profile card");
    assert!(card.left() > px(300.), "beside the mention: {card:?}");
    assert_eq!(nodes(&mut visual, "Dialog", "").len(), 1);
}

#[gpui_kit::test]
fn a_press_on_a_name_opens_the_profile_beside_it(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    let (mut visual, app) = opened(cx, Selection::Chat(THREAD_CHAT.into()), 1280.);
    let zoe = ("demo-zoe", "Zoe Example");
    receive(&mut visual, &app, arriving(1, zoe, "Hello"));
    let button = "View profile, Zoe Example";
    assert!(offers(&node(&mut visual, "Button", button), "Click"));
    change(&mut visual, &app, |state, _| {
        state.profiles.entry(zoe.0.to_owned()).or_default().fetching = true;
    });
    press(&mut visual, button, AccessibleAction::Click);
    let card = visual.debug_bounds("profile-card").expect("a profile card");
    assert!(card.left() > px(300.), "beside the name: {card:?}");
    visual.simulate_keystrokes("escape");

    let channel = Selection::Channel("demo-channel-1-1".into());
    change(&mut visual, &app, |state, cx| state.select(channel, cx));
    let names = nodes(&mut visual, "Button", "View profile, Tobias Klein");
    assert!(!names.is_empty() && names.iter().all(|name| offers(name, "Click")));
}

#[gpui_kit::test]
fn a_press_on_a_quote_goes_to_its_message_and_says_it(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    let (mut visual, _) = opened_in_front(cx, Selection::Chat("demo-chat-release".into()));
    let quote = "Replying to Jonas Ortega, Big news: the release notes are out.";
    assert!(offers(&node(&mut visual, "Button", quote), "Click"));
    press(&mut visual, quote, AccessibleAction::Click);
    let target = said(&mut visual, "Big news");
    assert_eq!(target.len(), 1);
    assert!(target[0].contains("Jonas Ortega, "), "{target:?}");
}

#[gpui_kit::test]
fn a_jump_to_a_call_or_a_reply_in_a_thread_says_it_once(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    let places = [
        (
            Selection::Chat("demo-chat-mara".into()),
            None,
            "call-2-ended",
            "Call missed",
        ),
        (
            Selection::Channel("demo-channel-1-2".into()),
            Some("i1"),
            "i1r1",
            "p95 doubled",
        ),
    ];
    let (mut visual, app) = opened_in_front(cx, places[0].0.clone());
    for (selection, root, message, words) in places {
        let jump = MessageJump {
            selection,
            message_id: message.to_owned(),
            root_message_id: root.map(str::to_owned),
        };
        change(&mut visual, &app, move |state, cx| state.jump_to(jump, cx));
        let nodes = tree(&mut visual).into_values();
        let said: Vec<Value> = nodes
            .filter(|node| node["element_id"].to_string().contains("jumped-to"))
            .map(|node| node["aria"]["value"].clone())
            .collect();
        assert_eq!(said.len(), 1, "{message}: {said:?}");
        assert!(said[0].to_string().contains(words), "{said:?}");
    }
}

#[gpui_kit::test]
fn the_copy_button_of_code_is_named_and_says_what_it_did(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    let (mut visual, app) = opened(cx, Selection::Chat(THREAD_CHAT.into()), 1280.);
    receive(
        &mut visual,
        &app,
        sent(0, "<pre><code>sync --once</code></pre>"),
    );
    let button = node(&mut visual, "Button", "Copy code");
    assert!(offers(&button, "Click"), "{button}");
    press(&mut visual, "Copy code", AccessibleAction::Click);
    let copied = visual.read_from_clipboard().and_then(|item| item.text());
    assert_eq!(copied.as_deref(), Some("sync --once"));
    assert_eq!(said(&mut visual, "Copied"), ["Copied"]);
}

#[gpui_kit::test]
fn what_can_be_clicked_in_a_card_has_a_name_without_a_title_too(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    let toggle = |title: &str| json!({"type": "Action.ToggleVisibility", "title": title, "targetElements": ["other"]});
    let link = json!({"type": "Action.OpenUrl", "url": "https://example.com"});
    let icon = json!({"type": "Icon", "name": "ChevronDown"});
    let picture =
        json!({"type": "Image", "url": "https://example.com/a.png", "altText": "The logo"});
    let linked_picture = json!({"type": "Image", "url": "https://example.com/b.png", "selectAction": {"type": "Action.Submit"}});
    let area = |items: Value, action: Value| json!({"type": "Container", "items": items, "selectAction": action});
    let text = |words: &str| json!({"type": "TextBlock", "text": words});
    let card = json!({"type": "AdaptiveCard", "body": [
        area(json!([icon]), toggle("")),
        area(json!([icon]), link),
        area(json!([picture]), toggle("")),
        area(json!([text("Build 42")]), toggle("View")),
        area(json!([text("Opened by Mara")]), toggle("Open")),
        linked_picture,
        area(json!([text("Vote"), {"type": "ActionSet", "actions": [toggle("Approve")]}]), toggle("Details")),
        area(json!([text("Read [the guide](https://example.com/guide)")]), toggle("Help")),
    ]});
    let (mut visual, ..) = opened_with_card(cx, card);
    for name in [
        "Open",
        "Open link",
        "The logo, Image unavailable",
        "View, Build 42",
        "Open, Opened by Mara",
        "Send",
        "Approve",
    ] {
        let found = nodes(&mut visual, "Button", name);
        let named = found
            .iter()
            .filter(|button| button["label"] == name && offers(button, "Click"));
        assert_eq!(named.count(), 1, "{name}: {found:?}");
    }
    // macOS leaves out what is inside a button.
    for name in ["Details, Vote", "Help, Read the guide"] {
        let area = node(&mut visual, "Group", name);
        assert!(offers(&area, "Click"), "{area}");
    }
    node(&mut visual, "Link", "the guide");
}

#[gpui_kit::test]
fn the_panel_and_the_people_of_a_card_open_at_a_request(cx: &mut TestAppContext) {
    use AccessibleAction::{Click, Collapse, Expand};
    let _english = locale_test_lock();
    let people = json!({"users": [
        {"id": "8:orgid:mara", "displayName": "Zoe Example"},
        {"displayName": "Someone Else"}
    ]});
    let panel = |title: &str, words: &str| json!({"type": "Action.Popover", "title": title, "content": {"type": "TextBlock", "text": words}});
    let card = json!({"type": "AdaptiveCard", "body": [
        {"type": "TextBlock", "text": "Budget"},
        {"type": "Component", "name": "graph.microsoft.com/users", "properties": people}
    ], "actions": [panel("Cost center", "4,711 left"), panel("Owner", "Dana")]});
    let (mut visual, app, _) = opened_with_card(cx, card);
    let told = message(&mut visual, "Budget");
    assert!(told.contains("Zoe Example, Someone Else"), "{told}");

    for (open, close) in [(Expand, Collapse), (Click, Click)] {
        for (button, words) in [("Cost center", "4,711 left"), ("Owner", "Dana")] {
            assert_eq!(node(&mut visual, "Button", button)["expanded"], false);
            press(&mut visual, button, open);
            assert_eq!(node(&mut visual, "Button", button)["expanded"], true);
            assert_eq!(nodes(&mut visual, "Group", words).len(), 1);
            node(&mut visual, "Dialog", button);
            press(&mut visual, button, close);
            assert!(nodes(&mut visual, "Group", words).is_empty());
        }
    }

    // A request sends no mouse down, so the first panel stays open beside the second.
    press(&mut visual, "Cost center", Expand);
    press(&mut visual, "Owner", Expand);
    press(&mut visual, "Cost center", Collapse);
    assert!(nodes(&mut visual, "Group", "4,711 left").is_empty());
    assert_eq!(nodes(&mut visual, "Group", "Dana").len(), 1);
    visual.update(|window, cx| {
        for _ in 0..2 {
            window.request_a11y_action_for_test("Owner", Collapse, cx);
        }
    });
    assert!(nodes(&mut visual, "Group", "Dana").is_empty());
    press(&mut visual, "Owner", Expand);
    visual.update(|window, cx| {
        window.dispatch_keystroke(gpui_kit::Keystroke::parse("escape").unwrap(), cx);
        window.request_a11y_action_for_test("Owner", Collapse, cx);
    });
    assert!(nodes(&mut visual, "Group", "Dana").is_empty());

    assert!(nodes(&mut visual, "Button", "Someone Else").is_empty());
    // The profile would come from another thread, which a test does not wait for.
    app.update(&mut visual, |state, _| {
        let profile = state.profiles.entry("8:orgid:mara".to_owned()).or_default();
        profile.fetching = true;
    });
    press(&mut visual, "Zoe Example", Click);
    let card = visual.debug_bounds("profile-card").expect("a profile card");
    assert!(card.left() > px(300.), "{card:?}");
}

#[gpui_kit::test]
fn the_fields_of_a_card_have_names_and_can_be_filled_in(cx: &mut TestAppContext) {
    use AccessibleAction::{Click, Collapse, Expand};
    let _english = locale_test_lock();
    let card = json!({"type": "AdaptiveCard", "body": [
        {"type": "TextBlock", "text": "Your visit"},
        {"type": "Input.Text", "id": "name", "label": "Name", "isRequired": true, "errorMessage": "Name needed"},
        {"type": "Input.Text", "id": "note", "placeholder": "Anything else?", "isMultiline": true},
        {"type": "Input.Text", "id": "ask", "label": "Question",
            "inlineAction": {"type": "Action.Submit", "title": "Ask"}},
        {"type": "Input.Number", "id": "guests", "placeholder": "How many?"},
        {"type": "Input.Date", "id": "day", "label": "Day", "value": "2026-03-10"},
        {"type": "Input.Date", "id": "end", "label": "Until"},
        {"type": "Input.Time", "id": "hour", "label": "Hour", "value": "09:30"},
        {"type": "Input.ChoiceSet", "id": "city", "label": "City", "choices": [{"title": "Rome", "value": "rome"}]},
        {"type": "Input.ChoiceSet", "id": "meal", "label": "Meal", "style": "expanded",
            "choices": [{"title": "Soup", "value": "soup"}, {"title": "Salad", "value": "salad"}]},
        {"type": "Input.Toggle", "id": "news", "title": "Send me news", "label": "News"},
        {"type": "Input.Rating", "id": "stars", "label": "Rating", "max": 3, "allowHalf": true}
    ], "actions": [{"type": "Action.Submit", "title": "Reserve"}]});
    let (mut visual, ..) = opened_with_card(cx, card);
    for (role, name) in [
        ("TextInput", "Name *"),
        ("MultilineTextInput", "Anything else?"),
        ("TextInput", "Question"),
        ("TextInput", "How many?"),
        ("ComboBox", "Day"),
        ("TimeInput", "Hour"),
        ("ComboBox", "City"),
        ("Group", "Meal"),
        ("Group", "News"),
        ("Group", "Rating"),
    ] {
        node(&mut visual, role, name);
    }
    for (request, open) in [
        (Expand, true),
        (Collapse, false),
        (Click, true),
        (Click, false),
    ] {
        press(&mut visual, "Day", request);
        assert_eq!(node(&mut visual, "ComboBox", "Day")["expanded"], open);
    }
    press(&mut visual, "Day", Expand);
    node(&mut visual, "Button", "Clear");
    node(&mut visual, "Button", "Previous page");
    assert_eq!(node(&mut visual, "Button", "2026-03-10")["toggled"], "True");
    press(&mut visual, "2026-03-11", Click);
    assert_eq!(node(&mut visual, "ComboBox", "Day")["value"], "2026-03-11");

    visual.update(|window, _| window.activate_window());
    press(&mut visual, "Day", Expand);
    // No forced frames: a calendar has to leave the screen by itself.
    visual.update(|window, cx| window.request_a11y_action_for_test("Until", Expand, cx));
    visual.run_until_parked();
    let is_open = |visual: &mut _, name: &str| node(visual, "ComboBox", name)["expanded"] == true;
    assert!(is_open(&mut visual, "Until"));
    assert!(!is_open(&mut visual, "Day"));
    visual.simulate_keystrokes("escape");
    assert!(!is_open(&mut visual, "Until"));

    press(&mut visual, "City", Expand);
    press(&mut visual, "Rome", Click);
    assert_eq!(node(&mut visual, "ComboBox", "City")["value"], "Rome");
    assert!(offers(&node(&mut visual, "Button", "Ask"), "Click"));

    for (role, name) in [
        ("RadioButton", "Salad"),
        ("CheckBox", "Send me news"),
        ("RadioButton", "2.5/3"),
    ] {
        assert_eq!(node(&mut visual, role, name)["toggled"], "False", "{name}");
        press(&mut visual, name, Click);
        assert_eq!(node(&mut visual, role, name)["toggled"], "True", "{name}");
    }

    press(&mut visual, "Reserve", Click);
    node(&mut visual, "TextInput", "Name *, Name needed");
}

#[gpui_kit::test]
fn the_dialog_of_a_card_is_read_and_can_be_closed(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    let (mut visual, app) = opened(cx, Selection::Chat(THREAD_CHAT.into()), 1280.);
    let card = json!({"type": "AdaptiveCard", "body": [
        {"type": "TextBlock", "text": "Which room?"},
        {"type": "Input.Text", "id": "room", "label": "Room"}
    ]});
    change(&mut visual, &app, |state, cx| {
        state.task_dialog = Some(TaskDialogState {
            title: "Book a room".into(),
            card: teams_core::AdaptiveCard::parse(&card.to_string()).unwrap(),
            scope: CardScope {
                surface: Surface::Dialog,
                ..CardScope::message(THREAD_CHAT, "1", 0)
            },
            width: chatsvc::DialogLength::Small,
            height: chatsvc::DialogLength::Small,
            recipient: None,
            purpose: Default::default(),
        });
        cx.emit(AppEvent::TaskDialog);
    });
    assert_eq!(nodes(&mut visual, "Dialog", "Book a room").len(), 1);
    node(&mut visual, "Group", "Which room?");
    node(&mut visual, "TextInput", "Room");
    press(&mut visual, "Close", AccessibleAction::Click);
    assert!(nodes(&mut visual, "Dialog", "Book a room").is_empty());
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

/// A message that is newer than all others, from `minute` on.
fn arriving(minute: i64, sender: (&str, &str), body: &str) -> store::MessageRecord {
    store::MessageRecord {
        message_id: format!("arriving-{minute}"),
        sender_id: Some(sender.0.to_owned()),
        sender_name: Some(sender.1.to_owned()),
        created_at: chrono::Utc::now() + TimeDelta::days(1) + TimeDelta::minutes(minute),
        ..sent(0, body)
    }
}

const PRIYA: (&str, &str) = (demo::PRIYA_ID, "Priya Nair");

/// The demo with this chat or channel open in the window the user works in.
fn opened_in_front(
    cx: &mut TestAppContext,
    selection: Selection,
) -> (VisualTestContext, Entity<AppState>) {
    let (mut visual, app) = opened(cx, selection, 1280.);
    visual.update(|window, _| window.activate_window());
    visual.run_until_parked();
    (visual, app)
}

/// The announced messages with these words. Demo messages of later today can be announced too.
fn said(visual: &mut VisualTestContext, words: &str) -> Vec<String> {
    let announced = spoken_texts(visual).join("\n");
    let messages = announced.lines().filter(|line| line.contains(words));
    messages.map(str::to_owned).collect()
}

#[gpui_kit::test]
fn a_message_that_arrives_in_the_open_chat_is_said(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    let (mut visual, app) = opened_in_front(cx, Selection::Chat(THREAD_CHAT.into()));
    let me = (demo::DEMO_USER_ID, demo::DEMO_USER_NAME);
    let from_my_phone = arriving(1, me, "<p>From my phone</p>");
    receive(&mut visual, &app, from_my_phone);
    receive(&mut visual, &app, sent(3, "<p>An older message</p>"));
    assert_eq!(said(&mut visual, "From my phone"), Vec::<String>::new());
    assert_eq!(said(&mut visual, "An older message"), Vec::<String>::new());

    let body = r#"<p>Look at <a href="https://example.com">the <b>plan</b></a></p>"#;
    let mut edited = arriving(2, PRIYA, body);
    receive(&mut visual, &app, edited.clone());
    let spoken = ["Priya Nair, Look at the plan"];
    assert_eq!(said(&mut visual, "Look at"), spoken);
    edited.body_html = "<p>Look at it</p>".to_owned();
    receive(&mut visual, &app, edited);
    assert_eq!(said(&mut visual, "Look at"), spoken, "an edit is not new");

    visual.executor().advance_clock(Duration::from_secs(6));
    visual.run_until_parked();
    assert_eq!(said(&mut visual, "Look at"), Vec::<String>::new());
}

#[gpui_kit::test]
fn messages_that_arrive_together_are_said_in_their_order(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    let (mut visual, app) = opened_in_front(cx, Selection::Chat(THREAD_CHAT.into()));
    let part = |minute, body| arriving(minute, PRIYA, body);
    app.update(&mut visual, |state, _| {
        let earlier = [part(1, "<p>First part</p>"), part(2, "<p>Second part</p>")];
        state.store.upsert_messages(&earlier).unwrap();
    });
    receive(&mut visual, &app, part(3, "<p>Third part</p>"));
    let spoken = [
        "Priya Nair, First part",
        "Priya Nair, Second part",
        "Priya Nair, Third part",
    ];
    assert_eq!(said(&mut visual, " part"), spoken);
    let announced = spoken_texts(&mut visual);
    let with_a_part = announced.iter().filter(|text| text.contains(" part"));
    assert_eq!(with_a_part.count(), 1);
}

#[gpui_kit::test]
fn a_message_that_has_a_notification_is_not_said(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    let (mut visual, app) = opened_in_front(cx, Selection::Chat(THREAD_CHAT.into()));
    let elsewhere = Selection::Chat("demo-chat-jonas".into());
    change(&mut visual, &app, |state, cx| state.select(elsewhere, cx));
    receive(
        &mut visual,
        &app,
        arriving(1, PRIYA, "<p>In another chat</p>"),
    );
    let here = Selection::Chat(THREAD_CHAT.into());
    change(&mut visual, &app, |state, cx| state.select(here, cx));
    message(&mut visual, "In another chat");
    visual.deactivate_window();
    receive(
        &mut visual,
        &app,
        arriving(2, PRIYA, "<p>In a window behind</p>"),
    );
    message(&mut visual, "In a window behind");
    assert_eq!(said(&mut visual, "In a"), Vec::<String>::new());
}

#[gpui_kit::test]
fn a_reply_is_said_once_with_its_thread_beside_the_chat(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    let (mut visual, app) = opened_in_front(cx, Selection::Chat(THREAD_CHAT.into()));
    press(&mut visual, "3 replies, New", AccessibleAction::Click);
    let root = app.read_with(&visual, |state, _| {
        let messages = state.store.messages(THREAD_CHAT, None, 50).unwrap();
        messages.into_iter().find_map(|message| message.reply_to_id)
    });
    let mut reply = arriving(1, PRIYA, "<p>The build is green</p>");
    reply.reply_to_id = root;
    receive(&mut visual, &app, reply);
    message(&mut visual, "The build is green");
    let spoken = said(&mut visual, "The build is green");
    assert_eq!(spoken, ["Priya Nair, The build is green"]);
}

#[gpui_kit::test]
fn a_post_in_the_open_channel_is_said(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    let channel = "demo-channel-1-1";
    let (mut visual, app) = opened_in_front(cx, Selection::Channel(channel.into()));
    let mut post = arriving(1, PRIYA, "<p>The build is green</p>");
    post.conversation_id = channel.to_owned();
    receive(&mut visual, &app, post);
    let spoken = said(&mut visual, "The build is green");
    assert_eq!(spoken, ["Priya Nair, The build is green"]);
}

#[gpui_kit::test]
fn the_copy_button_of_code_in_a_card_says_what_it_did(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    let code = json!({"type": "CodeBlock", "codeSnippet": "sync --once", "language": "Bash"});
    let card = json!({"type": "AdaptiveCard", "body": [code]});
    let (mut visual, ..) = opened_with_card(cx, card);
    press(&mut visual, "Copy code", AccessibleAction::Click);
    let copied = visual.read_from_clipboard().and_then(|item| item.text());
    assert_eq!(copied.as_deref(), Some("sync --once"));
    assert_eq!(said(&mut visual, "Copied"), ["Copied"]);
}
