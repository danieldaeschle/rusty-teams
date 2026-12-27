//! Local appearance settings stored in `settings.toml` in the platform config folder.
//!
//! Only values that differ from the built-in defaults are written. Edits re-read the file first
//! so concurrent accounts do not clobber each other, preserve comments and key order, and write
//! through symlinks instead of replacing them.

use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};

use store::Store;
use toml_edit::{DocumentMut, Item, Table, value};

use crate::appearance::{
    self, AppIcon, AppearanceSettings, FontChoice, ThemeChoice, nearest_zoom_step,
};
use crate::theme;

const SETTINGS_FILE_ENV: &str = "RUSTY_TEAMS_SETTINGS_FILE";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SettingKey {
    ColorScheme,
    Theme,
    Font,
    Zoom,
    AppIcon,
}

impl SettingKey {
    pub fn name(self) -> &'static str {
        match self {
            SettingKey::ColorScheme => "color_scheme",
            SettingKey::Theme => "theme",
            SettingKey::Font => "font",
            SettingKey::Zoom => "zoom",
            SettingKey::AppIcon => "app_icon",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct SettingsFileState {
    pub path: Option<PathBuf>,
    pub read_only: bool,
    pub invalid_keys: Vec<String>,
    pub parse_error: Option<String>,
}

/// Where `settings.toml` lives: `~/.config/rusty-teams/settings.toml` on Linux, next to `themes`.
pub fn settings_path() -> Option<PathBuf> {
    if let Some(path) = std::env::var_os(SETTINGS_FILE_ENV).filter(|path| !path.is_empty()) {
        return Some(PathBuf::from(path));
    }
    directories::BaseDirs::new()
        .map(|base| base.config_dir().join("rusty-teams").join("settings.toml"))
}

/// Folders to watch for live edits to `settings.toml` (parent directories, including symlink target parents).
pub fn watch_targets() -> Vec<PathBuf> {
    let Some(path) = settings_path() else {
        return Vec::new();
    };
    let mut targets = Vec::new();
    for candidate in [Some(path.clone()), fs::canonicalize(&path).ok()]
        .into_iter()
        .flatten()
    {
        if let Some(dir) = candidate
            .parent()
            .unwrap_or(&candidate)
            .ancestors()
            .find(|p| p.is_dir())
            .map(Path::to_owned)
            && !targets.contains(&dir)
        {
            targets.push(dir);
        }
    }
    targets
}

/// Loads appearance settings from `settings.toml` (when `use_file` is true) or migrates
/// non-default settings from `store` on first run.
pub fn load_or_migrate(
    store: &Store,
    account: Option<&str>,
    use_file: bool,
) -> (AppearanceSettings, SettingsFileState) {
    if !use_file {
        return (appearance::load(store), SettingsFileState::default());
    }
    let Some(path) = settings_path() else {
        return (appearance::load(store), SettingsFileState::default());
    };
    load_or_migrate_at(store, &path, account)
}

pub fn load_or_migrate_at(
    store: &Store,
    path: &Path,
    account: Option<&str>,
) -> (AppearanceSettings, SettingsFileState) {
    if path.exists() {
        return read_at(path, account);
    }
    let settings = appearance::load(store);
    let mut state = SettingsFileState {
        path: Some(path.to_owned()),
        ..Default::default()
    };
    if settings != AppearanceSettings::default() {
        state.read_only = write_non_default_at(path, &settings, None).is_err();
    }
    (settings, state)
}

pub fn read_at(path: &Path, account: Option<&str>) -> (AppearanceSettings, SettingsFileState) {
    let mut state = SettingsFileState {
        path: Some(path.to_owned()),
        ..Default::default()
    };
    let text = match fs::read_to_string(path) {
        Ok(text) => text,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            return (AppearanceSettings::default(), state);
        }
        Err(err) => {
            log::warn!("settings.toml: could not read {}: {err}", path.display());
            state.parse_error = Some(err.to_string());
            return (AppearanceSettings::default(), state);
        }
    };
    let (settings, invalid_keys, parse_error) = parse_toml(&text, account);
    state.invalid_keys = invalid_keys;
    state.parse_error = parse_error;
    (settings, state)
}

pub fn parse_toml(
    text: &str,
    account: Option<&str>,
) -> (AppearanceSettings, Vec<String>, Option<String>) {
    let mut settings = AppearanceSettings::default();
    let mut invalid_keys = Vec::new();
    let doc = match text.parse::<DocumentMut>() {
        Ok(doc) => doc,
        Err(err) => {
            log::warn!("settings.toml: invalid TOML: {err}");
            return (settings, invalid_keys, Some(err.to_string()));
        }
    };

    for (key, item) in doc.as_table().iter() {
        match key {
            "accounts" => continue,
            "color_scheme" | "theme" | "font" | "zoom" | "app_icon" => {
                apply_item(key, item, &mut settings, &mut invalid_keys);
            }
            other => {
                log::warn!("settings.toml: ignoring unknown key '{other}'");
            }
        }
    }

    if let Some(account_id) = account
        && let Some(accounts) = doc.get("accounts").and_then(Item::as_table_like)
        && let Some(acct_table) = accounts.get(account_id).and_then(Item::as_table_like)
    {
        for (key, item) in acct_table.iter() {
            match key {
                "color_scheme" => {
                    apply_item(key, item, &mut settings, &mut invalid_keys);
                }
                "accent" => {
                    // Reserved for per-account accent color (#726); validated if string.
                    if item.as_str().is_none() {
                        invalid_keys.push(format!("accounts.{account_id}.{key}"));
                    }
                }
                other => {
                    log::warn!(
                        "settings.toml: ignoring unknown key 'accounts.{account_id}.{other}'"
                    );
                }
            }
        }
    }

    (settings, invalid_keys, None)
}

fn apply_item(
    key: &str,
    item: &Item,
    settings: &mut AppearanceSettings,
    invalid_keys: &mut Vec<String>,
) {
    match key {
        "color_scheme" => {
            let Some(id) = item.as_str() else {
                invalid_keys.push(key.to_owned());
                return;
            };
            if let Some(scheme) = theme::scheme_by_id(id) {
                settings.color_scheme = scheme;
                settings.pending_scheme = None;
            } else if theme::custom::is_custom_id(id) {
                settings.pending_scheme = Some(Box::leak(id.to_owned().into_boxed_str()));
            } else {
                invalid_keys.push(key.to_owned());
            }
        }
        "theme" => {
            let Some(raw) = item.as_str() else {
                invalid_keys.push(key.to_owned());
                return;
            };
            let parsed = ThemeChoice::from_key(raw).or(match raw {
                "follow_os" => Some(ThemeChoice::FollowOperatingSystem),
                "high_contrast" => Some(ThemeChoice::HighContrast),
                _ => None,
            });
            match parsed {
                Some(choice) => settings.theme = choice,
                None => invalid_keys.push(key.to_owned()),
            }
        }
        "font" => {
            let Some(raw) = item.as_str().and_then(FontChoice::from_key) else {
                invalid_keys.push(key.to_owned());
                return;
            };
            settings.font = raw;
        }
        "zoom" => {
            let zoom_val = item
                .as_float()
                .map(|v| v as f32)
                .or_else(|| item.as_integer().map(|v| v as f32));
            match zoom_val {
                Some(z) if z.is_finite() && z > 0. => settings.zoom = nearest_zoom_step(z),
                _ => invalid_keys.push(key.to_owned()),
            }
        }
        "app_icon" => {
            let Some(icon) = item.as_str().and_then(AppIcon::from_key) else {
                invalid_keys.push(key.to_owned());
                return;
            };
            settings.app_icon = icon;
        }
        _ => {}
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SaveError {
    ReadOnly,
    InvalidToml(String),
}

/// Saves a single changed setting key to `settings.toml`, re-reading the file first to preserve
/// comments, order, and concurrent accounts.
pub fn save_setting(
    path: &Path,
    key: SettingKey,
    settings: &AppearanceSettings,
    account: Option<&str>,
) -> Result<(), SaveError> {
    let defaults = AppearanceSettings::default();
    update_document(path, |doc| {
        if key == SettingKey::ColorScheme
            && let Some(acct) = account
            && doc
                .get("accounts")
                .and_then(Item::as_table_like)
                .and_then(|t| t.get(acct))
                .and_then(Item::as_table_like)
                .and_then(|t| t.get("color_scheme"))
                .is_some()
        {
            set_account_color_scheme(doc, acct, settings, &defaults);
            return;
        }
        set_top_level_key(doc, key, settings, &defaults);
    })
}

fn set_top_level_key(
    doc: &mut DocumentMut,
    key: SettingKey,
    settings: &AppearanceSettings,
    defaults: &AppearanceSettings,
) {
    let table = doc.as_table_mut();
    match key {
        SettingKey::ColorScheme => {
            let id = settings.pending_scheme.unwrap_or(settings.color_scheme.id);
            if id == defaults.color_scheme.id && settings.pending_scheme.is_none() {
                table.remove("color_scheme");
            } else {
                table.insert("color_scheme", value(id));
            }
        }
        SettingKey::Theme => {
            if settings.theme == defaults.theme {
                table.remove("theme");
            } else {
                table.insert("theme", value(settings.theme.key()));
            }
        }
        SettingKey::Font => {
            if settings.font == defaults.font {
                table.remove("font");
            } else {
                table.insert("font", value(settings.font.key()));
            }
        }
        SettingKey::Zoom => {
            if (settings.zoom - defaults.zoom).abs() < f32::EPSILON {
                table.remove("zoom");
            } else {
                table.insert("zoom", value(f64::from(settings.zoom)));
            }
        }
        SettingKey::AppIcon => {
            if settings.app_icon == defaults.app_icon {
                table.remove("app_icon");
            } else {
                table.insert("app_icon", value(settings.app_icon.key()));
            }
        }
    }
}

fn set_account_color_scheme(
    doc: &mut DocumentMut,
    account_id: &str,
    settings: &AppearanceSettings,
    defaults: &AppearanceSettings,
) {
    let id = settings.pending_scheme.unwrap_or(settings.color_scheme.id);
    let top_level_is_non_default = doc
        .get("color_scheme")
        .and_then(Item::as_str)
        .is_some_and(|top| top != defaults.color_scheme.id);
    if !doc.contains_key("accounts") {
        doc.insert("accounts", Item::Table(Table::new()));
    }
    if let Some(accounts) = doc.get_mut("accounts").and_then(Item::as_table_mut) {
        if id == defaults.color_scheme.id
            && settings.pending_scheme.is_none()
            && !top_level_is_non_default
        {
            if let Some(acct) = accounts.get_mut(account_id).and_then(Item::as_table_mut) {
                acct.remove("color_scheme");
                if acct.is_empty() {
                    accounts.remove(account_id);
                }
            }
            if accounts.is_empty() {
                doc.as_table_mut().remove("accounts");
            }
            return;
        }
        if !accounts.contains_key(account_id) {
            accounts.insert(account_id, Item::Table(Table::new()));
        }
        if let Some(acct) = accounts.get_mut(account_id).and_then(Item::as_table_mut) {
            acct.insert("color_scheme", value(id));
        }
    }
}

fn write_non_default_at(
    path: &Path,
    settings: &AppearanceSettings,
    account: Option<&str>,
) -> Result<(), SaveError> {
    let defaults = AppearanceSettings::default();
    update_document(path, |doc| {
        for key in [
            SettingKey::ColorScheme,
            SettingKey::Theme,
            SettingKey::Font,
            SettingKey::Zoom,
            SettingKey::AppIcon,
        ] {
            set_top_level_key(doc, key, settings, &defaults);
        }
        let _ = account;
    })
}

fn resolve_target(path: &Path) -> PathBuf {
    if let Ok(resolved) = fs::canonicalize(path) {
        return resolved;
    }
    if fs::symlink_metadata(path).is_ok_and(|meta| meta.file_type().is_symlink())
        && let Ok(link_target) = fs::read_link(path)
    {
        return if link_target.is_absolute() {
            link_target
        } else {
            path.parent()
                .unwrap_or_else(|| Path::new(""))
                .join(link_target)
        };
    }
    path.to_path_buf()
}

fn update_document(path: &Path, mutate: impl FnOnce(&mut DocumentMut)) -> Result<(), SaveError> {
    let target = resolve_target(path);
    if let Some(parent) = target.parent()
        && !parent.as_os_str().is_empty()
    {
        fs::create_dir_all(parent).map_err(|_| SaveError::ReadOnly)?;
    }
    let existing = match fs::read_to_string(&target) {
        Ok(text) => text,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => String::new(),
        Err(_) => return Err(SaveError::ReadOnly),
    };
    let mut doc = if existing.trim().is_empty() {
        DocumentMut::new()
    } else {
        existing
            .parse::<DocumentMut>()
            .map_err(|err| SaveError::InvalidToml(err.to_string()))?
    };
    mutate(&mut doc);
    let rendered = doc.to_string();
    let mut file = OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .open(&target)
        .map_err(|_| SaveError::ReadOnly)?;
    file.write_all(rendered.as_bytes())
        .map_err(|_| SaveError::ReadOnly)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    #[test]
    fn defaults_are_omitted_and_comments_are_preserved() {
        let dir = tempdir().unwrap();
        let path = dir.path().join("settings.toml");
        fs::write(&path, "# My appearance setup\ntheme = \"light\"\n").unwrap();

        let mut settings = AppearanceSettings::default();
        settings.theme = ThemeChoice::Light;
        settings.zoom = 1.25;

        assert!(save_setting(&path, SettingKey::Zoom, &settings, None).is_ok());
        let text = fs::read_to_string(&path).unwrap();
        assert!(text.contains("# My appearance setup"));
        assert!(text.contains("theme = \"light\""));
        assert!(text.contains("zoom = 1.25"));

        // Resetting zoom back to default removes the key while keeping comments and theme.
        settings.zoom = AppearanceSettings::default().zoom;
        assert!(save_setting(&path, SettingKey::Zoom, &settings, None).is_ok());
        let text = fs::read_to_string(&path).unwrap();
        assert!(text.contains("# My appearance setup"));
        assert!(text.contains("theme = \"light\""));
        assert!(!text.contains("zoom"));
    }

    #[test]
    fn writes_through_symlink_without_replacing_it() {
        #[cfg(unix)]
        {
            let dir = tempdir().unwrap();
            let real = dir.path().join("real-settings.toml");
            let link = dir.path().join("settings.toml");
            fs::write(&real, "").unwrap();
            std::os::unix::fs::symlink(&real, &link).unwrap();

            let mut settings = AppearanceSettings::default();
            settings.theme = ThemeChoice::Light;
            assert!(save_setting(&link, SettingKey::Theme, &settings, None).is_ok());
            assert!(
                fs::symlink_metadata(&link)
                    .unwrap()
                    .file_type()
                    .is_symlink()
            );
            assert!(
                fs::read_to_string(&real)
                    .unwrap()
                    .contains("theme = \"light\"")
            );

            // Dangling symlink whose target parent does not exist yet creates target parent.
            let dangling_target = dir.path().join("nested/target.toml");
            let dangling_link = dir.path().join("dangling.toml");
            std::os::unix::fs::symlink(&dangling_target, &dangling_link).unwrap();
            assert!(save_setting(&dangling_link, SettingKey::Theme, &settings, None).is_ok());
            assert!(dangling_target.exists());
        }
    }

    #[test]
    fn read_only_file_and_invalid_toml_report_distinct_errors() {
        let dir = tempdir().unwrap();
        let bad = dir.path().join("bad.toml");
        fs::write(&bad, "theme = [unclosed\n").unwrap();
        let mut settings = AppearanceSettings::default();
        settings.theme = ThemeChoice::Light;
        assert!(matches!(
            save_setting(&bad, SettingKey::Theme, &settings, None),
            Err(SaveError::InvalidToml(_))
        ));

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let path = dir.path().join("settings.toml");
            fs::write(&path, "theme = \"dark\"\n").unwrap();
            let mut perms = fs::metadata(&path).unwrap().permissions();
            perms.set_mode(0o444);
            fs::set_permissions(&path, perms).unwrap();

            assert_eq!(
                save_setting(&path, SettingKey::Theme, &settings, None),
                Err(SaveError::ReadOnly)
            );
        }
    }

    #[test]
    fn invalid_values_fall_back_and_unknown_keys_are_ignored() {
        let toml = r#"
unknown_key = "ignored"
theme = "sepia"
zoom = 1.3
"#;
        let (settings, invalid, err) = parse_toml(toml, None);
        assert!(err.is_none());
        assert_eq!(invalid, vec!["theme"]);
        assert_eq!(settings.theme, AppearanceSettings::default().theme);
        assert_eq!(settings.zoom, 1.25);
    }

    #[test]
    fn migrates_from_store_only_when_file_missing_and_file_wins_once_present() {
        let dir = tempdir().unwrap();
        let path = dir.path().join("settings.toml");
        let store = Store::open_in_memory().unwrap();
        let mut stored = AppearanceSettings::default();
        stored.theme = ThemeChoice::Light;
        appearance::save(&store, &stored);

        let (loaded, state) = load_or_migrate_at(&store, &path, None);
        assert_eq!(loaded.theme, ThemeChoice::Light);
        assert!(!state.read_only);
        assert!(path.exists());

        // Now file wins over store.
        fs::write(&path, "theme = \"contrast\"\n").unwrap();
        let (loaded2, _) = load_or_migrate_at(&store, &path, None);
        assert_eq!(loaded2.theme, ThemeChoice::HighContrast);
    }

    #[test]
    fn per_account_color_scheme_overrides_global_in_shared_file() {
        let toml = r#"
color_scheme = "teams"

[accounts."alice@contoso.com"]
color_scheme = "rusty-teams"
"#;
        let (alice, invalid, err) = parse_toml(toml, Some("alice@contoso.com"));
        assert!(err.is_none());
        assert!(invalid.is_empty());
        assert_eq!(alice.color_scheme.id, "rusty-teams");

        let (bob, _, _) = parse_toml(toml, Some("bob@contoso.com"));
        assert_eq!(bob.color_scheme.id, "teams");

        // Resetting alice's account override back to default keeps explicit override when global is non-default.
        let dir = tempdir().unwrap();
        let path = dir.path().join("settings.toml");
        fs::write(&path, toml).unwrap();
        let mut alice_default = AppearanceSettings::default();
        alice_default.color_scheme = theme::default_scheme();
        assert!(
            save_setting(
                &path,
                SettingKey::ColorScheme,
                &alice_default,
                Some("alice@contoso.com")
            )
            .is_ok()
        );
        let (reloaded, _, _) = parse_toml(
            &fs::read_to_string(&path).unwrap(),
            Some("alice@contoso.com"),
        );
        assert_eq!(reloaded.color_scheme.id, "rusty-teams");
    }
}
