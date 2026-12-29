use base64::Engine as _;
use chrono::{DateTime, NaiveDateTime, Utc};
use serde::Deserialize;
use serde_json::{Value, json};
use session::{Request, Session};
use url::Url;

use crate::cards::{CardTransport, SessionCardTransport, spaces_scope};
use crate::error::{Error, Result};

const MIDDLE_TIER: &str = "https://teams.cloud.microsoft/api/mt/emea/";
const CHECK_PAGE: &str =
    "https://statics.teams.cdn.office.net/evergreen-assets/safelinks/2/atp-safelinks.html";
const CHECKED_SCHEMES: [&str; 4] = ["http", "https", "ftp", "ftps"];
const SHAREPOINT_DOMAINS: [&str; 6] = [
    "sharepoint.com",
    "sharepoint-df.com",
    "sharepoint.de",
    "sharepoint.cn",
    "sharepoint-mil.us",
    "sharepoint.us",
];
const TEAMS_HOSTS: [&str; 4] = [
    "teams.microsoft.com",
    "teams.cloud.microsoft",
    "teams.live.com",
    "teams.microsoft.us",
];
/// SharePoint checks a link itself when Teams put these on it.
const SHAREPOINT_CHECK_PARAMETERS: [&str; 3] = ["xsdata", "sdata", "ovuser"];

/// Whether the organization lets Defender check a link at the click, and what the check page needs.
#[derive(Clone, PartialEq, Eq)]
pub struct SafeLinksPolicy {
    pub enabled: bool,
    pub expires: Option<DateTime<Utc>>,
    cookie: String,
    web_affinitized_url: String,
    reputation_url: String,
}

impl std::fmt::Debug for SafeLinksPolicy {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("SafeLinksPolicy")
            .field("enabled", &self.enabled)
            .field("expires", &self.expires)
            .finish_non_exhaustive()
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct PolicyAnswer {
    #[serde(rename = "isATPSafelinksEnabled")]
    enabled: bool,
    cookie: Option<String>,
    web_affinitized_url: Option<String>,
}

impl SafeLinksPolicy {
    pub fn parse(body: &Value, middle_tier: &str) -> Result<Self> {
        let answer = PolicyAnswer::deserialize(body)
            .map_err(|_| Error::UnexpectedAnswer("safe links policy".into()))?;
        let cookie = answer.cookie.unwrap_or_default();
        Ok(Self {
            enabled: answer.enabled,
            expires: cookie_expiry(&cookie),
            cookie,
            web_affinitized_url: answer.web_affinitized_url.unwrap_or_default(),
            reputation_url: format!("{middle_tier}beta/atpsafelinks/geturlreputationsitev2/"),
        })
    }

    /// The page that checks `link` and goes on to it. `None` when the link opens as it is.
    pub fn check_page(&self, link: &str, locale: &str, session_id: &str) -> Option<String> {
        if !self.enabled || self.cookie.is_empty() || self.web_affinitized_url.is_empty() {
            return None;
        }
        if !needs_check(link) {
            return None;
        }
        let click = json!({"AppName": "Teams-Desktop", "AppVersion": crate::CLIENT_VERSION});
        let click = base64::engine::general_purpose::STANDARD.encode(click.to_string());
        let mut page = Url::parse(CHECK_PAGE).ok()?;
        page.query_pairs_mut()
            .append_pair("url", link)
            .append_pair("locale", &locale.to_ascii_lowercase())
            .append_pair("dest", &self.reputation_url)
            .append_pair("pc", &self.cookie)
            .append_pair("wau", &self.web_affinitized_url)
            .append_pair("si", "")
            .append_pair("sd", "")
            .append_pair("ce", "prod")
            .append_pair("cv", crate::CLIENT_VERSION)
            .append_pair("ssid", session_id)
            .append_pair("ring", "general")
            .append_pair("clickparams", &click);
        Some(page.into())
    }
}

/// Teams opens its own links itself and leaves SharePoint links that carry the check to SharePoint.
pub fn needs_check(link: &str) -> bool {
    let Ok(url) = Url::parse(link) else {
        return false;
    };
    if !CHECKED_SCHEMES.contains(&url.scheme()) {
        return false;
    }
    let host = url.host_str().unwrap_or_default();
    if TEAMS_HOSTS.iter().any(|teams| {
        host == *teams
            || host
                .strip_suffix(teams)
                .is_some_and(|rest| rest.ends_with('.'))
    }) && url.path().starts_with("/l/")
    {
        return false;
    }
    let sharepoint = SHAREPOINT_DOMAINS.iter().any(|domain| {
        host.strip_suffix(domain)
            .is_some_and(|rest| rest.ends_with('.'))
    });
    let checked_by_sharepoint = SHAREPOINT_CHECK_PARAMETERS
        .iter()
        .all(|name| url.query_pairs().any(|(key, _)| key == *name));
    !(sharepoint && checked_by_sharepoint)
}

fn cookie_expiry(cookie: &str) -> Option<DateTime<Utc>> {
    let expires = cookie
        .split(';')
        .find_map(|part| part.trim().strip_prefix("expires="))?
        .replace('-', " ");
    NaiveDateTime::parse_from_str(&expires, "%a, %d %b %Y %H:%M:%S GMT")
        .ok()
        .map(|time| time.and_utc())
}

pub struct SafeLinksClient<T: CardTransport = SessionCardTransport> {
    transport: T,
    middle_tier: String,
}

impl SafeLinksClient<SessionCardTransport> {
    pub async fn new(session: &Session) -> Self {
        let middle_tier = crate::endpoints::resolve(session)
            .await
            .rewrite_url(MIDDLE_TIER);
        Self::with_transport(SessionCardTransport::new(session), &middle_tier)
    }
}

impl<T: CardTransport> SafeLinksClient<T> {
    pub fn with_transport(transport: T, middle_tier: &str) -> Self {
        Self {
            transport,
            middle_tier: middle_tier.to_owned(),
        }
    }

    pub async fn read_policy(&self) -> Result<SafeLinksPolicy> {
        let url = format!("{}beta/atpsafelinks/getpolicy/", self.middle_tier);
        let answer = self
            .transport
            .send(Request::get(url), spaces_scope())
            .await?;
        if !answer.is_success() {
            return Err(Error::Session(session::Error::api(
                answer.status,
                "atpsafelinks/getpolicy",
                answer.body,
            )));
        }
        SafeLinksPolicy::parse(&answer.body, &self.middle_tier)
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use super::*;

    const COOKIE: &str = "policy=abc; expires=Wed, 30-Dec-2026 10:00:00 GMT; path=/; secure";

    fn policy(enabled: bool) -> SafeLinksPolicy {
        let body = json!({
            "isATPSafelinksEnabled": enabled,
            "policyTTL": 86400,
            "cookie": COOKIE,
            "webAffinitizedUrl": "https://emea01.safelinks.example/",
        });
        SafeLinksPolicy::parse(&body, MIDDLE_TIER).unwrap()
    }

    #[test]
    fn the_check_page_gets_the_link_and_the_policy() {
        let link = "https://fabrikam.example/a?b=c&d=ü#top";
        let page = policy(true).check_page(link, "pt-BR", "session").unwrap();
        assert!(page.starts_with(CHECK_PAGE));
        let page = Url::parse(&page).unwrap();
        let values: HashMap<_, _> = page.query_pairs().into_owned().collect();
        assert_eq!(values["url"], link);
        assert_eq!(values["pc"], COOKIE);
        assert_eq!(values["wau"], "https://emea01.safelinks.example/");
        assert_eq!(values["locale"], "pt-br");
        assert_eq!(
            values["dest"],
            "https://teams.cloud.microsoft/api/mt/emea/beta/atpsafelinks/geturlreputationsitev2/"
        );
    }

    #[test]
    fn a_link_opens_as_it_is_without_the_policy() {
        let link = "https://fabrikam.example/";
        assert_eq!(policy(false).check_page(link, "en", "session"), None);
        let bare = SafeLinksPolicy::parse(&json!({"isATPSafelinksEnabled": true}), MIDDLE_TIER);
        assert_eq!(bare.unwrap().check_page(link, "en", "session"), None);
        assert!(SafeLinksPolicy::parse(&Value::Null, MIDDLE_TIER).is_err());
    }

    #[test]
    fn the_policy_ends_with_its_cookie() {
        let end = policy(true).expires.unwrap();
        assert_eq!(end.to_rfc3339(), "2026-12-30T10:00:00+00:00");
        assert_eq!(
            cookie_expiry("p=1; expires=Wed, 30 Dec 2026 10:00:00 GMT; path=/"),
            Some(end)
        );
        assert_eq!(cookie_expiry("p=1; path=/"), None);
    }

    #[test]
    fn only_web_links_that_nobody_else_checks_are_checked() {
        for link in [
            "https://fabrikam.example/",
            "http://fabrikam.example/l/chat",
            "https://contoso.sharepoint.com/x.docx",
            "https://evilsharepoint.com/?xsdata=1&sdata=2&ovuser=3",
            "https://teams.microsoft.com/other",
        ] {
            assert!(needs_check(link), "{link}");
        }
        for link in [
            "mailto:a@fabrikam.example",
            "https://teams.microsoft.com/l/channel/1",
            "https://contoso.sharepoint.com/x?xsdata=1&sdata=2&ovuser=3",
        ] {
            assert!(!needs_check(link), "{link}");
        }
    }

    struct Answer(Value);

    impl CardTransport for Answer {
        async fn send(
            &self,
            request: Request,
            scope: session::Scope,
        ) -> Result<session::ApiResponse> {
            assert_eq!(
                request.url,
                "https://teams.microsoft.com/api/mt/amer/beta/atpsafelinks/getpolicy/"
            );
            assert_eq!(scope, spaces_scope());
            Ok(session::ApiResponse {
                status: 200,
                body: self.0.clone(),
                retry_after: None,
            })
        }
    }

    #[tokio::test]
    async fn the_policy_is_read_from_the_region_of_the_account() {
        let answer = Answer(json!({"isATPSafelinksEnabled": false}));
        let client =
            SafeLinksClient::with_transport(answer, "https://teams.microsoft.com/api/mt/amer/");
        assert!(!client.read_policy().await.unwrap().enabled);
    }
}
