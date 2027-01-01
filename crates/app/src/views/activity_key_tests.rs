//! The keyboard in the list of activity.

use gpui_kit::{
    AccessibleAction, Entity, MouseButton, TestAppContext, VisualTestContext, px, size,
};

use super::activity_panel::ACTIVITY_CURSOR_TAG;
use super::activity_speech_tests::{activity, activity_with};
use super::calls_page_key_tests::{
    focused_name, names, press_key, press_mouse, tab_to, tab_to_name,
};
use super::chat_list_menu_key_tests::{close_menu, menu_of_key, pick};
use super::chat_list_menu_tests::shell_view;
use super::chat_list_speech_tests::{
    change, nodes, press, row_with_the_keyboard, rows_until_the_end,
};
use crate::app_state::{AppState, Selection};
use crate::i18n::locale_test_lock;

const CHAT: &str = "demo-chat-atlas";
const REPLY: &str = "Priya Nair replied to message, ";

fn activity_list(cx: &mut TestAppContext) -> (VisualTestContext, Entity<AppState>) {
    cx.update(|cx| cx.set_reduce_motion(true));
    let (mut visual, app) = activity(cx);
    tab_to(&mut visual, ACTIVITY_CURSOR_TAG);
    (visual, app)
}

fn row(visual: &mut VisualTestContext) -> String {
    row_with_the_keyboard(visual).1
}

fn go_down_to(visual: &mut VisualTestContext, start: &str) {
    while !row(visual).starts_with(start) {
        let before = row_with_the_keyboard(visual);
        visual.simulate_keystrokes("down");
        assert_ne!(row_with_the_keyboard(visual), before, "no row {start}");
    }
}

#[gpui_kit::test]
fn the_arrow_keys_go_through_every_entry(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    let (mut visual, _) = activity_list(cx);
    visual.simulate_resize(size(px(1280.), px(420.)));
    visual.run_until_parked();
    let rows = rows_until_the_end(&mut visual, "down");
    assert!(rows.len() > 8, "{rows:?}");
    let last = rows.last().unwrap();
    let ring = visual.debug_bounds(ACTIVITY_CURSOR_TAG).expect("a ring");
    assert!(
        ring.top() > px(100.) && ring.bottom() <= px(420.),
        "{ring:?}"
    );
    visual.simulate_keystrokes("home");
    assert_eq!(row_with_the_keyboard(&mut visual), rows[0]);
    let ring = visual.debug_bounds(ACTIVITY_CURSOR_TAG).expect("a ring");
    assert!(
        ring.top() > px(100.) && ring.bottom() <= px(420.),
        "{ring:?}"
    );
    visual.simulate_keystrokes("end");
    assert_eq!(&row_with_the_keyboard(&mut visual), last);
}

#[gpui_kit::test]
fn the_ring_lies_over_the_row(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    let (mut visual, _) = activity_list(cx);
    go_down_to(&mut visual, REPLY);
    let entries = (1..10).map(|id| format!("activity-row-demo-activity-{id}"));
    let rows = entries.filter_map(|tag| visual.debug_bounds(tag.leak()));
    let edges: Vec<_> = rows.map(|row| (row.top(), row.bottom())).collect();
    let ring = visual.debug_bounds(ACTIVITY_CURSOR_TAG).expect("a ring");
    assert!(
        edges.contains(&(ring.top(), ring.bottom())),
        "{ring:?} {edges:?}"
    );
}

#[gpui_kit::test]
fn enter_opens_the_message_and_goes_to_its_chat(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    let (mut visual, app) = activity_list(cx);
    go_down_to(&mut visual, REPLY);
    assert!(row(&mut visual).contains("Unread"));
    for chat in ["not open yet", "open already"] {
        visual.simulate_keystrokes("enter");
        visual.run_until_parked();
        let opened = app.read_with(&visual, |state, _| state.selection.clone());
        assert_eq!(opened, Some(Selection::Chat(CHAT.into())));
        assert_eq!(focused_name(&mut visual), "Type a message", "{chat}");
        tab_to(&mut visual, ACTIVITY_CURSOR_TAG);
        let row = row(&mut visual);
        assert!(row.starts_with(REPLY) && !row.contains("Unread"), "{row}");
    }
}

#[gpui_kit::test]
fn an_entry_shows_its_message_while_the_files_of_its_chat_are_open(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    let (mut visual, _) = activity_list(cx);
    go_down_to(&mut visual, REPLY);
    press_key(&mut visual, "enter");
    press(&mut visual, "Shared", AccessibleAction::Click);
    assert!(nodes(&mut visual, "MultilineTextInput", "").is_empty());
    press_mouse(
        &mut visual,
        "activity-row-demo-activity-1",
        MouseButton::Left,
    );
    assert_eq!(focused_name(&mut visual), "Type a message");
}

/// The entry of Priya Nair is about a reply in a thread of the chat now.
fn move_the_message_into_a_thread(visual: &mut VisualTestContext, app: &Entity<AppState>) {
    change(visual, app, |state, _| {
        let id = "u6".to_owned();
        let found = state.store.messages_by_id(CHAT, std::slice::from_ref(&id));
        let mut reply = found.unwrap().remove(&id).unwrap();
        reply.reply_to_id = Some("u3".to_owned());
        state.store.upsert_messages(&[reply]).unwrap();
    });
}

#[gpui_kit::test]
fn a_reply_gives_its_thread_the_keyboard(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    let (mut visual, app) = activity_list(cx);
    move_the_message_into_a_thread(&mut visual, &app);
    go_down_to(&mut visual, REPLY);
    for chat in ["not open yet", "open already"] {
        press_key(&mut visual, "enter");
        assert_eq!(focused_name(&mut visual), "Reply in thread", "{chat}");
        tab_to(&mut visual, ACTIVITY_CURSOR_TAG);
    }
}

#[gpui_kit::test]
fn a_thread_that_the_user_did_not_open_leaves_the_keyboard(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    let (mut visual, app) = activity_list(cx);
    move_the_message_into_a_thread(&mut visual, &app);
    let chat = Selection::Chat(CHAT.to_owned());
    change(&mut visual, &app, |state, cx| {
        state.select(chat.clone(), cx)
    });
    tab_to_name(&mut visual, "Type a message");
    change(&mut visual, &app, |state, cx| {
        state.open_message(chat, "u6".to_owned(), cx)
    });
    assert!(!nodes(&mut visual, "MultilineTextInput", "Reply in thread").is_empty());
    assert_eq!(focused_name(&mut visual), "Type a message");
}

#[gpui_kit::test]
fn an_entry_about_a_channel_gives_the_reply_box_the_keyboard(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    let (mut visual, _) = activity_list(cx);
    for (entry, root) in [
        ("Mara Lindqvist mentioned you", "t3"),
        ("Mara Lindqvist posted", "demo-release-post"),
    ] {
        for channel in ["not open yet", "open already"] {
            visual.simulate_keystrokes("home");
            go_down_to(&mut visual, entry);
            press_key(&mut visual, "enter");
            let focused = focused_name(&mut visual);
            let open = visual.update(|window, cx| {
                let conversation = shell_view(window, cx).read(cx).conversation();
                conversation.read(cx).open_thread_root()
            });
            assert_eq!(
                (focused.as_str(), open.as_deref()),
                ("Type a message", Some(root)),
                "{entry}, {channel}"
            );
            tab_to(&mut visual, ACTIVITY_CURSOR_TAG);
        }
    }
}

/// The user opens the reply, goes on to another field, and then the thread shows.
#[gpui_kit::test]
fn a_thread_that_shows_late_leaves_the_keyboard(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    let (mut visual, app) = activity_list(cx);
    move_the_message_into_a_thread(&mut visual, &app);
    let chat = Selection::Chat(CHAT.to_owned());
    change(&mut visual, &app, |state, cx| {
        state.select(chat.clone(), cx)
    });
    visual.update(|window, cx| {
        let conversation = shell_view(window, cx).read(cx).conversation().clone();
        conversation.update(cx, |conversation, cx| {
            conversation.take_focus_for_message(CHAT, "u6", window, cx)
        })
    });
    tab_to_name(&mut visual, "Unread");
    change(&mut visual, &app, |state, cx| {
        state.open_message(chat, "u6".to_owned(), cx)
    });
    assert!(!nodes(&mut visual, "MultilineTextInput", "Reply in thread").is_empty());
    assert_eq!(focused_name(&mut visual), "Unread");
}

#[gpui_kit::test]
fn enter_opens_the_chat_of_a_proposal(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    cx.update(|cx| cx.set_reduce_motion(true));
    let (mut visual, app) = activity_with(cx, true);
    tab_to(&mut visual, ACTIVITY_CURSOR_TAG);
    visual.simulate_keystrokes("home");
    let first = row(&mut visual);
    assert!(first.contains("Claude"), "{first}");
    press_key(&mut visual, "enter");
    let opened = app.read_with(&visual, |state, _| state.selection.clone());
    assert_eq!(opened, Some(Selection::Chat("demo-chat-priya".into())));
    assert_eq!(focused_name(&mut visual), "Type a message");
}

#[gpui_kit::test]
fn the_menu_marks_an_entry_and_deletes_it(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    let (mut visual, _) = activity_list(cx);
    go_down_to(&mut visual, REPLY);
    menu_of_key(&mut visual, "menu");
    pick(&mut visual, "Mark as read");
    assert!(!row(&mut visual).contains("Unread"));
    visual.simulate_keystrokes("shift-f10");
    pick(&mut visual, "Delete");
    let next = row(&mut visual);
    assert!(!next.is_empty() && !next.starts_with(REPLY), "{next}");
    assert!(nodes(&mut visual, "Button", REPLY).is_empty());
}

#[gpui_kit::test]
fn the_controls_above_the_list_are_stops_of_the_tab_key(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    let (mut visual, _) = activity_list(cx);
    for control in [
        "Mark all as read",
        "Notification settings",
        "All",
        "Unread",
        "More filters",
    ] {
        tab_to_name(&mut visual, control);
    }
    press_key(&mut visual, "enter");
    tab_to_name(&mut visual, "Reactions");
    press_key(&mut visual, "enter");
    tab_to(&mut visual, ACTIVITY_CURSOR_TAG);
    let rows = names(&rows_until_the_end(&mut visual, "down"));
    assert!(rows.iter().all(|row| row.contains("reacted")), "{rows:?}");
}

#[gpui_kit::test]
fn the_last_unread_entry_leaves_the_keyboard_in_the_list(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    let (mut visual, _) = activity_list(cx);
    tab_to_name(&mut visual, "Unread");
    press_key(&mut visual, "enter");
    tab_to(&mut visual, ACTIVITY_CURSOR_TAG);
    let unread = rows_until_the_end(&mut visual, "down").len();
    visual.simulate_keystrokes("home");
    for left in (0..unread).rev() {
        menu_of_key(&mut visual, "menu");
        pick(&mut visual, "Mark as read");
        assert_eq!(row(&mut visual).is_empty(), left == 0, "{left} left");
    }
    tab_to_name(&mut visual, "All");
}

#[gpui_kit::test]
fn a_mouse_button_marks_the_row_and_leaves_the_keyboard(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    let (mut visual, _) = activity_list(cx);
    go_down_to(&mut visual, REPLY);
    let rows = rows_until_the_end(&mut visual, "up");
    tab_to_name(&mut visual, "Unread");
    press_mouse(
        &mut visual,
        "activity-row-demo-activity-3",
        MouseButton::Middle,
    );
    assert_eq!(focused_name(&mut visual), "Unread");
    tab_to(&mut visual, ACTIVITY_CURSOR_TAG);
    let marked = row_with_the_keyboard(&mut visual);
    assert_ne!(Some(&marked), rows.last());
    for (entry, button) in [
        ("activity-row-demo-activity-1", MouseButton::Middle),
        ("activity-row-demo-activity-2", MouseButton::Right),
    ] {
        let before = row_with_the_keyboard(&mut visual);
        press_mouse(&mut visual, entry, button);
        if button == MouseButton::Right {
            close_menu(&mut visual);
        }
        assert_ne!(row_with_the_keyboard(&mut visual), before, "{button:?}");
    }
}
