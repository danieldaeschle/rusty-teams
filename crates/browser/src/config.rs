use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use std::sync::atomic::{AtomicU16, Ordering};

use crate::error::BrowserError;

pub const PROFILE_NAME: &str = "rusty-teams-chrome";
pub const FIREFOX_PROFILE_NAME: &str = "rusty-teams-firefox";
pub const DEFAULT_PORT: u16 = 9222;
/// Brings back the loopback debugging port of a Chromium sign-in browser for developer tools:
/// `1` for [`DEFAULT_PORT`], or a port number.
pub const DEBUG_PORT_ENV: &str = "TEAMS_DEBUG_PORT";
const CHROME_RELATIVE: &str = r"Google\Chrome\Application\chrome.exe";
const WINDOWS_VARIABLES: [&str; 4] = ["LOCALAPPDATA", "PROGRAMFILES", "PROGRAMFILES(X86)", "TEMP"];
pub(crate) const LINUX_CHROME_NAMES: &[&str] = &[
    "google-chrome",
    "google-chrome-stable",
    "chromium",
    "chromium-browser",
    "chrome",
    "microsoft-edge",
    "microsoft-edge-stable",
    "microsoft-edge-beta",
    "microsoft-edge-dev",
    "brave",
    "brave-browser",
    "brave-browser-stable",
    "brave-browser-beta",
    "brave-browser-nightly",
    "brave-origin",
    "brave-origin-stable",
    "helium",
    "helium-browser",
    "vivaldi",
    "vivaldi-stable",
    "vivaldi-snapshot",
];
const MACOS_CHROME_NAMES: [&str; 3] = ["google-chrome", "chromium", "chrome"];
/// Chromium-based browsers in order of preference; each one gets its own profile, so the user's
/// everyday browser stays untouched.
pub(crate) const MACOS_CHROME_APP_PATHS: [&str; 7] = [
    "Google Chrome.app/Contents/MacOS/Google Chrome",
    "Chromium.app/Contents/MacOS/Chromium",
    "Microsoft Edge.app/Contents/MacOS/Microsoft Edge",
    "Brave Browser.app/Contents/MacOS/Brave Browser",
    "Brave Origin.app/Contents/MacOS/Brave Origin",
    "Helium.app/Contents/MacOS/Helium",
    "Vivaldi.app/Contents/MacOS/Vivaldi",
];
/// Firefox-based browsers, tried only when no Chromium browser is installed.
pub(crate) const MACOS_FIREFOX_APP_PATHS: [&str; 5] = [
    "Firefox.app/Contents/MacOS/firefox",
    // Zen ships as "Zen Browser.app" on macOS; older builds used "Zen.app".
    "Zen Browser.app/Contents/MacOS/zen",
    "Zen.app/Contents/MacOS/zen",
    "LibreWolf.app/Contents/MacOS/librewolf",
    "Floorp.app/Contents/MacOS/floorp",
];
pub(crate) const LINUX_FIREFOX_NAMES: [&str; 5] =
    ["firefox", "zen-browser", "zen", "librewolf", "floorp"];
/// Flathub browsers by app ID. Their export in `exports/bin` is a script that runs
/// `flatpak run <app ID> "$@"`, so outside the app's own Flatpak it starts like any other
/// browser executable.
pub(crate) const FLATPAK_BROWSERS: [(&str, Engine); 9] = [
    ("org.chromium.Chromium", Engine::Chromium),
    ("com.google.Chrome", Engine::Chromium),
    ("com.brave.Browser", Engine::Chromium),
    ("com.microsoft.Edge", Engine::Chromium),
    ("com.vivaldi.Vivaldi", Engine::Chromium),
    ("org.mozilla.firefox", Engine::Firefox),
    ("io.gitlab.librewolf-community", Engine::Firefox),
    ("app.zen_browser.zen", Engine::Firefox),
    ("one.ablaze.floorp", Engine::Firefox),
];
const FLATPAK_EXPORTS: &str = "flatpak/exports/bin";
const SYSTEM_FLATPAK_EXPORTS: &str = "/var/lib/flatpak/exports/bin";

/// Folders with Flatpak exports: the user installation in the host's `data_dir`
/// (`$XDG_DATA_HOME`), then the system one.
pub(crate) fn flatpak_export_dirs(data_dir: Option<&Path>) -> Vec<PathBuf> {
    data_dir
        .map(|data| data.join(FLATPAK_EXPORTS))
        .into_iter()
        .chain(std::iter::once(PathBuf::from(SYSTEM_FLATPAK_EXPORTS)))
        .collect()
}

/// Whether `path` sits in a directory shaped like a Flatpak export folder.
pub(crate) fn looks_like_flatpak_export(path: &Path) -> bool {
    path.parent()
        .is_some_and(|parent| parent.ends_with(FLATPAK_EXPORTS))
}

/// The app ID and engine of a Flatpak browser export such as
/// `/var/lib/flatpak/exports/bin/org.mozilla.firefox`.
pub(crate) fn flatpak_browser(path: &Path) -> Option<(&'static str, Engine)> {
    if !looks_like_flatpak_export(path) {
        return None;
    }
    let name = path.file_name()?.to_str()?;
    FLATPAK_BROWSERS.iter().find(|(id, _)| *id == name).copied()
}

/// NOTE: https://docs.flatpak.org/en/latest/conventions.html#xdg-base-directories: a Flatpak
/// always keeps `~/.var/app/<app ID>`, while Flathub's Firefox cannot write `~/.local/share`.
fn flatpak_data_dir(home_dir: &Path, app_id: &str) -> PathBuf {
    home_dir.join(".var/app").join(app_id).join("data")
}

/// The folders a Flatpak browser keeps the app's profiles in, one per known Flathub browser,
/// whether or not it is installed.
pub fn flatpak_profile_folders(home_dir: &Path) -> Vec<PathBuf> {
    FLATPAK_BROWSERS
        .iter()
        .map(|(app_id, _)| flatpak_data_dir(home_dir, app_id))
        .collect()
}

/// Snap names of Firefox-family browsers. A confined snap sees non-hidden files under `$HOME`
/// and nothing of `~/.local/share`, so the session profile lives in the snap's own `common`
/// folder, which is not hidden.
const SNAP_FIREFOX_NAMES: [&str; 5] = ["firefox", "zen", "zen-browser", "librewolf", "floorp"];
const SNAP_WRAPPER_LIMIT: u64 = 4096;

/// NOTE: the snap `home` interface hides dotted folders. Firefox then cannot create the
/// profile lock and reports that it is already running (#514).
fn snap_data_dir(home_dir: &Path, snap_name: &str) -> PathBuf {
    home_dir.join("snap").join(snap_name).join("common")
}

/// The folders a snap Firefox-family browser keeps the app's profiles in. Known names are
/// always listed. Any other `~/snap/<name>/common` that exists is listed too, so a session
/// written under a detected snap name is still removed at sign-out.
pub fn snap_profile_folders(home_dir: &Path) -> Vec<PathBuf> {
    let mut folders: Vec<PathBuf> = SNAP_FIREFOX_NAMES
        .iter()
        .map(|name| snap_data_dir(home_dir, name))
        .collect();
    let Ok(entries) = std::fs::read_dir(home_dir.join("snap")) else {
        return folders;
    };
    for entry in entries.flatten() {
        let Some(name) = entry.file_name().to_str().map(str::to_owned) else {
            continue;
        };
        if snap_name_token(&name).as_deref() != Some(name.as_str()) {
            continue;
        }
        if SNAP_FIREFOX_NAMES.contains(&name.as_str()) {
            continue;
        }
        let common = snap_data_dir(home_dir, &name);
        if common.is_dir() {
            folders.push(common);
        }
    }
    folders
}

/// The snap name of a Firefox-family browser: `/snap/bin/<name>`, a path under `/snap/<name>/`,
/// or a small wrapper that starts `/snap/bin/<name>` (Ubuntu's `/usr/bin/firefox`).
/// Each symlink hop is checked before the final target, so an intermediate `/snap/bin/firefox`
/// is not lost when the launcher binary itself is not a wrapper.
pub(crate) fn snap_browser(path: &Path) -> Option<String> {
    let mut current = path.to_path_buf();
    for _ in 0..16 {
        if let Some(name) =
            snap_name_from_path(&current).or_else(|| snap_name_from_wrapper(&current))
        {
            return Some(name);
        }
        let Some(target) = crate::host::read_link(&current) else {
            break;
        };
        current = if target.is_absolute() {
            target
        } else {
            current
                .parent()
                .unwrap_or_else(|| Path::new("/"))
                .join(target)
        };
    }
    if let Some(name) = snap_name_from_path(&current).or_else(|| snap_name_from_wrapper(&current)) {
        return Some(name);
    }
    // A tree of regular directories under /opt can still resolve into /snap/<name>/...
    let canonical = crate::host::canonicalize(path)?;
    (canonical != path)
        .then(|| snap_name_from_path(&canonical))
        .flatten()
}

fn snap_name_from_path(path: &Path) -> Option<String> {
    let text = path.to_str()?;
    if let Some(rest) = text.strip_prefix("/snap/bin/") {
        return snap_name_token(rest);
    }
    let rest = text.strip_prefix("/snap/")?;
    let name = rest.split('/').next()?;
    (name != "bin").then(|| snap_name_token(name)).flatten()
}

fn snap_name_token(text: &str) -> Option<String> {
    let name: String = text
        .chars()
        .take_while(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
        .collect();
    (!name.is_empty()).then_some(name)
}

fn snap_name_from_wrapper(path: &Path) -> Option<String> {
    let len = crate::host::file_len(path)?;
    if len > SNAP_WRAPPER_LIMIT {
        return None;
    }
    let text = crate::host::read_to_string(path)?;
    text.lines().find_map(snap_name_from_wrapper_line)
}

/// A snap launcher path counts only as a command word (first word of a clause, or after
/// `exec`), not as quoted message text such as `echo "# /snap/bin/firefox"`.
fn snap_name_from_wrapper_line(line: &str) -> Option<String> {
    let line = strip_shell_comment(line);
    if line.is_empty() {
        return None;
    }
    let mut rest = line.trim_start();
    let mut expect_command = true;
    while let Some((word, after)) = next_shell_word(rest) {
        rest = after.trim_start();
        if matches!(word, ";" | "&&" | "||") {
            expect_command = true;
            continue;
        }
        if !expect_command {
            continue;
        }
        if matches!(word, "exec" | "then" | "else" | "do" | "if" | "elif") {
            continue;
        }
        if is_shell_assignment(word) {
            continue;
        }
        let path = word.trim_matches(|c| matches!(c, '"' | '\''));
        if let Some(name) = path.strip_prefix("/snap/bin/") {
            return snap_name_token(name);
        }
        expect_command = false;
    }
    None
}

fn is_shell_assignment(word: &str) -> bool {
    let bare = word.trim_matches(|c| matches!(c, '"' | '\''));
    !bare.starts_with('/') && bare.contains('=')
}

fn next_shell_word(text: &str) -> Option<(&str, &str)> {
    let text = text.trim_start();
    if text.is_empty() {
        return None;
    }
    if text.starts_with(';') {
        return Some((&text[..1], &text[1..]));
    }
    if let Some(op) = ["&&", "||"].iter().find(|op| text.starts_with(*op)) {
        return Some((&text[..op.len()], &text[op.len()..]));
    }
    match text.chars().next() {
        Some(q) if q == '"' || q == '\'' => {
            let rest = &text[q.len_utf8()..];
            let end = rest.find(q)?;
            let word = &text[..q.len_utf8() + end + q.len_utf8()];
            Some((word, &text[word.len()..]))
        }
        _ => {
            let end = text
                .char_indices()
                .find(|(_, c)| c.is_whitespace() || *c == ';')
                .map(|(index, _)| index)
                .unwrap_or(text.len());
            Some((&text[..end], &text[end..]))
        }
    }
}

/// Drops an unquoted `#` comment; `#` inside quotes stays part of the command.
fn strip_shell_comment(line: &str) -> &str {
    let mut in_single = false;
    let mut in_double = false;
    let mut chars = line.char_indices();
    while let Some((index, ch)) = chars.next() {
        match ch {
            '\\' if in_double => {
                let _ = chars.next();
            }
            '\'' if !in_double => in_single = !in_single,
            '"' if !in_single => in_double = !in_double,
            '#' if !in_single && !in_double => return line[..index].trim(),
            _ => {}
        }
    }
    line.trim()
}

/// The protocol family of the sign-in browser: Chromium speaks CDP, Firefox WebDriver BiDi.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Engine {
    Chromium,
    Firefox,
}

impl Engine {
    /// The engine of `path` when it is one of the supported browsers, else `None`.
    pub fn classify(path: &Path) -> Option<Engine> {
        if let Some(engine) = Self::classify_executable(path) {
            return Some(engine);
        }
        let image = path.to_string_lossy();
        if crate::process::is_firefox_image(&image) {
            return Some(Engine::Firefox);
        }
        if crate::process::is_chrome_image(&image) {
            return Some(Engine::Chromium);
        }
        None
    }

    /// The engine of an executable the user picked by path. Exact executable names only:
    /// process-image prefixes such as `zen` or `chrome` also match `zenity` and `chromedriver`.
    pub fn classify_executable(path: &Path) -> Option<Engine> {
        if let Some((_, engine)) = flatpak_browser(path) {
            return Some(engine);
        }
        if let Some(name) = path.file_name().and_then(|name| name.to_str()) {
            let lower = name.to_ascii_lowercase();
            let base = lower.strip_suffix(".exe").unwrap_or(&lower);
            if LINUX_FIREFOX_NAMES.contains(&base)
                || matches!(base, "firefox-esr" | "firefox-bin" | "waterfox")
            {
                return Some(Engine::Firefox);
            }
            if LINUX_CHROME_NAMES.contains(&base)
                || matches!(
                    base,
                    "google chrome"
                        | "brave browser"
                        | "brave origin"
                        | "microsoft edge"
                        | "msedge"
                        | "vivaldi"
                )
            {
                return Some(Engine::Chromium);
            }
        }
        crate::sign_in_choice::bundle_engine(path)
    }

    pub fn of_executable(path: &Path) -> Engine {
        Engine::classify(path).unwrap_or(Engine::Chromium)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Platform {
    Wsl,
    Windows,
    Linux,
    Macos,
}

impl Platform {
    pub fn detect() -> Platform {
        if cfg!(windows) {
            return Platform::Windows;
        }
        if cfg!(target_os = "macos") {
            return Platform::Macos;
        }
        let proc_version = std::fs::read_to_string("/proc/version").ok();
        Platform::from_proc_version(proc_version.as_deref())
    }

    pub fn from_proc_version(content: Option<&str>) -> Platform {
        match content {
            Some(text) if text.to_ascii_lowercase().contains("microsoft") => Platform::Wsl,
            _ => Platform::Linux,
        }
    }

    pub fn uses_unix_paths(self) -> bool {
        matches!(self, Platform::Linux | Platform::Macos)
    }
}

#[derive(Debug, Clone)]
pub(crate) enum BrowserSearch {
    Files(Vec<PathBuf>),
    Named(Vec<String>),
    /// Absolute install paths first, then PATH names (macOS Application bundles + CLI).
    FilesThenNamed {
        files: Vec<PathBuf>,
        names: Vec<String>,
    },
}

/// The debugging port, the same one for every clone: a new number reaches all of them.
#[derive(Debug, Clone)]
pub struct Port(Arc<AtomicU16>);

impl Port {
    pub fn get(&self) -> u16 {
        self.0.load(Ordering::Acquire)
    }
}

impl From<u16> for Port {
    fn from(port: u16) -> Self {
        Port(Arc::new(AtomicU16::new(port)))
    }
}

#[derive(Debug, Clone)]
pub struct Config {
    pub platform: Platform,
    pub engine: Engine,
    port: Port,
    pub profile: String,
    pub mode_file: PathBuf,
    profile_parent: String,
    mode_parent: PathBuf,
    pub(crate) search: BrowserSearch,
    /// Set by [`Config::with_debug_port`]: a Chromium browser listens on `port` instead of the
    /// private debugging pipe, for developer tools that attach to it.
    debug_port_forced: bool,
}

pub struct ConfigInputs<'a> {
    pub windows_variables: HashMap<String, String>,
    pub linux_data_dir: Option<PathBuf>,
    pub home_dir: Option<PathBuf>,
    pub to_local: &'a dyn Fn(&str) -> String,
}

/// The port [`DEBUG_PORT_ENV`] asks for: `1` (or `true`, `yes`, `on`) is [`DEFAULT_PORT`], a
/// number from 1024 on is that port; anything else, or nothing, asks for none.
pub fn requested_debug_port(value: Option<&str>) -> Option<u16> {
    let value = value?.trim();
    if ["1", "true", "yes", "on"].contains(&value.to_ascii_lowercase().as_str()) {
        return Some(DEFAULT_PORT);
    }
    value.parse::<u16>().ok().filter(|port| *port >= 1024)
}

impl Config {
    pub fn detect() -> Result<Config, BrowserError> {
        let platform = Platform::detect();
        let windows_variables = match platform {
            Platform::Linux | Platform::Macos => HashMap::new(),
            Platform::Windows => WINDOWS_VARIABLES
                .iter()
                .filter_map(|name| {
                    std::env::var(name)
                        .ok()
                        .map(|value| ((*name).to_owned(), value))
                })
                .collect(),
            Platform::Wsl => wsl_windows_variables()?,
        };
        let base = directories::BaseDirs::new();
        let linux_data_dir = base.as_ref().map(|dirs| dirs.data_dir().to_path_buf());
        let home_dir = base.as_ref().map(|dirs| dirs.home_dir().to_path_buf());
        let to_local = |windows_path: &str| match platform {
            Platform::Wsl => {
                wslpath(windows_path).unwrap_or_else(|| windows_path_to_wsl(windows_path))
            }
            _ => windows_path.to_owned(),
        };
        let config = Config::resolve(
            platform,
            DEFAULT_PORT,
            &ConfigInputs {
                windows_variables,
                linux_data_dir,
                home_dir: home_dir.clone(),
                to_local: &to_local,
            },
        )?;
        let path_variable = crate::host::path_variable();
        let chosen = crate::sign_in_choice::chosen_executable(platform, home_dir.as_deref());
        let config = config.select_browser(
            chosen,
            home_dir.as_deref(),
            crate::host::in_flatpak(),
            &path_variable,
            &crate::host::is_file,
        );
        let requested = std::env::var(DEBUG_PORT_ENV).ok();
        Ok(match requested_debug_port(requested.as_deref()) {
            Some(port) => config.with_debug_port(port),
            None => config,
        })
    }

    /// Same as [`detect`], then overrides the Chromium or Firefox profile folder name.
    pub fn detect_with_profile_names(
        chrome_profile: &str,
        firefox_profile: &str,
    ) -> Result<Config, BrowserError> {
        let config = Config::detect()?;
        Ok(match config.engine {
            Engine::Firefox => config.with_profile_name(firefox_profile),
            Engine::Chromium => config.with_profile_name(chrome_profile),
        })
    }

    /// Uses `chosen` as the sign-in browser, else the first Chromium browser, else the first
    /// Firefox-based one on Linux and macOS. A Firefox browser gets its own profile, and a
    /// Flatpak browser keeps its profiles in its own data folder. When the app runs in a Flatpak
    /// too, its sandbox cannot see that folder: the profile stays in the app's data folder and
    /// the browser is given that one folder when it starts. A snap Firefox keeps its profile
    /// under `~/snap/<name>/common`, which the snap can write.
    pub(crate) fn select_browser(
        mut self,
        chosen: Option<PathBuf>,
        home_dir: Option<&Path>,
        app_in_flatpak: bool,
        path_variable: &std::ffi::OsStr,
        exists: &dyn Fn(&Path) -> bool,
    ) -> Config {
        // Without a home folder a Flatpak browser has no profile folder that outlives it.
        let chosen = chosen.filter(|path| flatpak_browser(path).is_none() || home_dir.is_some());
        if let Some(path) = chosen {
            self.engine = Engine::of_executable(&path);
            if !app_in_flatpak
                && let Some(home) = home_dir
                && let Some((app_id, _)) = flatpak_browser(&path)
            {
                self.profile_parent = path_text(&flatpak_data_dir(home, app_id));
                self = self.with_profile_name(PROFILE_NAME);
            }
            self.search = BrowserSearch::Files(vec![path]);
        } else if find_browser(&self.search, path_variable, exists).is_err()
            && let Some(search) = firefox_search(self.platform, home_dir)
            && find_browser(&search, path_variable, exists).is_ok()
        {
            self.engine = Engine::Firefox;
            self.search = search;
        }
        if self.engine == Engine::Firefox {
            self = self.with_profile_name(FIREFOX_PROFILE_NAME);
            if let Ok(executable) = find_browser(&self.search, path_variable, exists) {
                self = self.with_snap_profile(&executable, home_dir);
            }
        }
        self
    }

    /// Puts a snap Firefox profile where the snap can write it. Mode files stay in the app's
    /// data folder, as they do for a Flatpak browser.
    fn with_snap_profile(self, executable: &Path, home_dir: Option<&Path>) -> Config {
        let Some(home) = home_dir else {
            return self;
        };
        if self.engine != Engine::Firefox {
            return self;
        }
        let Some(snap) = snap_browser(executable) else {
            return self;
        };
        let name = self
            .profile
            .rsplit(['/', '\\'])
            .next()
            .unwrap_or(FIREFOX_PROFILE_NAME)
            .to_owned();
        let mut config = self;
        config.profile_parent = path_text(&snap_data_dir(home, &snap));
        config.with_profile_name(&name)
    }

    pub fn resolve(
        platform: Platform,
        port: u16,
        inputs: &ConfigInputs,
    ) -> Result<Config, BrowserError> {
        let to_local = inputs.to_local;
        let missing = |name: &str| BrowserError::Environment(format!("%{name}% is not set"));
        let config = match platform {
            Platform::Linux => {
                let data_dir = inputs
                    .linux_data_dir
                    .clone()
                    .ok_or_else(|| BrowserError::Environment("no XDG data directory".into()))?;
                Config {
                    platform,
                    engine: Engine::Chromium,
                    port: port.into(),
                    debug_port_forced: false,
                    // Built with the platform's '/' like with_profile_name, not the
                    // host's separator: the string is a Linux path whoever builds it.
                    profile: format!("{}/{}", path_text(&data_dir), PROFILE_NAME),
                    mode_file: data_dir.join(format!("{PROFILE_NAME}.mode")),
                    profile_parent: path_text(&data_dir),
                    mode_parent: data_dir,
                    search: BrowserSearch::Named(
                        LINUX_CHROME_NAMES
                            .iter()
                            .map(|name| (*name).to_owned())
                            .collect(),
                    ),
                }
            }
            Platform::Macos => {
                let data_dir = inputs.linux_data_dir.clone().ok_or_else(|| {
                    BrowserError::Environment("no Application Support directory".into())
                })?;
                let files = application_roots(inputs.home_dir.as_deref())
                    .flat_map(|root| MACOS_CHROME_APP_PATHS.map(|relative| root.join(relative)))
                    .collect();
                Config {
                    platform,
                    engine: Engine::Chromium,
                    port: port.into(),
                    debug_port_forced: false,
                    profile: format!("{}/{}", path_text(&data_dir), PROFILE_NAME),
                    mode_file: data_dir.join(format!("{PROFILE_NAME}.mode")),
                    profile_parent: path_text(&data_dir),
                    mode_parent: data_dir,
                    search: BrowserSearch::FilesThenNamed {
                        files,
                        names: MACOS_CHROME_NAMES
                            .iter()
                            .map(|name| (*name).to_owned())
                            .collect(),
                    },
                }
            }
            Platform::Windows | Platform::Wsl => {
                let local = inputs
                    .windows_variables
                    .get("LOCALAPPDATA")
                    .ok_or_else(|| missing("LOCALAPPDATA"))?;
                let candidates = ["PROGRAMFILES", "PROGRAMFILES(X86)", "LOCALAPPDATA"]
                    .iter()
                    .filter_map(|name| inputs.windows_variables.get(*name))
                    .map(|root| PathBuf::from(to_local(&format!("{root}\\{CHROME_RELATIVE}"))))
                    .collect();
                Config {
                    platform,
                    engine: Engine::Chromium,
                    port: port.into(),
                    debug_port_forced: false,
                    profile: format!("{local}\\{PROFILE_NAME}"),
                    mode_file: PathBuf::from(to_local(&format!("{local}\\{PROFILE_NAME}.mode"))),
                    profile_parent: local.clone(),
                    mode_parent: PathBuf::from(to_local(local)),
                    search: BrowserSearch::Files(candidates),
                }
            }
        };
        Ok(config)
    }

    pub fn port(&self) -> u16 {
        self.port.get()
    }

    pub(crate) fn shared_port(&self) -> Port {
        self.port.clone()
    }

    /// Call right before the browser starts. A Firefox can be driven by any program that knows the
    /// port and is faster than the app, and the number of an earlier start can be known.
    pub(crate) fn renew_port(&self) {
        let ours = matches!(self.platform, Platform::Linux | Platform::Macos)
            && self.engine == Engine::Firefox
            && !self.debug_port_forced;
        if ours && let Some(port) = crate::launch::random_free_port() {
            self.port.0.store(port, Ordering::Release);
        }
    }

    pub fn with_port(mut self, port: u16) -> Config {
        self.port = port.into();
        self
    }

    /// A Chromium browser listens on the loopback `port` instead of the private debugging pipe.
    /// Any program on the computer can drive a browser through that port, so only a developer
    /// asks for it ([`DEBUG_PORT_ENV`]).
    pub fn with_debug_port(mut self, port: u16) -> Config {
        self.port = port.into();
        self.debug_port_forced = true;
        self
    }

    /// Whether DevTools runs over `--remote-debugging-pipe`: Chromium on Linux and macOS, unless
    /// a debug port was asked for. Firefox speaks WebDriver BiDi only over a port, and a Windows
    /// browser started from WSL cannot inherit the pipe's descriptors.
    pub fn uses_pipe(&self) -> bool {
        self.engine == Engine::Chromium
            && matches!(self.platform, Platform::Linux | Platform::Macos)
            && !self.debug_port_forced
    }

    /// Whether a developer asked for the debugging port ([`Config::with_debug_port`]): its number
    /// is then theirs to choose, not the account's.
    pub fn debug_port_requested(&self) -> bool {
        self.debug_port_forced
    }

    /// Whether the sign-in browser listens on a loopback port that other programs can use.
    pub fn listens_on_port(&self) -> bool {
        !self.uses_pipe()
    }

    pub fn with_profile_name(mut self, name: &str) -> Config {
        let separator = if self.platform.uses_unix_paths() {
            "/"
        } else {
            "\\"
        };
        self.profile = format!("{}{separator}{name}", self.profile_parent);
        self.mode_file = self.mode_parent.join(format!("{name}.mode"));
        self
    }

    pub fn executable(&self) -> Result<PathBuf, BrowserError> {
        find_browser(
            &self.search,
            &crate::host::path_variable(),
            &crate::host::is_file,
        )
    }
}

fn firefox_search(platform: Platform, home_dir: Option<&Path>) -> Option<BrowserSearch> {
    let names = || LINUX_FIREFOX_NAMES.iter().map(|name| (*name).to_owned());
    match platform {
        Platform::Linux => Some(BrowserSearch::Named(names().collect())),
        Platform::Macos => Some(BrowserSearch::FilesThenNamed {
            files: application_roots(home_dir)
                .flat_map(|root| MACOS_FIREFOX_APP_PATHS.map(|relative| root.join(relative)))
                .collect(),
            names: names().collect(),
        }),
        Platform::Windows | Platform::Wsl => None,
    }
}

pub(crate) fn application_roots(home_dir: Option<&Path>) -> impl Iterator<Item = PathBuf> {
    std::iter::once(PathBuf::from("/Applications"))
        .chain(home_dir.map(|home| home.join("Applications")))
}

fn path_text(path: &Path) -> String {
    path.to_string_lossy().into_owned()
}

fn find_named_chrome(
    names: &[String],
    path_variable: &std::ffi::OsStr,
    exists: &dyn Fn(&Path) -> bool,
) -> Option<PathBuf> {
    std::env::split_paths(path_variable)
        .flat_map(|directory| names.iter().map(move |name| directory.join(name)))
        .find(|candidate| exists(candidate))
}

pub(crate) fn find_browser(
    search: &BrowserSearch,
    path_variable: &std::ffi::OsStr,
    exists: &dyn Fn(&Path) -> bool,
) -> Result<PathBuf, BrowserError> {
    match search {
        BrowserSearch::Files(candidates) => candidates
            .iter()
            .find(|candidate| exists(candidate))
            .cloned()
            .ok_or_else(|| {
                BrowserError::ChromeNotFound("not under Program Files or LocalAppData".into())
            }),
        BrowserSearch::Named(names) => {
            find_named_chrome(names, path_variable, exists).ok_or_else(|| {
                BrowserError::ChromeNotFound(format!("none of {} on PATH", names.join(", ")))
            })
        }
        BrowserSearch::FilesThenNamed { files, names } => files
            .iter()
            .find(|candidate| exists(candidate))
            .cloned()
            .or_else(|| find_named_chrome(names, path_variable, exists))
            .ok_or_else(|| {
                BrowserError::ChromeNotFound(
                    "no Chromium or Firefox browser under /Applications, ~/Applications, or PATH"
                        .into(),
                )
            }),
    }
}

pub fn windows_path_to_wsl(windows_path: &str) -> String {
    match windows_path.split_once(':') {
        Some((drive, rest)) if drive.len() == 1 => {
            format!(
                "/mnt/{}{}",
                drive.to_ascii_lowercase(),
                rest.replace('\\', "/")
            )
        }
        _ => windows_path.replace('\\', "/"),
    }
}

fn wslpath(windows_path: &str) -> Option<String> {
    let output = Command::new("wslpath")
        .arg("-u")
        .arg(windows_path)
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let text = String::from_utf8(output.stdout).ok()?;
    let trimmed = text.trim();
    (!trimmed.is_empty()).then(|| trimmed.to_owned())
}

pub(crate) fn parse_windows_variables(output: &str) -> Option<HashMap<String, String>> {
    let line = output
        .lines()
        .map(str::trim)
        .rfind(|line| !line.is_empty())?;
    let values: Vec<&str> = line.split(';').collect();
    if values.len() != WINDOWS_VARIABLES.len() {
        return None;
    }
    let map: HashMap<String, String> = WINDOWS_VARIABLES
        .iter()
        .zip(values)
        .filter(|(name, value)| *value != format!("%{name}%"))
        .map(|(name, value)| ((*name).to_owned(), value.to_owned()))
        .collect();
    map.contains_key("LOCALAPPDATA").then_some(map)
}

fn wsl_windows_variables() -> Result<HashMap<String, String>, BrowserError> {
    let echo = WINDOWS_VARIABLES
        .iter()
        .map(|name| format!("%{name}%"))
        .collect::<Vec<_>>()
        .join(";");
    let output = Command::new("/mnt/c/Windows/System32/cmd.exe")
        .args(["/c", &format!("echo {echo}")])
        .current_dir("/mnt/c")
        .output()
        .map_err(|error| BrowserError::Environment(format!("cmd.exe: {error}")))?;
    parse_windows_variables(&String::from_utf8_lossy(&output.stdout))
        .ok_or_else(|| BrowserError::Environment("cmd.exe returned no %LOCALAPPDATA%".into()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::ffi::OsString;

    fn windows_inputs(to_local: &dyn Fn(&str) -> String) -> ConfigInputs<'_> {
        let variables = [
            ("LOCALAPPDATA", r"C:\Users\me\AppData\Local"),
            ("PROGRAMFILES", r"C:\Program Files"),
            ("PROGRAMFILES(X86)", r"C:\Program Files (x86)"),
        ];
        ConfigInputs {
            windows_variables: variables
                .iter()
                .map(|(k, v)| ((*k).into(), (*v).into()))
                .collect(),
            linux_data_dir: None,
            home_dir: None,
            to_local,
        }
    }

    #[test]
    fn detects_platform_from_proc_version() {
        let wsl = "Linux version 6.18.33.2-microsoft-standard-WSL2 (root@x)";
        assert_eq!(Platform::from_proc_version(Some(wsl)), Platform::Wsl);
        assert_eq!(
            Platform::from_proc_version(Some("Linux version 6.8.0-generic")),
            Platform::Linux
        );
        assert_eq!(Platform::from_proc_version(None), Platform::Linux);
    }

    #[test]
    fn converts_windows_paths() {
        assert_eq!(
            windows_path_to_wsl(r"C:\Users\me\x.mode"),
            "/mnt/c/Users/me/x.mode"
        );
        assert_eq!(windows_path_to_wsl(r"D:\a"), "/mnt/d/a");
    }

    #[test]
    fn resolves_wsl_config() {
        let to_local = |path: &str| windows_path_to_wsl(path);
        let config = Config::resolve(Platform::Wsl, 9222, &windows_inputs(&to_local)).unwrap();
        assert_eq!(
            config.profile,
            r"C:\Users\me\AppData\Local\rusty-teams-chrome"
        );
        assert_eq!(
            config.mode_file,
            PathBuf::from("/mnt/c/Users/me/AppData/Local/rusty-teams-chrome.mode")
        );
        let BrowserSearch::Files(files) = &config.search else {
            panic!("expected files")
        };
        assert_eq!(
            files[0],
            PathBuf::from("/mnt/c/Program Files/Google/Chrome/Application/chrome.exe")
        );
        assert_eq!(files.len(), 3);
    }

    #[test]
    fn resolves_windows_config_without_conversion() {
        let to_local = |path: &str| path.to_owned();
        let config = Config::resolve(Platform::Windows, 9222, &windows_inputs(&to_local)).unwrap();
        assert_eq!(
            config.mode_file,
            PathBuf::from(r"C:\Users\me\AppData\Local\rusty-teams-chrome.mode")
        );
    }

    #[test]
    fn native_windows_uses_the_app_profile_and_chrome_install_dirs() {
        let to_local = |path: &str| path.to_owned();
        let config = Config::resolve(Platform::Windows, 9222, &windows_inputs(&to_local)).unwrap();
        assert_eq!(
            config.profile,
            r"C:\Users\me\AppData\Local\rusty-teams-chrome"
        );
        let BrowserSearch::Files(files) = &config.search else {
            panic!("expected files")
        };
        let expected = [
            r"C:\Program Files\Google\Chrome\Application\chrome.exe",
            r"C:\Program Files (x86)\Google\Chrome\Application\chrome.exe",
            r"C:\Users\me\AppData\Local\Google\Chrome\Application\chrome.exe",
        ];
        assert_eq!(
            files
                .iter()
                .map(|file| file.to_string_lossy().into_owned())
                .collect::<Vec<_>>(),
            expected
        );
    }

    #[test]
    fn native_windows_with_only_localappdata_still_finds_a_per_user_chrome() {
        let to_local = |path: &str| path.to_owned();
        let inputs = ConfigInputs {
            windows_variables: [("LOCALAPPDATA".to_owned(), r"D:\L".to_owned())].into(),
            linux_data_dir: None,
            home_dir: None,
            to_local: &to_local,
        };
        let config = Config::resolve(Platform::Windows, 9222, &inputs).unwrap();
        let BrowserSearch::Files(files) = &config.search else {
            panic!("expected files")
        };
        assert_eq!(
            files,
            &[PathBuf::from(r"D:\L\Google\Chrome\Application\chrome.exe")]
        );
        assert_eq!(config.with_profile_name("x").profile, r"D:\L\x");
    }

    #[test]
    fn wsl_profile_stays_a_windows_path_while_files_are_mounted() {
        let to_local = |path: &str| windows_path_to_wsl(path);
        let config = Config::resolve(Platform::Wsl, 9222, &windows_inputs(&to_local)).unwrap();
        assert!(config.profile.starts_with(r"C:\"));
        assert!(config.mode_file.starts_with("/mnt/c"));
    }

    #[test]
    fn resolves_linux_config_under_xdg_data_dir() {
        let to_local = |path: &str| path.to_owned();
        let inputs = ConfigInputs {
            windows_variables: HashMap::new(),
            linux_data_dir: Some(PathBuf::from("/home/u/.local/share")),
            home_dir: None,
            to_local: &to_local,
        };
        let config = Config::resolve(Platform::Linux, 9222, &inputs).unwrap();
        assert_eq!(config.profile, "/home/u/.local/share/rusty-teams-chrome");
        assert_eq!(
            config.mode_file,
            PathBuf::from("/home/u/.local/share/rusty-teams-chrome.mode")
        );
    }

    #[test]
    fn resolves_macos_config_under_application_support() {
        let to_local = |path: &str| path.to_owned();
        let inputs = ConfigInputs {
            windows_variables: HashMap::new(),
            linux_data_dir: Some(PathBuf::from("/Users/joe/Library/Application Support")),
            home_dir: Some(PathBuf::from("/Users/joe")),
            to_local: &to_local,
        };
        let config = Config::resolve(Platform::Macos, 9222, &inputs).unwrap();
        assert_eq!(
            config.profile,
            "/Users/joe/Library/Application Support/rusty-teams-chrome"
        );
        assert_eq!(
            config.mode_file,
            PathBuf::from("/Users/joe/Library/Application Support/rusty-teams-chrome.mode")
        );
        let BrowserSearch::FilesThenNamed { files, names } = &config.search else {
            panic!("expected files then named")
        };
        assert_eq!(
            files[0],
            PathBuf::from("/Applications/Google Chrome.app/Contents/MacOS/Google Chrome")
        );
        assert_eq!(
            files[MACOS_CHROME_APP_PATHS.len()],
            PathBuf::from("/Users/joe/Applications/Google Chrome.app/Contents/MacOS/Google Chrome")
        );
        assert!(files.contains(&PathBuf::from(
            "/Applications/Helium.app/Contents/MacOS/Helium"
        )));
        assert!(files.contains(&PathBuf::from(
            "/Applications/Brave Origin.app/Contents/MacOS/Brave Origin"
        )));
        assert!(names.iter().any(|name| name == "google-chrome"));
        assert_eq!(
            config.with_profile_name("x").profile,
            "/Users/joe/Library/Application Support/x"
        );
    }

    #[test]
    fn missing_localappdata_is_an_error() {
        let to_local = |path: &str| path.to_owned();
        let inputs = ConfigInputs {
            windows_variables: HashMap::new(),
            linux_data_dir: None,
            home_dir: None,
            to_local: &to_local,
        };
        assert!(Config::resolve(Platform::Windows, 9222, &inputs).is_err());
    }

    #[test]
    fn finds_macos_chrome_under_applications_before_path() {
        let search = BrowserSearch::FilesThenNamed {
            files: vec![
                "/Applications/Google Chrome.app/Contents/MacOS/Google Chrome".into(),
                "/Users/joe/Applications/Chromium.app/Contents/MacOS/Chromium".into(),
            ],
            names: vec!["google-chrome".into()],
        };
        let path = std::env::join_paths(["/usr/local/bin"]).unwrap();
        let found = find_browser(&search, &path, &|candidate| {
            candidate.ends_with("Google Chrome") || candidate.ends_with("google-chrome")
        })
        .unwrap();
        assert_eq!(
            found,
            PathBuf::from("/Applications/Google Chrome.app/Contents/MacOS/Google Chrome")
        );
    }

    #[test]
    fn every_start_of_a_firefox_has_a_new_port_that_all_clones_see() {
        let firefox = Config {
            engine: Engine::Firefox,
            ..resolved(Platform::Linux)
        }
        .with_port(9333);
        let clone = firefox.clone();
        let mut seen = std::collections::HashSet::from([9333]);
        for _ in 0..3 {
            firefox.renew_port();
            assert_eq!(clone.port(), firefox.port());
            seen.insert(clone.port());
        }
        assert!(seen.len() > 2, "{seen:?}");
        let asked_for = firefox.clone().with_debug_port(9444);
        asked_for.renew_port();
        let chromium = resolved(Platform::Linux).with_port(9555);
        chromium.renew_port();
        assert_eq!((asked_for.port(), chromium.port()), (9444, 9555));
    }

    #[test]
    fn overrides_port_and_profile_name() {
        let to_local = |path: &str| windows_path_to_wsl(path);
        let config = Config::resolve(Platform::Wsl, 9222, &windows_inputs(&to_local))
            .unwrap()
            .with_port(9333)
            .with_profile_name("rusty-teams-chrome-test");
        assert_eq!(config.port(), 9333);
        assert_eq!(
            config.profile,
            r"C:\Users\me\AppData\Local\rusty-teams-chrome-test"
        );
        assert!(config.mode_file.ends_with("rusty-teams-chrome-test.mode"));
    }

    #[test]
    fn parses_cmd_output_with_crlf_and_unset_variables() {
        let output = "\r\nC:\\L;C:\\PF;%PROGRAMFILES(X86)%;C:\\T\r\n";
        let map = parse_windows_variables(output).unwrap();
        assert_eq!(map["LOCALAPPDATA"], r"C:\L");
        assert_eq!(map["TEMP"], r"C:\T");
        assert!(!map.contains_key("PROGRAMFILES(X86)"));
        assert!(parse_windows_variables("%LOCALAPPDATA%;a;b;c").is_none());
        assert!(parse_windows_variables("garbage").is_none());
    }

    #[test]
    fn finds_first_existing_candidate() {
        let search = BrowserSearch::Files(vec!["/a/chrome.exe".into(), "/b/chrome.exe".into()]);
        let found =
            find_browser(&search, &OsString::new(), &|path| path.starts_with("/b")).unwrap();
        assert_eq!(found, PathBuf::from("/b/chrome.exe"));
        assert!(find_browser(&search, &OsString::new(), &|_| false).is_err());
    }

    #[test]
    fn finds_named_chrome_on_path_in_name_priority_per_directory() {
        let search = BrowserSearch::Named(vec!["google-chrome".into(), "chromium".into()]);
        // join_paths picks the host's PATH separator so split_paths splits it here too.
        let path = std::env::join_paths(["/usr/local/bin", "/usr/bin"]).unwrap();
        let found = find_browser(&search, &path, &|candidate| {
            candidate == Path::new("/usr/bin/chromium")
                || candidate == Path::new("/usr/bin/google-chrome")
        })
        .unwrap();
        assert_eq!(found, PathBuf::from("/usr/bin/google-chrome"));
    }

    fn macos_config() -> Config {
        let to_local = |path: &str| path.to_owned();
        let inputs = ConfigInputs {
            windows_variables: HashMap::new(),
            linux_data_dir: Some(PathBuf::from("/Users/joe/Library/Application Support")),
            home_dir: Some(PathBuf::from("/Users/joe")),
            to_local: &to_local,
        };
        Config::resolve(Platform::Macos, 9222, &inputs).unwrap()
    }

    fn select(installed: &[&str], chosen: Option<&str>) -> Config {
        macos_config().select_browser(
            chosen.map(PathBuf::from),
            Some(Path::new("/Users/joe")),
            false,
            &OsString::new(),
            &|path| {
                installed
                    .iter()
                    .any(|installed| path == Path::new(installed))
            },
        )
    }

    #[test]
    fn a_chromium_browser_wins_over_firefox() {
        let config = select(
            &[
                "/Applications/Helium.app/Contents/MacOS/Helium",
                "/Applications/Zen.app/Contents/MacOS/zen",
            ],
            None,
        );
        assert_eq!(config.engine, Engine::Chromium);
        assert!(config.profile.ends_with(PROFILE_NAME));
    }

    #[test]
    fn firefox_is_the_fallback_with_its_own_profile() {
        let zen = "/Users/joe/Applications/Zen.app/Contents/MacOS/zen";
        let config = select(&[zen], None);
        assert_eq!(config.engine, Engine::Firefox);
        assert_eq!(
            config.profile,
            "/Users/joe/Library/Application Support/rusty-teams-firefox"
        );
        let found = find_browser(&config.search, &OsString::new(), &|path| {
            path == Path::new(zen)
        });
        assert_eq!(found.unwrap(), PathBuf::from(zen));
    }

    #[test]
    fn zen_browser_app_is_found_as_the_firefox_fallback() {
        let zen = "/Applications/Zen Browser.app/Contents/MacOS/zen";
        let config = select(&[zen], None);
        assert_eq!(config.engine, Engine::Firefox);
        let found = find_browser(&config.search, &OsString::new(), &|path| {
            path == Path::new(zen)
        });
        assert_eq!(found.unwrap(), PathBuf::from(zen));
    }

    #[test]
    fn the_chosen_browser_sets_the_engine() {
        let helium = "/Applications/Helium.app/Contents/MacOS/Helium";
        let firefox = select(&[helium], Some("/opt/zen/zen"));
        assert_eq!(firefox.engine, Engine::Firefox);
        let BrowserSearch::Files(files) = &firefox.search else {
            panic!("expected the chosen path")
        };
        assert_eq!(files, &[PathBuf::from("/opt/zen/zen")]);
        assert_eq!(select(&[], Some(helium)).engine, Engine::Chromium);
    }

    fn select_on_linux(chosen: &str) -> Config {
        select_on_linux_from(chosen, false)
    }

    fn select_on_linux_from(chosen: &str, app_in_flatpak: bool) -> Config {
        let to_local = |path: &str| path.to_owned();
        let inputs = ConfigInputs {
            windows_variables: HashMap::new(),
            linux_data_dir: Some(PathBuf::from("/home/joe/.local/share")),
            home_dir: Some(PathBuf::from("/home/joe")),
            to_local: &to_local,
        };
        Config::resolve(Platform::Linux, 9222, &inputs)
            .unwrap()
            .select_browser(
                Some(PathBuf::from(chosen)),
                Some(Path::new("/home/joe")),
                app_in_flatpak,
                &OsString::new(),
                &|_| true,
            )
    }

    #[test]
    fn a_flatpak_browser_of_the_flatpak_app_keeps_its_profile_in_the_app_data_folder() {
        let chromium =
            select_on_linux_from("/var/lib/flatpak/exports/bin/org.chromium.Chromium", true);
        assert_eq!(chromium.engine, Engine::Chromium);
        assert_eq!(
            Path::new(&chromium.profile),
            Path::new("/home/joe/.local/share/rusty-teams-chrome")
        );
        let BrowserSearch::Files(files) = &chromium.search else {
            panic!("expected the chosen path")
        };
        assert_eq!(
            files,
            &[PathBuf::from(
                "/var/lib/flatpak/exports/bin/org.chromium.Chromium"
            )]
        );

        let firefox = select_on_linux_from(
            "/home/joe/.local/share/flatpak/exports/bin/org.mozilla.firefox",
            true,
        );
        assert_eq!(firefox.engine, Engine::Firefox);
        assert_eq!(
            Path::new(&firefox.profile),
            Path::new("/home/joe/.local/share/rusty-teams-firefox")
        );
    }

    #[test]
    fn a_flatpak_browser_keeps_its_profile_in_its_own_data_folder() {
        let chromium = select_on_linux("/var/lib/flatpak/exports/bin/org.chromium.Chromium");
        assert_eq!(chromium.engine, Engine::Chromium);
        assert_eq!(
            Path::new(&chromium.profile),
            Path::new("/home/joe/.var/app/org.chromium.Chromium/data/rusty-teams-chrome")
        );
        assert_eq!(
            chromium.mode_file,
            PathBuf::from("/home/joe/.local/share/rusty-teams-chrome.mode")
        );

        let firefox =
            select_on_linux("/home/joe/.local/share/flatpak/exports/bin/org.mozilla.firefox");
        assert_eq!(firefox.engine, Engine::Firefox);
        assert_eq!(
            Path::new(&firefox.profile),
            Path::new("/home/joe/.var/app/org.mozilla.firefox/data/rusty-teams-firefox")
        );
        let second_account = firefox.with_profile_name("rusty-teams-firefox-2");
        assert_eq!(
            Path::new(&second_account.profile),
            Path::new("/home/joe/.var/app/org.mozilla.firefox/data/rusty-teams-firefox-2")
        );
    }

    #[test]
    fn a_flatpak_browser_is_not_used_without_a_home_folder() {
        let to_local = |path: &str| path.to_owned();
        let inputs = ConfigInputs {
            windows_variables: HashMap::new(),
            linux_data_dir: Some(PathBuf::from("/data")),
            home_dir: None,
            to_local: &to_local,
        };
        let config = Config::resolve(Platform::Linux, 9222, &inputs)
            .unwrap()
            .select_browser(
                Some(PathBuf::from(
                    "/var/lib/flatpak/exports/bin/org.mozilla.firefox",
                )),
                None,
                false,
                &OsString::new(),
                &|_| false,
            );
        assert!(matches!(config.search, BrowserSearch::Named(_)));
        assert_eq!(config.profile, "/data/rusty-teams-chrome");
    }

    #[test]
    fn a_snap_firefox_keeps_its_profile_in_the_snap_common_folder() {
        let firefox = select_on_linux("/snap/bin/firefox");
        assert_eq!(firefox.engine, Engine::Firefox);
        assert_eq!(
            Path::new(&firefox.profile),
            Path::new("/home/joe/snap/firefox/common/rusty-teams-firefox")
        );
        assert_eq!(
            firefox.mode_file,
            PathBuf::from("/home/joe/.local/share/rusty-teams-firefox.mode")
        );
        let second_account = firefox.with_profile_name("rusty-teams-firefox-2");
        assert_eq!(
            Path::new(&second_account.profile),
            Path::new("/home/joe/snap/firefox/common/rusty-teams-firefox-2")
        );
        let under_snap = select_on_linux("/snap/firefox/current/usr/lib/firefox/firefox");
        assert_eq!(
            Path::new(&under_snap.profile),
            Path::new("/home/joe/snap/firefox/common/rusty-teams-firefox")
        );
        let other = select_on_linux("/snap/bin/firefox-test");
        assert_eq!(other.engine, Engine::Firefox);
        assert_eq!(
            Path::new(&other.profile),
            Path::new("/home/joe/snap/firefox-test/common/rusty-teams-firefox")
        );
    }

    #[test]
    fn an_existing_snap_common_folder_is_listed_for_sign_out() {
        let home = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(home.path().join("snap/firefox-test/common")).unwrap();
        std::fs::create_dir_all(home.path().join("snap/not a snap/common")).unwrap();
        let folders = snap_profile_folders(home.path());
        for name in SNAP_FIREFOX_NAMES {
            assert!(
                folders.contains(&home.path().join("snap").join(name).join("common")),
                "{name}"
            );
        }
        assert!(folders.contains(&home.path().join("snap/firefox-test/common")));
        assert!(!folders.contains(&home.path().join("snap/not a snap/common")));
    }

    #[test]
    #[cfg(unix)]
    fn automatic_snap_firefox_uses_the_snap_common_folder() {
        let to_local = |path: &str| path.to_owned();
        let inputs = ConfigInputs {
            windows_variables: HashMap::new(),
            linux_data_dir: Some(PathBuf::from("/home/joe/.local/share")),
            home_dir: Some(PathBuf::from("/home/joe")),
            to_local: &to_local,
        };
        let path = std::env::join_paths(["/snap/bin"]).unwrap();
        let config = Config::resolve(Platform::Linux, 9222, &inputs)
            .unwrap()
            .select_browser(
                None,
                Some(Path::new("/home/joe")),
                false,
                &path,
                &|candidate| candidate == Path::new("/snap/bin/firefox"),
            );
        assert_eq!(config.engine, Engine::Firefox);
        assert_eq!(
            Path::new(&config.profile),
            Path::new("/home/joe/snap/firefox/common/rusty-teams-firefox")
        );
    }

    #[test]
    fn a_snap_wrapper_script_counts_as_snap_firefox() {
        let directory = tempfile::tempdir().unwrap();
        let wrapper = directory.path().join("firefox");
        std::fs::write(&wrapper, "#!/bin/sh\nexec /snap/bin/firefox \"$@\"\n").unwrap();
        let firefox = select_on_linux(wrapper.to_str().unwrap());
        assert_eq!(firefox.engine, Engine::Firefox);
        assert_eq!(
            Path::new(&firefox.profile),
            Path::new("/home/joe/snap/firefox/common/rusty-teams-firefox")
        );
        let distro = directory.path().join("firefox-distro");
        std::fs::write(&distro, "#!/bin/sh\nexec /usr/lib/firefox/firefox \"$@\"\n").unwrap();
        let distro = select_on_linux(distro.to_str().unwrap());
        assert_eq!(
            Path::new(&distro.profile),
            Path::new("/home/joe/.local/share/rusty-teams-firefox")
        );

        let commented = directory.path().join("firefox-commented");
        std::fs::write(
            &commented,
            "#!/bin/sh\n# exec /snap/bin/firefox \"$@\"\nexec /usr/lib/firefox/firefox \"$@\"\n",
        )
        .unwrap();
        assert_eq!(snap_browser(&commented), None);
        let commented = select_on_linux(commented.to_str().unwrap());
        assert_eq!(
            Path::new(&commented.profile),
            Path::new("/home/joe/.local/share/rusty-teams-firefox")
        );

        let quoted_hash = directory.path().join("firefox-quoted-hash");
        std::fs::write(
            &quoted_hash,
            "#!/bin/sh\nLABEL=\"#\"; exec /snap/bin/firefox \"$@\"\n",
        )
        .unwrap();
        assert_eq!(snap_browser(&quoted_hash).as_deref(), Some("firefox"));

        let echo_path = directory.path().join("firefox-echo-path");
        std::fs::write(
            &echo_path,
            "#!/bin/sh\necho \"# /snap/bin/firefox\"\nexec /usr/lib/firefox/firefox \"$@\"\n",
        )
        .unwrap();
        assert_eq!(snap_browser(&echo_path), None);

        let then_path = directory.path().join("firefox-then");
        std::fs::write(
            &then_path,
            "#!/bin/sh\nif true; then exec /snap/bin/firefox \"$@\"; fi\n",
        )
        .unwrap();
        assert_eq!(snap_browser(&then_path).as_deref(), Some("firefox"));
    }

    #[cfg(unix)]
    #[test]
    fn a_symlink_hop_through_snap_bin_counts_as_snap_firefox() {
        let directory = tempfile::tempdir().unwrap();
        let hop = directory.path().join("firefox-hop");
        let selected = directory.path().join("firefox");
        std::os::unix::fs::symlink("/snap/bin/firefox", &hop).unwrap();
        std::os::unix::fs::symlink(&hop, &selected).unwrap();
        assert_eq!(snap_browser(&selected).as_deref(), Some("firefox"));
        let firefox = select_on_linux(selected.to_str().unwrap());
        assert_eq!(
            Path::new(&firefox.profile),
            Path::new("/home/joe/snap/firefox/common/rusty-teams-firefox")
        );
    }

    #[test]
    fn a_distro_firefox_keeps_its_profile_in_the_app_data_folder() {
        let firefox = select_on_linux("/usr/lib/firefox/firefox");
        assert_eq!(firefox.engine, Engine::Firefox);
        assert_eq!(
            Path::new(&firefox.profile),
            Path::new("/home/joe/.local/share/rusty-teams-firefox")
        );
        assert_eq!(snap_browser(Path::new("/usr/lib/firefox/firefox")), None);
        assert_eq!(
            snap_browser(Path::new("/snap/bin/firefox")).as_deref(),
            Some("firefox")
        );
    }

    #[test]
    fn a_snap_firefox_is_not_moved_without_a_home_folder() {
        let to_local = |path: &str| path.to_owned();
        let inputs = ConfigInputs {
            windows_variables: HashMap::new(),
            linux_data_dir: Some(PathBuf::from("/data")),
            home_dir: None,
            to_local: &to_local,
        };
        let config = Config::resolve(Platform::Linux, 9222, &inputs)
            .unwrap()
            .select_browser(
                Some(PathBuf::from("/snap/bin/firefox")),
                None,
                false,
                &OsString::new(),
                &|_| true,
            );
        assert_eq!(config.engine, Engine::Firefox);
        assert_eq!(config.profile, "/data/rusty-teams-firefox");
    }

    #[test]
    fn only_a_flatpak_export_counts_as_a_flatpak_browser() {
        let renamed = select_on_linux("/opt/bin/org.mozilla.firefox");
        assert_eq!(renamed.engine, Engine::Chromium);
        assert_eq!(renamed.profile, "/home/joe/.local/share/rusty-teams-chrome");
        assert_eq!(
            flatpak_browser(Path::new("/var/lib/flatpak/exports/bin/org.gnome.Epiphany")),
            None
        );
    }

    fn resolved(platform: Platform) -> Config {
        let to_local = |path: &str| path.to_owned();
        let inputs = ConfigInputs {
            windows_variables: [("LOCALAPPDATA".to_owned(), r"C:\L".to_owned())].into(),
            linux_data_dir: Some(PathBuf::from("/home/u/.local/share")),
            home_dir: Some(PathBuf::from("/home/u")),
            to_local: &to_local,
        };
        Config::resolve(platform, DEFAULT_PORT, &inputs).unwrap()
    }

    #[test]
    fn chromium_on_linux_and_macos_uses_the_pipe() {
        for platform in [Platform::Linux, Platform::Macos] {
            let config = resolved(platform);
            assert!(config.uses_pipe(), "{platform:?}");
            assert!(!config.listens_on_port(), "{platform:?}");
        }
    }

    #[test]
    fn firefox_wsl_windows_and_a_requested_port_listen_on_the_port() {
        let mut firefox = resolved(Platform::Linux);
        firefox.engine = Engine::Firefox;
        assert!(!firefox.uses_pipe());
        assert!(!resolved(Platform::Wsl).uses_pipe());
        assert!(!resolved(Platform::Windows).uses_pipe());
        let forced = resolved(Platform::Linux).with_debug_port(9333);
        assert!(!forced.uses_pipe());
        assert_eq!(forced.port(), 9333);
        // A later account port keeps the developer's request for a port.
        assert!(!forced.clone().with_port(9444).uses_pipe());
        assert!(forced.debug_port_requested());
        assert!(!resolved(Platform::Linux).debug_port_requested());
    }

    #[test]
    fn the_debug_port_variable_asks_for_a_port_only_when_meant() {
        assert_eq!(requested_debug_port(Some("1")), Some(DEFAULT_PORT));
        assert_eq!(requested_debug_port(Some(" yes ")), Some(DEFAULT_PORT));
        assert_eq!(requested_debug_port(Some("9333")), Some(9333));
        for value in [
            None,
            Some(""),
            Some("0"),
            Some("no"),
            Some("80"),
            Some("70000"),
            Some("x"),
        ] {
            assert_eq!(requested_debug_port(value), None, "{value:?}");
        }
    }
}
