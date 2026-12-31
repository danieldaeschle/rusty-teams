//! The theme of an Omarchy desktop, read where Omarchy keeps it and mapped onto our roles.
//!
//! Omarchy writes the applied theme to `~/.local/state/omarchy/current/theme/colors.toml` (its
//! scripts use `$HOME`, not `$XDG_STATE_HOME`). It is read in place and never copied, so a theme
//! switch shows up in the running app. Omarchy switches by replacing the `theme` folder, so the
//! `current` folder is watched as well as `theme`. Nothing here runs unless that file exists, and
//! the module is Linux only.

use std::path::{Path, PathBuf};

use super::custom::{ThemeSource, ThemeSpec, is_dark, parse_flat, parse_hex};

const ID: &str = "omarchy";
const NAME: &str = "Omarchy";

fn current_dir() -> Option<PathBuf> {
    if !cfg!(target_os = "linux") {
        return None;
    }
    let home = directories::BaseDirs::new()?.home_dir().to_owned();
    Some(home.join(".local/state/omarchy/current"))
}

/// Whether `id` is the id of the entry this module provides.
pub fn owns_id(id: &str) -> bool {
    id == ID
}

/// The "Omarchy" theme, when Omarchy's applied theme exists.
pub fn read() -> Option<ThemeSource> {
    read_from(&current_dir()?)
}

fn read_from(current: &Path) -> Option<ThemeSource> {
    let text = std::fs::read_to_string(current.join("theme").join("colors.toml")).ok()?;
    Some(ThemeSource {
        id: ID.to_owned(),
        name: NAME.to_owned(),
        theme: map(&text)?,
    })
}

/// The folders that change when the Omarchy theme does.
pub fn watch_targets() -> Vec<PathBuf> {
    current_dir()
        .map(|dir| targets_in(&dir))
        .unwrap_or_default()
}

/// `current` and its `theme` folder, so a switch (which replaces `theme`) and an edit of the
/// file are both seen; the closest existing parent while Omarchy has not been set up yet.
fn targets_in(current: &Path) -> Vec<PathBuf> {
    if !current.is_dir() {
        return current
            .ancestors()
            .find(|path| path.is_dir())
            .map(|path| vec![path.to_owned()])
            .unwrap_or_default();
    }
    let theme = current.join("theme");
    let mut targets = vec![current.to_owned()];
    if theme.is_dir() {
        targets.push(theme);
    }
    targets
}

/// Omarchy's keys onto ours: `accent` (or `blue`) is the accent, `red`, `green` and `yellow` are
/// danger, success and warning. `mode` is read when present, else guessed from the background.
fn map(text: &str) -> Option<ThemeSpec> {
    let values = parse_flat(text);
    let color = |key: &str| values.get(key).and_then(|value| parse_hex(value));
    let background = color("background")?;
    let foreground = color("foreground")?;
    let dark = match values
        .get("mode")
        .map(|mode| mode.trim().to_ascii_lowercase())
    {
        Some(mode) if mode == "light" => false,
        Some(mode) if mode == "dark" => true,
        _ => is_dark(background),
    };
    Some(ThemeSpec {
        dark,
        background,
        foreground,
        accent: color("accent").or_else(|| color("blue")),
        danger: color("red"),
        success: color("green"),
        warning: color("yellow"),
        read_tick: color("read_tick"),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const ONE_DARK: &str = r##"
mode = "dark"
accent = "#61afef"
selection = "#3e4451"
background = "#282c34"
foreground = "#abb2bf"
red = "#e06c75"
yellow = "#e5c07b"
green = "#98c379"
blue = "#61afef"
hyprland_active_border = "rgba(61afefff) rgba(56b6c2ff) 90deg"
"##;

    #[test]
    fn omarchy_keys_land_on_our_roles() {
        let spec = map(ONE_DARK).unwrap();
        assert!(spec.dark);
        assert_eq!((spec.background, spec.foreground), (0x282c34, 0xabb2bf));
        assert_eq!(spec.accent, Some(0x61afef));
        assert_eq!(
            (spec.danger, spec.success, spec.warning),
            (Some(0xe06c75), Some(0x98c379), Some(0xe5c07b))
        );
    }

    #[test]
    fn blue_is_the_accent_when_there_is_none_and_mode_is_guessed() {
        let spec =
            map("background = \"#fafafa\"\nforeground = \"#222222\"\nblue = \"#112233\"").unwrap();
        assert_eq!(spec.accent, Some(0x112233));
        assert!(!spec.dark);
        assert!(map("foreground = \"#222222\"").is_none());
    }

    #[test]
    fn omarchy_is_called_omarchy_whatever_the_applied_theme() {
        let dir = tempfile::tempdir().unwrap();
        let current = dir.path().join("omarchy").join("current");
        assert!(read_from(&current).is_none());
        // Not set up yet: watch the closest folder that exists.
        assert_eq!(targets_in(&current), vec![dir.path().to_owned()]);
        std::fs::create_dir_all(current.join("theme")).unwrap();
        std::fs::write(current.join("theme").join("colors.toml"), ONE_DARK).unwrap();
        std::fs::write(current.join("theme.name"), "one-dark-pro\n").unwrap();
        let source = read_from(&current).unwrap();
        assert_eq!(
            (source.id.as_str(), source.name.as_str()),
            ("omarchy", "Omarchy")
        );
        assert_eq!(
            targets_in(&current),
            vec![current.clone(), current.join("theme")]
        );
        // A switch replaces the theme folder.
        std::fs::remove_dir_all(current.join("theme")).unwrap();
        assert!(read_from(&current).is_none());
        assert_eq!(targets_in(&current), vec![current.clone()]);
        assert!(owns_id("omarchy") && !owns_id("custom-omarchy"));
    }
}
