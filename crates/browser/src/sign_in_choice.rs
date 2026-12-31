//! Which browser the app signs in with. The user picks one in Settings; Automatic takes the
//! system's default browser when it is Chromium- or Firefox-based, else the first one installed.
//! The choice lives in a file beside the browser profiles, since every org shares them.

use std::path::{Component, Path, PathBuf};

use plist::{Dictionary, Value};

use crate::config::{
    Engine, FLATPAK_BROWSERS, LINUX_CHROME_NAMES, LINUX_FIREFOX_NAMES, MACOS_CHROME_APP_PATHS,
    MACOS_FIREFOX_APP_PATHS, Platform, application_roots, flatpak_browser, flatpak_export_dirs,
};

const CHOICE_FILE: &str = "rusty-teams-sign-in-browser";
/// In the choice file instead of a path. An older version finds no such program: Automatic.
const IN_APP: &str = "in-app";
const USER_AGENT_FILE: &str = "rusty-teams-sign-in-user-agent";
pub const MAX_USER_AGENT_LEN: usize = 512;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SignInBrowser {
    Automatic,
    /// macOS: the page inside the app, in WebKit.
    InApp,
    Program(PathBuf),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InstalledBrowser {
    pub name: String,
    pub path: PathBuf,
    pub engine: Engine,
}

/// Why the path a user entered in Settings cannot be used as the session browser.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BrowserPathError {
    Empty,
    NotFound,
    NotExecutable,
    Unsupported,
}

/// Why a custom User-Agent string entered in Settings cannot be saved.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UserAgentError {
    InvalidChars,
    TooLong,
}

fn choice_path() -> Option<PathBuf> {
    directories::BaseDirs::new().map(|dirs| dirs.data_dir().join(CHOICE_FILE))
}

fn user_agent_path() -> Option<PathBuf> {
    directories::BaseDirs::new().map(|dirs| dirs.data_dir().join(USER_AGENT_FILE))
}

/// Trims a custom User-Agent string and validates that it contains only printable ASCII
/// (`0x20..=0x7E`), making it safe for HTTP headers, CLI flags, and Firefox's `user.js`.
/// An empty string clears the override (`Ok(None)`).
pub fn validate_user_agent(raw: &str) -> Result<Option<String>, UserAgentError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Ok(None);
    }
    if !trimmed.chars().all(|c| matches!(c, ' '..='~')) {
        return Err(UserAgentError::InvalidChars);
    }
    if trimmed.len() > MAX_USER_AGENT_LEN {
        return Err(UserAgentError::TooLong);
    }
    Ok(Some(trimmed.to_owned()))
}

pub fn load_user_agent() -> Option<String> {
    user_agent_path().and_then(|path| load_user_agent_from(&path))
}

fn load_user_agent_from(path: &Path) -> Option<String> {
    use std::io::Read as _;
    let file = std::fs::File::open(path).ok()?;
    let limit = (MAX_USER_AGENT_LEN as u64) * 4;
    let mut bytes = Vec::new();
    file.take(limit + 1).read_to_end(&mut bytes).ok()?;
    if bytes.len() as u64 > limit {
        return None;
    }
    let text = String::from_utf8(bytes).ok()?;
    validate_user_agent(&text).ok().flatten()
}

pub fn save_user_agent(value: Option<&str>) -> std::io::Result<()> {
    let path = user_agent_path().ok_or_else(|| std::io::Error::other("no data directory"))?;
    save_user_agent_to(&path, value)
}

fn save_user_agent_to(path: &Path, value: Option<&str>) -> std::io::Result<()> {
    let normalized = value
        .map(validate_user_agent)
        .transpose()
        .map_err(|error| {
            std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                match error {
                    UserAgentError::InvalidChars => {
                        "user agent must contain only printable ASCII characters"
                    }
                    UserAgentError::TooLong => "user agent is too long",
                },
            )
        })?
        .flatten();
    match normalized {
        None => match std::fs::remove_file(path) {
            Err(error) if error.kind() != std::io::ErrorKind::NotFound => Err(error),
            _ => Ok(()),
        },
        Some(agent) => {
            if let Some(parent) = path.parent()
                && !parent.as_os_str().is_empty()
            {
                std::fs::create_dir_all(parent)?;
            }
            let temp_path = path.with_file_name(format!(
                ".{}.tmp",
                path.file_name()
                    .and_then(|name| name.to_str())
                    .unwrap_or(USER_AGENT_FILE)
            ));
            if let Err(error) = std::fs::write(&temp_path, agent.as_bytes()) {
                let _ = std::fs::remove_file(&temp_path);
                return Err(error);
            }
            if let Err(error) = std::fs::rename(&temp_path, path) {
                let _ = std::fs::remove_file(&temp_path);
                return Err(error);
            }
            Ok(())
        }
    }
}

impl SignInBrowser {
    pub fn load() -> SignInBrowser {
        choice_path()
            .and_then(|path| std::fs::read_to_string(path).ok())
            .map(|text| SignInBrowser::parse(&text))
            .unwrap_or(SignInBrowser::Automatic)
    }

    pub fn save(&self) -> std::io::Result<()> {
        let path = choice_path().ok_or_else(|| std::io::Error::other("no data directory"))?;
        match self {
            SignInBrowser::Automatic => match std::fs::remove_file(&path) {
                Err(error) if error.kind() != std::io::ErrorKind::NotFound => Err(error),
                _ => Ok(()),
            },
            SignInBrowser::InApp => write_choice(&path, IN_APP.as_bytes()),
            SignInBrowser::Program(program) => {
                write_choice(&path, program.to_string_lossy().as_bytes())
            }
        }
    }

    fn parse(text: &str) -> SignInBrowser {
        match text.trim() {
            "" => SignInBrowser::Automatic,
            IN_APP => SignInBrowser::InApp,
            path => SignInBrowser::Program(PathBuf::from(path)),
        }
    }

    /// Whether the chosen browser can be used, matching startup's eligibility checks.
    pub fn is_usable(&self) -> bool {
        match self {
            SignInBrowser::Automatic => true,
            SignInBrowser::InApp => cfg!(target_os = "macos"),
            SignInBrowser::Program(program) => saved_program_usable(program),
        }
    }
}

fn write_choice(path: &Path, choice: &[u8]) -> std::io::Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    std::fs::write(path, choice)
}

/// Whether the session's page runs inside the app: chosen in Settings, or because there is no
/// browser that could run it. Only macOS has that page.
pub fn signs_in_inside_the_app() -> bool {
    let platform = Platform::detect();
    cfg!(target_os = "macos")
        && (SignInBrowser::load() == SignInBrowser::InApp
            || chosen_executable(
                platform,
                directories::BaseDirs::new()
                    .as_ref()
                    .map(|dirs| dirs.home_dir()),
            )
            .is_none())
}

/// Chromium and Firefox browsers on this machine, Chromium first.
pub fn installed_browsers() -> Vec<InstalledBrowser> {
    let base = directories::BaseDirs::new();
    let home = base.as_ref().map(|dirs| dirs.home_dir());
    installed_in(
        Platform::detect(),
        home,
        &flatpak_export_dirs(crate::host::data_dir().as_deref()),
        &crate::host::path_variable(),
        &crate::host::is_file,
    )
}

/// The browser Automatic stands for.
pub fn automatic_browser(installed: &[InstalledBrowser]) -> Option<&InstalledBrowser> {
    automatic_in(Platform::detect(), installed)
}

fn automatic_in(platform: Platform, installed: &[InstalledBrowser]) -> Option<&InstalledBrowser> {
    system_default(platform, installed).or(installed.first())
}

/// A browser the user named by path: an executable, or on macOS an `.app` bundle. Used for
/// browsers outside the scanned folders, such as one installed on an external drive.
pub fn resolve_browser_path(input: &str) -> Result<InstalledBrowser, BrowserPathError> {
    if !Platform::detect().uses_unix_paths() {
        return Err(BrowserPathError::Unsupported);
    }
    let home = directories::BaseDirs::new().map(|dirs| dirs.home_dir().to_path_buf());
    resolve_browser_path_in(
        input,
        home.as_deref(),
        &crate::host::exists_now,
        &crate::host::is_executable,
        &app_bundle_executable,
    )
}

pub(crate) fn resolve_browser_path_in(
    input: &str,
    home: Option<&Path>,
    is_file: &dyn Fn(&Path) -> bool,
    is_executable: &dyn Fn(&Path) -> bool,
    app_executable: &dyn Fn(&Path) -> Option<PathBuf>,
) -> Result<InstalledBrowser, BrowserPathError> {
    let trimmed = input.trim();
    let stripped = trimmed
        .strip_prefix('"')
        .and_then(|inner| inner.strip_suffix('"'))
        .or_else(|| {
            trimmed
                .strip_prefix('\'')
                .and_then(|inner| inner.strip_suffix('\''))
        })
        .unwrap_or(trimmed)
        .trim();
    if stripped.is_empty() {
        return Err(BrowserPathError::Empty);
    }
    let without_trailing_slash = stripped
        .strip_suffix('/')
        .filter(|without| !without.is_empty())
        .unwrap_or(stripped);
    let path = expand_home(without_trailing_slash, home);
    if !path.is_absolute() {
        return Err(BrowserPathError::NotFound);
    }
    let path = if is_app_bundle(&path) {
        app_executable(&path).ok_or(BrowserPathError::NotFound)?
    } else {
        path
    };
    if !is_file(&path) {
        return Err(BrowserPathError::NotFound);
    }
    if !is_executable(&path) {
        return Err(BrowserPathError::NotExecutable);
    }
    if flatpak_browser(&path).is_some()
        && !flatpak_export_dirs(crate::host::data_dir().as_deref())
            .iter()
            .any(|directory| path.parent() == Some(directory.as_path()))
    {
        return Err(BrowserPathError::Unsupported);
    }
    let engine = Engine::classify_executable(&path).ok_or(BrowserPathError::Unsupported)?;
    Ok(InstalledBrowser {
        name: browser_display_name(&path),
        engine,
        path,
    })
}

fn expand_home(input: &str, home: Option<&Path>) -> PathBuf {
    if input == "~"
        && let Some(home) = home
    {
        return home.to_path_buf();
    }
    if let Some(rest) = input.strip_prefix("~/")
        && let Some(home) = home
    {
        return home.join(rest);
    }
    PathBuf::from(input)
}

fn is_app_bundle(path: &Path) -> bool {
    path.extension()
        .is_some_and(|extension| extension.eq_ignore_ascii_case("app"))
}

/// The executable of a macOS app bundle, from `CFBundleExecutable` in its Info.plist.
fn app_bundle_executable(bundle: &Path) -> Option<PathBuf> {
    let plist = plist_dict(&bundle.join("Contents/Info.plist"))?;
    let executable =
        bundle_executable_name(plist.get("CFBundleExecutable").and_then(Value::as_string)?)?;
    Some(bundle.join("Contents/MacOS").join(executable))
}

fn bundle_executable_name(executable: &str) -> Option<&str> {
    let executable = executable.trim();
    if executable.is_empty() {
        return None;
    }
    let mut components = Path::new(executable).components();
    match (components.next(), components.next()) {
        (Some(Component::Normal(_)), None) => Some(executable),
        _ => None,
    }
}

pub fn browser_display_name(path: &Path) -> String {
    let components: Vec<_> = path.components().collect();
    if let Some(index) = components.iter().rposition(|component| {
        Path::new(component.as_os_str())
            .extension()
            .is_some_and(|extension| extension.eq_ignore_ascii_case("app"))
    }) && let Some(name) = Path::new(components[index].as_os_str())
        .file_stem()
        .and_then(|stem| stem.to_str())
        && !name.is_empty()
    {
        return name.to_owned();
    }
    path.file_name()
        .and_then(|name| name.to_str())
        .map(str::to_owned)
        .unwrap_or_else(|| path.to_string_lossy().into_owned())
}

/// The engine of the app bundle holding `executable`, for binaries whose own name does not
/// reveal it.
pub(crate) fn bundle_engine(executable: &Path) -> Option<Engine> {
    bundle_id(executable).and_then(|id| engine_of_bundle_id(&id))
}

fn engine_of_bundle_id(id: &str) -> Option<Engine> {
    fn matches_prefix(id: &str, prefix: &str) -> bool {
        id == prefix
            || id
                .strip_prefix(prefix)
                .is_some_and(|rest| rest.starts_with('.'))
    }
    let id = id.to_ascii_lowercase();
    let firefox = [
        "org.mozilla.firefox",
        "org.mozilla.firefox-esr",
        "app.zen-browser.zen",
        "io.gitlab.librewolf-community",
        "one.ablaze.floorp",
        "org.waterfoxproject.waterfox",
    ];
    if firefox.iter().any(|prefix| matches_prefix(&id, prefix)) {
        Some(Engine::Firefox)
    } else if [
        "com.google.chrome",
        "org.chromium.chromium",
        "com.brave.browser",
        "com.microsoft.edgemac",
        "com.vivaldi.vivaldi",
        "net.imput.helium",
        "com.helium.browser",
    ]
    .iter()
    .any(|prefix| matches_prefix(&id, prefix))
    {
        Some(Engine::Chromium)
    } else {
        None
    }
}

/// The executable to sign in with: the saved choice while it is installed, else Automatic.
pub(crate) fn chosen_executable(platform: Platform, home: Option<&Path>) -> Option<PathBuf> {
    if !platform.uses_unix_paths() {
        return None;
    }
    if let SignInBrowser::Program(path) = SignInBrowser::load()
        && saved_program_usable(&path)
    {
        return Some(path);
    }
    let installed = installed_in(
        platform,
        home,
        &flatpak_export_dirs(crate::host::data_dir().as_deref()),
        &crate::host::path_variable(),
        &crate::host::is_file,
    );
    automatic_in(platform, &installed).map(|browser| browser.path.clone())
}

fn saved_program_usable(path: &Path) -> bool {
    if !Platform::detect().uses_unix_paths() {
        return false;
    }
    if !crate::host::exists_now(path) || !crate::host::is_executable(path) {
        return false;
    }
    if flatpak_browser(path).is_some()
        && !flatpak_export_dirs(crate::host::data_dir().as_deref())
            .iter()
            .any(|directory| path.parent() == Some(directory.as_path()))
    {
        return false;
    }
    Engine::classify_executable(path).is_some()
}

pub(crate) fn installed_in(
    platform: Platform,
    home: Option<&Path>,
    flatpak_exports: &[PathBuf],
    path_variable: &std::ffi::OsStr,
    exists: &dyn Fn(&Path) -> bool,
) -> Vec<InstalledBrowser> {
    let found: Vec<(String, PathBuf)> = match platform {
        Platform::Macos => MACOS_CHROME_APP_PATHS
            .iter()
            .chain(&MACOS_FIREFOX_APP_PATHS)
            .filter_map(|relative| {
                let path = application_roots(home)
                    .map(|root| root.join(relative))
                    .find(|path| exists(path))?;
                let name = relative.split(".app/").next().unwrap_or(relative);
                Some((name.to_owned(), path))
            })
            .collect(),
        Platform::Linux => {
            let mut found = Vec::new();
            let mut seen = Vec::new();
            for name in LINUX_CHROME_NAMES.iter().chain(LINUX_FIREFOX_NAMES.iter()) {
                let Some(path) = std::env::split_paths(path_variable)
                    .map(|directory| directory.join(name))
                    .find(|path| exists(path))
                else {
                    continue;
                };
                let key = std::fs::canonicalize(&path).unwrap_or_else(|_| path.clone());
                if seen.contains(&key) {
                    continue;
                }
                seen.push(key);
                found.push(((*name).to_owned(), path));
            }
            for (app_id, _) in FLATPAK_BROWSERS {
                if let Some(path) = flatpak_exports
                    .iter()
                    .map(|directory| directory.join(app_id))
                    .find(|path| exists(path))
                {
                    found.push((app_id.to_owned(), path));
                }
            }
            found
        }
        Platform::Windows | Platform::Wsl => Vec::new(),
    };
    let mut browsers: Vec<InstalledBrowser> = found
        .into_iter()
        .map(|(name, path)| InstalledBrowser {
            engine: Engine::of_executable(&path),
            name,
            path,
        })
        .collect();
    browsers.sort_by_key(|browser| browser.engine == Engine::Firefox);
    browsers
}

fn system_default(platform: Platform, installed: &[InstalledBrowser]) -> Option<&InstalledBrowser> {
    match platform {
        Platform::Macos => {
            let wanted = macos_default_bundle_id()?;
            installed.iter().find(|browser| {
                bundle_id(&browser.path).is_some_and(|id| id.eq_ignore_ascii_case(&wanted))
            })
        }
        Platform::Linux => {
            let output = crate::host::command("xdg-settings")
                .args(["get", "default-web-browser"])
                .output()
                .ok()?;
            desktop_entry_match(&String::from_utf8_lossy(&output.stdout), installed)
        }
        Platform::Windows | Platform::Wsl => None,
    }
}

fn plist_dict(path: &Path) -> Option<Dictionary> {
    if !path.is_file() {
        return None;
    }
    Value::from_file(path).ok()?.into_dictionary()
}

fn macos_default_bundle_id() -> Option<String> {
    let home = directories::BaseDirs::new()?.home_dir().to_path_buf();
    let handlers = home
        .join("Library/Preferences/com.apple.LaunchServices/com.apple.launchservices.secure.plist");
    handler_bundle_id(&plist_dict(&handlers)?)
}

/// The app LaunchServices opens https links with, falling back to http.
fn handler_bundle_id(handlers: &Dictionary) -> Option<String> {
    let entries = handlers.get("LSHandlers").and_then(Value::as_array)?;
    ["https", "http"].iter().find_map(|scheme| {
        entries
            .iter()
            .filter_map(Value::as_dictionary)
            .find(|entry| {
                entry.get("LSHandlerURLScheme").and_then(Value::as_string) == Some(*scheme)
            })?
            .get("LSHandlerRoleAll")
            .and_then(Value::as_string)
            .map(str::to_owned)
    })
}

/// `CFBundleIdentifier` of the app bundle holding `executable` (`X.app/Contents/MacOS/x`).
fn bundle_id(executable: &Path) -> Option<String> {
    let resolved = std::fs::canonicalize(executable).unwrap_or_else(|_| executable.to_path_buf());
    let info = resolved.parent()?.parent()?.join("Info.plist");
    if !info.is_file() {
        return None;
    }
    plist_dict(&info)?
        .get("CFBundleIdentifier")
        .and_then(Value::as_string)
        .map(str::to_owned)
}

/// The installed browser named like the desktop entry `xdg-settings` reports, as in `firefox.desktop`.
/// Edge Stable's desktop file is `microsoft-edge.desktop` while the executable is
/// `microsoft-edge-stable`. Brave's desktop file is `brave-browser.desktop` while the
/// executable on some distributions is `brave`. Vivaldi's desktop file is `vivaldi-stable.desktop`
/// while `vivaldi` and `vivaldi-stable` are the same program, listed as `vivaldi`. Fedora's
/// `firefox` RPM ships the Flathub id, `org.mozilla.firefox.desktop`. Helium's desktop file is
/// `helium.desktop` while the Arch package `helium-browser-bin` installs the executable as
/// `helium-browser`.
fn desktop_entry_match<'a>(
    entry: &str,
    installed: &'a [InstalledBrowser],
) -> Option<&'a InstalledBrowser> {
    let stem = entry.trim().trim_end_matches(".desktop");
    let names: &[&str] = match stem {
        "microsoft-edge" => &["microsoft-edge", "microsoft-edge-stable"],
        "brave-browser" => &["brave", "brave-browser", "brave-browser-stable"],
        "brave-origin" => &["brave-origin", "brave-origin-stable"],
        "vivaldi-stable" => &["vivaldi", "vivaldi-stable"],
        "org.mozilla.firefox" => &["org.mozilla.firefox", "firefox"],
        "helium" => &["helium", "helium-browser"],
        other => return installed.iter().find(|browser| browser.name == other),
    };
    names
        .iter()
        .find_map(|name| installed.iter().find(|browser| browser.name == *name))
}

#[cfg(test)]
mod tests {
    use std::ffi::OsString;

    use super::*;

    #[test]
    fn finds_installed_browsers_chromium_first_once_each() {
        let installed = [
            "/Applications/Zen.app/Contents/MacOS/zen",
            "/Users/joe/Applications/Zen.app/Contents/MacOS/zen",
            "/Users/joe/Applications/Helium.app/Contents/MacOS/Helium",
        ];
        let found = installed_in(
            Platform::Macos,
            Some(Path::new("/Users/joe")),
            &[],
            &OsString::new(),
            &|path| installed.iter().any(|known| path == Path::new(known)),
        );
        let names: Vec<(&str, Engine)> = found
            .iter()
            .map(|browser| (browser.name.as_str(), browser.engine))
            .collect();
        assert_eq!(
            names,
            [("Helium", Engine::Chromium), ("Zen", Engine::Firefox)]
        );
        assert_eq!(found[1].path, PathBuf::from(installed[0]));
    }

    #[test]
    fn reads_the_https_handler() {
        let entry = |pairs: &[(&str, &str)]| {
            let mut dict = Dictionary::new();
            for (key, value) in pairs {
                dict.insert((*key).to_owned(), Value::String((*value).to_owned()));
            }
            Value::Dictionary(dict)
        };
        let mut handlers = Dictionary::new();
        handlers.insert(
            "LSHandlers".to_owned(),
            Value::Array(vec![
                entry(&[
                    ("LSHandlerContentType", "public.html"),
                    ("LSHandlerRoleAll", "com.apple.safari"),
                ]),
                entry(&[
                    ("LSHandlerURLScheme", "http"),
                    ("LSHandlerRoleAll", "org.mozilla.firefox"),
                ]),
                entry(&[
                    ("LSHandlerURLScheme", "https"),
                    ("LSHandlerRoleAll", "app.zen-browser.zen"),
                ]),
            ]),
        );
        assert_eq!(
            handler_bundle_id(&handlers).as_deref(),
            Some("app.zen-browser.zen")
        );

        let mut empty = Dictionary::new();
        empty.insert("LSHandlers".to_owned(), Value::Array(Vec::new()));
        assert_eq!(handler_bundle_id(&empty), None);

        // Verify both XML and binary plist files parse through plist_dict.
        let dir = tempfile::tempdir().unwrap();
        let xml_path = dir.path().join("handlers.xml.plist");
        Value::Dictionary(handlers.clone())
            .to_file_xml(&xml_path)
            .unwrap();
        assert_eq!(
            handler_bundle_id(&plist_dict(&xml_path).unwrap()).as_deref(),
            Some("app.zen-browser.zen")
        );
        let bin_path = dir.path().join("handlers.bin.plist");
        Value::Dictionary(handlers)
            .to_file_binary(&bin_path)
            .unwrap();
        assert_eq!(
            handler_bundle_id(&plist_dict(&bin_path).unwrap()).as_deref(),
            Some("app.zen-browser.zen")
        );
    }

    #[test]
    fn matches_the_linux_desktop_entry_by_name() {
        let installed = installed_in(
            Platform::Linux,
            None,
            &[],
            &std::env::join_paths(["/usr/bin"]).unwrap(),
            &|path| path == Path::new("/usr/bin/chromium") || path == Path::new("/usr/bin/firefox"),
        );
        let found = desktop_entry_match("firefox.desktop\n", &installed).unwrap();
        assert_eq!(found.engine, Engine::Firefox);
        assert!(desktop_entry_match("org.gnome.Epiphany.desktop", &installed).is_none());
    }

    #[test]
    fn lists_edge_and_brave_and_matches_their_desktop_files() {
        let root = Path::new("/usr/bin");
        let installed = installed_in(
            Platform::Linux,
            None,
            &[],
            &std::env::join_paths([root]).unwrap(),
            &|path| {
                path == root.join("microsoft-edge-stable")
                    || path == root.join("brave")
                    || path == root.join("firefox")
            },
        );
        let names: Vec<&str> = installed
            .iter()
            .map(|browser| browser.name.as_str())
            .collect();
        assert_eq!(names, ["microsoft-edge-stable", "brave", "firefox"]);
        assert_eq!(
            desktop_entry_match("microsoft-edge.desktop\n", &installed)
                .map(|browser| browser.name.as_str()),
            Some("microsoft-edge-stable")
        );
        assert_eq!(
            desktop_entry_match("brave-browser.desktop", &installed)
                .map(|browser| browser.name.as_str()),
            Some("brave")
        );
        assert_eq!(installed[0].engine, Engine::Chromium);
        assert_eq!(installed[1].engine, Engine::Chromium);

        let vivaldi = installed_in(
            Platform::Linux,
            None,
            &[],
            &std::env::join_paths([root]).unwrap(),
            &|path| path == root.join("vivaldi"),
        );
        assert_eq!(
            desktop_entry_match("vivaldi-stable.desktop\n", &vivaldi)
                .map(|browser| browser.name.as_str()),
            Some("vivaldi")
        );

        let helium = installed_in(
            Platform::Linux,
            None,
            &[],
            &std::env::join_paths([root]).unwrap(),
            &|path| path == root.join("helium-browser"),
        );
        let found = desktop_entry_match("helium.desktop\n", &helium)
            .expect("Arch's helium-browser must be found and match helium.desktop");
        assert_eq!(found.path, root.join("helium-browser"));
        assert_eq!(found.engine, Engine::Chromium);

        let channels = installed_in(
            Platform::Linux,
            None,
            &[],
            &std::env::join_paths([root]).unwrap(),
            &|path| {
                path == root.join("microsoft-edge-beta")
                    || path == root.join("brave-browser-nightly")
            },
        );
        assert!(desktop_entry_match("microsoft-edge.desktop", &channels).is_none());
        assert!(desktop_entry_match("brave-browser.desktop", &channels).is_none());
        assert_eq!(
            desktop_entry_match("microsoft-edge-beta.desktop", &channels)
                .map(|browser| browser.name.as_str()),
            Some("microsoft-edge-beta")
        );
    }

    #[test]
    fn lists_brave_origin_and_matches_its_desktop_entry() {
        let root = Path::new("/test/bin");
        let path_variable = std::env::join_paths([root]).unwrap();
        for executable in ["brave-origin", "brave-origin-stable"] {
            let installed = installed_in(Platform::Linux, None, &[], &path_variable, &|path| {
                path == root.join(executable) || path == root.join("firefox")
            });
            let origin = desktop_entry_match("brave-origin.desktop\n", &installed)
                .expect("the default Brave Origin browser must be recognized");
            assert_eq!(origin.path, root.join(executable));
            assert_eq!(origin.engine, Engine::Chromium);
            assert_eq!(installed.first(), Some(origin));
            assert!(desktop_entry_match("brave-browser.desktop", &installed).is_none());
        }
    }

    #[test]
    fn lists_brave_origin_on_macos_after_brave() {
        let installed = [
            "/Applications/Brave Origin.app/Contents/MacOS/Brave Origin",
            "/Applications/Brave Browser.app/Contents/MacOS/Brave Browser",
        ];
        let found = installed_in(
            Platform::Macos,
            Some(Path::new("/Users/joe")),
            &[],
            &OsString::new(),
            &|path| installed.iter().any(|known| path == Path::new(known)),
        );
        let names: Vec<(&str, Engine)> = found
            .iter()
            .map(|browser| (browser.name.as_str(), browser.engine))
            .collect();
        assert_eq!(
            names,
            [
                ("Brave Browser", Engine::Chromium),
                ("Brave Origin", Engine::Chromium)
            ]
        );
        assert_eq!(found[1].path, PathBuf::from(installed[0]));
        // A folder with no Info.plist, so only the executable name can tell the engine.
        assert_eq!(
            Engine::classify_executable(Path::new(
                "/Volumes/External/Brave Origin.app/Contents/MacOS/Brave Origin"
            )),
            Some(Engine::Chromium)
        );
    }

    #[test]
    fn lists_flatpak_browsers_chromium_first_and_matches_their_desktop_entry() {
        let root = Path::new("/usr/bin");
        let system = Path::new("/var/lib/flatpak/exports/bin");
        let user = Path::new("/home/joe/.local/share/flatpak/exports/bin");
        let installed = installed_in(
            Platform::Linux,
            None,
            &[user.to_path_buf(), system.to_path_buf()],
            &std::env::join_paths([root]).unwrap(),
            &|path| {
                path == root.join("firefox")
                    || path == system.join("org.chromium.Chromium")
                    || path == system.join("org.mozilla.firefox")
                    || path == user.join("org.mozilla.firefox")
                    || path == system.join("org.gnome.Epiphany")
            },
        );
        let listed: Vec<(&str, Engine)> = installed
            .iter()
            .map(|browser| (browser.name.as_str(), browser.engine))
            .collect();
        assert_eq!(
            listed,
            [
                ("org.chromium.Chromium", Engine::Chromium),
                ("firefox", Engine::Firefox),
                ("org.mozilla.firefox", Engine::Firefox),
            ]
        );
        assert_eq!(installed[2].path, user.join("org.mozilla.firefox"));
        assert_eq!(
            desktop_entry_match("org.mozilla.firefox.desktop\n", &installed)
                .map(|browser| browser.name.as_str()),
            Some("org.mozilla.firefox")
        );
    }

    #[test]
    fn matches_the_packaged_firefox_by_its_reverse_dns_desktop_entry() {
        let root = Path::new("/usr/bin");
        let system = Path::new("/var/lib/flatpak/exports/bin");
        let installed = installed_in(
            Platform::Linux,
            None,
            &[system.to_path_buf()],
            &std::env::join_paths([root]).unwrap(),
            &|path| path == root.join("firefox") || path == system.join("com.google.Chrome"),
        );
        let found = desktop_entry_match("org.mozilla.firefox.desktop\n", &installed)
            .expect("Fedora's firefox package must match org.mozilla.firefox.desktop");
        assert_eq!(found.path, root.join("firefox"));
    }

    #[test]
    fn finds_zen_browser_as_its_macos_bundle_is_named() {
        let zen = "/Applications/Zen Browser.app/Contents/MacOS/zen";
        let found = installed_in(
            Platform::Macos,
            Some(Path::new("/Users/joe")),
            &[],
            &OsString::new(),
            &|path| path == Path::new(zen),
        );
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].name, "Zen Browser");
        assert_eq!(found[0].path, PathBuf::from(zen));
        assert_eq!(found[0].engine, Engine::Firefox);
    }

    #[cfg(unix)]
    #[test]
    fn rejects_a_flatpak_shaped_path_outside_export_folders() {
        let fake = "/tmp/flatpak/exports/bin/org.mozilla.firefox";
        assert_eq!(
            resolve_browser_path_in(fake, None, &|_| true, &|_| true, &|_| None).unwrap_err(),
            BrowserPathError::Unsupported
        );
    }

    #[test]
    fn runtime_classification_recognises_accepted_executable_aliases() {
        for path in [
            "/opt/waterfox/waterfox",
            "/usr/bin/firefox-esr",
            "/usr/bin/firefox-bin",
            "/Applications/Google Chrome.app/Contents/MacOS/Google Chrome",
        ] {
            assert!(Engine::classify(Path::new(path)).is_some(), "{path}");
        }
        assert_eq!(
            Engine::classify(Path::new("/opt/waterfox/waterfox")),
            Some(Engine::Firefox)
        );
        assert_eq!(
            Engine::classify_executable(Path::new("/usr/bin/chromedriver")),
            None
        );
        assert_eq!(
            Engine::classify_executable(Path::new("/usr/bin/zenity")),
            None
        );
        assert_eq!(
            engine_of_bundle_id("org.waterfoxproject.waterfox"),
            Some(Engine::Firefox)
        );
    }

    #[cfg(unix)]
    #[test]
    fn resolves_a_browser_executable_by_path_outside_the_usual_folders() {
        let chrome =
            "/Volumes/External/Applications/Google Chrome.app/Contents/MacOS/Google Chrome";
        let found = resolve_browser_path_in(
            &format!("  \"{chrome}\"  "),
            None,
            &|path| path == Path::new(chrome),
            &|_| true,
            &|_| None,
        )
        .unwrap();
        assert_eq!(found.path, PathBuf::from(chrome));
        assert_eq!(found.name, "Google Chrome");
        assert_eq!(found.engine, Engine::Chromium);
    }

    #[cfg(unix)]
    #[test]
    fn resolves_a_macos_app_bundle_to_its_executable() {
        let bundle = Path::new("/Volumes/External/Applications/Zen Browser.app");
        let executable = bundle.join("Contents/MacOS/zen");
        let found = resolve_browser_path_in(
            "/Volumes/External/Applications/Zen Browser.app/",
            None,
            &|path| path == executable,
            &|_| true,
            &|path| (path == bundle).then(|| executable.clone()),
        )
        .unwrap();
        assert_eq!(found.path, executable);
        assert_eq!(found.name, "Zen Browser");
        assert_eq!(found.engine, Engine::Firefox);
    }

    #[cfg(unix)]
    #[test]
    fn expands_a_home_relative_browser_path() {
        let executable = Path::new("/Users/joe/Applications/Zen.app/Contents/MacOS/zen");
        let found = resolve_browser_path_in(
            "~/Applications/Zen.app/Contents/MacOS/zen",
            Some(Path::new("/Users/joe")),
            &|path| path == executable,
            &|_| true,
            &|_| None,
        )
        .unwrap();
        assert_eq!(found.path, executable);
        assert_eq!(found.engine, Engine::Firefox);
    }

    #[test]
    fn rejects_an_empty_or_missing_browser_path() {
        let missing =
            resolve_browser_path_in(" /no/such/browser ", None, &|_| false, &|_| true, &|_| None);
        assert_eq!(missing.unwrap_err(), BrowserPathError::NotFound);
        assert_eq!(
            resolve_browser_path_in("   ", None, &|_| true, &|_| true, &|_| None).unwrap_err(),
            BrowserPathError::Empty
        );
        assert_eq!(
            resolve_browser_path_in("\"\"", None, &|_| true, &|_| true, &|_| None).unwrap_err(),
            BrowserPathError::Empty
        );
        assert_eq!(
            resolve_browser_path_in("/no/such/Browser.app", None, &|_| true, &|_| true, &|_| {
                None
            },)
            .unwrap_err(),
            BrowserPathError::NotFound
        );
    }

    #[cfg(unix)]
    #[test]
    fn rejects_relative_non_executable_and_unsupported_browser_paths() {
        assert_eq!(
            resolve_browser_path_in(
                "Applications/Zen.app/Contents/MacOS/zen",
                None,
                &|_| true,
                &|_| true,
                &|_| None,
            )
            .unwrap_err(),
            BrowserPathError::NotFound
        );
        assert_eq!(
            resolve_browser_path_in(
                "/usr/bin/google-chrome",
                None,
                &|_| true,
                &|_| false,
                &|_| None,
            )
            .unwrap_err(),
            BrowserPathError::NotExecutable
        );
        for not_a_browser in [
            "/usr/bin/safari",
            "/usr/bin/zenity",
            "/usr/bin/chromedriver",
        ] {
            assert_eq!(
                resolve_browser_path_in(not_a_browser, None, &|_| true, &|_| true, &|_| None)
                    .unwrap_err(),
                BrowserPathError::Unsupported,
                "{not_a_browser}"
            );
        }
    }

    #[test]
    fn recognises_browser_bundles_by_identifier() {
        for id in [
            "org.mozilla.firefox",
            "app.zen-browser.zen",
            "io.gitlab.librewolf-community",
            "one.ablaze.floorp",
        ] {
            assert_eq!(engine_of_bundle_id(id), Some(Engine::Firefox), "{id}");
        }
        for id in [
            "com.google.Chrome",
            "org.chromium.Chromium",
            "com.brave.Browser",
            "com.brave.Browser.origin",
            "com.microsoft.edgemac",
            "com.vivaldi.Vivaldi",
        ] {
            assert_eq!(engine_of_bundle_id(id), Some(Engine::Chromium), "{id}");
        }
        assert_eq!(engine_of_bundle_id("company.thebrowser.Browser"), None);
        assert_eq!(engine_of_bundle_id("com.apple.Safari"), None);
        assert_eq!(engine_of_bundle_id("com.acme.brave-helper"), None);
        assert_eq!(engine_of_bundle_id("com.acme.firefox-helper"), None);
        assert_eq!(
            engine_of_bundle_id("com.google.Chrome.canary"),
            Some(Engine::Chromium)
        );
        assert_eq!(engine_of_bundle_id("org.mozilla.firefoxesque"), None);
    }

    #[test]
    fn bundle_executable_must_be_a_plain_file_name() {
        assert_eq!(bundle_executable_name("zen"), Some("zen"));
        assert_eq!(
            bundle_executable_name(" Google Chrome "),
            Some("Google Chrome")
        );
        assert_eq!(bundle_executable_name(""), None);
        assert_eq!(bundle_executable_name("../curl"), None);
        assert_eq!(bundle_executable_name("/usr/bin/curl"), None);
        assert_eq!(bundle_executable_name("bin/zen"), None);
    }

    #[cfg(unix)]
    #[test]
    fn reads_a_macos_bundle_info_plist() {
        let directory = tempfile::tempdir().unwrap();
        let bundle = directory.path().join("Zen Browser.app");
        std::fs::create_dir_all(bundle.join("Contents/MacOS")).unwrap();
        std::fs::write(
            bundle.join("Contents/Info.plist"),
            r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0"><dict>
<key>CFBundleExecutable</key><string>renamed-binary</string>
<key>CFBundleIdentifier</key><string>app.zen-browser.zen</string>
</dict></plist>"#,
        )
        .unwrap();
        let executable = bundle.join("Contents/MacOS/renamed-binary");
        std::fs::write(&executable, b"").unwrap();
        assert_eq!(app_bundle_executable(&bundle), Some(executable.clone()));
        assert_eq!(bundle_engine(&executable), Some(Engine::Firefox));
        let link = directory.path().join("my-browser");
        std::os::unix::fs::symlink(&executable, &link).unwrap();
        assert_eq!(bundle_engine(&link), Some(Engine::Firefox));
    }

    #[test]
    fn parses_the_saved_choice() {
        assert_eq!(SignInBrowser::parse(" \n"), SignInBrowser::Automatic);
        assert_eq!(SignInBrowser::parse(IN_APP), SignInBrowser::InApp);
        assert_eq!(
            SignInBrowser::parse("/Applications/Zen.app/Contents/MacOS/zen\n"),
            SignInBrowser::Program(PathBuf::from("/Applications/Zen.app/Contents/MacOS/zen"))
        );
    }

    #[test]
    fn validates_custom_user_agents() {
        assert_eq!(validate_user_agent(""), Ok(None));
        assert_eq!(validate_user_agent("   \t\n  "), Ok(None));
        assert_eq!(
            validate_user_agent("  Mozilla/5.0 Custom/1.0  "),
            Ok(Some("Mozilla/5.0 Custom/1.0".to_owned()))
        );
        for invalid in [
            "Mozilla/5.0\nEvil: 1",
            "Mozilla/5.0\r\nX-Test: 1",
            "Mozilla/5.0\0Evil",
            "Mozilla/5.0\x7fEvil",
            "Mozilla/5.0\u{2028}Evil",
            "Mozilla/5.0\u{202E}Evil",
            "Mozilla/5.0 日本語",
        ] {
            assert_eq!(
                validate_user_agent(invalid),
                Err(UserAgentError::InvalidChars),
                "{invalid:?}"
            );
        }
        let exact = "a".repeat(MAX_USER_AGENT_LEN);
        assert_eq!(validate_user_agent(&exact), Ok(Some(exact)));
        let too_long = "a".repeat(MAX_USER_AGENT_LEN + 1);
        assert_eq!(validate_user_agent(&too_long), Err(UserAgentError::TooLong));
    }

    #[test]
    fn saves_loads_and_clears_custom_user_agent() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("nested").join(USER_AGENT_FILE);
        assert_eq!(load_user_agent_from(&path), None);
        save_user_agent_to(&path, Some("  Mozilla/5.0 Test/2.0  ")).unwrap();
        assert_eq!(
            load_user_agent_from(&path).as_deref(),
            Some("Mozilla/5.0 Test/2.0")
        );
        assert!(save_user_agent_to(&path, Some("bad\nua")).is_err());
        assert_eq!(
            load_user_agent_from(&path).as_deref(),
            Some("Mozilla/5.0 Test/2.0")
        );
        // A failed temp-file write leaves the previously saved value intact.
        let temp_path = path.with_file_name(format!(".{USER_AGENT_FILE}.tmp"));
        std::fs::create_dir(&temp_path).unwrap();
        assert!(save_user_agent_to(&path, Some("Mozilla/5.0 Replaced/3.0")).is_err());
        assert_eq!(
            load_user_agent_from(&path).as_deref(),
            Some("Mozilla/5.0 Test/2.0")
        );
        std::fs::remove_dir(&temp_path).unwrap();
        save_user_agent_to(&path, Some("   ")).unwrap();
        assert!(!path.exists());
        assert_eq!(load_user_agent_from(&path), None);
        // Clearing an already-absent file succeeds.
        save_user_agent_to(&path, None).unwrap();
        // Oversized persisted files are ignored without loading the whole file.
        std::fs::write(&path, vec![b' '; MAX_USER_AGENT_LEN * 5]).unwrap();
        assert_eq!(load_user_agent_from(&path), None);
    }
}
