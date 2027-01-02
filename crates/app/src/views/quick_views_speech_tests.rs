//! What the accessibility tree says about the mentions, drafts, saved messages and reminders.

use gpui_kit::{
    AccessibleAction, Bounds, Entity, KeyUpEvent, Keystroke, Modifiers, MouseButton, Pixels,
    ScrollDelta, ScrollWheelEvent, TestAppContext, VisualTestContext, point, px, size,
};
use serde_json::Value;
use store::ReminderRecord;

use super::agent_cards_speech_tests::live_texts;
use super::button_speech_tests::mute_controls;
use super::chat_list_speech_tests::{node, nodes, offers, press};
use crate::app_state::{AppEvent, AppState, QuickView, Selection};
use crate::i18n::locale_test_lock;
use crate::layout_guard::frames::{collect, mount};

const ANNOUNCEMENTS: &str = "demo-chat-allhands";

fn quick_view(cx: &mut TestAppContext, view: QuickView) -> (VisualTestContext, Entity<AppState>) {
    let (handle, app) = mount(cx);
    let mut visual = VisualTestContext::from_window(handle, cx);
    visual.simulate_resize(size(px(1280.), px(900.)));
    visual.update(|window, _| window.activate_a11y_for_test());
    app.update(&mut visual, |state, cx| state.open_quick_view(view, cx));
    collect(&mut visual, None);
    assert_eq!(mute_controls(&mut visual), Vec::<Value>::new());
    (visual, app)
}

fn click(visual: &mut VisualTestContext, name: &str) {
    assert!(offers(&node(visual, "Button", name), "Click"), "{name}");
    press(visual, name, AccessibleAction::Click);
}

fn names(visual: &mut VisualTestContext, start: &str) -> Vec<String> {
    let found = nodes(visual, "Button", start).into_iter();
    found
        .map(|button| button["label"].as_str().unwrap().to_owned())
        .collect()
}

fn toggled(visual: &mut VisualTestContext, name: &str) -> bool {
    node(visual, "Button", name)["toggled"] == "True"
}

/// The control with the keyboard. Nothing: the focus is where a screen reader has no words for it.
fn focused(visual: &mut VisualTestContext) -> String {
    visual.run_until_parked();
    let tree = visual
        .update(|window, _| window.debug_a11y_tree_json())
        .expect("an accessibility tree");
    let tree: Value = serde_json::from_str(&tree).unwrap();
    let at = tree["gpui_focus"].as_str().unwrap_or_default();
    let name = tree["nodes"][at]["aria"]["label"].as_str();
    name.unwrap_or_default().to_owned()
}

fn focused_after(visual: &mut VisualTestContext, keys: &str) -> String {
    for key in keys.split(' ') {
        // On a Mac, Ctrl+M is Return while the message box has the focus.
        let key = match key {
            "ctrl-m" if cfg!(target_os = "macos") => "cmd-p",
            key => key,
        };
        visual.simulate_keystrokes(key);
        let keystroke = Keystroke::parse(key).unwrap();
        visual.simulate_event(KeyUpEvent { keystroke });
    }
    focused(visual)
}

#[gpui_kit::test]
fn a_mention_is_read_and_opens_its_chat(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    let (mut visual, app) = quick_view(cx, QuickView::Mentions);
    node(&mut visual, "Heading", "Mentions: 2");
    let mention = "Lea Schneider, Dana please read the new vacation policy before Friday., \
                   All-hands announcements, 9:00 AM";
    click(&mut visual, mention);
    let opened = app.read_with(&visual, |state, _| state.selection.clone());
    assert_eq!(opened, Some(Selection::Chat(ANNOUNCEMENTS.into())));
}

#[gpui_kit::test]
fn a_view_without_rows_says_so(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    let (mut visual, _) = quick_view(cx, QuickView::Drafts);
    node(&mut visual, "Heading", "Drafts");
    let empty = "No drafts. Messages you start and do not send show up here.";
    assert!(live_texts(&mut visual).any(|text| text == empty));
}

#[gpui_kit::test]
fn a_saved_message_is_read_and_shown(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    let (mut visual, _) = quick_view(cx, QuickView::Saved);
    click(&mut visual, "Channel posts");
    assert!(toggled(&mut visual, "Channel posts"));
    let empty = "You have no saved channel messages.";
    assert!(live_texts(&mut visual).any(|text| text == empty));
    click(&mut visual, "Channel posts");

    let notes = names(
        &mut visual,
        "Release planning, Jonas Ortega, Release notes 0.2, ",
    );
    assert_eq!(notes.len(), 1);
    assert!(!toggled(&mut visual, &notes[0]));
    click(&mut visual, &notes[0]);
    assert!(toggled(&mut visual, &notes[0]));

    let unsave = names(
        &mut visual,
        "Unsave, Release planning, Jonas Ortega, Release",
    );
    click(&mut visual, &unsave[0]);
    assert!(names(&mut visual, &notes[0]).is_empty());
}

#[gpui_kit::test]
fn a_reminder_is_completed_without_the_mouse(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    let (mut visual, _) = quick_view(cx, QuickView::Reminders);
    node(&mut visual, "Heading", "Reminders: 1");
    let reminder = &nodes(&mut visual, "Button", "Jonas Ortega, ")[0];
    assert!(offers(reminder, "Click"));
    let complete = names(&mut visual, "Complete, Jonas Ortega, ");
    click(&mut visual, &complete[0]);
    assert!(nodes(&mut visual, "Button", "Jonas Ortega, ").is_empty());
    click(&mut visual, "Completed");
    let completed = names(&mut visual, "Jonas Ortega, ");
    assert!(completed[0].ends_with(", Release planning, Completed"));
}

#[gpui_kit::test]
fn the_keyboard_walks_the_saved_messages(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    let (mut visual, _) = quick_view(cx, QuickView::Saved);
    let first = focused_after(&mut visual, "ctrl-m");
    let second = focused_after(&mut visual, "down");
    assert!(!first.is_empty() && !second.is_empty() && first != second);
    assert_eq!(focused_after(&mut visual, "up"), first);
    assert_eq!(focused_after(&mut visual, "up"), first);
    let last = focused_after(&mut visual, "end");
    assert_eq!(focused_after(&mut visual, "down"), last);
    assert_eq!(focused_after(&mut visual, "home"), first);

    focused_after(&mut visual, "enter");
    assert!(toggled(&mut visual, &first));
    assert_eq!(focused_after(&mut visual, "ctrl-m"), first);

    let unsave = focused_after(&mut visual, "right");
    assert!(unsave.starts_with("Unsave, "), "{unsave}");
    assert_eq!(focused_after(&mut visual, "left"), first);
    assert_eq!(focused_after(&mut visual, "right enter"), second);
    assert!(names(&mut visual, &first).is_empty());
}

#[gpui_kit::test]
fn tab_reaches_the_filters_and_one_saved_message(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    let (mut visual, _) = quick_view(cx, QuickView::Saved);
    let first = focused_after(&mut visual, "ctrl-m");
    let second = focused_after(&mut visual, "down");
    assert!(focused_after(&mut visual, "tab").starts_with("Unsave, "));
    assert_eq!(focused_after(&mut visual, "shift-tab"), second);
    let filter = focused_after(&mut visual, "shift-tab");
    focused_after(&mut visual, "space");
    assert!(toggled(&mut visual, &filter));
    focused_after(&mut visual, "space");
    assert_eq!(focused_after(&mut visual, "down"), second);
    assert_eq!(focused_after(&mut visual, "up"), first);
}

#[gpui_kit::test]
fn the_keyboard_stays_in_the_reminders_when_one_is_completed(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    let (mut visual, _) = quick_view(cx, QuickView::Reminders);
    let reminder = focused_after(&mut visual, "ctrl-m");
    assert!(reminder.starts_with("Jonas Ortega, "), "{reminder}");
    assert_eq!(focused_after(&mut visual, "right enter"), "Reminders");
    assert!(names(&mut visual, "Jonas Ortega, ").is_empty());
}

#[gpui_kit::test]
fn enter_on_a_mention_goes_to_its_chat(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    let (mut visual, app) = quick_view(cx, QuickView::Mentions);
    let composer = focused_after(&mut visual, "ctrl-m down enter");
    assert!(!composer.is_empty());
    let opened = app.read_with(&visual, |state, _| state.selection.clone());
    // The chat is open already the second time.
    app.update(&mut visual, |state, cx| {
        state.open_quick_view(QuickView::Mentions, cx)
    });
    assert_ne!(focused_after(&mut visual, "ctrl-m"), composer);
    assert_eq!(focused_after(&mut visual, "enter"), composer);
    app.read_with(&visual, |state, _| {
        assert_eq!(state.selection, opened);
        assert_eq!(state.quick_view, None);
    });
}

/// Twenty saved messages of one chat, more than the window shows.
fn long_saved_list(cx: &mut TestAppContext) -> (VisualTestContext, Entity<AppState>) {
    let (mut visual, app) = quick_view(cx, QuickView::Saved);
    app.update(&mut visual, |state, cx| {
        let first = state.saved.items()[0].clone();
        for item in state.saved.items().to_vec() {
            state.set_saved(item, false, cx);
        }
        for number in 10..30 {
            let mut item = first.clone();
            item.conversation_id = ANNOUNCEMENTS.into();
            item.message_id = format!("n{number}");
            item.preview = format!("Note {number}");
            state.set_saved(item, true, cx);
        }
    });
    collect(&mut visual, None);
    (visual, app)
}

fn saved_notes(visual: &mut VisualTestContext, app: &Entity<AppState>) -> Vec<String> {
    let items = app.read_with(visual, |state, _| state.saved.items().to_vec());
    items.into_iter().map(|item| item.message_id).collect()
}

fn row_of(visual: &mut VisualTestContext, note: &str) -> Bounds<Pixels> {
    let tag = format!("quick-row-{ANNOUNCEMENTS}-{note}-1");
    visual
        .debug_bounds(Box::leak(tag.into_boxed_str()))
        .unwrap()
}

fn is_in_view(visual: &mut VisualTestContext, note: &str) -> bool {
    let page = visual.debug_bounds("shell/islands/main").unwrap();
    let row = row_of(visual, note);
    row.top() > page.top() + px(60.) && row.bottom() <= page.bottom()
}

fn scroll(visual: &mut VisualTestContext, down: f32) {
    let page = visual.debug_bounds("shell/islands/main").unwrap();
    visual.simulate_event(ScrollWheelEvent {
        position: page.origin + point(px(100.), px(300.)),
        delta: ScrollDelta::Pixels(point(px(0.), px(-down))),
        ..Default::default()
    });
    visual.run_until_parked();
}

#[gpui_kit::test]
fn the_list_scrolls_to_the_keyboard(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    let (mut visual, app) = long_saved_list(cx);
    let notes = saved_notes(&mut visual, &app);
    let (first, last) = (&notes[0], notes.last().unwrap());
    assert!(!is_in_view(&mut visual, last));
    focused_after(&mut visual, "ctrl-m end");
    assert!(is_in_view(&mut visual, last));
    for back in ["end", "down", "tab shift-tab", "ctrl-m"] {
        scroll(&mut visual, -2000.);
        assert!(!is_in_view(&mut visual, last), "{back}");
        focused_after(&mut visual, back);
        assert!(is_in_view(&mut visual, last), "{back}");
    }
    focused_after(&mut visual, "home");
    assert!(is_in_view(&mut visual, first));
}

#[gpui_kit::test]
fn a_click_on_the_button_of_a_half_hidden_row_hits_it(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    let (mut visual, app) = long_saved_list(cx);
    // The keyboard goes to the first message, and from there to the reply field.
    let reply_field = focused_after(&mut visual, "ctrl-m enter");
    let notes = saved_notes(&mut visual, &app);
    let bottom = visual.debug_bounds("shell/islands/main").unwrap().bottom();
    let cut_off = |note: &&String| {
        let row = row_of(&mut visual, note);
        row.top() < bottom && row.bottom() > bottom
    };
    let note = notes
        .iter()
        .find(cut_off)
        .expect("a row at the edge")
        .clone();
    let row = row_of(&mut visual, &note);
    scroll(&mut visual, f32::from(row.top() + px(40.) - bottom));
    let row = row_of(&mut visual, &note);
    let button = point(row.right() - px(20.), row.top() + px(20.));
    visual.simulate_mouse_move(button, None, Modifiers::none());
    visual.run_until_parked();
    visual.simulate_mouse_down(button, MouseButton::Left, Modifiers::none());
    visual.run_until_parked();
    visual.simulate_mouse_up(button, MouseButton::Left, Modifiers::none());
    visual.run_until_parked();
    let left = saved_notes(&mut visual, &app);
    assert_eq!(left.len(), notes.len() - 1);
    assert!(!left.contains(&note));
    assert_eq!(focused(&mut visual), reply_field);
}

#[gpui_kit::test]
fn the_keyboard_comes_back_near_a_message_that_went(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    let (mut visual, app) = long_saved_list(cx);
    focused_after(&mut visual, "ctrl-m down down");
    let next = focused_after(&mut visual, "down");
    // To a filter, and from there back to the list.
    focused_after(&mut visual, "up shift-tab");
    app.update(&mut visual, |state, cx| {
        let third = state.saved.items()[2].clone();
        state.set_saved(third, false, cx);
    });
    collect(&mut visual, None);
    assert_eq!(focused_after(&mut visual, "down"), next);
}

/// The arrow keys hide what the mouse shows, until it moves again.
#[gpui_kit::test]
fn a_click_where_no_button_shows_opens_the_row(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    let (mut visual, app) = long_saved_list(cx);
    let notes = saved_notes(&mut visual, &app);
    let row = row_of(&mut visual, &notes[2]);
    let button = point(row.right() - px(20.), row.top() + px(20.));
    visual.simulate_mouse_move(button, None, Modifiers::none());
    focused_after(&mut visual, "ctrl-m");
    visual.simulate_mouse_down(button, MouseButton::Left, Modifiers::none());
    visual.simulate_mouse_up(button, MouseButton::Left, Modifiers::none());
    visual.run_until_parked();
    assert_eq!(saved_notes(&mut visual, &app), notes);
    let opened = names(&mut visual, "All-hands announcements");
    assert!(opened.iter().any(|name| toggled(&mut visual, name)));
}

#[gpui_kit::test]
fn the_keyboard_goes_on_with_the_next_reminder(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    let (mut visual, app) = quick_view(cx, QuickView::Reminders);
    app.update(&mut visual, |state, cx| {
        let first = state.reminders.items()[0].clone();
        let copies = (0..3).map(|number| ReminderRecord {
            message_id: format!("r{number}"),
            preview: format!("Task {number}"),
            remind_at: first.remind_at + chrono::Duration::hours(number),
            ..first.clone()
        });
        state.reminders.replace(copies.collect());
        cx.emit(AppEvent::Reminders);
    });
    collect(&mut visual, None);
    click(&mut visual, "Upcoming");
    click(&mut visual, "Completed");
    let first = focused_after(&mut visual, "ctrl-m");
    assert!(first.contains("Task 0"), "{first}");
    let next = focused_after(&mut visual, "right enter");
    assert!(next.contains("Task 1"), "{next}");
}

#[gpui_kit::test]
fn the_messages_get_the_keyboard_beside_the_activity_list(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    let (mut visual, app) = quick_view(cx, QuickView::Saved);
    let keyboard_after = |visual: &mut VisualTestContext, keys| {
        focused_after(visual, keys);
        visual.update(|window, cx| window.focused(cx))
    };
    let below_saved = keyboard_after(&mut visual, "ctrl-1 ctrl-m");
    app.update(&mut visual, |state, cx| state.close_quick_view(cx));
    let without_saved = keyboard_after(&mut visual, "ctrl-m");
    assert!(below_saved.is_some() && below_saved == without_saved);
}
