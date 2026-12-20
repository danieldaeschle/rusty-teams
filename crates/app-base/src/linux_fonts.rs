//! Hide a system Noto Color Emoji face before GPUI loads fonts.
//!
//! Cosmic Text on Linux falls back to the family "Noto Color Emoji", and
//! fontdb returns the first face of that name. A COLRv1-only face draws
//! blank. The app bundles a CBDT build of the same name and loads it with
//! `add_fonts`. fontdb only honors `<dir>` entries from `FONTCONFIG_FILE`,
//! so this module rewrites those directories and leaves the system color
//! emoji file out. An existing `FONTCONFIG_FILE` is left alone.
//!
//! The directories are the `<dir>` entries of the system fontconfig, read the
//! way fontdb reads them when `FONTCONFIG_FILE` is unset, plus the XDG font
//! directories. Distributions such as NixOS keep every system font outside
//! `$XDG_DATA_DIRS/fonts` and name those directories only in `/etc/fonts`.
//!
//! This `FONTCONFIG_FILE` is for the app process only. Programs it starts
//! must not inherit the app-generated `fontconfig-emoji` conf: the dirs-only
//! file has none of the system's aliases, so a file manager or Chrome draws
//! with whatever face comes first. [`keep_from`], `browser::launch` and
//! GPUI's `GraphicalEnvironment::apply_to` strip that path on spawn. A
//! user-provided `FONTCONFIG_FILE` is left alone for the app and its children.

use std::collections::HashSet;
use std::ffi::OsStr;
use std::fs;
use std::path::{Path, PathBuf};

use fontconfig_parser::FontConfig;

const FONT_EXTENSIONS: &[&str] = &["ttf", "ttc", "otf", "otc"];
const OWN_DIR: &str = "fontconfig-emoji";
// The browser, agent runner and vendored GPUI use this exact value when spawning children.
const OWN_FILE_ENV: &str = "RUSTY_TEAMS_FONTCONFIG_FILE";

/// A system color-emoji file that would win the "Noto Color Emoji" lookup.
pub fn is_system_color_emoji_file(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    let stem = lower
        .rsplit_once('.')
        .map(|(stem, _)| stem)
        .unwrap_or(lower.as_str());
    stem == "notocoloremoji"
        || stem.starts_with("notocoloremoji-")
        || (stem.contains("noto") && stem.contains("colrv1"))
}

/// Point `FONTCONFIG_FILE` at a font list that omits the system color emoji face.
pub fn hide_system_color_emoji() {
    if std::env::var_os("FONTCONFIG_FILE").is_some() {
        log::info!("FONTCONFIG_FILE is already set, leaving the system emoji font alone");
        return;
    }
    let Some(cache) = store::account::process().dirs() else {
        return;
    };
    let staging = cache.cache_dir().join(OWN_DIR);
    let _ = fs::remove_dir_all(&staging);
    if fs::create_dir_all(&staging).is_err() {
        return;
    }
    let dirs: Vec<PathBuf> = font_roots(&system_fontconfig())
        .into_iter()
        .enumerate()
        .filter_map(|(index, root)| publish_root(&root, &staging, index))
        .collect();
    if dirs.is_empty() {
        return;
    }
    let config = staging.join("fonts.conf");
    if write_config(&config, &dirs).is_err() {
        return;
    }
    unsafe {
        std::env::set_var("FONTCONFIG_FILE", &config);
        std::env::set_var(OWN_FILE_ENV, &config);
    }
    log::info!("emoji fontconfig {}", config.display());
}

/// Takes the app's own font list out of a program it starts. A value the user set stays.
pub fn keep_from(command: &mut std::process::Command) {
    if is_own(
        std::env::var_os("FONTCONFIG_FILE").as_deref(),
        std::env::var_os(OWN_FILE_ENV).as_deref(),
    ) {
        command.env_remove("FONTCONFIG_FILE");
    }
    command.env_remove(OWN_FILE_ENV);
}

fn is_own(value: Option<&OsStr>, installed: Option<&OsStr>) -> bool {
    installed.is_some() && value == installed
}

/// The system fontconfig as fontdb loads it without `FONTCONFIG_FILE`
/// (`load_fontconfig` in fontdb 0.23: re-check it when fontdb moves).
fn system_fontconfig() -> FontConfig {
    let mut fontconfig = FontConfig::default();
    let config_home = std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|home| PathBuf::from(home).join(".config")));
    let read_global = match config_home {
        Some(config_home) => fontconfig
            .merge_config(&config_home.join("fontconfig/fonts.conf"))
            .is_err(),
        None => true,
    };
    if read_global {
        let _ = fontconfig.merge_config(Path::new("/etc/fonts/local.conf"));
    }
    let _ = fontconfig.merge_config(Path::new("/etc/fonts/fonts.conf"));
    fontconfig
}

fn font_roots(fontconfig: &FontConfig) -> Vec<PathBuf> {
    let mut roots: Vec<PathBuf> = fontconfig.dirs.iter().map(|dir| dir.path.clone()).collect();
    let data_dirs =
        std::env::var("XDG_DATA_DIRS").unwrap_or_else(|_| "/usr/local/share:/usr/share".to_owned());
    for dir in data_dirs.split(':').filter(|dir| !dir.is_empty()) {
        roots.push(PathBuf::from(dir).join("fonts"));
    }
    if let Ok(xdg) = std::env::var("XDG_DATA_HOME") {
        roots.push(PathBuf::from(xdg).join("fonts"));
    } else if let Ok(home) = std::env::var("HOME") {
        roots.push(PathBuf::from(home).join(".local/share/fonts"));
    }
    if let Ok(home) = std::env::var("HOME") {
        roots.push(PathBuf::from(home).join(".fonts"));
    }
    roots.retain(|path| path.is_dir());
    roots.sort();
    roots.dedup();
    roots
}

/// Use `root` as-is when it has no color emoji file. Otherwise mirror it and skip that file.
pub(crate) fn publish_root(root: &Path, staging: &Path, index: usize) -> Option<PathBuf> {
    if !contains_emoji(root) {
        return Some(root.to_path_buf());
    }
    let dest = staging.join(format!("root-{index}"));
    let mut seen = HashSet::new();
    mirror(root, &dest, &mut seen).then_some(dest)
}

fn contains_emoji(dir: &Path) -> bool {
    fn walk(dir: &Path, seen: &mut HashSet<PathBuf>) -> bool {
        let canon = fs::canonicalize(dir).unwrap_or_else(|_| dir.to_path_buf());
        if !seen.insert(canon) {
            return false;
        }
        let Ok(entries) = fs::read_dir(dir) else {
            return false;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            let Ok(meta) = fs::metadata(&path) else {
                continue;
            };
            if meta.is_dir() {
                if walk(&path, seen) {
                    return true;
                }
            } else if is_system_color_emoji_file(&entry.file_name().to_string_lossy()) {
                return true;
            }
        }
        false
    }
    walk(dir, &mut HashSet::new())
}

fn mirror(src: &Path, dest: &Path, seen: &mut HashSet<PathBuf>) -> bool {
    let canon = fs::canonicalize(src).unwrap_or_else(|_| src.to_path_buf());
    if !seen.insert(canon) {
        return false;
    }
    let Ok(entries) = fs::read_dir(src) else {
        return false;
    };
    let mut wrote = false;
    for entry in entries.flatten() {
        let path = entry.path();
        let name = entry.file_name();
        let Ok(meta) = fs::metadata(&path) else {
            continue;
        };
        if meta.is_dir() {
            if contains_emoji(&path) {
                let child = dest.join(&name);
                let _ = fs::create_dir_all(&child);
                wrote |= mirror(&path, &child, seen);
            } else {
                let _ = fs::create_dir_all(dest);
                wrote |= symlink_to(&path, &dest.join(&name)).is_ok();
            }
        } else if is_font_file(&name.to_string_lossy())
            && !is_system_color_emoji_file(&name.to_string_lossy())
        {
            let _ = fs::create_dir_all(dest);
            wrote |= symlink_to(&path, &dest.join(&name)).is_ok();
        }
    }
    wrote
}

fn is_font_file(name: &str) -> bool {
    name.rsplit_once('.').is_some_and(|(_, extension)| {
        FONT_EXTENSIONS
            .iter()
            .any(|known| extension.eq_ignore_ascii_case(known))
    })
}

fn symlink_to(target: &Path, link: &Path) -> std::io::Result<()> {
    let target = fs::canonicalize(target).unwrap_or_else(|_| target.to_path_buf());
    std::os::unix::fs::symlink(target, link)
}

fn write_config(path: &Path, dirs: &[PathBuf]) -> std::io::Result<()> {
    let mut body = String::from("<?xml version=\"1.0\"?>\n<fontconfig>\n");
    for dir in dirs {
        body.push_str("  <dir>");
        body.push_str(&xml_escape(&dir.to_string_lossy()));
        body.push_str("</dir>\n");
    }
    body.push_str("</fontconfig>\n");
    fs::write(path, body)
}

fn xml_escape(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn color_emoji_file_names() {
        assert!(is_system_color_emoji_file("NotoColorEmoji.ttf"));
        assert!(is_system_color_emoji_file("Noto-COLRv1.ttf"));
        assert!(is_system_color_emoji_file("NotoColorEmoji-emojicompat.ttf"));
        assert!(!is_system_color_emoji_file("NotoSans-Regular.ttf"));
        assert!(!is_system_color_emoji_file("NotoEmoji-Regular.ttf"));
    }

    #[test]
    fn only_the_apps_own_font_list_is_taken_from_programs_it_starts() {
        let installed = Some(OsStr::new(
            "/home/a/.cache/rustyteams/fontconfig-emoji/fonts.conf",
        ));
        assert!(is_own(installed, installed));
        assert!(!is_own(installed, None));
        assert!(!is_own(
            Some(OsStr::new("/home/a/.config/fontconfig-emoji/fonts.conf")),
            installed,
        ));
    }

    #[test]
    fn publish_root_drops_the_color_emoji_file_and_keeps_the_rest() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("fonts");
        let noto = root.join("noto");
        let other = root.join("liberation");
        fs::create_dir_all(&noto).unwrap();
        fs::create_dir_all(&other).unwrap();
        fs::write(noto.join("NotoColorEmoji.ttf"), b"emoji").unwrap();
        fs::write(noto.join("NotoSans-Regular.ttf"), b"sans").unwrap();
        fs::write(other.join("LiberationSans.ttf"), b"serif").unwrap();
        let staging = temp.path().join("staging");
        fs::create_dir_all(&staging).unwrap();
        let published = publish_root(&root, &staging, 0).unwrap();
        assert!(published.starts_with(&staging));
        assert!(!published.join("noto/NotoColorEmoji.ttf").exists());
        assert_eq!(
            fs::read(published.join("noto/NotoSans-Regular.ttf")).unwrap(),
            b"sans"
        );
        assert_eq!(
            fs::read(published.join("liberation/LiberationSans.ttf")).unwrap(),
            b"serif"
        );
    }

    #[test]
    fn font_roots_include_a_dir_named_only_by_fontconfig() {
        let temp = tempfile::tempdir().unwrap();
        let fonts = temp.path().join("store-fonts");
        fs::create_dir_all(&fonts).unwrap();
        let config = temp.path().join("fonts.conf");
        fs::write(
            &config,
            format!("<fontconfig><dir>{}</dir></fontconfig>", fonts.display()),
        )
        .unwrap();
        let mut fontconfig = FontConfig::default();
        fontconfig.merge_config(&config).unwrap();
        assert!(font_roots(&fontconfig).contains(&fonts));
    }

    #[test]
    fn publish_root_keeps_a_tree_without_a_color_emoji_file() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("fonts");
        fs::create_dir_all(&root).unwrap();
        fs::write(root.join("DejaVuSans.ttf"), b"dejavu").unwrap();
        let published = publish_root(&root, &temp.path().join("staging"), 0).unwrap();
        assert_eq!(published, root);
    }
}
