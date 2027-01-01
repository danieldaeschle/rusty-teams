//! The keyboard in the files of a recap.

use app_conversation::views::recap_tab::{RECAP_FILES_TAG, RECAP_REGION};
use gpui_kit::{AccessibleAction, Modifiers, TestAppContext, VisualTestContext, px, size};

use super::calls_page_key_tests::{focused_name, press_key, tab_to_name};
use super::chat_list_menu_key_tests::{close_menu, menu_of_key, pick};
use super::chat_list_speech_tests::{change, node, nodes, press, row_with_the_keyboard};
use super::meeting_recap_speech_tests::{meeting, own_window, recap};
use crate::i18n::locale_test_lock;
use crate::layout_guard::frames::collect;

const LAST_BUTTON: &str = "Download the attendance report";
const RECORDING: &str = "Standup-recording.mp4, Jonas Ortega";
const LAST: &str = "Loop component, Priya Nair";
const SEARCH: &str = "Search transcript";
const NOTES: &str = "Standup-notes.docx, Priya Nair";

fn go_to_files(visual: &mut VisualTestContext) {
    tab_to_name(visual, LAST_BUTTON);
    visual.simulate_keystrokes("tab");
}

fn files(cx: &mut TestAppContext) -> VisualTestContext {
    cx.update(|cx| cx.set_reduce_motion(true));
    let mut visual = recap(cx);
    go_to_files(&mut visual);
    visual
}

fn file(visual: &mut VisualTestContext) -> String {
    row_with_the_keyboard(visual).1
}

#[gpui_kit::test]
fn the_arrow_keys_go_through_the_files_of_a_recap(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    let mut visual = files(cx);
    for (keys, name) in [
        ("up", RECORDING),
        ("down", NOTES),
        ("down down", LAST),
        ("up", NOTES),
    ] {
        visual.simulate_keystrokes(keys);
        assert_eq!(file(&mut visual), name, "{keys}");
    }
    visual.simulate_keystrokes("tab");
    let more = focused_name(&mut visual);
    assert_eq!(more, "More actions: Standup-notes.docx");
    visual.simulate_keystrokes("shift-tab shift-tab");
    assert_eq!(focused_name(&mut visual), LAST_BUTTON);
}

#[gpui_kit::test]
fn the_menu_key_goes_from_a_file_of_a_recap_to_its_message(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    let mut visual = files(cx);
    visual.simulate_keystrokes("down");
    let entries = menu_of_key(&mut visual, "menu");
    assert!(
        entries.contains(&"\"Go to message\"".to_owned()),
        "{entries:?}"
    );
    close_menu(&mut visual);
    assert_eq!(file(&mut visual), NOTES);
    menu_of_key(&mut visual, "shift-f10");
    pick(&mut visual, "Go to message");
    assert_eq!(node(&mut visual, "Tab", "Recap")["selected"], false);
}

fn is_in_view(visual: &mut VisualTestContext) -> bool {
    collect(visual, None);
    collect(visual, None);
    let ring = visual.debug_bounds(RECAP_FILES_TAG).expect("a ring");
    let page = visual.debug_bounds(RECAP_REGION).expect("the recap");
    ring.top() >= page.top() && ring.bottom() <= page.bottom()
}

/// Also in the recap's own window.
#[gpui_kit::test]
fn the_file_with_the_keyboard_scrolls_into_view(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    let mut visual = recap(cx);
    let mut own = own_window(&mut visual);
    for visual in [&mut visual, &mut own] {
        visual.simulate_resize(size(px(1280.), px(700.)));
        go_to_files(visual);
        for (keys, name) in [("end", LAST), ("up up", RECORDING), ("home", RECORDING)] {
            visual.simulate_keystrokes("pageup pageup");
            assert!(!is_in_view(visual), "{keys}");
            visual.simulate_keystrokes(keys);
            assert!(is_in_view(visual), "{keys}");
            assert_eq!(file(visual), name, "{keys}");
        }
    }
}

#[gpui_kit::test]
fn a_click_on_a_file_takes_the_keyboard_out_of_the_search(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    let mut visual = files(cx);
    visual.simulate_keystrokes("down");
    collect(&mut visual, None);
    let notes = visual.debug_bounds(RECAP_FILES_TAG).expect("a ring");
    tab_to_name(&mut visual, SEARCH);
    visual.simulate_click(notes.center(), Modifiers::default());
    visual.simulate_input("budget");
    assert_eq!(node(&mut visual, "TextInput", SEARCH)["value"], "");
}

/// As when another account is shown, whose files these are not.
#[gpui_kit::test]
fn the_keyboard_stays_when_the_files_go(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    let (mut visual, app) = meeting(cx);
    press(&mut visual, "Recap", AccessibleAction::Click);
    let mut own = own_window(&mut visual);
    go_to_files(&mut own);
    change(&mut visual, &app, |state, cx| {
        state.shown = false;
        cx.notify();
    });
    collect(&mut own, None);
    assert!(nodes(&mut own, "Button", RECORDING).is_empty());
    own.simulate_keystrokes("shift-tab");
    assert_eq!(focused_name(&mut own), LAST_BUTTON);
}

/// In the demo a document is not opened but downloaded.
#[gpui_kit::test]
fn enter_opens_a_file_of_a_recap(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    let mut visual = files(cx);
    visual.simulate_keystrokes("down");
    let has_download = |visual: &mut VisualTestContext| {
        collect(visual, None);
        !nodes(visual, "Button", "Downloads").is_empty()
    };
    assert!(!has_download(&mut visual));
    press_key(&mut visual, "enter");
    visual.run_until_parked();
    assert!(has_download(&mut visual));
    let saved = file(&mut visual);
    assert!(saved.starts_with(NOTES) && saved != NOTES, "{saved}");
}
