use serde_json::{Value, json};

pub const WRONG_ARGUMENTS: i32 = 2;
pub const PIPE_CLOSED: &str = "pipe_closed";

/// Why a command did not work. `code` is for scripts, `message` for people.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Failure {
    pub code: String,
    pub message: String,
    /// Where a list that stopped halfway can go on.
    pub next_cursor: Option<String>,
}

impl Failure {
    pub fn new(code: &str, message: impl Into<String>) -> Self {
        Failure {
            code: code.to_owned(),
            message: message.into(),
            next_cursor: None,
        }
    }

    pub fn argument(message: impl Into<String>) -> Self {
        Self::new("invalid_argument", message)
    }

    pub fn internal(error: impl std::fmt::Display) -> Self {
        Self::new("internal", error.to_string())
    }

    /// Each exit code says what the caller should do next, see `docs/command-line.md`.
    pub fn exit_code(&self) -> i32 {
        match self.code.as_str() {
            "invalid_argument" | "file_exists" => WRONG_ARGUMENTS,
            "app_closed" | "access_off" | "app_too_old" | "no_window" | "signed_out" => 3,
            "not_found" => 4,
            "unavailable" => 5,
            "not_done" => 6,
            "handed_over" => 7,
            _ => 1,
        }
    }

    pub fn to_json(&self) -> Value {
        let mut error = json!({"code": self.code, "message": self.message});
        if let Some(cursor) = &self.next_cursor {
            error["next_cursor"] = json!(cursor);
        }
        json!({"error": error})
    }
}

impl From<std::io::Error> for Failure {
    fn from(error: std::io::Error) -> Self {
        match error.kind() {
            std::io::ErrorKind::BrokenPipe => Self::new(PIPE_CLOSED, ""),
            _ => Self::internal(error),
        }
    }
}
