//! What is asked for in the Recap tab is done for the meeting that was shown then, also when
//! another one is shown before the answer.

use gpui_kit::{AccessibleAction, TestAppContext, VisualTestContext};

use super::agent_cards_speech_tests::live_texts;
use super::calls_page_key_tests::{press_key, tab_to_name};
use super::chat_list_speech_tests::{change, nodes, press, spoken_texts};
use super::meeting_recap_speech_tests::{
    POP_OUT, chosen_meeting, meeting, open_recap, own_window, recap,
};
use crate::app_state::Selection;
use crate::i18n::locale_test_lock;
use crate::layout_guard::frames::collect;

const DOWNLOADS: [&str; 4] = [
    "Download",
    "Download .vtt",
    "Download .docx",
    "Download the attendance report",
];

/// Goes to the meeting beside the chosen one, and gives its name.
fn go_to_meeting(visual: &mut VisualTestContext, key: &str) -> String {
    let before = chosen_meeting(visual);
    tab_to_name(visual, &before);
    visual.simulate_keystrokes(key);
    press_key(visual, "enter");
    let meeting = chosen_meeting(visual);
    assert_ne!(meeting, before);
    meeting
}

fn shows(visual: &mut VisualTestContext, button: &str) -> bool {
    collect(visual, None);
    !nodes(visual, "Button", button).is_empty()
}

fn says_saved(visual: &mut VisualTestContext) -> bool {
    live_texts(visual).any(|words| words.contains("Saved"))
}

/// The recap in a window that reads news aloud.
fn recap_in_front(cx: &mut TestAppContext) -> VisualTestContext {
    let mut visual = recap(cx);
    visual.update(|window, _| window.activate_window());
    visual
}

/// `meanwhile` comes while the file dialog is open.
fn save(
    visual: &mut VisualTestContext,
    button: &str,
    meanwhile: impl FnOnce(&mut VisualTestContext),
) {
    let folder = tempfile::tempdir().unwrap();
    let target = folder.path().join("saved");
    press(visual, button, AccessibleAction::Click);
    meanwhile(visual);
    visual.simulate_new_path_selection(|_| Some(target.clone()));
    visual.run_until_parked();
    collect(visual, None);
    assert!(target.exists(), "{button}");
}

#[gpui_kit::test]
fn the_meeting_shows_that_its_files_are_saved(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    let mut visual = recap_in_front(cx);
    for button in DOWNLOADS {
        save(&mut visual, button, |_| {});
        assert!(shows(&mut visual, &format!("{button} - Saved")), "{button}");
        assert!(says_saved(&mut visual), "{button}");
    }
}

#[gpui_kit::test]
fn only_the_meeting_of_a_file_shows_that_it_is_saved(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    let mut visual = recap_in_front(cx);
    for button in DOWNLOADS {
        save(&mut visual, button, |visual| {
            go_to_meeting(visual, "right");
        });
        assert!(!shows(&mut visual, &format!("{button} - ")), "{button}");
        assert!(!says_saved(&mut visual), "{button}");
        go_to_meeting(&mut visual, "left");
        assert!(shows(&mut visual, &format!("{button} - Saved")), "{button}");
    }
}

#[gpui_kit::test]
fn a_meeting_still_shows_its_saved_file_after_another_chat(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    let (mut visual, app) = meeting(cx);
    open_recap(&mut visual);
    save(&mut visual, "Download .vtt", |_| {});
    for chat in ["demo-chat-mara", "demo-chat-meeting-standup"] {
        change(&mut visual, &app, |state, cx| {
            state.select(Selection::Chat(chat.into()), cx)
        });
    }
    open_recap(&mut visual);
    assert!(shows(&mut visual, "Download .vtt - Saved"));
}

/// The second meeting in a window of its own, where the keys go to another one and `ask` is pressed.
/// Then the chat shows the second meeting there again. Gives the names of both.
fn asked_before_the_meeting_changed(
    cx: &mut TestAppContext,
    keys: &str,
    ask: &str,
) -> (VisualTestContext, [String; 2]) {
    let mut visual = recap(cx);
    let second = go_to_meeting(&mut visual, "right");
    let mut own = own_window(&mut visual);
    let asked = go_to_meeting(&mut own, keys);
    press(&mut own, ask, AccessibleAction::Click);
    press(&mut visual, POP_OUT, AccessibleAction::Click);
    collect(&mut own, None);
    assert_eq!(chosen_meeting(&mut own), second);
    (own, [second, asked])
}

fn assert_deletes_only_the_asked_recording(cx: &mut TestAppContext, keys: &str) {
    let (mut own, [shown, deleted]) = asked_before_the_meeting_changed(cx, keys, "Delete");
    assert!(spoken_texts(&mut own).contains(&deleted), "{deleted}");
    tab_to_name(&mut own, "Delete");
    press_key(&mut own, "enter");
    assert!(!shows(&mut own, &deleted));
    assert_eq!(chosen_meeting(&mut own), shown);
}

#[gpui_kit::test]
fn delete_deletes_the_newer_recording_it_was_asked_for(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    assert_deletes_only_the_asked_recording(cx, "left");
}

#[gpui_kit::test]
fn delete_deletes_the_older_recording_it_was_asked_for(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    assert_deletes_only_the_asked_recording(cx, "right");
}

#[gpui_kit::test]
fn access_is_requested_only_for_the_meeting_without_it(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    let (mut own, _) = asked_before_the_meeting_changed(cx, "right right", "Request access");
    press(&mut own, "Send request", AccessibleAction::Click);
    let texts = spoken_texts(&mut own);
    assert!(
        !texts
            .iter()
            .any(|text| text.starts_with("You've requested access"))
    );
}
