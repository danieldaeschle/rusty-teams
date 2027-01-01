//! What the accessibility tree says about the list of activity.

use gpui_kit::{AccessibleAction, Entity, TestAppContext, VisualTestContext, px, size};
use serde_json::Value;

use super::agent_cards_speech_tests::live_texts;
use super::button_speech_tests::mute_controls;
use super::chat_list_speech_tests::{node, nodes, offers, press};
use crate::app_state::{AppState, Selection};
use crate::i18n::locale_test_lock;
use crate::layout_guard::frames::{collect, mount_with};
use crate::views::shortcuts::OpenActivity;

const MARK_READ: &str = "Mark as read, ";

pub(super) fn activity(cx: &mut TestAppContext) -> (VisualTestContext, Entity<AppState>) {
    activity_with(cx, false)
}

pub(super) fn activity_with(
    cx: &mut TestAppContext,
    proposals: bool,
) -> (VisualTestContext, Entity<AppState>) {
    let (handle, app) = mount_with(cx, proposals);
    let mut visual = VisualTestContext::from_window(handle, cx);
    visual.simulate_resize(size(px(1280.), px(900.)));
    visual.update(|window, _| window.activate_a11y_for_test());
    visual.dispatch_action(OpenActivity);
    collect(&mut visual, None);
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

#[gpui_kit::test]
fn the_activity_list_is_read_and_each_row_opens_at_a_press(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    let (mut visual, app) = activity(cx);
    assert_eq!(mute_controls(&mut visual), Vec::<Value>::new());
    for heading in ["Activity", "Today"] {
        node(&mut visual, "Heading", heading);
    }
    node(&mut visual, "Button", "Notification settings");
    let reply =
        "Priya Nair replied to message, Unread, Who is taking the review?, Atlas core team, ";
    let row = names(&mut visual, reply);
    assert_eq!(row.len(), 1);
    click(&mut visual, &row[0]);
    let opened = app.read_with(&visual, |state, _| state.selection.clone());
    assert_eq!(opened, Some(Selection::Chat("demo-chat-atlas".into())));
}

#[gpui_kit::test]
fn an_entry_is_marked_as_read_without_the_mouse(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    let (mut visual, _) = activity(cx);
    let unread = names(&mut visual, MARK_READ);
    assert!(!unread.is_empty());
    let headline = unread[0].strip_prefix(MARK_READ).unwrap();
    assert_eq!(
        names(&mut visual, &format!("{headline}, Unread, ")).len(),
        1
    );
    click(&mut visual, &unread[0]);
    assert!(names(&mut visual, &format!("{headline}, Unread, ")).is_empty());
    assert_eq!(names(&mut visual, &format!("{headline}, ")).len(), 1);
    node(&mut visual, "Button", "Mark all as read");
}

/// A screen reader goes from row to row without scrolling the list.
#[gpui_kit::test]
fn entries_far_below_the_screen_are_read_and_work(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    let (mut visual, app) = activity(cx);
    visual.simulate_resize(size(px(1280.), px(300.)));
    collect(&mut visual, None);
    let blocked = "Your message has been blocked, The account number of the supplier, ";
    let entry = names(&mut visual, blocked);
    assert_eq!(entry.len(), 1);
    assert_eq!(visual.debug_bounds("activity-row-demo-activity-9"), None);
    app.update(&mut visual, |state, _| state.selection = None);
    click(&mut visual, &entry[0]);
    let opened = app.read_with(&visual, |state, _| state.selection.clone());
    assert_eq!(opened, Some(Selection::Chat("demo-chat-release".into())));
}

#[gpui_kit::test]
fn the_filters_of_the_activity_say_which_one_is_on(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    let (mut visual, _) = activity(cx);
    assert_eq!(node(&mut visual, "Button", "All")["toggled"], "True");
    for entry in names(&mut visual, MARK_READ) {
        click(&mut visual, &entry);
    }
    click(&mut visual, "Unread");
    assert!(live_texts(&mut visual).any(|words| words == "Nothing unread"));
    assert_eq!(node(&mut visual, "Button", "All")["toggled"], "False");
    assert_eq!(node(&mut visual, "Button", "Unread")["toggled"], "True");

    assert!(names(&mut visual, "Reactions").is_empty());
    click(&mut visual, "More filters");
    click(&mut visual, "Reactions");
    assert!(!names(&mut visual, "Priya Nair +1 reacted to your message, ").is_empty());
}
