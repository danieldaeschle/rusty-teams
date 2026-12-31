//! What the accessibility tree says about the mentions, drafts, saved messages and reminders.

use gpui_kit::{AccessibleAction, Entity, TestAppContext, VisualTestContext, px, size};
use serde_json::Value;

use super::agent_cards_speech_tests::live_texts;
use super::button_speech_tests::mute_controls;
use super::chat_list_speech_tests::{node, nodes, offers, press};
use crate::app_state::{AppState, QuickView, Selection};
use crate::i18n::locale_test_lock;
use crate::layout_guard::frames::{collect, mount};

const ANNOUNCEMENTS: &str = "demo-chat-allhands";

fn quick_view(cx: &mut TestAppContext, view: QuickView) -> (VisualTestContext, Entity<AppState>) {
    let (handle, app) = mount(cx);
    let mut visual = VisualTestContext::from_window(handle, cx);
    visual.simulate_resize(size(px(1280.), px(900.)));
    visual.update(|window, _| window.activate_a11y_for_test());
    app.update(&mut visual, |state, cx| state.open_quick_view(view, cx));
    collect(&mut visual, None);
    assert_eq!(mute_controls(&mut visual), Vec::<Value>::new());
    (visual, app)
}

fn click(visual: &mut VisualTestContext, name: &str) {
    assert!(offers(&node(visual, "Button", name), "Click"), "{name}");
    press(visual, name, AccessibleAction::Click);
}

fn names(visual: &mut VisualTestContext, start: &str) -> Vec<String> {
    let found = nodes(visual, "Button", start).into_iter();
    found
        .map(|button| button["label"].as_str().unwrap().to_owned())
        .collect()
}

fn toggled(visual: &mut VisualTestContext, name: &str) -> bool {
    node(visual, "Button", name)["toggled"] == "True"
}

#[gpui_kit::test]
fn a_mention_is_read_and_opens_its_chat(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    let (mut visual, app) = quick_view(cx, QuickView::Mentions);
    node(&mut visual, "Heading", "Mentions: 2");
    let mention = "Lea Schneider, Dana please read the new vacation policy before Friday., \
                   All-hands announcements, 9:00 AM";
    click(&mut visual, mention);
    let opened = app.read_with(&visual, |state, _| state.selection.clone());
    assert_eq!(opened, Some(Selection::Chat(ANNOUNCEMENTS.into())));
}

#[gpui_kit::test]
fn a_view_without_rows_says_so(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    let (mut visual, _) = quick_view(cx, QuickView::Drafts);
    node(&mut visual, "Heading", "Drafts");
    let empty = "No drafts. Messages you start and do not send show up here.";
    assert!(live_texts(&mut visual).any(|text| text == empty));
}

#[gpui_kit::test]
fn a_saved_message_is_read_and_shown(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    let (mut visual, _) = quick_view(cx, QuickView::Saved);
    click(&mut visual, "Channel posts");
    assert!(toggled(&mut visual, "Channel posts"));
    let empty = "You have no saved channel messages.";
    assert!(live_texts(&mut visual).any(|text| text == empty));
    click(&mut visual, "Channel posts");

    let notes = names(
        &mut visual,
        "Release planning, Jonas Ortega, Release notes 0.2, ",
    );
    assert_eq!(notes.len(), 1);
    assert!(!toggled(&mut visual, &notes[0]));
    click(&mut visual, &notes[0]);
    assert!(toggled(&mut visual, &notes[0]));

    let unsave = names(
        &mut visual,
        "Unsave, Release planning, Jonas Ortega, Release",
    );
    click(&mut visual, &unsave[0]);
    assert!(names(&mut visual, &notes[0]).is_empty());
}

#[gpui_kit::test]
fn a_reminder_is_completed_without_the_mouse(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    let (mut visual, _) = quick_view(cx, QuickView::Reminders);
    node(&mut visual, "Heading", "Reminders: 1");
    let reminder = &nodes(&mut visual, "Button", "Jonas Ortega, ")[0];
    assert!(offers(reminder, "Click"));
    let complete = names(&mut visual, "Complete, Jonas Ortega, ");
    click(&mut visual, &complete[0]);
    assert!(nodes(&mut visual, "Button", "Jonas Ortega, ").is_empty());
    click(&mut visual, "Completed");
    let completed = names(&mut visual, "Jonas Ortega, ");
    assert!(completed[0].ends_with(", Release planning, Completed"));
}
