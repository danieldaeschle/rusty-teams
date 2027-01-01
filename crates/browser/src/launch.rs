use std::ffi::OsString;
use std::net::{Ipv4Addr, TcpStream};
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::time::Duration;

use crate::config::{Config, Engine, Platform, flatpak_browser};
use crate::error::BrowserError;
use crate::pipe::PipeConnection;

#[derive(Debug, Clone)]
pub struct LaunchRequest {
    pub headless: bool,
    pub start_urls: Vec<String>,
}

pub trait Launcher: Send + Sync {
    /// Starts the browser. A Chromium browser on the debugging pipe comes back with the app's end
    /// of it; a browser on a debugging port with `None`.
    fn spawn(&self, request: &LaunchRequest) -> Result<Option<PipeConnection>, BrowserError>;

    /// Stops a browser that holds this profile without the app having started it in this run,
    /// for example one an earlier app version left running on a debugging port, or a Firefox
    /// that closed its port and kept the profile lock.
    fn stop_profile_holder(&self) -> Result<(), BrowserError> {
        Ok(())
    }
    fn kill_listener(&self, port: u16) -> Result<(), BrowserError>;

    /// Lets the browser on `port` quit cleanly and returns once it is gone.
    fn terminate_listener(&self, port: u16) -> Result<(), BrowserError> {
        self.kill_listener(port)
    }

    /// The PID of the browser on `port`, when this launcher can signal it by PID.
    fn browser_pid(&self, _port: u16) -> Option<String> {
        None
    }

    /// The PID of the running browser, to bring its window forward.
    fn window_pid(&self, _port: u16) -> Option<u32> {
        None
    }

    /// The PID and the `.app` of the pipe browser this launcher started, on macOS.
    fn app_bundle(&self) -> Option<(u32, std::path::PathBuf)> {
        None
    }

    /// Gives `pid` until `term_at` to quit by itself, then SIGTERM, and waits until `give_up`.
    fn stop_pid(
        &self,
        _pid: &str,
        _term_at: std::time::Instant,
        _give_up: std::time::Instant,
    ) -> Result<(), BrowserError> {
        Ok(())
    }

    /// Whether the pipe browser this launcher started still runs; `None` when this launcher
    /// does not track one.
    fn child_alive(&self) -> Option<bool> {
        None
    }

    /// Who listens on `port`; `None` when that cannot be told.
    fn runs_own_profile(&self, _port: u16) -> Option<Owner> {
        None
    }

    /// Whether `pid` still runs as this user, told without starting a program. `false` when
    /// that cannot be told, which makes the caller check the port's owner again.
    fn alive(&self, _pid: u32) -> bool {
        false
    }
}

/// The program listening on the debugging port.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Owner {
    /// Another user's program or a browser of another profile.
    Other,
    /// The browser of this profile, as process `pid`.
    This { pid: u32 },
}

const LISTEN_PROBE: Duration = Duration::from_millis(200);

/// Of `candidates`, the port where this profile's browser already runs, else the first one
/// nothing listens on. A port held by another user or profile is never chosen; one whose
/// owner cannot be told is taken as this profile's.
pub fn own_port(launcher: &dyn Launcher, candidates: &[u16]) -> Option<u16> {
    candidates
        .iter()
        .copied()
        .find(|port| listening(*port) && launcher.runs_own_profile(*port) != Some(Owner::Other))
        .or_else(|| candidates.iter().copied().find(|port| !listening(*port)))
}

/// [`own_port`] of `candidates`, but this profile's browser already running on a `fallbacks`
/// port wins, and when every candidate is held by another profile the first free fallback is
/// taken. A fallback port is adopted only when its listener is known to run this profile.
pub fn own_port_with_fallbacks(
    launcher: &dyn Launcher,
    candidates: &[u16],
    fallbacks: &[u16],
) -> Option<u16> {
    fallbacks
        .iter()
        .copied()
        .find(|port| {
            listening(*port) && matches!(launcher.runs_own_profile(*port), Some(Owner::This { .. }))
        })
        .or_else(|| own_port(launcher, candidates))
        .or_else(|| fallbacks.iter().copied().find(|port| !listening(*port)))
}

/// Below the range Linux and macOS take the ports of outgoing connections from, so the port is
/// still free when the browser starts.
const PRIVATE_PORTS: std::ops::Range<u16> = 10_000..32_768;
const PRIVATE_PORT_TRIES: usize = 32;

/// The port for a Firefox of this profile: the one a Firefox left running on it serves, else a
/// random free one. Until the app opens the only session Firefox allows, any program that
/// knows the port could take it. `None` for every other browser.
pub fn firefox_port(config: &Config) -> Option<u16> {
    let platform = config.platform;
    if config.engine != Engine::Firefox || !matches!(platform, Platform::Linux | Platform::Macos) {
        return None;
    }
    crate::process::firefox_profile_holder(platform, &config.profile)
        .filter(|pid| firefox_holder_still_serving(platform, pid))
        .and_then(|pid| crate::process::firefox_debug_port(platform, &pid))
        .or_else(random_free_port)
}

pub(crate) fn random_free_port() -> Option<u16> {
    let span = u64::from(PRIVATE_PORTS.end - PRIVATE_PORTS.start);
    (0..PRIVATE_PORT_TRIES)
        .map(|_| PRIVATE_PORTS.start + (crate::browser::random_u64() % span) as u16)
        .find(|port| std::net::TcpListener::bind((Ipv4Addr::LOCALHOST, *port)).is_ok())
}

pub(crate) fn listening(port: u16) -> bool {
    TcpStream::connect_timeout(&(Ipv4Addr::LOCALHOST, port).into(), LISTEN_PROBE).is_ok()
}

/// [`listening`] without blocking a runtime thread.
pub(crate) async fn answers(port: u16) -> bool {
    let connect = tokio::net::TcpStream::connect((Ipv4Addr::LOCALHOST, port));
    matches!(tokio::time::timeout(LISTEN_PROBE, connect).await, Ok(Ok(_)))
}

pub struct ArgumentSpec<'a> {
    pub port: u16,
    /// DevTools over `--remote-debugging-pipe` instead of `port` (Chromium only).
    pub pipe: bool,
    pub profile: &'a str,
    pub headless: bool,
    pub user_agent: &'a str,
    /// Explicit override configured by the user; applies to visible sign-in windows too.
    pub custom_user_agent: Option<&'a str>,
    pub start_urls: &'a [String],
}

const HEADLESS_MEMORY_FLAGS: [&str; 10] = [
    "--disable-features=Translate,MediaRouter,OptimizationHints,WebUIOmniboxPopup,WebUIOmniboxAimPopup",
    "--disable-background-networking",
    "--disable-component-update",
    "--disable-component-extensions-with-background-pages",
    "--disable-default-apps",
    "--disable-sync",
    "--disable-breakpad",
    "--disable-client-side-phishing-detection",
    "--disable-extensions",
    "--disable-gpu",
];

pub fn chrome_arguments(spec: &ArgumentSpec) -> Vec<String> {
    let debugging = if spec.pipe {
        "--remote-debugging-pipe".to_owned()
    } else {
        format!("--remote-debugging-port={}", spec.port)
    };
    let mut arguments = vec![
        debugging,
        format!("--user-data-dir={}", spec.profile),
        "--no-first-run".into(),
        "--no-default-browser-check".into(),
    ];
    let custom_agent = spec.custom_user_agent.and_then(|agent| {
        crate::sign_in_choice::validate_user_agent(agent)
            .ok()
            .flatten()
    });
    if spec.headless {
        let agent = custom_agent.as_deref().unwrap_or(spec.user_agent);
        arguments.extend([
            "--headless=new".into(),
            format!("--user-agent={agent}"),
            "--window-size=1400,1000".into(),
        ]);
        arguments.extend(HEADLESS_MEMORY_FLAGS.iter().map(|flag| (*flag).to_owned()));
    } else if let Some(agent) = custom_agent {
        arguments.push(format!("--user-agent={agent}"));
    }
    arguments.extend(spec.start_urls.iter().cloned());
    arguments
}

/// Firefox keeps its own user agent unless the user configures a custom one in `user.js`:
/// headless Firefox does not mark itself, so Microsoft accepts it by default.
pub fn firefox_arguments(spec: &ArgumentSpec) -> Vec<String> {
    let mut arguments = vec![
        format!("--remote-debugging-port={}", spec.port),
        "--profile".into(),
        spec.profile.into(),
        "--no-remote".into(),
    ];
    if spec.headless {
        arguments.extend(["--headless".into(), "--window-size=1400,1000".into()]);
    }
    arguments.extend(spec.start_urls.iter().cloned());
    arguments
}

/// Prefs for the app's own Firefox profile: no first-run pages, no restored tabs, no quit prompts,
/// no Safe Mode, and no shutdown clearing.
const FIREFOX_PREFS: &str = r#"user_pref("browser.shell.checkDefaultBrowser", false);
user_pref("browser.startup.homepage_override.mstone", "ignore");
user_pref("browser.startup.page", 0);
user_pref("browser.aboutwelcome.enabled", false);
user_pref("browser.sessionstore.resume_from_crash", false);
user_pref("browser.tabs.warnOnClose", false);
user_pref("browser.warnOnQuit", false);
user_pref("datareporting.policy.dataSubmissionPolicyBypassNotification", true);
user_pref("toolkit.telemetry.reportingpolicy.firstRun", false);
// A browser the app stopped hard counts as a startup crash; Safe Mode would hang a headless start.
user_pref("toolkit.startup.max_resumed_crashes", -1);
user_pref("zen.welcome-screen.seen", true);
// The profile is the app's session store: Teams keeps its MSAL token cache in localStorage and
// the cache key in a cookie. LibreWolf and other hardened Firefox builds clear cookies and site
// storage on shutdown by default, which throws that cache away and asks for sign-in on every run.
user_pref("privacy.sanitize.sanitizeOnShutdown", false);
user_pref("privacy.clearOnShutdown_v2.cookiesAndStorage", false);
user_pref("privacy.clearOnShutdown.cookies", false);
user_pref("privacy.clearOnShutdown.offlineApps", false);
"#;

const FIREFOX_USER_AGENT_PREF: &str = "general.useragent.override";

fn firefox_prefs(validated_user_agent: Option<&str>) -> String {
    let mut prefs = FIREFOX_PREFS.to_owned();
    if let Some(valid) = validated_user_agent
        && let Ok(encoded) = serde_json::to_string(valid)
    {
        prefs.push_str(&format!(
            "user_pref(\"{FIREFOX_USER_AGENT_PREF}\", {encoded});\n"
        ));
    }
    prefs
}

/// Firefox persists values copied from `user.js` into `prefs.js`, so omitting the line alone
/// would leave a cleared override active on subsequent launches.
fn strip_firefox_user_agent_pref(profile: &Path) -> std::io::Result<()> {
    let prefs_path = profile.join("prefs.js");
    let raw = match std::fs::read(&prefs_path) {
        Ok(raw) => raw,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(error),
    };
    let needle = format!("user_pref(\"{FIREFOX_USER_AGENT_PREF}\",");
    let mut changed = false;
    let mut filtered = Vec::with_capacity(raw.len());
    for line in raw.split_inclusive(|&byte| byte == b'\n') {
        let text = String::from_utf8_lossy(line);
        if text.trim_start().starts_with(&needle) {
            changed = true;
            continue;
        }
        filtered.extend_from_slice(line);
    }
    if changed {
        let temp_path = profile.join("prefs.js.tmp");
        if let Err(error) = std::fs::write(&temp_path, filtered) {
            let _ = std::fs::remove_file(&temp_path);
            return Err(error);
        }
        if let Err(error) = std::fs::rename(&temp_path, &prefs_path) {
            let _ = std::fs::remove_file(&temp_path);
            return Err(error);
        }
    }
    Ok(())
}

fn write_firefox_prefs(profile: &str, custom_user_agent: Option<&str>) -> std::io::Result<()> {
    let mut builder = std::fs::DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
        builder.mode(0o700);
        builder.create(profile)?;
        // Tighten profiles created by earlier versions too.
        if let Err(error) =
            std::fs::set_permissions(profile, std::fs::Permissions::from_mode(0o700))
        {
            log::warn!("could not restrict Firefox profile permissions: {error}");
        }
    }
    #[cfg(not(unix))]
    builder.create(profile)?;
    let profile_path = Path::new(profile);
    let valid_override = custom_user_agent.and_then(|agent| {
        crate::sign_in_choice::validate_user_agent(agent)
            .ok()
            .flatten()
    });
    if valid_override.is_none() {
        strip_firefox_user_agent_pref(profile_path)?;
    }
    std::fs::write(
        profile_path.join("user.js"),
        firefox_prefs(valid_override.as_deref()),
    )
}

pub fn user_agent(platform: Platform, major: u32) -> String {
    let system = match platform {
        Platform::Linux => "X11; Linux x86_64",
        Platform::Macos => "Macintosh; Intel Mac OS X 10_15_7",
        Platform::Windows | Platform::Wsl => "Windows NT 10.0; Win64; x64",
    };
    format!(
        "Mozilla/5.0 ({system}) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/{major}.0.0.0 Safari/537.36"
    )
}

pub(crate) fn major_from_directory_names<'a>(names: impl Iterator<Item = &'a str>) -> Option<u32> {
    names
        .filter_map(|name| {
            let parts: Vec<&str> = name.split('.').collect();
            let numeric = parts.len() == 4 && parts.iter().all(|part| part.parse::<u32>().is_ok());
            numeric.then(|| parts[0].parse::<u32>().ok())?
        })
        .max()
}

/// The Chromium major from `--version`. Forks print their own version first, as in
/// "Helium 0.21.3.1 (Chromium 157.0.8103.78)", so the highest major wins.
pub(crate) fn major_from_version_output(output: &str) -> Option<u32> {
    output
        .split(|character: char| character.is_whitespace() || character == '(' || character == ')')
        .filter(|word| word.contains('.'))
        .filter_map(|word| word.split('.').next()?.parse::<u32>().ok())
        .max()
}

const FALLBACK_MAJOR: u32 = 150;

/// Only strip the exact file set by app_base::linux_fonts.
const OWN_FONT_FILE: &str = "RUSTY_TEAMS_FONTCONFIG_FILE";

fn strip_app_fontconfig(command: &mut Command) {
    if app_fontconfig_is_set(|key| std::env::var_os(key)) {
        command.env_remove("FONTCONFIG_FILE");
    }
    command.env_remove(OWN_FONT_FILE);
}

fn app_fontconfig_is_set(lookup: impl Fn(&str) -> Option<std::ffi::OsString>) -> bool {
    let installed = lookup(OWN_FONT_FILE);
    installed.is_some() && installed == lookup("FONTCONFIG_FILE")
}

fn chrome_major(platform: Platform, executable: &Path) -> u32 {
    let detected = match platform {
        Platform::Linux | Platform::Macos => {
            let mut command = crate::host::command(executable);
            strip_app_fontconfig(&mut command);
            command.arg("--version").output().ok().and_then(|output| {
                major_from_version_output(&String::from_utf8_lossy(&output.stdout))
            })
        }
        Platform::Windows | Platform::Wsl => executable
            .parent()
            .and_then(|parent| std::fs::read_dir(parent).ok())
            .and_then(|entries| {
                let names: Vec<String> = entries
                    .flatten()
                    .map(|entry| entry.file_name().to_string_lossy().into_owned())
                    .collect();
                major_from_directory_names(names.iter().map(String::as_str))
            }),
    };
    detected.unwrap_or(FALLBACK_MAJOR)
}

pub struct SystemLauncher {
    config: Config,
    /// The browser this launcher started last on the debugging pipe. It is signalled as the app's
    /// own child, never by a PID looked up on the host, and its own reaper thread waits for it,
    /// so its PID cannot be reused while it is held. Inside a Flatpak the child is
    /// `flatpak-spawn`, which passes SIGTERM on and, started with `--watch-bus`, takes the host
    /// browser down with the app.
    child: std::sync::Mutex<Option<Arc<PipeChild>>>,
}

/// One pipe browser and whether it has exited. Shared by the launcher, which signals it, and
/// its reaper thread, which is the only one that waits for it.
struct PipeChild {
    child: std::sync::Mutex<std::process::Child>,
    exited: std::sync::atomic::AtomicBool,
}

impl PipeChild {
    fn alive(&self) -> bool {
        if self.exited.load(std::sync::atomic::Ordering::SeqCst) {
            return false;
        }
        let running = self
            .child
            .lock()
            .is_ok_and(|mut child| matches!(child.try_wait(), Ok(None)));
        if !running {
            self.exited.store(true, std::sync::atomic::Ordering::SeqCst);
        }
        running
    }

    fn pid(&self) -> u32 {
        self.child.lock().map_or(0, |child| child.id())
    }

    fn signal(&self, signal: ChildSignal) {
        if self.exited.load(std::sync::atomic::Ordering::SeqCst) {
            return;
        }
        let Ok(mut child) = self.child.lock() else {
            return;
        };
        // The exit check and the kill share one guard: once reaped, the PID may belong to
        // another process.
        if !matches!(child.try_wait(), Ok(None)) {
            self.exited.store(true, std::sync::atomic::Ordering::SeqCst);
            return;
        }
        match signal {
            ChildSignal::Kill => {
                let _ = child.kill();
            }
            #[cfg(unix)]
            ChildSignal::Terminate => {
                // SAFETY: plain kill(2) on our own child, which only its reaper waits for.
                unsafe { libc::kill(child.id() as libc::pid_t, libc::SIGTERM) };
            }
            #[cfg(not(unix))]
            ChildSignal::Terminate => {
                let _ = child.kill();
            }
        }
    }

    /// Waits until the process has exited, at most until `give_up`.
    fn exited_by(&self, give_up: std::time::Instant) -> bool {
        while self.alive() {
            if std::time::Instant::now() >= give_up {
                return false;
            }
            std::thread::sleep(CHILD_POLL);
        }
        true
    }
}

/// Waits for `child` until it exits, so it leaves no zombie, polling so the signalling side can
/// always take the lock.
fn reap_when_exited(child: Arc<PipeChild>) {
    while child.alive() {
        std::thread::sleep(CHILD_POLL * 5);
    }
}

impl SystemLauncher {
    pub fn new(config: Config) -> SystemLauncher {
        SystemLauncher {
            config,
            child: std::sync::Mutex::new(None),
        }
    }

    fn pipe_child(&self) -> Option<Arc<PipeChild>> {
        self.child.lock().ok()?.clone()
    }

    #[cfg(unix)]
    fn spawn_on_pipe(&self, command: &mut Command) -> Result<PipeConnection, BrowserError> {
        let (child, pipe) = crate::pipe::spawn_with_pipe(command)?;
        let child = Arc::new(PipeChild {
            child: std::sync::Mutex::new(child),
            exited: std::sync::atomic::AtomicBool::new(false),
        });
        if let Ok(mut held) = self.child.lock() {
            // An earlier browser keeps its own reaper, which waits for it until it is gone.
            *held = Some(child.clone());
        }
        std::thread::spawn(move || reap_when_exited(child));
        Ok(pipe)
    }

    #[cfg(not(unix))]
    fn spawn_on_pipe(&self, _command: &mut Command) -> Result<PipeConnection, BrowserError> {
        Err(BrowserError::Launch(std::io::Error::other(
            "the debugging pipe needs Linux or macOS",
        )))
    }

    /// Stops the pipe browser this launcher started: SIGTERM, then SIGKILL after `term_wait`.
    /// Inside a Flatpak only SIGTERM reaches the host browser through `flatpak-spawn`, so it
    /// always goes first there.
    fn stop_child(&self, term_wait: Duration) -> bool {
        let Some(child) = self.pipe_child() else {
            return true;
        };
        if !child.alive() {
            return true;
        }
        child.signal(ChildSignal::Terminate);
        if child.exited_by(std::time::Instant::now() + term_wait) {
            return true;
        }
        child.signal(ChildSignal::Kill);
        child.exited_by(std::time::Instant::now() + crate::process::EXIT_WAIT)
    }
}

// Launch Services can route a Dock click to our windowless Chrome if it registered
// first. Opt in because starting the personal browser can restore the user's tabs.
#[cfg(target_os = "macos")]
fn chrome_bundle(executable: &Path, headless: bool, enabled: bool) -> Option<&Path> {
    if enabled && headless && executable.ends_with("Google Chrome.app/Contents/MacOS/Google Chrome")
    {
        executable.ancestors().nth(3)
    } else {
        None
    }
}

// A reused session counts as a start too. Never reopen the personal browser
// when the watchdog later replaces a hung or closed session.
#[cfg(target_os = "macos")]
pub(crate) static FIRST_CHROME_START: std::sync::Once = std::sync::Once::new();

#[cfg(target_os = "macos")]
fn start_chrome_first(executable: &Path, headless: bool) {
    let enabled = std::env::var("TEAMS_CHROME_FIRST").as_deref() == Ok("1");
    FIRST_CHROME_START.call_once(|| {
        let Some(bundle) = chrome_bundle(executable, headless, enabled) else {
            return;
        };
        let running = any_own_process(|process| process.exe() == Some(executable));
        if running != Some(false) {
            return;
        }
        // Open the bundle in the background, without Teams URLs, profile or debug port.
        let _ = Command::new("/usr/bin/open")
            .arg("-gj")
            .arg(bundle)
            .status();
    });
}

/// The `.app` an executable on macOS lies in.
fn bundle_of(executable: &Path) -> Option<&Path> {
    let macos = executable.parent()?;
    let contents = macos.parent()?;
    let bundle = contents.parent()?;
    (macos.ends_with("Contents/MacOS") && bundle.extension()? == "app").then_some(bundle)
}

/// The `.app` of a Firefox-family session browser. Launch Services treats every process from
/// that bundle as the same app, so a headless start would otherwise own the Dock icon (#897).
#[cfg(any(test, target_os = "macos"))]
fn firefox_bundle(executable: &Path) -> Option<&Path> {
    let macos = executable.parent()?;
    if macos.file_name()? != "MacOS" {
        return None;
    }
    let contents = macos.parent()?;
    if contents.file_name()? != "Contents" {
        return None;
    }
    let bundle = contents.parent()?;
    matches!(
        bundle.file_name()?.to_str()?,
        "Firefox.app" | "Zen.app" | "Zen Browser.app" | "LibreWolf.app" | "Floorp.app"
    )
    .then_some(bundle)
}

#[cfg(any(test, target_os = "macos"))]
fn process_matches_executable(
    exe: Option<&Path>,
    name: &std::ffi::OsStr,
    executable: &Path,
) -> bool {
    let matches_name = |candidate: &std::ffi::OsStr, base: &std::ffi::OsStr| {
        if candidate == base {
            return true;
        }
        // Firefox used to exec Contents/MacOS/firefox-bin; the process name may still be that.
        let base_bytes = base.as_encoded_bytes();
        let bytes = candidate.as_encoded_bytes();
        bytes.len() == base_bytes.len() + 4
            && bytes.starts_with(base_bytes)
            && bytes.ends_with(b"-bin")
    };
    let Some(base) = executable.file_name() else {
        return exe == Some(executable);
    };
    match exe {
        Some(path) => {
            path == executable
                || (path.parent() == executable.parent()
                    && path
                        .file_name()
                        .is_some_and(|file_name| matches_name(file_name, base)))
        }
        None => matches_name(name, base),
    }
}

// A reused session counts as a start too. Never reopen the personal browser when the
// watchdog later replaces a hung or closed session.
#[cfg(target_os = "macos")]
pub(crate) static FIRST_FIREFOX_START: std::sync::Once = std::sync::Once::new();

/// How long the personal Firefox has to appear after `open -gj` before the session starts.
#[cfg(target_os = "macos")]
const FIREFOX_FIRST_WAIT: Duration = Duration::from_secs(8);

/// Starts the user's Firefox-family app in the background when it is closed, so a later Dock
/// click opens that app instead of the windowless Teams session. Runs for a visible sign-in
/// start too: going headless stops that process and starts another.
#[cfg(target_os = "macos")]
fn start_firefox_first(executable: &Path) {
    FIRST_FIREFOX_START.call_once(|| {
        let Some(bundle) = firefox_bundle(executable) else {
            return;
        };
        if firefox_already_running(executable) {
            return;
        }
        // Open the bundle in the background, without Teams URLs, profile or debug port.
        let _ = Command::new("/usr/bin/open")
            .arg("-gj")
            .arg(bundle)
            .status();
        let give_up = std::time::Instant::now() + FIREFOX_FIRST_WAIT;
        while std::time::Instant::now() < give_up {
            if firefox_already_running(executable) {
                return;
            }
            std::thread::sleep(CHILD_POLL);
        }
        log::warn!(
            "personal {} did not start before the Teams session browser",
            executable.display()
        );
    });
}

#[cfg(target_os = "macos")]
fn firefox_already_running(executable: &Path) -> bool {
    any_own_process(|process| process_matches_executable(process.exe(), process.name(), executable))
        == Some(true)
}

/// Whether one of this user's processes matches. The browser of another user who is signed in on
/// the same Mac does not count. `None` when the processes cannot be read.
#[cfg(target_os = "macos")]
fn any_own_process(matches: impl Fn(&sysinfo::Process) -> bool) -> Option<bool> {
    use sysinfo::{ProcessRefreshKind, ProcessesToUpdate, System, UpdateKind};

    let mut system = System::new();
    system.refresh_processes_specifics(
        ProcessesToUpdate::All,
        ProcessRefreshKind::new().with_exe(UpdateKind::OnlyIfNotSet),
    );
    let me = system
        .process(sysinfo::get_current_pid().ok()?)?
        .effective_user_id()?;
    Some(
        system
            .processes()
            .values()
            .any(|process| process.effective_user_id() == Some(me) && matches(process)),
    )
}

#[derive(Clone, Copy)]
enum ChildSignal {
    Terminate,
    Kill,
}

const CHILD_POLL: Duration = Duration::from_millis(100);
/// How long a pipe browser gets after SIGTERM before SIGKILL, when it is killed rather than
/// stopped.
const KILL_TERM_WAIT: Duration = Duration::from_secs(3);
/// How long a leftover Firefox gets to write cookies before SIGTERM. At 0.2 s a cookie written
/// just before `browser.close` was lost; at 0.5 s it was on disk (#820).
const FIREFOX_PROFILE_RELEASE: Duration = Duration::from_millis(500);

impl Launcher for SystemLauncher {
    fn spawn(&self, request: &LaunchRequest) -> Result<Option<PipeConnection>, BrowserError> {
        let executable = self.config.executable()?;
        let pipe = self.config.uses_pipe();
        let custom_ua = crate::sign_in_choice::load_user_agent();
        let arguments = match self.config.engine {
            Engine::Chromium => {
                #[cfg(target_os = "macos")]
                start_chrome_first(&executable, request.headless);
                // On WSL the profile is a Windows path.
                if self.config.platform != Platform::Wsl {
                    let profile = Path::new(&self.config.profile);
                    if let Err(error) = crate::chromium_exceptions::allow_sign_in_frames(
                        profile,
                        &request.start_urls,
                    ) {
                        log::warn!(
                            "could not allow the sign-in cookies on the Teams page: {error}"
                        );
                    }
                    if let Err(error) = crate::saved_tabs::forget(profile) {
                        log::warn!("could not forget the tabs of the last run: {error}");
                    }
                }
                let agent = if custom_ua.is_some() || !request.headless {
                    String::new()
                } else {
                    user_agent(
                        self.config.platform,
                        chrome_major(self.config.platform, &executable),
                    )
                };
                chrome_arguments(&ArgumentSpec {
                    port: self.config.port(),
                    pipe,
                    profile: &self.config.profile,
                    headless: request.headless,
                    user_agent: &agent,
                    custom_user_agent: custom_ua.as_deref(),
                    start_urls: &request.start_urls,
                })
            }
            Engine::Firefox => {
                #[cfg(target_os = "macos")]
                start_firefox_first(&executable);
                write_firefox_prefs(&self.config.profile, custom_ua.as_deref())?;
                if let Err(error) = crate::firefox_exceptions::allow_app_sites(
                    Path::new(&self.config.profile),
                    &request.start_urls,
                ) {
                    log::warn!("could not add the Teams tracking protection exception: {error}");
                }
                firefox_arguments(&ArgumentSpec {
                    port: self.config.port(),
                    pipe: false,
                    profile: &self.config.profile,
                    headless: request.headless,
                    user_agent: "",
                    custom_user_agent: custom_ua.as_deref(),
                    start_urls: &request.start_urls,
                })
            }
        };
        let mut command = browser_command(&executable, &self.config.profile, pipe);
        strip_app_fontconfig(&mut command);
        command
            .args(arguments)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        if self.config.platform == Platform::Wsl {
            command.current_dir("/mnt/c");
        }
        detach(&mut command);
        if pipe {
            return self.spawn_on_pipe(&mut command).map(Some);
        }
        let mut child = command.spawn()?;
        std::thread::spawn(move || {
            let _ = child.wait();
        });
        Ok(None)
    }

    fn stop_profile_holder(&self) -> Result<(), BrowserError> {
        if self.config.engine == Engine::Firefox {
            return self.stop_firefox_profile_holder();
        }
        if !self.config.uses_pipe() {
            return Ok(());
        }
        let platform = self.config.platform;
        let Some(pid) = crate::process::profile_holder(platform, &self.config.profile) else {
            return Ok(());
        };
        // The app's own live browser is stopped through its pipe and its child, never here.
        // Inside a Flatpak the child is `flatpak-spawn`, whose PID the host never shows.
        if let Some(own) = self.pipe_child()
            && own.alive()
            && (crate::host::in_flatpak() || own.pid().to_string() == pid)
        {
            return Ok(());
        }
        log::info!("stopping a browser left running on this profile (pid {pid})");
        let now = std::time::Instant::now();
        if crate::process::stop_pid(platform, &pid, now, now + crate::process::EXIT_WAIT).is_ok() {
            return Ok(());
        }
        // Checked again right before SIGKILL: the PID may have been freed and reused since.
        match crate::process::profile_holder(platform, &self.config.profile) {
            Some(still) if still == pid => crate::process::kill_pid(platform, &pid),
            _ => Ok(()),
        }
    }

    fn kill_listener(&self, port: u16) -> Result<(), BrowserError> {
        if self.config.uses_pipe() {
            if self.stop_child(KILL_TERM_WAIT) {
                return Ok(());
            }
            return Err(BrowserError::Cdp(
                "the browser did not exit after SIGKILL".into(),
            ));
        }
        crate::process::kill_listener(self.config.platform, port)
    }

    fn terminate_listener(&self, port: u16) -> Result<(), BrowserError> {
        if self.config.uses_pipe() {
            if self.stop_child(crate::process::EXIT_WAIT) {
                return Ok(());
            }
            return Err(BrowserError::Cdp(
                "the browser did not exit after SIGTERM".into(),
            ));
        }
        crate::process::terminate_listener(self.config.platform, port)
    }

    fn child_alive(&self) -> Option<bool> {
        if !self.config.uses_pipe() {
            return None;
        }
        Some(self.pipe_child().is_some_and(|child| child.alive()))
    }

    fn browser_pid(&self, port: u16) -> Option<String> {
        if self.config.uses_pipe() {
            return None;
        }
        crate::process::browser_pid(self.config.platform, port)
    }

    fn app_bundle(&self) -> Option<(u32, std::path::PathBuf)> {
        let pid = self.pipe_child().filter(|child| child.alive())?.pid();
        let executable = self.config.executable().ok()?;
        Some((pid, bundle_of(&executable)?.to_owned()))
    }

    fn window_pid(&self, port: u16) -> Option<u32> {
        if self.config.uses_pipe() {
            return self
                .pipe_child()
                .filter(|child| child.alive())
                .map(|child| child.pid());
        }
        self.browser_pid(port)?.parse().ok()
    }

    fn stop_pid(
        &self,
        pid: &str,
        term_at: std::time::Instant,
        give_up: std::time::Instant,
    ) -> Result<(), BrowserError> {
        crate::process::stop_pid(self.config.platform, pid, term_at, give_up)
    }

    fn alive(&self, pid: u32) -> bool {
        crate::process::alive(pid)
    }

    fn runs_own_profile(&self, port: u16) -> Option<Owner> {
        if self.config.uses_pipe() {
            return None;
        }
        crate::process::listener_runs_profile(
            self.config.platform,
            port,
            self.config.engine,
            &self.config.profile,
        )
    }
}

impl SystemLauncher {
    /// A Firefox that closed its debugging port but still holds the profile: give it a moment
    /// to finish writing cookies, then SIGTERM. A browser that still listens on its own port
    /// is this session's and is stopped through BiDi, never here. Another program on that
    /// old port does not count: the next start may already have fallen back (#820).
    fn stop_firefox_profile_holder(&self) -> Result<(), BrowserError> {
        let platform = self.config.platform;
        if !matches!(platform, Platform::Linux | Platform::Macos) {
            return Ok(());
        }
        let Some(pid) = crate::process::firefox_profile_holder(platform, &self.config.profile)
        else {
            return Ok(());
        };
        if firefox_holder_still_serving(platform, &pid) {
            return Ok(());
        }
        log::info!("stopping a Firefox left running on this profile (pid {pid})");
        // SIGTERM sooner than this lost a cookie written just before `browser.close` (#820).
        std::thread::sleep(FIREFOX_PROFILE_RELEASE);
        // Recheck after the wait: the PID may have exited and been reused.
        match crate::process::firefox_profile_holder(platform, &self.config.profile) {
            Some(still) if still == pid && !firefox_holder_still_serving(platform, &pid) => {}
            _ => return Ok(()),
        }
        let now = std::time::Instant::now();
        if crate::process::stop_pid(platform, &pid, now, now + crate::process::EXIT_WAIT).is_ok() {
            return Ok(());
        }
        match crate::process::firefox_profile_holder(platform, &self.config.profile) {
            Some(still) if still == pid => crate::process::kill_pid(platform, &pid),
            _ => Ok(()),
        }
    }
}

fn firefox_holder_still_serving(platform: Platform, pid: &str) -> bool {
    let Some(port) = crate::process::firefox_debug_port(platform, pid) else {
        return false;
    };
    listening(port)
        && !matches!(
            crate::process::pid_listens_on(platform, pid, port),
            Some(false)
        )
}

/// The command that starts `executable` with `profile`. A Flatpak browser started from the
/// app's own Flatpak cannot see the profile in the app's data folder, so it runs through
/// `flatpak run` with that one folder opened to it instead of through its export script.
/// `pipe`: the browser gets the debugging pipe on descriptors 3 and 4, which `flatpak-spawn`
/// passes on to the host.
fn browser_command(executable: &Path, profile: &str, pipe: bool) -> Command {
    let program = browser_program(executable, profile, crate::host::in_flatpak());
    let mut command = if pipe {
        crate::host::command_with_pipe_fds(&program[0])
    } else {
        crate::host::command(&program[0])
    };
    command.args(&program[1..]);
    command
}

/// The program and leading arguments of [`browser_command`]. Flatpak reads `:` in a
/// `--filesystem` path as the start of the access mode and `\` as an escape.
fn browser_program(executable: &Path, profile: &str, app_in_flatpak: bool) -> Vec<OsString> {
    match flatpak_browser(executable) {
        Some((app_id, _)) if app_in_flatpak => vec![
            "flatpak".into(),
            "run".into(),
            format!(
                "--filesystem={}:create",
                profile.replace('\\', "\\\\").replace(':', "\\:")
            )
            .into(),
            app_id.into(),
        ],
        _ => vec![executable.into()],
    }
}

#[cfg(unix)]
fn detach(command: &mut Command) {
    use std::os::unix::process::CommandExt;
    command.process_group(0);
}

#[cfg(windows)]
fn detach(command: &mut Command) {
    use std::os::windows::process::CommandExt;
    const DETACHED_PROCESS: u32 = 0x0000_0008;
    const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;
    command.creation_flags(DETACHED_PROCESS | CREATE_NEW_PROCESS_GROUP);
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn the_app_of_a_mac_browser_is_its_bundle() {
        let bundle = Path::new("/Applications/Brave Browser.app");
        let executable = bundle.join("Contents/MacOS/Brave Browser");
        assert_eq!(super::bundle_of(&executable), Some(bundle));
        assert_eq!(super::bundle_of(Path::new("/usr/bin/chromium")), None);
        assert_eq!(super::bundle_of(Path::new("/opt/a.app/bin/x")), None);
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn chrome_first_only_applies_to_opted_in_headless_google_chrome() {
        let chrome = Path::new("/Applications/Google Chrome.app/Contents/MacOS/Google Chrome");
        assert_eq!(
            chrome_bundle(chrome, true, true),
            Some(Path::new("/Applications/Google Chrome.app"))
        );
        assert_eq!(chrome_bundle(chrome, true, false), None);
        assert_eq!(chrome_bundle(chrome, false, true), None);
        let other = Path::new("/Applications/Chromium.app/Contents/MacOS/Chromium");
        assert_eq!(chrome_bundle(other, true, true), None);
    }

    #[test]
    fn firefox_first_uses_the_session_browser_bundle() {
        let firefox = Path::new("/Applications/Firefox.app/Contents/MacOS/firefox");
        assert_eq!(
            firefox_bundle(firefox),
            Some(Path::new("/Applications/Firefox.app"))
        );
        let zen = Path::new("/Users/joe/Applications/Zen.app/Contents/MacOS/zen");
        assert_eq!(
            firefox_bundle(zen),
            Some(Path::new("/Users/joe/Applications/Zen.app"))
        );
        let zen_browser = Path::new("/Applications/Zen Browser.app/Contents/MacOS/zen");
        assert_eq!(
            firefox_bundle(zen_browser),
            Some(Path::new("/Applications/Zen Browser.app"))
        );
        assert_eq!(
            firefox_bundle(Path::new(
                "/Applications/LibreWolf.app/Contents/MacOS/librewolf"
            )),
            Some(Path::new("/Applications/LibreWolf.app"))
        );
        assert_eq!(
            firefox_bundle(Path::new("/Applications/Floorp.app/Contents/MacOS/floorp")),
            Some(Path::new("/Applications/Floorp.app"))
        );
        assert_eq!(firefox_bundle(Path::new("/usr/bin/firefox")), None);
        assert_eq!(
            firefox_bundle(Path::new(
                "/Applications/Google Chrome.app/Contents/MacOS/Google Chrome"
            )),
            None
        );
    }

    #[test]
    fn firefox_first_sees_an_already_running_personal_browser() {
        let firefox = Path::new("/Applications/Firefox.app/Contents/MacOS/firefox");
        assert!(process_matches_executable(
            Some(firefox),
            std::ffi::OsStr::new("firefox"),
            firefox,
        ));
        assert!(process_matches_executable(
            Some(Path::new(
                "/Applications/Firefox.app/Contents/MacOS/firefox-bin"
            )),
            std::ffi::OsStr::new("firefox-bin"),
            firefox,
        ));
        assert!(!process_matches_executable(
            Some(Path::new(
                "/Applications/Firefox Developer Edition.app/Contents/MacOS/firefox"
            )),
            std::ffi::OsStr::new("firefox"),
            firefox,
        ));
        assert!(process_matches_executable(
            None,
            std::ffi::OsStr::new("firefox"),
            firefox,
        ));
        assert!(process_matches_executable(
            None,
            std::ffi::OsStr::new("firefox-bin"),
            firefox,
        ));
        assert!(!process_matches_executable(
            None,
            std::ffi::OsStr::new("firefox-bin-helper"),
            firefox,
        ));
        assert!(!process_matches_executable(
            None,
            std::ffi::OsStr::new(""),
            firefox,
        ));
    }

    struct Owners(Vec<(u16, bool)>);

    impl Launcher for Owners {
        fn spawn(&self, _request: &LaunchRequest) -> Result<Option<PipeConnection>, BrowserError> {
            Ok(None)
        }

        fn kill_listener(&self, _port: u16) -> Result<(), BrowserError> {
            Ok(())
        }

        fn runs_own_profile(&self, port: u16) -> Option<Owner> {
            self.0
                .iter()
                .find(|(owned, _)| *owned == port)
                .map(|(_, own)| {
                    if *own {
                        Owner::This { pid: 1 }
                    } else {
                        Owner::Other
                    }
                })
        }
    }

    fn listeners(count: usize) -> Vec<std::net::TcpListener> {
        (0..count)
            .map(|_| std::net::TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap())
            .collect()
    }

    fn free_port() -> u16 {
        listeners(1)[0].local_addr().unwrap().port()
    }

    #[test]
    fn own_port_skips_a_browser_of_another_profile_for_a_free_port() {
        let held = listeners(1);
        let taken = held[0].local_addr().unwrap().port();
        let free = free_port();
        let launcher = Owners(vec![(taken, false)]);
        assert_eq!(own_port(&launcher, &[taken, free]), Some(free));
    }

    #[test]
    fn own_port_finds_its_browser_after_a_free_port() {
        let held = listeners(2);
        let taken = held[0].local_addr().unwrap().port();
        let own = held[1].local_addr().unwrap().port();
        let free = free_port();
        let launcher = Owners(vec![(taken, false), (own, true)]);
        assert_eq!(own_port(&launcher, &[taken, free, own]), Some(own));
    }

    #[test]
    fn own_port_never_picks_a_port_of_another_profile() {
        let held = listeners(1);
        let taken = held[0].local_addr().unwrap().port();
        assert_eq!(own_port(&Owners(vec![(taken, false)]), &[taken]), None);
    }

    #[test]
    fn a_fallback_is_used_only_when_another_profile_holds_the_port() {
        let held = listeners(2);
        let primary = held[0].local_addr().unwrap().port();
        let unknown = held[1].local_addr().unwrap().port();
        let free = free_port();
        let launcher = Owners(vec![(primary, false)]);
        assert_eq!(
            own_port_with_fallbacks(&launcher, &[primary], &[unknown, free]),
            Some(free)
        );
        assert_eq!(
            own_port_with_fallbacks(&Owners(Vec::new()), &[free], &[unknown]),
            Some(free)
        );
        assert_eq!(
            own_port_with_fallbacks(&launcher, &[primary], &[unknown]),
            None
        );
    }

    #[test]
    fn its_browser_on_a_fallback_wins_over_a_free_port() {
        let held = listeners(1);
        let own = held[0].local_addr().unwrap().port();
        let free = free_port();
        let launcher = Owners(vec![(own, true)]);
        assert_eq!(
            own_port_with_fallbacks(&launcher, &[free], &[own]),
            Some(own)
        );
    }

    #[test]
    fn a_random_port_is_free_and_changes_between_starts() {
        let ports: std::collections::HashSet<u16> =
            (0..8).filter_map(|_| random_free_port()).collect();
        assert!(ports.len() > 1, "{ports:?}");
        assert!(ports.iter().all(|port| PRIVATE_PORTS.contains(port)));
    }

    #[cfg(target_os = "linux")]
    fn real_firefox_config(folder: &std::path::Path) -> Config {
        let inputs = crate::ConfigInputs {
            windows_variables: Default::default(),
            linux_data_dir: Some(folder.to_path_buf()),
            home_dir: None,
            to_local: &str::to_owned,
        };
        let mut config = Config::resolve(Platform::Linux, 9222, &inputs).unwrap();
        config.engine = Engine::Firefox;
        config.search =
            crate::config::BrowserSearch::Files(vec![std::env::var_os("FIREFOX").unwrap().into()]);
        let port = firefox_port(&config).unwrap();
        config.with_port(port)
    }

    /// `FIREFOX=/path/to/firefox cargo t a_real_firefox -- --ignored`. Opens no web page.
    #[cfg(target_os = "linux")]
    #[tokio::test]
    #[ignore = "starts the Firefox named in FIREFOX"]
    async fn a_real_firefox_is_found_again_on_its_random_port() {
        let folder = tempfile::tempdir().unwrap();
        let config = real_firefox_config(folder.path());

        let browser = crate::Browser::with_apps(config.clone(), &[]);
        browser.ensure_running().await.unwrap();
        let port = config.port();
        assert!(matches!(
            crate::bidi::Bidi::new(port.into()).connect().await,
            Err(BrowserError::SessionTaken(_))
        ));
        drop(browser);

        assert_eq!(firefox_port(&config), Some(port));
        let next_start = crate::Browser::with_apps(config.clone(), &[]);
        next_start.ensure_running().await.unwrap();
        next_start.stop_or_kill().await.unwrap();
        assert!(!listening(port));
        assert_ne!(firefox_port(&config), Some(port));
    }

    /// `FIREFOX=/path/to/firefox cargo t a_real_firefox -- --ignored`. Opens no web page.
    #[cfg(target_os = "linux")]
    #[tokio::test]
    #[ignore = "starts the Firefox named in FIREFOX"]
    async fn a_real_firefox_whose_session_was_lost_is_restarted() {
        use crate::watchdog::{BrowserEvent, Watchdog, WatchdogConfig};

        let folder = tempfile::tempdir().unwrap();
        let config = real_firefox_config(folder.path());
        let lost = crate::Browser::with_apps(config.clone(), &[]);
        lost.ensure_running().await.unwrap();
        // Firefox keeps the session of a connection that is gone.
        drop(lost);

        let browser = crate::Browser::with_apps(config, &[]);
        let watchdog_config = WatchdogConfig {
            probe_interval: Duration::from_secs(1),
            ..WatchdogConfig::default()
        };
        let mut watchdog = Watchdog::spawn(browser.clone(), watchdog_config);
        for expected in [
            BrowserEvent::Started,
            BrowserEvent::Hung,
            BrowserEvent::Restarted,
        ] {
            let event = tokio::time::timeout(Duration::from_secs(60), watchdog.events.recv());
            assert_eq!(event.await.unwrap(), Some(expected));
        }
        browser.bidi().unwrap().connect().await.unwrap();
        watchdog.stop();
        browser.stop_or_kill().await.unwrap();
    }

    #[test]
    fn own_port_keeps_a_browser_whose_owner_cannot_be_told() {
        let held = listeners(1);
        let unknown = held[0].local_addr().unwrap().port();
        let free = free_port();
        assert_eq!(
            own_port(&Owners(Vec::new()), &[free, unknown]),
            Some(unknown)
        );
    }

    fn spec<'a>(headless: bool, urls: &'a [String]) -> ArgumentSpec<'a> {
        ArgumentSpec {
            port: 9222,
            pipe: false,
            profile: r"C:\p\rusty-teams-chrome",
            headless,
            user_agent: "UA",
            custom_user_agent: None,
            start_urls: urls,
        }
    }

    #[test]
    fn the_pipe_replaces_the_debugging_port() {
        let urls = vec!["https://teams.cloud.microsoft/".to_owned()];
        let arguments = chrome_arguments(&ArgumentSpec {
            pipe: true,
            ..spec(true, &urls)
        });
        assert_eq!(arguments[0], "--remote-debugging-pipe");
        assert!(
            arguments
                .iter()
                .all(|argument| !argument.starts_with("--remote-debugging-port")),
            "{arguments:?}"
        );
        assert_eq!(arguments.last(), Some(&urls[0]));
    }

    #[test]
    fn firefox_keeps_its_port_even_when_the_pipe_is_asked_for() {
        let arguments = firefox_arguments(&ArgumentSpec {
            pipe: true,
            ..spec(false, &[])
        });
        assert_eq!(arguments[0], "--remote-debugging-port=9222");
    }

    #[test]
    fn headless_arguments() {
        let urls = vec!["https://teams.cloud.microsoft/".to_owned()];
        let arguments = chrome_arguments(&spec(true, &urls));
        assert_eq!(
            &arguments[..7],
            [
                "--remote-debugging-port=9222",
                r"--user-data-dir=C:\p\rusty-teams-chrome",
                "--no-first-run",
                "--no-default-browser-check",
                "--headless=new",
                "--user-agent=UA",
                "--window-size=1400,1000",
            ]
        );
        assert_eq!(&arguments[7..17], HEADLESS_MEMORY_FLAGS);
        assert_eq!(arguments[17], "https://teams.cloud.microsoft/");
        assert!(
            !arguments
                .iter()
                .any(|argument| argument == "--process-per-site")
        );
    }

    #[test]
    fn visible_arguments_have_no_headless_flags_and_all_urls() {
        let urls = vec!["https://a/".to_owned(), "https://b/".to_owned()];
        let arguments = chrome_arguments(&spec(false, &urls));
        assert!(
            !arguments
                .iter()
                .any(|argument| argument.contains("headless") || argument.contains("user-agent"))
        );
        assert_eq!(&arguments[4..], ["https://a/", "https://b/"]);
    }

    #[test]
    fn custom_user_agent_applies_to_headless_and_visible_chromium() {
        let urls = vec!["https://teams.cloud.microsoft/".to_owned()];
        let headless = chrome_arguments(&ArgumentSpec {
            custom_user_agent: Some("CustomUA/1.0"),
            ..spec(true, &urls)
        });
        assert!(headless.contains(&"--user-agent=CustomUA/1.0".to_owned()));
        assert!(!headless.contains(&"--user-agent=UA".to_owned()));

        let visible = chrome_arguments(&ArgumentSpec {
            custom_user_agent: Some("CustomUA/1.0"),
            ..spec(false, &urls)
        });
        assert!(visible.contains(&"--user-agent=CustomUA/1.0".to_owned()));
        assert!(!visible.iter().any(|argument| argument.contains("headless")));
        assert_eq!(visible.last(), Some(&urls[0]));

        for ignored in ["", "   ", "bad\nua"] {
            let fallback = chrome_arguments(&ArgumentSpec {
                custom_user_agent: Some(ignored),
                ..spec(true, &urls)
            });
            assert!(
                fallback.contains(&"--user-agent=UA".to_owned()),
                "{ignored:?}"
            );
            let visible_ignored = chrome_arguments(&ArgumentSpec {
                custom_user_agent: Some(ignored),
                ..spec(false, &urls)
            });
            assert!(
                !visible_ignored
                    .iter()
                    .any(|argument| argument.starts_with("--user-agent=")),
                "{ignored:?}"
            );
        }
    }

    #[test]
    fn firefox_arguments_use_bidi_port_own_profile_and_no_user_agent() {
        let urls = vec!["https://teams.cloud.microsoft/".to_owned()];
        let headless = firefox_arguments(&spec(true, &urls));
        assert_eq!(
            headless,
            [
                "--remote-debugging-port=9222",
                "--profile",
                r"C:\p\rusty-teams-chrome",
                "--no-remote",
                "--headless",
                "--window-size=1400,1000",
                "https://teams.cloud.microsoft/",
            ]
        );
        let visible = firefox_arguments(&spec(false, &urls));
        assert!(!visible.iter().any(|argument| argument.contains("headless")));
    }

    #[cfg(unix)]
    #[test]
    fn firefox_profile_is_private_including_existing_profiles() {
        use std::os::unix::fs::PermissionsExt;
        let directory = tempfile::tempdir().unwrap();
        let profile = directory.path().join("firefox");
        write_firefox_prefs(profile.to_str().unwrap(), None).unwrap();
        assert_eq!(
            std::fs::metadata(&profile).unwrap().permissions().mode() & 0o777,
            0o700
        );
        std::fs::set_permissions(&profile, std::fs::Permissions::from_mode(0o755)).unwrap();
        write_firefox_prefs(profile.to_str().unwrap(), None).unwrap();
        assert_eq!(
            std::fs::metadata(&profile).unwrap().permissions().mode() & 0o777,
            0o700
        );
        assert_eq!(
            std::fs::read_to_string(profile.join("user.js")).unwrap(),
            FIREFOX_PREFS
        );
    }

    #[test]
    fn firefox_prefs_escape_custom_user_agent_and_strip_stale_override() {
        let prefs = firefox_prefs(Some(r#"Mozilla/5.0 "Custom"\Agent"#));
        assert!(prefs.starts_with(FIREFOX_PREFS));
        assert!(prefs.contains(
            r#"user_pref("general.useragent.override", "Mozilla/5.0 \"Custom\"\\Agent");"#
        ));
        assert_eq!(firefox_prefs(None), FIREFOX_PREFS);

        let directory = tempfile::tempdir().unwrap();
        let profile = directory.path().join("firefox");
        std::fs::create_dir_all(&profile).unwrap();
        std::fs::write(
            profile.join("prefs.js"),
            concat!(
                "user_pref(\"keep.me\", true);\n",
                "  user_pref(\"general.useragent.override\", \"OldUA/1.0\");\n",
                "user_pref(\"general.useragent.override.extra\", true);\n",
                "user_pref(\"general.useragent.override\", \"TrailingEOF/1.0\");",
            ),
        )
        .unwrap();
        write_firefox_prefs(profile.to_str().unwrap(), Some("bad\nuser_pref(x,1)")).unwrap();
        assert_eq!(
            std::fs::read_to_string(profile.join("user.js")).unwrap(),
            FIREFOX_PREFS
        );
        assert_eq!(
            std::fs::read_to_string(profile.join("prefs.js")).unwrap(),
            concat!(
                "user_pref(\"keep.me\", true);\n",
                "user_pref(\"general.useragent.override.extra\", true);\n",
            )
        );
        assert!(!profile.join("prefs.js.tmp").exists());
    }

    #[test]
    fn firefox_prefs_abort_when_clearing_stale_override_fails() {
        let directory = tempfile::tempdir().unwrap();
        let profile = directory.path().join("firefox");
        std::fs::create_dir_all(&profile).unwrap();
        std::fs::write(
            profile.join("prefs.js"),
            "user_pref(\"general.useragent.override\", \"OldUA/1.0\");\n",
        )
        .unwrap();
        std::fs::write(profile.join("user.js"), "keep").unwrap();
        std::fs::create_dir(profile.join("prefs.js.tmp")).unwrap();
        assert!(write_firefox_prefs(profile.to_str().unwrap(), None).is_err());
        assert_eq!(
            std::fs::read_to_string(profile.join("user.js")).unwrap(),
            "keep"
        );
    }

    #[test]
    fn the_firefox_profile_keeps_cookies_and_storage_on_shutdown() {
        for pref in [
            r#"user_pref("privacy.sanitize.sanitizeOnShutdown", false);"#,
            r#"user_pref("privacy.clearOnShutdown_v2.cookiesAndStorage", false);"#,
            r#"user_pref("privacy.clearOnShutdown.cookies", false);"#,
        ] {
            assert!(FIREFOX_PREFS.contains(pref), "missing {pref}");
        }
    }

    #[test]
    fn user_agents_per_platform() {
        assert!(user_agent(Platform::Wsl, 154).contains("Windows NT 10.0; Win64; x64"));
        assert!(user_agent(Platform::Windows, 154).contains("Chrome/154.0.0.0"));
        assert!(user_agent(Platform::Linux, 140).contains("X11; Linux x86_64"));
        assert!(user_agent(Platform::Macos, 154).contains("Macintosh; Intel Mac OS X 10_15_7"));
        assert!(user_agent(Platform::Macos, 154).contains("Chrome/154.0.0.0"));
        assert!(!user_agent(Platform::Macos, 154).contains("Windows NT"));
    }

    #[test]
    fn major_from_version_directories() {
        let names = [
            "154.0.8037.98",
            "153.0.1.2",
            "Dictionaries",
            "chrome.exe",
            "1.2.3",
        ];
        assert_eq!(major_from_directory_names(names.into_iter()), Some(154));
        assert_eq!(major_from_directory_names(["x"].into_iter()), None);
    }

    #[test]
    fn major_from_version_text() {
        assert_eq!(
            major_from_version_output("Google Chrome 154.0.8037.98 \n"),
            Some(154)
        );
        assert_eq!(
            major_from_version_output("Chromium 131.0.6778.85 snap"),
            Some(131)
        );
        assert_eq!(
            major_from_version_output("Helium 0.21.3.1 (Chromium 157.0.8103.78)\n"),
            Some(157)
        );
        assert_eq!(major_from_version_output("nothing"), None);
    }

    #[test]
    fn chrome_drops_only_app_emoji_fontconfig() {
        assert!(app_fontconfig_is_set(|key| match key {
            OWN_FONT_FILE | "FONTCONFIG_FILE" =>
                Some("/tmp/cache/fontconfig-emoji/fonts.conf".into()),
            _ => None,
        }));
        assert!(!app_fontconfig_is_set(|key| match key {
            "FONTCONFIG_FILE" => Some("/custom/fontconfig-emoji/fonts.conf".into()),
            OWN_FONT_FILE => Some("/tmp/cache/fontconfig-emoji/fonts.conf".into()),
            _ => None,
        }));
        assert!(!app_fontconfig_is_set(|_| None));
    }

    #[test]
    fn a_flatpak_browser_gets_the_profile_folder_only_from_the_flatpak_app() {
        let chromium = Path::new("/var/lib/flatpak/exports/bin/org.chromium.Chromium");
        let profile =
            "/home/joe/.var/app/io.github.danieldaeschle.RustyTeams/data/rusty-teams-chrome";
        assert_eq!(
            browser_program(chromium, profile, true),
            [
                "flatpak",
                "run",
                "--filesystem=/home/joe/.var/app/io.github.danieldaeschle.RustyTeams/data/rusty-teams-chrome:create",
                "org.chromium.Chromium",
            ]
        );
        assert_eq!(
            browser_program(chromium, profile, false),
            [OsString::from(chromium)]
        );
        assert_eq!(
            browser_program(chromium, "/home/a:b\\c/rusty-teams-chrome", true)[2],
            "--filesystem=/home/a\\:b\\\\c/rusty-teams-chrome:create"
        );
        let native = Path::new("/usr/bin/chromium");
        assert_eq!(
            browser_program(native, profile, true),
            [OsString::from(native)]
        );
    }
}
