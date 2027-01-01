//! The keyboard in the app bar.

use gpui_kit::{
    AccessibleAction, Entity, KeyDownEvent, KeyUpEvent, Keystroke, MouseButton, TestAppContext,
    VisualTestContext, px, size,
};

use super::calls_page_key_tests::{focused_name, press_key, press_mouse, tab_to_name};
use super::chat_list_menu_key_tests::{menu_of_key, pick};
use super::chat_list_speech_tests::{node, nodes, press};
use crate::app_state::AppState;
use crate::i18n::locale_test_lock;
use crate::layout_guard::frames::{collect, mount};
use crate::views::shell::rail_flyout::{RAIL_FLYOUT_TAG, SHOW_APPS_TAG};

fn app_bar(cx: &mut TestAppContext) -> VisualTestContext {
    let mut visual = window(cx, 1400.);
    let chat = name_of(&mut visual, "Chat");
    tab_to_name(&mut visual, &chat);
    visual
}

fn window(cx: &mut TestAppContext, width: f32) -> VisualTestContext {
    window_of(cx, width).0
}

fn window_of(cx: &mut TestAppContext, width: f32) -> (VisualTestContext, Entity<AppState>) {
    let (handle, app) = mount(cx);
    cx.update(|cx| cx.set_reduce_motion(true));
    let mut visual = VisualTestContext::from_window(handle, cx);
    visual.simulate_resize(size(px(width), px(900.)));
    visual.update(|window, _| {
        window.activate_window();
        window.activate_a11y_for_test();
    });
    collect(&mut visual, None);
    (visual, app)
}

/// The name with the count of unread messages.
fn name_of(visual: &mut VisualTestContext, entry: &str) -> String {
    let tabs = nodes(visual, "Tab", entry);
    let of_the_bar = tabs.iter().find(|tab| !tab["position_in_set"].is_null());
    let name = of_the_bar.expect(entry)["label"].as_str();
    name.unwrap().to_owned()
}

fn names_of_key(visual: &mut VisualTestContext, key: &str) -> Vec<String> {
    let mut names = vec![focused_name(visual)];
    loop {
        visual.simulate_keystrokes(key);
        let name = focused_name(visual);
        if names.last() == Some(&name) {
            return names;
        }
        names.push(name);
    }
}

fn entries(names: &[String]) -> Vec<&str> {
    let entry = |name: &'_ String| name.split(',').next().unwrap().len();
    names.iter().map(|name| &name[..entry(name)]).collect()
}

#[gpui_kit::test]
fn the_arrow_keys_go_through_the_app_bar(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    let mut visual = app_bar(cx);
    let down = names_of_key(&mut visual, "down");
    assert_eq!(
        entries(&down),
        ["Chat", "Teams", "Task Board", "Calendar", "Calls", "Agents"]
    );
    visual.simulate_keystrokes("home");
    assert!(focused_name(&mut visual).starts_with("Activity"));
    visual.simulate_keystrokes("end");
    assert!(focused_name(&mut visual).starts_with("Agents"));
    assert_eq!(names_of_key(&mut visual, "up").len(), 7);
}

#[gpui_kit::test]
fn the_app_bar_is_one_stop_of_the_tab_key(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    let mut visual = app_bar(cx);
    visual.simulate_keystrokes("down down down");
    assert!(focused_name(&mut visual).starts_with("Calendar"));
    visual.simulate_keystrokes("tab");
    assert_eq!(focused_name(&mut visual), "More apps");
    visual.simulate_keystrokes("tab");
    assert_eq!(focused_name(&mut visual), "More options");
    visual.simulate_keystrokes("shift-tab shift-tab");
    assert!(
        focused_name(&mut visual).starts_with("Chat"),
        "the open one"
    );
}

#[gpui_kit::test]
fn enter_opens_the_entry(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    let mut visual = app_bar(cx);
    for (keys, entry) in [
        ("up", "Activity"),
        ("down down", "Teams"),
        ("down down", "Calendar"),
        ("down", "Calls"),
        ("down", "Agents"),
        ("home down", "Chat"),
    ] {
        visual.simulate_keystrokes(keys);
        press_key(&mut visual, "enter");
        let name = name_of(&mut visual, entry);
        // Some pages take the keyboard.
        tab_to_name(&mut visual, &name);
        assert_eq!(node(&mut visual, "Tab", &name)["selected"], true);
    }
}

#[gpui_kit::test]
fn the_menu_key_moves_an_entry(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    let mut visual = app_bar(cx);
    assert_eq!(menu_of_key(&mut visual, "menu").len(), 2);
    pick(&mut visual, "Move up");
    assert!(focused_name(&mut visual).starts_with("Chat"));
    let down = names_of_key(&mut visual, "down");
    assert_eq!(entries(&down)[..2], ["Chat", "Activity"]);
    assert_eq!(down.len(), 7);
}

/// The keys that come while Enter is held, and its release.
fn hold_enter(visual: &mut VisualTestContext) {
    let keystroke = Keystroke::parse("enter").unwrap();
    visual.simulate_event(KeyDownEvent {
        keystroke: keystroke.clone(),
        is_held: true,
        prefer_character_input: false,
    });
    visual.simulate_event(KeyUpEvent { keystroke });
    visual.run_until_parked();
}

#[gpui_kit::test]
fn a_held_enter_in_the_menu_does_not_open_the_entry(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    let mut visual = app_bar(cx);
    visual.simulate_keystrokes("down down down");
    let calendar = name_of(&mut visual, "Calendar");
    menu_of_key(&mut visual, "menu");
    pick(&mut visual, "Move up");
    hold_enter(&mut visual);
    assert_eq!(focused_name(&mut visual), calendar);
    assert_eq!(node(&mut visual, "Tab", &calendar)["selected"], false);
    press_key(&mut visual, "enter");
    assert_eq!(node(&mut visual, "Tab", &calendar)["selected"], true);
}

fn is_open(visual: &mut VisualTestContext) -> bool {
    visual.run_until_parked();
    visual.debug_bounds(RAIL_FLYOUT_TAG).is_some()
}

/// The window of a small screen, where "Show apps" opens the bar.
fn folded_bar(cx: &mut TestAppContext) -> VisualTestContext {
    let mut visual = window(cx, 700.);
    tab_to_name(&mut visual, "Show apps");
    press_key(&mut visual, "space");
    assert!(is_open(&mut visual));
    assert!(focused_name(&mut visual).starts_with("Chat"));
    visual
}

#[gpui_kit::test]
fn the_folded_app_bar_gives_the_keyboard_back(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    let mut visual = folded_bar(cx);
    for (keys, last) in [("escape", "escape"), ("end", "enter"), ("home", "space")] {
        visual.simulate_keystrokes(keys);
        press_key(&mut visual, last);
        assert!(!is_open(&mut visual), "{keys}");
        assert_eq!(focused_name(&mut visual), "Show apps", "{keys}");
        press_key(&mut visual, "enter");
    }
    // The entry that is open already.
    press_key(&mut visual, "enter");
    assert!(!is_open(&mut visual));
    assert_eq!(focused_name(&mut visual), "Show apps");
}

#[gpui_kit::test]
fn the_folded_app_bar_closes_when_the_keyboard_leaves_it(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    let mut visual = folded_bar(cx);
    assert_eq!(menu_of_key(&mut visual, "shift-f10").len(), 2);
    pick(&mut visual, "Move down");
    assert!(is_open(&mut visual), "its menu is a part of it");
    visual.simulate_keystrokes("shift-tab");
    let next = focused_name(&mut visual);
    assert!(!is_open(&mut visual));
    assert_eq!(focused_name(&mut visual), next);
    assert!(!next.is_empty() && next != "Show apps", "{next}");
}

#[gpui_kit::test]
fn a_screen_reader_moves_the_keyboard_to_the_folded_app_bar_and_back(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    let mut visual = window(cx, 700.);
    tab_to_name(&mut visual, "Type a message");
    press(&mut visual, "Show apps", AccessibleAction::Click);
    assert!(focused_name(&mut visual).starts_with("Chat"));
    press_mouse(&mut visual, "rail/chat", MouseButton::Left);
    assert!(!is_open(&mut visual));
    assert_eq!(focused_name(&mut visual), "Type a message");
}

#[gpui_kit::test]
fn the_mouse_opens_the_folded_app_bar_and_leaves_the_keyboard(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    let (handle, _) = mount(cx);
    let mut visual = VisualTestContext::from_window(handle, cx);
    visual.simulate_resize(size(px(700.), px(900.)));
    collect(&mut visual, None);
    let focused = |visual: &mut VisualTestContext| visual.update(|window, cx| window.focused(cx));
    let before = focused(&mut visual);
    assert!(before.is_some());
    press_mouse(&mut visual, SHOW_APPS_TAG, MouseButton::Left);
    assert!(is_open(&mut visual));
    assert!(focused(&mut visual) == before);
}

#[gpui_kit::test]
fn escape_closes_only_the_folded_app_bar(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    let (mut visual, app) = window_of(cx, 700.);
    app.update(&mut visual, |state, cx| state.open_contacts(cx));
    tab_to_name(&mut visual, "Show apps");
    press_key(&mut visual, "enter");
    press_key(&mut visual, "escape");
    assert!(!is_open(&mut visual));
    assert!(app.read_with(&visual, |state, _| state.contacts.open));
}

#[gpui_kit::test]
fn the_arrow_keys_go_on_from_a_clicked_entry(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    let mut visual = app_bar(cx);
    press_mouse(&mut visual, "rail/calls", MouseButton::Left);
    visual.simulate_keystrokes("down");
    assert!(focused_name(&mut visual).starts_with("Agents"));
}

#[gpui_kit::test]
fn a_click_on_an_entry_leaves_the_keyboard_in_the_message_box(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    let mut visual = window(cx, 1400.);
    tab_to_name(&mut visual, "Type a message");
    press_mouse(&mut visual, "rail/activity", MouseButton::Left);
    let activity = name_of(&mut visual, "Activity");
    assert_eq!(node(&mut visual, "Tab", &activity)["selected"], true);
    assert_eq!(focused_name(&mut visual), "Type a message");
}
