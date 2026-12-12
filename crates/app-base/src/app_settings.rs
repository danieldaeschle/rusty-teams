//! UI preferences of this computer, the same in every org and kept over a sign-out.
//!
//! They live in their own small file beside `orgs.json`, because the local settings in an org's
//! cache change with the org.
use std::io::Write as _;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

pub const APP_SETTINGS_FILE: &str = "app-settings.json";

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct AppSettings {
    /// Width the user dragged the chat list to; `None` is the default width.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub chat_list_width: Option<f32>,
    /// Settings of a newer version survive a save by this one.
    #[serde(flatten)]
    other: Map<String, Value>,
}

impl AppSettings {
    pub fn path() -> Option<PathBuf> {
        crate::support::local_data_dir().map(|root| root.join(APP_SETTINGS_FILE))
    }

    /// A missing or unreadable file is the defaults.
    pub fn load(path: &Path) -> AppSettings {
        std::fs::read(path)
            .ok()
            .and_then(|bytes| serde_json::from_slice(&bytes).ok())
            .unwrap_or_default()
    }

    /// Changes the file's current content, which another running org or account may have written,
    /// and replaces it in one step, so a crash never leaves half a file. A file that is there but
    /// cannot be read right now is left alone: writing would drop the other settings.
    pub fn update(path: &Path, change: impl FnOnce(&mut AppSettings)) -> std::io::Result<()> {
        let mut settings = match std::fs::read(path) {
            Ok(bytes) => serde_json::from_slice(&bytes).unwrap_or_default(),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => AppSettings::default(),
            Err(error) => return Err(error),
        };
        change(&mut settings);
        let folder = path.parent().unwrap_or(Path::new("."));
        std::fs::create_dir_all(folder)?;
        let mut file = tempfile::NamedTempFile::new_in(folder)?;
        serde_json::to_writer_pretty(&mut file, &settings)?;
        file.flush()?;
        file.persist(path).map_err(|error| error.error)?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_change_survives_a_restart_and_keeps_unknown_settings() {
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join(APP_SETTINGS_FILE);
        assert_eq!(AppSettings::load(&path), AppSettings::default());
        std::fs::write(&path, r#"{"from_a_newer_version": 7}"#).unwrap();
        AppSettings::update(&path, |settings| settings.chat_list_width = Some(410.)).unwrap();
        assert_eq!(AppSettings::load(&path).chat_list_width, Some(410.));
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(text.contains("from_a_newer_version"), "{text}");
    }

    #[test]
    fn an_unreadable_file_is_the_defaults_until_the_next_save() {
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join(APP_SETTINGS_FILE);
        std::fs::write(&path, "{").unwrap();
        assert_eq!(AppSettings::load(&path), AppSettings::default());
        AppSettings::update(&path, |settings| settings.chat_list_width = Some(410.)).unwrap();
        assert_eq!(AppSettings::load(&path).chat_list_width, Some(410.));
    }
}
