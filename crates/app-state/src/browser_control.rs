//! Hook that lets a relaunch stop the managed browser first (ADR 0027).
//!
//! `app-state` cannot depend on the `app` crate's Linux/macOS `linux_browser` module (that
//! would be a reverse dependency), so `app` registers a stop closure once at startup and
//! relaunch call sites here (switch to personal, switch account) call it blind. Windows
//! (WebView2) and tests that never register a hook just get a no-op.

use std::sync::OnceLock;

static STOP_HOOK: OnceLock<Box<dyn Fn() + Send + Sync>> = OnceLock::new();

/// Registered once at startup by the platform browser module. A second call is a no-op: there
/// is only ever one managed browser per process.
pub fn set_stop_hook(hook: impl Fn() + Send + Sync + 'static) {
    let _ = STOP_HOOK.set(Box::new(hook));
}

/// Stops the managed browser before a relaunch, so the next process does not race the old one
/// for the same Chromium/Firefox profile lock.
pub fn stop_browser() {
    if let Some(hook) = STOP_HOOK.get() {
        hook();
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};

    use super::*;

    #[test]
    fn stop_browser_calls_the_registered_hook() {
        static CALLS: AtomicUsize = AtomicUsize::new(0);
        set_stop_hook(|| {
            CALLS.fetch_add(1, Ordering::SeqCst);
        });
        stop_browser();
        stop_browser();
        assert!(CALLS.load(Ordering::SeqCst) >= 1);
    }
}
