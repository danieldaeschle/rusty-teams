//! The keyboard on the calls page: Tab goes to the lists, the arrow keys through their rows.

use gpui_kit::{
    AccessibleAction, Entity, Modifiers, MouseButton, ScrollDelta, ScrollWheelEvent,
    TestAppContext, VisualTestContext, point, px, size,
};

use super::calls_page::{
    CALLS_HISTORY_SEARCH_TAG, CALLS_HISTORY_TAG, HISTORY_CURSOR_TAG, SPEED_DIAL_CURSOR_TAG,
    history_filter_selector,
};
use super::calls_page_speech_tests::calls_page;
use super::chat_list_menu_key_tests::{close_menu, menu_of_key, pick};
use super::chat_list_speech_tests::{change, press, row_with_the_keyboard, rows_until_the_end};
use crate::app_state::AppState;
use crate::call::HistoryFilter;
use crate::demo::{JONAS_ID, MARA_ID};
use crate::i18n::locale_test_lock;
use crate::views::shortcuts::OpenChatsTab;

const MENU_KEY: &str = "shift-f10";
const MANY_CALLS: usize = 42;
/// The padding of the list, and the note about older calls after the last one.
const ROOM_ABOVE: f32 = 8.;
const ROOM_BELOW: f32 = 8. + 56.;
const SEARCH: &str = "Filter by name or number";

/// Presses Tab until a row of the list with this ring has the keyboard.
pub(super) fn tab_to(visual: &mut VisualTestContext, ring: &'static str) {
    for _ in 0..60 {
        visual.simulate_keystrokes("tab");
        visual.run_until_parked();
        if visual.debug_bounds(ring).is_some() {
            return;
        }
    }
    panic!("Tab does not reach {ring}");
}

fn history(cx: &mut TestAppContext, width: f32) -> (VisualTestContext, Entity<AppState>) {
    let (mut visual, app) = calls_page(cx, width);
    tab_to(&mut visual, HISTORY_CURSOR_TAG);
    (visual, app)
}

fn calls(visual: &VisualTestContext, app: &Entity<AppState>) -> Vec<String> {
    app.read_with(visual, |state, _| {
        let calls = state.calls_list.calls();
        calls.map(|(row, ..)| row.title.clone()).collect()
    })
}

pub(super) fn names(rows: &[(String, String)]) -> Vec<String> {
    let names = rows.iter().map(|(_, name)| name.clone());
    names.collect()
}

/// The search lies right above the rows.
fn ring_is_in_view(visual: &mut VisualTestContext) {
    let ring = visual.debug_bounds(HISTORY_CURSOR_TAG).expect("a ring");
    let search = visual.debug_bounds(CALLS_HISTORY_SEARCH_TAG).unwrap();
    let list = visual.debug_bounds(CALLS_HISTORY_TAG).unwrap();
    assert!(
        ring.top() >= search.bottom() && ring.bottom() <= list.bottom(),
        "{ring:?} {search:?} {list:?}"
    );
}

/// Repeats the calls of the demo, after which the older ones are gone.
fn long_history(visual: &mut VisualTestContext, app: &Entity<AppState>) {
    change(visual, app, |state, cx| {
        let calls = state.call_history.clone();
        let copies = calls.iter().cycle().take(MANY_CALLS).enumerate();
        state.call_history = copies
            .map(|(index, call)| {
                let mut call = call.clone();
                call.call_id = format!("copy-{index}");
                call
            })
            .collect();
        state.calls_list.set_ends_early(true);
        state.rebuild_calls_list(cx);
    });
}

fn turn_the_wheel(visual: &mut VisualTestContext, by: f32) {
    let list = visual.debug_bounds(CALLS_HISTORY_TAG).unwrap();
    visual.simulate_event(ScrollWheelEvent {
        position: list.center(),
        delta: ScrollDelta::Pixels(point(px(0.), px(by))),
        ..Default::default()
    });
    visual.run_until_parked();
}

pub(super) fn tab_to_name(visual: &mut VisualTestContext, name: &str) {
    let mut tabs = 0;
    while focused_name(visual) != name {
        visual.simulate_keystrokes("tab");
        tabs += 1;
        assert!(tabs < 60, "Tab does not reach {name}");
    }
}

/// How far the ring is from the search above the rows, and from the end of the list.
fn room_around_the_ring(visual: &mut VisualTestContext) -> (f32, f32) {
    let ring = visual.debug_bounds(HISTORY_CURSOR_TAG).expect("a ring");
    let search = visual.debug_bounds(CALLS_HISTORY_SEARCH_TAG).unwrap();
    let list = visual.debug_bounds(CALLS_HISTORY_TAG).unwrap();
    (
        f32::from(ring.top() - search.bottom()),
        f32::from(list.bottom() - ring.bottom()),
    )
}

pub(super) fn press_mouse(visual: &mut VisualTestContext, tag: &'static str, button: MouseButton) {
    let at = visual.debug_bounds(tag).expect(tag).center();
    visual.simulate_mouse_down(at, button, Modifiers::default());
    visual.simulate_mouse_up(at, button, Modifiers::default());
    visual.run_until_parked();
}

fn click(visual: &mut VisualTestContext, tag: &'static str) {
    let control = visual.debug_bounds(tag).expect(tag);
    visual.simulate_click(control.center(), Modifiers::default());
    visual.run_until_parked();
}

#[gpui_kit::test]
fn the_arrow_keys_go_through_every_call(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    let (mut visual, app) = history(cx, 1400.);
    long_history(&mut visual, &app);
    visual.simulate_resize(size(px(1400.), px(420.)));
    visual.run_until_parked();
    let calls = calls(&visual, &app);
    assert_eq!(calls.len(), MANY_CALLS);
    for (key, back) in [("down", "up"), ("end", "home")] {
        let rows = names(&rows_until_the_end(&mut visual, key));
        ring_is_in_view(&mut visual);
        assert!(room_around_the_ring(&mut visual).1 >= ROOM_BELOW);
        assert!(rows.last().unwrap().starts_with(calls.last().unwrap()));
        if key == "down" {
            assert_eq!(rows.len(), calls.len());
            for (row, call) in rows.iter().zip(&calls) {
                assert!(row.starts_with(call), "{row} {call}");
            }
        }
        rows_until_the_end(&mut visual, back);
        assert!(row_with_the_keyboard(&mut visual).1.starts_with(&calls[0]));
        assert!(room_around_the_ring(&mut visual).0 >= ROOM_ABOVE);
    }
}

#[gpui_kit::test]
fn a_taller_window_has_no_empty_rows(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    let (mut visual, app) = history(cx, 1400.);
    long_history(&mut visual, &app);
    visual.simulate_resize(size(px(1400.), px(420.)));
    visual.simulate_keystrokes("end");
    visual.run_until_parked();
    visual.simulate_resize(size(px(1400.), px(1400.)));
    let rows = (0..MANY_CALLS).map(|index| format!("call-copy-{index}"));
    let drawn = rows.filter_map(|tag| visual.debug_bounds(tag.leak()));
    let highest = drawn.map(|row| row.top()).min().expect("a row");
    let search = visual.debug_bounds(CALLS_HISTORY_SEARCH_TAG).unwrap();
    assert!(highest <= search.bottom() + px(ROOM_ABOVE), "{highest:?}");
}

#[gpui_kit::test]
fn enter_shows_the_details_and_back_returns_to_the_call(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    for width in [1400., 1000.] {
        let (mut visual, _) = history(cx, width);
        visual.simulate_keystrokes("down down");
        let call = row_with_the_keyboard(&mut visual);
        visual.simulate_keystrokes("enter");
        visual.run_until_parked();
        assert!(
            visual
                .debug_bounds("shell/islands/main/calls-details")
                .is_some()
        );
        assert_eq!(row_with_the_keyboard(&mut visual), call);
        tab_to_name(&mut visual, "Back");
        press_enter(&mut visual);
        assert!(
            visual
                .debug_bounds("shell/islands/main/calls-details")
                .is_none()
        );
        assert_eq!(row_with_the_keyboard(&mut visual), call, "{width}");
    }
}

/// The name of the control with the focus.
pub(super) fn focused_name(visual: &mut VisualTestContext) -> String {
    visual.run_until_parked();
    let tree = visual.update(|window, _| window.debug_a11y_tree_json());
    let tree: serde_json::Value = serde_json::from_str(&tree.unwrap()).unwrap();
    let focus = tree["gpui_focus"].as_str().unwrap_or_default();
    let name = tree["nodes"][focus]["aria"]["label"].as_str();
    name.unwrap_or_default().to_owned()
}

fn press_enter(visual: &mut VisualTestContext) {
    press_key(visual, "enter");
}

/// A focused control is pressed when the key comes up.
pub(super) fn press_key(visual: &mut VisualTestContext, key: &str) {
    visual.simulate_keystrokes(key);
    let keystroke = gpui_kit::Keystroke::parse(key).unwrap();
    visual.simulate_event(gpui_kit::KeyUpEvent { keystroke });
    visual.run_until_parked();
}

#[gpui_kit::test]
fn a_call_is_deleted_with_its_menu_and_the_next_one_gets_the_keyboard(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    let (mut visual, app) = history(cx, 1400.);
    let before = calls(&visual, &app);
    visual.simulate_keystrokes("down");
    let entries = menu_of_key(&mut visual, MENU_KEY);
    assert!(entries.contains(&"\"Delete\"".to_owned()), "{entries:?}");
    close_menu(&mut visual);
    visual.simulate_keystrokes("menu");
    pick(&mut visual, "Delete");
    let after = calls(&visual, &app);
    assert_eq!(after.len(), before.len() - 1);
    let row = row_with_the_keyboard(&mut visual).1;
    assert!(row.starts_with(&before[2]), "{row} {before:?}");
}

#[gpui_kit::test]
fn the_filters_can_be_used_without_a_mouse(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    let (mut visual, app) = history(cx, 1400.);
    visual.simulate_keystrokes("end");
    tab_to_name(&mut visual, HistoryFilter::Missed.label());
    press_enter(&mut visual);
    let filter =
        |visual: &VisualTestContext| app.read_with(visual, |state, _| state.calls_list.filter());
    assert_eq!(filter(&visual), HistoryFilter::Missed);
    tab_to(&mut visual, HISTORY_CURSOR_TAG);
    let row = row_with_the_keyboard(&mut visual).1;
    assert!(row.starts_with(&calls(&visual, &app)[0]), "{row}");
}

#[gpui_kit::test]
fn the_speed_dial_has_the_same_keys(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    let (mut visual, app) = calls_page(cx, 1400.);
    change(&mut visual, &app, |state, cx| {
        state.add_to_speed_dial(JONAS_ID, "Jonas Ortega", cx)
    });
    let dial = |visual: &VisualTestContext| {
        app.read_with(visual, |state, _| {
            let people = state.speed_dial.iter();
            people
                .map(|entry| entry.user_id.clone())
                .collect::<Vec<_>>()
        })
    };
    assert_eq!(dial(&visual), [MARA_ID, JONAS_ID]);
    tab_to(&mut visual, SPEED_DIAL_CURSOR_TAG);
    let rows = names(&rows_until_the_end(&mut visual, "down"));
    assert_eq!(rows.len(), 2, "{rows:?}");
    assert!(rows[1].contains("Jonas Ortega"), "{rows:?}");
    visual.simulate_keystrokes("menu");
    pick(&mut visual, "Remove from speed dial");
    assert_eq!(dial(&visual), [MARA_ID]);
    assert_eq!(row_with_the_keyboard(&mut visual).1, rows[0]);
    visual.simulate_keystrokes("menu");
    pick(&mut visual, "Remove from speed dial");
    assert!(dial(&visual).is_empty());
    visual.simulate_keystrokes("tab");
    assert_eq!(focused_name(&mut visual), "Add");
}

#[gpui_kit::test]
fn a_row_that_the_wheel_moved_away_keeps_the_keyboard(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    let (mut visual, app) = history(cx, 1400.);
    long_history(&mut visual, &app);
    visual.simulate_keystrokes("down");
    let row = row_with_the_keyboard(&mut visual);
    turn_the_wheel(&mut visual, -1500.);
    assert_eq!(row_with_the_keyboard(&mut visual), row);
    visual.simulate_keystrokes("shift-tab tab");
    visual.run_until_parked();
    assert_eq!(row_with_the_keyboard(&mut visual), row);
    ring_is_in_view(&mut visual);
}

#[gpui_kit::test]
fn the_keyboard_starts_at_the_first_call_that_is_shown(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    let (mut visual, app) = history(cx, 1400.);
    let first = row_with_the_keyboard(&mut visual);
    visual.simulate_keystrokes("end shift-tab");
    assert_eq!(focused_name(&mut visual), SEARCH);
    visual.simulate_input("lindqvist");
    visual.run_until_parked();
    assert!(calls(&visual, &app).len() > 1);
    visual.simulate_keystrokes("tab");
    assert_eq!(row_with_the_keyboard(&mut visual), first);
    visual.simulate_keystrokes("shift-tab");
    visual.simulate_input("nobody");
    visual.run_until_parked();
    assert!(calls(&visual, &app).is_empty());
    visual.simulate_keystrokes("tab");
    assert_eq!(focused_name(&mut visual), "Add to speed dial");
}

#[gpui_kit::test]
fn a_click_on_a_filter_leaves_the_keyboard_in_the_search(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    let (mut visual, app) = calls_page(cx, 1400.);
    tab_to_name(&mut visual, SEARCH);
    click(&mut visual, history_filter_selector(1).leak());
    let filter = app.read_with(&visual, |state, _| state.calls_list.filter());
    assert_eq!(filter, HistoryFilter::Missed);
    assert_eq!(focused_name(&mut visual), SEARCH);
}

#[gpui_kit::test]
fn details_in_place_of_the_speed_dial_give_the_keyboard_to_the_call(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    let (mut visual, app) = calls_page(cx, 1400.);
    let third_call = calls(&visual, &app)[2].clone();
    for from_the_form in [false, true] {
        if from_the_form {
            tab_to_name(&mut visual, "Back");
            press_enter(&mut visual);
            tab_to_name(&mut visual, "Add to speed dial");
            press_enter(&mut visual);
        } else {
            tab_to(&mut visual, SPEED_DIAL_CURSOR_TAG);
        }
        click(&mut visual, "call-demo-call-3");
        let row = row_with_the_keyboard(&mut visual).1;
        assert!(row.starts_with(&third_call), "{row}");
    }
}

#[gpui_kit::test]
fn the_form_of_the_speed_dial_gives_the_keyboard_back(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    let (mut visual, _) = calls_page(cx, 1400.);
    tab_to_name(&mut visual, "Add to speed dial");
    press_enter(&mut visual);
    tab_to_name(&mut visual, "Cancel");
    press_enter(&mut visual);
    let row = row_with_the_keyboard(&mut visual).1;
    assert!(row.contains("Mara Lindqvist"), "{row}");
}

#[gpui_kit::test]
fn a_click_leaves_the_keyboard_in_the_search(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    let (mut visual, app) = calls_page(cx, 1400.);
    tab_to_name(&mut visual, SEARCH);
    press_mouse(&mut visual, "call-demo-call-1", MouseButton::Middle);
    assert_eq!(focused_name(&mut visual), SEARCH);
    click(&mut visual, "call-demo-call-3");
    assert!(
        visual
            .debug_bounds("shell/islands/main/calls-details")
            .is_some()
    );
    assert_eq!(focused_name(&mut visual), SEARCH);
    assert!(visual.debug_bounds(HISTORY_CURSOR_TAG).is_none());
    visual.simulate_keystrokes("tab");
    let row = row_with_the_keyboard(&mut visual).1;
    assert!(row.starts_with(&calls(&visual, &app)[2]), "{row}");
}

#[gpui_kit::test]
fn after_the_menu_of_a_right_click_the_keys_go_on_from_its_row(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    let (mut visual, app) = history(cx, 1400.);
    long_history(&mut visual, &app);
    turn_the_wheel(&mut visual, -1500.);
    press_mouse(&mut visual, "call-copy-35", MouseButton::Right);
    let before = visual.debug_bounds("call-copy-35");
    close_menu(&mut visual);
    ring_is_in_view(&mut visual);
    assert_eq!(visual.debug_bounds("call-copy-35"), before);
    assert_eq!(
        visual.debug_bounds(HISTORY_CURSOR_TAG).unwrap().top(),
        before.unwrap().top()
    );
}

#[gpui_kit::test]
fn back_goes_to_its_call_after_the_page_was_left(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    let (mut visual, _) = history(cx, 1400.);
    let first = row_with_the_keyboard(&mut visual);
    visual.simulate_keystrokes("down down");
    let call = row_with_the_keyboard(&mut visual);
    visual.simulate_keystrokes("enter");
    visual.dispatch_action(OpenChatsTab);
    visual.run_until_parked();
    press(&mut visual, "Calls", AccessibleAction::Click);
    visual.run_until_parked();
    tab_to(&mut visual, HISTORY_CURSOR_TAG);
    assert_eq!(row_with_the_keyboard(&mut visual), first);
    tab_to_name(&mut visual, "Back");
    press_enter(&mut visual);
    assert_eq!(row_with_the_keyboard(&mut visual), call);
}
