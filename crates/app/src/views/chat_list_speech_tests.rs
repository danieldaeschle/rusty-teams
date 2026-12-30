//! What the accessibility tree of the whole shell says about the app bar and the chat list.

use gpui_kit::{AccessibleAction, Entity, TestAppContext, VisualTestContext, px, size};
use serde_json::Value;
use teams_core::{ChatSection, FolderChange};

use crate::app_state::{AppEvent, AppState, Selection};
use crate::data::PENDING_FOLDER_PREFIX;
use crate::i18n::locale_test_lock;
use crate::layout_guard::frames::{collect, mount};

const CUSTOMERS: &str = "demo-folder-customers";
const PLATFORM_CHANNEL: &str = "demo-channel-1-1";
const HIDDEN_TEAMS: &str = "Hidden teams";
const HIDDEN_TEAM: &str = "Archive 2025";
const HIDDEN_TEAM_CHANNEL: &str = "demo-channel-4-1";
const MENTIONED_CHANNEL: &str = "demo-channel-4-2";

/// The demo with teams below the chats and every folder open, in a window tall enough for all.
fn combined_list(cx: &mut TestAppContext) -> (VisualTestContext, Entity<AppState>) {
    let (handle, app) = mount(cx);
    let mut visual = VisualTestContext::from_window(handle, cx);
    visual.simulate_resize(size(px(1280.), px(3000.)));
    visual.update(|window, cx| {
        window.activate_a11y_for_test();
        app.update(cx, |state, cx| {
            state.set_chat_section(ChatSection::CombinedView, true, cx);
            state.toggle_collapsed(CUSTOMERS, cx);
        });
    });
    collect(&mut visual, None);
    (visual, app)
}

pub(super) fn change(
    visual: &mut VisualTestContext,
    app: &Entity<AppState>,
    change: impl FnOnce(&mut AppState, &mut gpui_kit::Context<AppState>),
) {
    visual.update(|_, cx| app.update(cx, change));
    collect(visual, None);
}

/// Every node of the last frame by its id.
pub(super) fn tree(visual: &mut VisualTestContext) -> serde_json::Map<String, Value> {
    let tree = visual
        .update(|window, _| window.debug_a11y_tree_json())
        .expect("an accessibility tree");
    let tree: Value = serde_json::from_str(&tree).unwrap();
    tree["nodes"].as_object().expect("nodes").clone()
}

/// The nodes of this role whose label starts with `label`.
pub(super) fn nodes(visual: &mut VisualTestContext, role: &str, label: &str) -> Vec<Value> {
    let nodes = tree(visual);
    nodes
        .values()
        .map(|node| node["aria"].clone())
        .filter(|aria| aria["role"] == role)
        .filter(|aria| {
            let spoken = aria["label"].as_str();
            spoken.is_some_and(|spoken| spoken.starts_with(label))
        })
        .collect()
}

/// The texts that are nodes of their own, not the name of a control.
pub(super) fn spoken_texts(visual: &mut VisualTestContext) -> Vec<String> {
    let labels = tree(visual)
        .into_values()
        .filter(|node| node["aria"]["role"] == "Label");
    labels
        .map(|node| {
            node["aria"]["value"]
                .as_str()
                .unwrap_or_default()
                .to_owned()
        })
        .collect()
}

pub(super) fn node(visual: &mut VisualTestContext, role: &str, label: &str) -> Value {
    let mut found = nodes(visual, role, label);
    assert_eq!(found.len(), 1, "{role} {label:?}: {found:?}");
    found.remove(0)
}

pub(super) fn offers(node: &Value, action: &str) -> bool {
    let actions = node["on_action"].as_array();
    actions.is_some_and(|actions| actions.iter().any(|offered| offered == action))
}

#[gpui_kit::test]
fn the_chat_list_and_the_app_bar_are_read_out(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    let (mut visual, app) = combined_list(cx);

    let entry = node(&mut visual, "Tab", "Chat, Unread: ");
    assert_eq!(entry["selected"], true);
    assert_eq!(node(&mut visual, "Tab", "Activity")["selected"], false);
    assert_eq!(nodes(&mut visual, "Tree", "Chat").len(), 1);
    assert!(!nodes(&mut visual, "Button", "New chat").is_empty());

    let chat = node(
        &mut visual,
        "TreeItem",
        "Customer North - Operations, Unread: 2, Important, ",
    );
    assert_eq!(chat["selected"], false);
    assert_eq!(chat["level"], 1);
    assert!(offers(&chat, "Click"), "{chat}");
    let spoken = chat["label"].as_str().unwrap();
    assert!(spoken.contains("Access is enabled now"), "{spoken}");

    let team = node(&mut visual, "TreeItem", "Platform");
    assert_eq!(team["expanded"], true);
    let channel = node(&mut visual, "TreeItem", "Incidents, Unread, Mentions: 2, ");
    assert_eq!(channel["selected"], false);
    assert_eq!(channel["level"], 2);

    change(&mut visual, &app, |state, cx| {
        state.select(Selection::Chat("demo-chat-mara".into()), cx)
    });
    let open_chat = node(&mut visual, "TreeItem", "Mara Lindqvist, Available");
    assert_eq!(open_chat["selected"], true);
}

#[gpui_kit::test]
fn a_section_says_whether_it_is_open_and_what_it_hides(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    let (mut visual, app) = combined_list(cx);

    let open = node(&mut visual, "TreeItem", "Customers");
    assert_eq!(open["expanded"], true);
    assert!(offers(&open, "Collapse"), "{open}");

    change(&mut visual, &app, |state, cx| {
        state.toggle_collapsed(CUSTOMERS, cx)
    });
    let closed = node(&mut visual, "TreeItem", "Customers, Unread: 2");
    assert_eq!(closed["expanded"], false);
    assert!(offers(&closed, "Expand"), "{closed}");
}

pub(super) fn press(visual: &mut VisualTestContext, label: &str, action: AccessibleAction) {
    visual.update(|window, cx| window.request_a11y_action_for_test(label, action, cx));
    collect(visual, None);
}

#[gpui_kit::test]
fn a_press_of_the_screen_reader_opens_a_chat_and_folds_a_section(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    let (mut visual, app) = combined_list(cx);

    press(
        &mut visual,
        "Mara Lindqvist, Available",
        AccessibleAction::Click,
    );
    app.read_with(&visual, |state, _| {
        assert_eq!(
            state.selection,
            Some(Selection::Chat("demo-chat-mara".into()))
        )
    });

    let folded = |visual: &VisualTestContext| {
        app.read_with(visual, |state, _| state.collapsed.contains(CUSTOMERS))
    };
    for (action, expected) in [
        (AccessibleAction::Collapse, true),
        (AccessibleAction::Expand, false),
        (AccessibleAction::Click, true),
    ] {
        press(&mut visual, "Customers", action);
        assert_eq!(folded(&visual), expected, "{action:?}");
    }
}

#[gpui_kit::test]
fn requests_before_the_next_frame_end_in_the_state_the_last_one_asks_for(cx: &mut TestAppContext) {
    use AccessibleAction::{Click, Collapse, Expand};
    let _english = locale_test_lock();
    let (mut visual, app) = combined_list(cx);
    for (actions, folded) in [
        (&[Collapse, Collapse][..], true),
        (&[Expand, Expand], false),
        (&[Collapse, Click, Collapse], true),
        (&[Expand, Click, Expand], false),
        (&[Click, Collapse], true),
        (&[Click, Expand], false),
        (&[Collapse, Expand], false),
        (&[Expand, Collapse], true),
        (&[Collapse, Expand, Collapse], true),
    ] {
        visual.update(|window, cx| {
            for action in actions {
                window.request_a11y_action_for_test("Customers", *action, cx);
            }
        });
        collect(&mut visual, None);
        app.read_with(&visual, |state, _| {
            assert_eq!(state.collapsed.contains(CUSTOMERS), folded, "{actions:?}")
        });
    }
}

#[gpui_kit::test]
fn a_row_that_is_held_open_does_not_offer_to_close(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    let (mut visual, app) = combined_list(cx);
    let closes = |visual: &mut VisualTestContext, label: &str| {
        let row = node(visual, "TreeItem", label);
        assert_eq!(row["expanded"], true, "{row}");
        assert_eq!(offers(&row, "Expand"), offers(&row, "Collapse"), "{row}");
        offers(&row, "Collapse")
    };
    assert!(closes(&mut visual, "Platform"));

    press(&mut visual, "Unread", AccessibleAction::Click);
    assert!(!closes(&mut visual, "Platform"));
    press(&mut visual, "Unread", AccessibleAction::Click);

    press(&mut visual, HIDDEN_TEAMS, AccessibleAction::Expand);
    assert!(closes(&mut visual, HIDDEN_TEAMS));
    change(&mut visual, &app, |state, cx| {
        state.select(Selection::Channel(HIDDEN_TEAM_CHANNEL.into()), cx)
    });
    assert!(!closes(&mut visual, HIDDEN_TEAMS));
}

#[gpui_kit::test]
fn a_team_that_an_opened_channel_shows_again_can_be_closed_before_the_next_frame(
    cx: &mut TestAppContext,
) {
    use AccessibleAction::{Click, Collapse};
    let _english = locale_test_lock();
    let (mut visual, app) = combined_list(cx);
    visual.update(|window, cx| {
        window.request_a11y_action_for_test("Platform", Click, cx);
        app.update(cx, |state, cx| {
            state.select(Selection::Channel(PLATFORM_CHANNEL.into()), cx)
        });
        // After the list has opened the team again, but before it is drawn.
        window.defer(cx, |window, cx| {
            window.request_a11y_action_for_test("Platform", Collapse, cx)
        });
    });
    collect(&mut visual, None);
    let team = node(&mut visual, "TreeItem", "Platform");
    assert_eq!(team["expanded"], false, "{team}");
}

#[gpui_kit::test]
fn a_section_that_teams_is_still_creating_does_not_offer_to_close(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    let (mut visual, app) = combined_list(cx);
    change(&mut visual, &app, |state, cx| {
        let new = FolderChange::Create {
            name: "Suppliers".into(),
            emoji: None,
        };
        let id = format!("{PENDING_FOLDER_PREFIX}1");
        state.directory.apply_folder_change(&new, &id);
        cx.emit(AppEvent::Sidebar);
        cx.notify();
    });
    let section = node(&mut visual, "TreeItem", "Suppliers");
    assert_eq!(section["expanded"], true);
    assert!(!offers(&section, "Collapse"), "{section}");
}

#[gpui_kit::test]
fn a_filter_that_does_not_fit_the_others_is_reported_as_disabled(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    let (mut visual, _) = combined_list(cx);
    let meetings = node(&mut visual, "Button", "Meeting chats");
    assert_eq!(meetings["disabled"], Value::Null);
    assert!(offers(&meetings, "Click"), "{meetings}");

    press(&mut visual, "Chats", AccessibleAction::Click);
    let meetings = node(&mut visual, "Button", "Meeting chats");
    assert_eq!(meetings["disabled"], true);
    assert!(!offers(&meetings, "Click"), "{meetings}");
}

/// The button that shows on a chat row under the mouse.
#[gpui_kit::test]
fn a_chat_row_brings_no_button_that_does_nothing(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    let (mut visual, _) = combined_list(cx);
    let rows = nodes(&mut visual, "TreeItem", "").len();
    let nodes = tree(&mut visual);
    let unnamed = nodes
        .values()
        .filter(|node| node["aria"]["role"] == "Button" && node["aria"]["label"].is_null())
        .count();
    assert!(
        rows > 10 && unnamed < rows / 2,
        "{rows} rows, {unnamed} unnamed buttons"
    );
}

/// A hidden team with a mention is listed twice while the hidden teams are open. Two nodes with one
/// id panic here and lose the second row in a release build.
#[gpui_kit::test]
fn a_team_listed_twice_is_reported_twice(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    let (mut visual, app) = combined_list(cx);
    change(&mut visual, &app, |state, cx| {
        state.select(Selection::Channel(HIDDEN_TEAM_CHANNEL.into()), cx)
    });
    change(&mut visual, &app, |state, cx| {
        let hidden = state
            .sidebar
            .teams
            .iter_mut()
            .find(|entry| entry.team.name == HIDDEN_TEAM)
            .expect("the hidden demo team");
        hidden.hidden_channel_ids.push(MENTIONED_CHANNEL.into());
        cx.emit(AppEvent::Sidebar);
        cx.notify();
    });
    assert_eq!(nodes(&mut visual, "TreeItem", HIDDEN_TEAM).len(), 2);
}
