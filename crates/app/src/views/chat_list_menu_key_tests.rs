//! Shift+F10 and the Menu key open the menu that a right click opens on the row with the ring.

use std::time::Duration;

use gpui_kit::{
    Modifiers, MouseButton, ScrollDelta, ScrollWheelEvent, TestAppContext, VisualTestContext,
    point, px, size,
};

use teams_core::ChatSection;

use super::chat_list_speech_tests::{
    change, combined_list, nodes, row_with_the_keyboard, rows_until_the_end,
};
use super::sidebar::list_cursor::LIST_CURSOR_TAG;
use crate::i18n::locale_test_lock;
use crate::layout_guard::frames::{collect, menu_rows, mount};

const MENU_KEY: &str = "shift-f10";

pub(super) fn menu(visual: &mut VisualTestContext) -> Vec<String> {
    visual.run_until_parked();
    let entries = ["MenuItem", "MenuItemCheckBox", "MenuItemRadio"]
        .into_iter()
        .flat_map(|role| nodes(visual, role, ""));
    let mut names: Vec<String> = entries.map(|entry| entry["label"].to_string()).collect();
    names.sort();
    names
}

pub(super) fn menu_of_key(visual: &mut VisualTestContext, key: &str) -> Vec<String> {
    visual.simulate_keystrokes(key);
    menu(visual)
}

fn right_click_the_ring(visual: &mut VisualTestContext) -> Vec<String> {
    let ring = visual.debug_bounds(LIST_CURSOR_TAG).expect("a ring");
    visual.simulate_mouse_down(ring.center(), MouseButton::Right, Modifiers::default());
    visual.simulate_mouse_up(ring.center(), MouseButton::Right, Modifiers::default());
    menu(visual)
}

pub(super) fn close_menu(visual: &mut VisualTestContext) {
    visual.simulate_keystrokes("escape");
    visual.run_until_parked();
}

fn to_the_first_row(visual: &mut VisualTestContext) {
    rows_until_the_end(visual, "alt-pageup");
    rows_until_the_end(visual, "up");
}

/// The first row with a menu, counted from the top.
fn to_the_first_menu(visual: &mut VisualTestContext) -> Vec<String> {
    to_the_first_row(visual);
    loop {
        let entries = menu_of_key(visual, MENU_KEY);
        if !entries.is_empty() {
            close_menu(visual);
            return entries;
        }
        visual.simulate_keystrokes("down");
    }
}

pub(super) fn pick(visual: &mut VisualTestContext, entry: &str) {
    for _ in 0..30 {
        visual.simulate_keystrokes("down");
        if row_with_the_keyboard(visual).1 == entry {
            visual.simulate_keystrokes("enter");
            visual.run_until_parked();
            return;
        }
    }
    panic!("no entry {entry}");
}

/// Goes to a chat that is not the open one.
fn to_another_chat(visual: &mut VisualTestContext, open: &str) -> (String, String) {
    to_the_first_row(visual);
    for _ in 0..60 {
        visual.simulate_keystrokes("down");
        let row = row_with_the_keyboard(visual);
        let entries = menu_of_key(visual, MENU_KEY);
        if !entries.is_empty() {
            close_menu(visual);
        }
        if row.0 != open && entries.contains(&"\"Leave chat...\"".to_owned()) {
            return row;
        }
    }
    panic!("no other chat");
}

/// The rows without a menu, as the first words of their names.
fn compare_every_row(visual: &mut VisualTestContext) -> Vec<String> {
    let mut without_menu = Vec::new();
    to_the_first_row(visual);
    loop {
        let row = row_with_the_keyboard(visual);
        let by_key = menu_of_key(visual, MENU_KEY);
        if by_key.is_empty() {
            let words = row.1.split([',', '(']).next().unwrap_or_default();
            without_menu.push(words.trim().to_owned());
        } else {
            close_menu(visual);
        }
        assert_eq!(row_with_the_keyboard(visual), row);
        let by_mouse = right_click_the_ring(visual);
        assert_eq!(by_key, by_mouse, "{row:?}");
        if !by_mouse.is_empty() {
            close_menu(visual);
        }
        visual.simulate_keystrokes("down");
        if row_with_the_keyboard(visual) == row {
            return without_menu;
        }
    }
}

#[gpui_kit::test]
fn the_key_opens_the_menu_of_every_row_of_the_combined_list(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    let (mut visual, _) = combined_list(cx);
    visual.simulate_keystrokes("ctrl-2 ctrl-l");
    assert_eq!(
        compare_every_row(&mut visual),
        ["Quick views", "Teams and channels", "Hidden teams"]
    );
}

#[gpui_kit::test]
fn the_key_opens_the_menu_of_every_row_of_the_teams(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    let (mut visual, app) = combined_list(cx);
    change(&mut visual, &app, |state, cx| {
        state.set_chat_section(ChatSection::CombinedView, false, cx);
    });
    visual.simulate_keystrokes("ctrl-3 ctrl-l");
    assert_eq!(
        compare_every_row(&mut visual),
        ["Pinned", "Teams and channels", "Hidden teams"]
    );
}

#[gpui_kit::test]
fn a_menu_can_be_used_with_the_keys_and_gives_the_keyboard_back(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    let (mut visual, app) = combined_list(cx);
    visual.simulate_keystrokes("ctrl-2 ctrl-l");
    let muted = |visual: &VisualTestContext| {
        app.read_with(visual, |state, _| {
            let chats = state.sidebar.chats.iter();
            chats.filter(|chat| chat.muted).count()
        })
    };
    let (row, before) = (row_with_the_keyboard(&mut visual), muted(&visual));

    let entries = menu_of_key(&mut visual, "menu");
    assert!(entries.contains(&"\"Mute\"".to_owned()), "{entries:?}");
    close_menu(&mut visual);
    assert_eq!(row_with_the_keyboard(&mut visual), row);

    visual.simulate_keystrokes("menu");
    pick(&mut visual, "Mute");
    assert_eq!(muted(&visual), before + 1);
    assert_eq!(row_with_the_keyboard(&mut visual).0, row.0);

    let other = to_another_chat(&mut visual, &row.0);
    visual.simulate_keystrokes("menu");
    pick(&mut visual, "Hide");
    let neighbour = row_with_the_keyboard(&mut visual);
    assert_ne!(neighbour.0, other.0);
    assert!(!neighbour.1.is_empty());
    assert!(!menu_of_key(&mut visual, "menu").is_empty());
}

#[gpui_kit::test]
fn a_row_out_of_view_comes_back_before_its_menu_opens(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    let (mut visual, _) = combined_list(cx);
    visual.simulate_resize(size(px(1280.), px(500.)));
    visual.simulate_keystrokes("ctrl-2 ctrl-l");
    let expected = to_the_first_menu(&mut visual);
    let row = row_with_the_keyboard(&mut visual);

    let list = visual.debug_bounds("shell/islands/sidebar").expect("list");
    visual.simulate_event(ScrollWheelEvent {
        position: list.center(),
        delta: ScrollDelta::Pixels(point(px(0.), px(-1200.))),
        ..Default::default()
    });
    collect(&mut visual, None);
    let away = visual.debug_bounds(LIST_CURSOR_TAG).expect("a ring");
    assert!(away.bottom() < list.top(), "{away:?} {list:?}");
    assert_eq!(menu_of_key(&mut visual, MENU_KEY), expected);
    close_menu(&mut visual);
    assert_eq!(row_with_the_keyboard(&mut visual), row);
    let ring = visual.debug_bounds(LIST_CURSOR_TAG).expect("a ring");
    assert!(ring.top() >= list.top(), "{ring:?} {list:?}");
}

#[gpui_kit::test]
fn a_mouse_that_rests_over_the_menu_picks_nothing(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    let (mut visual, app) = combined_list(cx);
    visual.simulate_keystrokes("ctrl-2 ctrl-l");
    let row = row_with_the_keyboard(&mut visual);
    let ring = visual.debug_bounds(LIST_CURSOR_TAG).expect("a ring");
    let chats =
        |visual: &VisualTestContext| app.read_with(visual, |state, _| state.sidebar.chats.len());
    let before = chats(&visual);
    for below in [15., 49., 83., 117.] {
        let mouse = ring.center() + point(px(40.), px(below));
        visual.simulate_mouse_move(mouse, None, Modifiers::default());
        assert!(!menu_of_key(&mut visual, MENU_KEY).is_empty());
        assert!(
            menu_rows(&mut visual)
                .iter()
                .any(|row| row.item.contains(&mouse))
        );
        assert_eq!(row_with_the_keyboard(&mut visual).1, "", "{below}");
        visual.simulate_keystrokes("down");
        let first = row_with_the_keyboard(&mut visual).1;
        assert_eq!(first, "Mark as unread", "{below}");
        close_menu(&mut visual);
        assert_eq!(row_with_the_keyboard(&mut visual), row);
    }
    assert_eq!(chats(&visual), before);
}

#[gpui_kit::test]
fn the_next_key_goes_to_the_menu_of_a_right_click(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    let (mut visual, _) = combined_list(cx);
    visual.simulate_keystrokes("ctrl-2 ctrl-l");
    let row = row_with_the_keyboard(&mut visual);
    let ring = visual.debug_bounds(LIST_CURSOR_TAG).expect("a ring");
    let down = gpui_kit::MouseDownEvent {
        button: MouseButton::Right,
        position: ring.center(),
        ..Default::default()
    };
    let key = gpui_kit::Keystroke::parse("escape").unwrap();
    visual.update(|window, cx| {
        window.dispatch_event(gpui_kit::PlatformInput::MouseDown(down), cx);
        // After the menu opened, before anything is drawn.
        window.defer(cx, move |window, cx| {
            window.dispatch_keystroke(key, cx);
        });
    });
    assert_eq!(menu(&mut visual), Vec::<String>::new());
    assert_eq!(row_with_the_keyboard(&mut visual), row);
}

#[gpui_kit::test]
fn the_mouse_stays_where_it_is(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    let (mut visual, _) = combined_list(cx);
    let mouse = point(px(900.), px(300.));
    visual.simulate_mouse_move(mouse, None, Modifiers::default());
    visual.simulate_keystrokes("ctrl-2 ctrl-l");
    assert!(!menu_of_key(&mut visual, MENU_KEY).is_empty());
    assert_eq!(visual.update(|window, _| window.mouse_position()), mouse);
}

#[gpui_kit::test]
fn the_key_opens_nothing_while_the_keyboard_is_in_the_reply_field(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    let (mut visual, _) = combined_list(cx);
    visual.simulate_keystrokes("ctrl-2 ctrl-l");
    visual.simulate_keystrokes("escape");
    assert_eq!(menu_of_key(&mut visual, MENU_KEY), Vec::<String>::new());
}

#[gpui_kit::test]
fn a_dialog_from_the_menu_gets_the_keyboard(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    let (mut visual, _) = combined_list(cx);
    visual.simulate_keystrokes("ctrl-2 ctrl-l");
    let row = row_with_the_keyboard(&mut visual);
    visual.simulate_keystrokes("menu");
    pick(&mut visual, "Leave chat...");
    assert_eq!(nodes(&mut visual, "AlertDialog", "").len(), 1);
    visual.simulate_keystrokes("escape");
    visual.executor().advance_clock(Duration::from_secs(1));
    visual.run_until_parked();
    assert_eq!(nodes(&mut visual, "AlertDialog", "").len(), 0);
    assert_eq!(row_with_the_keyboard(&mut visual), row);
}

#[gpui_kit::test]
fn other_keys_with_f10_open_nothing(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    let (mut visual, _) = combined_list(cx);
    visual.simulate_keystrokes("ctrl-2 ctrl-l");
    for key in ["f10", "ctrl-shift-f10", "alt-f10", "shift-menu"] {
        assert_eq!(menu_of_key(&mut visual, key), Vec::<String>::new(), "{key}");
    }
}

#[gpui_kit::test]
fn the_key_works_without_a_screen_reader(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    let (handle, _) = mount(cx);
    let mut visual = VisualTestContext::from_window(handle, cx);
    // The start screen keeps the keys until it has faded.
    collect(&mut visual, None);
    visual.simulate_keystrokes("ctrl-2 ctrl-l shift-f10");
    visual.run_until_parked();
    assert!(!menu_rows(&mut visual).is_empty());
}

#[gpui_kit::test]
fn a_key_pressed_before_the_menu_is_drawn_cancels_it(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    let (mut visual, _) = combined_list(cx);
    for key in ["down", "escape"] {
        visual.simulate_keystrokes("ctrl-2 ctrl-l");
        let row = row_with_the_keyboard(&mut visual);
        visual.update(|window, cx| {
            for key in [MENU_KEY, key] {
                let key = gpui_kit::Keystroke::parse(key).unwrap();
                window.dispatch_keystroke(key, cx);
            }
        });
        assert_eq!(menu(&mut visual), Vec::<String>::new(), "{key}");
        assert_ne!(row_with_the_keyboard(&mut visual), row, "{key}");
    }
}
