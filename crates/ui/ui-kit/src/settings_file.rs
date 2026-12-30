//! Appearance settings in `settings.toml`, one file for all accounts of this computer.
//!
//! Every change reads the file again first, because another account may have written it, changes
//! only its own value and leaves comments and order as they are.

use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};

use store::Store;
use toml_edit::{DocumentMut, Item, Table, TableLike, Value};

use crate::appearance::{self, AppearanceSettings, FontChoice, ThemeChoice, nearest_zoom_step};
use crate::theme;

/// As many as Linux follows.
const MOST_LINKS: usize = 40;
const SETTINGS_FILE_ENV: &str = "RUSTY_TEAMS_SETTINGS_FILE";
const COLOR_MIGRATED_KEY: &str = "appearance.settings_file_color_migrated";

fn theme_toml_key(choice: ThemeChoice) -> &'static str {
    match choice {
        ThemeChoice::FollowOperatingSystem => "system",
        other => other.key(),
    }
}

fn parse_theme_toml(raw: &str) -> Option<ThemeChoice> {
    match raw {
        "system" => Some(ThemeChoice::FollowOperatingSystem),
        "light" => Some(ThemeChoice::Light),
        "dark" => Some(ThemeChoice::Dark),
        "contrast" => Some(ThemeChoice::HighContrast),
        _ => None,
    }
}

const ZOOM_PERCENT: std::ops::RangeInclusive<i64> = 50..=400;

fn zoom_percent(zoom: f32) -> i64 {
    (zoom * 100.0).round() as i64
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SettingKey {
    ColorScheme,
    Theme,
    Font,
    Zoom,
}

impl SettingKey {
    pub fn name(self) -> &'static str {
        match self {
            SettingKey::ColorScheme => "color_scheme",
            SettingKey::Theme => "theme",
            SettingKey::Font => "font",
            SettingKey::Zoom => "zoom",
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
    settings_path().map_or_else(Vec::new, |path| folders_of(&path))
}

fn folders_of(path: &Path) -> Vec<PathBuf> {
    let mut targets = Vec::new();
    for candidate in [path.to_owned(), resolve_target(path)] {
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
    let exists = path.exists();
    let (mut settings, mut state) = read_at(path, account);
    if state.parse_error.is_some() {
        return (appearance::load(store), state);
    }
    if exists && store.meta(COLOR_MIGRATED_KEY).ok().flatten().is_some() {
        return (settings, state);
    }
    if let Some(saved) = appearance::saved(store) {
        let written = update_document(path, |doc| {
            if !exists {
                settings = saved;
                for key in [SettingKey::Theme, SettingKey::Font, SettingKey::Zoom] {
                    set_top_level_key(doc, key, &saved);
                }
            }
            if takes_over_colors(doc, account) {
                settings.color_scheme = saved.color_scheme;
                settings.pending_scheme = saved.pending_scheme;
                set_color_scheme(doc, account, &saved);
            }
        });
        if written.is_err() {
            state.read_only = true;
            return (settings, state);
        }
    }
    let _ = store.set_meta(COLOR_MIGRATED_KEY, "1");
    (settings, state)
}

/// Whether the file says nothing yet about the colours of this account. Each account had its
/// own before, and people tell their accounts apart by them.
fn takes_over_colors(doc: &DocumentMut, account: Option<&str>) -> bool {
    let of_account = |name| doc.get("accounts")?.get(name)?.get("color_scheme");
    match account {
        Some(name) => of_account(name).is_none(),
        None => !doc.contains_key("color_scheme"),
    }
}

pub fn read_at(path: &Path, account: Option<&str>) -> (AppearanceSettings, SettingsFileState) {
    let mut state = SettingsFileState {
        path: Some(path.to_owned()),
        ..Default::default()
    };
    state.read_only = is_read_only(path);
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
            "color_scheme" | "theme" | "font" | "zoom" => {
                apply_item(key, item, &mut settings, &mut invalid_keys);
            }
            other => {
                log::warn!("settings.toml: ignoring unknown key '{other}'");
            }
        }
    }

    if let Some(account_id) = account
        && let Some(item) = doc.get("accounts")
        && (item.as_table_like().and_then(|it| it.get(account_id)))
            .map_or(!item.is_table_like(), |it| !it.is_table_like())
    {
        invalid_keys.push("accounts".to_owned());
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
            let Some(choice) = item.as_str().and_then(parse_theme_toml) else {
                invalid_keys.push(key.to_owned());
                return;
            };
            settings.theme = choice;
        }
        "font" => {
            let Some(raw) = item.as_str().and_then(FontChoice::from_key) else {
                invalid_keys.push(key.to_owned());
                return;
            };
            settings.font = raw;
        }
        "zoom" => match item.as_integer() {
            Some(percent) if ZOOM_PERCENT.contains(&percent) => {
                settings.zoom = nearest_zoom_step(percent as f32 / 100.);
            }
            _ => invalid_keys.push(key.to_owned()),
        },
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
    let mut has_place = true;
    update_document(path, |doc| match key {
        SettingKey::ColorScheme => has_place = set_color_scheme(doc, account, settings),
        _ => set_top_level_key(doc, key, settings),
    })?;
    has_place
        .then_some(())
        .ok_or_else(|| SaveError::InvalidToml("`accounts` is no table".to_owned()))
}

fn set_top_level_key(doc: &mut DocumentMut, key: SettingKey, settings: &AppearanceSettings) {
    let defaults = AppearanceSettings::default();
    let (new, is_default) = match key {
        SettingKey::ColorScheme => {
            let id = scheme_id(settings);
            (Value::from(id), id == scheme_id(&defaults))
        }
        SettingKey::Theme => (
            Value::from(theme_toml_key(settings.theme)),
            settings.theme == defaults.theme,
        ),
        SettingKey::Font => (
            Value::from(settings.font.key()),
            settings.font == defaults.font,
        ),
        SettingKey::Zoom => (
            Value::from(zoom_percent(settings.zoom)),
            zoom_percent(settings.zoom) == zoom_percent(defaults.zoom),
        ),
    };
    let table = doc.as_table_mut();
    if !is_default || table.contains_key(key.name()) {
        put(table, key.name(), new);
    }
}

fn scheme_id(settings: &AppearanceSettings) -> &'static str {
    settings.pending_scheme.unwrap_or(settings.color_scheme.id)
}

/// Changes a value in place. `insert` and `remove` of the table would drop the comments above and
/// beside it.
fn put(table: &mut dyn TableLike, key: &str, mut new: Value) {
    match table.get_mut(key) {
        Some(Item::Value(old)) => {
            *new.decor_mut() = old.decor().clone();
            *old = new;
        }
        _ => {
            table.insert(key, Item::Value(new));
        }
    }
}

/// An account with a name keeps its colours in a table of its own, also the default ones: the
/// values at the top belong to the account without a name.
/// `false` when something else has the name of that table.
fn set_color_scheme(
    doc: &mut DocumentMut,
    account: Option<&str>,
    settings: &AppearanceSettings,
) -> bool {
    let Some(account) = account else {
        set_top_level_key(doc, SettingKey::ColorScheme, settings);
        return true;
    };
    let mut accounts = Table::new();
    accounts.set_implicit(true);
    let accounts = doc.entry("accounts").or_insert(Item::Table(accounts));
    let Some(accounts) = accounts.as_table_like_mut() else {
        return false;
    };
    let table = accounts.entry(account).or_insert(Item::Table(Table::new()));
    let Some(table) = table.as_table_like_mut() else {
        return false;
    };
    put(
        table,
        SettingKey::ColorScheme.name(),
        scheme_id(settings).into(),
    );
    true
}

/// What tells one state of the file from another.
#[derive(PartialEq, Eq)]
pub struct Look {
    /// `None` when it cannot be read.
    pub text: Option<Vec<u8>>,
    read_only: bool,
}

/// `None` while there is no file.
pub fn look(path: &Path) -> Option<Look> {
    path.exists().then(|| Look {
        text: fs::read(path).ok(),
        read_only: is_read_only(path),
    })
}

fn is_read_only(path: &Path) -> bool {
    fs::metadata(path).is_ok_and(|meta| meta.permissions().readonly())
}

/// The file behind all links, also when it does not exist yet.
fn resolve_target(path: &Path) -> PathBuf {
    let mut target = path.to_path_buf();
    for _ in 0..MOST_LINKS {
        if let Ok(resolved) = fs::canonicalize(&target) {
            return resolved;
        }
        let Ok(next) = fs::read_link(&target) else {
            return target;
        };
        // An absolute one replaces the folder.
        target = target.parent().unwrap_or(Path::new("")).join(next);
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
    let mut rendered = doc.to_string();
    // The parser turns the line ends of Windows into plain ones.
    if existing.contains("\r\n") {
        rendered = rendered.replace("\r\n", "\n").replace('\n', "\r\n");
    }
    if rendered == existing {
        return Ok(());
    }
    write_atomic_or_in_place(&target, rendered.as_bytes())
}

fn write_atomic_or_in_place(target: &Path, bytes: &[u8]) -> Result<(), SaveError> {
    if is_read_only(target) {
        return Err(SaveError::ReadOnly);
    }
    if let Some(parent) = target.parent() {
        let dir = if parent.as_os_str().is_empty() {
            Path::new(".")
        } else {
            parent
        };
        let file_name = target
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("settings.toml");
        static TMP_COUNTER: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let seq = TMP_COUNTER.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let tmp = dir.join(format!(".{file_name}.tmp.{}.{seq}", std::process::id()));
        if let Ok(mut file) = OpenOptions::new().write(true).create_new(true).open(&tmp) {
            let same_rights = fs::metadata(target).map_or(true, |meta| {
                fs::set_permissions(&tmp, meta.permissions()).is_ok()
            });
            if same_rights
                && file.write_all(bytes).is_ok()
                && file.sync_all().is_ok()
                && fs::rename(&tmp, target).is_ok()
            {
                return Ok(());
            }
            let _ = fs::remove_file(&tmp);
            return Err(SaveError::ReadOnly);
        }
    }
    let mut file = OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .open(target)
        .map_err(|_| SaveError::ReadOnly)?;
    file.write_all(bytes).map_err(|_| SaveError::ReadOnly)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    fn themed(theme: ThemeChoice) -> AppearanceSettings {
        AppearanceSettings {
            theme,
            ..AppearanceSettings::default()
        }
    }

    fn colored(id: &str) -> AppearanceSettings {
        AppearanceSettings {
            color_scheme: theme::scheme_by_id(id).unwrap(),
            ..AppearanceSettings::default()
        }
    }

    #[test]
    fn a_change_keeps_every_comment_and_leaves_defaults_out() {
        let dir = tempdir().unwrap();
        let path = dir.path().join("settings.toml");
        let text = "# At night\ntheme = \"dark\" # easier to read\n\n# Big screen\nzoom = 125\n";
        fs::write(&path, text).unwrap();
        let mut settings = AppearanceSettings {
            zoom: 1.1,
            ..themed(ThemeChoice::Light)
        };
        for key in [SettingKey::Theme, SettingKey::Zoom, SettingKey::Font] {
            save_setting(&path, key, &settings, None).unwrap();
        }
        let expected = text.replace("dark", "light").replace("125", "110");
        assert_eq!(fs::read_to_string(&path).unwrap(), expected);
        assert_eq!(read_at(&path, None).0, settings);

        // Back to the default: a value that is there stays with its comment.
        settings.zoom = AppearanceSettings::default().zoom;
        save_setting(&path, SettingKey::Zoom, &settings, None).unwrap();
        let expected = expected.replace("110", "100");
        assert_eq!(fs::read_to_string(&path).unwrap(), expected);
    }

    #[test]
    fn line_ends_of_windows_stay() {
        let dir = tempdir().unwrap();
        let path = dir.path().join("settings.toml");
        let text = "# At night\r\ntheme = \"dark\" # easier\r\nzoom = 125\r\n";
        fs::write(&path, text).unwrap();
        let settings = themed(ThemeChoice::Light);
        save_setting(&path, SettingKey::Theme, &settings, None).unwrap();
        let expected = text.replace("dark", "light");
        assert_eq!(fs::read_to_string(&path).unwrap(), expected);
    }

    #[test]
    fn every_zoom_step_survives_the_file() {
        for zoom in appearance::ZOOM_STEPS {
            let text = format!("zoom = {}", zoom_percent(zoom));
            assert_eq!(parse_toml(&text, None).0.zoom, zoom);
        }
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

    #[cfg(unix)]
    #[test]
    fn a_chain_of_links_to_a_missing_file_is_watched_and_kept() {
        use std::os::unix::fs::symlink;
        let dir = tempdir().unwrap();
        let dotfiles = dir.path().join("dotfiles");
        fs::create_dir(&dotfiles).unwrap();
        let (first, second) = (dir.path().join("settings.toml"), dir.path().join("linked"));
        symlink("linked", &first).unwrap();
        symlink("dotfiles/real.toml", &second).unwrap();
        assert_eq!(folders_of(&first), [dir.path(), dotfiles.as_path()]);

        let mut settings = AppearanceSettings::default();
        settings.theme = ThemeChoice::Light;
        assert!(save_setting(&first, SettingKey::Theme, &settings, None).is_ok());
        assert!(second.is_symlink() && dotfiles.join("real.toml").is_file());

        let around = dir.path().join("around");
        symlink("around", &around).unwrap();
        assert_eq!(resolve_target(&around), around);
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
        for zoom in ["1.25", "5", "9000", "\"110\""] {
            let text = format!("unknown = 1\ntheme = \"sepia\"\nfont = 3\nzoom = {zoom}\n");
            let (settings, invalid, error) = parse_toml(&text, None);
            assert!(error.is_none());
            assert_eq!(invalid, ["theme", "font", "zoom"]);
            assert_eq!(settings, AppearanceSettings::default());
        }
    }

    #[test]
    fn each_account_keeps_its_colors_in_whatever_order_they_start() {
        for order in [[None, Some("work")], [Some("work"), None]] {
            let dir = tempdir().unwrap();
            let path = dir.path().join("settings.toml");
            let stores = order.map(|account| {
                let store = Store::open_in_memory().unwrap();
                let id = if account.is_some() {
                    "teams"
                } else {
                    "rusty-teams"
                };
                appearance::save(&store, &colored(id));
                (store, account, id)
            });
            for _ in 0..2 {
                for (store, account, id) in &stores {
                    let (settings, state) = load_or_migrate_at(store, &path, *account);
                    assert_eq!(settings.color_scheme.id, *id, "{order:?} {account:?}");
                    assert!(!state.read_only);
                }
            }
        }
    }

    #[test]
    fn the_file_wins_and_a_new_account_follows_it() {
        let dir = tempdir().unwrap();
        let path = dir.path().join("settings.toml");
        let store = Store::open_in_memory().unwrap();
        appearance::save(&store, &themed(ThemeChoice::Light));
        let (settings, _) = load_or_migrate_at(&store, &path, None);
        assert_eq!(settings.theme, ThemeChoice::Light);

        let text = "theme = \"contrast\"\ncolor_scheme = \"teams\"\n";
        fs::write(&path, text).unwrap();
        let (settings, _) = load_or_migrate_at(&store, &path, None);
        assert_eq!(settings.theme, ThemeChoice::HighContrast);
        let fresh = Store::open_in_memory().unwrap();
        let (settings, _) = load_or_migrate_at(&fresh, &path, Some("work"));
        assert_eq!(settings.color_scheme.id, "teams");
        assert_eq!(fs::read_to_string(&path).unwrap(), text);
    }

    #[test]
    fn a_named_account_changes_only_its_own_colors_also_in_an_inline_table() {
        let dir = tempdir().unwrap();
        let path = dir.path().join("settings.toml");
        for (before, after) in [
            (
                "color_scheme = \"teams\"\n",
                "color_scheme = \"teams\"\n\n[accounts.work]\ncolor_scheme = \"rusty-teams\"\n",
            ),
            (
                "[accounts]\nwork = { color_scheme = \"teams\" } # office\n",
                "[accounts]\nwork = { color_scheme = \"rusty-teams\" } # office\n",
            ),
        ] {
            fs::write(&path, before).unwrap();
            let settings = colored("rusty-teams");
            save_setting(&path, SettingKey::ColorScheme, &settings, Some("work")).unwrap();
            assert_eq!(fs::read_to_string(&path).unwrap(), after);
            let (settings, _) = read_at(&path, Some("work"));
            assert_eq!(settings.color_scheme.id, "rusty-teams");
        }
    }

    #[test]
    fn a_wrong_accounts_entry_is_named_and_not_overwritten() {
        let dir = tempdir().unwrap();
        let path = dir.path().join("settings.toml");
        for text in ["accounts = 1\n", "[accounts]\nwork = \"x\"\n"] {
            fs::write(&path, text).unwrap();
            assert_eq!(read_at(&path, Some("work")).1.invalid_keys, ["accounts"]);
            assert!(read_at(&path, None).1.invalid_keys.is_empty());
            let saved = save_setting(
                &path,
                SettingKey::ColorScheme,
                &colored("teams"),
                Some("work"),
            );
            assert!(matches!(saved, Err(SaveError::InvalidToml(_))));
            assert_eq!(fs::read_to_string(&path).unwrap(), text);
        }
    }

    #[test]
    fn nothing_to_say_writes_no_file() {
        let dir = tempdir().unwrap();
        let path = dir.path().join("settings.toml");
        let store = Store::open_in_memory().unwrap();
        for _ in 0..2 {
            load_or_migrate_at(&store, &path, None);
            assert!(!path.exists());
            appearance::save(&store, &AppearanceSettings::default());
        }
    }

    #[test]
    fn a_broken_file_leaves_the_last_settings_and_is_not_touched() {
        let dir = tempdir().unwrap();
        let path = dir.path().join("settings.toml");
        fs::write(&path, "theme = [unclosed\n").unwrap();
        let store = Store::open_in_memory().unwrap();
        appearance::save(&store, &themed(ThemeChoice::Light));
        let (settings, state) = load_or_migrate_at(&store, &path, None);
        assert_eq!(settings.theme, ThemeChoice::Light);
        assert!(state.parse_error.is_some());
        assert_eq!(fs::read_to_string(&path).unwrap(), "theme = [unclosed\n");
    }

    #[cfg(unix)]
    #[test]
    fn a_read_only_file_is_told_at_once_and_taken_over_when_it_can_be_written() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempdir().unwrap();
        let path = dir.path().join("settings.toml");
        fs::write(&path, "theme = \"light\"\n").unwrap();
        let rights = |mode| fs::set_permissions(&path, fs::Permissions::from_mode(mode)).unwrap();
        rights(0o444);
        let store = Store::open_in_memory().unwrap();
        appearance::save(&store, &colored("teams"));
        let (settings, state) = load_or_migrate_at(&store, &path, Some("work"));
        assert!(state.read_only);
        assert_eq!(settings.color_scheme.id, "teams");
        rights(0o600);
        let (_, state) = load_or_migrate_at(&store, &path, Some("work"));
        assert!(!state.read_only);
        assert!(
            fs::read_to_string(&path)
                .unwrap()
                .contains("[accounts.work]")
        );
        let mode = fs::metadata(&path).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600);
    }
}
