//! What the accessibility tree says about the agents: their settings page and the list of runs.

use std::time::Duration;

use agents::{AgentProfile, AgentSettings};
use gpui_kit::{AccessibleAction, Entity, TestAppContext, VisualTestContext};
use serde_json::Value;

use super::button_speech_tests::mute_controls;
use super::chat_list_speech_tests::{change, node, nodes, offers, press, tree};
use super::message_speech_tests::opened;
use crate::agents::runs::{AgentRunsEvent, StartRequest};
use crate::agents::runs_handle;
use crate::app_state::{AppState, Selection};
use crate::demo::RELEASE_CHAT;
use crate::i18n::locale_test_lock;
use crate::layout_guard::frames::collect;
use crate::settings_section::SettingsSection;

/// The chat behind the settings is part of the tree, with the names of its runs.
const WITHOUT_RUNS: &str = "demo-chat-atlas";

fn click(visual: &mut VisualTestContext, name: &str) {
    press(visual, name, AccessibleAction::Click);
}

fn update_settings(visual: &mut VisualTestContext, change: impl FnOnce(&mut AgentSettings)) {
    visual.update(|_, cx| {
        let runs = runs_handle(cx).expect("the agents");
        runs.update(cx, |runs, cx| runs.update_settings(change, cx));
    });
    collect(visual, None);
}

fn actions(visual: &mut VisualTestContext) -> Vec<String> {
    visual.update(|_, cx| {
        let runs = runs_handle(cx).expect("the agents").read(cx);
        let labels = runs.settings().actions.iter();
        labels.map(|action| action.label.clone()).collect()
    })
}

/// The id of the only button with this name.
fn id_of(visual: &mut VisualTestContext, name: &str) -> Value {
    let with_name = tree(visual)
        .into_values()
        .find(|node| node["aria"]["label"] == name);
    with_name.expect("a button with this name")["accesskit_id"].clone()
}

/// What is said by itself, with the id of its node: a text is said again only on a new one.
fn news(visual: &mut VisualTestContext) -> Vec<(String, Value)> {
    let live = tree(visual)
        .into_values()
        .filter(|node| node["aria"]["live"] == "Polite");
    live.map(|node| {
        let text = node["aria"]["value"].as_str().unwrap_or_default();
        (text.to_owned(), node["accesskit_id"].clone())
    })
    .collect()
}

/// The settings page with one agent of each kind, two actions and a session folder.
fn agents_page(cx: &mut TestAppContext) -> (VisualTestContext, Entity<AppState>) {
    let (mut visual, app) = opened(cx, Selection::Chat(WITHOUT_RUNS.into()), 1280.);
    update_settings(&mut visual, |settings| {
        settings.agents = vec![AgentProfile::claude_host(), AgentProfile::ollama()];
        settings.session_folders = vec!["~/.claude-work".into()];
    });
    change(&mut visual, &app, |state, cx| {
        state.open_settings(SettingsSection::Agents, cx)
    });
    (visual, app)
}

#[gpui_kit::test]
fn the_page_and_its_forms_have_named_controls(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    // The form of a chat agent asks for its models on the network thread.
    cx.executor().allow_parking();
    let (mut visual, _) = agents_page(cx);
    node(&mut visual, "Heading", "AGENTS");
    assert_eq!(mute_controls(&mut visual), Vec::<Value>::new());
    for (row, field) in [
        ("Claude Code", "Command"),
        ("Ollama", "Base URL"),
        ("Answer this", "Prompt"),
        ("~/.claude-work", "Session folder"),
    ] {
        let opens = node(&mut visual, "Group", row);
        assert!(offers(&opens, "Click"), "{row}");
        click(&mut visual, row);
        assert!(nodes(&mut visual, "Heading", "AGENTS").is_empty(), "{row}");
        node(&mut visual, "Group", field);
        assert_eq!(mute_controls(&mut visual), Vec::<Value>::new(), "{row}");
        click(&mut visual, "Back, Agents");
        node(&mut visual, "Heading", "AGENTS");
    }
}

#[gpui_kit::test]
fn an_action_moves_and_says_where_it_cannot(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    let (mut visual, _) = agents_page(cx);
    assert_eq!(actions(&mut visual), ["Answer this", "Build this"]);
    let up = node(&mut visual, "Button", "Move up, Answer this");
    assert_eq!(up["disabled"], true);
    click(&mut visual, "Move up, Answer this");
    assert_eq!(actions(&mut visual), ["Answer this", "Build this"]);

    const DOWN: &str = "Move down, Answer this";
    let before = id_of(&mut visual, DOWN);
    click(&mut visual, DOWN);
    assert_eq!(actions(&mut visual), ["Build this", "Answer this"]);
    assert_eq!(node(&mut visual, "Button", DOWN)["disabled"], true);
    // The screen reader stays on the action it moved.
    assert_eq!(id_of(&mut visual, DOWN), before);
}

#[gpui_kit::test]
fn two_presses_at_once_delete_one_folder(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    let (mut visual, _) = agents_page(cx);
    update_settings(&mut visual, |settings| {
        settings.session_folders = vec!["~/first".into(), "~/second".into()]
    });
    visual.update(|window, cx| {
        for _ in 0..2 {
            window.request_a11y_action_for_test("Delete, ~/first", AccessibleAction::Click, cx);
        }
    });
    collect(&mut visual, None);
    assert!(nodes(&mut visual, "Group", "~/first").is_empty());
    node(&mut visual, "Group", "~/second");
}

#[gpui_kit::test]
fn the_next_folder_does_not_take_the_button_of_a_deleted_one(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    let (mut visual, _) = agents_page(cx);
    update_settings(&mut visual, |settings| {
        settings.session_folders = vec!["~/first".into(), "~/second".into()]
    });
    let before = id_of(&mut visual, "Delete, ~/second");
    click(&mut visual, "Delete, ~/first");
    assert_eq!(id_of(&mut visual, "Delete, ~/second"), before);
}

#[gpui_kit::test]
fn the_second_of_two_actions_with_one_id_moves(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    let (mut visual, _) = agents_page(cx);
    update_settings(&mut visual, |settings| {
        settings.actions[1].id = settings.actions[0].id.clone()
    });
    const UP: &str = "Move up, Build this";
    let before = id_of(&mut visual, UP);
    // Two presses before the page is drawn again.
    visual.update(|window, cx| {
        for _ in 0..2 {
            window.request_a11y_action_for_test(UP, AccessibleAction::Click, cx);
        }
    });
    collect(&mut visual, None);
    assert_eq!(actions(&mut visual), ["Build this", "Answer this"]);
    assert_eq!(id_of(&mut visual, UP), before);
}

/// A settings file that was edited by hand.
#[gpui_kit::test]
fn actions_and_folders_that_are_there_twice_are_read(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    let (mut visual, _) = agents_page(cx);
    update_settings(&mut visual, |settings| {
        settings.actions[1] = settings.actions[0].clone();
        settings.agents[1] = settings.agents[0].clone();
        settings.session_folders = vec!["~/first".into(), "~/first".into()];
    });
    for row in ["Answer this", "Claude Code, ", "~/first"] {
        assert_eq!(nodes(&mut visual, "Group", row).len(), 2, "{row}");
    }
}

#[gpui_kit::test]
fn the_switches_say_what_they_are_for_and_turn(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    let (mut visual, _) = agents_page(cx);

    const RESUME: &str = "Resume interrupted runs";
    let switch = node(&mut visual, "Switch", RESUME);
    let was_on = switch["toggled"] == "True";
    assert!(!switch["description"].as_str().unwrap().is_empty());
    click(&mut visual, RESUME);
    let is_on = node(&mut visual, "Switch", RESUME)["toggled"] == "True";
    assert_ne!(is_on, was_on);

    click(&mut visual, "Answer this");
    const ASK: &str = "Ask for extra instructions";
    assert_eq!(node(&mut visual, "Switch", ASK)["toggled"], "False");
    click(&mut visual, ASK);
    assert_eq!(node(&mut visual, "Switch", ASK)["toggled"], "True");
}

#[gpui_kit::test]
fn what_is_wrong_and_what_a_test_finds_is_said(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    let (mut visual, _) = agents_page(cx);
    click(&mut visual, "Claude Code");
    update_settings(&mut visual, |settings| settings.agents[0].command.clear());
    let problem = news(&mut visual);
    assert_eq!(problem.len(), 1, "{problem:?}");
    let mut results = Vec::new();
    for _ in 0..2 {
        click(&mut visual, "Test");
        let mut said = news(&mut visual);
        said.retain(|said| said != &problem[0]);
        assert_eq!(said.len(), 1, "{said:?}");
        assert_eq!(said[0].0, "The command is empty");
        results.extend(said);
    }
    assert_ne!(results[0].1, results[1].1);

    update_settings(&mut visual, |settings| {
        settings.agents[0].command = AgentProfile::claude_host().command
    });
    click(&mut visual, "Back, Agents");
    click(&mut visual, "Claude Code");
    assert_eq!(news(&mut visual), []);
}

#[gpui_kit::test]
fn each_search_for_agents_says_its_result(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    let (mut visual, app) = agents_page(cx);
    assert_eq!(news(&mut visual), []);
    let mut results = Vec::new();
    for _ in 0..2 {
        click(&mut visual, "Scan again");
        let said = news(&mut visual);
        assert_eq!(said.len(), 1, "{said:?}");
        results.extend(said);
    }
    assert_ne!(results[0].1, results[1].1);
    for page in [SettingsSection::General, SettingsSection::Agents] {
        change(&mut visual, &app, |state, cx| state.open_settings(page, cx));
    }
    assert_eq!(news(&mut visual), []);
}

#[gpui_kit::test]
fn the_list_of_runs_is_read(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    let (mut visual, _) = opened(cx, Selection::Chat(RELEASE_CHAT.into()), 1280.);
    click(&mut visual, "Agents");
    node(&mut visual, "Heading", "Running");
    let run = "Answer this - Release, Done - reply proposed";
    assert!(offers(&node(&mut visual, "Button", run), "Click"));
    node(
        &mut visual,
        "Button",
        "Build this - Release, Failed, claude exited 1",
    );
    assert_eq!(mute_controls(&mut visual), Vec::<Value>::new());
}

/// The dialog that asks before an agent starts, for a message of the open chat.
fn start_dialog(cx: &mut TestAppContext, agent: AgentProfile) -> VisualTestContext {
    let (mut visual, _) = opened(cx, Selection::Chat(RELEASE_CHAT.into()), 1280.);
    update_settings(&mut visual, |settings| {
        settings.actions[0].agent_id = agent.id.clone();
        settings.agents = vec![agent];
    });
    visual.update(|_, cx| {
        let runs = runs_handle(cx).expect("the agents");
        let request = StartRequest {
            action_id: "answer-this".into(),
            conversation_id: RELEASE_CHAT.into(),
            message_id: "m1".into(),
        };
        runs.update(cx, |_, cx| cx.emit(AgentRunsEvent::StartRequested(request)));
    });
    visual.run_until_parked();
    collect(&mut visual, None);
    visual
}

fn number_of_runs(visual: &mut VisualTestContext) -> usize {
    visual.update(|_, cx| {
        let runs = runs_handle(cx).expect("the agents").read(cx);
        runs.recent(usize::MAX).len()
    })
}

#[gpui_kit::test]
fn the_dialog_that_starts_an_agent_is_read(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    let mut visual = start_dialog(cx, AgentProfile::claude_host());
    let dialog = node(&mut visual, "Dialog", "Answer this");
    let about = dialog["description"].as_str().unwrap();
    assert!(about.starts_with("Claude Code, "), "{about}");
    node(&mut visual, "Heading", "Answer this");
    node(
        &mut visual,
        "MultilineTextInput",
        "Extra instructions (optional)",
    );
    node(&mut visual, "Button", "Working dir, ~/.rusty-teams/answer");
    assert_eq!(mute_controls(&mut visual), Vec::<Value>::new());

    click(&mut visual, "Session, New session");
    let new = node(&mut visual, "MenuItemCheckBox", "New session");
    assert_eq!(new["toggled"], "True");
}

#[gpui_kit::test]
fn the_prompt_of_an_agent_opens_and_closes_with_a_press(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    let mut visual = start_dialog(cx, AgentProfile::claude_host());
    let prompts = |visual: &mut VisualTestContext| {
        let texts = tree(visual).into_values();
        texts
            .filter(|node| {
                node["element_id"]
                    .to_string()
                    .contains("agent-dialog-prompt\\")
            })
            .filter(|node| !node["aria"]["value"].as_str().unwrap_or("").is_empty())
            .count()
    };
    let expanded =
        |visual: &mut VisualTestContext| node(visual, "Button", "Show prompt")["expanded"].clone();
    assert_eq!(
        (prompts(&mut visual), expanded(&mut visual)),
        (0, false.into())
    );
    click(&mut visual, "Show prompt");
    assert_eq!(
        (prompts(&mut visual), expanded(&mut visual)),
        (1, true.into())
    );
    // Asked twice to collapse, it stays closed.
    visual.update(|window, cx| {
        for _ in 0..2 {
            window.request_a11y_action_for_test("Show prompt", AccessibleAction::Collapse, cx);
        }
    });
    collect(&mut visual, None);
    assert_eq!(
        (prompts(&mut visual), expanded(&mut visual)),
        (0, false.into())
    );
    click(&mut visual, "Cancel");
    assert!(nodes(&mut visual, "Dialog", "").is_empty());
}

#[gpui_kit::test]
fn two_presses_at_once_start_one_agent(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    cx.executor().allow_parking();
    let mut visual = start_dialog(cx, AgentProfile::default());
    let before = number_of_runs(&mut visual);
    visual.update(|window, cx| {
        for _ in 0..2 {
            window.request_a11y_action_for_test("Allow and start", AccessibleAction::Click, cx);
        }
    });
    // A run waits for the MCP server, which the test does not have, and then starts without it.
    for _ in 0..6 {
        visual.executor().advance_clock(Duration::from_secs(1));
        visual.run_until_parked();
    }
    assert_eq!(number_of_runs(&mut visual), before + 1);
}
