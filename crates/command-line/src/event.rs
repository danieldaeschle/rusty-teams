use std::time::{Duration, Instant};

use clap::Subcommand;
use serde_json::{Value, json};

use crate::client::Client;
use crate::failure::Failure;
use crate::output::{Format, Printer, moment, text_of};

#[derive(Debug, Subcommand)]
pub enum EventVerb {
    /// Prints each event as it comes, until you stop it.
    ///
    /// Each event has a cursor (with --output jsonl) to go on from later. An event events_missing
    /// says that some are gone, because the app was restarted or too much happened: list the
    /// messages since your last event, then go on from the cursor of the last line printed.
    Watch {
        /// Only these. Without one, all allowed ones.
        #[arg(value_name = "CONVERSATION")]
        conversations: Vec<String>,
        /// The events to print, such as new_message or reaction_changed. At least one, can be there
        /// several times. Without one, the error names all there are.
        #[arg(long = "type", value_name = "TYPE")]
        types: Vec<String>,
        /// Everything after the event with this cursor. Without it, only what happens from now on.
        #[arg(long, value_name = "CURSOR")]
        since: Option<String>,
        /// Ends after the first event, or the first few that come together.
        #[arg(long)]
        once: bool,
        /// With --once: ends only when nothing more came for this long, at the latest after a
        /// minute.
        #[arg(long, value_name = "SECONDS", requires = "once", default_value_t = 0,
              value_parser = clap::value_parser!(u64).range(0..=50))]
        quiet: u64,
    },
}

/// How often a broken connection is tried again, and how long after.
const RETRIES: usize = 3;
const RETRY_PAUSE: Duration = Duration::from_millis(300);
/// `--quiet` ends by then also when somebody goes on writing.
const LONGEST_TALK: Duration = Duration::from_secs(60);

pub async fn event(verb: EventVerb, format: Format, printer: &mut Printer) -> Result<(), Failure> {
    let EventVerb::Watch {
        conversations,
        types,
        since,
        once,
        quiet,
    } = verb;
    if format == Format::Json && !once {
        return Err(Failure::argument(
            "event watch never ends, so it has no json. Use --output jsonl or --once",
        ));
    }
    let filter = json!({"conversations": conversations, "types": types});
    watch(
        &Client::new()?,
        &filter,
        json!(since),
        once,
        quiet,
        format,
        printer,
    )
    .await
}

/// Asks until the app is closed, or with `once` until events came. `filter` goes with each request.
async fn watch(
    client: &Client,
    filter: &Value,
    mut since: Value,
    once: bool,
    quiet: u64,
    format: Format,
    printer: &mut Printer,
) -> Result<(), Failure> {
    let mut first_came: Option<Instant> = None;
    loop {
        let timeout = match first_came {
            // The first answer comes at once and says from where on.
            _ if since.is_null() => Some(0),
            Some(first) if once => {
                let left = LONGEST_TALK.saturating_sub(first.elapsed());
                Some(quiet.min(left.as_secs()))
            }
            _ => None,
        };
        let mut asked = filter.clone();
        asked["since"] = since;
        asked["timeout_seconds"] = json!(timeout);
        let mut tries = 0;
        let answer = loop {
            match client.ask("event", "wait", &asked).await {
                // Broken off while it waited. Asking again loses nothing and tells whether the app
                // is closed, which can take it a moment.
                Err(failure) if failure.code == "internal" && tries < RETRIES => {
                    tries += 1;
                    tokio::time::sleep(RETRY_PAUSE).await;
                }
                answer => break answer,
            }
        };
        let mut answer = match answer {
            Ok(answer) => answer,
            Err(mut failure) => {
                // What came before the failure counts, and the cursor tells where to go on.
                failure.next_cursor = asked["since"].as_str().map(str::to_owned);
                printer.end_early(failure.next_cursor.clone())?;
                return Err(failure);
            }
        };
        since = answer["since"].take();
        let items = match answer["items"].take() {
            Value::Array(items) => items,
            _ => Vec::new(),
        };
        let nothing = items.is_empty();
        printer.items(items, line)?;
        if !nothing && first_came.is_none() {
            first_came = Some(Instant::now());
        }
        let talked = first_came.map(|first| first.elapsed());
        if once && talked.is_some_and(|talked| nothing || quiet == 0 || talked >= LONGEST_TALK) {
            if format == Format::Json {
                printer.end(since.as_str().map(str::to_owned))?;
            }
            return Ok(());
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

#[cfg(test)]
mod tests {
    use std::io::{BufRead as _, BufReader, Read as _, Write as _};
    use std::net::TcpListener;
    use std::thread::JoinHandle;

    use super::*;

    /// An app that gives these answers, breaks the connection for a `None`, and then is closed.
    /// Returns what it was asked.
    fn app(answers: Vec<Option<Value>>) -> (Client, JoinHandle<Vec<Value>>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let client = Client::at(format!("http://{}", listener.local_addr().unwrap()));
        let serve = move || {
            let mut asked = Vec::new();
            for answer in answers {
                let mut stream = BufReader::new(listener.accept().unwrap().0);
                let mut length = 0;
                loop {
                    let mut header = String::new();
                    stream.read_line(&mut header).unwrap();
                    let header = header.trim().to_ascii_lowercase();
                    if let Some(value) = header.strip_prefix("content-length:") {
                        length = value.trim().parse().unwrap();
                    }
                    if header.is_empty() {
                        break;
                    }
                }
                let mut body = vec![0; length];
                stream.read_exact(&mut body).unwrap();
                asked.push(serde_json::from_slice(&body).unwrap());
                if let Some(answer) = answer {
                    let body = answer.to_string();
                    write!(
                        stream.get_mut(),
                        "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\nconnection: close\r\ncontent-length: {}\r\n\r\n{body}",
                        body.len()
                    )
                    .unwrap();
                }
            }
            asked
        };
        (client, std::thread::spawn(serve))
    }

    fn answer(events: usize, since: &str) -> Option<Value> {
        let items = vec![json!({"type": "new_message"}); events];
        Some(json!({"items": items, "since": since}))
    }

    async fn run(client: &Client, since: Value, once: bool, quiet: u64) -> Result<(), Failure> {
        let mut printer = Printer::new(Format::Json);
        let filter = json!({"types": ["new_message"]});
        watch(
            client,
            &filter,
            since,
            once,
            quiet,
            Format::Json,
            &mut printer,
        )
        .await
    }

    fn sent(asked: &[Value], field: &str) -> Vec<Value> {
        asked.iter().map(|asked| asked[field].clone()).collect()
    }

    #[tokio::test]
    async fn once_ends_after_the_first_event() {
        let (client, app) = app(vec![answer(0, "a"), answer(0, "b"), answer(1, "c")]);
        run(&client, Value::Null, true, 0).await.unwrap();
        let asked = app.join().unwrap();
        assert_eq!(sent(&asked, "since"), [Value::Null, json!("a"), json!("b")]);
        let waits = [json!(0), Value::Null, Value::Null];
        assert_eq!(sent(&asked, "timeout_seconds"), waits);
        assert_eq!(asked[2]["types"], json!(["new_message"]));
    }

    #[tokio::test]
    async fn quiet_goes_on_until_nothing_more_comes() {
        let (client, app) = app(vec![answer(1, "b"), answer(2, "c"), answer(0, "d")]);
        run(&client, json!("a"), true, 7).await.unwrap();
        let asked = app.join().unwrap();
        assert_eq!(sent(&asked, "since"), ["a", "b", "c"]);
        let waits = [Value::Null, json!(7), json!(7)];
        assert_eq!(sent(&asked, "timeout_seconds"), waits);
    }

    #[tokio::test]
    async fn what_came_before_the_app_closed_is_not_lost() {
        let (client, app) = app(vec![answer(1, "b")]);
        let mut printer = Printer::new(Format::Json);
        let filter = json!({});
        let ended = watch(
            &client,
            &filter,
            json!("a"),
            true,
            7,
            Format::Json,
            &mut printer,
        );
        let ended = ended.await.unwrap_err();
        app.join().unwrap();
        assert_eq!(ended.code, "app_closed");
        assert_eq!(ended.next_cursor.as_deref(), Some("b"));
        // They were printed, not held back.
        assert!(printer.is_empty());
    }

    #[tokio::test]
    async fn a_broken_connection_is_asked_again_and_a_closed_app_ends_the_watch() {
        let (client, app) = app(vec![None, None, answer(1, "b")]);
        let ended = run(&client, json!("a"), false, 0).await.unwrap_err();
        assert_eq!(ended.code, "app_closed");
        assert_eq!(sent(&app.join().unwrap(), "since"), ["a", "a", "a"]);
    }

    #[tokio::test]
    async fn a_watch_without_an_end_waits_also_after_an_event() {
        let (client, app) = app(vec![answer(1, "b"), answer(0, "c"), answer(1, "d")]);
        run(&client, json!("a"), false, 0).await.unwrap_err();
        let asked = app.join().unwrap();
        assert_eq!(
            sent(&asked, "timeout_seconds"),
            [Value::Null, Value::Null, Value::Null]
        );
    }
}
