use std::time::{Duration, Instant};

use session::{App, MCAS_SUFFIX, is_login_url};
use url::Url;

pub(crate) const LOGIN_PROMPT_INTERVAL: Duration = Duration::from_secs(600);
pub(crate) const RELOAD_DEBOUNCE: Duration = Duration::from_secs(5);

/// Additional Microsoft auth/consent hosts outside `session::is_login_url` that a user
/// interacts with during sign-in.
const EXTRA_LOGIN_HOSTS: [&str; 2] = ["login.microsoft.com", "account.live.com"];

/// Microsoft's own domains: an organization's identity provider is never on one of them.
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

const RETIRED_HOSTS: [&str; 2] = ["outlook.office.com", "outlook.cloud.microsoft"];

fn on_microsoft_domain(host: &str) -> bool {
    MICROSOFT_DOMAINS.iter().any(|domain| {
        host == *domain
            || host
                .strip_suffix(domain)
                .is_some_and(|rest| rest.ends_with('.'))
    })
}

fn unproxied_host(host: &str) -> &str {
    host.strip_suffix(MCAS_SUFFIX).unwrap_or(host)
}

/// True when `url` is a Microsoft sign-in page or a non-Microsoft HTTPS page reached from the
/// Teams webview (such as a federated identity provider).
pub(crate) fn is_sign_in_url(app: App, url: &str) -> bool {
    if is_login_url(url) {
        return true;
    }
    if app.is_app_url(url) {
        return false;
    }
    let Ok(parsed) = Url::parse(url) else {
        return false;
    };
    if parsed.scheme() != "https" {
        return false;
    }
    let Some(host) = parsed.host_str() else {
        return false;
    };
    let host_lower = host.to_ascii_lowercase();
    let unproxied = unproxied_host(&host_lower);
    if host_lower != unproxied && !unproxied.contains('.') {
        return false;
    }
    if EXTRA_LOGIN_HOSTS.contains(&unproxied) {
        return true;
    }
    !RETIRED_HOSTS.contains(&unproxied) && !on_microsoft_domain(unproxied)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum SourceAction {
    ArmTimer,
    DisarmTimer,
    Hide,
    Keep,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum WakeAction {
    PromptLogin,
    Reload,
    NavigateStart,
    Wait,
}

#[derive(Debug, Default)]
pub(crate) struct SignInGate {
    timer_armed: bool,
    saw_sign_in: bool,
    last_prompt: Option<Instant>,
    last_reload: Option<Instant>,
}

impl SignInGate {
    pub(crate) fn note_navigation_started(&mut self, now: Instant) {
        self.last_reload = Some(now);
    }

    pub(crate) fn reset_for_sleep(&mut self) {
        self.timer_armed = false;
        self.last_reload = None;
    }

    fn recently_prompted(&self, now: Instant) -> bool {
        self.last_prompt
            .is_some_and(|shown| now.saturating_duration_since(shown) < LOGIN_PROMPT_INTERVAL)
    }

    pub(crate) fn on_source_changed(
        &mut self,
        app: App,
        url: &str,
        visible: bool,
        now: Instant,
    ) -> SourceAction {
        if is_sign_in_url(app, url) {
            self.saw_sign_in = true;
            if visible || self.timer_armed || self.recently_prompted(now) {
                return SourceAction::Keep;
            }
            self.timer_armed = true;
            return SourceAction::ArmTimer;
        }
        if app.is_app_url(url) {
            let returning_from_sign_in = self.saw_sign_in;
            self.timer_armed = false;
            self.saw_sign_in = false;
            if returning_from_sign_in {
                self.last_prompt = None;
                return SourceAction::Hide;
            }
            return SourceAction::DisarmTimer;
        }
        SourceAction::Keep
    }

    pub(crate) fn on_login_timer(
        &mut self,
        app: App,
        url: &str,
        visible: bool,
        now: Instant,
    ) -> bool {
        self.timer_armed = false;
        if !visible && is_sign_in_url(app, url) && !self.recently_prompted(now) {
            self.last_prompt = Some(now);
            true
        } else {
            false
        }
    }

    pub(crate) fn should_show_prompt(&mut self, visible: bool, force: bool, now: Instant) -> bool {
        if force {
            self.timer_armed = false;
            self.last_prompt = Some(now);
            return true;
        }
        if visible || self.recently_prompted(now) {
            return false;
        }
        self.timer_armed = false;
        self.last_prompt = Some(now);
        true
    }

    pub(crate) fn on_hide(&mut self) {
        self.timer_armed = false;
        self.saw_sign_in = false;
        self.last_prompt = None;
    }

    pub(crate) fn wake_action(
        &mut self,
        app: App,
        url: &str,
        is_running_app: bool,
        now: Instant,
    ) -> WakeAction {
        if is_sign_in_url(app, url) {
            return WakeAction::PromptLogin;
        }
        if url.is_empty()
            || self
                .last_reload
                .is_some_and(|at| now.saturating_duration_since(at) < RELOAD_DEBOUNCE)
        {
            return WakeAction::Wait;
        }
        self.last_reload = Some(now);
        if is_running_app {
            WakeAction::Reload
        } else {
            WakeAction::NavigateStart
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recognizes_microsoft_and_federated_sign_in_urls() {
        for url in [
            "https://login.microsoftonline.com/common/oauth2/v2.0/authorize",
            "https://login.live.com/oauth20_authorize.srf",
            "https://login.microsoft.com/common/oauth2/authorize",
            "https://account.live.com/Consent/Update",
            "https://idp.example.org/adfs/ls/",
            "https://idp.example.org.mcas.ms/adfs/ls/",
            "https://company.okta.com/app/office365/sso/saml",
            "https://STS.CONTOSO-OFFICE.COM/login",
        ] {
            assert!(is_sign_in_url(App::Teams, url), "{url}");
        }
    }

    #[test]
    fn excludes_app_blank_error_http_and_other_microsoft_hosts() {
        for url in [
            "",
            "about:blank",
            "chrome-error://chromewebdata/",
            "http://idp.example.org/login",
            "https://teams.cloud.microsoft/",
            "https://teams.cloud.microsoft/v2/",
            "https://teams.microsoft.com/v2/",
            "https://teams.cloud.microsoft.mcas.ms/",
            "https://device.login.microsoftonline.com/",
            "https://outlook.cloud.microsoft/mail/",
            "https://outlook.office.com.mcas.ms/mail/",
            "https://contoso.sharepoint.com/sites/x",
            "https://contoso.sharepoint.com.mcas.ms/sites/x",
            "https://www.office.com/",
            "https://evil.mcas.ms/",
        ] {
            assert!(!is_sign_in_url(App::Teams, url), "{url}");
        }
    }

    #[test]
    fn federated_redirect_keeps_the_login_timer_armed_and_shows_when_it_fires() {
        let mut gate = SignInGate::default();
        let start = Instant::now();
        assert_eq!(
            gate.on_source_changed(App::Teams, "https://teams.cloud.microsoft/", false, start),
            SourceAction::DisarmTimer
        );
        assert_eq!(
            gate.on_source_changed(
                App::Teams,
                "https://login.microsoftonline.com/common/oauth2/v2.0/authorize",
                false,
                start,
            ),
            SourceAction::ArmTimer
        );
        // Redirecting to the org's IdP does not reset the countdown or lose sign-in tracking.
        assert_eq!(
            gate.on_source_changed(App::Teams, "https://sso.example.org/saml", false, start),
            SourceAction::Keep
        );
        assert!(gate.on_login_timer(App::Teams, "https://sso.example.org/saml", false, start));
        // Returning to Teams after completing sign-in hides the window.
        assert_eq!(
            gate.on_source_changed(
                App::Teams,
                "https://teams.cloud.microsoft/v2/",
                true,
                start + Duration::from_secs(10),
            ),
            SourceAction::Hide
        );
    }

    #[test]
    fn closed_sign_in_window_respects_prompt_cooldown_on_subsequent_redirects() {
        let mut gate = SignInGate::default();
        let start = Instant::now();
        assert_eq!(
            gate.on_source_changed(
                App::Teams,
                "https://login.microsoftonline.com/common/oauth2/v2.0/authorize",
                false,
                start,
            ),
            SourceAction::ArmTimer
        );
        // Automatic prompt shows before timer fires, clearing timer_armed too.
        assert!(gate.should_show_prompt(false, false, start + Duration::from_secs(1)));
        assert!(!gate.on_login_timer(
            App::Teams,
            "https://login.microsoftonline.com/common/oauth2/v2.0/authorize",
            false,
            start + Duration::from_secs(4),
        ));
        // Even if the user closes the window and redirects again, cooldown holds.
        assert_eq!(
            gate.on_source_changed(
                App::Teams,
                "https://sso.example.org/saml",
                false,
                start + Duration::from_secs(5),
            ),
            SourceAction::Keep
        );
        // Once cooldown passes, a new navigation re-arms the timer cleanly.
        assert_eq!(
            gate.on_source_changed(
                App::Teams,
                "https://sso.example.org/saml?step=2",
                false,
                start + LOGIN_PROMPT_INTERVAL + Duration::from_secs(2),
            ),
            SourceAction::ArmTimer
        );
    }

    #[test]
    fn window_shown_on_app_url_is_not_hidden_by_intra_app_navigation() {
        let mut gate = SignInGate::default();
        let start = Instant::now();
        assert!(gate.should_show_prompt(false, false, start));
        assert_eq!(
            gate.on_source_changed(App::Teams, "https://teams.cloud.microsoft/v2/", true, start),
            SourceAction::DisarmTimer
        );
        // Only once sign-in finishes (hide requested or returning from a sign-in page) does it hide.
        gate.on_hide();
        assert!(gate.should_show_prompt(false, false, start + Duration::from_secs(1)));
    }

    #[test]
    fn wake_prompts_on_federated_idp_and_debounces_startup_reloads() {
        let mut gate = SignInGate::default();
        let start = Instant::now();
        gate.note_navigation_started(start);
        assert_eq!(
            gate.wake_action(App::Teams, "", false, start + Duration::from_millis(100)),
            WakeAction::Wait
        );
        assert_eq!(
            gate.wake_action(
                App::Teams,
                "https://teams.cloud.microsoft/",
                true,
                start + Duration::from_secs(1),
            ),
            WakeAction::Wait
        );
        assert_eq!(
            gate.wake_action(
                App::Teams,
                "https://teams.cloud.microsoft/",
                true,
                start + RELOAD_DEBOUNCE,
            ),
            WakeAction::Reload
        );
        assert_eq!(
            gate.wake_action(
                App::Teams,
                "https://sso.example.org/login",
                false,
                start + RELOAD_DEBOUNCE,
            ),
            WakeAction::PromptLogin
        );
        // Sleep resets reload debounce so waking from park_url can navigate at once.
        gate.reset_for_sleep();
        assert_eq!(
            gate.wake_action(
                App::Teams,
                "https://teams.cloud.microsoft/robots.txt",
                false,
                start + RELOAD_DEBOUNCE + Duration::from_millis(100),
            ),
            WakeAction::NavigateStart
        );
    }

    #[test]
    fn manual_force_bypasses_prompt_cooldown() {
        let mut gate = SignInGate::default();
        let start = Instant::now();
        assert!(gate.should_show_prompt(false, false, start));
        assert!(!gate.should_show_prompt(false, false, start + Duration::from_secs(5)));
        assert!(gate.should_show_prompt(false, true, start + Duration::from_secs(5)));
    }
}
