//! The line below a message that shows the run of an agent, for the keyboard and a screen reader.

use app_ui_kit::spoken::{joined, open_words};
use gpui_kit::{AccessibleAction, TestAppContext, VisualTestContext};

use super::calls_page_key_tests::{focused_name, press_key};
use super::chat_list_speech_tests::{
    node, nodes, offers, press as press_by_screen_reader, spoken_texts,
};
use super::message_inside_tests::{
    controls, go_to_control, release_chat, take_lost_keyboard_as_the_main_window,
};
use super::message_key_tests::{MESSAGES, message, press};
use crate::i18n::locale_test_lock;
use crate::layout_guard::frames::collect;

const DONE: &str = "Answer this, Done - reply proposed";
const FAILED: &str = "Build this, Failed, claude exited 1: Not logged in";
const RUNNING: &str = "Build this";
const LAST_STEP: &str = "Running dotnet test --filter ShiftReport";

/// Windows says by itself whether something is open.
fn run(name: &str, is_open: bool) -> String {
    joined([name.into(), open_words(is_open)])
}

fn is_read(visual: &mut VisualTestContext, words: &str) -> bool {
    spoken_texts(visual).iter().any(|text| text.contains(words))
}

#[gpui_kit::test]
fn a_run_says_what_was_asked_and_how_it_ended(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    let mut visual = release_chat(cx, 3000.);
    for (role, name) in [("Group", DONE), ("Group", FAILED), ("Button", RUNNING)] {
        let node = node(&mut visual, role, &run(name, false));
        assert!(offers(&node, "Click") && offers(&node, "Expand"), "{node}");
    }
    let running = node(&mut visual, "Button", &run(RUNNING, false));
    assert!(running.to_string().contains(LAST_STEP), "{running}");

    for (name, line) in [
        (DONE, "Read ShiftReport.cs"),
        (FAILED, "Run claude /login"),
        (RUNNING, "Edited ShiftReportExport.cs"),
    ] {
        for (is_open, request) in [
            (false, AccessibleAction::Expand),
            (true, AccessibleAction::Expand),
            (true, AccessibleAction::Collapse),
        ] {
            press_by_screen_reader(&mut visual, &run(name, is_open), request);
            let opens = request == AccessibleAction::Expand;
            assert_eq!(is_read(&mut visual, line), opens, "{name}");
        }
    }
}

/// Goes up to the message with this run and into it. Gives the words of the message.
fn go_to_run(visual: &mut VisualTestContext, name: &str) -> String {
    for _ in 0..3 {
        let words = message(visual);
        press(visual, "enter");
        if controls(visual)
            .iter()
            .any(|stop| *stop == run(name, false))
        {
            go_to_control(visual, &run(name, false));
            return words;
        }
        press(visual, "escape");
        press(visual, "up");
    }
    panic!("no run {name}");
}

#[gpui_kit::test]
fn the_tab_key_reaches_a_run_and_its_buttons(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    for (name, buttons) in [
        (RUNNING, &["Stop"][..]),
        (FAILED, &["Log", "Retry"][..]),
        (DONE, &[][..]),
    ] {
        let mut visual = release_chat(cx, 700.);
        take_lost_keyboard_as_the_main_window(&mut visual);
        go_to_run(&mut visual, name);
        press_key(&mut visual, "enter");
        collect(&mut visual, None);
        assert_eq!(focused_name(&mut visual), run(name, true));
        for button in buttons {
            press(&mut visual, "tab");
            assert!(focused_name(&mut visual).starts_with(button), "{name}");
        }
    }
}

#[gpui_kit::test]
fn a_dismissed_run_gives_the_keyboard_back_to_its_message(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    let mut visual = release_chat(cx, 700.);
    take_lost_keyboard_as_the_main_window(&mut visual);
    let words = go_to_run(&mut visual, DONE);
    go_to_control(&mut visual, "Dismiss");
    press_key(&mut visual, "enter");
    collect(&mut visual, None);
    assert!(nodes(&mut visual, "Group", &run(DONE, false)).is_empty());
    assert_eq!(focused_name(&mut visual), MESSAGES);
    assert_eq!(message(&mut visual), words);
}
