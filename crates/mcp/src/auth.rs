use crate::hub::AgentHub;
use axum::body::Body;
use axum::extract::State;
use axum::http::header::{AUTHORIZATION, HOST, ORIGIN};
use axum::http::{HeaderMap, Request, StatusCode};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use std::sync::Arc;
use subtle::ConstantTimeEq;

#[derive(Clone, Debug)]
pub(crate) enum Caller {
    Global,
    Session(String),
}

impl Caller {
    pub(crate) fn session_id(&self) -> Option<&str> {
        match self {
            Self::Global => None,
            Self::Session(id) => Some(id),
        }
    }
}

pub const MAX_BODY_BYTES: usize = 24 * 1024 * 1024;
const LOOPBACK_HOSTS: [&str; 2] = ["127.0.0.1", "localhost"];
const BEARER_PREFIX: &str = "Bearer ";

#[derive(Clone)]
pub struct AuthState {
    pub port: u16,
    pub token: String,
    pub hub: Arc<AgentHub>,
    /// Whether requests for the host of the user's own proxy may pass, too.
    pub through_proxy: bool,
}

impl AuthState {
    fn proxy_host(&self) -> Option<String> {
        self.through_proxy
            .then(|| self.hub.policy().allowed_host)
            .flatten()
    }

    pub fn allowed_hosts(&self) -> Vec<String> {
        let mut hosts: Vec<String> = LOOPBACK_HOSTS
            .iter()
            .map(|host| format!("{host}:{}", self.port))
            .collect();
        hosts.extend(self.proxy_host());
        hosts
    }

    pub fn allowed_origins(&self) -> Vec<String> {
        let mut origins: Vec<String> = LOOPBACK_HOSTS
            .iter()
            .map(|host| format!("http://{host}:{}", self.port))
            .collect();
        origins.extend(self.proxy_host().map(|host| format!("https://{host}")));
        origins
    }

    fn host_allowed(&self, headers: &HeaderMap) -> bool {
        header_text(headers, HOST).is_some_and(|host| {
            self.allowed_hosts()
                .iter()
                .any(|allowed| allowed.eq_ignore_ascii_case(host))
        })
    }

    fn origin_allowed(&self, headers: &HeaderMap) -> bool {
        match headers.get(ORIGIN) {
            None => true,
            Some(origin) => origin.to_str().is_ok_and(|origin| {
                self.allowed_origins()
                    .iter()
                    .any(|allowed| allowed.eq_ignore_ascii_case(origin))
            }),
        }
    }

    /// A proxy can send any Host, but it names the caller it speaks for.
    fn came_through_a_proxy(headers: &HeaderMap) -> bool {
        headers.keys().any(|name| {
            let name = name.as_str();
            matches!(name, "forwarded" | "via" | "x-real-ip") || name.starts_with("x-forwarded-")
        })
    }

    fn token_valid(&self, headers: &HeaderMap) -> bool {
        header_text(headers, AUTHORIZATION)
            .and_then(|value| value.strip_prefix(BEARER_PREFIX))
            .filter(|_| !self.token.is_empty())
            .is_some_and(|presented| presented.as_bytes().ct_eq(self.token.as_bytes()).into())
    }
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
    if !auth.host_allowed(headers)
        || !auth.origin_allowed(headers)
        || (!auth.through_proxy && AuthState::came_through_a_proxy(headers))
    {
        return StatusCode::FORBIDDEN.into_response();
    }
    let caller = if auth.token_valid(headers) {
        Caller::Global
    } else if let Some(session) = header_text(headers, AUTHORIZATION)
        .and_then(|value| value.strip_prefix(BEARER_PREFIX))
        .and_then(|token| auth.hub.authenticate_session(token))
    {
        Caller::Session(session)
    } else {
        return StatusCode::UNAUTHORIZED.into_response();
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
        AuthState {
            port: 47615,
            token: "secret".to_owned(),
            hub: AgentHub::new(
                Arc::new(store::Store::open_in_memory().unwrap()),
                crate::policy::AgentPolicy::default(),
                tokio::sync::mpsc::unbounded_channel().0,
            ),
            through_proxy: true,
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
    fn a_forwarded_request_is_told_from_one_on_this_computer() {
        let name = axum::http::HeaderName::from_static;
        for header in ["forwarded", "via", "x-real-ip", "x-forwarded-for"] {
            assert!(AuthState::came_through_a_proxy(&headers(&[(
                name(header),
                "a"
            )])));
        }
        let local = headers(&[(HOST, "127.0.0.1:47615"), (AUTHORIZATION, "Bearer secret")]);
        assert!(!AuthState::came_through_a_proxy(&local));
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
    fn token_needs_the_exact_bearer_value() {
        let cases = [
            ("Bearer secret", true),
            ("Bearer secre", false),
            ("Bearer secrets", false),
            ("bearer secret", false),
            ("secret", false),
        ];
        for (value, valid) in cases {
            assert_eq!(
                auth().token_valid(&headers(&[(AUTHORIZATION, value)])),
                valid,
                "{value}"
            );
        }
        assert!(!auth().token_valid(&HeaderMap::new()));
        let without_token = AuthState {
            token: String::new(),
            ..auth()
        };
        assert!(!without_token.token_valid(&headers(&[(AUTHORIZATION, "Bearer ")])));
    }

    #[test]
    fn extra_allowed_host_allows_exact_host_and_rejects_lookalikes_and_foreign_origins() {
        let state = auth();
        state.hub.set_policy(crate::AgentPolicy {
            enabled: true,
            allowed_host: Some("teams.example.com".to_owned()),
            ..crate::AgentPolicy::default()
        });
        assert!(state.host_allowed(&headers(&[(HOST, "teams.example.com")])));
        assert!(state.origin_allowed(&headers(&[(ORIGIN, "https://teams.example.com")])));
        assert!(!state.host_allowed(&headers(&[(HOST, "other.example.com")])));
        assert!(!state.host_allowed(&headers(&[(HOST, "teams.example.com.evil.test")])));
        assert!(!state.origin_allowed(&headers(&[(ORIGIN, "https://evil.example")])));
        assert!(!state.origin_allowed(&headers(&[(ORIGIN, "http://teams.example.com")])));
        assert!(!state.token_valid(&HeaderMap::new()));
    }
}
