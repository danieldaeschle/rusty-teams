//! Lets the Microsoft sign-in frame inside the Teams page of the app's Chromium profile keep its
//! cookies, as an entry in "Sites allowed to use third-party cookies" would.
//!
//! Teams renews its web token every 24 hours in a hidden `login.microsoftonline.com` frame. Brave
//! gives such a frame no cookies, so it answers `interaction_required` and Teams asks for sign-in
//! again (#1533). The entries name the sign-in site and the Teams page, so every other cookie
//! rule of the browser stays. See ADR 0050.

use std::path::Path;

use serde_json::{Map, Value, json};

use crate::firefox_exceptions::app_origins;

const PREFERENCES: &str = "Default/Preferences";
const EXCEPTIONS: [&str; 4] = ["profile", "content_settings", "exceptions", "cookies"];
const ALLOW: u8 = 1;
const SIGN_IN_SITES: &[&str] = &[
    "https://[*.]microsoftonline.com",
    "https://[*.]microsoftonline.us",
    "https://login.live.com",
];

fn object_at<'a>(root: &'a mut Value, path: &[&str]) -> Option<&'a mut Map<String, Value>> {
    let mut current = root.as_object_mut()?;
    for key in path {
        current = current
            .entry(*key)
            .or_insert_with(|| json!({}))
            .as_object_mut()?;
    }
    Some(current)
}

/// Adds the missing entries. Only for a browser that is not running: Chromium reads the file at
/// start and overwrites it on exit. A file in an unknown shape is left as it is.
pub(crate) fn allow_sign_in_frames(profile: &Path, start_urls: &[String]) -> std::io::Result<()> {
    let origins = app_origins(start_urls);
    if origins.is_empty() {
        return Ok(());
    }
    let path = profile.join(PREFERENCES);
    let mut preferences: Value = match std::fs::read(&path) {
        Ok(bytes) => serde_json::from_slice(&bytes)?,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => json!({}),
        Err(error) => return Err(error),
    };
    let Some(cookies) = object_at(&mut preferences, &EXCEPTIONS) else {
        return Ok(());
    };
    let known = cookies.len();
    for origin in &origins {
        for site in SIGN_IN_SITES {
            cookies
                .entry(format!("{site},{origin}"))
                .or_insert_with(|| json!({ "setting": ALLOW }));
        }
    }
    if cookies.len() == known {
        return Ok(());
    }
    let folder = path.parent().unwrap_or(profile);
    std::fs::create_dir_all(folder)?;
    let staged = folder.join("Preferences.rusty-teams");
    std::fs::write(&staged, serde_json::to_vec(&preferences)?)?;
    std::fs::rename(&staged, &path)
}

#[cfg(test)]
mod tests {
    use super::*;

    const ENTRY: &str = "https://[*.]microsoftonline.com,https://teams.cloud.microsoft";

    fn work() -> Vec<String> {
        vec!["https://teams.cloud.microsoft/".to_owned()]
    }

    fn stored(profile: &Path) -> Value {
        serde_json::from_slice(&std::fs::read(profile.join(PREFERENCES)).unwrap()).unwrap()
    }

    fn write(profile: &Path, text: &str) {
        std::fs::create_dir_all(profile.join("Default")).unwrap();
        std::fs::write(profile.join(PREFERENCES), text).unwrap();
    }

    #[test]
    fn a_new_profile_allows_the_sign_in_frame_on_the_teams_page_only() {
        let profile = tempfile::tempdir().unwrap();
        allow_sign_in_frames(profile.path(), &work()).unwrap();
        let preferences = stored(profile.path());
        let cookies = preferences["profile"]["content_settings"]["exceptions"]["cookies"]
            .as_object()
            .unwrap();
        assert_eq!(cookies[ENTRY]["setting"], 1);
        assert!(cookies.keys().all(|key| !key.ends_with(",*")));
    }

    #[test]
    fn what_the_browser_and_the_user_wrote_stays() {
        let profile = tempfile::tempdir().unwrap();
        let settings = json!({
            "browser": {"window": 3},
            "profile": {"content_settings": {"exceptions": {
                "cookies": {ENTRY: {"setting": 2}}, "geolocation": {}
            }}}
        });
        write(profile.path(), &settings.to_string());
        allow_sign_in_frames(profile.path(), &work()).unwrap();
        let once = stored(profile.path());
        assert_eq!(once["browser"]["window"], 3);
        let exceptions = &once["profile"]["content_settings"]["exceptions"];
        assert_eq!(exceptions["cookies"][ENTRY]["setting"], 2);
        assert!(exceptions["geolocation"].is_object());
        allow_sign_in_frames(profile.path(), &work()).unwrap();
        assert_eq!(stored(profile.path()), once);
    }

    #[test]
    fn a_file_in_another_shape_is_left_alone() {
        for text in [r#"{"profile":3}"#, "[]", "not json"] {
            let profile = tempfile::tempdir().unwrap();
            write(profile.path(), text);
            let _ = allow_sign_in_frames(profile.path(), &work());
            let kept = std::fs::read_to_string(profile.path().join(PREFERENCES)).unwrap();
            assert_eq!(kept, text);
        }
    }

    #[test]
    fn a_page_that_is_not_teams_gets_nothing() {
        let profile = tempfile::tempdir().unwrap();
        allow_sign_in_frames(profile.path(), &["https://outlook.office.com/".to_owned()]).unwrap();
        assert!(!profile.path().join(PREFERENCES).exists());
    }
}
