use clap::Subcommand;
use serde_json::json;

use crate::arguments::{Extents, asked, list};
use crate::client::Client;
use crate::failure::Failure;
use crate::output::{Printer, fields, moment, text_of};

#[derive(Debug, Subcommand)]
pub enum AgentVerb {
    List {
        #[command(flatten)]
        extents: Extents,
    },
}

#[derive(Debug, Subcommand)]
pub enum RunVerb {
    /// The newest first, only those about conversations you allowed.
    List {
        /// Only those that run now.
        #[arg(long)]
        running: bool,
        #[command(flatten)]
        extents: Extents,
    },
    /// With what the agent answered.
    Get {
        /// Its `id` in `run list`.
        run: String,
    },
    Stop {
        /// Its `id` in `run list`.
        run: String,
    },
    /// Opens the dialog in the app where you start an agent on a message.
    Start {
        /// The `id` of an action in `agent list -o json`.
        action: String,
        conversation: String,
        message: String,
    },
}

pub async fn agent(verb: AgentVerb, printer: &mut Printer) -> Result<(), Failure> {
    let AgentVerb::List { extents } = verb;
    list(
        &Client::new()?,
        ["agent", "list"],
        asked([]),
        &extents,
        printer,
        |item| {
            let agent = format!("{}  {}", text_of(item, "name"), text_of(item, "id"));
            let actions = item["actions"].as_array().into_iter().flatten();
            let actions = actions.map(|action| {
                format!(
                    "\n    {}  {}",
                    text_of(action, "title"),
                    text_of(action, "id")
                )
            });
            actions.fold(agent, |lines, action| lines + &action)
        },
    )
    .await
}

pub async fn run(verb: RunVerb, printer: &mut Printer) -> Result<(), Failure> {
    let client = Client::new()?;
    let (verb, run) = match verb {
        RunVerb::List { running, extents } => {
            return list(
                &client,
                ["run", "list"],
                asked([("running", json!(running))]),
                &extents,
                printer,
                |item| {
                    let part = |field| text_of(item, field);
                    format!(
                        "{}  {}  {}  {}: {} ({})",
                        part("id"),
                        moment(item, "started_at"),
                        part("state"),
                        part("agent"),
                        part("action"),
                        part("conversation"),
                    )
                },
            )
            .await;
        }
        RunVerb::Start {
            action,
            conversation,
            message,
        } => {
            let asked = json!({"action": action, "conversation": conversation, "message": message});
            let item = client.ask("run", "start", &asked).await?;
            return printer.single(&item, fields);
        }
        RunVerb::Get { run } => ("get", run),
        RunVerb::Stop { run } => ("stop", run),
    };
    let item = client.ask("run", verb, &json!({"run": run})).await?;
    printer.single(&item, fields)
}
