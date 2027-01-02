//! What the accessibility tree says about the files of a chat or channel.

use gpui_kit::{AccessibleAction, TestAppContext, VisualTestContext, px, size};
use serde_json::Value;

use super::agent_cards_speech_tests::live_texts;
use super::button_speech_tests::mute_controls;
use super::chat_list_speech_tests::{node, nodes, offers, press, spoken_texts};
use super::message_speech_tests::opened;
use crate::app_state::Selection;
use crate::i18n::locale_test_lock;
use crate::layout_guard::frames::collect;

fn click(visual: &mut VisualTestContext, name: &str) {
    assert!(offers(&node(visual, "Button", name), "Click"), "{name}");
    press(visual, name, AccessibleAction::Click);
}

fn toggled(visual: &mut VisualTestContext, name: &str) -> bool {
    node(visual, "Button", name)["toggled"] == "True"
}

fn shared_tab(cx: &mut TestAppContext, selection: Selection) -> VisualTestContext {
    let (mut visual, _) = opened(cx, selection, 1280.);
    press(&mut visual, "Shared", AccessibleAction::Click);
    assert_eq!(mute_controls(&mut visual), Vec::<Value>::new());
    visual
}

fn chat() -> Selection {
    Selection::Chat("demo-chat-release".into())
}

fn channel() -> Selection {
    Selection::Channel("demo-channel-1-1".into())
}

#[gpui_kit::test]
fn what_was_shared_in_a_chat_is_read_and_leads_to_its_message(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    let mut visual = shared_tab(cx, chat());
    node(&mut visual, "Heading", "This week");
    let link = "https://example.com/build/42, Dana Demo";
    assert!(offers(&node(&mut visual, "Button", link), "Click"));

    click(&mut visual, "Files");
    assert!(toggled(&mut visual, "Files"));
    assert!(!toggled(&mut visual, "All"));
    assert!(nodes(&mut visual, "Button", link).is_empty());
    node(&mut visual, "Button", "Rollout-Plan.pdf, Mara Lindqvist");
    click(&mut visual, "All");
    click(
        &mut visual,
        "Go to message, Dana Demo, \u{201c}Build 42 is green, see pipeline.\u{201d}",
    );
    let said = live_texts(&mut visual).find(|words| words.contains("Build 42 is green"));
    assert!(said.is_some());
    assert!(nodes(&mut visual, "Button", link).is_empty());
}

/// A screen reader goes from row to row without scrolling the list.
#[gpui_kit::test]
fn what_is_below_the_screen_is_listed_too(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    let mut visual = shared_tab(cx, chat());
    let shared = "Go to message, ";
    let all = nodes(&mut visual, "Button", shared).len();
    visual.simulate_resize(size(px(1280.), px(300.)));
    collect(&mut visual, None);
    assert_eq!(nodes(&mut visual, "Button", shared).len(), all);
}

#[gpui_kit::test]
fn a_folder_of_a_channel_is_entered_and_left_without_the_mouse(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    let mut visual = shared_tab(cx, channel());
    assert!(toggled(&mut visual, "In library"));
    let root = "Platform / General";
    node(&mut visual, "Heading", root);
    click(&mut visual, "Specs, Folder, ");
    node(&mut visual, "Heading", "Specs");
    click(&mut visual, root);
    node(&mut visual, "Heading", root);

    click(&mut visual, "Name, Ascending");
    node(&mut visual, "Button", "Name, Descending");
    click(&mut visual, "In messages");
    assert!(toggled(&mut visual, "In messages"));
}

#[gpui_kit::test]
fn a_search_without_a_result_is_said(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    for (selection, search) in [
        (chat(), "Search shared items"),
        (channel(), "Filter this folder"),
    ] {
        let mut visual = shared_tab(cx, selection);
        click(&mut visual, search);
        node(&mut visual, "TextInput", search);
        visual.simulate_input("zzz");
        collect(&mut visual, None);
        assert!(live_texts(&mut visual).any(|words| { words == "We didn't find any matches." }));
    }
}

#[gpui_kit::test]
fn who_can_open_a_file_is_read(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    let mut visual = shared_tab(cx, channel());
    click(&mut visual, "More actions: Rollout-Plan.pdf");
    press(&mut visual, "Manage access", AccessibleAction::Click);
    node(&mut visual, "Heading", "Manage access");
    assert!(toggled(&mut visual, "People"));
    node(&mut visual, "TextInput", "Search displayed names");
    assert!(spoken_texts(&mut visual).contains(&"Alex Demo, Person".to_owned()));
    node(&mut visual, "Button", "Alex Demo: Can view");
}
