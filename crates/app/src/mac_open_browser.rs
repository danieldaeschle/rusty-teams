//! macOS counts every process of one `.app` as the same app. While our windowless session browser
//! runs, a click on that browser in Spotlight or the Dock can reach ours, and no window appears
//! (#1392). This notices the click and opens the user's own copy.

#[cfg(target_os = "macos")]
const LOOK_EVERY: std::time::Duration = std::time::Duration::from_secs(1);
/// A browser that starts may be the active app for a moment. That is no click.
const SETTLED_LOOKS: u32 = 3;

#[derive(Debug, Default)]
struct Clicks {
    pid: Option<u32>,
    quiet_looks: u32,
}

impl Clicks {
    /// Whether the user has just brought our windowless browser `pid` to the front.
    fn look(&mut self, pid: Option<u32>, active: bool) -> bool {
        if pid.is_none() || self.pid != pid {
            *self = Clicks {
                pid,
                quiet_looks: 0,
            };
        }
        if !active {
            self.quiet_looks = self.quiet_looks.saturating_add(1);
            return false;
        }
        std::mem::take(&mut self.quiet_looks) >= SETTLED_LOOKS
    }
}

#[cfg(target_os = "macos")]
pub fn spawn(browser: browser::Browser, log: app_base::diagnostics::SessionDiagnostics) {
    app_base::runtime::handle().spawn(async move {
        let mut clicks = Clicks::default();
        loop {
            tokio::time::sleep(LOOK_EVERY).await;
            let hidden = browser.windowless_app();
            let pid = hidden.as_ref().map(|(pid, _)| *pid);
            let active = pid.is_some_and(app_base::window_focus::is_active);
            if !clicks.look(pid, active) {
                continue;
            }
            let Some((_, bundle)) = hidden else {
                continue;
            };
            // `-n`: a copy of its own on the user's profile. One that already runs takes over and
            // opens a window.
            let opened = tokio::process::Command::new("/usr/bin/open")
                .arg("-n")
                .arg(&bundle)
                .status()
                .await;
            log.record(format!(
                "browser: opened the user's own browser instead of the session one ({})",
                opened.is_ok_and(|status| status.success())
            ));
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_click_after_the_start_opens_the_own_browser_and_only_once() {
        let mut clicks = Clicks::default();
        assert!(!clicks.look(None, false));
        // It comes to the front by itself while it starts.
        assert!(!clicks.look(Some(1), true));
        for _ in 0..SETTLED_LOOKS {
            assert!(!clicks.look(Some(1), false));
        }
        assert!(clicks.look(Some(1), true));
        assert!(!clicks.look(Some(1), true));
        for _ in 0..SETTLED_LOOKS {
            assert!(!clicks.look(Some(1), false));
        }
        // A new session browser starts anew.
        assert!(!clicks.look(Some(2), true));
    }
}
