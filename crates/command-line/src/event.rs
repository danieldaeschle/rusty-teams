use clap::Subcommand;
use serde_json::{Value, json};

use crate::client::Client;
use crate::failure::Failure;
use crate::output::{Format, Printer, moment, text_of};

#[derive(Debug, Subcommand)]
pub enum EventVerb {
    /// Prints each event as it comes, until you stop it. With --output json there is no list to end.
    Watch {
        /// Only these. Without one, all allowed ones.
        #[arg(value_name = "CONVERSATION")]
        conversations: Vec<String>,
        /// The events to print, such as new_message or reaction_changed. At least one, can be there
        /// several times. Without one, the error names all there are.
        #[arg(long = "type", value_name = "TYPE")]
        types: Vec<String>,
    },
}

pub async fn event(verb: EventVerb, format: Format, printer: &mut Printer) -> Result<(), Failure> {
    let EventVerb::Watch {
        conversations,
        types,
    } = verb;
    if format == Format::Json {
        return Err(Failure::argument(
            "event watch never ends, so it has no json. Use --output jsonl",
        ));
    }
    let client = Client::new()?;
    let mut since = Value::Null;
    loop {
        let asked = json!({
            "since": since,
            "conversations": conversations,
            "types": types,
            // The first answer comes at once and says from where on.
            "timeout_seconds": since.is_null().then_some(0),
        });
        let mut answer = client.ask("event", "wait", &asked).await?;
        since = answer["since"].take();
        if let Value::Array(items) = answer["items"].take() {
            printer.items(items, line)?;
        }
    }
}

fn line(item: &Value) -> String {
    let who = match item["sender"].as_str() {
        Some(_) => format!("{}: ", text_of(item, "sender")),
        None => String::new(),
    };
    let what = ["preview", "outcome", "join_url", "state"]
        .into_iter()
        .map(|field| text_of(item, field))
        .find(|text| !text.is_empty())
        .unwrap_or_default();
    format!(
        "{}  {}  {who}{what}  {}",
        moment(item, "time"),
        text_of(item, "type"),
        text_of(item, "conversation_id"),
    )
}
