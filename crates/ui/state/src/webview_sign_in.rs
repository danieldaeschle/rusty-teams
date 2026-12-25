//! Windows sign-in through the session's WebView2 host (ADR 0003).

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use crate::browser_control::BrowserControl;

const GUEST_SIGN_IN_MAX_TRIES: u8 = 2;
const GUEST_SIGN_IN_COOLDOWN: Duration = Duration::from_secs(15);

pub(crate) fn is_valid_tenant_id(tenant_id: &str) -> bool {
    !tenant_id.is_empty()
        && tenant_id
            .chars()
            .all(|ch| ch.is_ascii_hexdigit() || ch == '-')
}

#[derive(Debug, Default)]
struct GuestSignInTracker {
    active: Option<GuestSignInAttempt>,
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
    fn request(&mut self, tenant_id: &str, now: Instant) -> GuestSignInAction {
        if !is_valid_tenant_id(tenant_id) {
            return GuestSignInAction::Exhausted;
        }
        match &mut self.active {
            Some(attempt) if attempt.tenant_id == tenant_id => {
                if now.saturating_duration_since(attempt.last_opened) < GUEST_SIGN_IN_COOLDOWN {
                    return GuestSignInAction::KeepOpen;
                }
                if attempt.tries >= GUEST_SIGN_IN_MAX_TRIES {
                    return GuestSignInAction::Exhausted;
                }
                attempt.tries += 1;
                attempt.last_opened = now;
                GuestSignInAction::Navigate
            }
            _ => {
                self.active = Some(GuestSignInAttempt {
                    tenant_id: tenant_id.to_owned(),
                    tries: 1,
                    last_opened: now,
                });
                GuestSignInAction::Navigate
            }
        }
    }

    fn reset(&mut self) {
        self.active = None;
    }
}

/// Shows the hidden WebView2 window when the session needs a fresh Microsoft sign-in.
pub struct WebViewSignIn {
    transport: Arc<webview::WebViewTransport>,
    guest: Mutex<GuestSignInTracker>,
}

impl WebViewSignIn {
    pub fn new(transport: Arc<webview::WebViewTransport>) -> Self {
        Self {
            transport,
            guest: Mutex::new(GuestSignInTracker::default()),
        }
    }

    pub fn control(transport: Arc<webview::WebViewTransport>) -> Arc<dyn BrowserControl> {
        Arc::new(Self::new(transport))
    }
}

impl BrowserControl for WebViewSignIn {
    fn stop(&self) {}

    fn open_login_window(&self, force: bool) {
        self.transport.show_login(force);
    }

    fn request_guest_sign_in(&self, tenant_id: &str) -> bool {
        let action = self
            .guest
            .lock()
            .expect("guest sign-in lock")
            .request(tenant_id, Instant::now());
        match action {
            GuestSignInAction::Navigate => {
                self.transport.show_login_for_tenant(tenant_id);
                true
            }
            GuestSignInAction::KeepOpen => true,
            GuestSignInAction::Exhausted => false,
        }
    }

    fn login_settled(&self) {
        self.guest.lock().expect("guest sign-in lock").reset();
        self.transport.login_settled();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn guest_sign_in_tracker_bounds_retries_and_preserves_in_progress_sign_in() {
        let mut tracker = GuestSignInTracker::default();
        let start = Instant::now();
        let tenant = "aaaa-01";

        assert_eq!(tracker.request("", start), GuestSignInAction::Exhausted);
        assert_eq!(
            tracker.request("bad?tenant=1", start),
            GuestSignInAction::Exhausted
        );

        assert_eq!(tracker.request(tenant, start), GuestSignInAction::Navigate);
        assert_eq!(
            tracker.request(tenant, start + Duration::from_secs(5)),
            GuestSignInAction::KeepOpen
        );
        assert_eq!(
            tracker.request(tenant, start + Duration::from_secs(16)),
            GuestSignInAction::Navigate
        );
        assert_eq!(
            tracker.request(tenant, start + Duration::from_secs(32)),
            GuestSignInAction::Exhausted
        );

        tracker.reset();
        assert_eq!(
            tracker.request(tenant, start + Duration::from_secs(33)),
            GuestSignInAction::Navigate
        );
    }
}
