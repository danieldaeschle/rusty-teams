//! The recap of a meeting, with a screen reader and with the keyboard.

use app_conversation::views::meeting_picker::MEETINGS_TAG;
use gpui_kit::{AccessibleAction, Entity, Pixels, TestAppContext, VisualTestContext, px, size};
use serde_json::Value;

use super::agent_cards_speech_tests::live_texts;
use super::button_speech_tests::mute_controls;
use super::calls_page_key_tests::{focused_name, press_key, tab_to_name};
use super::chat_list_speech_tests::{node, press, spoken_texts, tree};
use super::message_speech_tests::opened;
use crate::app_state::{AppState, Selection};
use crate::i18n::locale_test_lock;
use crate::layout_guard::frames::collect;
use crate::views::shortcuts::OpenHeaderTab;

pub(super) const POP_OUT: &str = "Open recap in new window";
const FIRST_LENGTH: &str = "Duration: 15:20";
const SECOND_LENGTH: &str = "Duration: 16:25";

pub(super) fn meeting(cx: &mut TestAppContext) -> (VisualTestContext, Entity<AppState>) {
    let meeting = Selection::Chat("demo-chat-meeting-standup".into());
    opened(cx, meeting, 1280.)
}

fn top(visual: &mut VisualTestContext) -> Pixels {
    collect(visual, None);
    visual.debug_bounds(MEETINGS_TAG).unwrap().top()
}

pub(super) fn recap(cx: &mut TestAppContext) -> VisualTestContext {
    let (mut visual, _) = meeting(cx);
    open_recap(&mut visual);
    visual
}

pub(super) fn open_recap(visual: &mut VisualTestContext) {
    tab_to_name(visual, "Recap");
    press_key(visual, "enter");
    collect(visual, None);
}

/// The meetings are named by their time. No other switch has a time in its name.
pub(super) fn chosen_meeting(visual: &mut VisualTestContext) -> String {
    let nodes = tree(visual).into_values().map(|node| node["aria"].clone());
    let names = nodes
        .filter(|aria| aria["toggled"] == "True")
        .filter_map(|aria| aria["label"].as_str().map(str::to_owned));
    let meetings: Vec<String> = names.filter(|name| name.contains(':')).collect();
    assert_eq!(meetings.len(), 1, "{meetings:?}");
    meetings[0].clone()
}

pub(super) fn own_window(visual: &mut VisualTestContext) -> VisualTestContext {
    press(visual, POP_OUT, AccessibleAction::Click);
    let main = visual.update(|window, _| window.window_handle());
    let windows = visual.update(|_, cx| cx.windows());
    let own = windows.into_iter().find(|window| *window != main);
    let mut own = VisualTestContext::from_window(own.expect("a window"), visual);
    own.update(|window, _| {
        window.activate_window();
        window.activate_a11y_for_test();
    });
    collect(&mut own, None);
    own
}

fn says(visual: &mut VisualTestContext, words: &str) -> bool {
    spoken_texts(visual)
        .iter()
        .any(|text| text.starts_with(words))
}

#[gpui_kit::test]
fn a_recap_is_read(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    let mut visual = recap(cx);
    assert_eq!(mute_controls(&mut visual), Vec::<Value>::new());
    for title in ["Recording", "Transcript", "Attendance", "Files"] {
        node(&mut visual, "Heading", title);
    }
    for words in [
        FIRST_LENGTH,
        "Expires in 58 days",
        "0:04, Jonas Ortega, Morning everyone. Quick round, then we are done in ten.",
        "Participants: 4",
        "Meeting duration: 16 min",
        "Mara Lindqvist, Presenter, First join: ",
        "Join time: ",
    ] {
        assert!(says(&mut visual, words), "{words}");
    }
}

#[gpui_kit::test]
fn a_search_in_the_transcript_without_a_result_is_said(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    let mut visual = recap(cx);
    tab_to_name(&mut visual, "Search transcript");
    visual.simulate_input("budget");
    collect(&mut visual, None);
    assert!(live_texts(&mut visual).any(|words| words == "No lines match."));
    assert!(!says(&mut visual, "0:04"));
}

#[gpui_kit::test]
fn the_keyboard_chooses_a_meeting(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    let mut visual = recap(cx);
    let first = chosen_meeting(&mut visual);
    tab_to_name(&mut visual, &first);
    visual.simulate_keystrokes("left right");
    let second = focused_name(&mut visual);
    assert_ne!(second, first);
    assert_eq!(chosen_meeting(&mut visual), first);

    press_key(&mut visual, "enter");
    assert_eq!(chosen_meeting(&mut visual), second);
    assert_eq!(focused_name(&mut visual), second);
    assert!(says(&mut visual, SECOND_LENGTH));

    visual.simulate_keystrokes("down down down");
    press_key(&mut visual, "space");
    let refused = "You might not have access";
    assert!(live_texts(&mut visual).any(|words| words.starts_with(refused)));
    visual.simulate_keystrokes("up up up up");
    assert_eq!(focused_name(&mut visual), first);
}

#[gpui_kit::test]
fn tab_stops_once_at_the_meetings(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    let mut visual = recap(cx);
    let first = chosen_meeting(&mut visual);
    tab_to_name(&mut visual, &first);
    visual.simulate_keystrokes("right right tab");
    assert_eq!(focused_name(&mut visual), POP_OUT);
    visual.simulate_keystrokes("shift-tab");
    assert_eq!(focused_name(&mut visual), first);
}

#[gpui_kit::test]
fn the_page_keys_scroll_a_recap(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    let mut visual = recap(cx);
    visual.simulate_resize(size(px(1280.), px(800.)));
    let start = top(&mut visual);
    tab_to_name(&mut visual, POP_OUT);
    visual.simulate_keystrokes("pagedown");
    let lower = top(&mut visual);
    assert!(lower < start);
    visual.simulate_keystrokes("end");
    assert!(top(&mut visual) < lower);
    visual.simulate_keystrokes("home");
    assert_eq!(top(&mut visual), start);
}

#[gpui_kit::test]
fn a_recap_opened_from_the_message_box_has_the_page_keys(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    let (mut visual, _) = meeting(cx);
    tab_to_name(&mut visual, "Type a message");
    visual.dispatch_action(OpenHeaderTab(2));
    visual.simulate_resize(size(px(1280.), px(800.)));
    let start = top(&mut visual);
    visual.simulate_keystrokes("pagedown");
    assert!(top(&mut visual) < start);
}

#[gpui_kit::test]
fn an_arrow_key_shows_the_meetings_again(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    let mut visual = recap(cx);
    visual.simulate_resize(size(px(1280.), px(800.)));
    let start = top(&mut visual);
    let first = chosen_meeting(&mut visual);
    tab_to_name(&mut visual, &first);
    visual.simulate_keystrokes("pagedown");
    assert!(top(&mut visual) < start);
    visual.simulate_keystrokes("right");
    assert_eq!(top(&mut visual), start);
}

#[gpui_kit::test]
fn a_recap_in_its_own_window_has_the_page_keys_and_says_a_download(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    let mut visual = recap(cx);
    let mut own = own_window(&mut visual);
    own.simulate_resize(size(px(900.), px(600.)));
    let start = top(&mut own);
    own.simulate_keystrokes("pagedown");
    assert!(top(&mut own) < start);

    let folder = tempfile::tempdir().unwrap();
    press(&mut own, "Download .vtt", AccessibleAction::Click);
    own.run_until_parked();
    own.simulate_new_path_selection(|_| Some(folder.path().join("standup.vtt")));
    own.run_until_parked();
    collect(&mut own, None);
    assert!(live_texts(&mut own).any(|words| words == "Download .vtt: Saved"));
}

/// A new chat has no tabs, and its message box stays.
#[gpui_kit::test]
fn a_tab_shortcut_in_a_new_chat_leaves_the_message_box_alone(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    let (mut visual, _) = meeting(cx);
    visual.simulate_keystrokes("secondary-n");
    visual.run_until_parked();
    tab_to_name(&mut visual, "Type a message");
    visual.dispatch_action(OpenHeaderTab(0));
    visual.run_until_parked();
    assert_eq!(focused_name(&mut visual), "Type a message");
}
