//! Enter goes into a message, to what can be pressed there, and Escape comes back.

use app_conversation::views::call_controls::HEADER_CALL_TAG;
use app_conversation::views::conversation::TIMELINE_TAG;
use app_conversation::views::message_keys::MESSAGE_RING_TAG;
use app_ui_kit::render::{TABLE_SCROLL_TAG, TABLE_TAG};
use gpui_kit::component::Root;
use gpui_kit::{
    AccessibleAction, Entity, KeyDownEvent, KeyUpEvent, Keystroke, Modifiers, MouseButton, Pixels,
    Point, ScrollDelta, ScrollWheelEvent, TestAppContext, VisualTestContext, point, px,
    set_mirrored_on_this_thread, size,
};
use serde_json::{Value, json};
use teams_core::CoreEvent;

use super::calls_page_key_tests::{focused_name, press_key};
use super::chat_list_menu_key_tests::{menu, menu_of_key, pick};
use super::chat_list_speech_tests::{change, nodes, offers, press as press_by_screen_reader};
use super::message_key_tests::{MESSAGES, POSTS, RELEASE, message, messages_of, press, scroll};
use super::shell::AppShell;
use crate::app_state::{AppState, Selection};
use crate::backend::BackendEvent;
use crate::demo::{LOOP_HTML, LOOP_URL, STAGING_IMAGE_KEY};
use crate::i18n::locale_test_lock;
use crate::layout_guard::frames::{collect, mount};
use crate::views::composer::COMPOSER_INPUT_TAG;

const THREAD_CHAT: &str = "demo-chat-atlas";
const CARD_MESSAGE: (&str, &str) = (RELEASE, "m5b");
const REACTIONS_TAG: &str = "message-context-menu/reactions";
const PICTURE_MESSAGE: &str = "m2b";
const VOICE_SLIDER: &str = "Position in the voice message";
const MEETING: &str = "demo-chat-meeting-standup";

/// What the Tab key goes through in the message, until it is at the first one again.
pub(super) fn controls(visual: &mut VisualTestContext) -> Vec<String> {
    let mut names = vec![focused_name(visual)];
    loop {
        press(visual, "tab");
        let name = focused_name(visual);
        if name == names[0] || names.len() > 30 {
            return names;
        }
        names.push(name);
    }
}

/// The message comes from the server again, with changes.
fn receive(
    visual: &mut VisualTestContext,
    app: &Entity<AppState>,
    (conversation, message): (&str, &str),
    change_it: impl FnOnce(&mut store::MessageRecord),
) {
    change(visual, app, |state, cx| {
        let id = message.to_owned();
        let found = (state.store).messages_by_id(conversation, std::slice::from_ref(&id));
        let mut record = found.unwrap().remove(&id).unwrap();
        change_it(&mut record);
        state.store.upsert_messages(&[record]).unwrap();
        let conversation_id = conversation.to_owned();
        let changed = CoreEvent::MessagesChanged { conversation_id };
        state.apply(BackendEvent::Core(changed), cx);
    });
}

fn go_down_to(visual: &mut VisualTestContext, words: &str) {
    for _ in 0..40 {
        if message(visual).contains(words) {
            return;
        }
        press(visual, "down");
    }
    panic!("no message {words}");
}

/// Goes up to the message with these words, and into it.
pub(super) fn enter(visual: &mut VisualTestContext, words: &str) -> String {
    for _ in 0..40 {
        let name = message(visual);
        if name.contains(words) {
            press(visual, "enter");
            return name;
        }
        press(visual, "up");
    }
    panic!("no message {words}");
}

/// A frame in which only something else changed: the window doesn't know the control in it.
fn draw_from_the_cache(visual: &mut VisualTestContext) {
    visual.update(|window, cx| {
        window.draw(cx).clear(cx);
        assert_eq!(window.focused_bounds(), None);
    });
}

pub(super) fn go_to_control(visual: &mut VisualTestContext, name: &str) {
    for _ in 0..30 {
        if focused_name(visual).starts_with(name) {
            return;
        }
        press(visual, "tab");
    }
    panic!("no control {name}");
}

/// Goes into the message with these words, whose first controls have these names.
fn enter_controls(visual: &mut VisualTestContext, words: &str, expected: &[&str]) {
    press(visual, "escape");
    enter(visual, words);
    let found = controls(visual);
    for (name, start) in found.iter().zip(expected) {
        assert!(name.starts_with(start), "{words}: {found:?}");
    }
    assert!(found.len() >= expected.len(), "{words}: {found:?}");
}

/// The main window takes the keyboard when the control with it goes. A chat's own window doesn't.
pub(super) fn take_lost_keyboard_as_the_main_window(visual: &mut VisualTestContext) {
    visual.update(|window, cx| {
        let root = window.root::<Root>().flatten().expect("a mounted window");
        let shell = root.read(cx).view().clone().downcast::<AppShell>().unwrap();
        shell.update(cx, |_, cx| {
            cx.on_focus_lost(window, |shell, window, cx| shell.restore_focus(window, cx))
                .detach();
        });
    });
}

fn press_mouse(visual: &mut VisualTestContext, place: Point<Pixels>, button: MouseButton) {
    visual.simulate_mouse_down(place, button, Modifiers::default());
    visual.simulate_mouse_up(place, button, Modifiers::default());
    collect(visual, None);
}

fn scroll_beside_the_menu(visual: &mut VisualTestContext, by: f32) {
    let messages = visual.debug_bounds(TIMELINE_TAG).unwrap();
    visual.simulate_event(ScrollWheelEvent {
        position: messages.origin + point(px(10.), px(100.)),
        delta: ScrollDelta::Pixels(point(px(0.), px(by))),
        ..Default::default()
    });
    collect(visual, None);
}

fn hold_enter(visual: &mut VisualTestContext) {
    let keystroke = Keystroke::parse("enter").unwrap();
    press(visual, "enter");
    for _ in 0..3 {
        visual.simulate_event(KeyDownEvent {
            keystroke: keystroke.clone(),
            is_held: true,
            prefer_character_input: false,
        });
    }
    visual.simulate_event(KeyUpEvent { keystroke });
}

pub(super) fn release_chat(cx: &mut TestAppContext, height: f32) -> VisualTestContext {
    messages_of(cx, Selection::Chat(RELEASE.into()), height).0
}

#[gpui_kit::test]
fn enter_goes_into_a_message_and_escape_comes_back(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    let mut visual = release_chat(cx, 700.);
    // Windows has one button more, "Open session".
    let run = [
        "Replying to Jonas Ortega",
        "Build this, Failed",
        "Log",
        "Retry",
    ];
    enter_controls(&mut visual, "Got it", &run);
    press(&mut visual, "escape");
    let messages = [
        ("Bonjour", vec!["Translate", "Never translate French"]),
        ("Party", vec!["Party"]),
        (
            "Notes are in",
            vec!["https://example.com/notes", "Release notes 0.2"],
        ),
        ("Build 42", vec!["pipeline", "👍: 5", "❤: 2", "🎉: 1"]),
        ("Measure twice", vec!["Copy code"]),
        (
            "Checklist and rollout plan",
            vec![
                "Release-Checklist-Q4.xlsx",
                "Download",
                "Rollout-Plan.pdf",
                "Download",
            ],
        ),
        ("Staging dashboard", vec!["Image"]),
    ];
    for (words, expected) in messages {
        let name = enter(&mut visual, words);
        let found = controls(&mut visual);
        let fits = found
            .iter()
            .zip(&expected)
            .all(|(name, start)| name.starts_with(start));
        assert!(fits && found.len() == expected.len(), "{words}: {found:?}");
        press(&mut visual, "shift-tab");
        assert_eq!(Some(&focused_name(&mut visual)), found.last(), "{words}");
        press(&mut visual, "escape");
        assert_eq!(focused_name(&mut visual), MESSAGES);
        assert_eq!(message(&mut visual), name);
    }
}

#[gpui_kit::test]
fn enter_goes_into_a_reply_of_a_post(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    let (mut visual, _) = messages_of(cx, Selection::Channel(POSTS.into()), 700.);
    go_down_to(&mut visual, "approve the merge");
    press(&mut visual, "enter");
    assert_eq!(controls(&mut visual), ["@Dana"]);
    press(&mut visual, "escape");
    press(&mut visual, "up");
    assert!(message(&mut visual).contains("All green from QA"));
}

#[gpui_kit::test]
fn a_message_without_anything_to_press_keeps_the_keyboard(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    let mut visual = release_chat(cx, 700.);
    let name = enter(&mut visual, "Tagging now");
    assert_eq!(focused_name(&mut visual), MESSAGES);
    assert_eq!(message(&mut visual), name);
    press(&mut visual, "down");
    assert_ne!(message(&mut visual), name);
}

/// The controls of the messages are no stops, or the way to the message box gets long.
#[gpui_kit::test]
fn the_tab_key_goes_past_what_the_messages_hold(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    for (selection, words) in [
        (Selection::Chat(RELEASE.into()), "Notes are in"),
        (Selection::Channel(POSTS.into()), "Release build 42"),
    ] {
        let (mut visual, _) = messages_of(cx, selection, 700.);
        enter(&mut visual, words);
        press(&mut visual, "escape");
        let messages = visual.debug_bounds(TIMELINE_TAG).unwrap();
        for _ in 0..12 {
            press(&mut visual, "tab");
            let name = focused_name(&mut visual);
            let stop = visual.update(|window, _| window.focused_bounds());
            let is_in_messages = stop.is_some_and(|stop| messages.contains(&stop.center()));
            let is_own_stop = [MESSAGES, "Jump to newest"].contains(&name.as_str());
            assert!(is_own_stop || !is_in_messages, "{name}");
        }
    }
}

#[gpui_kit::test]
fn a_control_below_the_fold_is_scrolled_to(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    let mut visual = release_chat(cx, 400.);
    enter(&mut visual, "Checklist and rollout plan");
    for name in controls(&mut visual) {
        let view = visual.debug_bounds(TIMELINE_TAG).unwrap();
        let control = visual.update(|window, _| window.focused_bounds()).unwrap();
        assert!(
            control.top() >= view.top() && control.bottom() <= view.bottom(),
            "{name}: {control:?} in {view:?}"
        );
        press(&mut visual, "tab");
    }
}

/// Eight columns that don't fit, with a link in the first and in the last one.
fn wide_table() -> String {
    let link = |name: &str| format!(r#"<a href="https://example.com/{name}">{name}</a>"#);
    let words = "<td>Responsibilities</td>".repeat(6);
    let (first, last) = (link("Runbook"), link("Dashboard"));
    format!("<p>Who does what</p><table><tr><td>{first}</td>{words}<td>{last}</td></tr></table>")
}

#[gpui_kit::test]
fn a_wide_table_scrolls_to_the_link_with_the_keyboard(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    for from_right in [false, true] {
        set_mirrored_on_this_thread(Some(from_right));
        let (mut visual, app) = messages_of(cx, Selection::Chat(RELEASE.into()), 800.);
        receive(&mut visual, &app, (RELEASE, PICTURE_MESSAGE), |message| {
            message.body_html = wide_table();
            message.attachments_json = "[]".into();
        });
        enter(&mut visual, "Who does what");
        for name in ["Runbook", "Dashboard", "Runbook"] {
            go_to_control(&mut visual, name);
            assert_link_in_table_view(&mut visual, name);
        }
    }
    set_mirrored_on_this_thread(None);
}

fn assert_link_in_table_view(visual: &mut VisualTestContext, name: &str) {
    let view = visual.debug_bounds(TABLE_SCROLL_TAG).expect("a table");
    let table = visual.debug_bounds(TABLE_TAG).expect("a table");
    assert!(table.size.width > view.size.width, "{table:?} {view:?}");
    let link = visual.update(|window, _| window.focused_bounds()).unwrap();
    let in_view = link.left() >= view.left() && link.right() <= view.right();
    assert!(in_view, "{name}: {link:?} in {view:?}");
}

/// A message of the chat holds only this card.
fn receive_card(
    visual: &mut VisualTestContext,
    app: &Entity<AppState>,
    message: (&str, &str),
    card: Value,
) {
    receive(visual, app, message, |message| {
        message.attachments_json = json!([{
            "content_type": "application/vnd.microsoft.card.adaptive",
            "content": card.to_string()
        }])
        .to_string();
    });
}

fn link_button(title: &str, is_enabled: bool) -> Value {
    json!({"type": "Action.OpenUrl", "title": title, "url": "https://example.com/budget", "isEnabled": is_enabled})
}

#[gpui_kit::test]
fn a_button_that_is_off_is_passed(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    let (mut visual, app) = messages_of(cx, Selection::Chat(RELEASE.into()), 700.);
    let card = |buttons: Vec<Value>| json!({"type": "AdaptiveCard", "body": [{"type": "TextBlock", "text": "Budget request"}], "actions": buttons});
    receive_card(
        &mut visual,
        &app,
        CARD_MESSAGE,
        card(vec![link_button("Approve", false)]),
    );
    let name = enter(&mut visual, "Budget request");
    assert_eq!(focused_name(&mut visual), MESSAGES);
    assert_eq!(message(&mut visual), name);

    let buttons = vec![link_button("Approve", false), link_button("Open", true)];
    receive_card(&mut visual, &app, CARD_MESSAGE, card(buttons));
    enter(&mut visual, "Budget request");
    assert_eq!(controls(&mut visual), ["Open"]);

    // The button with the keyboard is turned off, and nothing else in the message can be pressed.
    let buttons = vec![link_button("Approve", false), link_button("Open", false)];
    receive_card(&mut visual, &app, CARD_MESSAGE, card(buttons));
    for key in ["tab", "shift-tab"] {
        press(&mut visual, key);
        assert_eq!(focused_name(&mut visual), "Open", "{key}");
    }
    press(&mut visual, "escape");
    assert_eq!(focused_name(&mut visual), MESSAGES);
}

#[gpui_kit::test]
fn a_long_panel_of_a_card_scrolls_to_the_control(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    let (mut visual, app) = messages_of(cx, Selection::Chat(RELEASE.into()), 700.);
    let text =
        json!({"type": "TextBlock", "wrap": true, "text": "A line of the budget. ".repeat(60)});
    let buttons = |title: &str| json!({"type": "ActionSet", "actions": [link_button(title, true)]});
    let panel = json!({"type": "Container", "items": [buttons("First"), text, buttons("Last")]});
    let open = json!({"type": "Action.Popover", "title": "Details", "content": panel});
    receive_card(
        &mut visual,
        &app,
        CARD_MESSAGE,
        json!({"type": "AdaptiveCard", "body": [{"type": "TextBlock", "text": "Budget request"}], "actions": [open]}),
    );
    enter(&mut visual, "Budget request");
    press_key(&mut visual, "enter");
    for (key, name) in [("tab", "First"), ("tab", "Last"), ("shift-tab", "First")] {
        press(&mut visual, key);
        collect(&mut visual, None);
        assert_eq!(focused_name(&mut visual), name);
        let view = visual.debug_bounds("card-popover").unwrap();
        let control = visual.update(|window, _| window.focused_bounds()).unwrap();
        assert!(
            control.top() >= view.top() && control.bottom() <= view.bottom(),
            "{name}: {control:?} in {view:?}"
        );
    }
}

/// Its sender deletes the message while the picture is open over the page.
#[gpui_kit::test]
fn the_keyboard_comes_back_when_the_open_picture_was_deleted(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    for is_deleted in [false, true] {
        let (mut visual, app) = messages_of(cx, Selection::Chat(RELEASE.into()), 700.);
        take_lost_keyboard_as_the_main_window(&mut visual);
        enter(&mut visual, "Staging dashboard");
        assert!(focused_name(&mut visual).starts_with("Image"));
        press_key(&mut visual, "enter");
        collect(&mut visual, None);
        let in_viewer = focused_name(&mut visual);
        assert!(
            !in_viewer.starts_with("Image") && in_viewer != MESSAGES,
            "{in_viewer}"
        );
        if is_deleted {
            receive(&mut visual, &app, (RELEASE, PICTURE_MESSAGE), |message| {
                message.deleted = true;
            });
            collect(&mut visual, None);
        }
        press(&mut visual, "escape");
        collect(&mut visual, None);
        let name = focused_name(&mut visual);
        match is_deleted {
            true => assert_eq!(name, MESSAGES),
            false => assert!(name.starts_with("Image"), "{name}"),
        }
    }
}

#[gpui_kit::test]
fn the_keyboard_comes_back_when_the_control_goes(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    for is_main_window in [false, true] {
        let mut visual = release_chat(cx, 700.);
        if is_main_window {
            take_lost_keyboard_as_the_main_window(&mut visual);
        }
        let name = enter(&mut visual, "Bonjour");
        press(&mut visual, "tab");
        assert_eq!(focused_name(&mut visual), "Never translate French");
        press_key(&mut visual, "enter");
        assert_eq!(focused_name(&mut visual), MESSAGES, "{is_main_window}");
        assert_eq!(message(&mut visual), name, "{is_main_window}");
    }
}

/// The list draws only the messages on the screen. Home takes the keyboard along, the wheel doesn't.
#[gpui_kit::test]
fn the_keyboard_stays_in_the_messages_when_the_open_one_is_scrolled_away(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    for key in ["", "home"] {
        let mut visual = release_chat(cx, 400.);
        take_lost_keyboard_as_the_main_window(&mut visual);
        let name = enter(&mut visual, "Bonjour");
        match key {
            "" => scroll(&mut visual, 600.),
            key => press(&mut visual, key),
        }
        collect(&mut visual, None);
        assert_eq!(focused_name(&mut visual), MESSAGES, "{key}");
        press(&mut visual, "down");
        let chosen = message(&mut visual);
        assert!(!chosen.is_empty() && chosen != name, "{key}: {chosen}");
    }
}

/// Enter is still down when the first control gets the keyboard.
#[gpui_kit::test]
fn a_held_enter_presses_nothing(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    let standup = Selection::Chat(MEETING.into());
    let release = Selection::Chat(RELEASE.into());
    for (chat, words) in [
        (&release, "Build 42"),
        (&release, "Bonjour"),
        (&release, "Checklist and rollout plan"),
        (&standup, "Meeting ended"),
    ] {
        let (mut visual, _) = messages_of(cx, chat.clone(), 700.);
        enter(&mut visual, words);
        let before = controls(&mut visual);
        press(&mut visual, "tab");
        press(&mut visual, "escape");
        hold_enter(&mut visual);
        assert_eq!(visual.opened_url(), None, "{words}");
        assert_eq!(menu(&mut visual), Vec::<String>::new(), "{words}");
        assert_eq!(controls(&mut visual), before, "{words}");
    }
}

/// A link that is cut off can't be seen, so "See more" comes first.
#[gpui_kit::test]
fn a_long_post_is_opened_before_its_files_are_reached(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    let (mut visual, _) = messages_of(cx, Selection::Channel(POSTS.into()), 900.);
    go_down_to(&mut visual, "Code freeze starts");
    press(&mut visual, "enter");
    assert_eq!(controls(&mut visual), ["See more", "Reply in thread"]);
    press_key(&mut visual, "enter");
    let found = controls(&mut visual);
    assert_eq!(found[0], "See less");
    assert_eq!(found[1], "Reply in thread");
    assert!(found.len() > 3, "{found:?}");
    assert!(found[2].starts_with("parser.rs"), "{found:?}");
}

#[gpui_kit::test]
fn the_keyboard_reaches_a_voice_message_and_a_recap(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    let meeting = Selection::Chat(MEETING.into());
    let (mut visual, _) = messages_of(cx, meeting, 700.);
    enter_controls(
        &mut visual,
        "Audio message",
        &["Play voice message", VOICE_SLIDER],
    );
    enter_controls(&mut visual, "Meeting ended", &["Share Recap", "View recap"]);
}

/// The seconds that a screen reader is told, of how many.
fn voice_place(visual: &mut VisualTestContext) -> (f64, f64) {
    let slider = nodes(visual, "Slider", VOICE_SLIDER).remove(0);
    let number = |name: &str| slider[name].as_f64().unwrap_or_else(|| panic!("{slider}"));
    (number("numeric_value"), number("max_numeric_value"))
}

#[gpui_kit::test]
fn the_arrow_keys_move_the_slider_of_a_voice_message(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    let (mut visual, _) = messages_of(cx, Selection::Chat(MEETING.into()), 700.);
    take_lost_keyboard_as_the_main_window(&mut visual);
    let message = enter(&mut visual, "Audio message");
    go_to_control(&mut visual, VOICE_SLIDER);
    let (start, length) = voice_place(&mut visual);
    assert!(start == 0. && length > 4., "{length}");
    for (key, place) in [
        ("left", 0.),
        ("right", 1.),
        ("up", 2.),
        ("down", 1.),
        ("end", length),
        ("right", length),
        ("home", 0.),
    ] {
        press(&mut visual, key);
        assert_eq!(voice_place(&mut visual).0, place, "{key}");
        assert_eq!(focused_name(&mut visual), VOICE_SLIDER);
    }
    for (action, place) in [
        (AccessibleAction::Increment, 1.),
        (AccessibleAction::Decrement, 0.),
    ] {
        press_by_screen_reader(&mut visual, VOICE_SLIDER, action);
        assert_eq!(voice_place(&mut visual).0, place);
    }
    let slider = nodes(&mut visual, "Slider", VOICE_SLIDER).remove(0);
    assert!(
        !offers(&slider, "Click"),
        "a press would jump to the middle"
    );
    assert!(offers(&slider, "SetValue"), "{slider}");
    press(&mut visual, "escape");
    assert_eq!(self::message(&mut visual), message);
}

/// The messages go with the control, and the shortcuts need the keyboard on the page.
#[gpui_kit::test]
fn another_tab_leaves_the_keyboard_on_the_page(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    for opens_recap in [true, false] {
        let meeting = Selection::Chat(MEETING.into());
        let (mut visual, _) = messages_of(cx, meeting, 700.);
        take_lost_keyboard_as_the_main_window(&mut visual);
        let ended = enter(&mut visual, "Meeting ended");
        press(&mut visual, "tab");
        assert_eq!(focused_name(&mut visual), "View recap");
        match opens_recap {
            true => press_key(&mut visual, "enter"),
            false => press(&mut visual, "alt-2"),
        }
        assert!(nodes(&mut visual, "ListItem", &ended).is_empty());
        press(&mut visual, "alt-1");
        assert!(
            !nodes(&mut visual, "ListItem", &ended).is_empty(),
            "{ended}"
        );
    }
}

/// The pane with the thread lies in the page of the chat.
#[gpui_kit::test]
fn a_click_beside_the_thread_takes_the_keyboard_out_of_it(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    let (mut visual, app) = messages_of(cx, Selection::Chat(THREAD_CHAT.into()), 700.);
    take_lost_keyboard_as_the_main_window(&mut visual);
    receive(&mut visual, &app, (THREAD_CHAT, "u6"), |reply| {
        reply.reply_to_id = Some("u3".to_owned());
        reply.body_html = r#"<p>See <a href="https://example.com/log">the log</a></p>"#.to_owned();
    });
    change(&mut visual, &app, |state, cx| {
        state.open_message(Selection::Chat(THREAD_CHAT.into()), "u6".to_owned(), cx)
    });
    let mut tabs = 0;
    while !(focused_name(&mut visual) == MESSAGES && message(&mut visual).contains("the log")) {
        press(&mut visual, "tab");
        tabs += 1;
        assert!(tabs < 60, "Tab does not reach the thread");
    }
    press(&mut visual, "enter");
    assert_eq!(focused_name(&mut visual), "the log");
    visual.simulate_click(point(px(410.), px(400.)), Modifiers::default());
    collect(&mut visual, None);
    assert_ne!(focused_name(&mut visual), MESSAGES);
    press(&mut visual, "down");
    assert!(!message(&mut visual).contains("the log"));
}

/// Its text was long enough for "See more", and "Undo" must not wait for that.
#[gpui_kit::test]
fn a_deleted_long_post_is_brought_back_with_the_keyboard(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    let channel = Selection::Channel("demo-channel-1-3".into());
    let (mut visual, app) = messages_of(cx, channel, 900.);
    receive(&mut visual, &app, ("demo-channel-1-3", "r1"), |post| {
        post.body_html = "<p>Please check your features.</p>".repeat(20);
    });
    enter_controls(&mut visual, "Release 43 review", &["See more"]);
    press(&mut visual, "escape");
    visual.simulate_keystrokes("menu");
    pick(&mut visual, "Delete");
    collect(&mut visual, None);
    press(&mut visual, "enter");
    assert_eq!(controls(&mut visual), ["Undo", "Reply in thread"]);
}

#[gpui_kit::test]
fn a_reply_that_is_also_in_the_chat_opens_its_thread(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    for selection in [
        Selection::Chat(THREAD_CHAT.into()),
        Selection::Channel("demo-channel-1-2".into()),
    ] {
        let (mut visual, _) = messages_of(cx, selection, 700.);
        enter_controls(&mut visual, "Replied in thread", &["Replied in thread"]);
    }
}

/// The button lies below the replies, which are messages of their own.
#[gpui_kit::test]
fn the_reply_button_of_a_post_opens_the_reply_box(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    let (mut visual, _) = messages_of(cx, Selection::Channel(POSTS.into()), 700.);
    take_lost_keyboard_as_the_main_window(&mut visual);
    go_down_to(&mut visual, "Sprint Demos");
    let name = message(&mut visual);
    press(&mut visual, "enter");
    let found = controls(&mut visual);
    let link = "https://wiki.example.com/display/TEAM/Settings+types+and+password+policies";
    assert_eq!(found, [link, "Reply in thread"]);
    press(&mut visual, "escape");
    assert_eq!(message(&mut visual), name);

    press(&mut visual, "enter");
    press(&mut visual, "shift-tab");
    let view = visual.debug_bounds(TIMELINE_TAG).unwrap();
    let button = visual.update(|window, _| window.focused_bounds()).unwrap();
    let is_in_view = button.top() >= view.top() && button.bottom() <= view.bottom();
    assert!(is_in_view, "{button:?} in {view:?}");
    press_key(&mut visual, "enter");
    collect(&mut visual, None);
    assert_eq!(focused_name(&mut visual), "Reply in thread");
    assert!(!nodes(&mut visual, "MultilineTextInput", "Reply in thread").is_empty());
    visual.simulate_keystrokes("o k");
    press(&mut visual, "tab");
    let after_the_box = focused_name(&mut visual);
    assert!(
        after_the_box != "Reply in thread" && after_the_box != link,
        "{after_the_box}"
    );
}

/// A field of a card is always a stop of the Tab key, but this one belongs to another message.
#[gpui_kit::test]
fn the_keyboard_of_a_post_passes_the_fields_in_its_replies(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    let (mut visual, app) = messages_of(cx, Selection::Channel(POSTS.into()), 700.);
    receive_card(
        &mut visual,
        &app,
        (POSTS, "t4r1"),
        json!({"type": "AdaptiveCard", "body": [{"type": "Input.Text", "id": "reason", "label": "Reason"}]}),
    );
    go_down_to(&mut visual, "Sprint Demos");
    press(&mut visual, "enter");
    let found = controls(&mut visual);
    assert_eq!(found.len(), 2, "{found:?}");
    assert_eq!(found[1], "Reply in thread");
    press(&mut visual, "escape");
    press(&mut visual, "down");
    press(&mut visual, "enter");
    assert!(focused_name(&mut visual).starts_with("Reason"));
}

#[gpui_kit::test]
fn the_hidden_replies_of_a_post_are_reached(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    let (mut visual, _) = messages_of(cx, Selection::Channel(POSTS.into()), 500.);
    take_lost_keyboard_as_the_main_window(&mut visual);
    go_down_to(&mut visual, "Release 42 rollout");
    press(&mut visual, "enter");
    assert!(focused_name(&mut visual).starts_with("10 replies from"));
    press(&mut visual, "tab");
    assert_eq!(focused_name(&mut visual), "Reply in thread");
    press(&mut visual, "tab");
    press_key(&mut visual, "enter");
    collect(&mut visual, None);
    // The whole thread has the page now, and its message box the keyboard.
    assert_eq!(focused_name(&mut visual), "Type a message");
    assert!(nodes(&mut visual, "Button", "Reply in thread").is_empty());
}

#[gpui_kit::test]
fn the_line_below_a_message_opens_its_thread(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    for selection in [
        Selection::Chat(THREAD_CHAT.into()),
        Selection::Channel("demo-channel-1-2".into()),
    ] {
        let (mut visual, _) = messages_of(cx, selection, 700.);
        take_lost_keyboard_as_the_main_window(&mut visual);
        for _ in 0..40 {
            press(&mut visual, "enter");
            let found = controls(&mut visual);
            if found.iter().any(|name| name.contains("Last reply")) {
                break;
            }
            press(&mut visual, "escape");
            press(&mut visual, "up");
        }
        for _ in 0..30 {
            if focused_name(&mut visual).contains("Last reply") {
                break;
            }
            press(&mut visual, "tab");
        }
        assert!(focused_name(&mut visual).contains("Last reply"));
        press_key(&mut visual, "enter");
        collect(&mut visual, None);
        assert_eq!(focused_name(&mut visual), "Reply in thread");
    }
}

/// The page and the thread beside it draw the same field of the card. The Tab key must not go round
/// between the two forever.
#[gpui_kit::test]
fn an_open_thread_does_not_disturb_the_tab_key_in_the_chat(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    let (mut visual, app) = messages_of(cx, Selection::Chat(THREAD_CHAT.into()), 900.);
    receive_card(
        &mut visual,
        &app,
        (THREAD_CHAT, "u2"),
        json!({"type": "AdaptiveCard", "body": [{"type": "Input.Text", "id": "reason", "label": "Reason"}]}),
    );
    enter(&mut visual, "PM, I'll check with IT.");
    press(&mut visual, "tab");
    assert!(focused_name(&mut visual).contains("Last reply"));
    press_key(&mut visual, "enter");
    collect(&mut visual, None);
    assert_eq!(nodes(&mut visual, "TextInput", "Reason").len(), 2);

    visual.simulate_click(point(px(410.), px(400.)), Modifiers::default());
    press(&mut visual, "down");
    go_down_to(&mut visual, "Who is taking the review?");
    press(&mut visual, "enter");
    let found = controls(&mut visual);
    assert!(
        found.len() == 1 && found[0].starts_with("Replying to"),
        "{found:?}"
    );
    press(&mut visual, "shift-tab");
    assert_eq!(focused_name(&mut visual), found[0]);
}

#[gpui_kit::test]
fn the_tab_key_goes_from_the_message_menu_to_its_reactions(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    let mut visual = release_chat(cx, 700.);
    take_lost_keyboard_as_the_main_window(&mut visual);
    let name = message(&mut visual);
    visual.simulate_keystrokes("menu");
    collect(&mut visual, None);
    let list = "";
    let reactions = ["👍", "❤", "😆", "😮", "Choose an emoji", list, "👍"];
    for reaction in reactions {
        press(&mut visual, "tab");
        assert_eq!(focused_name(&mut visual), reaction);
    }
    for reaction in reactions.iter().rev().skip(1) {
        press(&mut visual, "shift-tab");
        assert_eq!(focused_name(&mut visual), *reaction);
    }
    press(&mut visual, "escape");
    assert!(menu(&mut visual).is_empty());
    assert_eq!(focused_name(&mut visual), MESSAGES);
    assert_eq!(message(&mut visual), name);

    visual.simulate_keystrokes("menu");
    collect(&mut visual, None);
    press(&mut visual, "tab");
    press_key(&mut visual, "enter");
    collect(&mut visual, None);
    assert!(menu(&mut visual).is_empty());
    assert_eq!(focused_name(&mut visual), MESSAGES);
    assert!(message(&mut visual).contains("Freeze the branch"));
    press(&mut visual, "enter");
    let found = controls(&mut visual);
    assert!(
        found.iter().any(|name| name.starts_with("👍: 1")),
        "{found:?}"
    );
}

#[gpui_kit::test]
fn the_emoji_picker_of_the_menu_gives_the_keyboard_back(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    let mut visual = release_chat(cx, 700.);
    take_lost_keyboard_as_the_main_window(&mut visual);
    let open_picker = |visual: &mut VisualTestContext| {
        visual.simulate_keystrokes("menu");
        collect(visual, None);
        press(visual, "shift-tab");
        hold_enter(visual);
        collect(visual, None);
        assert_eq!(focused_name(visual), "Search emoji");
    };
    let is_back = |visual: &mut VisualTestContext| {
        collect(visual, None);
        assert!(menu(visual).is_empty());
        assert_eq!(focused_name(visual), MESSAGES);
        assert!(message(visual).contains("Freeze the branch"));
    };
    open_picker(&mut visual);
    press(&mut visual, "escape");
    is_back(&mut visual);

    open_picker(&mut visual);
    visual.simulate_input("rocket");
    visual.run_until_parked();
    press_key(&mut visual, "enter");
    is_back(&mut visual);
    assert!(message(&mut visual).contains("🚀: 1"));
}

#[gpui_kit::test]
fn a_mouse_press_on_a_reaction_leaves_the_keyboard_in_the_message_box(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    let (mut visual, app) = messages_of(cx, Selection::Chat(RELEASE.into()), 700.);
    change(&mut visual, &app, |state, cx| {
        state.set_actions_on_right_click(true, cx)
    });
    take_lost_keyboard_as_the_main_window(&mut visual);
    let ring = visual.debug_bounds(MESSAGE_RING_TAG).expect("a message");
    let words = ring.origin + point(px(90.), px(40.));
    let message_box = visual.debug_bounds(COMPOSER_INPUT_TAG).expect("a field");
    visual.simulate_click(message_box.center(), Modifiers::default());
    let before = focused_name(&mut visual);
    for (button, count) in [(MouseButton::Right, 0), (MouseButton::Left, 1)] {
        press_mouse(&mut visual, words, MouseButton::Right);
        assert!(!menu(&mut visual).is_empty());
        let bar = visual.debug_bounds(REACTIONS_TAG).expect("reactions");
        let first = point(bar.left() + px(18.), bar.center().y);
        press_mouse(&mut visual, first, button);
        assert!(menu(&mut visual).is_empty());
        assert_eq!(focused_name(&mut visual), before);
        let buttons = nodes(&mut visual, "Button", "");
        let names = buttons.iter().filter_map(|node| node["label"].as_str());
        let reacted = names.filter(|name| name.starts_with("👍: 1")).count();
        assert_eq!(reacted, count, "{button:?}");
    }
}

/// A press on a button beside the menu closes the menu, and the button takes no keyboard.
#[gpui_kit::test]
fn a_press_beside_the_menu_gives_the_keyboard_back(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    let mut visual = release_chat(cx, 700.);
    take_lost_keyboard_as_the_main_window(&mut visual);
    let button = visual
        .debug_bounds(HEADER_CALL_TAG)
        .expect("a button")
        .center();
    for key in [None, Some("tab")] {
        visual.simulate_keystrokes("menu");
        collect(&mut visual, None);
        if let Some(key) = key {
            press(&mut visual, key);
        }
        visual.simulate_mouse_down(button, MouseButton::Left, Modifiers::default());
        collect(&mut visual, None);
        assert!(menu(&mut visual).is_empty());
        assert_eq!(focused_name(&mut visual), MESSAGES, "{key:?}");
        visual.simulate_mouse_up(
            point(px(2.), px(2.)),
            MouseButton::Left,
            Modifiers::default(),
        );
    }
}

/// The emoji picker reaches past the menu, and a click there is none beside it.
#[gpui_kit::test]
fn a_click_in_the_emoji_picker_leaves_it_the_keyboard(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    let mut visual = release_chat(cx, 700.);
    take_lost_keyboard_as_the_main_window(&mut visual);
    visual.simulate_keystrokes("menu");
    collect(&mut visual, None);
    press(&mut visual, "shift-tab");
    press_key(&mut visual, "enter");
    collect(&mut visual, None);
    let field = visual.update(|window, _| window.focused_bounds()).unwrap();
    let list = visual
        .debug_bounds("message-context-menu/list")
        .expect("a list");
    let places = [field.left() + px(4.), field.right() - px(4.)];
    assert!(places.iter().any(|x| *x < list.left() || *x > list.right()));
    for x in places {
        press_mouse(&mut visual, point(x, field.center().y), MouseButton::Left);
        assert_eq!(focused_name(&mut visual), "Search emoji");
    }
}

#[gpui_kit::test]
fn the_menu_of_another_message_gives_the_keyboard_back(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    let (mut visual, app) = messages_of(cx, Selection::Chat(RELEASE.into()), 700.);
    change(&mut visual, &app, |state, cx| {
        state.set_actions_on_right_click(true, cx)
    });
    take_lost_keyboard_as_the_main_window(&mut visual);
    let ring = visual.debug_bounds(MESSAGE_RING_TAG).expect("a message");
    press(&mut visual, "up");
    visual.simulate_keystrokes("menu");
    collect(&mut visual, None);
    press(&mut visual, "tab");
    press_mouse(
        &mut visual,
        ring.origin + point(px(90.), px(40.)),
        MouseButton::Right,
    );
    assert!(!menu(&mut visual).is_empty());
    press(&mut visual, "escape");
    collect(&mut visual, None);
    assert!(menu(&mut visual).is_empty());
    assert_eq!(focused_name(&mut visual), MESSAGES);
}

/// The menu stays open while its message is scrolled away.
#[gpui_kit::test]
fn the_keyboard_comes_back_to_a_message_on_the_screen(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    let mut visual = release_chat(cx, 700.);
    take_lost_keyboard_as_the_main_window(&mut visual);
    let first = message(&mut visual);
    for distance in [300., 2000.] {
        visual.simulate_keystrokes("menu");
        collect(&mut visual, None);
        press(&mut visual, "tab");
        scroll_beside_the_menu(&mut visual, distance);
        press(&mut visual, "escape");
        collect(&mut visual, None);
        assert!(menu(&mut visual).is_empty());
        visual.simulate_keystrokes(if cfg!(target_os = "macos") {
            "cmd-p"
        } else {
            "ctrl-m"
        });
        let view = visual.debug_bounds(TIMELINE_TAG).expect("messages");
        let ring = visual.debug_bounds(MESSAGE_RING_TAG).expect("a message");
        assert!(
            ring.top() < view.bottom() && ring.bottom() > view.top(),
            "{distance}"
        );
        assert_ne!(message(&mut visual), first);
    }
}

#[gpui_kit::test]
fn a_click_in_the_message_box_ends_the_stops_in_the_message(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    let mut visual = release_chat(cx, 700.);
    let name = enter(&mut visual, "Notes are in");
    let message_box = visual.debug_bounds(COMPOSER_INPUT_TAG).expect("a field");
    visual.simulate_click(message_box.center(), Modifiers::default());
    for _ in 0..12 {
        press(&mut visual, "shift-tab");
        if focused_name(&mut visual) == MESSAGES {
            break;
        }
        assert!(!focused_name(&mut visual).contains("example.com"));
    }
    assert_eq!(message(&mut visual), name);
}

/// Without a screen reader the links are drawn only as text.
#[gpui_kit::test]
fn a_link_opens_by_key_without_a_screen_reader(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    let (handle, app) = mount(cx);
    let mut visual = VisualTestContext::from_window(handle, cx);
    visual.simulate_resize(size(px(1280.), px(700.)));
    change(&mut visual, &app, |state, cx| {
        state.select(Selection::Chat(RELEASE.into()), cx)
    });
    let url = "https://example.com/build/43";
    receive(&mut visual, &app, (RELEASE, "m12"), |newest| {
        newest.body_html = format!("<p>See <a href=\"{url}\">pipeline</a>.</p>");
    });
    // On a Mac, Ctrl+M is Return while the message box has the focus.
    let to_the_messages = match cfg!(target_os = "macos") {
        true => "cmd-p",
        false => "ctrl-m",
    };
    visual.simulate_keystrokes(to_the_messages);
    press(&mut visual, "enter");
    press_key(&mut visual, "enter");
    assert_eq!(visual.opened_url().as_deref(), Some(url));
}

#[gpui_kit::test]
fn enter_opens_the_link_and_presses_the_reaction(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    let mut visual = release_chat(cx, 700.);
    enter(&mut visual, "Build 42");
    press_key(&mut visual, "enter");
    assert_eq!(
        visual.opened_url().as_deref(),
        Some("https://example.com/build/42")
    );
    for (key, label) in [("tab", "👍: 5"), ("enter", "👍: 6"), ("space", "👍: 5")] {
        press_key(&mut visual, key);
        let name = focused_name(&mut visual);
        assert!(name.starts_with(label), "{key}: {name}");
    }
}

/// The message stays open for the keys, and the next arrow key starts there.
#[gpui_kit::test]
fn a_click_in_the_message_gives_the_page_the_keyboard(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    let mut visual = release_chat(cx, 700.);
    let name = enter(&mut visual, "Build 42");
    let link = visual.update(|window, _| window.focused_bounds()).unwrap();
    visual.simulate_click(link.center(), Modifiers::default());
    assert_eq!(
        visual.opened_url().as_deref(),
        Some("https://example.com/build/42")
    );
    let beside = point(link.left() - px(300.), link.center().y);
    visual.simulate_click(beside, Modifiers::default());
    press(&mut visual, "up");
    assert_eq!(message(&mut visual), name);
}

/// The Menu key on a control of a message opens the menu of that control, or that of the message.
#[gpui_kit::test]
fn the_menu_key_opens_the_menu_of_the_control(cx: &mut TestAppContext) {
    const LINK: &[&str] = &["Copy link", "Open link"];
    const FILE: &[&str] = &["Add a tab", "Copy link", "Download", "Open link"];
    let _english = locale_test_lock();
    for (words, control, entries) in [
        ("Build 42", "pipeline", LINK),
        ("Notes are in", "Release notes 0.2", LINK),
        ("Checklist and rollout plan", "Release-Checklist", FILE),
        ("Checklist and rollout plan", "Download", FILE),
        ("Party", "Party", &["Copy image", "Download", "Share"]),
    ] {
        let mut visual = release_chat(cx, 700.);
        take_lost_keyboard_as_the_main_window(&mut visual);
        enter(&mut visual, words);
        go_to_control(&mut visual, control);
        for key in ["menu", "shift-f10"] {
            let found = menu_of_key(&mut visual, key);
            let wanted: Vec<_> = entries.iter().map(|entry| format!("{entry:?}")).collect();
            assert_eq!(found, wanted, "{control}");
            assert_eq!(menu_of_key(&mut visual, key), wanted, "{control} again");
            press(&mut visual, "escape");
            assert!(menu(&mut visual).is_empty());
            assert!(focused_name(&mut visual).starts_with(control));
        }
    }
}

#[gpui_kit::test]
fn a_control_without_a_menu_opens_that_of_the_message(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    for (selection, words, control) in [
        (Selection::Chat(RELEASE.into()), "Bonjour", "Translate"),
        (
            Selection::Channel(POSTS.into()),
            "Release build 42",
            "10 replies",
        ),
        (
            Selection::Channel(POSTS.into()),
            "Release build 42",
            "Reply in thread",
        ),
    ] {
        let (mut visual, _) = messages_of(cx, selection, 700.);
        take_lost_keyboard_as_the_main_window(&mut visual);
        let name = enter(&mut visual, words);
        go_to_control(&mut visual, control);
        for goes_to_reactions in [false, true] {
            draw_from_the_cache(&mut visual);
            let entries = menu_of_key(&mut visual, "menu");
            assert!(entries.contains(&"\"Reply\"".to_owned()), "{entries:?}");
            if goes_to_reactions {
                press(&mut visual, "tab");
                assert_eq!(focused_name(&mut visual), "👍");
            }
            press(&mut visual, "escape");
            assert!(menu(&mut visual).is_empty());
            assert!(focused_name(&mut visual).starts_with(control));
        }
        press(&mut visual, "escape");
        assert_eq!(message(&mut visual), name);
    }
}

/// Escape closes the list first, and then goes out of the message.
#[gpui_kit::test]
fn the_menu_key_shows_who_reacted(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    let mut visual = release_chat(cx, 700.);
    take_lost_keyboard_as_the_main_window(&mut visual);
    enter(&mut visual, "Build 42");
    go_to_control(&mut visual, "👍: 5");
    let is_open = |visual: &mut VisualTestContext| {
        collect(visual, None);
        visual.debug_bounds("reaction-popover").is_some()
    };
    for key in ["menu", "menu", "menu", "escape", "menu"] {
        let before = is_open(&mut visual);
        press(&mut visual, key);
        assert_ne!(is_open(&mut visual), before);
        assert!(focused_name(&mut visual).starts_with("👍: 5"));
    }
    press(&mut visual, "tab");
    assert!(!is_open(&mut visual), "the keyboard left the reaction");
    press(&mut visual, "shift-tab");
    press(&mut visual, "menu");
    assert!(is_open(&mut visual));
    let to_messages = if cfg!(target_os = "macos") {
        "cmd-p"
    } else {
        "ctrl-m"
    };
    press(&mut visual, to_messages);
    assert_eq!(focused_name(&mut visual), MESSAGES);
    assert!(!is_open(&mut visual), "the keyboard left the message");
}

/// The press of the picture lies around it, and its menu on the picture itself.
#[gpui_kit::test]
fn a_card_picture_that_can_be_pressed_opens_its_menu(cx: &mut TestAppContext) {
    const ADDRESS: &str = "https://example.com/plan.png";
    let _english = locale_test_lock();
    for is_loaded in [true, false] {
        let (mut visual, app) = messages_of(cx, Selection::Chat(RELEASE.into()), 700.);
        take_lost_keyboard_as_the_main_window(&mut visual);
        if is_loaded {
            change(&mut visual, &app, |state, _| {
                let images = &mut state.directory.images;
                let picture = images[STAGING_IMAGE_KEY].clone();
                images.insert(ADDRESS.into(), picture);
            });
        }
        let action = json!({"type": "Action.OpenUrl", "title": "Floor plan", "url": "https://example.com/plan"});
        let picture = json!({"type": "Image", "url": ADDRESS, "selectAction": action});
        let words = json!({"type": "TextBlock", "text": "Plan of the office"});
        let card = json!({"type": "AdaptiveCard", "body": [words, picture]});
        receive_card(&mut visual, &app, CARD_MESSAGE, card);
        enter(&mut visual, "Plan of the office");
        go_to_control(&mut visual, "Floor plan");
        let entries = menu_of_key(&mut visual, "menu");
        let has = |name: &str| entries.contains(&format!("{name:?}"));
        assert_eq!(has("Copy image"), is_loaded, "{entries:?}");
        assert_eq!(has("Reply"), !is_loaded, "{entries:?}");
        press(&mut visual, "escape");
        assert!(menu(&mut visual).is_empty());
        assert!(focused_name(&mut visual).starts_with("Floor plan"));
    }
}

/// The text of a Loop component is drawn after the message it lies in.
#[gpui_kit::test]
fn the_tab_key_reaches_the_links_of_a_loop_component_that_can_be_seen(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    let (mut visual, app) = messages_of(cx, Selection::Chat(MEETING.into()), 700.);
    let links = |visual: &mut VisualTestContext| {
        let found = controls(visual);
        ["Priya Nair", "Last line"].map(|name| found.iter().any(|found| found.starts_with(name)))
    };
    let last = r#"<p><a href="https://example.com/last">Last line</a></p></body>"#;
    for (lines, seen) in [(0, [true, true]), (40, [true, false])] {
        let more = "<p>One more line</p>".repeat(lines) + last;
        let html = LOOP_HTML.replace("</body>", &more);
        change(&mut visual, &app, |state, cx| {
            state.loop_arrived(LOOP_URL, &html, cx)
        });
        enter(&mut visual, "Loop component");
        assert_eq!(links(&mut visual), seen, "{lines} more lines");
        press(&mut visual, "escape");
    }
}
