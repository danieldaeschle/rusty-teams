//! What the accessibility tree says in the pane that searches the open chat.

use std::time::Duration;

use gpui_kit::component::input::Enter;
use gpui_kit::{AccessibleAction, Entity, TestAppContext, VisualTestContext};
use serde_json::Value;

use super::button_speech_tests::mute_controls;
use super::chat_list_speech_tests::{node, nodes, offers, press, spoken_texts, tree};
use super::message_speech_tests::opened;
use crate::app_state::{AppEvent, AppState, Selection};
use crate::demo::RELEASE_CHAT;
use crate::i18n::locale_test_lock;
use crate::layout_guard::frames::collect;

const TITLE: &str = "Find in chat";

/// The search waits for a pause in the writing.
fn settle(visual: &mut VisualTestContext) {
    visual.run_until_parked();
    visual.executor().advance_clock(Duration::from_millis(300));
    visual.run_until_parked();
    collect(visual, None);
}

fn click(visual: &mut VisualTestContext, name: &str) {
    press(visual, name, AccessibleAction::Click);
    settle(visual);
}

fn key(visual: &mut VisualTestContext, key: &str) {
    visual.simulate_keystrokes(key);
    visual.run_until_parked();
    collect(visual, None);
}

fn focused(visual: &mut VisualTestContext) -> Value {
    let tree = visual.update(|window, _| window.debug_a11y_tree_json());
    let tree: Value = serde_json::from_str(&tree.expect("an accessibility tree")).unwrap();
    tree["nodes"][tree["gpui_focus"].as_str().expect("a focused node")]["aria"].clone()
}

/// By keyboard, as the list of messages has the same name.
fn open_menu_of_tabs(visual: &mut VisualTestContext) {
    for _ in 0..5 {
        key(visual, "tab");
        if focused(visual)["label"] == "Messages" {
            return key(visual, "enter");
        }
    }
    panic!("the button is not reached");
}

fn write(visual: &mut VisualTestContext, text: &str) {
    visual.simulate_input(text);
    settle(visual);
}

fn find_pane(cx: &mut TestAppContext) -> (VisualTestContext, Entity<AppState>) {
    let (mut visual, app) = opened(cx, Selection::Chat(RELEASE_CHAT.into()), 1280.);
    // Only the window in front says something by itself.
    visual.update(|window, _| window.activate_window());
    key(&mut visual, "ctrl-f");
    (visual, app)
}

/// The nodes that say these words by themselves: a text is said again only on a new one.
fn announced(visual: &mut VisualTestContext, words: &str) -> Vec<Value> {
    let nodes = tree(visual).into_values();
    let live = nodes.filter(|node| node["aria"]["live"] == "Polite");
    live.filter(|node| node["aria"]["value"] == words)
        .map(|node| node["accesskit_id"].clone())
        .collect()
}

/// The one announcement that starts with these words.
fn said(visual: &mut VisualTestContext, start: &str) -> String {
    let said = spoken_texts(visual);
    let mut fitting = said.iter().filter(|words| words.starts_with(start));
    let words = fitting
        .next()
        .unwrap_or_else(|| panic!("{start}: {said:?}"));
    assert_eq!(fitting.next(), None);
    words.clone()
}

fn found(visual: &mut VisualTestContext) -> Vec<Value> {
    let nodes = tree(visual).into_values();
    let is_hit = |node: &Value| node["element_id"].to_string().contains("find-hit-");
    nodes
        .filter(is_hit)
        .map(|node| node["aria"].clone())
        .collect()
}

#[gpui_kit::test]
fn a_search_says_how_much_it_found_and_each_message_that_enter_moves_to(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    let (mut visual, _) = find_pane(cx);
    node(&mut visual, "Heading", TITLE);
    write(&mut visual, "release");
    let count = found(&mut visual).len();
    assert!(count > 1);
    assert_eq!(
        announced(&mut visual, &format!("Results: {count}")).len(),
        1
    );
    assert_eq!(mute_controls(&mut visual), Vec::<Value>::new());

    // Not the key: only in a test it writes a line break too, which starts the search again.
    let step = |visual: &mut VisualTestContext| {
        visual.dispatch_action(Enter {
            secondary: false,
            shift: false,
        });
        collect(visual, None);
    };
    let messages_that_say_themselves = |visual: &mut VisualTestContext| {
        let nodes = tree(visual).into_values();
        nodes
            .filter(|node| node["element_id"].to_string().contains("jumped-to"))
            .map(|node| node["aria"]["value"].as_str().unwrap().to_owned())
            .collect::<Vec<_>>()
    };
    step(&mut visual);
    said(&mut visual, &format!("1 of {count}, "));
    let first = messages_that_say_themselves(&mut visual);
    step(&mut visual);
    said(&mut visual, &format!("2 of {count}, "));
    let second = messages_that_say_themselves(&mut visual);
    assert_eq!((first.len(), second.len()), (1, 1));
    assert_ne!(first, second);
    let current: Vec<Value> = found(&mut visual)
        .into_iter()
        .filter(|row| row["description"] == format!("2 of {count}"))
        .collect();
    assert_eq!(current.len(), 1);
    let hit = current[0]["label"].as_str().unwrap();
    press(&mut visual, hit, AccessibleAction::Click);
    assert_eq!(messages_that_say_themselves(&mut visual), second);
    assert_eq!(
        announced(&mut visual, &format!("Results: {count}")).len(),
        1
    );
}

#[gpui_kit::test]
fn a_press_on_a_found_message_goes_there(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    let (mut visual, app) = find_pane(cx);
    let mut events = visual.events(&app);
    write(&mut visual, "regression");
    let row = found(&mut visual)[0].clone();
    assert!(offers(&row, "Click"));
    let name = row["label"].as_str().unwrap().to_owned();
    click(&mut visual, &name);
    let jumps = std::iter::from_fn(|| events.try_recv().ok())
        .filter(|event| matches!(event, AppEvent::Jump))
        .count();
    assert_eq!(jumps, 1);
    let row = node(&mut visual, "Button", &name);
    assert!(row["description"].as_str().unwrap().starts_with("1 of "));
}

#[gpui_kit::test]
fn the_same_note_is_said_for_each_search(cx: &mut TestAppContext) {
    const NOTHING: &str = "We couldn't find any results in this chat";
    let _english = locale_test_lock();
    let (mut visual, _) = find_pane(cx);
    write(&mut visual, "zzz");
    assert_eq!(announced(&mut visual, NOTHING).len(), 1);
    write(&mut visual, "z");
    assert_eq!(announced(&mut visual, NOTHING).len(), 2);
}

#[gpui_kit::test]
fn the_filters_say_what_is_chosen(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    let (mut visual, _) = find_pane(cx);
    const MENTIONS: &str = "@Mentions";
    assert_eq!(node(&mut visual, "Button", MENTIONS)["toggled"], "False");
    click(&mut visual, MENTIONS);
    assert_eq!(node(&mut visual, "Button", MENTIONS)["toggled"], "True");
    click(&mut visual, MENTIONS);

    click(&mut visual, "Date");
    let today = node(&mut visual, "MenuItemCheckBox", "Today");
    assert_eq!(today["toggled"], "False");
    click(&mut visual, "Today");
    node(&mut visual, "Button", "Date, Today");
    click(&mut visual, "Date, Today");
    let today = node(&mut visual, "MenuItemCheckBox", "Today");
    assert_eq!(today["toggled"], "True");
}

#[gpui_kit::test]
fn own_dates_can_be_chosen(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    let (mut visual, _) = find_pane(cx);
    click(&mut visual, "Date");
    click(&mut visual, "From ");
    node(&mut visual, "Dialog", "From, Select a date");
    let today = chrono::Local::now().date_naive();
    let name = |day| app_base::format::weekday_long_date_label(day);
    let tomorrow = node(&mut visual, "Button", &name(today + chrono::Days::new(1)));
    assert_eq!(tomorrow["disabled"], true);
    assert!(spoken_texts(&mut visual).contains(&app_base::format::month_year_label(today)));
    click(&mut visual, &format!("{}, Today", name(today)));
    click(&mut visual, "Apply");
    let shown = app_base::format::date_label(today);
    let chip = node(&mut visual, "Button", "Date, ");
    assert!(chip["label"].as_str().unwrap().contains(&shown), "{chip}");
}

#[gpui_kit::test]
fn found_files_have_a_name_and_a_press(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    let (mut visual, _) = find_pane(cx);
    write(&mut visual, "release");
    open_menu_of_tabs(&mut visual);
    click(&mut visual, "Files");
    let file = node(
        &mut visual,
        "Button",
        "Release-Checklist-Q4.xlsx, Mara Lindqvist, ",
    );
    assert!(offers(&file, "Click"));
    assert_eq!(announced(&mut visual, "Results: 1").len(), 1);
    assert_eq!(mute_controls(&mut visual), Vec::<Value>::new());
}

#[gpui_kit::test]
fn the_close_button_closes_the_pane(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    let (mut visual, _) = find_pane(cx);
    click(&mut visual, "Close");
    assert!(nodes(&mut visual, "Heading", TITLE).is_empty());
}
