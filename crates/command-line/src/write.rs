use std::io::Read as _;
use std::time::Duration;

use serde_json::{Value, json};
use tokio::time::Instant;

use crate::client::Client;
use crate::failure::Failure;
use crate::output::{Printer, fields};

const LONGEST_ASK: Duration = Duration::from_secs(50);

/// How long a command waits for the review of its write.
#[derive(Debug, Clone, clap::Args)]
pub struct Review {
    /// Do not wait for the review in the app.
    #[arg(long, conflicts_with = "timeout")]
    no_wait: bool,
    /// Stop waiting after this time (30s, 10m, 2h). The draft stays in the app.
    #[arg(long, value_name = "D", value_parser = crate::time::parse_span)]
    timeout: Option<Duration>,
}

/// Hands a write to the app and waits until it is decided, as `review` says.
pub async fn run(
    client: &Client,
    [noun, verb]: [&str; 2],
    asked: &Value,
    review: &Review,
    printer: &mut Printer,
) -> Result<(), Failure> {
    let started = client.ask(noun, verb, asked).await?;
    // Without a review a meeting is there at once.
    if started["proposal_id"].is_null() {
        return printer.single(&without(&started, "since"), fields);
    }
    if review.no_wait {
        let shown = without(&started, "since");
        return printer.single(&shown, fields);
    }
    let decided = tokio::select! {
        decided = wait(client, &started, review.timeout) => decided?,
        _ = tokio::signal::ctrl_c() => None,
    };
    let Some(mut decided) = decided else {
        return Err(handed_over(&started));
    };
    if !started["not_mentioned"].is_null() {
        decided["not_mentioned"] = started["not_mentioned"].clone();
    }
    let state = decided["state"].as_str().unwrap_or_default();
    if matches!(state, "sent" | "edited" | "accepted" | "created") {
        return printer.single(&decided, fields);
    }
    // A script reads the state and the feedback from the output, a person the message.
    printer.single(&decided, fields)?;
    Err(Failure::new("not_done", not_done(state)))
}

async fn wait(
    client: &Client,
    started: &Value,
    timeout: Option<Duration>,
) -> Result<Option<Value>, Failure> {
    let deadline = timeout.map(|timeout| Instant::now() + timeout);
    let mut since = started["since"].clone();
    loop {
        let left = deadline.map_or(LONGEST_ASK, |deadline| {
            deadline
                .saturating_duration_since(Instant::now())
                .min(LONGEST_ASK)
        });
        let asked = json!({
            "proposal": started["proposal_id"],
            "since": since,
            "timeout_seconds": left.as_secs().max(1),
        });
        // The write is in the app already, so a lost connection does not mean that it failed.
        let Ok(answer) = client.ask("proposal", "wait", &asked).await else {
            return Ok(None);
        };
        if !answer["state"].is_null() {
            return Ok(Some(answer));
        }
        if deadline.is_some_and(|deadline| Instant::now() >= deadline) {
            return Ok(None);
        }
        since = answer["since"].clone();
    }
}

fn handed_over(started: &Value) -> Failure {
    let proposal = started["proposal_id"].as_str().unwrap_or_default();
    Failure::new(
        "handed_over",
        format!("not decided yet, look in Rusty Teams before you repeat it ({proposal})"),
    )
}

fn not_done(state: &str) -> &'static str {
    match state {
        "discarded" => "discarded in the review",
        "revision_requested" => "changes requested in the review",
        "superseded" => "replaced by a newer draft",
        "stale" => "outdated, the conversation went on",
        "failed" => "Teams did not create it",
        "not_sent" => "Teams did not take it, look in Rusty Teams",
        _ => "not done",
    }
}

fn without(item: &Value, field: &str) -> Value {
    let mut item = item.clone();
    if let Some(fields) = item.as_object_mut() {
        fields.remove(field);
    }
    item
}

/// `-` takes the text from the input.
pub fn text(argument: Option<String>) -> Result<String, Failure> {
    match argument.as_deref() {
        Some("-") => {
            let mut text = String::new();
            std::io::stdin()
                .read_to_string(&mut text)
                .map_err(|error| Failure::argument(format!("cannot read the input: {error}")))?;
            Ok(text)
        }
        _ => Ok(argument.unwrap_or_default()),
    }
}

/// The app has another working folder than the shell.
pub fn absolute(paths: Vec<String>) -> Result<Vec<String>, Failure> {
    paths
        .into_iter()
        .map(|path| {
            std::path::absolute(&path)
                .map(|path| path.to_string_lossy().into_owned())
                .map_err(|error| Failure::argument(format!("{path}: {error}")))
        })
        .collect()
}
