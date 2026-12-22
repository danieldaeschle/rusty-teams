use std::collections::HashSet;

use serde::{Deserialize, Serialize};
use url::Url;

use crate::error::BrowserError;

const LOGIN_HOSTS: [&str; 3] = [
    "login.microsoftonline.com",
    "login.microsoftonline.us",
    "login.live.com",
];
/// Outlook tabs earlier versions opened next to Teams; nothing uses them any more.
const RETIRED_HOSTS: [&str; 2] = ["outlook.office.com", "outlook.cloud.microsoft"];
/// The real app host, also when a MCAS session proxy sits in front of it
/// (teams.cloud.microsoft.mcas.ms is teams.cloud.microsoft).
fn unproxied_host(host: &str) -> &str {
    host.strip_suffix(session::MCAS_SUFFIX).unwrap_or(host)
}

/// True when an app tab is served through the MCAS proxy.
pub(crate) fn has_mcas_app_tab(tabs: &[Tab]) -> bool {
    tabs.iter().any(|tab| {
        tab.app.is_some()
            && tab
                .host
                .as_deref()
                .is_some_and(|host| unproxied_host(host) != host)
    })
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum App {
    Teams,
    Personal,
}

/// Apps the managed browser launches for a work session.
pub const APPS: [App; 1] = [App::Teams];
/// Apps the managed browser launches for a personal Teams Free session.
pub const PERSONAL_APPS: [App; 1] = [App::Personal];
/// Every known Teams surface, including personal, for tab classification.
const KNOWN_APPS: [App; 2] = [App::Teams, App::Personal];

impl App {
    /// With `mcas` through the MCAS proxy, else on the app's own host.
    pub fn start_url(self, mcas: bool) -> &'static str {
        match self {
            App::Teams => session::App::Teams.start_url(mcas),
            App::Personal => session::App::Personal.start_url(mcas),
        }
    }

    pub fn park_url(self, mcas: bool) -> &'static str {
        match self {
            App::Teams => session::App::Teams.park_url(mcas),
            App::Personal => session::App::Personal.park_url(mcas),
        }
    }

    fn park_path(self) -> &'static str {
        match self {
            App::Teams | App::Personal => "/robots.txt",
        }
    }

    fn hosts(self) -> &'static [&'static str] {
        match self {
            App::Teams => &[
                "teams.cloud.microsoft",
                "teams.microsoft.com",
                "gov.teams.microsoft.us",
                "dod.teams.microsoft.us",
            ],
            App::Personal => &["teams.live.com"],
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            App::Teams => "teams",
            App::Personal => "teams-personal",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Mode {
    Headless,
    Visible,
}

impl Mode {
    pub(crate) fn from_mode_file(content: &str) -> Mode {
        if content.trim() == "headless" {
            Mode::Headless
        } else {
            Mode::Visible
        }
    }

    pub(crate) fn file_content(self) -> &'static str {
        match self {
            Mode::Headless => "headless",
            Mode::Visible => "visible",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum LoginState {
    Unknown,
    Required,
    NotRequired,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Tab {
    pub id: String,
    pub app: Option<App>,
    pub host: Option<String>,
    pub login: bool,
    pub parked: bool,
    /// An `http` or `https` page, not one of the browser's own (`chrome://...`, `about:blank`).
    pub web: bool,
    /// An `https` page.
    pub secure: bool,
}

#[derive(Debug, Deserialize)]
pub(crate) struct VersionInfo {
    #[serde(rename = "webSocketDebuggerUrl", default)]
    pub websocket_url: String,
}

#[derive(Debug, Deserialize)]
struct RawTarget {
    #[serde(default)]
    id: String,
    #[serde(rename = "type", default)]
    kind: String,
    #[serde(default)]
    url: String,
}

pub(crate) fn parse_version(body: &[u8]) -> Result<VersionInfo, BrowserError> {
    serde_json::from_slice(body)
        .map_err(|error| BrowserError::Parse(format!("/json/version: {error}")))
}

pub(crate) fn parse_tabs(body: &[u8]) -> Result<Vec<Tab>, BrowserError> {
    let targets: Vec<RawTarget> = serde_json::from_slice(body)
        .map_err(|error| BrowserError::Parse(format!("/json/list: {error}")))?;
    Ok(targets
        .into_iter()
        .filter(|target| target.kind == "page")
        .map(|target| tab_from_url(target.id, &target.url))
        .collect())
}

/// Login pages of these tenants, e.g. a guest org's sign-in left open when the window went home.
pub(crate) fn tenant_login_tab_ids(body: &[u8], tenants: &[String]) -> Vec<String> {
    let Ok(targets) = serde_json::from_slice::<Vec<RawTarget>>(body) else {
        return Vec::new();
    };
    targets
        .into_iter()
        .filter(|target| target.kind == "page")
        .filter(|target| {
            Url::parse(&target.url).is_ok_and(|url| {
                url.scheme() == "https"
                    && url
                        .host_str()
                        .is_some_and(|host| LOGIN_HOSTS.contains(&host))
                    && url
                        .path_segments()
                        .and_then(|mut parts| parts.next())
                        .is_some_and(|first| {
                            tenants
                                .iter()
                                .any(|tenant| tenant.eq_ignore_ascii_case(first))
                        })
            })
        })
        .map(|target| target.id)
        .collect()
}

fn https_host(url: &str) -> Option<String> {
    let parsed = Url::parse(url).ok()?;
    (parsed.scheme() == "https").then(|| parsed.host_str().map(str::to_owned))?
}

pub(crate) fn tab_from_url(id: String, url: &str) -> Tab {
    let host = Url::parse(url)
        .ok()
        .and_then(|parsed| parsed.host_str().map(str::to_owned));
    let secure = https_host(url);
    let app = secure.as_deref().map(unproxied_host).and_then(|host| {
        KNOWN_APPS
            .into_iter()
            .find(|app| app.hosts().contains(&host))
    });
    let login = secure
        .as_deref()
        .is_some_and(|host| LOGIN_HOSTS.contains(&host))
        || session::is_login_url(url);
    let parked =
        app.is_some_and(|app| Url::parse(url).is_ok_and(|parsed| parsed.path() == app.park_path()));
    let web = Url::parse(url).is_ok_and(|parsed| matches!(parsed.scheme(), "http" | "https"));
    Tab {
        id,
        app,
        host,
        login,
        parked,
        web,
        secure: secure.is_some(),
    }
}

/// The browser opened its own page instead of the start URLs: Brave Origin shows
/// `chrome://brave-origin-startup/` and ignores the URLs on its command line. `about:blank`
/// does not count, it can be a start tab that has not navigated yet.
pub(crate) fn start_urls_ignored(tabs: &[Tab]) -> bool {
    !tabs.is_empty() && tabs.iter().all(|tab| !tab.web && tab.host.is_some())
}

/// The browser shows something other than undecided tabs: a web page or one of its own pages.
/// `about:blank` and an empty list are still undecided, the start tab may not have navigated yet.
pub(crate) fn start_tabs_settled(tabs: &[Tab]) -> bool {
    tabs.iter().any(|tab| tab.web || tab.host.is_some())
}

/// Microsoft's own domains: an organisation's identity provider is never on one of them.
const MICROSOFT_DOMAINS: [&str; 9] = [
    "microsoft.com",
    "microsoftonline.com",
    "live.com",
    "office.com",
    "office365.com",
    "microsoft365.com",
    "cloud.microsoft",
    "sharepoint.com",
    "mcas.ms",
];

fn on_microsoft_domain(host: &str) -> bool {
    MICROSOFT_DOMAINS.iter().any(|domain| {
        host == *domain
            || host
                .strip_suffix(domain)
                .is_some_and(|rest| rest.ends_with('.'))
    })
}

fn app_host(host: &str) -> bool {
    let host = unproxied_host(host);
    KNOWN_APPS.iter().any(|app| app.hosts().contains(&host))
}

/// True for an https page of a Teams app.
pub(crate) fn is_app_url(url: &str) -> bool {
    https_host(url).is_some_and(|host| app_host(&host))
}

/// Other https pages that may be the organisation's identity provider, while none of `apps`
/// has a tab. They count only when their tab started on Teams.
pub(crate) fn provider_candidates<'a>(tabs: &'a [Tab], apps: &[App]) -> Vec<&'a Tab> {
    if tabs
        .iter()
        .any(|tab| tab.app.is_some_and(|app| apps.contains(&app)))
    {
        return Vec::new();
    }
    tabs.iter()
        .filter(|tab| tab.secure && !tab.login && tab.app.is_none())
        .filter(|tab| {
            tab.host.as_deref().is_some_and(|host| {
                !RETIRED_HOSTS.contains(&unproxied_host(host)) && !on_microsoft_domain(host)
            })
        })
        .collect()
}

/// True when a `Page.getNavigationHistory` result starts on Teams and has moved on since.
pub(crate) fn started_on_teams(history: &serde_json::Value) -> bool {
    let current = history["currentIndex"].as_u64().unwrap_or(0);
    current > 0
        && history["entries"][0]["url"]
            .as_str()
            .is_some_and(is_app_url)
}

/// The page a pending sign-in shows: a Microsoft sign-in page, or one of the
/// [`provider_candidates`] whose tab is in `from_teams`.
pub(crate) fn sign_in_page<'a>(
    tabs: &'a [Tab],
    apps: &[App],
    from_teams: &HashSet<String>,
) -> Option<&'a Tab> {
    tabs.iter().find(|tab| tab.login).or_else(|| {
        provider_candidates(tabs, apps)
            .into_iter()
            .find(|tab| from_teams.contains(&tab.id))
    })
}

pub(crate) fn sign_in_pending(tabs: &[Tab], apps: &[App], from_teams: &HashSet<String>) -> bool {
    sign_in_page(tabs, apps, from_teams).is_some()
}

pub(crate) fn login_state(tabs: &[Tab], apps: &[App], from_teams: &HashSet<String>) -> LoginState {
    if sign_in_pending(tabs, apps, from_teams) {
        LoginState::Required
    } else {
        LoginState::NotRequired
    }
}

pub(crate) fn app_tab(tabs: &[Tab], app: App) -> Option<&Tab> {
    tabs.iter().find(|tab| tab.app == Some(app))
}

pub(crate) fn app_tab_ids(tabs: &[Tab], app: App) -> Vec<String> {
    tabs.iter()
        .filter(|tab| tab.app == Some(app))
        .map(|tab| tab.id.clone())
        .collect()
}

/// The Teams Free tab when the window has no usable work Teams tab: the sign-in ended on a
/// personal Microsoft account (ADR 0031). A parked Teams tab sleeps at robots.txt, so it is not
/// a signed-in work session.
pub(crate) fn personal_only_tab(tabs: &[Tab]) -> Option<&Tab> {
    if tabs
        .iter()
        .any(|tab| tab.app == Some(App::Teams) && !tab.parked)
    {
        return None;
    }
    tabs.iter()
        .find(|tab| tab.app == Some(App::Personal) && !tab.parked)
}

pub(crate) fn attached_target_ids(result: &serde_json::Value) -> HashSet<String> {
    result["targetInfos"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|info| info["attached"].as_bool() == Some(true))
        .filter_map(|info| info["targetId"].as_str().map(str::to_owned))
        .collect()
}

pub(crate) fn closable_tab_ids(
    tabs: &[Tab],
    apps: &[App],
    attached: &HashSet<String>,
) -> Vec<String> {
    let mut duplicates: Vec<String> = tabs
        .iter()
        .filter(|tab| !attached.contains(&tab.id))
        .filter(|tab| {
            tab.host
                .as_deref()
                .is_some_and(|host| RETIRED_HOSTS.contains(&host))
        })
        .map(|tab| tab.id.clone())
        .collect();
    for &app in apps {
        let mut candidates: Vec<&Tab> = tabs.iter().filter(|tab| tab.app == Some(app)).collect();
        candidates.sort_by_key(|tab| (!attached.contains(&tab.id), tab.parked));
        let Some((keep, rest)) = candidates.split_first() else {
            continue;
        };
        duplicates.extend(
            rest.iter()
                .filter(|tab| !attached.contains(&tab.id) && tab.id != keep.id)
                .map(|tab| tab.id.clone()),
        );
    }
    duplicates
}

#[cfg(test)]
mod tests {
    use super::*;

    const VERSION: &str = r#"{"Browser":"Chrome/154.0.8037.98","Protocol-Version":"1.3","webSocketDebuggerUrl":"ws://127.0.0.1:9222/devtools/browser/abc"}"#;
    const LIST: &str = r#"[
      {"id":"A","type":"page","url":"https://outlook.cloud.microsoft/mail/inbox?x=secret","title":"Mail"},
      {"id":"B","type":"page","url":"https://teams.cloud.microsoft/v2/"},
      {"id":"C","type":"browser_ui","url":"chrome://omnibox-popup.top-chrome/"},
      {"id":"D","type":"service_worker","url":"https://teams.cloud.microsoft/sw.js"}
    ]"#;

    #[test]
    fn only_login_pages_of_the_named_tenants_are_closed() {
        let list = br#"[
          {"id":"G","type":"page","url":"https://login.microsoftonline.com/BBBB-02/oauth2/v2.0/authorize?x=1"},
          {"id":"H","type":"page","url":"https://login.microsoftonline.com/aaaa-01/oauth2/v2.0/authorize"},
          {"id":"C","type":"page","url":"https://login.microsoftonline.com/common/oauth2/v2.0/authorize"},
          {"id":"T","type":"page","url":"https://teams.cloud.microsoft/?tenantId=bbbb-02"},
          {"id":"W","type":"service_worker","url":"https://login.microsoftonline.com/bbbb-02/sw.js"}
        ]"#;
        assert_eq!(tenant_login_tab_ids(list, &["bbbb-02".into()]), ["G"]);
        assert!(tenant_login_tab_ids(b"not json", &["bbbb-02".into()]).is_empty());
    }

    #[test]
    fn parses_version() {
        let info = parse_version(VERSION.as_bytes()).unwrap();
        assert!(info.websocket_url.ends_with("/devtools/browser/abc"));
    }

    #[test]
    fn keeps_pages_only_and_hosts_only() {
        let tabs = parse_tabs(LIST.as_bytes()).unwrap();
        assert_eq!(tabs.len(), 2);
        assert_eq!(tabs[0].app, None);
        assert_eq!(tabs[0].host.as_deref(), Some("outlook.cloud.microsoft"));
        assert_eq!(tabs[1].app, Some(App::Teams));
        assert_eq!(
            login_state(&tabs, &APPS, &HashSet::new()),
            LoginState::NotRequired
        );
        assert!(!format!("{tabs:?}").contains("secret"));
    }

    #[test]
    fn detects_login_tabs() {
        let list = r#"[{"id":"L","type":"page","url":"https://login.microsoftonline.com/common/oauth2/v2.0/authorize?client_id=x"}]"#;
        let tabs = parse_tabs(list.as_bytes()).unwrap();
        assert!(tabs[0].login);
        assert_eq!(
            login_state(&tabs, &APPS, &HashSet::new()),
            LoginState::Required
        );
    }

    #[test]
    fn a_parked_passkey_bridge_requires_visible_sign_in() {
        let body = br#"[{"id":"F","type":"page","url":"https://login.microsoft.com/common/bridge/fido?iiv=1"}]"#;
        let tabs = parse_tabs(body).unwrap();
        assert_eq!(
            login_state(&tabs, &APPS, &HashSet::new()),
            LoginState::Required
        );
    }

    #[test]
    fn login_live_counts() {
        let tabs =
            parse_tabs(br#"[{"id":"L","type":"page","url":"https://login.live.com/"}]"#).unwrap();
        assert_eq!(
            login_state(&tabs, &APPS, &HashSet::new()),
            LoginState::Required
        );
    }

    const IDP: &str = "https://idp.example.org/portal/example.org/login/";

    fn via(ids: &[&str]) -> HashSet<String> {
        ids.iter().map(|id| (*id).to_owned()).collect()
    }

    fn history(urls: &[&str], current: usize) -> serde_json::Value {
        let entries: Vec<_> = urls
            .iter()
            .map(|url| serde_json::json!({"url": url}))
            .collect();
        serde_json::json!({"currentIndex": current, "entries": entries})
    }

    #[test]
    fn an_identity_provider_page_reached_from_teams_is_a_pending_sign_in() {
        let tabs = [page("i", IDP)];
        assert!(!tabs[0].login);
        assert_eq!(provider_candidates(&tabs, &APPS).len(), 1);
        assert!(sign_in_pending(&tabs, &APPS, &via(&["i"])));
        assert_eq!(
            sign_in_page(&tabs, &APPS, &via(&["i"])).map(|tab| tab.id.as_str()),
            Some("i")
        );
        assert_eq!(
            login_state(&tabs, &APPS, &via(&["i"])),
            LoginState::Required
        );
    }

    #[test]
    fn a_page_not_reached_from_teams_is_no_pending_sign_in() {
        let tabs = [page("i", IDP)];
        assert!(!sign_in_pending(&tabs, &APPS, &HashSet::new()));
        assert_eq!(
            login_state(&tabs, &APPS, &HashSet::new()),
            LoginState::NotRequired
        );
    }

    #[test]
    fn a_page_beside_teams_is_no_pending_sign_in() {
        let tabs = [
            page("i", IDP),
            page("t", "https://teams.cloud.microsoft/v2/"),
        ];
        assert!(provider_candidates(&tabs, &APPS).is_empty());
        assert!(!sign_in_pending(&tabs, &APPS, &via(&["i"])));
    }

    #[test]
    fn only_a_tab_of_the_managed_apps_hides_the_pending_sign_in() {
        let idp = page("i", IDP);
        let personal = page("p", "https://teams.live.com/v2/");
        let work = page("t", "https://teams.cloud.microsoft/v2/");
        let reached = via(&["i"]);
        assert!(sign_in_pending(
            &[idp.clone(), personal.clone()],
            &APPS,
            &reached
        ));
        assert!(!sign_in_pending(
            &[idp.clone(), personal],
            &PERSONAL_APPS,
            &reached
        ));
        assert!(sign_in_pending(
            &[idp, work.clone()],
            &PERSONAL_APPS,
            &reached
        ));
        assert!(!sign_in_pending(&[work], &PERSONAL_APPS, &via(&["t"])));
    }

    #[test]
    fn retired_outlook_microsoft_or_blank_pages_are_never_candidates() {
        for url in [
            "https://outlook.office.com/mail/",
            "https://outlook.cloud.microsoft/mail/",
            "https://outlook.office.com.mcas.ms/mail/",
            "https://www.office.com/",
            "https://www.microsoft365.com/",
            "https://contoso.sharepoint.com/sites/x",
            "https://contoso.sharepoint.com.mcas.ms/sites/x",
            "https://device.login.microsoftonline.com/",
            "about:blank",
            "http://idp.example.org/login/",
        ] {
            let tabs = [page("x", url)];
            assert!(provider_candidates(&tabs, &APPS).is_empty(), "{url}");
            assert!(!sign_in_pending(&tabs, &APPS, &via(&["x"])), "{url}");
        }
        assert!(!sign_in_pending(&[], &APPS, &HashSet::new()));
        for url in [
            IDP,
            "https://notmicrosoft.com/",
            "https://sts.contoso-office.com/adfs/ls/",
        ] {
            assert_eq!(
                provider_candidates(&[page("x", url)], &APPS).len(),
                1,
                "{url}"
            );
        }
    }

    #[test]
    fn a_tab_that_started_on_teams_counts() {
        let teams = "https://teams.cloud.microsoft/?login_hint=x";
        let login = "https://login.microsoftonline.com/common/oauth2/v2.0/authorize";
        let mcas = "https://teams.cloud.microsoft.mcas.ms/";
        assert!(started_on_teams(&history(&[teams, IDP], 1)));
        assert!(started_on_teams(&history(&[mcas, IDP], 1)));
        assert!(started_on_teams(&history(&[teams, login, IDP, IDP], 3)));
    }

    #[test]
    fn a_tab_that_started_elsewhere_or_is_back_on_teams_does_not_count() {
        let teams = "https://teams.cloud.microsoft/";
        let login = "https://login.microsoftonline.com/common/oauth2/v2.0/authorize";
        let sharepoint = "https://contoso.sharepoint.com/sites/x";
        assert!(!started_on_teams(&history(&[IDP], 0)));
        assert!(!started_on_teams(&history(&[teams, IDP], 0)));
        assert!(!started_on_teams(&history(&[login, IDP], 1)));
        assert!(!started_on_teams(&history(&[sharepoint, login, IDP], 2)));
        assert!(!started_on_teams(&history(&[IDP, teams, IDP], 2)));
        assert!(!started_on_teams(&history(
            &["https://teams.cloud.microsoft.evil.example/", IDP],
            1
        )));
        assert!(!started_on_teams(&history(
            &["http://teams.cloud.microsoft/", IDP],
            1
        )));
        assert!(!started_on_teams(&serde_json::json!({})));
    }

    #[test]
    fn app_urls() {
        assert!(is_app_url("https://teams.cloud.microsoft/v2/"));
        assert!(is_app_url("https://teams.live.com/v2/"));
        assert!(!is_app_url("https://login.live.com/"));
        assert!(!is_app_url(IDP));
        assert!(!is_app_url("http://teams.cloud.microsoft/"));
    }

    #[test]
    fn lookalike_host_is_not_login_or_app() {
        let list = r#"[
          {"id":"X","type":"page","url":"https://login.microsoftonline.com.evil.example/"},
          {"id":"Y","type":"page","url":"http://teams.cloud.microsoft/"},
          {"id":"Z","type":"page","url":"about:blank"}
        ]"#;
        let tabs = parse_tabs(list.as_bytes()).unwrap();
        assert!(tabs.iter().all(|tab| !tab.login && tab.app.is_none()));
        assert_eq!(tabs[2].host, None);
    }

    #[test]
    fn app_tab_ids_lists_every_tab_of_that_app_even_parked() {
        let personal = tab_from_url("P".into(), "https://teams.live.com/v2/");
        let parked = tab_from_url("Q".into(), "https://teams.live.com/robots.txt");
        let teams = tab_from_url("T".into(), "https://teams.cloud.microsoft/");
        assert_eq!(
            app_tab_ids(&[personal, parked, teams], App::Personal),
            ["P", "Q"]
        );
    }

    #[test]
    fn personal_only_tab_skips_parked_tabs_and_any_work_teams_tab() {
        let personal = tab_from_url("P".into(), "https://teams.live.com/v2/");
        assert_eq!(
            personal_only_tab(std::slice::from_ref(&personal)).map(|tab| tab.id.as_str()),
            Some("P")
        );
        let teams = tab_from_url("T".into(), "https://teams.cloud.microsoft/");
        assert_eq!(personal_only_tab(&[teams, personal.clone()]), None);
        let parked_teams = tab_from_url("R".into(), "https://teams.microsoft.com/robots.txt");
        assert_eq!(
            personal_only_tab(&[parked_teams, personal.clone()]).map(|tab| tab.id.as_str()),
            Some("P")
        );
        let parked_personal = tab_from_url("Q".into(), "https://teams.live.com/robots.txt");
        assert_eq!(personal_only_tab(&[parked_personal]), None);
        let login = tab_from_url("L".into(), "https://login.live.com/");
        assert_eq!(personal_only_tab(&[login]), None);
        assert_eq!(personal_only_tab(&[]), None);
    }

    #[test]
    fn teams_live_host_is_personal() {
        let tab = tab_from_url("P".into(), "https://teams.live.com/v2/");
        assert_eq!(tab.app, Some(App::Personal));
        assert!(!tab.parked);
        let parked = tab_from_url("Q".into(), "https://teams.live.com/robots.txt");
        assert_eq!(parked.app, Some(App::Personal));
        assert!(parked.parked);
    }

    #[test]
    fn legacy_teams_host_is_teams() {
        let tabs =
            parse_tabs(br#"[{"id":"T","type":"page","url":"https://teams.microsoft.com/v2/"}]"#)
                .unwrap();
        assert_eq!(
            app_tab(&tabs, App::Teams).map(|tab| tab.id.as_str()),
            Some("T")
        );
    }

    #[test]
    fn mcas_proxied_teams_host_is_teams() {
        let list = r#"[
          {"id":"M","type":"page","url":"https://teams.cloud.microsoft.mcas.ms/"},
          {"id":"P","type":"page","url":"https://teams.cloud.microsoft.mcas.ms/robots.txt"},
          {"id":"E","type":"page","url":"https://teams.cloud.microsoft.evil.example/"},
          {"id":"N","type":"page","url":"https://evil.mcas.ms/"}
        ]"#;
        let tabs = parse_tabs(list.as_bytes()).unwrap();
        assert_eq!(tabs[0].app, Some(App::Teams));
        assert!(!tabs[0].parked);
        assert_eq!(tabs[1].app, Some(App::Teams));
        assert!(tabs[1].parked);
        assert_eq!(tabs[2].app, None);
        assert_eq!(tabs[3].app, None);
        assert_eq!(
            login_state(&tabs, &APPS, &HashSet::new()),
            LoginState::NotRequired
        );
        assert!(has_mcas_app_tab(&tabs[..1]));
        assert!(!has_mcas_app_tab(&tabs[3..]));
        assert!(!has_mcas_app_tab(&parse_tabs(LIST.as_bytes()).unwrap()));
    }

    #[test]
    fn only_a_browser_page_means_the_start_urls_were_ignored() {
        assert!(start_urls_ignored(&[page(
            "s",
            "chrome://brave-origin-startup/"
        )]));
        assert!(start_urls_ignored(&[page("n", "chrome://newtab/")]));
        assert!(start_tabs_settled(&[page("n", "chrome://newtab/")]));
        assert!(start_tabs_settled(&[page(
            "t",
            "https://teams.microsoft.com/v2/"
        )]));
        assert!(!start_tabs_settled(&[]));
        assert!(!start_tabs_settled(&[page("b", "about:blank")]));
        for tabs in [
            vec![],
            vec![page("b", "about:blank")],
            vec![
                page("s", "chrome://brave-origin-startup/"),
                page("t", "https://teams.microsoft.com/v2/"),
            ],
            vec![page(
                "l",
                "https://login.microsoftonline.com/common/oauth2/v2.0/authorize",
            )],
        ] {
            assert!(!start_urls_ignored(&tabs), "{tabs:?}");
        }
    }

    fn page(id: &str, url: &str) -> Tab {
        tab_from_url(id.to_owned(), url)
    }

    #[test]
    fn parked_tabs_are_still_the_app_tab() {
        let tabs = parse_tabs(
            br#"[
              {"id":"T","type":"page","url":"https://teams.cloud.microsoft/robots.txt"},
              {"id":"O","type":"page","url":"https://outlook.cloud.microsoft/owa/favicon.ico?x=1"},
              {"id":"L","type":"page","url":"https://teams.cloud.microsoft/v2/"},
              {"id":"X","type":"page","url":"https://evil.example/robots.txt"}
            ]"#,
        )
        .unwrap();
        assert!(tabs[0].parked && tabs[0].app == Some(App::Teams));
        assert!(tabs[1].app.is_none());
        assert!(!tabs[2].parked && tabs[2].app == Some(App::Teams));
        assert!(!tabs[3].parked && tabs[3].app.is_none());
        assert!(tabs[..1].iter().all(|tab| !tab.login));
        assert_eq!(
            login_state(&tabs[..1], &APPS, &HashSet::new()),
            LoginState::NotRequired
        );
        assert_eq!(
            app_tab(&tabs[..1], App::Teams).map(|tab| tab.id.as_str()),
            Some("T")
        );
    }

    #[test]
    fn dedupe_keeps_the_attached_tab_and_never_closes_attached_ones() {
        let tabs = [
            page("a", "https://teams.cloud.microsoft/v2/"),
            page("b", "https://teams.cloud.microsoft/v2/"),
            page("c", "https://teams.cloud.microsoft/robots.txt"),
            page("o", "https://outlook.office.com/mail/"),
            page("l", "https://login.microsoftonline.com/"),
        ];
        let attached: HashSet<String> = ["b".to_owned()].into();
        assert_eq!(closable_tab_ids(&tabs, &APPS, &attached), ["o", "a", "c"]);
        let both: HashSet<String> = ["a".to_owned(), "b".to_owned(), "o".to_owned()].into();
        assert_eq!(closable_tab_ids(&tabs, &APPS, &both), ["c"]);
    }

    #[test]
    fn dedupe_without_attached_keeps_the_first_loaded_tab() {
        let tabs = [
            page("p", "https://teams.cloud.microsoft/robots.txt"),
            page("a", "https://teams.cloud.microsoft/v2/"),
            page("b", "https://teams.cloud.microsoft/v2/"),
        ];
        assert_eq!(closable_tab_ids(&tabs, &APPS, &HashSet::new()), ["b", "p"]);
    }

    #[test]
    fn reads_attached_ids() {
        let result = serde_json::json!({"targetInfos":[
            {"targetId":"a","attached":true},{"targetId":"b","attached":false},{"targetId":"c"}]});
        assert_eq!(
            attached_target_ids(&result),
            HashSet::from(["a".to_owned()])
        );
        assert!(attached_target_ids(&serde_json::json!({})).is_empty());
    }

    #[test]
    fn mode_file_content() {
        assert_eq!(Mode::from_mode_file("headless\n"), Mode::Headless);
        assert_eq!(Mode::from_mode_file("visible"), Mode::Visible);
        assert_eq!(Mode::from_mode_file(""), Mode::Visible);
    }

    #[test]
    fn rejects_non_json() {
        assert!(parse_version(b"<html>").is_err());
        assert!(parse_tabs(b"{}").is_err());
    }
}
