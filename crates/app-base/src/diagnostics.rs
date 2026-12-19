use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock};

/// A session's log, in its account's folder.
pub const DIAGNOSTICS_FILE: &str = "diagnostics.log";
/// The process-wide log: lines no account owns, such as libwebrtc, panics, the `log` macros and
/// what the sign-in host writes. One file for every loaded account, kept after a sign-out, so a
/// support bundle never takes it: nothing in it says which account a line is about.
pub const PROCESS_FILE: &str = "app.log";
pub const DIAGNOSTICS_SETTING_KEY: &str = "diagnostics_enabled";
pub const ENV_DEBUG_LOG: &str = "RUSTY_TEAMS_DEBUG_LOG";
pub const DEBUG_LOG_FLAG: &str = "--debug-log";

const MAX_BYTES: u64 = 1024 * 1024;
const RING_SLOTS: u32 = 2;
const MERGE_CAP_BYTES: u64 = 1024 * 1024;
const SLOW_UI_HANDLER: std::time::Duration = std::time::Duration::from_millis(30);

static PATH: OnceLock<PathBuf> = OnceLock::new();
static ENABLED: AtomicBool = AtomicBool::new(false);

const OWN_CRATE_PREFIXES: [&str; 11] = [
    "app", "app_base", "state", "calling", "chatsvc", "session", "webview", "mcp", "agents",
    "teams", "browser",
];

const WEBRTC_KEPT_MARKERS: [&str; 7] = [
    "MFH264",
    "AdmProxy",
    "MacOutputFormatWatcher",
    "audio_device",
    "core_audio",
    "WebRtcVoiceEngine",
    "webrtc_voice_engine",
];
const WEBRTC_SKIPPED: [&str; 3] = ["audio_device_buffer", "requesting data", "will write"];
const ENDPOINT_DUMP_LINES: std::ops::Range<u32> = 4040..4170;

pub fn install(path: PathBuf) {
    let _ = PATH.set(path);
    if log::set_logger(&DiagnosticsLog).is_ok() {
        log::set_max_level(log::LevelFilter::Debug);
    }
    crate::support::install_panic_diagnostics_hook();
}

pub fn is_enabled() -> bool {
    ENABLED.load(Ordering::Relaxed)
}

pub fn set_enabled(on: bool) {
    ENABLED.store(on, Ordering::Relaxed);
}

pub fn enable_from_override() -> bool {
    let on = std::env::args().any(|arg| arg == DEBUG_LOG_FLAG)
        || std::env::var(ENV_DEBUG_LOG)
            .map(|value| matches!(value.as_str(), "1" | "true" | "TRUE" | "yes" | "YES"))
            .unwrap_or(false);
    if on {
        set_enabled(true);
    }
    on
}

pub fn load_enabled_from_store(stored: Option<&str>) -> bool {
    let on = stored == Some("1");
    set_enabled(on || is_enabled());
    is_enabled()
}

pub fn directory() -> Option<PathBuf> {
    PATH.get().and_then(|path| path.parent()).map(PathBuf::from)
}

pub fn path() -> Option<PathBuf> {
    PATH.get().cloned()
}

pub fn record_if_slow(label: &str, elapsed: std::time::Duration) {
    if elapsed >= SLOW_UI_HANDLER {
        record(format!(
            "slow ui handler: {label} took {} ms",
            elapsed.as_millis()
        ));
    }
}

/// Writes a line to the process-wide log ([`PROCESS_FILE`]). Only for lines no account owns: a
/// line about an account goes through its [`SessionDiagnostics`].
pub fn record(message: impl AsRef<str>) {
    let message = message.as_ref();
    eprintln!("{message}");
    if let Some(path) = PATH.get() {
        append_line(path, message);
    }
}

fn append_line(path: &Path, message: &str) {
    if let Err(error) = append_rotated(
        path,
        MAX_BYTES,
        RING_SLOTS,
        &format!("{} {message}\n", line_prefix()),
    ) {
        eprintln!("diagnostics write failed: {error}");
    }
}

/// Removes the process log and the crash log; each session clears its own with
/// [`SessionDiagnostics::clear`].
pub fn clear_logs() -> std::io::Result<()> {
    let Some(root) = directory() else {
        return Ok(());
    };
    remove_ring(&root, PROCESS_FILE, RING_SLOTS);
    remove_ring(&root, crate::crash_log::CRASH_LOG_FILE, 1);
    Ok(())
}

fn remove_ring(folder: &Path, name: &str, slots: u32) {
    let path = folder.join(name);
    for slot in 0..=slots {
        let file = if slot == 0 {
            path.clone()
        } else {
            ring_path(&path, slot)
        };
        if file.exists() {
            let _ = fs::remove_file(&file);
        }
    }
}

/// Where one account's diagnostics go: its log, call reports, call dumps and support bundles, in
/// the account's own folder, so what one account writes never lands in another's. Without a
/// folder (the demo, tests) they go where the process keeps its own.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SessionDiagnostics {
    folder: Option<Arc<Path>>,
}

impl SessionDiagnostics {
    pub fn in_folder(folder: PathBuf) -> SessionDiagnostics {
        SessionDiagnostics {
            folder: Some(folder.into()),
        }
    }

    /// The account's folder, or the process's when the session has none.
    pub fn folder(&self) -> Option<PathBuf> {
        match &self.folder {
            Some(folder) => Some(folder.to_path_buf()),
            None => crate::support::local_data_dir(),
        }
    }

    pub fn log_path(&self) -> Option<PathBuf> {
        match &self.folder {
            Some(folder) => Some(folder.join(DIAGNOSTICS_FILE)),
            None => path(),
        }
    }

    pub fn record(&self, message: impl AsRef<str>) {
        let Some(folder) = &self.folder else {
            return record(message);
        };
        let message = message.as_ref();
        eprintln!("{message}");
        append_line(&folder.join(DIAGNOSTICS_FILE), message);
    }

    /// A line only debug logging writes, as the `log` macros of the app's own crates do.
    pub fn record_debug(&self, message: impl AsRef<str>) {
        if is_enabled() {
            self.record(message);
        }
    }

    pub fn record_if_slow(&self, label: &str, elapsed: std::time::Duration) {
        if elapsed >= SLOW_UI_HANDLER {
            self.record(format!(
                "slow ui handler: {label} took {} ms",
                elapsed.as_millis()
            ));
        }
    }

    /// The session's log, rotated slots first, capped; for support bundles.
    pub fn read_merged(&self, max_bytes: u64) -> String {
        let Some(path) = self.log_path() else {
            return String::new();
        };
        read_ring_merged(&path, RING_SLOTS, max_bytes.min(MERGE_CAP_BYTES).max(1))
    }

    pub fn call_reports_dir(&self) -> Option<PathBuf> {
        self.folder()
            .map(|folder| folder.join(crate::support::CALL_REPORTS_DIR))
    }

    pub fn call_dumps_dir(&self) -> Option<PathBuf> {
        self.folder()
            .map(|folder| folder.join(crate::support::CALL_DUMPS_DIR))
    }

    pub fn support_bundles_dir(&self) -> Option<PathBuf> {
        self.folder()
            .map(|folder| crate::support::support_bundles_directory(&folder))
    }

    /// Removes the session's log and its call dumps.
    pub fn clear(&self) -> std::io::Result<()> {
        if let Some(folder) = &self.folder {
            remove_ring(folder, DIAGNOSTICS_FILE, RING_SLOTS);
        }
        let Some(dumps) = self.call_dumps_dir().filter(|dumps| dumps.is_dir()) else {
            return Ok(());
        };
        for entry in fs::read_dir(&dumps)?.flatten() {
            let path = entry.path();
            if path.is_dir() {
                let _ = fs::remove_dir_all(path);
            } else {
                let _ = fs::remove_file(path);
            }
        }
        Ok(())
    }
}

pub(crate) fn append_rotated(
    path: &Path,
    max_bytes: u64,
    ring_slots: u32,
    line: &str,
) -> std::io::Result<()> {
    if path
        .metadata()
        .map(|meta| meta.len() >= max_bytes)
        .unwrap_or(false)
    {
        rotate_ring(path, ring_slots)?;
    }
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let mut file = OpenOptions::new().create(true).append(true).open(path)?;
    file.write_all(line.as_bytes())
}

fn rotate_ring(path: &Path, ring_slots: u32) -> std::io::Result<()> {
    for slot in (1..ring_slots).rev() {
        let from = ring_path(path, slot);
        let to = ring_path(path, slot + 1);
        if from.exists() {
            let _ = fs::remove_file(&to);
            fs::rename(&from, &to)?;
        }
    }
    let first = ring_path(path, 1);
    let _ = fs::remove_file(&first);
    if path.exists() {
        fs::rename(path, &first)?;
    }
    Ok(())
}

fn ring_path(path: &Path, slot: u32) -> PathBuf {
    path.with_file_name(format!(
        "{}.{}",
        path.file_name()
            .and_then(|name| name.to_str())
            .unwrap_or(DIAGNOSTICS_FILE),
        slot
    ))
}

pub(crate) fn read_ring_merged(path: &Path, slots: u32, max_bytes: u64) -> String {
    let mut parts = Vec::new();
    for slot in (1..=slots).rev() {
        let sibling = ring_path(path, slot);
        if let Ok(text) = fs::read_to_string(&sibling) {
            parts.push(text);
        }
    }
    if let Ok(text) = fs::read_to_string(path) {
        parts.push(text);
    }
    let merged = parts.join("");
    if merged.len() as u64 <= max_bytes {
        return merged;
    }
    let mut start = merged.len() - max_bytes as usize;
    while !merged.is_char_boundary(start) {
        start += 1;
    }
    merged[start..].to_owned()
}

fn line_prefix() -> String {
    format!(
        "{} {}",
        chrono::Utc::now().format("%Y-%m-%dT%H:%M:%SZ"),
        crate::version::build_version()
    )
}

struct DiagnosticsLog;

impl log::Log for DiagnosticsLog {
    fn enabled(&self, metadata: &log::Metadata<'_>) -> bool {
        let target = metadata.target();
        if target == "libwebrtc" {
            return true;
        }
        if !is_enabled() {
            return false;
        }
        if is_own_crate(target) {
            return metadata.level() <= log::Level::Info;
        }
        metadata.level() <= log::Level::Warn
    }

    fn log(&self, entry: &log::Record<'_>) {
        if !self.enabled(entry.metadata()) {
            return;
        }
        let target = entry.metadata().target();
        let text = entry.args().to_string();
        if target == "libwebrtc" {
            if keeps_webrtc_line(entry.metadata().level(), &text) {
                record(format!("webrtc: {text}"));
            }
            return;
        }
        let level = entry.metadata().level().as_str().to_ascii_lowercase();
        let short = target.split("::").next().unwrap_or(target);
        record(format!("{level} {short}: {text}"));
    }

    fn flush(&self) {}
}

fn is_own_crate(target: &str) -> bool {
    let root = target.split("::").next().unwrap_or(target);
    OWN_CRATE_PREFIXES
        .iter()
        .any(|prefix| root == *prefix || root.starts_with(&format!("{prefix}_")))
}

fn keeps_webrtc_line(level: log::Level, text: &str) -> bool {
    if level <= log::Level::Warn
        && (text.contains("peer_connection")
            || text.contains("PeerConnection")
            || text.contains("ICE")
            || text.contains("ice_"))
    {
        return true;
    }
    WEBRTC_KEPT_MARKERS
        .iter()
        .any(|marker| text.contains(marker))
        && !WEBRTC_SKIPPED.iter().any(|skipped| text.contains(skipped))
        && !is_endpoint_dump(text)
        && !is_adm_enumeration_dump(text)
}

/// Device-name lines from each `list_devices` poll. Linux prints the function
/// name; MSVC prefixes it with `virtual webrtc::AudioDeviceModuleImpl::`.
/// Numeric `output:` / `input:` lines are return values (`Recording`, `Playing`)
/// and stay. `Initialized:` is the per-poll flag, not that return value.
fn is_adm_enumeration_dump(text: &str) -> bool {
    let Some(message) = text
        .split_once("audio_device_impl.cc:")
        .and_then(|(_, rest)| rest.split_once("): ").map(|(_, message)| message))
    else {
        return false;
    };
    let head = adm_function_name(message);
    const CALLS: [&str; 4] = [
        "PlayoutDeviceName",
        "RecordingDeviceName",
        "PlayoutDevices",
        "RecordingDevices",
    ];
    const DUMPS: [&str; 4] = ["output: name", "output: guid", "input: name", "input: guid"];
    CALLS.iter().any(|prefix| head.starts_with(prefix))
        || DUMPS.iter().any(|prefix| head.starts_with(prefix))
        || head.starts_with("Initialized")
}

/// Drops an optional MSVC `__FUNCTION__` prefix so Linux and Windows share one check.
fn adm_function_name(message: &str) -> &str {
    let rest = message.strip_prefix("virtual ").unwrap_or(message);
    rest.strip_prefix("webrtc::AudioDeviceModuleImpl::")
        .unwrap_or(rest)
}

fn is_endpoint_dump(text: &str) -> bool {
    text.split_once("audio_device_core_win.cc:")
        .and_then(|(_, rest)| rest.split_once(')'))
        .and_then(|(line, _)| line.parse::<u32>().ok())
        .is_some_and(|line| ENDPOINT_DUMP_LINES.contains(&line))
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    #[test]
    fn a_session_logs_in_its_own_folder_and_clears_only_its_own() {
        let root = tempdir().unwrap();
        let (work, other) = (root.path().join("work"), root.path().join("other"));
        let (work_log, other_log) = (
            SessionDiagnostics::in_folder(work.clone()),
            SessionDiagnostics::in_folder(other.clone()),
        );
        work_log.record("work: synced");
        other_log.record("other: synced");
        assert!(
            work_log
                .read_merged(MERGE_CAP_BYTES)
                .contains("work: synced")
        );
        assert!(!work_log.read_merged(MERGE_CAP_BYTES).contains("other"));
        assert_eq!(
            work_log.call_dumps_dir(),
            Some(work.join(crate::support::CALL_DUMPS_DIR))
        );
        fs::create_dir_all(work.join(crate::support::CALL_DUMPS_DIR).join("call")).unwrap();
        work_log.clear().unwrap();
        assert!(!work.join(DIAGNOSTICS_FILE).exists());
        assert!(
            fs::read_dir(work.join(crate::support::CALL_DUMPS_DIR))
                .unwrap()
                .next()
                .is_none()
        );
        assert!(other.join(DIAGNOSTICS_FILE).exists());
    }

    #[test]
    fn hardware_encoder_lines_are_kept() {
        assert!(keeps_webrtc_line(
            log::Level::Info,
            "(mf_h264_encoder_impl.cc:250): MFH264: initialized 868x488 @30fps"
        ));
    }

    #[test]
    fn audio_lines_are_kept_and_endpoint_dumps_and_noise_are_skipped() {
        assert!(keeps_webrtc_line(
            log::Level::Debug,
            "(audio_device_impl.cc:123): Init"
        ));
        assert!(!keeps_webrtc_line(
            log::Level::Debug,
            "(audio_device_impl.cc:655): PlayoutDeviceName(0, ...)"
        ));
        assert!(!keeps_webrtc_line(
            log::Level::Debug,
            "(audio_device_impl.cc:632): PlayoutDevices"
        ));
        assert!(!keeps_webrtc_line(
            log::Level::Debug,
            "(audio_device_impl.cc:640): RecordingDevices"
        ));
        assert!(!keeps_webrtc_line(
            log::Level::Debug,
            "(audio_device_impl.cc:648): RecordingDeviceName(1, ...)"
        ));
        assert!(!keeps_webrtc_line(
            log::Level::Debug,
            "(audio_device_impl.cc:664): output: name = Headset Game"
        ));
        assert!(!keeps_webrtc_line(
            log::Level::Debug,
            "(audio_device_impl.cc:667): output: guid = "
        ));
        assert!(!keeps_webrtc_line(
            log::Level::Debug,
            "(audio_device_impl.cc:680): input: name = Headset Chat"
        ));
        assert!(!keeps_webrtc_line(
            log::Level::Debug,
            "(audio_device_impl.cc:683): input: guid = "
        ));
        assert!(!keeps_webrtc_line(
            log::Level::Debug,
            "(audio_device_impl.cc:620): Initialized: 1"
        ));
        assert!(keeps_webrtc_line(
            log::Level::Debug,
            "(audio_device_impl.cc:700): output: 1"
        ));
        assert!(keeps_webrtc_line(
            log::Level::Debug,
            "(audio_device_impl.cc:710): input: 0"
        ));
        assert!(!keeps_webrtc_line(
            log::Level::Debug,
            "(audio_device_impl.cc:655): virtual webrtc::AudioDeviceModuleImpl::PlayoutDeviceName(0, ...)"
        ));
        assert!(!keeps_webrtc_line(
            log::Level::Debug,
            "(audio_device_impl.cc:632): virtual webrtc::AudioDeviceModuleImpl::PlayoutDevices"
        ));
        assert!(keeps_webrtc_line(
            log::Level::Debug,
            "(audio_device_impl.cc:635): output: 4"
        ));
        assert!(keeps_webrtc_line(
            log::Level::Debug,
            "(audio_device_pulse_linux.cc:1161): disconnected recording"
        ));
        assert!(keeps_webrtc_line(
            log::Level::Debug,
            "(audio_device_pulse_linux.cc:1366): failed"
        ));
        assert!(keeps_webrtc_line(
            log::Level::Debug,
            "(audio_device_pulse_linux.cc:1735): PulseAudio terminated"
        ));
        assert!(keeps_webrtc_line(
            log::Level::Debug,
            "(webrtc_voice_engine.cc:10): WebRtcVoiceEngine::Init"
        ));
        assert!(!keeps_webrtc_line(
            log::Level::Debug,
            "(audio_device_core_win.cc:4090): endpoint 3"
        ));
        assert!(keeps_webrtc_line(
            log::Level::Debug,
            "(audio_device_core_win.cc:412): AvRevertMmThreadCharacteristics() is OK"
        ));
        assert!(!keeps_webrtc_line(
            log::Level::Debug,
            "(audio_device_buffer.cc:450): [REC : 10000msec, 48kHz] callbacks: 1000"
        ));
        assert!(!keeps_webrtc_line(
            log::Level::Debug,
            "(audio_device_pulse_linux.cc:2236): requesting data"
        ));
        assert!(!keeps_webrtc_line(
            log::Level::Debug,
            "(audio_device_pulse_linux.cc:2256): will write"
        ));
        assert!(!keeps_webrtc_line(
            log::Level::Debug,
            "(peer_connection.cc:55): something"
        ));
        assert!(keeps_webrtc_line(
            log::Level::Warn,
            "(peer_connection.cc:55): ICE failed"
        ));
    }

    #[test]
    fn enabled_gate_defaults_and_toggles() {
        set_enabled(false);
        assert!(!is_enabled());
        set_enabled(true);
        assert!(is_enabled());
        set_enabled(false);
        assert!(!is_enabled());
    }

    #[test]
    fn ring_rotation_preserves_previous_content() {
        let root = tempdir().unwrap();
        let path = root.path().join(DIAGNOSTICS_FILE);
        fs::write(&path, "a".repeat(MAX_BYTES as usize)).unwrap();
        append_rotated(&path, MAX_BYTES, RING_SLOTS, "fresh-line\n").unwrap();
        assert!(ring_path(&path, 1).exists());
        let current = fs::read_to_string(&path).unwrap();
        assert!(current.contains("fresh-line"));
        assert!(!current.contains(&"a".repeat(32)));
        let previous = fs::read_to_string(ring_path(&path, 1)).unwrap();
        assert!(previous.starts_with('a'));
    }

    #[test]
    fn own_crate_prefixes_match() {
        assert!(is_own_crate("app::linux_browser"));
        assert!(is_own_crate("state::notice"));
        assert!(is_own_crate("browser::broker_sso"));
        assert!(is_own_crate("app_base::diagnostics"));
        assert!(!is_own_crate("hyper::client"));
    }
}
