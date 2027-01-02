//! The session's sign-in browser, as `app-state` sees it (ADR 0031).
//!
//! `app-state` cannot depend on the `app` crate's Linux/macOS `linux_browser` module (that
//! would be a reverse dependency), so the session hands its browser in as this trait. Windows,
//! and macOS without a browser, hand in the web view host. `--endpoint` and the demo have none.

pub trait BrowserControl: Send + Sync {
    /// Stops the browser before a relaunch, so the next process does not race the old one for
    /// the same Chromium/Firefox profile lock. Windows WebView2 ends with the process.
    fn stop(&self);

    /// Restarts a browser that does not answer now, not at the next automatic try. Default no-op:
    /// a web view inside the app is no browser to restart.
    fn restart_unresponsive(&self) {}

    /// Shows the Microsoft sign-in window. `force` may open it again after the user closed it.
    fn open_login_window(&self, force: bool);

    /// Whether the window opens by itself once a live retry sent Teams to the Microsoft page.
    fn shows_itself(&self) -> bool {
        false
    }

    /// Opens the sign-in window for a refused guest organization (`?tenantId=<tenant_id>`).
    fn request_guest_sign_in(&self, _tenant_id: &str) -> bool {
        false
    }

    /// Lets `retry` go off after each sign-in in the window, so the app connects at once and not
    /// at its next try. Default no-op: Linux and macOS do that in the managed browser host.
    fn reconnect_after_sign_in(&self, _retry: std::sync::Arc<tokio::sync::Notify>) {}

    /// The session is online again, so the next automatic sign-in prompt may show the window.
    /// Default no-op: Linux and macOS track that in the managed browser host.
    fn login_settled(&self) {}

    /// Same as [`BrowserControl::login_settled`], scoped to the recovering org (`None` = home).
    fn login_settled_for(&self, _tenant_id: Option<&str>) {
        self.login_settled();
    }

    /// The app could not commit the automatic personal handoff; the browser watcher may
    /// offer it again after a later sign-in. Default no-op for hosts without a tab watcher.
    fn personal_handoff_failed(&self) {}

    /// Copies the signed-in Teams Free session into the personal profile before the relaunch.
    /// Default no-op: Windows and hosts without a managed browser sign in again on that profile.
    fn carry_personal_session(&self) -> session::BoxFuture<'_, ()> {
        Box::pin(async {})
    }
}
