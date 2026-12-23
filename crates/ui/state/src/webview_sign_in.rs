//! Windows sign-in through the session's WebView2 host (ADR 0003).

use std::sync::Arc;

use crate::browser_control::BrowserControl;

/// Shows the hidden WebView2 window when the session needs a fresh Microsoft sign-in.
pub struct WebViewSignIn {
    transport: Arc<webview::WebViewTransport>,
}

impl WebViewSignIn {
    pub fn new(transport: Arc<webview::WebViewTransport>) -> Self {
        Self { transport }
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

    fn login_settled(&self) {
        self.transport.login_settled();
    }
}
