use std::time::{Duration, Instant};

use session::{App, is_login_url, is_provider_url};

pub(crate) fn guest_tenant_start_url(
    app: App,
    current_url: &str,
    tenant_id: &str,
) -> Option<String> {
    let valid = !tenant_id.is_empty()
        && tenant_id
            .chars()
            .all(|ch| ch.is_ascii_hexdigit() || ch == '-');
    valid.then(|| format!("{}?tenantId={tenant_id}", app.start_url_like(current_url)))
}

pub(crate) const LOGIN_PROMPT_INTERVAL: Duration = Duration::from_secs(600);
pub(crate) const RELOAD_DEBOUNCE: Duration = Duration::from_secs(5);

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
    /// True when the tab's current navigation sequence originated from a running Teams page
    /// or a Microsoft login page (matching PR #530's provenance check).
    from_teams: bool,
    /// Mirrors whether Win32 `LOGIN_TIMER` is currently armed for this app's window.
    timer_armed: bool,
    saw_sign_in: bool,
    last_prompt: Option<Instant>,
    last_reload: Option<Instant>,
}

impl SignInGate {
    /// Matches PR #530 on Linux/macOS: a non-Microsoft HTTPS page counts as a federated IdP
    /// only when this tab originated from Teams (a same-tab non-auth HTTPS navigation directly
    /// from Teams behaves the same way; banner `sign_in_host` phishing mitigation is a
    /// Windows follow-up).
    pub(crate) fn is_sign_in_page(&self, url: &str) -> bool {
        is_login_url(url) || (self.from_teams && is_provider_url(url))
    }

    pub(crate) fn note_navigation_started(&mut self, now: Instant) {
        self.from_teams = true;
        self.last_reload = Some(now);
    }

    /// Clears only `timer_armed` to stay in sync with Win32 `KillTimer(LOGIN_TIMER)`.
    pub(crate) fn disarm_timer(&mut self) {
        self.timer_armed = false;
    }

    #[cfg(any(windows, test))]
    pub(crate) fn reset_for_sleep(&mut self) {
        self.timer_armed = false;
        self.last_reload = None;
        self.from_teams = false;
        self.saw_sign_in = false;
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
        login_prompted: bool,
        now: Instant,
    ) -> SourceAction {
        if app.is_park_url(url) {
            self.from_teams = false;
            self.saw_sign_in = false;
            self.last_reload = None;
            self.timer_armed = false;
            return SourceAction::DisarmTimer;
        }
        if url.starts_with("chrome-error://") {
            self.from_teams = false;
            self.timer_armed = false;
            return SourceAction::DisarmTimer;
        }
        if url.is_empty() || url == "about:blank" {
            return SourceAction::Keep;
        }
        if self.is_sign_in_page(url) {
            if is_login_url(url) {
                self.from_teams = true;
            }
            self.saw_sign_in = true;
            if visible || self.timer_armed || self.recently_prompted(now) {
                return SourceAction::Keep;
            }
            self.timer_armed = true;
            return SourceAction::ArmTimer;
        }
        if app.is_app_url(url) {
            self.from_teams = true;
            let returning_from_sign_in = self.saw_sign_in;
            self.timer_armed = false;
            self.saw_sign_in = false;
            if returning_from_sign_in {
                if login_prompted {
                    return SourceAction::DisarmTimer;
                }
                self.last_prompt = None;
                return SourceAction::Hide;
            }
            return SourceAction::DisarmTimer;
        }
        SourceAction::Keep
    }

    pub(crate) fn on_login_timer(&mut self, url: &str, visible: bool, now: Instant) -> bool {
        self.timer_armed = false;
        if !visible && self.is_sign_in_page(url) && !self.recently_prompted(now) {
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

    /// Clears timer and prompt state without clearing `from_teams`: after sign-in completes,
    /// the tab remains on a running Teams page and a later session expiry can 302 directly to
    /// the federated IdP without an intermediate Teams `SourceChanged`.
    pub(crate) fn on_hide(&mut self) {
        self.timer_armed = false;
        self.saw_sign_in = false;
        self.last_prompt = None;
    }

    pub(crate) fn wake_action(
        &mut self,
        url: &str,
        is_running_app: bool,
        now: Instant,
    ) -> WakeAction {
        if self.is_sign_in_page(url) {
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

    const IDP: &str = "https://idp.example.org/adfs/ls/";
    const SSO: &str = "https://sso.example.org/saml";
    const TEAMS: &str = "https://teams.cloud.microsoft/";
    const TEAMS_V2: &str = "https://teams.cloud.microsoft/v2/";
    const PARK: &str = "https://teams.cloud.microsoft/robots.txt";
    const LOGIN: &str = "https://login.microsoftonline.com/common/oauth2/v2.0/authorize";

    #[test]
    fn federated_redirect_keeps_the_login_timer_armed_and_shows_when_it_fires() {
        let mut gate = SignInGate::default();
        let start = Instant::now();
        assert_eq!(
            gate.on_source_changed(App::Teams, TEAMS, false, false, start),
            SourceAction::DisarmTimer
        );
        assert_eq!(
            gate.on_source_changed(App::Teams, LOGIN, false, false, start),
            SourceAction::ArmTimer
        );
        // Redirecting to the org's IdP does not reset the countdown or lose sign-in tracking.
        assert_eq!(
            gate.on_source_changed(App::Teams, SSO, false, false, start),
            SourceAction::Keep
        );
        assert!(gate.is_sign_in_page(SSO));
        assert!(gate.on_login_timer(SSO, false, start));
        // Returning to Teams after completing sign-in hides the window.
        assert_eq!(
            gate.on_source_changed(
                App::Teams,
                TEAMS_V2,
                true,
                false,
                start + Duration::from_secs(10),
            ),
            SourceAction::Hide
        );
    }

    #[test]
    fn settle_disarm_allows_next_sign_in_redirect_to_rearm_without_losing_state() {
        let mut gate = SignInGate::default();
        let start = Instant::now();
        assert_eq!(
            gate.on_source_changed(App::Teams, TEAMS, false, false, start),
            SourceAction::DisarmTimer
        );
        assert_eq!(
            gate.on_source_changed(App::Teams, IDP, false, false, start),
            SourceAction::ArmTimer
        );
        assert!(gate.should_show_prompt(false, false, start + Duration::from_secs(1)));
        // After cooldown expires, arm again and simulate settle_login_windows killing LOGIN_TIMER.
        let later = start + LOGIN_PROMPT_INTERVAL + Duration::from_secs(1);
        assert_eq!(
            gate.on_source_changed(App::Teams, IDP, false, false, later),
            SourceAction::ArmTimer
        );
        gate.disarm_timer();
        assert!(gate.from_teams);
        assert!(gate.saw_sign_in);
        assert!(gate.last_prompt.is_some());
        assert_eq!(
            gate.on_source_changed(App::Teams, SSO, false, false, later),
            SourceAction::ArmTimer
        );
    }

    #[test]
    fn on_hide_preserves_from_teams_for_subsequent_direct_302_to_idp() {
        let mut gate = SignInGate::default();
        let start = Instant::now();
        gate.on_source_changed(App::Teams, TEAMS_V2, false, false, start);
        gate.on_hide();
        assert!(gate.from_teams);
        assert!(!gate.timer_armed);
        assert!(!gate.saw_sign_in);
        assert!(gate.last_prompt.is_none());
        assert!(gate.is_sign_in_page(IDP));
        assert_eq!(
            gate.on_source_changed(
                App::Teams,
                IDP,
                false,
                false,
                start + Duration::from_secs(1)
            ),
            SourceAction::ArmTimer
        );
    }

    #[test]
    fn direct_302_after_note_navigation_started_arms_timer() {
        let mut gate = SignInGate::default();
        let start = Instant::now();
        gate.note_navigation_started(start);
        assert!(gate.from_teams);
        assert!(gate.is_sign_in_page(IDP));
        assert_eq!(
            gate.on_source_changed(App::Teams, IDP, false, false, start),
            SourceAction::ArmTimer
        );
    }

    #[test]
    fn park_and_error_clear_provenance_while_blank_preserves_it() {
        let mut gate = SignInGate::default();
        let start = Instant::now();
        gate.note_navigation_started(start);
        assert_eq!(
            gate.on_source_changed(App::Teams, "about:blank", false, false, start),
            SourceAction::Keep
        );
        assert!(gate.from_teams);
        assert_eq!(
            gate.on_source_changed(App::Teams, "", false, false, start),
            SourceAction::Keep
        );
        assert!(gate.from_teams);
        // Park clears from_teams, saw_sign_in, last_reload, and disarms any pending timer.
        assert_eq!(
            gate.on_source_changed(App::Teams, IDP, false, false, start),
            SourceAction::ArmTimer
        );
        assert_eq!(
            gate.on_source_changed(App::Teams, PARK, false, false, start),
            SourceAction::DisarmTimer
        );
        assert!(!gate.from_teams);
        assert!(!gate.saw_sign_in);
        assert!(!gate.timer_armed);
        assert!(gate.last_reload.is_none());
        // Immediate wake after park is not blocked by RELOAD_DEBOUNCE.
        assert_eq!(
            gate.wake_action(PARK, false, start + Duration::from_millis(10)),
            WakeAction::NavigateStart
        );
        // chrome-error:// clears from_teams and disarms any pending LOGIN_TIMER.
        gate.note_navigation_started(start + Duration::from_secs(10));
        assert_eq!(
            gate.on_source_changed(
                App::Teams,
                IDP,
                false,
                false,
                start + Duration::from_secs(10),
            ),
            SourceAction::ArmTimer
        );
        assert_eq!(
            gate.on_source_changed(
                App::Teams,
                "chrome-error://chromewebdata/",
                false,
                false,
                start + Duration::from_secs(11),
            ),
            SourceAction::DisarmTimer
        );
        assert!(!gate.from_teams);
        assert!(!gate.timer_armed);
    }

    #[test]
    fn unrelated_non_microsoft_url_without_provenance_never_triggers_sign_in() {
        let mut gate = SignInGate::default();
        let start = Instant::now();
        assert!(!gate.is_sign_in_page(IDP));
        assert_eq!(
            gate.on_source_changed(App::Teams, IDP, false, false, start),
            SourceAction::Keep
        );
        assert!(!gate.timer_armed);
        assert!(!gate.saw_sign_in);
        assert!(!gate.on_login_timer(IDP, false, start));
        assert_eq!(
            gate.wake_action(IDP, false, start),
            WakeAction::NavigateStart
        );
    }

    #[test]
    fn returning_to_app_while_login_prompted_disarms_without_hiding_or_clearing_cooldown() {
        let mut gate = SignInGate::default();
        let start = Instant::now();
        assert_eq!(
            gate.on_source_changed(App::Teams, LOGIN, false, false, start),
            SourceAction::ArmTimer
        );
        assert!(gate.should_show_prompt(false, true, start + Duration::from_secs(1)));
        assert_eq!(
            gate.on_source_changed(
                App::Teams,
                TEAMS_V2,
                true,
                true,
                start + Duration::from_secs(2),
            ),
            SourceAction::DisarmTimer
        );
        assert!(gate.last_prompt.is_some());
        assert!(!gate.saw_sign_in);
        assert!(!gate.timer_armed);
        assert!(!gate.should_show_prompt(false, false, start + Duration::from_secs(3)));
    }

    #[test]
    fn reset_for_sleep_clears_provenance_and_reload_while_keeping_cooldown() {
        let mut gate = SignInGate::default();
        let start = Instant::now();
        gate.note_navigation_started(start);
        assert_eq!(
            gate.on_source_changed(App::Teams, IDP, false, false, start),
            SourceAction::ArmTimer
        );
        assert!(gate.should_show_prompt(false, false, start + Duration::from_secs(1)));
        gate.reset_for_sleep();
        assert!(!gate.timer_armed);
        assert!(!gate.from_teams);
        assert!(!gate.saw_sign_in);
        assert!(gate.last_reload.is_none());
        assert!(gate.last_prompt.is_some());
        assert!(!gate.should_show_prompt(false, false, start + Duration::from_secs(2)));
    }

    #[test]
    fn closed_sign_in_window_respects_prompt_cooldown_on_subsequent_redirects() {
        let mut gate = SignInGate::default();
        let start = Instant::now();
        assert_eq!(
            gate.on_source_changed(App::Teams, LOGIN, false, false, start),
            SourceAction::ArmTimer
        );
        // Automatic prompt shows before timer fires, clearing timer_armed too.
        assert!(gate.should_show_prompt(false, false, start + Duration::from_secs(1)));
        assert!(!gate.on_login_timer(LOGIN, false, start + Duration::from_secs(4)));
        // Even if the user closes the window and redirects again, cooldown holds.
        assert_eq!(
            gate.on_source_changed(
                App::Teams,
                SSO,
                false,
                false,
                start + Duration::from_secs(5)
            ),
            SourceAction::Keep
        );
        // Once cooldown passes, a new navigation re-arms the timer cleanly.
        assert_eq!(
            gate.on_source_changed(
                App::Teams,
                "https://sso.example.org/saml?step=2",
                false,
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
            gate.on_source_changed(App::Teams, TEAMS_V2, true, false, start),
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
            gate.wake_action("", false, start + Duration::from_millis(100)),
            WakeAction::Wait
        );
        assert_eq!(
            gate.wake_action(TEAMS, true, start + Duration::from_secs(1)),
            WakeAction::Wait
        );
        assert_eq!(
            gate.wake_action(TEAMS, true, start + RELOAD_DEBOUNCE),
            WakeAction::Reload
        );
        assert_eq!(
            gate.wake_action(SSO, false, start + RELOAD_DEBOUNCE),
            WakeAction::PromptLogin
        );
        // Sleep resets reload debounce and provenance so waking from park_url navigates at once.
        gate.reset_for_sleep();
        assert_eq!(
            gate.wake_action(
                PARK,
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

    #[test]
    fn login_timer_always_clears_armed_flag_and_hide_clears_cooldown() {
        let mut gate = SignInGate::default();
        let start = Instant::now();
        assert_eq!(
            gate.on_source_changed(App::Teams, LOGIN, false, false, start),
            SourceAction::ArmTimer
        );
        assert!(!gate.on_login_timer("about:blank", false, start));
        assert!(!gate.timer_armed);

        assert_eq!(
            gate.on_source_changed(App::Teams, LOGIN, false, false, start),
            SourceAction::ArmTimer
        );
        assert!(!gate.on_login_timer(LOGIN, true, start));
        assert!(!gate.timer_armed);

        assert_eq!(
            gate.on_source_changed(App::Teams, LOGIN, false, false, start),
            SourceAction::ArmTimer
        );
        assert!(gate.on_login_timer(LOGIN, false, start));
        assert!(gate.last_prompt.is_some());
        assert_eq!(
            gate.on_source_changed(App::Teams, TEAMS_V2, true, false, start),
            SourceAction::Hide
        );
        assert!(gate.last_prompt.is_none());
    }

    #[test]
    fn guest_tenant_start_url_validates_tenant_and_preserves_mcas_host() {
        assert_eq!(
            super::guest_tenant_start_url(App::Teams, TEAMS_V2, "aaaa-01").as_deref(),
            Some("https://teams.cloud.microsoft/?tenantId=aaaa-01")
        );
        assert_eq!(
            super::guest_tenant_start_url(
                App::Teams,
                "https://teams.cloud.microsoft.mcas.ms/",
                "aaaa-01"
            )
            .as_deref(),
            Some("https://teams.cloud.microsoft.mcas.ms/?tenantId=aaaa-01")
        );
        assert_eq!(
            super::guest_tenant_start_url(App::Teams, TEAMS_V2, ""),
            None
        );
        assert_eq!(
            super::guest_tenant_start_url(App::Teams, TEAMS_V2, "bad?x=1"),
            None
        );
        assert_eq!(
            super::guest_tenant_start_url(App::Teams, TEAMS_V2, "not-hex-z"),
            None
        );
    }
}
