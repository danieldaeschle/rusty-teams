//! What the accessibility tree says about the dialogs of the app.

use std::rc::Rc;

use app_calendar::views::join_dialog::open_join_with_id;
use app_call::call::RecordAction;
use app_call::views::call_extras::confirm_record_action;
use app_call::views::call_record::open_captions_settings;
use app_conversation::views::customize_reactions::open_customize_reactions;
use app_conversation::views::group_picture::{PictureOf, open_group_picture_dialog};
use calling::StopScope;
use gpui_kit::{AccessibleAction, App, Entity, TestAppContext, VisualTestContext, Window};
use serde_json::Value;
use teams_core::{FileCard, FileKind};

use super::button_speech_tests::mute_controls;
use super::chat_list_speech_tests::{node, nodes, press, tree};
use super::message_speech_tests::opened;
use super::text_viewer::open_text_viewer;
use crate::app_state::{AppState, Selection};
use crate::channel_files::DownloadSource;
use crate::demo::RELEASE_CHAT;
use crate::i18n::{locale_test_lock, tr};
use crate::layout_guard::frames::collect;

pub(super) type Open = fn(&Entity<AppState>, &mut Window, &mut App);

pub(super) fn chat(cx: &mut TestAppContext) -> (VisualTestContext, Entity<AppState>) {
    opened(cx, Selection::Chat(RELEASE_CHAT.into()), 1280.)
}

pub(super) fn show(visual: &mut VisualTestContext, app: &Entity<AppState>, open: Open) {
    visual.update(|window, cx| open(app, window, cx));
    visual.run_until_parked();
    collect(visual, None);
}

fn stop_recording(app: &Entity<AppState>, window: &mut Window, cx: &mut App) {
    confirm_record_action(app, RecordAction::Stop(StopScope::Both), window, cx);
}

fn quit(app: &Entity<AppState>, window: &mut Window, cx: &mut App) {
    let (window, app) = (window.window_handle(), app.clone());
    cx.defer(move |cx| crate::quit::ask_in(window, app, cx));
}

fn change_picture(app: &Entity<AppState>, window: &mut Window, cx: &mut App) {
    let of = PictureOf::Chat(RELEASE_CHAT.into());
    open_group_picture_dialog(app.clone(), of, window, cx);
}

fn customize_reactions(app: &Entity<AppState>, window: &mut Window, cx: &mut App) {
    open_customize_reactions(app.clone(), window, cx);
}

fn join_with_id(app: &Entity<AppState>, window: &mut Window, cx: &mut App) {
    open_join_with_id(app.clone(), window, cx);
}

fn view_text(app: &Entity<AppState>, window: &mut Window, cx: &mut App) {
    let card = FileCard {
        name: "setup.exe".to_owned(),
        kind: FileKind::Other,
        content_type: None,
        size: None,
        open_url: "https://example.invalid/setup.exe".to_owned(),
    };
    let save = Rc::new(|_: &mut Window, _: &mut App| {});
    open_text_viewer(app.clone(), card, DownloadSource::Share, save, window, cx);
}

/// What a screen reader starts to read, or null for an element that says nothing.
pub(super) fn focused(visual: &mut VisualTestContext) -> Value {
    let tree = visual.update(|window, _| window.debug_a11y_tree_json());
    let tree: Value = serde_json::from_str(&tree.expect("an accessibility tree")).unwrap();
    let id = tree["gpui_focus"].as_str().unwrap_or_default();
    tree["nodes"][id]["aria"].clone()
}

fn dialogs(visual: &mut VisualTestContext) -> Vec<Value> {
    let nodes = tree(visual).into_values();
    nodes
        .map(|node| node["aria"].clone())
        .filter(|aria| aria["role"] == "Dialog" || aria["role"] == "AlertDialog")
        .collect()
}

fn reads(visual: &mut VisualTestContext, role: &str, words: &str) -> bool {
    let read = tree(visual);
    read.values().any(|node| {
        let aria = &node["aria"];
        aria["role"] == role && (aria["value"] == words || aria["label"] == words)
    })
}

#[gpui_kit::test]
fn a_question_says_its_title_and_what_it_is_about(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    let (mut visual, app) = chat(cx);
    show(&mut visual, &app, stop_recording);
    let question = node(&mut visual, "AlertDialog", "Stop ");
    let title = question["label"].as_str().unwrap().to_owned();
    let detail = tr("calls.record.stop_detail");
    assert_eq!(question["description"], detail);
    assert!(reads(&mut visual, "Heading", &title));
    assert!(reads(&mut visual, "Label", &detail));

    press(&mut visual, "Cancel", AccessibleAction::Click);
    assert_eq!(dialogs(&mut visual), Vec::<Value>::new());
}

#[gpui_kit::test]
fn every_kind_of_dialog_has_a_name(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    let kinds: [(Open, &str); 5] = [
        (quit, "Quit "),
        (change_picture, "Change picture"),
        (customize_reactions, "Customise your reactions"),
        (view_text, "setup.exe"),
        (open_captions_settings, "Captions settings"),
    ];
    for (open, name) in kinds {
        let (mut visual, app) = chat(cx);
        show(&mut visual, &app, open);
        node(&mut visual, "Dialog", name);
        assert_eq!(mute_controls(&mut visual), Vec::<Value>::new(), "{name}");
    }
}

#[gpui_kit::test]
fn a_question_over_a_dialog_is_read_beside_it(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    let (mut visual, app) = chat(cx);
    show(&mut visual, &app, customize_reactions);
    show(&mut visual, &app, stop_recording);
    assert_eq!(dialogs(&mut visual).len(), 2);
    assert_eq!(focused(&mut visual)["role"], "AlertDialog");
    visual.simulate_keystrokes("escape");
    collect(&mut visual, None);
    assert_eq!(nodes(&mut visual, "AlertDialog", "").len(), 0);
    assert_eq!(focused(&mut visual)["role"], "Dialog");
}

#[gpui_kit::test]
fn the_question_before_quitting_says_what_happens_to_the_call(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    let (mut visual, app) = chat(cx);
    show(&mut visual, &app, quit);
    let body = "You are still in a call. Quitting hangs up.";
    assert_eq!(dialogs(&mut visual)[0]["description"], body);
    assert!(reads(&mut visual, "Label", body));
}

#[gpui_kit::test]
fn what_is_missing_in_a_form_is_said(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    let (mut visual, app) = chat(cx);
    show(&mut visual, &app, join_with_id);
    let notes = |visual: &mut VisualTestContext| -> Vec<Value> {
        let nodes = tree(visual).into_values();
        nodes
            .filter(|node| node["aria"]["live"] == "Polite")
            .map(|node| node["aria"]["value"].clone())
            .collect()
    };
    let before = notes(&mut visual);
    visual.simulate_keystrokes("enter");
    collect(&mut visual, None);
    let problem = notes(&mut visual)
        .into_iter()
        .find(|note| !before.contains(note));
    assert_eq!(problem.expect("a note"), tr("calls.notice.bad_meeting_id"));
}
