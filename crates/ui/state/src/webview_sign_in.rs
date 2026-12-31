//! Sign-in through the session's web view host: WebView2 on Windows (ADR 0003), WebKit on macOS
//! (ADR 0141).

use std::sync::{Arc, Mutex, Weak};
use std::time::{Duration, Instant};

use crate::browser_control::BrowserControl;

const GUEST_SIGN_IN_MAX_TRIES: u8 = 2;
const GUEST_SIGN_IN_OPENING_GRACE: Duration = Duration::from_secs(5);
const RECONNECT_AFTER_SIGN_IN: [Duration; 2] = [Duration::from_secs(3), Duration::from_secs(6)];

pub(crate) fn is_valid_tenant_id(tenant_id: &str) -> bool {
    !tenant_id.is_empty()
        && tenant_id
            .chars()
            .all(|ch| ch.is_ascii_hexdigit() || ch == '-')
}

#[derive(Debug, Default)]
struct GuestSignInTracker {
    active: Option<GuestSignInAttempt>,
    home_pending: bool,
}

#[derive(Debug)]
struct GuestSignInAttempt {
    tenant_id: String,
    tries: u8,
    last_opened: Instant,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum GuestSignInAction {
    Navigate,
    KeepOpen,
    Exhausted,
}

impl GuestSignInTracker {
    fn request(
        &mut self,
        tenant_id: &str,
        window_visible: bool,
        now: Instant,
    ) -> GuestSignInAction {
        if !is_valid_tenant_id(tenant_id) {
            return GuestSignInAction::Exhausted;
        }
        // While the sign-in window is visible (or still opening), never reload or consume tries.
        if window_visible {
            return GuestSignInAction::KeepOpen;
        }
        if let Some(attempt) = &mut self.active {
            if now.saturating_duration_since(attempt.last_opened) < GUEST_SIGN_IN_OPENING_GRACE {
                return GuestSignInAction::KeepOpen;
            }
            if attempt.tenant_id == tenant_id {
                if attempt.tries >= GUEST_SIGN_IN_MAX_TRIES {
                    self.active = None;
                    return GuestSignInAction::Exhausted;
                }
                attempt.tries += 1;
                attempt.last_opened = now;
                return GuestSignInAction::Navigate;
            }
        }
        self.active = Some(GuestSignInAttempt {
            tenant_id: tenant_id.to_owned(),
            tries: 1,
            last_opened: now,
        });
        GuestSignInAction::Navigate
    }

    fn note_home_login(&mut self) {
        self.home_pending = true;
    }

    /// Only settle when the recovering org owns the active sign-in (or no guest sign-in is active).
    fn settle_for(&mut self, tenant_id: Option<&str>) -> bool {
        match tenant_id {
            Some(tenant_id) => {
                if self
                    .active
                    .as_ref()
                    .is_some_and(|attempt| attempt.tenant_id == tenant_id)
                {
                    self.active = None;
                    true
                } else {
                    false
                }
            }
            None => {
                if self.active.is_none() || self.home_pending {
                    self.home_pending = false;
                    self.active = None;
                    true
                } else {
                    false
                }
            }
        }
    }
}

/// Shows the hidden window when the session needs a fresh Microsoft sign-in.
pub struct WebViewSignIn {
    transport: Arc<webview::WebViewTransport>,
    guest: Mutex<GuestSignInTracker>,
}

impl WebViewSignIn {
    fn new(transport: Arc<webview::WebViewTransport>) -> Self {
        Self {
            transport,
            guest: Mutex::new(GuestSignInTracker::default()),
        }
    }

    /// The one control of this host. All orgs share its window, so they also share who opened it:
    /// the home org must not close a sign-in that a guest org is waiting for.
    pub fn control(transport: Arc<webview::WebViewTransport>) -> Arc<dyn BrowserControl> {
        static CONTROLS: Mutex<Vec<Weak<WebViewSignIn>>> = Mutex::new(Vec::new());
        let mut controls = CONTROLS.lock().expect("sign-in controls lock");
        controls.retain(|control| control.strong_count() > 0);
        let known = controls
            .iter()
            .filter_map(Weak::upgrade)
            .find(|control| Arc::ptr_eq(&control.transport, &transport));
        known.unwrap_or_else(|| {
            let control = Arc::new(Self::new(transport));
            controls.push(Arc::downgrade(&control));
            control
        })
    }
}

impl BrowserControl for WebViewSignIn {
    fn stop(&self) {}

    fn shows_itself(&self) -> bool {
        true
    }

    fn open_login_window(&self, force: bool) {
        self.guest
            .lock()
            .expect("guest sign-in lock")
            .note_home_login();
        self.transport.show_login(force);
    }

    fn request_guest_sign_in(&self, tenant_id: &str) -> bool {
        let window_visible = self.transport.login_visible();
        let action = self.guest.lock().expect("guest sign-in lock").request(
            tenant_id,
            window_visible,
            Instant::now(),
        );
        match action {
            GuestSignInAction::Navigate => {
                self.transport.show_login_for_tenant(tenant_id);
                true
            }
            GuestSignInAction::KeepOpen => true,
            GuestSignInAction::Exhausted => {
                self.transport.hide_login();
                false
            }
        }
    }

    fn reconnect_after_sign_in(&self, retry: Arc<tokio::sync::Notify>) {
        let mut watch = self.transport.sign_in_watch();
        app_base::runtime::handle().spawn(async move {
            while watch.signed_in().await {
                // Teams web still fetches its tokens when the page is back.
                for wait in RECONNECT_AFTER_SIGN_IN {
                    tokio::time::sleep(wait).await;
                    retry.notify_one();
                }
            }
        });
    }

    fn login_settled(&self) {
        self.login_settled_for(None);
    }

    fn login_settled_for(&self, tenant_id: Option<&str>) {
        if self
            .guest
            .lock()
            .expect("guest sign-in lock")
            .settle_for(tenant_id)
        {
            self.transport.login_settled();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn guest_sign_in_tracker_keeps_visible_window_open_over_minutes_and_bounds_closed_retries() {
        let mut tracker = GuestSignInTracker::default();
        let start = Instant::now();
        let tenant = "aaaa-01";

        assert_eq!(
            tracker.request("", false, start),
            GuestSignInAction::Exhausted
        );
        assert_eq!(
            tracker.request("bad?tenant=1", false, start),
            GuestSignInAction::Exhausted
        );

        // First refusal with closed window opens sign-in.
        assert_eq!(
            tracker.request(tenant, false, start),
            GuestSignInAction::Navigate
        );
        // Refusals every 8 seconds for 5 minutes while the window is visible never reload or exhaust.
        for step in 1..=38 {
            assert_eq!(
                tracker.request(tenant, true, start + Duration::from_secs(step * 8)),
                GuestSignInAction::KeepOpen
            );
            // Another guest's refusal does not hijack the visible sign-in window.
            assert_eq!(
                tracker.request("bbbb-02", true, start + Duration::from_secs(step * 8)),
                GuestSignInAction::KeepOpen
            );
        }

        // User closes the window: next refusal retries once, then a second close exhausts.
        assert_eq!(
            tracker.request(tenant, false, start + Duration::from_secs(310)),
            GuestSignInAction::Navigate
        );
        assert_eq!(
            tracker.request(tenant, false, start + Duration::from_secs(318)),
            GuestSignInAction::Exhausted
        );

        // Unrelated guest recovery does not settle an active guest sign-in.
        assert_eq!(
            tracker.request(tenant, false, start + Duration::from_secs(320)),
            GuestSignInAction::Navigate
        );
        assert!(!tracker.settle_for(Some("bbbb-02")));
        assert!(!tracker.settle_for(None));
        assert!(tracker.settle_for(Some(tenant)));
    }
}
