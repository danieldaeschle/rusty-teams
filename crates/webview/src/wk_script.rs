//! What the WebKit host puts into the page and reads back, without WebKit itself.

use serde_json::{Map, Value, json};
use session::TabEvent;
use sha2::{Digest as _, Sha256};

/// What the session layer takes as "the document is still loading, run it again".
const LOADING_DOCUMENT: &str = "Access is denied for this document";

/// The body of an async function that answers with the expression's value as JSON text.
pub(crate) fn evaluate_body(expression: &str) -> String {
    let expression = expression
        .trim_end_matches(|character: char| character.is_whitespace() || character == ';');
    format!(
        "try {{\nconst __answer = await (\n{expression}\n);\n\
         return JSON.stringify({{value: __answer === undefined ? null : __answer}});\n\
         }} catch (error) {{\n\
         const loading = error && error.name === 'SecurityError' && !/^https?:/.test(location.protocol);\n\
         return JSON.stringify({{error: loading ? '{LOADING_DOCUMENT}' : String(error)}});\n}}"
    )
}

/// The answer of [`evaluate_body`] in the shape `Runtime.evaluate` has.
pub(crate) fn evaluate_answer(text: &str) -> Value {
    let mut answer = serde_json::from_str::<Value>(text).unwrap_or_default();
    match answer.get("error") {
        Some(error) => json!({"exceptionDetails": {"text": error}}),
        None => json!({"result": {"value": answer["value"].take()}}),
    }
}

/// Defines `window[name]`, which hands its text to the host.
pub(crate) fn binding_script(name: &str) -> String {
    let name = Value::from(name);
    format!(
        "window[{name}] = (payload) => window.webkit.messageHandlers[{name}].postMessage(String(payload));"
    )
}

pub(crate) fn binding_event(name: &str, payload: &str) -> TabEvent {
    TabEvent {
        method: "Runtime.bindingCalled".to_owned(),
        params: json!({"name": name, "payload": payload}),
    }
}

pub(crate) fn navigated_event(url: &str) -> TabEvent {
    TabEvent {
        method: "Page.frameNavigated".to_owned(),
        params: json!({"frame": {"id": "main", "url": url}}),
    }
}

#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Cookie {
    pub name: String,
    pub value: String,
    /// Without a leading dot only this host gets the cookie.
    pub domain: String,
    pub path: String,
    /// Seconds since 1970. `None` ends with the session.
    pub expires: Option<f64>,
    pub secure: bool,
    pub http_only: bool,
}

impl Cookie {
    /// One entry of `Storage.setCookies`: the host comes as `domain` or as `url`.
    pub(crate) fn from_params(params: &Value) -> Option<Cookie> {
        let text = |key: &str| {
            params[key]
                .as_str()
                .filter(|text| !text.is_empty())
                .map(str::to_owned)
        };
        let domain = text("domain").or_else(|| {
            let url = url::Url::parse(params["url"].as_str()?).ok()?;
            url.host_str().map(str::to_owned)
        })?;
        Some(Cookie {
            name: text("name")?,
            value: text("value").unwrap_or_default(),
            domain,
            path: text("path").unwrap_or_else(|| "/".to_owned()),
            expires: params["expires"].as_f64().filter(|seconds| *seconds > 0.),
            secure: params["secure"] == true,
            http_only: params["httpOnly"] == true,
        })
    }

    /// One entry of the answer to `Storage.getCookies`.
    pub(crate) fn to_answer(&self) -> Value {
        let mut answer = Map::from_iter([
            ("name".to_owned(), json!(self.name)),
            ("value".to_owned(), json!(self.value)),
            ("domain".to_owned(), json!(self.domain)),
            ("path".to_owned(), json!(self.path)),
            ("secure".to_owned(), json!(self.secure)),
            ("httpOnly".to_owned(), json!(self.http_only)),
            ("session".to_owned(), json!(self.expires.is_none())),
        ]);
        if let Some(expires) = self.expires {
            answer.insert("expires".to_owned(), json!(expires));
        }
        Value::Object(answer)
    }
}

/// The UUID WebKit keeps the store `name` under. The same name has to give the same one for
/// ever: another one is an empty store and a new sign-in.
pub(crate) fn store_uuid(name: &str) -> String {
    let digest = Sha256::digest(format!("rusty-teams web store {name}"));
    let mut uuid = [0; 16];
    uuid.copy_from_slice(&digest[..16]);
    uuid[6] = uuid[6] & 0x0f | 0x80;
    uuid[8] = uuid[8] & 0x3f | 0x80;
    let hex: String = uuid.iter().map(|byte| format!("{byte:02X}")).collect();
    [
        &hex[..8],
        &hex[8..12],
        &hex[12..16],
        &hex[16..20],
        &hex[20..],
    ]
    .join("-")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_expression_keeps_its_value_after_a_closing_semicolon_or_comment() {
        let body = evaluate_body("(() => 1)(); \n;");
        assert!(body.contains("await (\n(() => 1)()\n);"), "{body}");
        let body = evaluate_body("1 // one");
        assert!(body.contains("await (\n1 // one\n);"), "{body}");
    }

    #[test]
    fn an_answer_reads_like_the_browser_protocol() {
        assert_eq!(
            evaluate_answer(r#"{"value":{"a":1}}"#),
            json!({"result": {"value": {"a": 1}}})
        );
        assert_eq!(
            evaluate_answer("{}"),
            json!({"result": {"value": null}}),
            "a function has no JSON"
        );
        assert_eq!(
            evaluate_answer(r#"{"error":"Error: boom"}"#),
            json!({"exceptionDetails": {"text": "Error: boom"}})
        );
    }

    #[test]
    fn events_have_the_shape_the_session_reads() {
        assert!(binding_script("a\"b").contains(r#"window["a\"b"] ="#));
        let event = binding_event("sink", "{}");
        assert_eq!(event.binding_payload("sink"), Some("{}"));
        let event = navigated_event("https://teams.cloud.microsoft/");
        assert_eq!(event.method, "Page.frameNavigated");
        assert!(event.params.pointer("/frame/parentId").is_none());
    }

    #[test]
    fn a_cookie_takes_its_host_from_the_domain_or_the_url() {
        let cookie = Cookie::from_params(&json!({
            "name": "msal.cache.encryption", "value": "k", "secure": true,
            "url": "https://teams.cloud.microsoft/", "path": "/", "expires": 2_000_000_000.,
        }))
        .unwrap();
        assert_eq!(cookie.domain, "teams.cloud.microsoft");
        assert_eq!(cookie.to_answer()["session"], false);
        assert_eq!(Cookie::from_params(&cookie.to_answer()), Some(cookie));

        assert_eq!(Cookie::from_params(&json!({"name": "x"})), None);
        assert_eq!(Cookie::from_params(&json!({"domain": "a.b"})), None);
        let session =
            Cookie::from_params(&json!({"name": "x", "domain": ".a.b", "expires": -1})).unwrap();
        assert_eq!(session.expires, None);
        assert_eq!(session.to_answer()["session"], true);
    }

    #[test]
    fn a_store_keeps_its_uuid() {
        assert_eq!(store_uuid("work"), "ECE933BF-788D-83EE-95BB-A5E28C6037EF");
        assert_ne!(store_uuid("work"), store_uuid("personal"));
    }
}
