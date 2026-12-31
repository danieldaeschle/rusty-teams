//! What the accessibility tree says in the search field, on the results page and on the tabs of a
//! chat.

use gpui_kit::{AccessibleAction, Entity, TestAppContext, VisualTestContext, px, size};
use serde_json::Value;
use state::search_page::SearchTab;

use super::button_speech_tests::mute_controls;
use super::chat_list_speech_tests::{change, node, nodes, offers, press, spoken_texts, tree};
use super::message_speech_tests::opened;
use crate::app_state::{AppState, Selection};
use crate::demo::RELEASE_CHAT;
use crate::i18n::locale_test_lock;
use crate::layout_guard::frames::collect;
use crate::views::actions::OpenSwitcher;

fn click(visual: &mut VisualTestContext, name: &str) {
    press(visual, name, AccessibleAction::Click);
}

fn release_chat(cx: &mut TestAppContext, width: f32) -> (VisualTestContext, Entity<AppState>) {
    opened(cx, Selection::Chat(RELEASE_CHAT.into()), width)
}

fn settle(visual: &mut VisualTestContext) {
    visual.run_until_parked();
    collect(visual, None);
}

fn search_field(cx: &mut TestAppContext) -> (VisualTestContext, Entity<AppState>) {
    let (mut visual, app) = release_chat(cx, 1280.);
    visual.dispatch_action(OpenSwitcher);
    settle(&mut visual);
    (visual, app)
}

fn key(visual: &mut VisualTestContext, key: &str) {
    visual.simulate_keystrokes(key);
    settle(visual);
}

fn write(visual: &mut VisualTestContext, text: &str) {
    visual.simulate_input(text);
    settle(visual);
}

fn label(node: &Value) -> String {
    node["label"].as_str().unwrap_or_default().to_owned()
}

fn rows(visual: &mut VisualTestContext) -> Vec<Value> {
    let mut rows = nodes(visual, "ListBoxOption", "");
    rows.sort_by_key(|row| row["position_in_set"].as_u64());
    rows
}

fn labels(visual: &mut VisualTestContext, role: &str) -> Vec<String> {
    nodes(visual, role, "").iter().map(label).collect()
}

/// The highlighted row, which has to be the one that is said.
fn chosen_row(visual: &mut VisualTestContext) -> String {
    let chosen: Vec<Value> = rows(visual)
        .into_iter()
        .filter(|row| row["selected"] == true)
        .collect();
    assert_eq!(chosen.len(), 1, "{chosen:?}");
    let row = label(&chosen[0]);
    assert!(spoken_texts(visual).contains(&row), "{row:?} is not said");
    row
}

fn results(visual: &mut VisualTestContext, app: &Entity<AppState>, query: &str, tab: SearchTab) {
    change(visual, app, |state, cx| {
        state.open_search_page(query, tab, cx)
    });
    settle(visual);
}

/// The nodes that say these words by themselves: a text is said again only on a new one.
fn announced(visual: &mut VisualTestContext, words: &str) -> Vec<Value> {
    let nodes = tree(visual).into_values();
    let live = nodes.filter(|node| node["aria"]["live"] == "Polite");
    live.filter(|node| node["aria"]["value"] == words)
        .map(|node| node["accesskit_id"].clone())
        .collect()
}

#[gpui_kit::test]
fn the_search_field_says_what_enter_opens(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    let (mut visual, _) = search_field(cx);
    assert_eq!(nodes(&mut visual, "ListBox", "Results").len(), 1);
    assert_eq!(labels(&mut visual, "Heading").len(), 2);
    let earlier_search = "Search, release checklist";
    assert_eq!(nodes(&mut visual, "ListBoxOption", earlier_search).len(), 1);
    let first = chosen_row(&mut visual);
    key(&mut visual, "down");
    assert_ne!(chosen_row(&mut visual), first);

    write(&mut visual, "release");
    assert_eq!(
        chosen_row(&mut visual),
        "Release planning, Mara, Jonas, Priya, Lea"
    );
    let found = rows(&mut visual);
    assert!(found.iter().all(|row| offers(row, "Click")));
    let found: Vec<String> = found.iter().map(label).collect();
    for row in ["Releases, Platform", "See more messages for release"] {
        assert!(found.contains(&row.to_owned()), "{found:?}");
    }
    let message = "Tobias Klein: Release build 42 is green, deploying to staging now., Platform";
    assert!(
        found.iter().any(|row| row.starts_with(message)),
        "{found:?}"
    );
    assert_eq!(mute_controls(&mut visual), Vec::<Value>::new());
}

#[gpui_kit::test]
fn a_chip_of_the_search_field_says_that_it_is_chosen(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    let (mut visual, app) = search_field(cx);
    assert_eq!(node(&mut visual, "Button", "Files")["toggled"], "False");
    click(&mut visual, "Files");
    assert_eq!(node(&mut visual, "Button", "Files")["toggled"], "True");
    write(&mut visual, "release");
    let hint = "Press Enter to view all results".to_owned();
    assert!(spoken_texts(&mut visual).contains(&hint));

    key(&mut visual, "enter");
    let tab = app.read_with(&visual, |state, _| state.search_page.as_ref().unwrap().tab);
    assert_eq!(tab, SearchTab::Files);
}

#[gpui_kit::test]
fn a_press_on_a_found_chat_opens_it(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    let (mut visual, app) = search_field(cx);
    let open =
        |visual: &VisualTestContext| app.read_with(visual, |state, _| state.selection.clone());
    let before = open(&visual);
    click(&mut visual, "Atlas core team, Priya, Lea, Mara");
    settle(&mut visual);
    let from_the_field = open(&visual);
    assert_ne!(from_the_field, before);
    assert_eq!(nodes(&mut visual, "ListBox", ""), Vec::<Value>::new());

    results(&mut visual, &app, "release", SearchTab::All);
    click(&mut visual, "Release planning, Mara, Jonas, Priya, Lea");
    settle(&mut visual);
    assert_eq!(open(&visual), before);
}

#[gpui_kit::test]
fn every_tab_of_the_results_page_is_read(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    let (mut visual, app) = release_chat(cx, 1280.);
    let first_results = [
        (SearchTab::All, "Release planning, Mara, Jonas, Priya, Lea"),
        (
            SearchTab::Messages,
            "Dana Demo: Release notes draft, Dana Demo (You), ",
        ),
        (
            SearchTab::Files,
            "Release plan.docx, Created by Mara Lindqvist",
        ),
        (SearchTab::Channels, "Releases, Platform"),
        (SearchTab::Images, "Image, Mara Lindqvist, "),
    ];
    for (tab, result) in first_results {
        results(&mut visual, &app, "release", tab);
        let found = nodes(&mut visual, "Button", result);
        assert!(!found.is_empty(), "{tab:?}");
        assert!(found.iter().all(|row| offers(row, "Click")), "{tab:?}");
        assert_eq!(node(&mut visual, "Tab", &tab.label())["selected"], true);
        assert_eq!(mute_controls(&mut visual), Vec::<Value>::new(), "{tab:?}");
    }
    results(&mut visual, &app, "release", SearchTab::All);
    let sections = labels(&mut visual, "Heading");
    assert_eq!(sections, ["Group chats", "Messages", "Files", "Channels"]);
    click(&mut visual, "More messages");
    assert_eq!(node(&mut visual, "Tab", "Messages")["selected"], true);
}

#[gpui_kit::test]
fn each_search_says_how_much_it_found(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    let (mut visual, app) = release_chat(cx, 1280.);
    results(&mut visual, &app, "release", SearchTab::Files);
    assert_eq!(announced(&mut visual, "Results: 2").len(), 1);
    results(&mut visual, &app, "release", SearchTab::Messages);
    let nothing = "We couldn't find any results for 'release' with the applied filters.";
    click(&mut visual, "@Mentions");
    settle(&mut visual);
    let said = announced(&mut visual, nothing);
    assert_eq!(said.len(), 1);
    click(&mut visual, "Has attachment");
    settle(&mut visual);
    let said_next = announced(&mut visual, nothing);
    assert_eq!(said_next.len(), 1);
    assert_ne!(said, said_next);
}

#[gpui_kit::test]
fn each_tab_without_results_says_so(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    let (mut visual, app) = release_chat(cx, 1280.);
    let nothing = "We couldn't find any results for 'release'";
    results(&mut visual, &app, "release", SearchTab::People);
    let said = announced(&mut visual, nothing);
    assert_eq!(said.len(), 1);
    click(&mut visual, "Meetings");
    settle(&mut visual);
    let said_next = announced(&mut visual, nothing);
    assert_eq!(said_next.len(), 1);
    assert_ne!(said, said_next);
}

#[gpui_kit::test]
fn a_suggested_spelling_is_said_and_searched(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    let (mut visual, app) = release_chat(cx, 1280.);
    results(&mut visual, &app, "relase", SearchTab::Files);
    let question = "Did you mean release?";
    assert_eq!(announced(&mut visual, question).len(), 1);
    assert_eq!(labels(&mut visual, "Link"), ["release"]);
    click(&mut visual, "release");
    settle(&mut visual);
    assert_eq!(announced(&mut visual, "Results: 2").len(), 1);
    assert_eq!(labels(&mut visual, "Link"), Vec::<String>::new());
    let query = app.read_with(&visual, |state, _| {
        state.search_page.as_ref().unwrap().query.clone()
    });
    assert_eq!(query, "release");
}

#[gpui_kit::test]
fn a_filter_says_its_name_and_what_is_chosen(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    let (mut visual, app) = release_chat(cx, 1280.);
    results(&mut visual, &app, "release", SearchTab::Messages);
    click(&mut visual, "Type");
    settle(&mut visual);
    click(&mut visual, "Channel");
    settle(&mut visual);
    assert_eq!(nodes(&mut visual, "Button", "Type, Channel").len(), 1);

    assert_eq!(node(&mut visual, "Button", "@Mentions")["toggled"], "False");
    click(&mut visual, "@Mentions");
    settle(&mut visual);
    assert_eq!(node(&mut visual, "Button", "@Mentions")["toggled"], "True");
}

#[gpui_kit::test]
fn the_tabs_of_a_chat_are_read(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    let (mut visual, _) = release_chat(cx, 1280.);
    assert_eq!(nodes(&mut visual, "Button", "More: 3").len(), 1);
    visual.simulate_resize(size(px(2200.), px(900.)));
    settle(&mut visual);
    settle(&mut visual);
    let added = ["Release checklist", "Retro board", "Lunch poll"];
    assert_eq!(labels(&mut visual, "Link"), added);
    assert!(offers(&node(&mut visual, "Link", added[0]), "Click"));

    let shared = |visual: &mut VisualTestContext| node(visual, "Tab", "Shared")["selected"].clone();
    assert_eq!(shared(&mut visual), false);
    click(&mut visual, "Shared");
    settle(&mut visual);
    assert_eq!(shared(&mut visual), true);
}

#[gpui_kit::test]
fn a_wrong_link_for_a_new_tab_is_said_each_time(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    let (mut visual, _) = release_chat(cx, 1280.);
    click(&mut visual, "Add a tab");
    settle(&mut visual);
    let wrong = "That isn't a valid URL.";
    let mut said = Vec::new();
    for _ in 0..2 {
        click(&mut visual, "Add");
        settle(&mut visual);
        said.extend(announced(&mut visual, wrong));
    }
    assert_eq!(said.len(), 2);
    assert_ne!(said[0], said[1]);
}
