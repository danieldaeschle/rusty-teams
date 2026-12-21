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

    /// The app could not commit the automatic personal handoff; the browser watcher may
    /// offer it again after a later sign-in. Default no-op for hosts without a tab watcher.
    fn personal_handoff_failed(&self) {}

    /// Copies the signed-in Teams Free session into the personal profile before the relaunch.
    /// Default no-op: Windows and hosts without a managed browser sign in again on that profile.
    fn carry_personal_session(&self) -> session::BoxFuture<'_, ()> {
        Box::pin(async {})
    }
}
