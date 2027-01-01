use std::collections::HashMap;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, LazyLock, Mutex, OnceLock};
use std::time::{Duration, Instant};

/// An account's log, in the account's folder.
pub const DIAGNOSTICS_FILE: &str = "diagnostics.log";
/// The app's own log: lines that belong to no account.
pub const PROCESS_FILE: &str = "app.log";
pub const DIAGNOSTICS_SETTING_KEY: &str = "diagnostics_enabled";
pub const ENV_DEBUG_LOG: &str = "RUSTY_TEAMS_DEBUG_LOG";
pub const DEBUG_LOG_FLAG: &str = "--debug-log";

const MAX_BYTES: u64 = 1024 * 1024;
const RING_SLOTS: u32 = 2;
const MERGE_CAP_BYTES: u64 = 1024 * 1024;
const SLOW_UI_HANDLER: Duration = Duration::from_millis(30);
const SLOW_FRAME: Duration = Duration::from_millis(100);
const SLOW_FRAME_LINES: Duration = Duration::from_secs(2);

const REPEAT_AFTER: Duration = Duration::from_secs(60);
const CLIPPING: &str = "Possible clipping detected";

static PATH: OnceLock<PathBuf> = OnceLock::new();
static REPEATS: LazyLock<Mutex<Repeats>> = LazyLock::new(Mutex::default);
static ENABLED: AtomicBool = AtomicBool::new(false);

const OWN_CRATE_PREFIXES: [&str; 12] = [
    "agent_source",
    "app",
    "app_base",
    "state",
    "calling",
    "chatsvc",
    "session",
    "webview",
    "mcp",
    "agents",
    "teams",
    "browser",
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

/// Hears about every frame. A slow one gets a line, at most one every two seconds, so a machine
/// that draws everything slowly does not fill the log.
pub fn note_frame(build: Duration, show: Duration) {
    static SLOW: Mutex<SlowFrames> = Mutex::new(SlowFrames::new());
    crate::graphics_wake::note_show(show);
    if build + show < SLOW_FRAME {
        return;
    }
    let line = SLOW
        .lock()
        .ok()
        .and_then(|mut slow| slow.note(build, show, Instant::now()));
    if let Some(line) = line {
        record(line);
    }
}

struct SlowFrames {
    last_line: Option<Instant>,
    unsaid: u32,
    unsaid_worst: Duration,
}

impl SlowFrames {
    const fn new() -> Self {
        SlowFrames {
            last_line: None,
            unsaid: 0,
            unsaid_worst: Duration::ZERO,
        }
    }

    fn note(&mut self, build: Duration, show: Duration, now: Instant) -> Option<String> {
        if self
            .last_line
            .is_some_and(|last| now.duration_since(last) < SLOW_FRAME_LINES)
        {
            self.unsaid += 1;
            self.unsaid_worst = self.unsaid_worst.max(build + show);
            return None;
        }
        let mut line = format!(
            "slow frame: built in {} ms, shown in {} ms",
            build.as_millis(),
            show.as_millis()
        );
        if self.unsaid > 0 {
            line.push_str(&format!(
                ", {} more since the last line, up to {} ms",
                self.unsaid,
                self.unsaid_worst.as_millis()
            ));
        }
        *self = SlowFrames {
            last_line: Some(now),
            ..SlowFrames::new()
        };
        Some(line)
    }
}

pub fn record_if_slow(label: &str, elapsed: Duration) {
    if let Some(line) = slow_handler_line(label, elapsed) {
        record(line);
    }
}

fn slow_handler_line(label: &str, elapsed: Duration) -> Option<String> {
    (elapsed >= SLOW_UI_HANDLER)
        .then(|| format!("slow ui handler: {label} took {} ms", elapsed.as_millis()))
}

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

/// Chronological merge of rotated slots then current (capped), for support packages.
pub fn read_merged(max_bytes: u64) -> String {
    let Some(path) = PATH.get() else {
        return String::new();
    };
    read_ring_merged(path, RING_SLOTS, max_bytes.min(MERGE_CAP_BYTES).max(1))
}

/// Removes the app's own log and the crash log. An account's log goes with
/// [`SessionDiagnostics::clear`].
pub fn clear_logs() {
    let Some(root) = directory() else {
        return;
    };
    remove_ring(&root.join(PROCESS_FILE), RING_SLOTS);
    remove_ring(&root.join(crate::crash_log::CRASH_LOG_FILE), 1);
}

fn remove_ring(path: &Path, slots: u32) {
    let _ = fs::remove_file(path);
    for slot in 1..=slots {
        let _ = fs::remove_file(ring_path(path, slot));
    }
}

/// Where one account keeps its log, call reports, call dumps and support packages. The default
/// has no folder: the demo and tests write where the app itself does.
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

    pub fn folder(&self) -> Option<PathBuf> {
        match &self.folder {
            Some(folder) => Some(folder.to_path_buf()),
            None => directory(),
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

    /// For what the `log` macros would write, which only happens with debug logging on.
    pub fn record_debug(&self, message: impl AsRef<str>) {
        if is_enabled() {
            self.record(message);
        }
    }

    pub fn record_if_slow(&self, label: &str, elapsed: Duration) {
        if let Some(line) = slow_handler_line(label, elapsed) {
            self.record(line);
        }
    }

    pub fn read_merged(&self, max_bytes: u64) -> String {
        let Some(folder) = &self.folder else {
            return String::new();
        };
        read_ring_merged(
            &folder.join(DIAGNOSTICS_FILE),
            RING_SLOTS,
            max_bytes.min(MERGE_CAP_BYTES).max(1),
        )
    }

    pub fn call_reports_dir(&self) -> Option<PathBuf> {
        Some(self.folder()?.join(crate::support::CALL_REPORTS_DIR))
    }

    pub fn call_dumps_dir(&self) -> Option<PathBuf> {
        Some(self.folder()?.join(crate::support::CALL_DUMPS_DIR))
    }

    pub fn support_bundles_dir(&self) -> Option<PathBuf> {
        Some(self.folder()?.join(crate::support::SUPPORT_BUNDLES_DIR))
    }

    /// Removes the account's log and call dumps.
    pub fn clear(&self) -> std::io::Result<()> {
        if let Some(folder) = &self.folder {
            remove_ring(&folder.join(DIAGNOSTICS_FILE), RING_SLOTS);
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
        // Sees every line: a device count is told by the call before it, which is not kept.
        let fresh = REPEATS
            .lock()
            .map_or(true, |mut repeats| repeats.is_fresh(&text, Instant::now()));
        if target == "libwebrtc" {
            if fresh && keeps_webrtc_line(entry.metadata().level(), &text) {
                record(format!("webrtc: {text}"));
            }
            return;
        }
        if !fresh {
            return;
        }
        let level = entry.metadata().level().as_str().to_ascii_lowercase();
        let short = target.split("::").next().unwrap_or(target);
        record(format!("{level} {short}: {text}"));
    }

    fn flush(&self) {}
}

/// Lines a call writes many times a minute: written again when the value changes, else once per
/// `REPEAT_AFTER`, so they do not push the rest out of the ring.
#[derive(Default)]
struct Repeats {
    written: HashMap<String, (String, Instant)>,
    /// The last call was a device count of the `list_devices` poll, its result comes next.
    counting: bool,
}

impl Repeats {
    fn is_fresh(&mut self, text: &str, now: Instant) -> bool {
        let Some((line, value)) = self.repeating_line(text) else {
            return true;
        };
        if let Some((last, written)) = self.written.get(line)
            && last == value
            && now.duration_since(*written) < REPEAT_AFTER
        {
            return false;
        }
        self.written
            .insert(line.to_owned(), (value.to_owned(), now));
        true
    }

    /// The line and its value: a device count, or the noise filter's warning for every clipped
    /// 10 ms frame, whose level does not matter. Other results of the audio device stay.
    fn repeating_line<'a>(&mut self, text: &'a str) -> Option<(&'a str, &'a str)> {
        if text.starts_with(CLIPPING) {
            return Some((CLIPPING, ""));
        }
        let (line, message) = text
            .split_once("): ")
            .filter(|(line, _)| line.contains("audio_device_impl.cc:"))?;
        let counts = matches!(
            adm_function_name(message),
            "PlayoutDevices" | "RecordingDevices"
        );
        let counted = std::mem::replace(&mut self.counting, counts);
        (counted && message.starts_with("output: ")).then_some((line, message))
    }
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
    fn an_account_logs_in_its_own_folder_and_clears_only_that() {
        let root = tempdir().unwrap();
        let folders = ["work", "other"].map(|name| root.path().join(name));
        let [work, other] = folders.clone().map(SessionDiagnostics::in_folder);
        work.record("work: synced");
        other.record("other: synced");
        assert!(work.read_merged(MERGE_CAP_BYTES).contains("work: synced"));
        assert!(!work.read_merged(MERGE_CAP_BYTES).contains("other"));

        let dumps = work.call_dumps_dir().unwrap();
        assert!(dumps.starts_with(&folders[0]));
        fs::create_dir_all(dumps.join("call")).unwrap();
        work.clear().unwrap();
        assert!(!folders[0].join(DIAGNOSTICS_FILE).exists());
        assert!(!dumps.join("call").exists());
        assert!(folders[1].join(DIAGNOSTICS_FILE).exists());
    }

    #[test]
    fn slow_frames_in_a_row_share_a_line() {
        let mut slow = SlowFrames::new();
        let start = Instant::now();
        let ms = Duration::from_millis;
        assert_eq!(
            slow.note(ms(120), ms(30), start).as_deref(),
            Some("slow frame: built in 120 ms, shown in 30 ms")
        );
        assert_eq!(slow.note(ms(400), ms(50), start + ms(500)), None);
        assert_eq!(slow.note(ms(90), ms(20), start + ms(900)), None);
        assert_eq!(
            slow.note(ms(110), ms(0), start + ms(2500)).as_deref(),
            Some(
                "slow frame: built in 110 ms, shown in 0 ms, 2 more since the last line, up to 450 ms"
            )
        );
        let later = slow.note(ms(110), ms(0), start + ms(9000)).unwrap();
        assert!(!later.contains("more"), "{later}");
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
    fn a_repeated_line_is_written_on_change_and_once_a_minute() {
        let start = Instant::now();
        let at = |seconds| start + Duration::from_secs(seconds);
        let mut repeats = Repeats::default();
        let mut poll = |call: &str, line: u32, devices: u32, seconds: u64| {
            let call = format!("(audio_device_impl.cc:632): {call}");
            assert!(repeats.is_fresh(&call, at(seconds)));
            let count = format!("(audio_device_impl.cc:{line}): output: {devices}");
            repeats.is_fresh(&count, at(seconds))
        };
        let windows = "virtual webrtc::AudioDeviceModuleImpl::RecordingDevices";
        assert!(poll("PlayoutDevices", 635, 3, 0));
        assert!(poll(windows, 697, 3, 0), "another line");
        assert!(!poll("PlayoutDevices", 635, 3, 1));
        assert!(!poll(windows, 697, 3, 1));
        assert!(poll("PlayoutDevices", 635, 4, 2), "a new device");
        assert!(poll("PlayoutDevices", 635, 3, 3), "it went again");
        assert!(!poll("PlayoutDevices", 635, 3, 62));
        assert!(poll("PlayoutDevices", 635, 3, 63));
        for second in 64..66 {
            assert!(poll("Playing", 850, 0, second), "the result of a call");
        }

        assert!(repeats.is_fresh("Possible clipping detected (1.000).", at(0)));
        assert!(!repeats.is_fresh("Possible clipping detected (0.999).", at(1)));
        assert!(repeats.is_fresh("Possible clipping detected (1.000).", at(60)));

        for _ in 0..2 {
            assert!(repeats.is_fresh("(audio_device_impl.cc:770): StopPlayout", at(0)));
            assert!(repeats.is_fresh("live: Disconnected closed_by_server", at(0)));
        }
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
