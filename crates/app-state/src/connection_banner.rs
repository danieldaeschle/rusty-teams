use std::time::{Duration, Instant};

use chrono::{DateTime, Local, Utc};
use gpui_kit::*;

use crate::app_state::AppState;
use crate::backend::{ConnectionState, LiveState};
use crate::browser_sign_in::BrowserSignInState;

pub const SHOW_AFTER: Duration = Duration::from_secs(4);
pub const CONNECTING_SHOW_AFTER: Duration = Duration::from_secs(15);
pub const MIN_VISIBLE: Duration = Duration::from_secs(3);
const DEMO_OFFLINE_VARIABLE: &str = "TEAMS_DEMO_OFFLINE";
/// Shows the sign-in banner in the demo, its value as the host the window shows.
const DEMO_SIGN_IN_VARIABLE: &str = "TEAMS_DEMO_SIGN_IN";
const DEMO_LAST_SYNC_AGO: chrono::Duration = chrono::Duration::minutes(12);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BannerKind {
    Connecting,
    Reconnecting,
    Offline,
    SignIn,
    UnsupportedAccount,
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
        BrowserSignInState::Failed(_) => return Some(BannerKind::Offline),
        BrowserSignInState::Idle => {}
    }
    match connection {
        ConnectionState::Connecting => return Some(BannerKind::Connecting),
        ConnectionState::LoginRequired => return Some(BannerKind::SignIn),
        ConnectionState::UnsupportedAccount => return Some(BannerKind::UnsupportedAccount),
        ConnectionState::NoBrowser | ConnectionState::NoAppTab | ConnectionState::Failed(_) => {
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
        BannerKind::Offline => BannerText {
            detail: last_sync.map(|time| {
                app_base::ui_locale::tr("auth.banner.last_synced").replace(
                    "%{time}",
                    &time
                        .with_timezone(&Local)
                        .format(app_base::format::clock_format())
                        .to_string(),
                )
            }),
            ..text("auth.banner.offline")
        },
        BannerKind::SignIn | BannerKind::UnsupportedAccount => {
            let key = match kind {
                BannerKind::SignIn => "auth.banner.sign_in",
                _ => "auth.banner.personal_account_unsupported",
            };
            #[cfg_attr(
                not(any(target_os = "linux", target_os = "macos", windows)),
                allow(unused_mut)
            )]
            let mut banner = text(key);
            // Linux and macOS sign in through the managed browser; Windows signs in through the
            // WebView2 sign-in window. Clicking the action opens or focuses that window.
            #[cfg(any(target_os = "linux", target_os = "macos", windows))]
            {
                banner.action = Some(app_base::ui_locale::tr("auth.sign_in"));
            }
            banner
        }
        BannerKind::LiveUnavailable => BannerText {
            action: Some(app_base::ui_locale::tr("common.retry")),
            ..text("auth.banner.live_unavailable")
        },
    }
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
        BannerKind::SignIn | BannerKind::Connecting | BannerKind::Offline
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
}

impl BannerTiming {
    pub fn visible(&self) -> Option<BannerKind> {
        self.shown.map(|(kind, _)| kind)
    }

    /// Returns when to check again, if the visible banner may change without a new state.
    pub fn update(&mut self, wanted: Option<BannerKind>, now: Instant) -> Option<Duration> {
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
                let offline = std::env::var_os(DEMO_OFFLINE_VARIABLE).is_some();
                if offline {
                    self.last_sync
                        .get_or_insert_with(|| Utc::now() - DEMO_LAST_SYNC_AGO);
                }
                offline.then_some(BannerKind::Offline)
            }
        } else {
            banner_kind(&self.connection, self.live, &self.browser_sign_in)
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
        if let Some(detail) = sign_in_page_detail(kind, self.sign_in_host.as_deref()) {
            banner.detail = Some(detail);
        }
        banner.leave = leave_label(kind, &self.orgs);
        Some(banner)
    }

    pub fn retry_live(&mut self) {
        if let Some(retry) = &self.live_retry {
            retry.notify_one();
        }
    }
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, Instant};

    use chrono::Utc;

    use super::{
        BannerKind, BannerTiming, CONNECTING_SHOW_AFTER, MIN_VISIBLE, SHOW_AFTER, back_to_home,
        banner_kind, banner_text, leave_label, sign_in_page_detail,
    };

    use crate::backend::{ConnectionState, LiveState};

    #[test]
    fn a_guest_org_that_cannot_connect_offers_the_way_home() {
        use app_base::orgs::{Org, Orgs};
        let org = |id: &str, name: &str, guest| Org {
            id: id.into(),
            name: name.into(),
            guest,
        };
        let mut orgs = Orgs {
            active: Some("bbbb-02".into()),
            list: vec![org("aaaa-01", "Home", false), org("bbbb-02", "Guest", true)],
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
        #[cfg(any(target_os = "linux", target_os = "macos", windows))]
        assert!(banner_text(BannerKind::SignIn, None).action.is_some());
        #[cfg(any(target_os = "linux", target_os = "macos", windows))]
        assert!(
            banner_text(BannerKind::UnsupportedAccount, None)
                .action
                .is_some()
        );
        #[cfg(not(any(target_os = "linux", target_os = "macos", windows)))]
        assert!(banner_text(BannerKind::SignIn, None).action.is_none());
        assert!(banner_text(BannerKind::Offline, None).action.is_none());
    }

    #[test]
    fn the_sign_in_banner_names_the_host_the_window_shows() {
        let detail = sign_in_page_detail(BannerKind::SignIn, Some("idp.example.org"));
        assert!(detail.is_some_and(|detail| detail.contains("idp.example.org")));
        assert!(sign_in_page_detail(BannerKind::SignIn, None).is_none());
        assert!(sign_in_page_detail(BannerKind::Offline, Some("idp.example.org")).is_none());
    }
}
