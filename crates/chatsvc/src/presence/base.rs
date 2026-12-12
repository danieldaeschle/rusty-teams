use std::collections::HashMap;
use std::sync::LazyLock;
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use session::{App, Scope, Session};
use tokio::sync::Mutex;
use url::Url;

pub const DEFAULT_RESOURCE: &str = "https://presence.teams.microsoft.com";
const DISCOVER_BODY: &str = include_str!("../../assets/presence_base.js");
const RETRY_AFTER_FAILURE: Duration = Duration::from_secs(5 * 60);
const PROXY_HOSTS: [&str; 2] = ["teams.cloud.microsoft", "teams.cloud.microsoft.mcas.ms"];
const DIRECT_DOMAIN: &str = "presence.teams.microsoft.com";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PresenceEndpoint {
    pub base: String,
    pub resource: String,
}

impl Default for PresenceEndpoint {
    fn default() -> Self {
        PresenceEndpoint {
            base: format!("{DEFAULT_RESOURCE}/v1"),
            resource: DEFAULT_RESOURCE.to_owned(),
        }
    }
}

struct Known {
    endpoint: PresenceEndpoint,
    retry_at: Option<Instant>,
}

static ENDPOINTS: LazyLock<Mutex<HashMap<Option<String>, Known>>> = LazyLock::new(Mutex::default);

/// As Teams with `enableAfdPresenceEndpoint`: requests go to `regionGtms.presenceUPS` (the
/// `/ups/<region>/` proxy) with a token for `regionGtms.unifiedPresence`.
pub async fn resolve(session: &Session) -> PresenceEndpoint {
    let tenant = session.tenant().map(str::to_owned);
    let mut endpoints = ENDPOINTS.lock().await;
    if let Some(known) = endpoints.get(&tenant)
        && known
            .retry_at
            .is_none_or(|retry_at| Instant::now() < retry_at)
    {
        return known.endpoint.clone();
    }
    let discovered = discover(session).await;
    let known = Known {
        retry_at: discovered
            .is_none()
            .then(|| Instant::now() + RETRY_AFTER_FAILURE),
        endpoint: discovered.unwrap_or_default(),
    };
    let endpoint = known.endpoint.clone();
    endpoints.insert(tenant, known);
    endpoint
}

async fn discover(session: &Session) -> Option<PresenceEndpoint> {
    let scope = Scope::new("https://api.spaces.skype.com", "authorization.readwrite");
    let answer = session
        .run_with_token(App::Teams, &scope, DISCOVER_BODY, &json!({}), false)
        .await
        .ok()?;
    endpoint_from_answer(&answer)
}

pub fn endpoint_from_answer(answer: &Value) -> Option<PresenceEndpoint> {
    let gtm = |key: &str| answer.get(key).and_then(Value::as_str).and_then(parse);
    let resource = match gtm("direct")? {
        Gtm::Direct(origin) => origin,
        Gtm::Proxy(_) => return None,
    };
    let base = match gtm("afd") {
        Some(Gtm::Proxy(proxy)) => proxy,
        _ => resource.clone(),
    };
    Some(PresenceEndpoint {
        base: format!("{base}/v1"),
        resource,
    })
}

enum Gtm {
    Proxy(String),
    Direct(String),
}

/// The bearer goes to this URL, so only the Teams proxy and Microsoft presence hosts pass.
fn parse(gtm: &str) -> Option<Gtm> {
    let url = Url::parse(gtm).ok()?;
    if url.scheme() != "https"
        || url.port().is_some()
        || !url.username().is_empty()
        || url.password().is_some()
        || url.query().is_some()
    {
        return None;
    }
    let host = url.host_str()?;
    let path = url.path().trim_end_matches('/');
    if PROXY_HOSTS.contains(&host) && is_proxy_path(path) {
        Some(Gtm::Proxy(format!("https://{host}{path}")))
    } else if (host == DIRECT_DOMAIN || is_region_host(host)) && path.is_empty() {
        Some(Gtm::Direct(format!("https://{host}")))
    } else {
        None
    }
}

fn is_proxy_path(path: &str) -> bool {
    path.strip_prefix("/ups/").is_some_and(is_label)
}

fn is_region_host(host: &str) -> bool {
    host.strip_suffix(DIRECT_DOMAIN)
        .and_then(|prefix| prefix.strip_suffix('.'))
        .is_some_and(is_label)
}

fn is_label(text: &str) -> bool {
    !text.is_empty()
        && text
            .bytes()
            .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-')
}

#[cfg(test)]
mod tests {
    use super::*;

    fn endpoint(base: &str, resource: &str) -> Option<PresenceEndpoint> {
        Some(PresenceEndpoint {
            base: base.to_owned(),
            resource: resource.to_owned(),
        })
    }

    #[test]
    fn the_proxy_is_called_with_a_token_for_the_regional_host() {
        let answer = json!({
            "afd": "https://teams.cloud.microsoft/ups/noam/",
            "direct": "https://noam.presence.teams.microsoft.com/",
        });
        assert_eq!(
            endpoint_from_answer(&answer),
            endpoint(
                "https://teams.cloud.microsoft/ups/noam/v1",
                "https://noam.presence.teams.microsoft.com"
            )
        );
    }

    #[test]
    fn without_a_proxy_the_regional_host_is_called_directly() {
        let answer = json!({"afd": null, "direct": "https://presence.teams.microsoft.com/"});
        assert_eq!(
            endpoint_from_answer(&answer),
            endpoint(
                "https://presence.teams.microsoft.com/v1",
                "https://presence.teams.microsoft.com"
            )
        );
    }

    #[test]
    fn no_regional_host_means_no_endpoint() {
        let answer = json!({"afd": "https://teams.cloud.microsoft/ups/noam/", "direct": null});
        assert_eq!(endpoint_from_answer(&answer), None);
        assert_eq!(
            endpoint_from_answer(&json!({"error": "authz_http_401"})),
            None
        );
    }

    #[test]
    fn foreign_or_odd_urls_are_refused() {
        for gtm in [
            "http://teams.cloud.microsoft/ups/noam/",
            "https://teams.cloud.microsoft/api/chatsvc/emea/",
            "https://teams.cloud.microsoft/ups/no/am/",
            "https://teams.cloud.microsoft:8443/ups/noam/",
            "https://evil.example/ups/noam/",
            "https://presence.teams.microsoft.com.evil.example/",
            "https://evilpresence.teams.microsoft.com/",
            "https://presence.teams.microsoft.com/other/",
            "https://user@presence.teams.microsoft.com/",
            "not a url",
        ] {
            assert!(parse(gtm).is_none(), "{gtm}");
        }
    }
}
