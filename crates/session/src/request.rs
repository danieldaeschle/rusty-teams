use serde::{Deserialize, Serialize};
use serde_json::Value;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Method {
    Get,
    Post,
    Put,
    Patch,
    Delete,
}

impl Method {
    pub fn as_str(self) -> &'static str {
        match self {
            Method::Get => "GET",
            Method::Post => "POST",
            Method::Put => "PUT",
            Method::Patch => "PATCH",
            Method::Delete => "DELETE",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct BodyToken {
    pub resource: String,
    pub scope: String,
    pub placeholder: String,
}

/// A SignalR JSON-protocol exchange over a WebSocket opened in the page with the token in the query.
/// The answer body is the list of received messages, up to the first whose type is in `done_types`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SignalrExchange {
    pub handshake: String,
    pub invocations: Vec<String>,
    #[serde(rename = "doneTypes")]
    pub done_types: Vec<u8>,
    #[serde(rename = "timeoutMs")]
    pub timeout_ms: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct AugloopStage {
    pub send: Vec<String>,
    #[serde(rename = "awaitMessageId")]
    pub await_message_id: Option<String>,
}

/// An AugLoop conversation over a WebSocket opened in the page. Each stage is sent once the previous stage's
/// awaited answer arrives; `placeholder` in a message becomes the token. The answer body is every received message,
/// up to the first one containing `done_marker`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct AugloopExchange {
    pub stages: Vec<AugloopStage>,
    pub placeholder: String,
    #[serde(rename = "doneMarker")]
    pub done_marker: String,
    #[serde(rename = "timeoutMs")]
    pub timeout_ms: u64,
    #[serde(rename = "keepaliveMs")]
    pub keepalive_ms: u64,
}

#[derive(Debug, Clone)]
pub struct Request {
    pub method: Method,
    pub url: String,
    pub headers: Vec<(String, String)>,
    pub body: Option<Value>,
    pub binary: bool,
    pub anonymous: bool,
    pub body_base64: Option<String>,
    pub body_tokens: Vec<BodyToken>,
    pub signalr: Option<SignalrExchange>,
    pub augloop: Option<AugloopExchange>,
}

impl Request {
    pub fn augloop(url: impl Into<String>, exchange: AugloopExchange) -> Self {
        Request {
            augloop: Some(exchange),
            ..Request::get(url)
        }
    }

    pub fn signalr(url: impl Into<String>, exchange: SignalrExchange) -> Self {
        Request {
            signalr: Some(exchange),
            ..Request::get(url)
        }
    }

    /// A successful answer carries `{"base64": .., "contentType": ..}` as its body.
    pub fn binary_get(url: impl Into<String>) -> Self {
        Request {
            binary: true,
            ..Request::get(url)
        }
    }

    pub fn get(url: impl Into<String>) -> Self {
        Request {
            method: Method::Get,
            url: url.into(),
            headers: Vec::new(),
            body: None,
            binary: false,
            anonymous: false,
            body_base64: None,
            body_tokens: Vec::new(),
            signalr: None,
            augloop: None,
        }
    }

    /// Replaces `placeholder` in the body with a token for `resource` inside the page, so the token never leaves it.
    /// The placeholder must occur exactly once in the body: see [`Request::token_placeholders_unambiguous`].
    pub fn with_body_token(mut self, resource: &str, scope: &str, placeholder: &str) -> Self {
        self.body_tokens.push(BodyToken {
            resource: resource.to_owned(),
            scope: scope.to_owned(),
            placeholder: placeholder.to_owned(),
        });
        self
    }

    /// True when each token placeholder occurs exactly once in what the page sends. The page
    /// replaces every occurrence, so a second one can only have come with data from elsewhere,
    /// such as a bot's card or a draft, and filling it in would hand the token to its author.
    /// A placeholder that is empty, missing from the body, or shared by two body tokens is
    /// refused as well. Requests without a placeholder are always fine.
    pub fn token_placeholders_unambiguous(&self) -> bool {
        if self.body_tokens.is_empty() && self.augloop.is_none() {
            return true;
        }
        let body = self.body.as_ref().map(Value::to_string).unwrap_or_default();
        let distinct = self.body_tokens.iter().enumerate().all(|(index, extra)| {
            self.body_tokens[..index]
                .iter()
                .all(|earlier| earlier.placeholder != extra.placeholder)
        });
        let body_tokens_once = distinct
            && self
                .body_tokens
                .iter()
                .all(|extra| occurrences(&body, &extra.placeholder) == Some(1));
        let augloop_once = self.augloop.as_ref().is_none_or(|exchange| {
            exchange
                .stages
                .iter()
                .flat_map(|stage| &stage.send)
                .try_fold(0, |total, message| {
                    occurrences(message, &exchange.placeholder).map(|count| total + count)
                })
                == Some(1)
        });
        body_tokens_once && augloop_once
    }

    /// Sent without an Authorization header, for pre-authenticated URLs such as upload sessions.
    pub fn anonymous_bytes(
        method: Method,
        url: impl Into<String>,
        headers: Vec<(String, String)>,
        body_base64: String,
    ) -> Self {
        Request {
            method,
            headers,
            anonymous: true,
            body_base64: Some(body_base64),
            ..Request::get(url)
        }
    }

    /// Sent without an Authorization header; a successful answer carries `{"base64": .., "contentType": ..}`.
    pub fn anonymous_binary_get(url: impl Into<String>, headers: Vec<(String, String)>) -> Self {
        Request {
            headers,
            anonymous: true,
            ..Request::binary_get(url)
        }
    }

    pub fn delete(url: impl Into<String>) -> Self {
        Request {
            method: Method::Delete,
            ..Request::get(url)
        }
    }

    pub fn with_body(method: Method, url: impl Into<String>, body: Value) -> Self {
        Request {
            method,
            url: url.into(),
            headers: Vec::new(),
            body: Some(body),
            binary: false,
            anonymous: false,
            body_base64: None,
            body_tokens: Vec::new(),
            signalr: None,
            augloop: None,
        }
    }
}

#[derive(Debug, Clone)]
pub struct ApiResponse {
    pub status: u16,
    pub body: Value,
    pub retry_after: Option<String>,
}

const MAILBOX_REFUSAL: &str = "Office365 backend request";
/// In the claims of a 401 that asks for a sign-in under a Conditional Access policy.
const POLICY_CLAIM: &str = "capolids";

/// A Conditional Access policy of the organization refuses this token. A newer one can pass when
/// the policy came after it, else only another sign-in helps.
pub fn is_policy_refusal(status: u16, body: &Value) -> bool {
    status == 401 && body.to_string().contains(POLICY_CLAIM)
}

impl ApiResponse {
    pub fn is_success(&self) -> bool {
        (200..300).contains(&self.status)
    }

    /// Teams took the token, but the Exchange server behind it did not answer. Every mailbox on an
    /// organization's own Exchange server gets this, so a new token changes nothing.
    pub fn is_mailbox_refusal(&self) -> bool {
        self.status == 401
            && self.body["message"]
                .as_str()
                .is_some_and(|message| message.contains(MAILBOX_REFUSAL))
    }

    pub(crate) fn asks_for_a_new_token(&self) -> bool {
        self.status == 401 && !self.is_mailbox_refusal()
    }

    pub(crate) fn asks_for_a_reload(&self) -> bool {
        self.asks_for_a_new_token() && !is_policy_refusal(self.status, &self.body)
    }
}

#[derive(Debug, Serialize)]
pub(crate) struct WireRequest<'a> {
    pub method: &'static str,
    pub url: &'a str,
    pub headers: serde_json::Map<String, Value>,
    pub body: Option<String>,
    #[serde(rename = "bodyBase64")]
    pub body_base64: Option<&'a str>,
    pub binary: bool,
    pub anonymous: bool,
    #[serde(rename = "bodyTokens")]
    pub body_tokens: &'a [BodyToken],
    pub signalr: Option<&'a SignalrExchange>,
    pub augloop: Option<&'a AugloopExchange>,
}

impl<'a> From<&'a Request> for WireRequest<'a> {
    fn from(request: &'a Request) -> Self {
        let mut headers: serde_json::Map<String, Value> = request
            .headers
            .iter()
            .map(|(name, value)| (name.clone(), Value::String(value.clone())))
            .collect();
        if request.body.is_some()
            && !headers
                .keys()
                .any(|name| name.eq_ignore_ascii_case("content-type"))
        {
            headers.insert("Content-Type".into(), "application/json".into());
        }
        WireRequest {
            method: request.method.as_str(),
            url: &request.url,
            headers,
            body: request.body.as_ref().map(Value::to_string),
            body_base64: request.body_base64.as_deref(),
            binary: request.binary,
            anonymous: request.anonymous,
            body_tokens: &request.body_tokens,
            signalr: request.signalr.as_ref(),
            augloop: request.augloop.as_ref(),
        }
    }
}

#[derive(Debug, Deserialize)]
pub(crate) struct WireResult {
    pub status: u16,
    #[serde(default)]
    pub body: Value,
    #[serde(default, rename = "retryAfter")]
    pub retry_after: Option<String>,
}

#[derive(Debug, Deserialize)]
pub(crate) struct Outcome {
    pub results: Option<Vec<WireResult>>,
    #[serde(default, rename = "refreshError")]
    pub refresh_error: Option<String>,
    #[serde(default)]
    pub page: Option<PageState>,
}

/// What the page held when it had no token, to tell an unreadable cache apart from a missing sign-in.
#[derive(Debug, Deserialize)]
pub(crate) struct PageState {
    pub visibility: String,
    pub plain: usize,
    pub sealed: usize,
    #[serde(default)]
    pub opened: usize,
}

impl std::fmt::Display for PageState {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            formatter,
            "page {}, {} plain / {} sealed cache entries ({} opened)",
            self.visibility, self.plain, self.sealed, self.opened
        )
    }
}

impl From<WireResult> for ApiResponse {
    fn from(wire: WireResult) -> Self {
        ApiResponse {
            status: wire.status,
            body: wire.body,
            retry_after: wire.retry_after,
        }
    }
}

/// How often `placeholder` occurs in `text`, counted like the page's `split`; `None` for an empty one.
fn occurrences(text: &str, placeholder: &str) -> Option<usize> {
    (!placeholder.is_empty()).then(|| text.matches(placeholder).count())
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn json_body_gets_content_type() {
        let request = Request::with_body(
            Method::Post,
            "https://graph.microsoft.com/v1.0/x",
            json!({"a": 1}),
        );
        let wire = WireRequest::from(&request);
        assert_eq!(wire.method, "POST");
        assert_eq!(wire.body.as_deref(), Some(r#"{"a":1}"#));
        assert_eq!(wire.headers["Content-Type"], "application/json");
    }

    #[test]
    fn explicit_content_type_is_kept() {
        let mut request = Request::with_body(Method::Post, "u", json!({}));
        request
            .headers
            .push(("content-type".into(), "text/plain".into()));
        let wire = WireRequest::from(&request);
        assert_eq!(wire.headers.len(), 1);
    }

    #[test]
    fn binary_get_is_flagged_on_the_wire() {
        let request = Request::binary_get("u");
        assert!(WireRequest::from(&request).binary);
        assert!(!WireRequest::from(&Request::get("u")).binary);
    }

    #[test]
    fn anonymous_bytes_travel_as_base64_without_a_content_type() {
        let request = Request::anonymous_bytes(
            Method::Put,
            "https://upload.example/session",
            vec![("Content-Range".into(), "bytes 0-2/3".into())],
            "AQID".into(),
        );
        let wire = serde_json::to_value(WireRequest::from(&request)).unwrap();
        assert_eq!(wire["method"], "PUT");
        assert_eq!(wire["anonymous"], true);
        assert_eq!(wire["bodyBase64"], "AQID");
        assert_eq!(wire["body"], Value::Null);
        assert!(wire["headers"].get("Content-Type").is_none());
        assert_eq!(wire["headers"]["Content-Range"], "bytes 0-2/3");
    }

    #[test]
    fn anonymous_binary_get_keeps_range_header_and_flags() {
        let request = Request::anonymous_binary_get(
            "https://download.example/file",
            vec![("Range".into(), "bytes=0-9".into())],
        );
        let wire = serde_json::to_value(WireRequest::from(&request)).unwrap();
        assert_eq!(wire["method"], "GET");
        assert_eq!(wire["anonymous"], true);
        assert_eq!(wire["binary"], true);
        assert_eq!(wire["bodyBase64"], Value::Null);
        assert_eq!(wire["headers"]["Range"], "bytes=0-9");
    }

    #[test]
    fn body_tokens_travel_as_placeholders() {
        let request = Request::with_body(Method::Post, "u", json!({"token": "@@t@@"}))
            .with_body_token(
                "https://api.spaces.skype.com",
                "user_impersonation",
                "@@t@@",
            );
        let wire = serde_json::to_value(WireRequest::from(&request)).unwrap();
        assert_eq!(
            wire["bodyTokens"][0]["resource"],
            "https://api.spaces.skype.com"
        );
        assert_eq!(wire["bodyTokens"][0]["placeholder"], "@@t@@");
        assert_eq!(wire["body"], r#"{"token":"@@t@@"}"#);
    }

    fn with_spaces_token(body: Value) -> Request {
        Request::with_body(Method::Post, "u", body).with_body_token(
            "https://api.spaces.skype.com",
            "user_impersonation",
            "@@t@@",
        )
    }

    #[test]
    fn a_body_token_placeholder_must_occur_exactly_once() {
        assert!(
            with_spaces_token(json!({"token": "@@t@@", "value": {"x": 1}}))
                .token_placeholders_unambiguous()
        );
        // A copy inside data from elsewhere, e.g. a bot's card, would get the token too.
        assert!(
            !with_spaces_token(json!({"token": "@@t@@", "value": {"x": "@@t@@"}}))
                .token_placeholders_unambiguous()
        );
        assert!(
            !with_spaces_token(json!({"token": "@@t@@", "value": {"x": "a@@t@@b"}}))
                .token_placeholders_unambiguous()
        );
        // Escaped in the source JSON, it is still the plain text once serialized for the page.
        let escaped: Value =
            serde_json::from_str(r#"{"token":"@@t@@","value":"\u0040@t@@"}"#).unwrap();
        assert!(!with_spaces_token(escaped).token_placeholders_unambiguous());
        assert!(!with_spaces_token(json!({"token": "none"})).token_placeholders_unambiguous());
        let without_body = Request::get("u").with_body_token("r", "s", "@@t@@");
        assert!(!without_body.token_placeholders_unambiguous());
        let empty =
            Request::with_body(Method::Post, "u", json!({"a": 1})).with_body_token("r", "s", "");
        assert!(!empty.token_placeholders_unambiguous());
        let shared =
            with_spaces_token(json!({"token": "@@t@@"})).with_body_token("r", "s", "@@t@@");
        assert!(!shared.token_placeholders_unambiguous());
        assert!(
            Request::with_body(Method::Post, "u", json!({"a": "@@t@@"}))
                .token_placeholders_unambiguous()
        );
    }

    fn augloop_sending(messages: &[&str]) -> Request {
        Request::augloop(
            "wss://augloop.example/",
            AugloopExchange {
                stages: vec![AugloopStage {
                    send: messages
                        .iter()
                        .map(|message| (*message).to_owned())
                        .collect(),
                    await_message_id: None,
                }],
                placeholder: "@@a@@".to_owned(),
                done_marker: "done".to_owned(),
                timeout_ms: 1,
                keepalive_ms: 1,
            },
        )
    }

    #[test]
    fn an_augloop_placeholder_must_occur_exactly_once() {
        assert!(
            augloop_sending(&[r#"{"authToken":"@@a@@"}"#, r#"{"text":"hi"}"#])
                .token_placeholders_unambiguous()
        );
        // A draft that quotes the placeholder must not receive the token.
        assert!(
            !augloop_sending(&[r#"{"authToken":"@@a@@"}"#, r#"{"text":"@@a@@"}"#])
                .token_placeholders_unambiguous()
        );
        assert!(!augloop_sending(&[r#"{"text":"hi"}"#]).token_placeholders_unambiguous());
    }

    #[test]
    fn get_has_no_body() {
        let request = Request::get("u");
        let wire = WireRequest::from(&request);
        assert!(wire.body.is_none() && wire.headers.is_empty());
    }

    #[test]
    fn parses_results_outcome() {
        let outcome: Outcome = serde_json::from_value(json!({
            "results": [{"status": 200, "retryAfter": null, "body": {"value": []}}, {"status": 429, "retryAfter": "4", "body": "slow"}]
        }))
        .unwrap();
        let responses: Vec<ApiResponse> = outcome
            .results
            .unwrap()
            .into_iter()
            .map(Into::into)
            .collect();
        assert_eq!(responses[0].status, 200);
        assert_eq!(responses[1].retry_after.as_deref(), Some("4"));
        assert!(!responses[1].is_success());
    }

    #[test]
    fn redirects_are_not_a_success() {
        let answer = |status| ApiResponse {
            status,
            body: Value::Null,
            retry_after: None,
        };
        assert!(answer(200).is_success());
        assert!(answer(204).is_success());
        assert!(!answer(301).is_success());
        assert!(!answer(302).is_success());
        assert!(!answer(307).is_success());
    }

    #[test]
    fn parses_no_token_outcome() {
        let outcome: Outcome =
            serde_json::from_value(json!({"noToken": true, "refreshError": "invalid_grant"}))
                .unwrap();
        assert!(outcome.results.is_none());
        assert_eq!(outcome.refresh_error.as_deref(), Some("invalid_grant"));
    }

    #[test]
    fn describes_the_page_state_of_a_no_token_outcome() {
        let outcome: Outcome = serde_json::from_value(json!({
            "noToken": true,
            "page": {"visibility": "hidden", "plain": 3, "sealed": 40, "opened": 38},
        }))
        .unwrap();
        assert_eq!(
            outcome.page.unwrap().to_string(),
            "page hidden, 3 plain / 40 sealed cache entries (38 opened)"
        );
    }
}
