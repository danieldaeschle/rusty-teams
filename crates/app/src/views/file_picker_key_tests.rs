//! The keyboard in the dialogs that list folders and files: "Move to", "Copy to" and "Attach cloud
//! files".

use gpui_kit::{
    AccessibleAction, Modifiers, MouseButton, TestAppContext, VisualTestContext, px, size,
};

use super::calls_page_key_tests::{focused_name, press_key, press_mouse, tab_to_name};
use super::chat_list_menu_key_tests::{menu_of_key, pick};
use super::chat_list_speech_tests::{node, nodes, press, row_with_the_keyboard, spoken_texts};
use super::message_speech_tests::opened;
use crate::app_state::Selection;
use crate::i18n::locale_test_lock;
use crate::layout_guard::frames::{collect, mount};

const CLOUD_PICKER_TAG: &str = "composer/cloud-picker";
const CLOUD_CURSOR_TAG: &str = "composer/cloud-picker/cursor";
const HOME_TAG: &str = "composer/cloud-picker/home";
const MINE_TAG: &str = "composer/cloud-picker/mine";
const MINE_CRUMB_TAG: &str = "composer/cloud-picker/crumb-0";
const TRANSFER_CURSOR_TAG: &str = "shared/transfer/cursor";
const CHANNELS_TAG: &str = "shared/transfer/channels";
const FIRST_CHANNEL_TAG: &str = "shared/transfer/channel-0";
const LIBRARY: &str = "Platform / General";
const BUDGET: &str = "Budget 2027.xlsx, Opened: 4h ago, Owner: Megan Bowen";

fn channel_files(cx: &mut TestAppContext) -> VisualTestContext {
    cx.update(|cx| cx.set_reduce_motion(true));
    let channel = Selection::Channel("demo-channel-1-1".into());
    let mut visual = opened(cx, channel, 1280.).0;
    press(&mut visual, "Shared", AccessibleAction::Click);
    tab_to_name(&mut visual, "Select all files");
    visual.simulate_keystrokes("tab");
    visual
}

/// The dialog for the file that lies so many rows down, with the keyboard on its folders.
fn folders_for(cx: &mut TestAppContext, rows_down: usize, entry: &str) -> VisualTestContext {
    let mut visual = channel_files(cx);
    for _ in 0..rows_down {
        visual.simulate_keystrokes("down");
    }
    menu_of_key(&mut visual, "menu");
    pick(&mut visual, entry);
    tab_to_list(&mut visual, TRANSFER_CURSOR_TAG);
    visual
}

fn cloud_files(cx: &mut TestAppContext) -> VisualTestContext {
    cx.update(|cx| cx.set_reduce_motion(true));
    let chat = Selection::Chat("demo-chat-release".into());
    let mut visual = opened(cx, chat, 1280.).0;
    press(&mut visual, "Attach file", AccessibleAction::Click);
    press(&mut visual, "Attach cloud files", AccessibleAction::Click);
    visual
}

fn tab_to_list(visual: &mut VisualTestContext, ring: &'static str) {
    for _ in 0..30 {
        if visual.debug_bounds(ring).is_some() {
            return;
        }
        visual.simulate_keystrokes("tab");
        visual.run_until_parked();
    }
    panic!("Tab does not reach {ring}");
}

fn row(visual: &mut VisualTestContext) -> String {
    row_with_the_keyboard(visual).1
}

fn is_off(visual: &mut VisualTestContext, button: &str) -> bool {
    let buttons = nodes(visual, "Button", button);
    let named = buttons.iter().find(|found| found["label"] == button);
    named.expect(button)["disabled"] == true
}

#[gpui_kit::test]
fn enter_opens_a_folder_to_copy_a_file_to(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    let mut visual = folders_for(cx, 2, "Copy to");
    assert_eq!(row(&mut visual), "Meeting notes");
    assert!(
        is_off(&mut visual, "Copy here"),
        "the file is there already"
    );
    visual.simulate_keystrokes("down");
    assert_eq!(row(&mut visual), "Specs");
    press_key(&mut visual, "enter");
    node(&mut visual, "List", "Specs");
    assert!(!is_off(&mut visual, "Copy here"));
    tab_to_name(&mut visual, LIBRARY);
    press_key(&mut visual, "enter");
    assert_eq!(
        row(&mut visual),
        "Meeting notes",
        "the keyboard goes back to the folders"
    );
}

#[gpui_kit::test]
fn a_folder_does_not_open_when_it_is_moved_itself(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    let mut visual = folders_for(cx, 1, "Move to");
    visual.simulate_keystrokes("down");
    assert_eq!(row(&mut visual), "Specs");
    assert!(is_off(&mut visual, "Specs"));
    press_key(&mut visual, "enter");
    node(&mut visual, "List", LIBRARY);
}

#[gpui_kit::test]
fn the_folders_of_another_channel_get_the_keyboard(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    let mut visual = folders_for(cx, 2, "Copy to");
    let channel = "Platform / Incidents";
    tab_to_name(&mut visual, channel);
    press_key(&mut visual, "enter");
    node(&mut visual, "List", channel);
    assert_eq!(focused_name(&mut visual), channel);
    assert_ne!(row(&mut visual), "");
}

#[gpui_kit::test]
fn cloud_files_are_chosen_with_the_keyboard(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    let mut visual = cloud_files(cx);
    node(&mut visual, "Dialog", "Attach cloud files");
    assert_eq!(node(&mut visual, "Tab", "Home")["selected"], true);
    assert!(is_off(&mut visual, "Attach"));
    tab_to_list(&mut visual, CLOUD_CURSOR_TAG);
    visual.simulate_keystrokes("down");
    assert_eq!(row(&mut visual), BUDGET);
    for (key, chosen) in [("space", "True"), ("enter", "False"), ("space", "True")] {
        press_key(&mut visual, key);
        assert_eq!(node(&mut visual, "CheckBox", BUDGET)["toggled"], chosen);
    }
    assert_eq!(
        nodes(&mut visual, "CheckBox", "").len(),
        3,
        "one for each file"
    );
    visual.simulate_keystrokes("tab");
    assert_eq!(focused_name(&mut visual), "Attach");
    press_key(&mut visual, "enter");
    assert!(visual.debug_bounds(CLOUD_PICKER_TAG).is_none());
    assert_eq!(focused_name(&mut visual), "Type a message");
}

#[gpui_kit::test]
fn a_cloud_folder_opens_and_closes_with_the_keyboard(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    let mut visual = cloud_files(cx);
    tab_to_name(&mut visual, "My files");
    press_key(&mut visual, "enter");
    assert_eq!(focused_name(&mut visual), "My files");
    tab_to_list(&mut visual, CLOUD_CURSOR_TAG);
    assert!(row(&mut visual).starts_with("Projects, Folder, Modified: "));
    press_key(&mut visual, "enter");
    node(&mut visual, "Heading", "Projects");
    assert!(row(&mut visual).starts_with("Roadmap.xlsx"));
    visual.simulate_keystrokes("shift-tab");
    assert_eq!(focused_name(&mut visual), "My files");
    press_key(&mut visual, "enter");
    node(&mut visual, "Heading", "My files");
    assert!(row(&mut visual).starts_with("Projects"));
}

#[gpui_kit::test]
fn tab_stays_in_the_cloud_files_until_escape(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    let mut visual = cloud_files(cx);
    let mut stops = Vec::new();
    for _ in 0..10 {
        visual.simulate_keystrokes("tab");
        stops.push(focused_name(&mut visual));
    }
    // "Attach" is off until a file is chosen.
    let round = ["Home", "My files", "Shared", "Home", "Cancel"];
    assert_eq!(stops, [round, round].concat());
    tab_to_name(&mut visual, "Shared");
    press_key(&mut visual, "enter");
    let texts = spoken_texts(&mut visual);
    assert!(texts.iter().any(|text| text == "This folder is empty."));
    visual.simulate_keystrokes("escape");
    assert!(visual.debug_bounds(CLOUD_PICKER_TAG).is_none());
}

#[gpui_kit::test]
fn the_channel_with_the_keyboard_scrolls_into_view(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    let mut visual = folders_for(cx, 2, "Copy to");
    let mut scrolled = false;
    for _ in 0..40 {
        visual.simulate_keystrokes("tab");
        visual.run_until_parked();
        if !focused_name(&mut visual).contains(" / ") {
            break;
        }
        let channels = visual.debug_bounds(CHANNELS_TAG).expect("the channels");
        let stop = visual.update(|window, _| window.focused_bounds()).unwrap();
        let ring = stop.dilate(px(3.));
        let in_view = ring.top() >= channels.top()
            && ring.bottom() <= channels.bottom()
            && ring.left() >= channels.left();
        assert!(in_view, "{stop:?} {channels:?}");
        let first = visual.debug_bounds(FIRST_CHANNEL_TAG).expect("a channel");
        scrolled |= first.top() < channels.top();
    }
    assert!(scrolled, "more channels than fit");
}

/// The pressed button goes, and with it the keyboard if nothing takes it.
#[gpui_kit::test]
fn a_click_keeps_the_keyboard_in_the_dialog(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    // The list of "My files" takes it, and the dialog when another place is clicked.
    for (clicked, keeper) in [("My files", "My files"), ("Home", "Attach cloud files")] {
        let mut visual = cloud_files(cx);
        tab_to_name(&mut visual, "My files");
        press_key(&mut visual, "enter");
        tab_to_list(&mut visual, CLOUD_CURSOR_TAG);
        press_key(&mut visual, "enter");
        visual.simulate_keystrokes("shift-tab");
        let crumb = visual.update(|window, _| window.focused_bounds()).unwrap();
        let place = match clicked {
            "Home" => visual.debug_bounds(HOME_TAG).expect("a place"),
            _ => crumb,
        };
        visual.simulate_click(place.center(), Modifiers::default());
        visual.run_until_parked();
        node(&mut visual, "Heading", clicked);
        assert_eq!(focused_name(&mut visual), keeper, "{clicked}");
        visual.simulate_keystrokes("escape");
        assert!(visual.debug_bounds(CLOUD_PICKER_TAG).is_none());
    }
}

#[gpui_kit::test]
fn the_arrow_keys_go_on_in_a_clicked_folder_without_a_screen_reader(cx: &mut TestAppContext) {
    let (handle, _) = mount(cx);
    let mut visual = VisualTestContext::from_window(handle, cx);
    visual.simulate_resize(size(px(1280.), px(800.)));
    collect(&mut visual, None);
    let tags = ["composer/actions/attach", "composer/attach/cloud", MINE_TAG];
    for tag in tags {
        press_mouse(&mut visual, tag, MouseButton::Left);
    }
    tab_to_list(&mut visual, CLOUD_CURSOR_TAG);
    press_mouse(&mut visual, CLOUD_CURSOR_TAG, MouseButton::Left);
    assert!(
        visual.debug_bounds(MINE_CRUMB_TAG).is_some(),
        "the folder opened"
    );
    assert!(visual.debug_bounds(CLOUD_CURSOR_TAG).is_some());
    press_mouse(&mut visual, MINE_CRUMB_TAG, MouseButton::Left);
    let first = visual.debug_bounds(CLOUD_CURSOR_TAG).expect("a ring");
    visual.simulate_keystrokes("down");
    let second = visual.debug_bounds(CLOUD_CURSOR_TAG).expect("a ring");
    assert!(second.top() > first.top());
}
