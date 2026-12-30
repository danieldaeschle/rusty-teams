use serde::Deserialize;

/// Defender for Cloud Apps (Conditional Access App Control) proxies the app on `<host>.mcas.ms`.
pub const MCAS_SUFFIX: &str = ".mcas.ms";

/// Outlook tabs earlier versions opened next to Teams; nothing uses them any more.
pub const RETIRED_HOSTS: [&str; 2] = ["outlook.office.com", "outlook.cloud.microsoft"];

/// The real app host, also when a MCAS session proxy sits in front of it
/// (`teams.cloud.microsoft.mcas.ms` is `teams.cloud.microsoft`).
pub fn unproxied_host(host: &str) -> &str {
    host.strip_suffix(MCAS_SUFFIX).unwrap_or(host)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum App {
    Teams,
    /// Teams Free on `teams.live.com` (ADR 0031). Not in [`App::ALL`] until the personal session is wired.
    Personal,
}

impl App {
    /// Work-account tabs only.
    pub const ALL: [App; 1] = [App::Teams];
    /// Personal Teams Free tab set (ADR 0031).
    pub const PERSONAL: [App; 1] = [App::Personal];

    pub fn origins(self) -> &'static [&'static str] {
        match self {
            App::Teams => &[
                "https://teams.cloud.microsoft",
                "https://teams.microsoft.com",
                "https://gov.teams.microsoft.us",
                "https://dod.teams.microsoft.us",
            ],
            App::Personal => &["https://teams.live.com"],
        }
    }

    /// With `mcas` the URL goes through the MCAS proxy, where the MSAL cache of a proxied
    /// tenant lives. Personal Teams Free is not proxied through MCAS in this client.
    pub fn start_url(self, mcas: bool) -> &'static str {
        match (self, mcas) {
            (App::Teams, false) => "https://teams.cloud.microsoft/",
            (App::Teams, true) => "https://teams.cloud.microsoft.mcas.ms/",
            (App::Personal, _) => "https://teams.live.com/",
        }
    }

    /// A static page on the app origin: keeps the MSAL cache reachable without running the app.
    pub fn park_url(self, mcas: bool) -> &'static str {
        match (self, mcas) {
            (App::Teams, false) => "https://teams.cloud.microsoft/robots.txt",
            (App::Teams, true) => "https://teams.cloud.microsoft.mcas.ms/robots.txt",
            (App::Personal, _) => "https://teams.live.com/robots.txt",
        }
    }

    fn tab_host(tab_url: &str) -> Option<String> {
        let parsed = url::Url::parse(tab_url).ok()?;
        let valid = parsed.scheme() == "https"
            && parsed.port().is_none()
            && parsed.username().is_empty()
            && parsed.password().is_none();
        valid
            .then(|| parsed.host_str().map(str::to_owned))
            .flatten()
    }

    /// The start URL that names the account to sign in. Without a name Teams Free stops at a page
    /// that offers the sign-in instead of going there.
    pub fn start_url_for(self, login_hint: Option<&str>) -> String {
        let start = self.start_url(false);
        login_hint
            .and_then(|hint| url::Url::parse_with_params(start, [("login_hint", hint)]).ok())
            .map_or_else(|| start.to_owned(), String::from)
    }

    /// The start URL on the same origin as `tab_url`, so waking a parked tab keeps its cache.
    pub fn start_url_like(self, tab_url: &str) -> &'static str {
        match (self, Self::tab_host(tab_url).as_deref()) {
            (App::Teams, Some("teams.microsoft.com")) => "https://teams.microsoft.com/",
            (App::Teams, Some("teams.microsoft.com.mcas.ms")) => {
                "https://teams.microsoft.com.mcas.ms/"
            }
            (App::Teams, Some("gov.teams.microsoft.us")) => "https://gov.teams.microsoft.us/",
            (App::Teams, Some("dod.teams.microsoft.us")) => "https://dod.teams.microsoft.us/",
            _ => self.start_url(is_mcas_url(tab_url)),
        }
    }

    /// The park URL on the same origin as `tab_url`, so parking keeps the tab's MSAL cache.
    pub fn park_url_like(self, tab_url: &str) -> &'static str {
        match (self, Self::tab_host(tab_url).as_deref()) {
            (App::Teams, Some("teams.microsoft.com")) => "https://teams.microsoft.com/robots.txt",
            (App::Teams, Some("teams.microsoft.com.mcas.ms")) => {
                "https://teams.microsoft.com.mcas.ms/robots.txt"
            }
            (App::Teams, Some("gov.teams.microsoft.us")) => {
                "https://gov.teams.microsoft.us/robots.txt"
            }
            (App::Teams, Some("dod.teams.microsoft.us")) => {
                "https://dod.teams.microsoft.us/robots.txt"
            }
            _ => self.park_url(is_mcas_url(tab_url)),
        }
    }

    pub fn is_park_url(self, url: &str) -> bool {
        let Ok(parsed) = url::Url::parse(url) else {
            return false;
        };
        let Some(host) = parsed.host_str().filter(|_| {
            parsed.scheme() == "https"
                && parsed.port().is_none()
                && parsed.username().is_empty()
                && parsed.password().is_none()
        }) else {
            return false;
        };
        let host = host.strip_suffix(MCAS_SUFFIX).unwrap_or(host);
        let known_host = self
            .origins()
            .iter()
            .any(|origin| origin.strip_prefix("https://") == Some(host));
        known_host && parsed.path() == "/robots.txt"
    }

    /// True when `url` is an https page on one of the app hosts, directly or through the
    /// MCAS proxy. The host must match exactly, a look-alike host is not the app.
    pub fn is_app_url(self, url: &str) -> bool {
        let Ok(parsed) = url::Url::parse(url) else {
            return false;
        };
        let Some(host) = parsed.host_str().filter(|_| parsed.scheme() == "https") else {
            return false;
        };
        let host = host.strip_suffix(MCAS_SUFFIX).unwrap_or(host);
        self.origins()
            .iter()
            .any(|origin| origin.strip_prefix("https://") == Some(host))
    }
}

/// True when `url` is an https page on a host behind the MCAS proxy.
pub fn is_mcas_url(url: &str) -> bool {
    url::Url::parse(url).is_ok_and(|parsed| {
        parsed.scheme() == "https"
            && parsed
                .host_str()
                .is_some_and(|host| host.len() > MCAS_SUFFIX.len() && host.ends_with(MCAS_SUFFIX))
    })
}

impl std::fmt::Display for App {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(match self {
            App::Teams => "teams",
            App::Personal => "teams-personal",
        })
    }
}

const LOGIN_ORIGINS: [&str; 3] = [
    "https://login.microsoftonline.com",
    "https://login.microsoftonline.us",
    "https://login.live.com",
];

#[derive(Debug, Clone, Deserialize)]
pub struct Target {
    #[serde(rename = "type")]
    pub kind: String,
    #[serde(default)]
    pub url: String,
    #[serde(default, rename = "webSocketDebuggerUrl")]
    pub websocket_url: Option<String>,
    /// Present in `Target.getTargets` (approval mode); absent from `/json/list`.
    #[serde(default, rename = "targetId")]
    pub target_id: Option<String>,
}

pub fn find_app_tab(targets: &[Target], app: App) -> Option<&Target> {
    targets.iter().find(|target| {
        target.kind == "page" && target.websocket_url.is_some() && app.is_app_url(&target.url)
    })
}

pub fn is_login_url(url: &str) -> bool {
    LOGIN_ORIGINS.iter().any(|origin| is_on_origin(url, origin))
        || url::Url::parse(url).is_ok_and(|parsed| {
            parsed.scheme() == "https"
                && parsed.host_str() == Some("login.microsoft.com")
                && parsed.port().is_none()
                && parsed.path() == "/common/bridge/fido"
        })
}

/// True when `url` is an HTTPS page that may be an organization's federated identity provider:
/// excludes Microsoft login pages, all known Teams app hosts, retired Outlook hosts, Microsoft
/// domains, localhost/loopback/unspecified addresses, userinfo, and malformed or unproxied-less
/// `.mcas.ms` hosts. Non-443 HTTPS ports stay allowed for enterprise IdPs (ADFS, Ping, Keycloak).
pub fn is_provider_url(url: &str) -> bool {
    let Ok(parsed) = url::Url::parse(url) else {
        return false;
    };
    if parsed.scheme() != "https" || !parsed.username().is_empty() || parsed.password().is_some() {
        return false;
    }
    if is_login_url(url) || App::Teams.is_app_url(url) || App::Personal.is_app_url(url) {
        return false;
    }
    match parsed.host() {
        Some(url::Host::Ipv4(addr)) if addr.is_loopback() || addr.is_unspecified() => return false,
        Some(url::Host::Ipv6(addr))
            if addr.is_loopback()
                || addr.is_unspecified()
                || addr
                    .to_ipv4_mapped()
                    .is_some_and(|v4| v4.is_loopback() || v4.is_unspecified()) =>
        {
            return false;
        }
        Some(_) => {}
        None => return false,
    }
    let Some(raw_host) = parsed.host_str() else {
        return false;
    };
    if raw_host.contains("..") {
        return false;
    }
    let host = raw_host.strip_suffix('.').unwrap_or(raw_host);
    if host.is_empty()
        || host.starts_with('.')
        || host.ends_with('.')
        || host.eq_ignore_ascii_case("localhost")
        || host.ends_with(".localhost")
    {
        return false;
    }
    // Strip `.mcas.ms` before matching `MICROSOFT_HOSTS` (which contains `mcas.ms`) so
    // proxied federated IdPs like `idp.example.org.mcas.ms` are still recognized.
    let unproxied = unproxied_host(host);
    if unproxied != host
        && (!unproxied.contains('.') || unproxied.starts_with('.') || unproxied.ends_with('.'))
    {
        return false;
    }
    !RETIRED_HOSTS.contains(&unproxied) && !crate::trusted_url::is_microsoft_host(unproxied)
}

pub(crate) fn is_on_origin(url: &str, origin: &str) -> bool {
    url.strip_prefix(origin)
        .is_some_and(|rest| rest.is_empty() || rest.starts_with(['/', '?', '#']))
}

pub fn has_login_tab(targets: &[Target]) -> bool {
    targets
        .iter()
        .any(|target| target.kind == "page" && is_login_url(&target.url))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn targets() -> Vec<Target> {
        serde_json::from_str(
            r#"[
              {"type":"service_worker","url":"https://teams.cloud.microsoft/sw.js","webSocketDebuggerUrl":"ws://x/1"},
              {"type":"page","url":"https://outlook.cloud.microsoft/mail/","webSocketDebuggerUrl":"ws://x/2"},
              {"type":"page","url":"https://teams.cloud.microsoft/v2/","webSocketDebuggerUrl":"ws://x/3"},
              {"type":"page","url":"about:blank"}
            ]"#,
        )
        .unwrap()
    }

    #[test]
    fn finds_page_tabs_per_app() {
        let targets = targets();
        assert_eq!(
            find_app_tab(&targets, App::Teams)
                .unwrap()
                .websocket_url
                .as_deref(),
            Some("ws://x/3")
        );
    }

    #[test]
    fn ignores_non_page_targets_and_missing_tabs() {
        let only_worker = &targets()[..1];
        assert!(find_app_tab(only_worker, App::Teams).is_none());
    }

    #[test]
    fn parked_tabs_are_found_by_origin_and_recognised() {
        let parked: Vec<Target> = serde_json::from_str(
            r#"[{"type":"page","url":"https://teams.cloud.microsoft/robots.txt","webSocketDebuggerUrl":"ws://x/9"},
                {"type":"page","url":"https://outlook.cloud.microsoft/owa/favicon.ico","webSocketDebuggerUrl":"ws://x/8"}]"#,
        )
        .unwrap();
        let teams = find_app_tab(&parked, App::Teams).unwrap();
        assert!(App::Teams.is_park_url(&teams.url));
        assert!(!App::Teams.is_park_url("https://teams.cloud.microsoft/v2/"));
    }

    #[test]
    fn mcas_urls_go_through_the_proxy_and_both_park_urls_count() {
        assert_eq!(
            App::Teams.start_url(true),
            "https://teams.cloud.microsoft.mcas.ms/"
        );
        assert_eq!(
            App::Teams.park_url(true),
            "https://teams.cloud.microsoft.mcas.ms/robots.txt"
        );
        assert_eq!(
            App::Teams.start_url(false),
            "https://teams.cloud.microsoft/"
        );
        assert_eq!(
            App::Teams.start_url_like("https://teams.cloud.microsoft.mcas.ms/robots.txt"),
            App::Teams.start_url(true)
        );
        assert_eq!(
            App::Teams.start_url_like("https://teams.cloud.microsoft/robots.txt"),
            App::Teams.start_url(false)
        );
        assert!(!is_mcas_url("http://teams.cloud.microsoft.mcas.ms/"));
        assert!(!is_mcas_url("https://mcas.ms/"));
        assert!(App::Teams.is_park_url("https://teams.cloud.microsoft.mcas.ms/robots.txt"));
        assert!(App::Teams.is_park_url("https://teams.cloud.microsoft/robots.txt"));
        assert!(!App::Teams.is_park_url("https://teams.cloud.microsoft.mcas.ms/v2/"));
    }

    #[test]
    fn a_lookalike_host_is_not_the_login_page() {
        assert!(is_login_url("https://login.live.com/oauth"));
        assert!(!is_login_url("https://login.live.com.evil.example/"));
    }

    #[test]
    fn app_urls_need_an_exact_host() {
        for url in [
            "https://teams.cloud.microsoft/v2/",
            "https://teams.microsoft.com/v2/",
            "https://gov.teams.microsoft.us/v2/",
            "https://dod.teams.microsoft.us/v2/",
            "https://teams.cloud.microsoft.mcas.ms/",
            "https://teams.cloud.microsoft.mcas.ms/robots.txt",
        ] {
            assert!(App::Teams.is_app_url(url), "{url}");
        }
        assert_eq!(
            App::Teams.start_url_like("https://teams.microsoft.com/robots.txt"),
            "https://teams.microsoft.com/"
        );
        assert_eq!(
            App::Teams.start_url_like("https://gov.teams.microsoft.us/robots.txt"),
            "https://gov.teams.microsoft.us/"
        );
        assert_eq!(
            App::Teams.park_url_like("https://teams.microsoft.com/v2/"),
            "https://teams.microsoft.com/robots.txt"
        );
        assert_eq!(
            App::Teams.park_url_like("https://gov.teams.microsoft.us/v2/"),
            "https://gov.teams.microsoft.us/robots.txt"
        );
        assert_eq!(
            App::Teams.park_url_like("https://dod.teams.microsoft.us/v2/"),
            "https://dod.teams.microsoft.us/robots.txt"
        );
        assert_eq!(
            App::Teams.park_url_like("https://teams.cloud.microsoft.mcas.ms/v2/"),
            "https://teams.cloud.microsoft.mcas.ms/robots.txt"
        );
        assert!(App::Teams.is_park_url("https://teams.microsoft.com/robots.txt"));
        assert!(App::Teams.is_park_url("https://gov.teams.microsoft.us/robots.txt"));
        assert!(!App::Teams.is_park_url("https://teams.microsoft.com:8443/robots.txt"));
        assert!(!App::Teams.is_park_url("https://teams.microsoft.com/robots.txt.bak"));
        assert!(is_login_url(
            "https://login.microsoftonline.us/common/oauth2"
        ));
        for url in [
            "https://teams.cloud.microsoft.evil.example/",
            "https://teams.cloud.microsoftevil.example/",
            "https://evil.mcas.ms/",
            "http://teams.cloud.microsoft/",
            "https://login.microsoftonline.com/",
            "about:blank",
        ] {
            assert!(!App::Teams.is_app_url(url), "{url}");
        }
        let look_alike: Vec<Target> = serde_json::from_str(
            r#"[{"type":"page","url":"https://teams.cloud.microsoft.evil.example/","webSocketDebuggerUrl":"ws://x/1"}]"#,
        )
        .unwrap();
        assert!(find_app_tab(&look_alike, App::Teams).is_none());
    }

    #[test]
    fn the_microsoft_passkey_bridge_is_a_login_page() {
        assert!(is_login_url(
            "https://login.microsoft.com/common/bridge/fido?iiv=1"
        ));
        for other_url in [
            "http://login.microsoft.com/common/bridge/fido",
            "https://login.microsoft.com.example.org/common/bridge/fido",
            "https://login.microsoft.com:8443/common/bridge/fido",
            "https://login.microsoft.com/common/bridge/other",
        ] {
            assert!(!is_login_url(other_url), "{other_url}");
        }
    }

    #[test]
    fn detects_login_tab() {
        let mut targets = targets();
        assert!(!has_login_tab(&targets));
        targets.push(Target {
            kind: "page".into(),
            url: "https://login.microsoftonline.com/common/oauth2".into(),
            websocket_url: None,
            target_id: None,
        });
        assert!(has_login_tab(&targets));
    }

    #[test]
    fn personal_app_uses_teams_live() {
        assert_eq!(App::Personal.start_url(false), "https://teams.live.com/");
        assert_eq!(App::Personal.start_url_for(None), "https://teams.live.com/");
        assert_eq!(
            App::Personal.start_url_for(Some("ada+x@example.test")),
            "https://teams.live.com/?login_hint=ada%2Bx%40example.test"
        );
        assert_eq!(
            App::Personal.park_url(true),
            "https://teams.live.com/robots.txt"
        );
        assert!(App::Personal.is_app_url("https://teams.live.com/v2/"));
        assert!(!App::Personal.is_app_url("https://teams.cloud.microsoft/"));
        assert!(!App::ALL.contains(&App::Personal));
    }

    #[test]
    fn provider_url_recognizes_federated_idps_and_rejects_invalid_or_microsoft_hosts() {
        for url in [
            "https://idp.example.org/adfs/ls/",
            "https://STS.EXAMPLE.ORG/login",
            "https://idp.example.org:8443/adfs/ls/",
            "https://idp.example.org.mcas.ms/adfs/ls/",
            "https://sso.example.org/saml",
            "https://notmicrosoft.com/",
            "https://sts.contoso-office.com/adfs/ls/",
        ] {
            assert!(is_provider_url(url), "{url}");
        }
        for url in [
            "",
            "about:blank",
            "chrome-error://chromewebdata/",
            "http://idp.example.org/adfs/ls/",
            "https://user:pass@idp.example.org/adfs/ls/",
            "https://user@idp.example.org/adfs/ls/",
            "https://:pass@idp.example.org/adfs/ls/",
            "https://localhost/adfs/ls/",
            "https://LOCALHOST./adfs/ls/",
            "https://idp.localhost/adfs/ls/",
            "https://idp.localhost./adfs/ls/",
            "https://127.0.0.1/adfs/ls/",
            "https://127.0.0.2/adfs/ls/",
            "https://0.0.0.0/adfs/ls/",
            "https://[::1]/adfs/ls/",
            "https://[::]/adfs/ls/",
            "https://[::ffff:127.0.0.1]/adfs/ls/",
            "https://[::ffff:0.0.0.0]/adfs/ls/",
            "https://teams.cloud.microsoft/",
            "https://teams.cloud.microsoft/v2/",
            "https://teams.microsoft.com/v2/",
            "https://gov.teams.microsoft.us/v2/",
            "https://dod.teams.microsoft.us/v2/",
            "https://teams.cloud.microsoft.mcas.ms/",
            "https://teams.live.com/v2/",
            "https://login.microsoftonline.com/common/oauth2/v2.0/authorize",
            "https://login.microsoftonline.us/common/oauth2/v2.0/authorize",
            "https://login.live.com/oauth20_authorize.srf",
            "https://login.microsoft.com/common/bridge/fido?iiv=1",
            "https://outlook.office.com/mail/",
            "https://outlook.cloud.microsoft/mail/",
            "https://outlook.office.com.mcas.ms/mail/",
            "https://outlook.cloud.microsoft.mcas.ms/mail/",
            "https://device.login.microsoftonline.com/",
            "https://www.office.com/",
            "https://www.microsoft365.com/",
            "https://contoso.sharepoint.com/sites/x",
            "https://contoso.sharepoint.com./sites/x",
            "https://contoso.sharepoint.com.mcas.ms/sites/x",
            "https://contoso.sharepoint.us/sites/x",
            "https://foo.office.net/",
            "https://foo.office365.us/",
            "https://foo.onedrive.com/",
            "https://foo.skype.com/",
            "https://foo.skype.us/",
            "https://foo.microsoft.us/",
            "https://account.live.com/tou/",
            "https://mcas.ms/",
            "https://evil.mcas.ms/",
            "https://.mcas.ms/",
            "https://.example.org/",
            "https://idp..example.org/",
            "https://idp.example.org../",
            "https://idp.example.org.mcas.ms.mcas.ms/",
        ] {
            assert!(!is_provider_url(url), "{url}");
        }
    }
}
