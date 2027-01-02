//! The keyboard and the screen reader in the share panel of a call.

use calling::{CallCommand, CallUpdate, ShareKind, SharePicker, ShareSource};
use gpui_kit::{
    AccessibleAction, KeyDownEvent, KeyUpEvent, Keystroke, MouseButton, TestAppContext, px, size,
};
use serde_json::Value;

use super::call_speech_tests::CallWindow;
use super::calls_page_key_tests::{focused_name, press_key, press_mouse, tab_to_name};
use super::chat_list_speech_tests::{node, nodes, press};
use super::share_panel::{SHARE_PANEL_TAG, card_tag};
use crate::i18n::locale_test_lock;
use crate::layout_guard::frames::gallery_call;

fn source(id: u64, kind: ShareKind, title: &str) -> ShareSource {
    ShareSource {
        id,
        kind,
        title: title.into(),
        camera: None,
    }
}

/// A call with the panel open over it: one screen and this many windows.
fn open_panel(cx: &mut TestAppContext, windows: u64) -> CallWindow {
    let mut call = gallery_call();
    call.model.apply(CallUpdate::SharePicker(SharePicker::List));
    let screen = source(1, ShareKind::Screen, "");
    let windows = (2..2 + windows).map(|id| source(id, ShareKind::Window, &format!("Window {id}")));
    let sources = std::iter::once(screen).chain(windows).collect();
    call.model.apply(CallUpdate::ShareSources(sources));
    let mut window = CallWindow::open(cx, call, 1280.);
    tab_to_name(&mut window.visual, "Share");
    press_key(&mut window.visual, "enter");
    node(&mut window.visual, "Dialog", "Share");
    window
}

fn picked(window: &mut CallWindow) -> String {
    let cards = nodes(&mut window.visual, "RadioButton", "");
    let sources = cards.into_iter().filter(|card| {
        let name = card["label"].as_str().unwrap_or_default();
        name.starts_with("Screen") || name.starts_with("Window")
    });
    let picked: Vec<_> = sources.filter(|card| card["toggled"] == "True").collect();
    assert_eq!(picked.len(), 1, "{picked:?}");
    picked[0]["label"].as_str().unwrap().to_owned()
}

fn shared(window: &mut CallWindow) -> Option<u64> {
    let sent = window.commands().into_iter();
    sent.rev().find_map(|command| match command {
        CallCommand::StartShare(source) => Some(source.id),
        _ => None,
    })
}

fn tab_to_start_of(window: &mut CallWindow, name: &str) {
    for _ in 0..30 {
        window.visual.simulate_keystrokes("tab");
        if focused_name(&mut window.visual).starts_with(name) {
            return;
        }
    }
    panic!("Tab does not reach {name}");
}

fn hold(window: &mut CallWindow, key: &str) {
    let event = KeyDownEvent {
        keystroke: Keystroke::parse(key).unwrap(),
        is_held: true,
        prefer_character_input: false,
    };
    window.visual.simulate_event(event);
}

fn is_open(window: &mut CallWindow) -> bool {
    !nodes(&mut window.visual, "Dialog", "Share").is_empty()
}

#[gpui_kit::test]
fn tab_goes_round_the_controls_of_the_share_panel(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    let mut window = open_panel(cx, 2);
    let stops = Vec::from_iter((0..30).map(|_| {
        window.visual.simulate_keystrokes("tab");
        focused_name(&mut window.visual)
    }));
    let expected = [
        "Entire screen",
        "Windows",
        "Grid view",
        "List view",
        "More",
        "Content from camera",
        "Minimize preview",
        "Include computer sound",
        "Optimize for playing video",
        "Content only",
        "Standout",
        "Side-by-side",
        "Reporter",
        // The button, then the panel itself with the arrow keys.
        "Share",
        "Share",
    ];
    for (stop, expected) in stops.iter().zip(expected.iter().cycle()) {
        assert!(stop.starts_with(expected), "{stop} is no {expected}");
    }
}

#[gpui_kit::test]
fn the_arrow_keys_pick_only_while_no_control_has_the_keyboard(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    let mut window = open_panel(cx, 2);
    assert_eq!(picked(&mut window), "Screen 1");
    press_key(&mut window.visual, "down");
    assert_eq!(picked(&mut window), "Window 2");
    for name in ["Windows", "List view", "Include computer sound"] {
        tab_to_start_of(&mut window, name);
        press_key(&mut window.visual, "right");
        assert_eq!(picked(&mut window), "Window 2", "{name}");
    }
}

/// Enter on a control presses it and shares nothing.
#[gpui_kit::test]
fn enter_works_the_controls_of_the_share_panel(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    let mut window = open_panel(cx, 2);
    window.commands();
    tab_to_start_of(&mut window, "Windows");
    press_key(&mut window.visual, "enter");
    assert!(nodes(&mut window.visual, "RadioButton", "Window 2").is_empty());
    press_key(&mut window.visual, "enter");
    node(&mut window.visual, "RadioButton", "Window 2");

    tab_to_name(&mut window.visual, "Include computer sound");
    let sound = |window: &mut CallWindow| {
        node(&mut window.visual, "Switch", "Include computer sound")["toggled"].clone()
    };
    let before = sound(&mut window);
    press_key(&mut window.visual, "space");
    assert_ne!(sound(&mut window), before);

    tab_to_name(&mut window.visual, "Minimize preview");
    press_key(&mut window.visual, "enter");
    assert_eq!(focused_name(&mut window.visual), "Expand preview");
    assert_eq!(shared(&mut window), None);
    assert!(is_open(&mut window));
}

fn card_is_in_view(window: &mut CallWindow, id: u64) -> bool {
    window.visual.run_until_parked();
    let tag: &'static str = Box::leak(card_tag((ShareKind::Window, id)).into_boxed_str());
    let card = window.visual.debug_bounds(tag).unwrap();
    let panel = window.visual.debug_bounds(SHARE_PANEL_TAG).unwrap();
    card.top() >= panel.top() && card.bottom() <= panel.bottom()
}

#[gpui_kit::test]
fn the_picked_window_comes_into_view(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    let mut window = open_panel(cx, 20);
    window.visual.simulate_resize(size(px(1280.), px(600.)));
    for _ in 0..10 {
        press_key(&mut window.visual, "down");
    }
    assert_eq!(picked(&mut window), "Window 20");
    assert!(card_is_in_view(&mut window, 20));

    tab_to_start_of(&mut window, "Entire screen");
    assert!(!card_is_in_view(&mut window, 20));
    press_key(&mut window.visual, "shift-tab");
    assert!(card_is_in_view(&mut window, 20), "back on the sources");
}

/// What a screen reader reads while the panel itself has the keyboard.
fn read_as_current(window: &mut CallWindow) -> String {
    let tree = window
        .visual
        .update(|window, _| window.debug_a11y_tree_json());
    let tree: Value = serde_json::from_str(&tree.unwrap()).unwrap();
    let id = tree["active_descendant_focus"].as_str().unwrap_or_default();
    let label = tree["nodes"][id]["aria"]["label"].as_str();
    label.unwrap_or_default().to_owned()
}

/// Enter shares the picked window also while it is folded away, so its place has to be known.
#[gpui_kit::test]
fn a_folded_list_says_that_it_holds_the_picked_window(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    let mut window = open_panel(cx, 2);
    press_key(&mut window.visual, "down");
    tab_to_start_of(&mut window, "Windows");
    press_key(&mut window.visual, "enter");
    assert_eq!(
        read_as_current(&mut window),
        "",
        "the header has the keyboard"
    );

    press_key(&mut window.visual, "shift-tab");
    press_key(&mut window.visual, "shift-tab");
    assert!(read_as_current(&mut window).starts_with("Windows"));
}

#[gpui_kit::test]
fn a_screen_reader_picks_a_window_and_folds_the_list(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    let mut window = open_panel(cx, 2);
    press(&mut window.visual, "Window 3", AccessibleAction::Click);
    assert_eq!(picked(&mut window), "Window 3");
    assert_eq!(shared(&mut window), None);
    // On Windows the header has the same name as its group, the system says that it is open.
    if cfg!(not(target_os = "windows")) {
        press(
            &mut window.visual,
            "Windows, Expanded",
            AccessibleAction::Collapse,
        );
        assert!(nodes(&mut window.visual, "RadioButton", "Window 3").is_empty());
    }
}

#[gpui_kit::test]
fn the_keyboard_goes_back_to_the_share_button(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    let mut window = open_panel(cx, 2);
    press_key(&mut window.visual, "down");
    press_key(&mut window.visual, "escape");
    assert!(!is_open(&mut window));
    assert_eq!(focused_name(&mut window.visual), "Share");
    press_key(&mut window.visual, "enter");
    assert!(is_open(&mut window));
}

/// The panel has the keyboard back after a question, and Enter shares what was picked.
#[gpui_kit::test]
fn the_share_panel_goes_on_after_a_question(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    let mut window = open_panel(cx, 2);
    press_key(&mut window.visual, "down");
    window.change(|call| call.model.consent_required = true);
    press_key(&mut window.visual, "enter");
    assert_eq!(shared(&mut window), None);
    window.change(|call| call.model.consent_required = false);
    hold(&mut window, "enter");
    assert_eq!(shared(&mut window), None, "a held key");
    press_key(&mut window.visual, "enter");
    assert_eq!(shared(&mut window), Some(2));
}

/// After a click the arrow keys go on from the clicked window.
#[gpui_kit::test]
fn a_click_on_a_window_leaves_the_keys_to_the_list(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    let mut window = open_panel(cx, 3);
    tab_to_name(&mut window.visual, "Include computer sound");
    let tag: &'static str = Box::leak(card_tag((ShareKind::Window, 2)).into_boxed_str());
    press_mouse(&mut window.visual, tag, MouseButton::Left);
    press_key(&mut window.visual, "right");
    assert_eq!(picked(&mut window), "Window 3");
}

/// Enter that is pressed once more must not share what the user wasn't at.
#[gpui_kit::test]
fn the_keyboard_goes_back_to_a_control_of_the_panel_after_a_question(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    let mut window = open_panel(cx, 2);
    tab_to_name(&mut window.visual, "Include computer sound");
    window.change(|call| call.model.consent_required = true);
    tab_to_name(&mut window.visual, "OK");
    window.change(|call| call.model.consent_required = false);
    assert_eq!(focused_name(&mut window.visual), "Include computer sound");
}

/// Ctrl+Space talks. With Ctrl let go first, the rest is a held Space.
#[gpui_kit::test]
fn push_to_talk_shares_nothing(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    let mut window = open_panel(cx, 2);
    tab_to_start_of(&mut window, "Reporter");
    window.visual.simulate_keystrokes("tab");
    assert_eq!(focused_name(&mut window.visual), "Share");
    hold(&mut window, "space");
    let keystroke = Keystroke::parse("space").unwrap();
    window.visual.simulate_event(KeyUpEvent { keystroke });
    assert_eq!(shared(&mut window), None);
    press_key(&mut window.visual, "space");
    assert_eq!(shared(&mut window), Some(1));
}

#[gpui_kit::test]
fn a_held_enter_does_not_take_over_a_presentation(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    let mut window = open_panel(cx, 2);
    let presents = CallUpdate::ScreenShare(Some("8:orgid:guard-1".to_owned()));
    window.change(|call| call.model.apply(presents));
    window.visual.simulate_keystrokes("enter");
    for _ in 0..3 {
        hold(&mut window, "enter");
    }
    assert_eq!(shared(&mut window), None);
    press(&mut window.visual, "Cancel", AccessibleAction::Click);
    assert_eq!(focused_name(&mut window.visual), "Share");
    press_key(&mut window.visual, "enter");
    assert!(is_open(&mut window));
}

#[gpui_kit::test]
fn the_keyboard_goes_back_to_the_toolbar_after_a_refused_share(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    let mut window = open_panel(cx, 2);
    let presents = CallUpdate::ScreenShare(Some("8:orgid:guard-1".to_owned()));
    window.change(|call| call.model.apply(presents));
    tab_to_name(&mut window.visual, "Share");
    press_key(&mut window.visual, "enter");
    press(&mut window.visual, "Cancel", AccessibleAction::Click);
    assert_eq!(shared(&mut window), None);
    assert!(!is_open(&mut window));
    assert_eq!(focused_name(&mut window.visual), "Share");
    press_key(&mut window.visual, "enter");
    assert!(is_open(&mut window));
}
