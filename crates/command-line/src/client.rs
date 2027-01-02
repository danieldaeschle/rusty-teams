use std::path::PathBuf;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use reqwest::StatusCode;
use serde_json::{Map, Value, json};

use crate::failure::Failure;

/// For tests against an app that runs on data of its own (`--demo`, `--database`), which prints
/// its port and token. Both are needed.
const ENDPOINT_ENV: &str = "RUSTY_TEAMS_COMMAND_ENDPOINT";
const TOKEN_ENV: &str = "RUSTY_TEAMS_COMMAND_TOKEN";
const CONNECT_TIMEOUT: Duration = Duration::from_secs(5);
/// A large file takes a while to load from Teams.
const ANSWER_TIMEOUT: Duration = Duration::from_secs(15 * 60);
/// A recording of some hours is gigabytes.
const RECORDING_TIMEOUT: Duration = Duration::from_secs(6 * 60 * 60);
const LARGEST_PAGE: usize = 200;

static INCOMPLETE: AtomicBool = AtomicBool::new(false);
static DATABASE: OnceLock<PathBuf> = OnceLock::new();

pub(crate) fn ask_account_with(database: Option<PathBuf>) {
    if let Some(database) = database {
        let _ = DATABASE.set(database);
    }
}

/// The cache of the account to ask: a personal account has a file of its own.
pub(crate) fn database() -> Result<PathBuf, Failure> {
    match DATABASE.get() {
        Some(database) => Ok(database.clone()),
        None => store::default_database_path(store::account::process()).map_err(Failure::internal),
    }
}

/// Whether a list lacks newer messages that the app could not load from Teams.
pub fn incomplete() -> bool {
    INCOMPLETE.load(Ordering::Relaxed)
}

pub struct Client {
    http: reqwest::Client,
    endpoint: String,
    token: String,
    offline: bool,
    allow_offline: bool,
}

/// How much of a list to get, from `--limit`, `--cursor` and `--all`.
#[derive(Debug, Clone, Default)]
pub struct Extent {
    /// `None` is everything.
    pub limit: Option<usize>,
    pub cursor: Option<String>,
}

impl Client {
    /// The running app of the selected account.
    pub fn new() -> Result<Client, Failure> {
        let (endpoint, token, offline, allow_offline) =
            match (std::env::var(ENDPOINT_ENV), std::env::var(TOKEN_ENV)) {
                (Ok(endpoint), Ok(token)) => (endpoint, token, false, false),
                _ => match local_server() {
                    Ok((endpoint, token)) => (endpoint, token, false, true),
                    Err(failure) if failure.code == "app_closed" => {
                        (String::new(), String::new(), true, true)
                    }
                    Err(failure) => return Err(failure),
                },
            };
        let http = reqwest::Client::builder()
            // The token must not reach a proxy.
            .no_proxy()
            .connect_timeout(CONNECT_TIMEOUT)
            .build()
            .map_err(Failure::internal)?;
        Ok(Client {
            http,
            endpoint: endpoint.trim_end_matches('/').to_owned(),
            token,
            offline,
            allow_offline,
        })
    }

    #[cfg(test)]
    pub fn at(endpoint: String) -> Client {
        Client {
            http: reqwest::Client::builder().no_proxy().build().unwrap(),
            endpoint,
            token: "test".to_owned(),
            offline: false,
            allow_offline: false,
        }
    }

    pub async fn ask(&self, noun: &str, verb: &str, asked: &Value) -> Result<Value, Failure> {
        if self.offline {
            return crate::offline::ask(noun, verb, asked).await;
        }
        let timeout = match (noun, verb) {
            ("recording", "get") => RECORDING_TIMEOUT,
            _ => ANSWER_TIMEOUT,
        };
        let sent = self
            .http
            .post(format!(
                "{}{}/{noun}/{verb}",
                self.endpoint,
                mcp::COMMAND_ROUTE
            ))
            .bearer_auth(&self.token)
            .timeout(timeout)
            .body(asked.to_string())
            .send()
            .await;
        let response = match sent {
            Ok(response) => response,
            Err(error) if error.is_connect() && self.allow_offline => {
                return crate::offline::ask(noun, verb, asked).await;
            }
            Err(error) if error.is_connect() => return Err(app_closed()),
            Err(error) => return Err(Failure::internal(error.without_url())),
        };
        let status = response.status();
        let answer = response.json::<Value>().await;
        if status.is_success() {
            return answer.map_err(|error| Failure::internal(error.without_url()));
        }
        Err(refused(status, answer.unwrap_or_default()))
    }

    /// Asks page by page and hands over each one, until the extent is reached.
    pub async fn list(
        &self,
        noun: &str,
        verb: &str,
        asked: Map<String, Value>,
        extent: &Extent,
        mut show: impl FnMut(Vec<Value>) -> Result<(), Failure>,
    ) -> Result<Option<String>, Failure> {
        let mut cursor = extent.cursor.clone();
        let mut left = extent.limit;
        loop {
            let mut page = asked.clone();
            page.insert(
                "limit".to_owned(),
                json!(left.unwrap_or(LARGEST_PAGE).min(LARGEST_PAGE)),
            );
            if let Some(cursor) = &cursor {
                page.insert("cursor".to_owned(), json!(cursor));
            }
            let stopped_at = |mut failure: Failure| {
                failure.next_cursor.clone_from(&cursor);
                failure
            };
            let mut answer = self
                .ask(noun, verb, &Value::Object(page))
                .await
                .map_err(stopped_at)?;
            let Value::Array(items) = answer["items"].take() else {
                return Err(Failure::internal("the app answered without a list"));
            };
            if answer["incomplete"] == true && !crate::offline::answered() {
                INCOMPLETE.store(true, Ordering::Relaxed);
            }
            let next = answer["next_cursor"].as_str().map(str::to_owned);
            let count = items.len();
            show(items)?;
            left = left.map(|left| left.saturating_sub(count));
            // A page of deleted messages can be empty and still have older ones behind it, but a
            // cursor that stays the same would ask forever.
            if next.is_none() || left == Some(0) || (count == 0 && next == cursor) {
                return Ok(next);
            }
            cursor = next;
        }
    }
}

pub fn app_closed() -> Failure {
    Failure::new("app_closed", "Rusty Teams is not running")
}

fn local_server() -> Result<(String, String), Failure> {
    let path = database()?;
    if !path.is_file() {
        return Err(app_closed());
    }
    let server = mcp::local_server(&path).map_err(Failure::internal)?;
    match server {
        Some(server) => Ok((format!("http://127.0.0.1:{}", server.port), server.token)),
        None => Err(Failure::new(
            "access_off",
            "local access is off, turn it on in Rusty Teams Settings > MCP and CLI",
        )),
    }
}

fn refused(status: StatusCode, answer: Value) -> Failure {
    let error = &answer["error"];
    if let (Some(code), Some(message)) = (error["code"].as_str(), error["message"].as_str()) {
        let code = match code {
            // A newer command asks an older app that still runs.
            "unknown_command" => "app_too_old",
            code => code,
        };
        return Failure::new(code, message);
    }
    match status {
        StatusCode::NOT_FOUND => Failure::new(
            "app_too_old",
            "the running Rusty Teams is older than this command, restart it",
        ),
        StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN => Failure::new(
            "app_closed",
            "another program answers on the port of Rusty Teams",
        ),
        status => Failure::internal(format!("the app answered with {status}")),
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn an_answer_without_a_reason_comes_from_an_older_app() {
        assert_eq!(
            refused(StatusCode::NOT_FOUND, Value::Null).code,
            "app_too_old"
        );
        let known = json!({"error": {"code": "not_found", "message": "no message 1"}});
        let failure = refused(StatusCode::NOT_FOUND, known);
        assert_eq!(
            (failure.exit_code(), failure.message.as_str()),
            (4, "no message 1")
        );
    }
}
