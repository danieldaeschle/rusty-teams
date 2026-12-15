//! The session's managed sign-in browser, as `app-state` sees it (ADR 0031).
//!
//! `app-state` cannot depend on the `app` crate's Linux/macOS `linux_browser` module (that
//! would be a reverse dependency), so the session hands its browser in as this trait. Windows
//! (WebView2), `--endpoint` and the demo have none.

pub trait BrowserControl: Send + Sync {
    /// Stops the browser before a relaunch, so the next process does not race the old one for
    /// the same Chromium/Firefox profile lock.
    fn stop(&self);

    /// Shows the Microsoft sign-in window. `force` may open it again after the user closed it.
    fn open_login_window(&self, force: bool);

    /// Shows the Microsoft sign-in window for a guest/secondary tenant so the user can satisfy
    /// MFA or Conditional Access challenges in the foreground.
    fn open_guest_login_window(&self, _tenant_id: &str) -> bool {
        false
    }
}
