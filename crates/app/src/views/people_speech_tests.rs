//! What the accessibility tree says where people are picked, and in the list of a chat's participants.

use std::time::Duration;

use gpui_kit::{AccessibleAction, Entity, TestAppContext, VisualTestContext, px, size};
use serde_json::Value;

use super::button_speech_tests::mute_controls;
use super::chat_list_speech_tests::{change, node, nodes, offers, press, tree};
use super::message_speech_tests::opened;
use crate::app_state::{AppState, Selection};
use crate::demo::{RELEASE_CHAT, TOBIAS_ID};
use crate::i18n::locale_test_lock;
use crate::layout_guard::frames::collect;

fn click(visual: &mut VisualTestContext, name: &str) {
    press(visual, name, AccessibleAction::Click);
}

fn release_chat(cx: &mut TestAppContext) -> (VisualTestContext, Entity<AppState>) {
    opened(cx, Selection::Chat(RELEASE_CHAT.into()), 1280.)
}

fn new_chat(cx: &mut TestAppContext) -> VisualTestContext {
    let (mut visual, app) = release_chat(cx);
    change(&mut visual, &app, |state, cx| state.start_new_chat(cx));
    visual.run_until_parked();
    collect(&mut visual, None);
    visual
}

fn key(visual: &mut VisualTestContext, key: &str) {
    visual.simulate_keystrokes(key);
    visual.run_until_parked();
    collect(visual, None);
}

fn write(visual: &mut VisualTestContext, text: &str) {
    visual.simulate_input(text);
    visual.run_until_parked();
    collect(visual, None);
}

fn label(node: &Value) -> String {
    node["label"].as_str().unwrap_or_default().to_owned()
}

fn suggested(visual: &mut VisualTestContext) -> Vec<Value> {
    let mut rows = nodes(visual, "ListBoxOption", "");
    rows.sort_by_key(|row| row["position_in_set"].as_u64());
    rows
}

/// Writes a name and gives the suggestion for it. Nobody else in the window starts with it.
fn search(visual: &mut VisualTestContext, name: &str) -> Value {
    write(visual, name);
    let row = suggested(visual).remove(0);
    assert_eq!(name_of(&row), name);
    row
}

/// The first part of a label: the name of the person.
fn name_of(row: &Value) -> String {
    label(row).split(", ").next().unwrap().to_owned()
}

fn says(visual: &mut VisualTestContext, words: &str) -> bool {
    let read = tree(visual);
    read.values().any(|node| node["aria"]["value"] == words)
}

#[gpui_kit::test]
fn the_people_of_a_new_chat_are_read(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    let mut visual = new_chat(cx);
    node(&mut visual, "Heading", "You're starting a new conversation");
    node(&mut visual, "TextInput", "Enter name or email");
    let rows = suggested(&mut visual);
    let list = node(&mut visual, "ListBox", "Suggested");
    assert_eq!(list["size_of_set"], rows.len());
    assert!(rows.iter().all(|row| offers(row, "Click")), "{rows:?}");
    assert_eq!(rows[0]["selected"], true);
    assert!(says(&mut visual, &label(&rows[0])));

    key(&mut visual, "down");
    assert!(says(&mut visual, &label(&rows[1])));
    assert_eq!(suggested(&mut visual)[1]["selected"], true);
}

#[gpui_kit::test]
fn who_is_picked_and_taken_out_is_said(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    let mut visual = new_chat(cx);
    let first = name_of(&suggested(&mut visual)[0]);
    key(&mut visual, "enter");
    assert!(says(&mut visual, &format!("{first} added")));
    node(&mut visual, "Group", &first);
    // Enter goes on to the message now, so no suggestion is said.
    key(&mut visual, "down");
    for row in suggested(&mut visual) {
        assert_eq!(row["selected"], false);
        assert!(!says(&mut visual, &label(&row)));
    }
    visual.executor().advance_clock(Duration::from_secs(6));
    collect(&mut visual, None);
    assert!(!says(&mut visual, &format!("{first} added")));
    let next = search(&mut visual, "Lea Schneider");

    click(&mut visual, &label(&next));
    assert!(says(&mut visual, &format!("{} added", name_of(&next))));
    click(&mut visual, &format!("Remove {first}"));
    assert!(says(&mut visual, &format!("{first} removed")));
    assert!(nodes(&mut visual, "Button", &format!("Remove {first}")).is_empty());
    assert!(says(&mut visual, "No messages yet. Say hi."));

    write(&mut visual, "zzz");
    let nobody = tree(&mut visual)
        .into_values()
        .find(|node| node["aria"]["value"] == "No people found for \"zzz\"");
    assert_eq!(nobody.expect("a note")["aria"]["live"], "Polite");
    assert!(nodes(&mut visual, "ListBox", "").is_empty());
}

#[gpui_kit::test]
fn every_control_of_a_new_chat_has_a_name(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    let mut visual = new_chat(cx);
    key(&mut visual, "enter");
    let next = search(&mut visual, "Lea Schneider");
    click(&mut visual, &label(&next));
    for width in [1280., 700.] {
        visual.simulate_resize(size(px(width), px(900.)));
        collect(&mut visual, None);
        assert_eq!(mute_controls(&mut visual), Vec::<Value>::new());
    }
}

const GUESTS: std::ops::Range<usize> = 1..9;

/// The last one is somebody the demo has a chat with.
fn guest(index: usize) -> store::MemberRecord {
    let user_id = match index {
        8 => TOBIAS_ID.to_owned(),
        _ => format!("guest-{index}"),
    };
    store::MemberRecord {
        user_id: Some(user_id),
        display_name: format!("Guest {index}"),
    }
}

fn chat_of(state: &AppState) -> store::ChatRecord {
    let mut chats = state.sidebar.chats.iter();
    chats.find(|chat| chat.id == RELEASE_CHAT).unwrap().clone()
}

fn members(visual: &VisualTestContext, app: &Entity<AppState>) -> Vec<String> {
    app.read_with(visual, |state, _| {
        let names = chat_of(state).members.into_iter();
        names.map(|member| member.display_name).collect()
    })
}

/// The open list of a chat with more people than it has room for.
fn participants(cx: &mut TestAppContext) -> (VisualTestContext, Entity<AppState>) {
    let (mut visual, app) = release_chat(cx);
    change(&mut visual, &app, |state, cx| {
        let mut chat = chat_of(state);
        chat.members.extend(GUESTS.map(guest));
        state.store.upsert_chats(&[chat]).unwrap();
        state.reload_sidebar(cx);
    });
    click(&mut visual, "View and add participants");
    (visual, app)
}

#[gpui_kit::test]
fn the_participants_of_a_chat_are_read(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    let (mut visual, app) = participants(cx);
    node(&mut visual, "Heading", "People (13), Agents (1)");
    assert!(says(&mut visual, "Dana Demo, You, Available"));
    assert!(says(&mut visual, "Release Helper, Agent"));
    node(&mut visual, "Button", "Lea Schneider, Busy, Out of office");
    assert_eq!(mute_controls(&mut visual), Vec::<Value>::new());

    click(&mut visual, "Guest 8");
    app.read_with(&visual, |state, _| {
        let chat = Selection::Chat("demo-chat-tobias".into());
        assert_eq!(state.selection, Some(chat));
    });
}

#[gpui_kit::test]
fn a_press_takes_out_the_named_person_also_out_of_view(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    let (mut visual, app) = participants(cx);
    for index in [1, 8] {
        click(&mut visual, &format!("Remove Guest {index}"));
        click(&mut visual, "Remove");
        let left = members(&visual, &app);
        assert!(!left.contains(&format!("Guest {index}")), "{left:?}");
        click(&mut visual, "View and add participants");
    }
    assert_eq!(members(&visual, &app).len(), 11);

    click(&mut visual, "Add people");
    node(&mut visual, "TextInput", "Enter name or email");
    assert_eq!(mute_controls(&mut visual), Vec::<Value>::new());
}
