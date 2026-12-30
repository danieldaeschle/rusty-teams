//! Forgets the tabs of the last run in the app's own Chromium profile, before the next start.
//!
//! Brave reopens them even without a window and then opens the start pages as well, so every
//! start added one more Teams page (#2223). `session.restore_on_startup` does not stop it.
//! Cookies and site storage live elsewhere in the profile, so the sign-in stays.

use std::path::Path;

const SESSIONS: &str = "Default/Sessions";

/// Only for a browser that is not running.
pub(crate) fn forget(profile: &Path) -> std::io::Result<()> {
    match std::fs::remove_dir_all(profile.join(SESSIONS)) {
        Err(error) if error.kind() != std::io::ErrorKind::NotFound => Err(error),
        _ => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_saved_tabs_go() {
        let profile = tempfile::tempdir().unwrap();
        let folder = profile.path().join("Default");
        std::fs::create_dir_all(folder.join("Sessions")).unwrap();
        std::fs::create_dir_all(folder.join("Local Storage")).unwrap();
        std::fs::write(folder.join("Sessions/Session_1"), "tabs").unwrap();
        std::fs::write(folder.join("Cookies"), "cookies").unwrap();
        forget(profile.path()).unwrap();
        assert!(!folder.join("Sessions").exists());
        assert!(folder.join("Local Storage").exists());
        assert!(folder.join("Cookies").exists());
    }

    #[test]
    fn a_new_profile_has_nothing_to_forget() {
        let profile = tempfile::tempdir().unwrap();
        forget(profile.path()).unwrap();
        assert!(!profile.path().join("Default").exists());
    }
}
