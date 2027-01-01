//! Commands an app offers in the message box and on a message: a search whose result goes into the
//! message as a card, or an action with a dialog.

use serde_json::{Map, Value, json};

use crate::cards::{InvokeRequest, InvokeResponse, bot_guid, parse_task};

pub const PAGE_SIZE: usize = 25;
const CARD_MARK_TYPE: &str = "http://schema.skype.com/InputExtension";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CommandKind {
    Search,
    Action,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CommandPlace {
    Compose,
    Message,
}

impl CommandPlace {
    fn wire(self) -> &'static str {
        match self {
            CommandPlace::Compose => "compose",
            CommandPlace::Message => "message",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommandParameter {
    pub name: String,
    pub title: String,
    pub description: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AppCommand {
    pub bot_id: String,
    pub id: String,
    pub title: String,
    pub description: Option<String>,
    pub kind: CommandKind,
    /// Empty when the app names none: then it stands in the message box.
    places: Vec<String>,
    /// Search at once, before anything is typed.
    pub initial_run: bool,
    pub parameters: Vec<CommandParameter>,
}

impl AppCommand {
    pub fn stands_in(&self, place: CommandPlace) -> bool {
        if self.places.is_empty() {
            return place == CommandPlace::Compose;
        }
        let place = place.wire();
        self.places
            .iter()
            .any(|known| known.eq_ignore_ascii_case(place))
    }
}

/// The commands of an app definition, as the app lists carry them.
pub(crate) fn app_commands(definition: &Value) -> Vec<AppCommand> {
    let list = |value: &Value| value.as_array().cloned().unwrap_or_default();
    list(&definition["inputExtensions"])
        .iter()
        .filter_map(|extension| Some((extension["botId"].as_str()?, extension)))
        .flat_map(|(bot_id, extension)| {
            list(&extension["commands"])
                .iter()
                .filter_map(|command| app_command(bot_id, command))
                .collect::<Vec<_>>()
        })
        .collect()
}

fn text(value: &Value, key: &str) -> Option<String> {
    value[key]
        .as_str()
        .filter(|text| !text.is_empty())
        .map(str::to_owned)
}

fn app_command(bot_id: &str, command: &Value) -> Option<AppCommand> {
    let items = |key: &str| command[key].as_array().into_iter().flatten();
    let is_action = command["type"]
        .as_str()
        .is_some_and(|kind| kind.eq_ignore_ascii_case("action"));
    Some(AppCommand {
        bot_id: bot_guid(bot_id).to_owned(),
        id: text(command, "id")?,
        title: text(command, "title")?,
        description: text(command, "description"),
        kind: match is_action {
            true => CommandKind::Action,
            false => CommandKind::Search,
        },
        places: items("context")
            .filter_map(|place| place.as_str().map(str::to_owned))
            .collect(),
        initial_run: command["initialRun"].as_bool().unwrap_or_default(),
        parameters: items("parameters")
            .filter_map(|parameter| {
                let name = text(parameter, "name")?;
                Some(CommandParameter {
                    title: text(parameter, "title").unwrap_or_else(|| name.clone()),
                    description: text(parameter, "description"),
                    name,
                })
            })
            .collect(),
    })
}

/// Who asks from which conversation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommandCaller {
    pub app_id: String,
    pub conversation_id: String,
    pub display_name: String,
}

impl CommandCaller {
    fn invoke(&self, command: &AppCommand, name: &str, value: Value) -> InvokeRequest {
        InvokeRequest {
            bot_id: command.bot_id.clone(),
            app_id: self.app_id.clone(),
            name: Some(name.to_owned()),
            value,
            display_name: self.display_name.clone(),
            server_message_id: None,
            client_message_id: None,
            conversation_id: self.conversation_id.clone(),
        }
    }

    /// Without a text it is the first search of a command with `initial_run`.
    pub fn search(&self, command: &AppCommand, typed: &str, skip: usize) -> InvokeRequest {
        let parameters = match (typed.trim(), command.parameters.first()) {
            ("", _) if command.initial_run => json!([{"name": "initialRun", "value": "true"}]),
            (typed, Some(parameter)) => json!([{"name": parameter.name, "value": typed}]),
            (_, None) => json!([]),
        };
        let value = json!({
            "commandId": command.id,
            "parameters": parameters,
            "queryOptions": {"skip": skip, "count": PAGE_SIZE},
        });
        self.invoke(command, "composeExtension/query", value)
    }

    /// `picked` is what the result's card names in its `tap`.
    pub fn pick(&self, command: &AppCommand, picked: Value) -> InvokeRequest {
        self.invoke(command, "composeExtension/selectItem", picked)
    }

    /// `message` is the message the action was chosen on.
    pub fn open_action(
        &self,
        command: &AppCommand,
        place: CommandPlace,
        message: Option<&Value>,
        theme: &str,
    ) -> InvokeRequest {
        let value = action_value(command, place, message, theme);
        self.invoke(command, "composeExtension/fetchTask", Value::Object(value))
    }

    pub fn submit_action(
        &self,
        command: &AppCommand,
        place: CommandPlace,
        message: Option<&Value>,
        theme: &str,
        data: Value,
    ) -> InvokeRequest {
        let mut value = action_value(command, place, message, theme);
        value.insert("data".to_owned(), data);
        let value = Value::Object(value);
        self.invoke(command, "composeExtension/submitAction", value)
    }
}

fn action_value(
    command: &AppCommand,
    place: CommandPlace,
    message: Option<&Value>,
    theme: &str,
) -> Map<String, Value> {
    let mut value = Map::new();
    value.insert("commandId".to_owned(), json!(command.id));
    value.insert("commandContext".to_owned(), json!(place.wire()));
    value.insert("context".to_owned(), json!({"theme": theme}));
    if let Some(message) = message {
        value.insert("messagePayload".to_owned(), message.clone());
    }
    value
}

/// A card an app gives out, with the smaller one its list shows.
#[derive(Debug, Clone, PartialEq)]
pub struct ExtensionCard {
    pub content_type: String,
    pub content: Value,
    pub preview: Option<Value>,
}

impl ExtensionCard {
    /// What the app wants to hear before it gives out the final card.
    pub fn picked(&self) -> Option<&Value> {
        [Some(&self.content), self.preview.as_ref()]
            .into_iter()
            .flatten()
            .map(|card| &card["tap"])
            .find(|tap| tap["type"] == "invoke")
            .map(|tap| &tap["value"])
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum ExtensionAnswer {
    Cards {
        cards: Vec<ExtensionCard>,
        grid: bool,
    },
    Message(String),
    /// A page to sign in or set the app up at, with the button's words.
    SignIn {
        url: String,
        title: Option<String>,
    },
    Dialog(InvokeResponse),
    Nothing,
}

pub fn parse_answer(body: &Value) -> ExtensionAnswer {
    if let Some(task) = body.get("task") {
        return match parse_task(task) {
            InvokeResponse::Empty => ExtensionAnswer::Nothing,
            dialog => ExtensionAnswer::Dialog(dialog),
        };
    }
    let result = &body["composeExtension"];
    match result["type"].as_str() {
        Some("result") => ExtensionAnswer::Cards {
            cards: result["attachments"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(extension_card)
                .collect(),
            grid: result["attachmentLayout"] == "grid",
        },
        Some("message") => {
            text(result, "text").map_or(ExtensionAnswer::Nothing, ExtensionAnswer::Message)
        }
        Some("auth" | "config") => {
            let action = &result["suggestedActions"]["actions"][0];
            text(action, "value")
                .filter(|url| url.starts_with("https://"))
                .map_or(ExtensionAnswer::Nothing, |url| ExtensionAnswer::SignIn {
                    url,
                    title: text(action, "title"),
                })
        }
        _ => ExtensionAnswer::Nothing,
    }
}

fn extension_card(attachment: &Value) -> Option<ExtensionCard> {
    let content = |card: &Value| match &card["content"] {
        Value::String(text) => serde_json::from_str(text).ok(),
        Value::Null => None,
        content => Some(content.clone()),
    };
    Some(ExtensionCard {
        content_type: text(attachment, "contentType")?,
        content: content(attachment)?,
        preview: content(&attachment["preview"]),
    })
}

/// The place of a card in the text of a message, which names the card in its `cards` property.
pub fn card_mark(card_id: &str) -> String {
    format!(
        r#"<span class="inline-compose-card" itemid="{card_id}" itemscope="" itemtype="{CARD_MARK_TYPE}"><span content="{card_id}" itemprop="cardId"></span></span>"#
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn commands() -> Vec<AppCommand> {
        app_commands(
            &json!({"inputExtensions": [{"botId": "28:bot", "commands": [
                {"id": "find", "title": "Find", "initialRun": true,
                 "parameters": [{"name": "text", "title": "Search tasks"}]},
                {"id": "create", "title": "Create", "type": "Action", "context": ["Message"]},
                {"id": "nameless"},
            ]}]}),
        )
    }

    #[test]
    fn a_command_stands_where_its_app_says() {
        let commands = commands();
        let [find, create] = commands.as_slice() else {
            panic!("{commands:?}");
        };
        assert_eq!(
            (find.kind, create.kind),
            (CommandKind::Search, CommandKind::Action)
        );
        assert_eq!(find.bot_id, "bot");
        assert!(find.stands_in(CommandPlace::Compose) && !find.stands_in(CommandPlace::Message));
        assert!(
            !create.stands_in(CommandPlace::Compose) && create.stands_in(CommandPlace::Message)
        );
    }

    #[test]
    fn answers_become_results_a_dialog_a_text_or_a_sign_in() {
        let cards = json!({"composeExtension": {
            "type": "result", "attachmentLayout": "grid", "attachments": [
                {"contentType": "application/vnd.microsoft.card.thumbnail",
                 "content": "{\"title\":\"One\"}",
                 "preview": {"content": {"tap": {"type": "invoke", "value": {"id": 1}}}}},
                {"contentType": "without content"},
            ],
        }});
        let ExtensionAnswer::Cards { cards, grid } = parse_answer(&cards) else {
            panic!("no results");
        };
        assert!(grid);
        assert_eq!(cards.len(), 1);
        assert_eq!(cards[0].content, json!({"title": "One"}));
        assert_eq!(cards[0].picked(), Some(&json!({"id": 1})));

        let sign_in = |url: &str| {
            parse_answer(
                &json!({"composeExtension": {"type": "auth", "suggestedActions": {
                "actions": [{"type": "openUrl", "title": "Sign in", "value": url}]}}}),
            )
        };
        assert_eq!(
            sign_in("https://example.com/auth"),
            ExtensionAnswer::SignIn {
                url: "https://example.com/auth".to_owned(),
                title: Some("Sign in".to_owned()),
            }
        );
        assert_eq!(sign_in("file:///etc/passwd"), ExtensionAnswer::Nothing);
        let text = json!({"composeExtension": {"type": "message", "text": "Not found"}});
        let words = ExtensionAnswer::Message("Not found".to_owned());
        assert_eq!(parse_answer(&text), words);
        let dialog = json!({"task": {"type": "message", "value": "Saved"}});
        assert!(matches!(parse_answer(&dialog), ExtensionAnswer::Dialog(_)));
        assert_eq!(parse_answer(&json!({})), ExtensionAnswer::Nothing);
    }
}
