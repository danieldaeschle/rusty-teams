use std::time::{Duration, Instant};

use chrono::{DateTime, Local, Utc};
use gpui_kit::*;

use crate::app_state::AppState;
use crate::backend::{BackendEvent, ConnectionState, LiveState};
use crate::browser_sign_in::BrowserSignInState;

pub const SHOW_AFTER: Duration = Duration::from_secs(4);
pub const CONNECTING_SHOW_AFTER: Duration = Duration::from_secs(15);
/// The hidden browser can lose its Teams tab for a few seconds while it restarts or reloads, and
/// the backend retries that on its own: offer to sign in only once it lasted this long.
pub const SIGN_IN_LOST_SHOW_AFTER: Duration = Duration::from_secs(30);
pub const MIN_VISIBLE: Duration = Duration::from_secs(3);
const DEMO_OFFLINE_VARIABLE: &str = "TEAMS_DEMO_OFFLINE";
/// The value of `TEAMS_DEMO_OFFLINE` that shows the banner of a lost sign-in instead.
const DEMO_SIGN_IN_LOST: &str = "sign-in";
/// The value that shows the banner of a login Microsoft ended.
const DEMO_SIGN_IN_AGAIN: &str = "sign-in-again";
/// The value that shows the banner of a browser that does not answer.
const DEMO_BROWSER_LOST: &str = "browser";
/// Shows the sign-in banner in the demo, its value as the host the window shows.
const DEMO_SIGN_IN_VARIABLE: &str = "TEAMS_DEMO_SIGN_IN";
const DEMO_LAST_SYNC_AGO: chrono::Duration = chrono::Duration::minutes(12);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BannerKind {
    Connecting,
    Reconnecting,
    Offline,
    /// Not connected, and the hidden browser does not answer: the app restarts it.
    BrowserLost,
    /// The hidden browser has had no Teams tab for a while, e.g. after a sign-in window closed
    /// before the sign-in finished: a new sign-in brings the tab back.
    SignInLost,
    SignIn,
    /// Connected, but Microsoft gives no new tokens until the next sign-in.
    SignInAgain,
    UnsupportedAccount,
    OtherAccount,
    LiveUnavailable,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BannerText {
    pub text: String,
    pub detail: Option<String>,
    pub action: Option<String>,
    /// "Back to" the home org, while a guest org cannot connect (e.g. its sign-in cannot be finished).
    pub leave: Option<String>,
}

/// A managed browser that does not answer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BrowserRestart {
    pub browser: String,
    pub at: Instant,
}

impl BrowserRestart {
    fn headline(&self) -> String {
        app_base::ui_locale::tr_with("auth.banner.browser_lost", &[("name", &self.browser)])
    }

    fn countdown(&self, now: Instant) -> String {
        let left = self.at.saturating_duration_since(now);
        let seconds = left.as_millis().div_ceil(1000);
        let (key, count) = match seconds {
            0 => return app_base::ui_locale::tr("auth.banner.trying_again"),
            1..=60 => ("auth.banner.next_try_seconds", seconds),
            _ => ("auth.banner.next_try_minutes", seconds.div_ceil(60)),
        };
        app_base::ui_locale::tr_with(key, &[("count", &count.to_string())])
    }
}

/// What is wrong right now; `None` while live or while only missed messages are being synced.
pub fn banner_kind(
    connection: &ConnectionState,
    live: LiveState,
    browser_sign_in: &BrowserSignInState,
) -> Option<BannerKind> {
    // A refused personal account must not keep the Sign-in banner (and its re-prompt)
    // while the managed browser is still AwaitingSignIn / Opening.
    if matches!(connection, ConnectionState::UnsupportedAccount) {
        return Some(BannerKind::UnsupportedAccount);
    }
    match browser_sign_in {
        BrowserSignInState::AwaitingSignIn => return Some(BannerKind::SignIn),
        BrowserSignInState::Opening | BrowserSignInState::Finishing => {
            return Some(BannerKind::Connecting);
        }
        // Only the banner's Sign in opens a window again that did not open.
        BrowserSignInState::Failed(_)
            if matches!(
                connection,
                ConnectionState::LoginRequired | ConnectionState::NoAppTab
            ) => {}
        BrowserSignInState::Failed(_) => return Some(BannerKind::Offline),
        BrowserSignInState::Idle => {}
    }
    match connection {
        ConnectionState::Connecting => return Some(BannerKind::Connecting),
        ConnectionState::LoginRequired => return Some(BannerKind::SignIn),
        ConnectionState::UnsupportedAccount => return Some(BannerKind::UnsupportedAccount),
        ConnectionState::OtherAccount => return Some(BannerKind::OtherAccount),
        // A browser that is missing or did not start cannot open a sign-in window either.
        ConnectionState::NoAppTab => return Some(BannerKind::SignInLost),
        ConnectionState::NoBrowser | ConnectionState::Failed(_) => {
            return Some(BannerKind::Offline);
        }
        ConnectionState::Online => {}
    }
    match live {
        LiveState::Off | LiveState::Live | LiveState::MessageLoss => None,
        LiveState::Connecting => Some(BannerKind::Connecting),
        LiveState::Reconnecting => Some(BannerKind::Reconnecting),
        LiveState::Failed => Some(BannerKind::LiveUnavailable),
    }
}

pub fn banner_text(kind: BannerKind, last_sync: Option<DateTime<Utc>>) -> BannerText {
    let text = |key: &str| BannerText {
        text: app_base::ui_locale::tr(key),
        detail: None,
        action: None,
        leave: None,
    };
    match kind {
        BannerKind::Connecting => text("auth.banner.connecting"),
        BannerKind::Reconnecting => BannerText {
            action: Some(app_base::ui_locale::tr("common.retry")),
            ..text("auth.banner.reconnecting")
        },
        BannerKind::Offline | BannerKind::BrowserLost => BannerText {
            detail: last_sync_detail(last_sync),
            action: Some(app_base::ui_locale::tr("common.retry")),
            ..text("auth.splash.cannot_reach")
        },
        BannerKind::SignIn | BannerKind::UnsupportedAccount | BannerKind::SignInLost => {
            let key = match kind {
                BannerKind::SignIn => "auth.banner.sign_in",
                BannerKind::SignInLost => "auth.banner.offline",
                _ => "auth.banner.personal_account_unsupported",
            };
            let mut banner = text(key);
            if kind == BannerKind::SignInLost {
                banner.detail = last_sync_detail(last_sync);
            }
            banner.action = Some(app_base::ui_locale::tr("auth.sign_in"));
            banner
        }
        BannerKind::SignInAgain => BannerText {
            action: Some(app_base::ui_locale::tr("auth.sign_in")),
            ..text("auth.banner.sign_in_again")
        },
        BannerKind::OtherAccount => BannerText {
            action: Some(app_base::ui_locale::tr("common.retry")),
            ..text("auth.banner.other_account")
        },
        BannerKind::LiveUnavailable => BannerText {
            action: Some(app_base::ui_locale::tr("common.retry")),
            ..text("auth.banner.live_unavailable")
        },
    }
}

fn last_sync_detail(last_sync: Option<DateTime<Utc>>) -> Option<String> {
    last_sync.map(|time| {
        app_base::ui_locale::tr("auth.banner.last_synced").replace(
            "%{time}",
            &app_base::format::clock_label(&time.with_timezone(&Local)),
        )
    })
}

/// The host the sign-in window shows, so the user can tell whose page asks for the password.
pub fn sign_in_page_text(host: &str) -> String {
    app_base::ui_locale::tr("auth.banner.sign_in_page").replace("%{host}", host)
}

fn sign_in_page_detail(kind: BannerKind, host: Option<&str>) -> Option<String> {
    let host = host.filter(|_| kind == BannerKind::SignIn)?;
    Some(sign_in_page_text(host))
}

/// The way back to the home org, offered while an open guest org cannot connect.
fn leave_label(kind: BannerKind, orgs: &app_base::orgs::Orgs) -> Option<String> {
    let stuck = matches!(
        kind,
        BannerKind::SignIn
            | BannerKind::Connecting
            | BannerKind::Offline
            | BannerKind::BrowserLost
            | BannerKind::SignInLost
    );
    stuck.then(|| back_to_home(orgs)).flatten()
}

/// "Back to <home org>" while a guest org is open.
fn back_to_home(orgs: &app_base::orgs::Orgs) -> Option<String> {
    orgs.active_guest()?;
    let home = orgs.list.iter().find(|org| !org.guest)?;
    Some(app_base::ui_locale::tr("auth.banner.back_to_org").replace("%{name}", &home.name))
}

/// Shows a bad state only once it lasted `SHOW_AFTER`, and keeps a shown banner at least `MIN_VISIBLE`.
#[derive(Debug, Default)]
pub struct BannerTiming {
    bad_since: Option<Instant>,
    shown: Option<(BannerKind, Instant)>,
    /// Since when the Teams tab is missing: Sign in waits for this episode alone, not for an
    /// earlier bad state or a banner already on screen.
    lost_since: Option<Instant>,
    /// What is wrong, also while the app tries again.
    problem: Option<BannerKind>,
    /// Someone asked for the next try, so its result is said also when it is the same.
    try_requested: bool,
    requested_tries: u64,
}

/// What a screen reader says about the connection, again after each press of Retry.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ConnectionNews {
    pub words: String,
    pub requested_tries: u64,
}

impl BannerTiming {
    pub fn visible(&self) -> Option<BannerKind> {
        self.shown.map(|(kind, _)| kind)
    }

    /// Returns when to check again, if the visible banner may change without a new state.
    /// A missing Teams tab shows as Offline until it lasted SIGN_IN_LOST_SHOW_AFTER.
    pub fn update(&mut self, wanted: Option<BannerKind>, now: Instant) -> Option<Duration> {
        let mut lost_wait = None;
        let wanted = if wanted == Some(BannerKind::SignInLost) {
            let lasted = now.duration_since(*self.lost_since.get_or_insert(now));
            if lasted >= SIGN_IN_LOST_SHOW_AFTER {
                wanted
            } else {
                lost_wait = Some(SIGN_IN_LOST_SHOW_AFTER - lasted);
                Some(BannerKind::Offline)
            }
        } else {
            self.lost_since = None;
            wanted
        };
        let recheck = self.update_kind(wanted, now);
        self.remember_problem();
        match (recheck, lost_wait) {
            (Some(a), Some(b)) => Some(a.min(b)),
            (a, b) => a.or(b),
        }
    }

    /// The banner a screen reader says. A failed try shows Connecting before the problem is back.
    fn said(&self) -> Option<BannerKind> {
        self.problem.or(self.visible())
    }

    fn remember_problem(&mut self) {
        match self.visible() {
            None => (self.problem, self.try_requested) = (None, false),
            Some(BannerKind::Connecting | BannerKind::Reconnecting) => {
                if std::mem::take(&mut self.try_requested) {
                    self.problem = None;
                }
            }
            problem => self.problem = problem,
        }
    }

    fn update_kind(&mut self, wanted: Option<BannerKind>, now: Instant) -> Option<Duration> {
        match wanted {
            Some(kind) => {
                let bad_since = *self.bad_since.get_or_insert(now);
                if let Some((shown_kind, _)) = self.shown.as_mut() {
                    *shown_kind = kind;
                    return None;
                }
                let waited = now.duration_since(bad_since);
                let show_after = show_after(kind);
                if waited >= show_after {
                    self.shown = Some((kind, now));
                    return None;
                }
                Some(show_after - waited)
            }
            None => {
                self.bad_since = None;
                let (_, shown_at) = self.shown?;
                let visible_for = now.duration_since(shown_at);
                if visible_for >= MIN_VISIBLE {
                    self.shown = None;
                    return None;
                }
                Some(MIN_VISIBLE - visible_for)
            }
        }
    }
}

fn show_after(kind: BannerKind) -> Duration {
    match kind {
        BannerKind::Connecting => CONNECTING_SHOW_AFTER,
        // Show immediately while the managed browser window is the next step.
        BannerKind::SignIn => Duration::ZERO,
        _ => SHOW_AFTER,
    }
}

impl AppState {
    pub fn refresh_connection_banner(&mut self, cx: &mut Context<Self>) {
        let wanted = if self.mode.demo {
            if let Some(host) = std::env::var(DEMO_SIGN_IN_VARIABLE)
                .ok()
                .filter(|host| !host.is_empty())
            {
                self.sign_in_host = Some(host);
                Some(BannerKind::SignIn)
            } else {
                let offline = std::env::var(DEMO_OFFLINE_VARIABLE).ok();
                if offline.is_some() {
                    self.last_sync
                        .get_or_insert_with(|| Utc::now() - DEMO_LAST_SYNC_AGO);
                    self.live_retry.get_or_insert_default();
                }
                offline.map(|value| match value.as_str() {
                    DEMO_SIGN_IN_LOST => BannerKind::SignInLost,
                    DEMO_SIGN_IN_AGAIN => BannerKind::SignInAgain,
                    DEMO_BROWSER_LOST => {
                        if self.browser_restart.is_none() {
                            let restart = BrowserRestart {
                                browser: "Firefox".into(),
                                at: Instant::now() + Duration::from_secs(30),
                            };
                            self.set_browser_restart(Some(restart), cx);
                        }
                        BannerKind::BrowserLost
                    }
                    _ => BannerKind::Offline,
                })
            }
        } else {
            self.wanted_banner()
        };
        let before = self.connection_banner.visible();
        let recheck = self.connection_banner.update(wanted, Instant::now());
        if let Some(wait) = recheck {
            cx.spawn(async move |this, cx| {
                cx.background_executor().timer(wait).await;
                this.update(cx, |state, cx| state.refresh_connection_banner(cx))
                    .ok();
            })
            .detach();
        }
        if self.connection_banner.visible() != before {
            cx.emit(crate::app_state::AppEvent::Status);
            cx.notify();
        }
    }

    /// The splash hides the banner, so a guest org stuck in its sign-in offers the way home there.
    pub fn splash_way_home(&self) -> Option<String> {
        back_to_home(&self.orgs)
    }

    pub fn connection_banner_text(&self) -> Option<BannerText> {
        let kind = self.connection_banner.visible()?;
        let mut banner = banner_text(kind, self.last_sync);
        if let Some(restart) = self.lost_browser(kind) {
            banner.text = restart.headline();
            banner.detail = Some(restart.countdown(Instant::now()));
        }
        if let Some(detail) = sign_in_page_detail(kind, self.sign_in_host.as_deref()) {
            banner.detail = Some(detail);
        }
        // Offline, Teams Free and a work account before its first connection only retry on their own.
        if kind == BannerKind::Offline && self.live_retry.is_none() {
            banner.action = None;
        }
        banner.leave = leave_label(kind, &self.orgs);
        Some(banner)
    }

    /// What a screen reader says about the banner when it changes.
    pub fn connection_news(&self) -> ConnectionNews {
        let kind = self.connection_banner.said();
        ConnectionNews {
            words: kind.map_or_else(String::new, |kind| match self.lost_browser(kind) {
                Some(restart) => restart.headline(),
                None => banner_text(kind, None).text,
            }),
            requested_tries: self.connection_banner.requested_tries,
        }
    }

    fn lost_browser(&self, kind: BannerKind) -> Option<&BrowserRestart> {
        (self.browser_restart.as_ref()).filter(|_| kind == BannerKind::BrowserLost)
    }

    pub(crate) fn set_browser_restart(
        &mut self,
        restart: Option<BrowserRestart>,
        cx: &mut Context<Self>,
    ) {
        if let Some(restart) = &restart
            && self.browser_restart.is_none()
        {
            self.diagnostics
                .record(format!("browser: {} does not answer", restart.browser));
        }
        self.browser_restart_countdown = restart.clone().map(|restart| {
            cx.spawn(async move |this, cx| {
                while restart.at > Instant::now() {
                    cx.background_executor().timer(Duration::from_secs(1)).await;
                    let shown = this.update(cx, |state, cx| {
                        // Not `AppEvent::Status`: the open chat would load again every second.
                        if state.connection_banner.visible() == Some(BannerKind::BrowserLost) {
                            cx.notify();
                        }
                    });
                    if shown.is_err() {
                        return;
                    }
                }
            })
        });
        self.browser_restart = restart;
        self.refresh_connection_banner(cx);
        cx.notify();
    }

    /// The banner the current state asks for. Sign in needs the managed browser (none with
    /// `--endpoint`), and its plain window signs in to the home org only, so a guest org that
    /// lost its tab keeps the offline banner and its way home.
    fn wanted_banner(&self) -> Option<BannerKind> {
        let kind = banner_kind(&self.connection, self.live, &self.browser_sign_in);
        if kind == Some(BannerKind::SignInLost)
            && (self.browser.is_none() || self.orgs.active_guest().is_some())
        {
            return Some(BannerKind::Offline);
        }
        // While the connection works, tokens that are still valid carry the app over the restart.
        if self.browser_restart.is_some()
            && self.browser_sign_in == BrowserSignInState::Idle
            && matches!(
                kind,
                Some(
                    BannerKind::Connecting
                        | BannerKind::Reconnecting
                        | BannerKind::Offline
                        | BannerKind::LiveUnavailable
                )
            )
        {
            return Some(BannerKind::BrowserLost);
        }
        // The sign-in reloads the page that carries a call.
        let sign_in_again = self.login_ended
            && self.browser.is_some()
            && self.orgs.active_guest().is_none()
            && !self.in_call();
        kind.or_else(|| sign_in_again.then_some(BannerKind::SignInAgain))
    }

    /// Runs the banner's Sign in for an ended login; `false` when the banner is about something else.
    pub fn sign_in_again(&mut self, cx: &mut Context<Self>) -> bool {
        if self.connection_banner.visible() != Some(BannerKind::SignInAgain)
            || self.wanted_banner() != Some(BannerKind::SignInAgain)
        {
            return false;
        }
        let (Some(engine), Some(browser)) = (&self.engine, self.browser.clone()) else {
            return false;
        };
        let session = engine.remote().session().clone();
        let left = crate::runtime::spawn(async move { session.sign_in_again().await });
        let log = self.diagnostics.clone();
        cx.spawn(async move |this, cx| {
            let left = match left.await {
                Ok(Ok(left)) => left,
                Ok(Err(error)) => {
                    log.record(format!("session: sign in again: {error}"));
                    false
                }
                Err(_) => false,
            };
            if !left {
                return;
            }
            browser.open_login_window(true);
            this.update(cx, |state, cx| {
                state.login_ended = false;
                state.refresh_connection_banner(cx);
                state.retry_live(cx);
            })
            .ok();
        })
        .detach();
        true
    }

    /// Whether the banner's action opens the sign-in window rather than retrying the live
    /// connection: the banner on screen must offer it and the current state still ask for it. A
    /// banner stays up to MIN_VISIBLE after the connection came back, and must not open a window
    /// then.
    pub fn banner_action_signs_in(&self) -> bool {
        let signs_in = |kind: Option<BannerKind>| {
            matches!(
                kind,
                Some(BannerKind::SignIn | BannerKind::SignInLost | BannerKind::UnsupportedAccount)
            )
        };
        signs_in(self.connection_banner.visible()) && signs_in(self.wanted_banner())
    }

    /// Reconnects now. An offline banner says Connecting until the try is answered.
    pub fn retry_live(&mut self, cx: &mut Context<Self>) {
        let browser_lost = self.connection_banner.visible() == Some(BannerKind::BrowserLost);
        if self.live_retry.is_none() && !browser_lost {
            return;
        }
        if let Some(retry) = &self.live_retry {
            retry.notify_one();
        }
        if browser_lost && let Some(browser) = &self.browser {
            browser.restart_unresponsive();
        }
        self.connection_banner.try_requested = true;
        self.connection_banner.requested_tries += 1;
        cx.notify();
        if self.wanted_banner() == Some(BannerKind::Offline) {
            self.apply(BackendEvent::Connection(ConnectionState::Connecting), cx);
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::time::{Duration, Instant};

    use chrono::Utc;
    use gpui_kit::{AppContext as _, Entity, TestAppContext};

    use super::{
        BannerKind, BannerTiming, BrowserRestart, CONNECTING_SHOW_AFTER, MIN_VISIBLE, SHOW_AFTER,
        SIGN_IN_LOST_SHOW_AFTER, back_to_home, banner_kind, banner_text, leave_label,
        sign_in_page_detail,
    };

    use crate::app_state::{AppState, Mode};
    use crate::backend::{BackendEvent, ConnectionState, LiveState};
    use crate::browser_sign_in::BrowserSignInState;

    #[test]
    fn a_guest_org_that_cannot_connect_offers_the_way_home() {
        use app_base::orgs::{Org, Orgs};
        let org = |id: &str, name: &str, guest| Org {
            id: id.into(),
            name: name.into(),
            guest,
            member: false,
        };
        let mut orgs = Orgs {
            active: Some("bbbb-02".into()),
            list: vec![org("aaaa-01", "Home", false), org("bbbb-02", "Guest", true)],
            ..Default::default()
        };
        let leave = leave_label(BannerKind::SignIn, &orgs).expect("offered");
        assert!(leave.contains("Home"));
        assert!(leave_label(BannerKind::Offline, &orgs).is_some());
        assert!(leave_label(BannerKind::LiveUnavailable, &orgs).is_none());
        // The splash offers it regardless of the banner kind, which it hides.
        assert!(back_to_home(&orgs).is_some_and(|label| label.contains("Home")));
        orgs.active = None;
        assert!(leave_label(BannerKind::SignIn, &orgs).is_none());
        assert!(back_to_home(&orgs).is_none());
    }
    #[test]
    fn a_short_bad_state_never_shows() {
        let mut timing = BannerTiming::default();
        let start = Instant::now();
        assert_eq!(
            timing.update(Some(BannerKind::Reconnecting), start),
            Some(SHOW_AFTER)
        );
        assert_eq!(timing.update(None, start + Duration::from_secs(2)), None);
        assert_eq!(timing.visible(), None);
    }

    #[test]
    fn connecting_waits_longer_than_a_lost_connection() {
        let mut timing = BannerTiming::default();
        let start = Instant::now();
        timing.update(Some(BannerKind::Connecting), start);
        assert!(
            timing
                .update(Some(BannerKind::Connecting), start + SHOW_AFTER)
                .is_some()
        );
        assert_eq!(
            timing.update(Some(BannerKind::Connecting), start + CONNECTING_SHOW_AFTER),
            None
        );
        assert_eq!(timing.visible(), Some(BannerKind::Connecting));
    }

    #[test]
    fn a_lasting_bad_state_shows_after_the_delay() {
        let mut timing = BannerTiming::default();
        let start = Instant::now();
        timing.update(Some(BannerKind::Reconnecting), start);
        let wait = timing.update(Some(BannerKind::Offline), start + Duration::from_secs(1));
        assert_eq!(wait, Some(SHOW_AFTER - Duration::from_secs(1)));
        assert_eq!(
            timing.update(Some(BannerKind::Offline), start + SHOW_AFTER),
            None
        );
        assert_eq!(timing.visible(), Some(BannerKind::Offline));
    }

    #[test]
    fn a_shown_banner_stays_for_the_minimum_then_goes() {
        let mut timing = BannerTiming::default();
        let start = Instant::now();
        timing.update(Some(BannerKind::Offline), start);
        let shown_at = start + SHOW_AFTER;
        timing.update(Some(BannerKind::Offline), shown_at);
        let back = shown_at + Duration::from_secs(1);
        assert_eq!(
            timing.update(None, back),
            Some(MIN_VISIBLE - Duration::from_secs(1))
        );
        assert_eq!(timing.visible(), Some(BannerKind::Offline));
        assert_eq!(timing.update(None, shown_at + MIN_VISIBLE), None);
        assert_eq!(timing.visible(), None);
    }

    #[test]
    fn a_problem_is_not_said_again_after_each_try() {
        let mut timing = BannerTiming::default();
        let start = Instant::now();
        let later = start + CONNECTING_SHOW_AFTER;
        timing.update(Some(BannerKind::Connecting), start);
        timing.update(Some(BannerKind::Connecting), later);
        assert_eq!(timing.said(), Some(BannerKind::Connecting));
        for kind in [BannerKind::Offline, BannerKind::Connecting] {
            timing.update(Some(kind), later);
            assert_eq!(timing.visible(), Some(kind));
            assert_eq!(timing.said(), Some(BannerKind::Offline));
        }
        timing.try_requested = true;
        // The old problem can still be on screen after the press.
        for kind in [
            BannerKind::Offline,
            BannerKind::Connecting,
            BannerKind::Offline,
        ] {
            timing.update(Some(kind), later);
            assert_eq!(timing.said(), Some(kind));
        }
        timing.update(None, later + MIN_VISIBLE);
        assert_eq!(timing.said(), None);
    }

    #[test]
    fn a_new_bad_state_while_shown_changes_the_text_at_once() {
        let mut timing = BannerTiming::default();
        let start = Instant::now();
        timing.update(Some(BannerKind::Offline), start);
        timing.update(Some(BannerKind::Offline), start + SHOW_AFTER);
        timing.update(None, start + SHOW_AFTER);
        timing.update(Some(BannerKind::Reconnecting), start + SHOW_AFTER);
        assert_eq!(timing.visible(), Some(BannerKind::Reconnecting));
    }

    #[test]
    fn live_and_missed_messages_need_no_banner() {
        let online = ConnectionState::Online;
        let idle = crate::browser_sign_in::BrowserSignInState::Idle;
        assert_eq!(banner_kind(&online, LiveState::Live, &idle), None);
        assert_eq!(banner_kind(&online, LiveState::MessageLoss, &idle), None);
        assert_eq!(
            banner_kind(&online, LiveState::Failed, &idle),
            Some(BannerKind::LiveUnavailable)
        );
        assert_eq!(
            banner_kind(&ConnectionState::LoginRequired, LiveState::Live, &idle),
            Some(BannerKind::SignIn)
        );
        assert_eq!(
            banner_kind(&ConnectionState::UnsupportedAccount, LiveState::Live, &idle),
            Some(BannerKind::UnsupportedAccount)
        );
        assert_eq!(
            banner_kind(
                &ConnectionState::UnsupportedAccount,
                LiveState::Live,
                &crate::browser_sign_in::BrowserSignInState::AwaitingSignIn
            ),
            Some(BannerKind::UnsupportedAccount)
        );
        assert_eq!(
            banner_kind(&ConnectionState::Failed("x".into()), LiveState::Off, &idle),
            Some(BannerKind::Offline)
        );
        assert_eq!(
            banner_kind(&ConnectionState::NoAppTab, LiveState::Off, &idle),
            Some(BannerKind::SignInLost)
        );
        assert_eq!(
            banner_kind(&ConnectionState::NoBrowser, LiveState::Off, &idle),
            Some(BannerKind::Offline)
        );
        assert_eq!(
            banner_kind(
                &ConnectionState::Connecting,
                LiveState::Off,
                &crate::browser_sign_in::BrowserSignInState::Failed("chrome not found".into())
            ),
            Some(BannerKind::Offline)
        );
        assert_eq!(
            banner_kind(
                &ConnectionState::Connecting,
                LiveState::Off,
                &crate::browser_sign_in::BrowserSignInState::AwaitingSignIn
            ),
            Some(BannerKind::SignIn)
        );
    }

    #[test]
    fn the_offline_banner_names_the_last_sync() {
        let text = banner_text(BannerKind::Offline, Some(Utc::now()));
        assert!(text.detail.is_some());
        assert!(banner_text(BannerKind::Offline, None).detail.is_none());
        assert!(
            banner_text(BannerKind::LiveUnavailable, None)
                .action
                .is_some()
        );
        assert!(banner_text(BannerKind::Reconnecting, None).action.is_some());
        assert!(banner_text(BannerKind::SignIn, None).action.is_some());
        assert!(
            banner_text(BannerKind::UnsupportedAccount, None)
                .action
                .is_some()
        );
        assert!(banner_text(BannerKind::Offline, None).action.is_some());
    }

    #[test]
    fn a_sign_in_window_that_did_not_open_offers_to_open_it_again() {
        let failed = BrowserSignInState::Failed("did not start".into());
        let kind = |connection| banner_kind(&connection, LiveState::Off, &failed);
        assert_eq!(
            kind(ConnectionState::LoginRequired),
            Some(BannerKind::SignIn)
        );
        assert_eq!(
            kind(ConnectionState::NoAppTab),
            Some(BannerKind::SignInLost)
        );
        assert_eq!(kind(ConnectionState::NoBrowser), Some(BannerKind::Offline));
    }

    fn offline_app(cx: &mut TestAppContext) -> Entity<AppState> {
        let store = Arc::new(store::Store::open_in_memory().unwrap());
        cx.new(|_| {
            let mut state = AppState::new(store, Mode::default());
            state.connection = ConnectionState::Failed("down".into());
            let start = Instant::now();
            let offline = Some(BannerKind::Offline);
            state.connection_banner.update(offline, start);
            state.connection_banner.update(offline, start + SHOW_AFTER);
            state
        })
    }

    #[gpui_kit::test]
    fn retry_shows_once_the_backend_can_be_asked(cx: &mut TestAppContext) {
        offline_app(cx).update(cx, |state, cx| {
            assert_eq!(state.connection_banner_text().unwrap().action, None);
            state.apply(BackendEvent::LiveRetry(Arc::default()), cx);
            let retry = app_base::ui_locale::tr("common.retry");
            assert_eq!(state.connection_banner_text().unwrap().action, Some(retry));
        });
    }

    #[gpui_kit::test]
    async fn retry_asks_the_backend_and_shows_connecting_until_it_answers(cx: &mut TestAppContext) {
        let app = offline_app(cx);
        let retry = Arc::new(tokio::sync::Notify::new());
        app.update(cx, |state, cx| {
            state.apply(BackendEvent::LiveRetry(retry.clone()), cx);
            assert!(!state.banner_action_signs_in());
            state.retry_live(cx);
            assert_eq!(
                state.connection_banner.visible(),
                Some(BannerKind::Connecting)
            );
            let still_down = ConnectionState::Failed("down".into());
            state.apply(BackendEvent::Connection(still_down), cx);
            assert_eq!(state.connection_banner.visible(), Some(BannerKind::Offline));
        });
        retry.notified().await;
    }

    /// "Reconnecting" stays the same text after a failed try.
    #[gpui_kit::test]
    fn retry_is_answered_also_while_the_app_reconnects(cx: &mut TestAppContext) {
        offline_app(cx).update(cx, |state, cx| {
            state.apply(BackendEvent::LiveRetry(Arc::default()), cx);
            state.connection = ConnectionState::Online;
            state.live = LiveState::Reconnecting;
            let now = Instant::now();
            let reconnecting = Some(BannerKind::Reconnecting);
            state.connection_banner = BannerTiming::default();
            state.connection_banner.update(reconnecting, now);
            state
                .connection_banner
                .update(reconnecting, now + SHOW_AFTER);
            let before = state.connection_news();
            state.retry_live(cx);
            assert_eq!(state.connection_news().words, before.words);
            assert_ne!(state.connection_news(), before);
        });
    }

    fn firefox_restarts_in(seconds: u64) -> BackendEvent {
        BackendEvent::BrowserRestart(Some(BrowserRestart {
            browser: "Firefox".into(),
            at: Instant::now() + Duration::from_secs(seconds),
        }))
    }

    #[gpui_kit::test]
    fn a_browser_that_does_not_answer_is_named_with_the_next_try(cx: &mut TestAppContext) {
        let _locale = app_base::ui_locale::locale_test_lock();
        offline_app(cx).update(cx, |state, cx| {
            state.apply(firefox_restarts_in(30), cx);
            let banner = state.connection_banner_text().unwrap();
            assert_eq!(banner.text, "The connection to Firefox failed");
            assert_eq!(banner.detail.as_deref(), Some("Next try in 30 s"));
            // The seconds are not read out.
            assert_eq!(state.connection_news().words, banner.text);

            state.apply(firefox_restarts_in(90), cx);
            let detail = state.connection_banner_text().unwrap().detail;
            assert_eq!(detail.as_deref(), Some("Next try in 2 min"));
            state.apply(firefox_restarts_in(0), cx);
            let detail = state.connection_banner_text().unwrap().detail;
            assert_eq!(detail.as_deref(), Some("Trying again"));

            state.apply(BackendEvent::BrowserRestart(None), cx);
            assert_eq!(state.connection_banner.visible(), Some(BannerKind::Offline));
        });
    }

    #[gpui_kit::test]
    fn a_browser_that_does_not_answer_shows_only_without_a_connection(cx: &mut TestAppContext) {
        offline_app(cx).update(cx, |state, cx| {
            state.apply(firefox_restarts_in(30), cx);
            state.connection = ConnectionState::LoginRequired;
            assert_eq!(state.wanted_banner(), Some(BannerKind::SignIn));
            state.connection = ConnectionState::Online;
            assert_eq!(state.wanted_banner(), None);
            state.live = LiveState::Reconnecting;
            assert_eq!(state.wanted_banner(), Some(BannerKind::BrowserLost));
        });
    }

    #[derive(Default)]
    struct CountsRestarts(std::sync::atomic::AtomicUsize);

    impl crate::browser_control::BrowserControl for CountsRestarts {
        fn stop(&self) {}
        fn open_login_window(&self, _force: bool) {}
        fn restart_unresponsive(&self) {
            self.0.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        }
    }

    #[gpui_kit::test]
    fn retry_restarts_a_browser_that_does_not_answer(cx: &mut TestAppContext) {
        let browser = Arc::new(CountsRestarts::default());
        let restarts = || browser.0.load(std::sync::atomic::Ordering::SeqCst);
        offline_app(cx).update(cx, |state, cx| {
            state.browser = Some(browser.clone());
            state.apply(BackendEvent::LiveRetry(Arc::default()), cx);
            state.retry_live(cx);
            assert_eq!(restarts(), 0);
            state.apply(firefox_restarts_in(30), cx);
            state.retry_live(cx);
            assert_eq!(restarts(), 1);

            // A personal account has no live retry.
            state.live_retry = None;
            let banner = state.connection_banner_text().unwrap();
            assert!(banner.action.is_some());
            state.retry_live(cx);
            assert_eq!(restarts(), 2);
        });
    }

    struct NoWindow;

    impl crate::browser_control::BrowserControl for NoWindow {
        fn stop(&self) {}
        fn open_login_window(&self, _force: bool) {}
    }

    /// The first 30 s without a Teams tab show the offline banner: a retry must not restart them.
    #[gpui_kit::test]
    fn retry_leaves_the_wait_for_a_lost_teams_tab_alone(cx: &mut TestAppContext) {
        offline_app(cx).update(cx, |state, cx| {
            state.browser = Some(Arc::new(NoWindow));
            state.connection = ConnectionState::NoAppTab;
            state.apply(BackendEvent::LiveRetry(Arc::default()), cx);
            state.retry_live(cx);
            assert_eq!(state.connection, ConnectionState::NoAppTab);
        });
    }

    #[gpui_kit::test]
    fn an_ended_login_offers_to_sign_in_while_chats_still_work(cx: &mut TestAppContext) {
        offline_app(cx).update(cx, |state, cx| {
            state.browser = Some(Arc::new(NoWindow));
            state.connection = ConnectionState::Online;
            assert_eq!(state.wanted_banner(), None);
            state.apply(BackendEvent::LoginEnded(true), cx);
            assert_eq!(state.wanted_banner(), Some(BannerKind::SignInAgain));
            assert!(!state.banner_action_signs_in());
            state.connection = ConnectionState::LoginRequired;
            assert_eq!(state.wanted_banner(), Some(BannerKind::SignIn));
            state.connection = ConnectionState::Online;
            state.apply(BackendEvent::LoginEnded(false), cx);
            assert_eq!(state.wanted_banner(), None);
        });
    }

    /// The hidden browser losing its tab for a moment while it reloads shows the plain offline
    /// banner; Sign in comes once the tab has been missing SIGN_IN_LOST_SHOW_AFTER.
    #[test]
    fn a_short_loss_of_the_teams_tab_offers_no_sign_in() {
        let mut timing = BannerTiming::default();
        let start = Instant::now();
        assert_eq!(
            timing.update(Some(BannerKind::SignInLost), start),
            Some(SHOW_AFTER)
        );
        assert_eq!(
            timing.update(Some(BannerKind::SignInLost), start + SHOW_AFTER),
            Some(SIGN_IN_LOST_SHOW_AFTER - SHOW_AFTER)
        );
        assert_eq!(timing.visible(), Some(BannerKind::Offline));
        timing.update(
            Some(BannerKind::SignInLost),
            start + SIGN_IN_LOST_SHOW_AFTER,
        );
        assert_eq!(timing.visible(), Some(BannerKind::SignInLost));
    }

    /// An earlier bad state, or a banner already on screen, does not count toward the wait.
    #[test]
    fn sign_in_waits_for_the_loss_of_the_tab_itself() {
        let mut timing = BannerTiming::default();
        let start = Instant::now();
        timing.update(Some(BannerKind::Offline), start);
        timing.update(Some(BannerKind::Offline), start + SIGN_IN_LOST_SHOW_AFTER);
        assert_eq!(timing.visible(), Some(BannerKind::Offline));
        let lost = start + SIGN_IN_LOST_SHOW_AFTER;
        timing.update(Some(BannerKind::SignInLost), lost);
        timing.update(Some(BannerKind::SignInLost), lost + SHOW_AFTER);
        assert_eq!(timing.visible(), Some(BannerKind::Offline));
        timing.update(Some(BannerKind::SignInLost), lost + SIGN_IN_LOST_SHOW_AFTER);
        assert_eq!(timing.visible(), Some(BannerKind::SignInLost));
        // The tab came back for a moment: the next loss waits again.
        timing.update(
            Some(BannerKind::Offline),
            lost + SIGN_IN_LOST_SHOW_AFTER * 2,
        );
        timing.update(
            Some(BannerKind::SignInLost),
            lost + SIGN_IN_LOST_SHOW_AFTER * 2,
        );
        assert_eq!(timing.visible(), Some(BannerKind::Offline));
    }

    /// A lost sign-in does not heal on its own: it asks to reconnect and offers to sign in (#1270).
    #[test]
    fn a_lost_sign_in_offers_to_sign_in_again() {
        let lost = banner_text(BannerKind::SignInLost, Some(Utc::now()));
        assert_eq!(lost.text, app_base::ui_locale::tr("auth.banner.offline"));
        assert!(lost.detail.is_some());
        assert_eq!(lost.action, Some(app_base::ui_locale::tr("auth.sign_in")));
    }

    #[test]
    fn the_sign_in_banner_names_the_host_the_window_shows() {
        let detail = sign_in_page_detail(BannerKind::SignIn, Some("idp.example.org"));
        assert!(detail.is_some_and(|detail| detail.contains("idp.example.org")));
        assert!(sign_in_page_detail(BannerKind::SignIn, None).is_none());
        assert!(sign_in_page_detail(BannerKind::Offline, Some("idp.example.org")).is_none());
    }
}
