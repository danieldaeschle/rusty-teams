//! What the accessibility tree of the whole shell says about the app bar and the chat list.

use std::collections::HashSet;

use gpui_kit::{
    AccessibleAction, Entity, ScrollDelta, ScrollWheelEvent, TestAppContext, VisualTestContext,
    point, px, size,
};
use serde_json::Value;
use teams_core::{ChatSection, FolderChange};

use crate::app_state::{AppEvent, AppState, Selection};
use crate::data::PENDING_FOLDER_PREFIX;
use crate::i18n::locale_test_lock;
use crate::layout_guard::frames::{collect, mount};

const QUICK_VIEWS: &str = "quick-views";
const CUSTOMERS: &str = "demo-folder-customers";
const PLATFORM_CHANNEL: &str = "demo-channel-1-1";
const HIDDEN_TEAMS: &str = "Hidden teams";
const HIDDEN_TEAM: &str = "Archive 2025";
const HIDDEN_TEAM_CHANNEL: &str = "demo-channel-4-1";
const MENTIONED_CHANNEL: &str = "demo-channel-4-2";

/// The demo with teams below the chats and every folder open, in a window tall enough for all.
pub(super) fn combined_list(cx: &mut TestAppContext) -> (VisualTestContext, Entity<AppState>) {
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

/// The row a screen reader is on, as id and name.
pub(super) fn row_with_the_keyboard(visual: &mut VisualTestContext) -> (String, String) {
    visual.run_until_parked();
    let tree = visual
        .update(|window, _| window.debug_a11y_tree_json())
        .expect("an accessibility tree");
    let tree: Value = serde_json::from_str(&tree).unwrap();
    let at = tree["active_descendant_focus"].as_str().unwrap_or_default();
    let row = &tree["nodes"][at];
    let word = |word: &Value| word.as_str().unwrap_or_default().to_owned();
    (word(&row["accesskit_id"]), word(&row["aria"]["label"]))
}

/// Presses the key until it has no further effect.
pub(super) fn rows_until_the_end(
    visual: &mut VisualTestContext,
    key: &str,
) -> Vec<(String, String)> {
    let mut rows = vec![row_with_the_keyboard(visual)];
    loop {
        visual.simulate_keystrokes(key);
        let row = row_with_the_keyboard(visual);
        if rows.last() == Some(&row) {
            return rows;
        }
        rows.push(row);
    }
}

/// Walks from the first row to the last one.
fn walked_rows(visual: &mut VisualTestContext) -> Vec<(String, String)> {
    rows_until_the_end(visual, "alt-pageup");
    rows_until_the_end(visual, "up");
    rows_until_the_end(visual, "down")
}

#[gpui_kit::test]
fn the_arrow_keys_take_a_screen_reader_to_every_row(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    let (mut visual, app) = combined_list(cx);
    for (tab, combined) in [("ctrl-2", true), ("ctrl-3", false)] {
        change(&mut visual, &app, |state, cx| {
            state.set_chat_section(ChatSection::CombinedView, combined, cx)
        });
        visual.simulate_resize(size(px(1280.), px(3000.)));
        visual.simulate_keystrokes(tab);
        assert_eq!(row_with_the_keyboard(&mut visual).1, "");
        visual.simulate_keystrokes("ctrl-l");
        let rows = walked_rows(&mut visual);
        let met: HashSet<_> = rows.iter().map(|(id, _)| id.clone()).collect();
        assert_eq!(met.len(), rows.len(), "{rows:?}");
        let missed: Vec<_> = (tree(&mut visual).into_values())
            .filter(|node| node["aria"]["role"] == "TreeItem")
            .filter(|node| !met.contains(node["accesskit_id"].as_str().unwrap()))
            .collect();
        assert!(missed.is_empty(), "{tab} {combined}: {missed:?}");

        // A low window draws only the rows near it.
        visual.simulate_resize(size(px(1280.), px(600.)));
        assert_eq!(walked_rows(&mut visual), rows);
        visual.simulate_keystrokes("escape");
        assert_eq!(row_with_the_keyboard(&mut visual).1, "");
    }
}

#[gpui_kit::test]
fn a_screen_reader_keeps_a_row_when_its_own_one_goes(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    let (mut visual, app) = combined_list(cx);
    change(&mut visual, &app, |state, cx| {
        state.set_chat_section(ChatSection::CombinedView, false, cx)
    });
    visual.simulate_keystrokes("ctrl-2 ctrl-l");
    let chat = row_with_the_keyboard(&mut visual);
    visual.simulate_keystrokes("alt-q");
    let header = row_with_the_keyboard(&mut visual);
    // Only a collapsed section says how much is unread in it.
    assert!(
        header.1.starts_with("Favorites, Unread: "),
        "{chat:?} {header:?}"
    );

    // The favorite channel stays open in the other tab, so the focus stays on the list.
    change(&mut visual, &app, |state, cx| {
        state.select(Selection::Channel(PLATFORM_CHANNEL.into()), cx)
    });
    visual.simulate_keystrokes("ctrl-l ctrl-3");
    let team_row = row_with_the_keyboard(&mut visual);
    assert!(team_row.1.starts_with("General, Platform"), "{team_row:?}");
}

#[gpui_kit::test]
fn a_screen_reader_stays_near_a_team_that_is_collapsed_with_all_others(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    let (mut visual, _) = combined_list(cx);
    visual.simulate_keystrokes("ctrl-2 ctrl-l");
    let rows = rows_until_the_end(&mut visual, "down");
    assert!(rows.last().unwrap().1.starts_with(HIDDEN_TEAMS), "{rows:?}");
    visual.simulate_keystrokes("up");
    let channel = row_with_the_keyboard(&mut visual);
    visual.simulate_keystrokes("alt-q");
    let header = row_with_the_keyboard(&mut visual);
    assert!(
        header.1.starts_with("Teams and channels"),
        "{channel:?} {header:?}"
    );
}

#[gpui_kit::test]
fn a_screen_reader_goes_to_the_header_when_the_quick_views_are_collapsed(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    let (mut visual, app) = combined_list(cx);
    visual.simulate_keystrokes("ctrl-2 ctrl-l");
    let header = (rows_until_the_end(&mut visual, "up").pop()).expect("the first row");
    visual.simulate_keystrokes("down");
    let view = row_with_the_keyboard(&mut visual);
    assert_eq!(view.1, "Mentions");
    change(&mut visual, &app, |state, cx| {
        state.toggle_collapsed(QUICK_VIEWS, cx)
    });
    assert_eq!(row_with_the_keyboard(&mut visual).0, header.0);
}

#[gpui_kit::test]
fn a_screen_reader_stays_near_a_chat_that_newer_ones_push_out(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    let (mut visual, app) = combined_list(cx);
    change(&mut visual, &app, |state, cx| {
        state.set_chat_section(ChatSection::Muted, true, cx)
    });
    visual.simulate_keystrokes("ctrl-2 ctrl-l");
    let rows = walked_rows(&mut visual);
    let more = (rows.iter())
        .position(|(_, name)| name.starts_with("See more"))
        .unwrap_or_else(|| panic!("a section with hidden chats: {rows:?}"));
    for _ in more..rows.len() {
        visual.simulate_keystrokes("up");
    }
    let last_shown = row_with_the_keyboard(&mut visual);
    assert_eq!(last_shown, rows[more - 1]);
    change(&mut visual, &app, |state, cx| {
        let chats = &mut state.sidebar.chats;
        let named = |chat: &store::ChatRecord| chat.muted && last_shown.1.starts_with(&chat.title);
        let at = chats.iter().position(named).expect("the chat");
        let chat = chats.remove(at);
        chats.push(chat);
        cx.emit(AppEvent::Sidebar);
    });
    assert_eq!(row_with_the_keyboard(&mut visual), rows[more]);
}

#[gpui_kit::test]
fn a_screen_reader_keeps_its_row_when_the_list_is_scrolled(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    let (mut visual, _) = combined_list(cx);
    visual.simulate_resize(size(px(1280.), px(500.)));
    visual.simulate_keystrokes("ctrl-2 ctrl-l");
    rows_until_the_end(&mut visual, "alt-pageup");
    rows_until_the_end(&mut visual, "up");
    let first = row_with_the_keyboard(&mut visual);
    let list = visual.debug_bounds("shell/islands/sidebar").expect("list");
    visual.simulate_event(ScrollWheelEvent {
        position: list.center(),
        delta: ScrollDelta::Pixels(point(px(0.), px(-1200.))),
        ..Default::default()
    });
    collect(&mut visual, None);
    let quick = visual.debug_bounds("shell/islands/sidebar/list-cursor");
    assert!(
        quick.is_some_and(|ring| ring.bottom() < list.top()),
        "{quick:?}"
    );
    assert_eq!(row_with_the_keyboard(&mut visual), first);
}
