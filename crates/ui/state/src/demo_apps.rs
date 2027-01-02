//! Apps of the demo that are used from the message box and from a message.

use std::time::Duration;

use serde_json::{Value, json};
use teams_core::{ChatApp, CommandStep, ExtensionAnswer, ExtensionCard, apps_in_answer};

const ANSWER_DELAY: Duration = Duration::from_millis(250);
const ADAPTIVE: &str = "application/vnd.microsoft.card.adaptive";
const TASKS: [(&str, &str, &str); 4] = [
    ("Update the release notes", "In progress", "Jonas Ortega"),
    ("Fix the login on slow networks", "Open", "Mara Lindqvist"),
    ("Plan the team day in March", "Open", "Priya Raman"),
    (
        "Renew the certificate of the test server",
        "Done",
        "Lea Schneider",
    ),
];

pub fn apps() -> Vec<ChatApp> {
    let definition = |id: &str, name: &str, commands: Value| {
        json!({"id": id, "name": name, "validDomains": ["example.com"], "inputExtensions": [
            {"botId": format!("{id}-bot"), "commands": commands},
        ]})
    };
    apps_in_answer(&json!({"value": {"definitions": [
        definition("demo-app-tasks", "Task Board", json!([
            {
                "id": "find", "title": "Find a task", "type": "query", "initialRun": true,
                "context": ["compose"],
                "parameters": [{"name": "text", "title": "Search tasks"}],
            },
            {
                "id": "create", "title": "Create a task", "type": "action", "fetchTask": true,
                "context": ["compose", "message"],
            },
        ])),
        definition("demo-app-places", "Places", json!([
            {
                "id": "find", "title": "Find a place", "type": "query",
                "parameters": [{"name": "text", "title": "Search for a place"}],
            },
        ])),
    ]}}))
}

pub async fn answer(step: CommandStep) -> Result<ExtensionAnswer, String> {
    tokio::time::sleep(ANSWER_DELAY).await;
    Ok(match step {
        CommandStep::Search { typed, .. } => {
            let typed = typed.to_lowercase();
            let found = TASKS
                .iter()
                .filter(|(title, ..)| title.to_lowercase().contains(&typed));
            ExtensionAnswer::Cards {
                cards: found
                    .map(|(title, state, owner)| task(title, state, owner))
                    .collect(),
                grid: false,
            }
        }
        CommandStep::Open { .. } => teams_core::dialog_answer(&create_dialog()),
        CommandStep::Submit { data, .. } => {
            let title = data["title"].as_str().filter(|title| !title.is_empty());
            ExtensionAnswer::Cards {
                cards: vec![task(title.unwrap_or("New task"), "Open", "Dana Weber")],
                grid: false,
            }
        }
        CommandStep::Pick(_) => ExtensionAnswer::Nothing,
    })
}

fn task(title: &str, state: &str, owner: &str) -> ExtensionCard {
    ExtensionCard {
        content_type: ADAPTIVE.to_owned(),
        content: json!({
            "type": "AdaptiveCard",
            "version": "1.5",
            "body": [
                {"type": "TextBlock", "text": title, "weight": "Bolder", "size": "Medium", "wrap": true},
                {"type": "FactSet", "facts": [
                    {"title": "Status", "value": state},
                    {"title": "Assigned to", "value": owner},
                ]},
            ],
            "actions": [
                {"type": "Action.OpenUrl", "title": "Open the task", "url": "https://example.com/task"},
            ],
        }),
        preview: Some(json!({"title": title, "text": format!("{state}, {owner}")})),
    }
}

fn create_dialog() -> Value {
    json!({"task": {"type": "continue", "value": {
        "title": "Create a task",
        "width": 480,
        "height": 260,
        "card": {"contentType": ADAPTIVE, "content": {
            "type": "AdaptiveCard",
            "version": "1.5",
            "body": [
                {"type": "Input.Text", "id": "title", "label": "Title", "placeholder": "What is to do?"},
            ],
            "actions": [{"type": "Action.Submit", "title": "Create", "style": "positive"}],
        }},
    }}})
}
