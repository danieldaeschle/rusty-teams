//! Preferred browser for external opens (Google OAuth, links).
//!
//! The managed Chrome session for Microsoft Teams login is unchanged (ADR 0003).

#[cfg(any(target_os = "linux", target_os = "macos"))]
use std::path::PathBuf;
use std::process::Command;
use std::sync::LazyLock;

use app_base::open_link::{is_web_link, open_with_system, openable_url};
use gpui_kit::App;
use store::Store;

const META_KEY: &str = "external_browser";
const SYSTEM_VALUE: &str = "system";

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ExternalBrowser {
    System,
    Program(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BrowserChoice {
    pub id: String,
    pub label: String,
}

impl ExternalBrowser {
    pub fn id(&self) -> &str {
        match self {
            ExternalBrowser::System => SYSTEM_VALUE,
            ExternalBrowser::Program(program) => program.as_str(),
        }
    }
}

pub fn load(store: &Store) -> ExternalBrowser {
    match store.meta(META_KEY).ok().flatten().as_deref() {
        None | Some(SYSTEM_VALUE) | Some("") => ExternalBrowser::System,
        Some(program) => ExternalBrowser::Program(listed_name(program)),
    }
}

pub fn save(store: &Store, browser: &ExternalBrowser) {
    let value = match browser {
        ExternalBrowser::System => SYSTEM_VALUE,
        ExternalBrowser::Program(program) => program.as_str(),
    };
    let _ = store.set_meta(META_KEY, value);
}

pub fn open_url(cx: &mut App, store: &Store, url: &str) {
    open_url_for_browser(cx, &load(store), url);
}

/// Open `url` using a pre-loaded browser choice — useful when the store is not
/// available at the call site (e.g. from a global link handler).
pub fn open_url_for_browser(cx: &mut App, browser: &ExternalBrowser, url: &str) {
    let Some(url) = openable_url(url) else {
        open_with_system(cx, url);
        return;
    };
    // Only web URLs go to the chosen browser; other schemes (mailto:, tel:,
    // msteams:, ms-word:, etc.) must stay with the system so they open the
    // right native handler.
    if !is_web_link(&url) {
        open_with_system(cx, &url);
        return;
    }
    let url = &crate::documents::browser_page(&url);
    match browser {
        ExternalBrowser::System => open_with_system(cx, url),
        ExternalBrowser::Program(program) => {
            let known = available_choices()
                .iter()
                .any(|choice| choice.id == *program);
            if !known || launch_program(program, url).is_err() {
                open_with_system(cx, url);
            }
        }
    }
}

fn launch_program(program: &str, url: &str) -> std::io::Result<()> {
    #[cfg(target_os = "macos")]
    {
        if looks_like_app_name(program) {
            Command::new("open").args(["-a", program, url]).spawn()?;
            return Ok(());
        }
    }
    let mut command = Command::new(program);
    command.arg(url);
    #[cfg(target_os = "linux")]
    app_base::linux_gpu::keep_from(&mut command);
    #[cfg(target_os = "linux")]
    app_base::linux_fonts::keep_from(&mut command);
    command.spawn()?;
    Ok(())
}

#[cfg(target_os = "macos")]
fn looks_like_app_name(program: &str) -> bool {
    !program.contains('/') && program.chars().any(|c| c.is_uppercase() || c == ' ')
}

static CHOICES: LazyLock<Vec<BrowserChoice>> = LazyLock::new(discover_choices);

pub fn available_choices() -> &'static [BrowserChoice] {
    &CHOICES
}

fn discover_choices() -> Vec<BrowserChoice> {
    let mut choices = vec![BrowserChoice {
        id: SYSTEM_VALUE.to_owned(),
        label: SYSTEM_VALUE.to_owned(),
    }];
    for (id, label) in discover_browsers() {
        if choices.iter().any(|choice| choice.id == id) {
            continue;
        }
        choices.push(BrowserChoice { id, label });
    }
    choices
}

pub fn is_system_id(id: &str) -> bool {
    id == SYSTEM_VALUE
}

/// The names of one browser follow each other: distributions install it under one or more of them.
#[cfg(any(target_os = "linux", test))]
const LINUX_BROWSERS: [(&str, &str); 20] = [
    ("google-chrome", "Google Chrome"),
    ("google-chrome-stable", "Google Chrome"),
    ("google-chrome-beta", "Google Chrome Beta"),
    ("chromium", "Chromium"),
    ("chromium-browser", "Chromium"),
    ("firefox", "Firefox"),
    ("firefox-esr", "Firefox"),
    ("librewolf", "LibreWolf"),
    ("zen-browser", "Zen Browser"),
    ("brave-browser", "Brave"),
    ("brave-browser-stable", "Brave"),
    ("brave", "Brave"),
    ("microsoft-edge", "Microsoft Edge"),
    ("microsoft-edge-stable", "Microsoft Edge"),
    ("microsoft-edge-beta", "Microsoft Edge Beta"),
    ("microsoft-edge-dev", "Microsoft Edge Dev"),
    ("vivaldi", "Vivaldi"),
    ("vivaldi-stable", "Vivaldi"),
    ("opera", "Opera"),
    ("opera-stable", "Opera"),
];

#[cfg(any(target_os = "linux", test))]
fn first_of_each(
    browsers: &[(&str, &str)],
    is_installed: impl Fn(&str) -> bool,
) -> Vec<(String, String)> {
    let mut found: Vec<(String, String)> = Vec::new();
    for (name, label) in browsers {
        if found.iter().all(|(_, known)| known != label) && is_installed(name) {
            found.push(((*name).to_owned(), (*label).to_owned()));
        }
    }
    found
}

#[cfg(target_os = "linux")]
fn linux_label(program: &str) -> Option<&'static str> {
    let listed = LINUX_BROWSERS.iter().find(|(name, _)| *name == program);
    listed.map(|(_, label)| *label)
}

/// The name people know a browser program by: "Firefox" for `firefox`.
pub fn program_label(program: &str) -> String {
    #[cfg(target_os = "linux")]
    if let Some(label) = linux_label(program) {
        return label.to_owned();
    }
    program.to_owned()
}

/// The listed name of a browser that was chosen under another one of its names.
fn listed_name(program: &str) -> String {
    #[cfg(target_os = "linux")]
    if let Some(label) = linux_label(program)
        && let Some(choice) = (available_choices().iter()).find(|choice| choice.label == label)
    {
        return choice.id.clone();
    }
    program.to_owned()
}

fn discover_browsers() -> Vec<(String, String)> {
    #[cfg(target_os = "linux")]
    {
        return first_of_each(&LINUX_BROWSERS, |name| which(name).is_some());
    }
    #[cfg(target_os = "macos")]
    {
        let mut found = Vec::new();
        const APPS: [(&str, &str); 10] = [
            ("Google Chrome", "Google Chrome"),
            ("Chromium", "Chromium"),
            ("Firefox", "Firefox"),
            ("Safari", "Safari"),
            ("Arc", "Arc"),
            ("Brave Browser", "Brave"),
            ("Brave Origin", "Brave Origin"),
            ("Microsoft Edge", "Microsoft Edge"),
            ("Orion", "Orion"),
            ("Vivaldi", "Vivaldi"),
        ];
        let mut roots = vec![PathBuf::from("/Applications")];
        if let Some(home) = dirs_home() {
            roots.push(home.join("Applications"));
        }
        for (app, label) in APPS {
            if roots
                .iter()
                .any(|root| root.join(format!("{app}.app")).is_dir())
            {
                found.push((app.to_owned(), label.to_owned()));
            }
        }
        return found;
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    {
        Vec::new()
    }
}

#[cfg(target_os = "linux")]
fn which(name: &str) -> Option<PathBuf> {
    let path = std::env::var_os("PATH")?;
    for dir in std::env::split_paths(&path) {
        let candidate = dir.join(name);
        if is_executable(&candidate) {
            return Some(candidate);
        }
    }
    None
}

#[cfg(target_os = "linux")]
fn is_executable(path: &std::path::Path) -> bool {
    path.is_file()
}

#[cfg(target_os = "macos")]
fn dirs_home() -> Option<PathBuf> {
    std::env::var_os("HOME").map(PathBuf::from)
}

#[cfg(test)]
mod tests {
    use super::{ExternalBrowser, LINUX_BROWSERS, SYSTEM_VALUE, first_of_each, load, save};
    use store::Store;

    #[test]
    fn a_browser_with_two_names_is_listed_once() {
        let installed = [
            "google-chrome",
            "google-chrome-stable",
            "microsoft-edge-stable",
            "microsoft-edge-dev",
        ];
        let found = first_of_each(&LINUX_BROWSERS, |name| installed.contains(&name));
        let found: Vec<(&str, &str)> = (found.iter())
            .map(|(name, label)| (name.as_str(), label.as_str()))
            .collect();
        assert_eq!(
            found,
            [
                ("google-chrome", "Google Chrome"),
                ("microsoft-edge-stable", "Microsoft Edge"),
                ("microsoft-edge-dev", "Microsoft Edge Dev"),
            ]
        );
    }

    #[test]
    fn defaults_to_system_and_round_trips() {
        let store = Store::open_in_memory().unwrap();
        assert_eq!(load(&store), ExternalBrowser::System);
        save(&store, &ExternalBrowser::Program("firefox".into()));
        assert_eq!(load(&store), ExternalBrowser::Program("firefox".into()));
        save(&store, &ExternalBrowser::System);
        assert_eq!(load(&store), ExternalBrowser::System);
        assert_eq!(ExternalBrowser::System.id(), SYSTEM_VALUE);
    }
}
