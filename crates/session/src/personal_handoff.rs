//! Cookies that carry a Teams Free sign-in from the work browser into the personal profile.
//!
//! A custom-domain Microsoft account can look unknown to `GetUserRealm`, so the cold start opens the
//! work window. After that window lands on Teams Free the personal profile is still empty, and
//! without these cookies the user would sign in a second time. The profiles stay separate: only
//! the live-session cookies move, and session cookies get an expiry so they survive the relaunch.

use std::collections::HashSet;

use serde_json::{Map, Value, json};

use crate::personal_account::personal_accounts_match;

/// How long a copied session cookie stays after the handoff. The personal profile renews the
/// Microsoft session on its own; this only has to outlive the browser restart.
const SESSION_LIFETIME_SECS: u64 = 14 * 24 * 60 * 60;

const CARRIED_FIELDS: [&str; 10] = [
    "name",
    "value",
    "path",
    "secure",
    "httpOnly",
    "sameSite",
    "priority",
    "partitionKey",
    "sourceScheme",
    "sourcePort",
];

/// True when the work Teams Free page still names the account saved at the handoff.
/// Cookies are copied only then, so a later profile check is not the first identity gate.
pub fn carry_session_for_account(expected: Option<&str>, observed: Option<&str>) -> bool {
    let expected = expected
        .map(str::trim)
        .filter(|account| !account.is_empty());
    let observed = observed
        .map(str::trim)
        .filter(|account| !account.is_empty());
    match (expected, observed) {
        (Some(expected), Some(observed)) => personal_accounts_match(expected, observed),
        _ => false,
    }
}

/// `Storage.setCookies` parameters for the Teams Free session in `get_cookies`.
/// `None` when the work browser holds no personal-session cookie.
pub fn personal_session_cookies(get_cookies: &Value, now_secs: u64) -> Option<Value> {
    let fallback = now_secs.saturating_add(SESSION_LIFETIME_SECS);
    let cookies: Vec<Value> = get_cookies["cookies"]
        .as_array()?
        .iter()
        .filter(|cookie| cookie_host(cookie).is_some_and(personal_session_host))
        .filter_map(|cookie| cookie_param(cookie, now_secs, fallback))
        .collect();
    (!cookies.is_empty()).then(|| json!({ "cookies": cookies }))
}

fn cookie_host(cookie: &Value) -> Option<&str> {
    cookie["domain"].as_str()
}

fn personal_session_host(domain: &str) -> bool {
    let host = domain.trim_start_matches('.').to_ascii_lowercase();
    host == "live.com"
        || host.ends_with(".live.com")
        || host == "login.microsoftonline.com"
        || host.ends_with(".login.microsoftonline.com")
}

fn cookie_param(cookie: &Value, now_secs: u64, fallback: u64) -> Option<Value> {
    let domain = cookie["domain"].as_str()?;
    let path = cookie["path"].as_str().unwrap_or("/");
    let mut param: Map<String, Value> = CARRIED_FIELDS
        .iter()
        .filter_map(|field| Some(((*field).to_owned(), cookie.get(*field)?.clone())))
        .collect();
    if domain.starts_with('.') {
        param.insert("domain".into(), Value::String(domain.to_owned()));
    } else {
        // A host-only cookie set through `domain` would turn into a domain cookie; `url` keeps it host-only.
        param.insert(
            "url".into(),
            Value::String(format!("https://{domain}{path}")),
        );
    }
    param.insert(
        "expires".into(),
        json!(kept_expiry(cookie, now_secs, fallback)),
    );
    Some(Value::Object(param))
}

fn kept_expiry(cookie: &Value, now_secs: u64, fallback: u64) -> u64 {
    let expires = cookie["expires"].as_f64().unwrap_or(-1.0);
    if expires > now_secs as f64 {
        expires as u64
    } else {
        fallback
    }
}

fn cookie_key(cookie: &Value) -> Option<(String, String, String)> {
    Some((
        cookie["name"].as_str()?.to_owned(),
        cookie["domain"].as_str()?.to_ascii_lowercase(),
        cookie["path"].as_str().unwrap_or("/").to_owned(),
    ))
}

fn expired_cookie_param(cookie: &Value) -> Option<Value> {
    let domain = cookie["domain"].as_str()?;
    let path = cookie["path"].as_str().unwrap_or("/");
    let mut param = Map::new();
    param.insert("name".into(), cookie.get("name")?.clone());
    param.insert("value".into(), json!(""));
    param.insert("path".into(), json!(path));
    param.insert("expires".into(), json!(0));
    if domain.starts_with('.') {
        param.insert("domain".into(), Value::String(domain.to_owned()));
    } else {
        param.insert(
            "url".into(),
            Value::String(format!("https://{domain}{path}")),
        );
    }
    Some(Value::Object(param))
}

/// `Storage.setCookies` parameters that put a personal profile back after a failed carry.
/// Snapshot cookies are written again, and Teams Free cookies the copy added are expired.
/// Other profile cookies stay untouched.
pub fn cookies_restored_after_failed_carry(
    before: &Value,
    after: &Value,
    now_secs: u64,
) -> Option<Value> {
    let before_cookies = before["cookies"].as_array()?;
    let after_cookies = after["cookies"].as_array().cloned().unwrap_or_default();
    let before_keys: HashSet<_> = before_cookies.iter().filter_map(cookie_key).collect();
    let mut cookies = Vec::new();
    for cookie in before_cookies {
        if cookie_host(cookie).is_some_and(personal_session_host)
            && let Some(param) = cookie_param(
                cookie,
                now_secs,
                now_secs.saturating_add(SESSION_LIFETIME_SECS),
            )
        {
            cookies.push(param);
        }
    }
    for cookie in &after_cookies {
        let Some(key) = cookie_key(cookie) else {
            continue;
        };
        if before_keys.contains(&key) {
            continue;
        }
        if cookie_host(cookie).is_some_and(personal_session_host)
            && let Some(param) = expired_cookie_param(cookie)
        {
            cookies.push(param);
        }
    }
    (!cookies.is_empty()).then(|| json!({ "cookies": cookies }))
}

#[cfg(test)]
mod tests {
    use super::*;

    const NOW: u64 = 1_800_000_000;

    fn jar() -> Value {
        json!({"cookies": [
            {"name": "MSPAuth", "value": "live", "domain": ".live.com", "path": "/",
             "expires": -1, "httpOnly": true, "secure": true, "sameSite": "None"},
            {"name": "__Host-MSAAUTHP", "value": "host", "domain": "login.live.com", "path": "/",
             "expires": NOW + 60, "httpOnly": true, "secure": true, "sameSite": "None"},
            {"name": "esctx", "value": "ctx", "domain": "login.microsoftonline.com", "path": "/",
             "expires": -1, "httpOnly": true, "secure": true},
            {"name": "skypetoken", "value": "work", "domain": "teams.cloud.microsoft", "path": "/",
             "expires": -1, "httpOnly": true, "secure": true},
            {"name": "__cf_bm", "value": "cdn", "domain": ".public.onecdn.static.microsoft", "path": "/",
             "expires": NOW + 60, "httpOnly": true, "secure": true}
        ]})
    }

    #[test]
    fn keeps_the_live_session_and_drops_the_work_profile_cookies() {
        let params = personal_session_cookies(&jar(), NOW).unwrap();
        let cookies = params["cookies"].as_array().unwrap();
        let names: Vec<&str> = cookies
            .iter()
            .map(|cookie| cookie["name"].as_str().unwrap())
            .collect();
        assert_eq!(names, ["MSPAuth", "__Host-MSAAUTHP", "esctx"]);
    }

    #[test]
    fn a_session_cookie_gets_an_expiry_and_a_live_cookie_keeps_its_own() {
        let params = personal_session_cookies(&jar(), NOW).unwrap();
        let cookies = params["cookies"].as_array().unwrap();
        assert_eq!(cookies[0]["expires"], NOW + SESSION_LIFETIME_SECS);
        assert_eq!(cookies[0]["domain"], ".live.com");
        assert_eq!(cookies[1]["expires"], NOW + 60);
        assert_eq!(cookies[1]["url"], "https://login.live.com/");
        assert!(cookies[1].get("domain").is_none());
    }

    #[test]
    fn a_work_only_jar_carries_nothing() {
        let jar = json!({"cookies": [
            {"name": "msal.cache.encryption", "value": "k", "domain": "teams.cloud.microsoft",
             "path": "/", "expires": -1}
        ]});
        assert!(personal_session_cookies(&jar, NOW).is_none());
    }

    #[test]
    fn cookies_move_only_for_the_named_handoff_account() {
        assert!(carry_session_for_account(
            Some("Ada@Example.Test"),
            Some("ada@example.test")
        ));
        assert!(!carry_session_for_account(
            Some("ada@example.test"),
            Some("other@example.test")
        ));
        assert!(!carry_session_for_account(Some("ada@example.test"), None));
        assert!(!carry_session_for_account(None, Some("ada@example.test")));
    }

    #[test]
    fn a_failed_carry_restores_the_previous_live_cookies() {
        let before = json!({"cookies": [
            {"name": "MSPAuth", "value": "old", "domain": ".live.com", "path": "/",
             "expires": -1, "httpOnly": true, "secure": true}
        ]});
        let after = json!({"cookies": [
            {"name": "MSPAuth", "value": "new", "domain": ".live.com", "path": "/",
             "expires": NOW + 60, "httpOnly": true, "secure": true},
            {"name": "esctx", "value": "ctx", "domain": "login.microsoftonline.com", "path": "/",
             "expires": NOW + 60, "httpOnly": true, "secure": true},
            {"name": "theme", "value": "dark", "domain": "teams.live.com", "path": "/",
             "expires": NOW + 60}
        ]});
        let params = cookies_restored_after_failed_carry(&before, &after, NOW).unwrap();
        let cookies = params["cookies"].as_array().unwrap();
        assert_eq!(cookies.len(), 3);
        assert_eq!(cookies[0]["name"], "MSPAuth");
        assert_eq!(cookies[0]["value"], "old");
        assert_eq!(cookies[0]["expires"], NOW + SESSION_LIFETIME_SECS);
        assert_eq!(cookies[1]["name"], "esctx");
        assert_eq!(cookies[1]["expires"], 0);
        assert_eq!(cookies[2]["name"], "theme");
        assert_eq!(cookies[2]["expires"], 0);
    }
}
