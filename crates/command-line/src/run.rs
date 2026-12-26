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
}

pub async fn agent(verb: AgentVerb, printer: &mut Printer) -> Result<(), Failure> {
    let AgentVerb::List { extents } = verb;
    list(
        &Client::new()?,
        ["agent", "list"],
        asked([]),
        &extents,
        printer,
        |item| format!("{}  {}", text_of(item, "name"), text_of(item, "id")),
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
        RunVerb::Get { run } => ("get", run),
        RunVerb::Stop { run } => ("stop", run),
    };
    let item = client.ask("run", verb, &json!({"run": run})).await?;
    printer.single(&item, fields)
}
