use axum::body::Body;
use axum::extract::State;
use axum::http::header::{AUTHORIZATION, HOST, ORIGIN};
use axum::http::{HeaderMap, Request, StatusCode};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use std::sync::Arc;
use subtle::ConstantTimeEq;

use crate::command::COMMAND_ROUTE;
use crate::hub::AgentHub;
use crate::tokens::{Grant, Issued};

/// Not `Debug`: it holds the caller's token.
#[derive(Clone)]
pub(crate) enum Caller {
    Global,
    /// The app session `credential` proves: a session token on `/mcp`, a run token on
    /// `/mcp-run`. Every call checks it again, see [`AgentHub::call_live`] and
    /// [`AgentHub::begin_write`].
    Session {
        id: String,
        credential: String,
    },
    /// An agent of the panel with its own token for `/mcp-readonly`. It proves no session, and is
    /// checked again like a session's: it is taken back when the agent is deleted.
    Panel {
        credential: String,
    },
}

impl Caller {
    pub(crate) fn session_id(&self) -> Option<&str> {
        match self {
            Self::Global | Self::Panel { .. } => None,
            Self::Session { id, .. } => Some(id),
        }
    }

    /// The token the app can take back; `None` for the global token.
    pub(crate) fn credential(&self) -> Option<&str> {
        match self {
            Self::Global => None,
            Self::Session { credential, .. } | Self::Panel { credential } => Some(credential),
        }
    }
}

pub const MAX_BODY_BYTES: usize = 24 * 1024 * 1024;
const LOOPBACK_HOSTS: [&str; 2] = ["127.0.0.1", "localhost"];
const BEARER_PREFIX: &str = "Bearer ";
pub const READ_ONLY_PATH: &str = "/mcp-readonly";
pub const RUN_PATH: &str = "/mcp-run";

#[derive(Clone)]
pub struct AuthState {
    pub port: u16,
    /// The user's own token. It opens `/mcp` and, for the `teams` command, [`COMMAND_ROUTE`]. The
    /// session tokens of the hub open `/mcp` only.
    pub token: String,
    /// Knows the tokens handed to single agents, for the other paths.
    pub hub: Arc<AgentHub>,
}

/// What a request with a valid token may reach.
enum Access {
    Full,
    /// The app session a command-line run belongs to, and the token that proved it.
    Session(String, String),
    Agent(Issued),
}

impl AuthState {
    pub fn allowed_hosts(&self) -> Vec<String> {
        LOOPBACK_HOSTS
            .iter()
            .map(|host| format!("{host}:{}", self.port))
            .collect()
    }

    pub fn allowed_origins(&self) -> Vec<String> {
        self.allowed_hosts()
            .into_iter()
            .map(|authority| format!("http://{authority}"))
            .collect()
    }

    fn host_allowed(&self, headers: &HeaderMap) -> bool {
        header_text(headers, HOST)
            .is_some_and(|host| self.allowed_hosts().iter().any(|allowed| allowed == host))
    }

    fn origin_allowed(&self, headers: &HeaderMap) -> bool {
        match headers.get(ORIGIN) {
            None => true,
            Some(origin) => origin.to_str().is_ok_and(|origin| {
                self.allowed_origins()
                    .iter()
                    .any(|allowed| allowed == origin)
            }),
        }
    }

    /// `None` when the token is missing, unknown, or one for another path.
    fn access(&self, headers: &HeaderMap, path: &str) -> Option<Access> {
        let presented = header_text(headers, AUTHORIZATION)?.strip_prefix(BEARER_PREFIX)?;
        let is_command = under(path, COMMAND_ROUTE);
        if is_command || under(path, "/mcp") {
            let same: bool = presented.as_bytes().ct_eq(self.token.as_bytes()).into();
            if same && !self.token.is_empty() {
                return Some(Access::Full);
            }
            // A command writes as the user's own tool, with none of what binds an agent's run.
            if is_command {
                return None;
            }
            return self
                .hub
                .authenticate_session(presented)
                .map(|session| Access::Session(session, presented.to_owned()));
        }
        let issued = self.hub.tokens().find(presented)?;
        let own_path = match issued.grant {
            Grant::ReadOnly => READ_ONLY_PATH,
            Grant::Session(_) => RUN_PATH,
        };
        under(path, own_path).then_some(Access::Agent(issued))
    }
}

fn under(path: &str, root: &str) -> bool {
    path.strip_prefix(root)
        .is_some_and(|rest| rest.is_empty() || rest.starts_with('/'))
}

fn header_text(headers: &HeaderMap, name: axum::http::HeaderName) -> Option<&str> {
    headers.get(name)?.to_str().ok()
}

pub async fn require_auth(
    State(auth): State<AuthState>,
    mut request: Request<Body>,
    next: Next,
) -> Response {
    let headers = request.headers();
    if !auth.host_allowed(headers) || !auth.origin_allowed(headers) {
        return StatusCode::FORBIDDEN.into_response();
    }
    let caller = match auth.access(headers, request.uri().path()) {
        Some(Access::Full) => Caller::Global,
        Some(Access::Session(id, credential)) => Caller::Session { id, credential },
        Some(Access::Agent(issued)) => {
            let caller = match &issued.grant {
                Grant::ReadOnly => Caller::Panel {
                    credential: issued.token.clone(),
                },
                Grant::Session(session) => Caller::Session {
                    id: session.clone(),
                    credential: issued.token.clone(),
                },
            };
            request.extensions_mut().insert(issued);
            caller
        }
        None => return StatusCode::UNAUTHORIZED.into_response(),
    };
    request.extensions_mut().insert(caller);
    next.run(request).await
}

pub async fn healthz() -> &'static str {
    "ok"
}

#[cfg(test)]
mod tests {
    use axum::http::HeaderValue;

    use super::*;

    fn auth() -> AuthState {
        let store = Arc::new(store::Store::open_in_memory().unwrap());
        let (ui, _) = tokio::sync::mpsc::unbounded_channel();
        AuthState {
            port: 47615,
            token: "secret".to_owned(),
            hub: AgentHub::new(store, crate::AgentPolicy::default(), ui),
        }
    }

    fn headers(pairs: &[(axum::http::HeaderName, &str)]) -> HeaderMap {
        let mut map = HeaderMap::new();
        for (name, value) in pairs {
            map.insert(name.clone(), HeaderValue::from_str(value).unwrap());
        }
        map
    }

    #[test]
    fn host_must_be_loopback_with_the_port() {
        let cases = [
            ("127.0.0.1:47615", true),
            ("localhost:47615", true),
            ("localhost:1", false),
            ("127.0.0.1", false),
            ("evil.example:47615", false),
            ("evil.example", false),
        ];
        for (host, allowed) in cases {
            assert_eq!(
                auth().host_allowed(&headers(&[(HOST, host)])),
                allowed,
                "{host}"
            );
        }
        assert!(!auth().host_allowed(&HeaderMap::new()));
    }

    #[test]
    fn origin_is_absent_or_loopback() {
        let cases = [
            (None, true),
            (Some("http://127.0.0.1:47615"), true),
            (Some("http://localhost:47615"), true),
            (Some("https://localhost:47615"), false),
            (Some("http://evil.example"), false),
            (Some("null"), false),
        ];
        for (origin, allowed) in cases {
            let map = origin.map_or_else(HeaderMap::new, |value| headers(&[(ORIGIN, value)]));
            assert_eq!(auth().origin_allowed(&map), allowed, "{origin:?}");
        }
    }

    #[test]
    fn each_token_opens_only_its_own_path() {
        let auth = auth();
        let tokens = auth.hub.tokens();
        let (reader, run) = (
            tokens.read_only("panel"),
            tokens.for_run("acp", "session-1"),
        );
        let opens = |token: &str, path: &str| {
            let value = format!("Bearer {token}");
            auth.access(&headers(&[(AUTHORIZATION, &value)]), path)
                .is_some()
        };
        let paths = [
            "/mcp",
            "/mcp/stream",
            "/mcp-readonly",
            "/mcp-readonly/stream",
            "/mcp-run",
            "/mcp-run/stream",
            "/mcp-runs",
            "/command/v1/message/send",
            "/command/v10",
            "/",
        ];
        let opened = |token: &str| -> Vec<&str> {
            paths
                .into_iter()
                .filter(|path| opens(token, path))
                .collect()
        };
        assert_eq!(
            opened("secret"),
            ["/mcp", "/mcp/stream", "/command/v1/message/send"]
        );
        assert_eq!(opened(&reader), ["/mcp-readonly", "/mcp-readonly/stream"]);
        assert_eq!(opened(&run), ["/mcp-run", "/mcp-run/stream"]);
        for wrong in ["", "secre", "secrets"] {
            assert!(opened(wrong).is_empty(), "{wrong:?}");
        }
        for (value, path) in [("bearer secret", "/mcp"), ("secret", "/mcp")] {
            assert!(
                auth.access(&headers(&[(AUTHORIZATION, value)]), path)
                    .is_none()
            );
        }
        assert!(auth.access(&HeaderMap::new(), "/mcp").is_none());

        tokens.revoke(&run);
        assert!(opened(&run).is_empty());
    }
}
