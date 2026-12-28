use std::ffi::{OsStr, OsString};
use std::io::Write;
use std::path::{Path, PathBuf};

use serde::ser::Serializer;
use serde::{Deserialize, Deserializer, Serialize};

use crate::ui_locale::{tr, tr_with};

pub mod folder_zip;

const FALLBACK_FILE_NAME: &str = "file";
const PART_SUFFIX: &str = ".part";
// Unix counts bytes; Windows counts UTF-16 code units.
const MAX_NAME_LENGTH: usize = 255;
const MAX_EXTENSION_LENGTH: usize = 32;
const DEMO_DIRECTORY: &str = "rusty-teams-demo";
const ASK_KEY: &str = "ask_where_to_save_files";
const DEMO_CONTENT: &[u8] = b"Rusty Teams demo file\n";
/// Finished entries kept in memory and in the saved history; active downloads are never pruned.
pub const MAX_HISTORY_ENTRIES: usize = 50;
/// Keep a batch within the number of completed items the downloads list retains.
pub const MAX_BULK_DOWNLOAD_FILES: usize = MAX_HISTORY_ENTRIES;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DownloadState {
    Saving(u8),
    Saved(PathBuf),
    Failed(String),
}

#[cfg(windows)]
const UTF16_PATH_MARKER: &[u8] = &[0xff, 0xfe];

fn path_bytes(path: &Path) -> Vec<u8> {
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStrExt;
        path.as_os_str().as_bytes().to_vec()
    }
    #[cfg(windows)]
    {
        use std::os::windows::ffi::OsStrExt;
        let mut bytes = UTF16_PATH_MARKER.to_vec();
        for unit in path.as_os_str().encode_wide() {
            bytes.extend_from_slice(&unit.to_le_bytes());
        }
        bytes
    }
    #[cfg(not(any(unix, windows)))]
    {
        path.to_string_lossy().as_bytes().to_vec()
    }
}

fn path_from_bytes(bytes: Vec<u8>) -> PathBuf {
    #[cfg(unix)]
    {
        use std::ffi::OsString;
        use std::os::unix::ffi::OsStringExt;
        PathBuf::from(OsString::from_vec(bytes))
    }
    #[cfg(windows)]
    {
        use std::ffi::OsString;
        use std::os::windows::ffi::OsStringExt;
        if let Some(encoded) = bytes.strip_prefix(UTF16_PATH_MARKER)
            && encoded.len().is_multiple_of(2)
        {
            let wide: Vec<u16> = encoded
                .chunks_exact(2)
                .map(|pair| u16::from_le_bytes([pair[0], pair[1]]))
                .collect();
            return PathBuf::from(OsString::from_wide(&wide));
        }
        // History written before Windows paths were stored as UTF-16 code units.
        PathBuf::from(String::from_utf8_lossy(&bytes).into_owned())
    }
    #[cfg(not(any(unix, windows)))]
    {
        PathBuf::from(String::from_utf8_lossy(&bytes).into_owned())
    }
}

impl Serialize for DownloadState {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        match self {
            DownloadState::Saving(percent) => {
                serializer.serialize_newtype_variant("DownloadState", 0, "Saving", percent)
            }
            DownloadState::Saved(path) => {
                serializer.serialize_newtype_variant("DownloadState", 1, "Saved", &path_bytes(path))
            }
            DownloadState::Failed(reason) => {
                serializer.serialize_newtype_variant("DownloadState", 2, "Failed", reason)
            }
        }
    }
}

impl<'de> Deserialize<'de> for DownloadState {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        #[derive(Deserialize)]
        #[serde(untagged)]
        enum SavedPath {
            Text(String),
            Bytes(Vec<u8>),
        }
        #[derive(Deserialize)]
        enum Wire {
            Saving(u8),
            Saved(SavedPath),
            Failed(String),
        }
        Ok(match Wire::deserialize(deserializer)? {
            Wire::Saving(percent) => DownloadState::Saving(percent),
            Wire::Saved(SavedPath::Text(path)) => DownloadState::Saved(PathBuf::from(path)),
            Wire::Saved(SavedPath::Bytes(bytes)) => DownloadState::Saved(path_from_bytes(bytes)),
            Wire::Failed(reason) => DownloadState::Failed(reason),
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ClickAction {
    Start,
    Reveal(PathBuf),
    Ignore,
}

pub fn click_action(state: Option<&DownloadState>) -> ClickAction {
    match state {
        None | Some(DownloadState::Failed(_)) => ClickAction::Start,
        Some(DownloadState::Saved(path)) => ClickAction::Reveal(path.clone()),
        Some(DownloadState::Saving(_)) => ClickAction::Ignore,
    }
}

/// A bulk action must not discard a previously successful download's history.
pub fn bulk_download_should_start(state: Option<&DownloadState>) -> bool {
    matches!(state, None | Some(DownloadState::Failed(_)))
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ButtonLook {
    pub symbol: &'static str,
    pub percent: Option<u8>,
    pub tooltip: String,
    pub clickable: bool,
}

pub fn button_look(state: Option<&DownloadState>) -> ButtonLook {
    match state {
        None => ButtonLook {
            symbol: "download",
            percent: None,
            tooltip: tr("base.download.download"),
            clickable: true,
        },
        Some(DownloadState::Saving(percent)) => ButtonLook {
            symbol: "download",
            percent: Some(*percent),
            tooltip: tr("base.download.saving"),
            clickable: false,
        },
        Some(DownloadState::Saved(path)) => ButtonLook {
            symbol: "folder_open",
            percent: None,
            tooltip: tr_with(
                "base.download.show_in_folder",
                &[("path", &display_path(path, home_dir()))],
            ),
            clickable: true,
        },
        Some(DownloadState::Failed(reason)) => ButtonLook {
            symbol: "refresh",
            percent: None,
            tooltip: tr_with("base.download.save_failed", &[("reason", reason.as_str())]),
            clickable: true,
        },
    }
}

pub fn percent_label(percent: u8) -> String {
    format!("{percent} %")
}

pub fn progress_fraction(state: Option<&DownloadState>) -> Option<f32> {
    match state {
        Some(DownloadState::Saving(percent)) => Some(f32::from((*percent).min(100)) / 100.),
        _ => None,
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct DownloadKey {
    pub conversation_id: String,
    pub message_key: String,
    pub open_url: String,
}

impl DownloadKey {
    pub fn new(conversation_id: &str, message_key: &str, open_url: &str) -> Self {
        DownloadKey {
            conversation_id: conversation_id.to_owned(),
            message_key: message_key.to_owned(),
            open_url: open_url.to_owned(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DownloadEntry {
    pub key: DownloadKey,
    pub name: String,
    pub source: String,
    pub state: DownloadState,
}

/// Downloads in the order they were started, one entry per file. Saved files survive a restart.
#[derive(Default)]
pub struct Downloads {
    entries: Vec<DownloadEntry>,
}

impl Downloads {
    pub fn state(&self, key: &DownloadKey) -> Option<&DownloadState> {
        self.entry(key).map(|entry| &entry.state)
    }

    pub fn entry(&self, key: &DownloadKey) -> Option<&DownloadEntry> {
        self.entries.iter().find(|entry| &entry.key == key)
    }

    pub fn entries(&self) -> &[DownloadEntry] {
        &self.entries
    }

    pub fn saved_entries(&self) -> Vec<DownloadEntry> {
        self.entries
            .iter()
            .filter(|entry| matches!(entry.state, DownloadState::Saved(_)))
            .cloned()
            .collect()
    }

    pub fn restore_saved(&mut self, entries: impl IntoIterator<Item = DownloadEntry>) {
        for entry in entries {
            if !matches!(entry.state, DownloadState::Saved(_)) || self.entry(&entry.key).is_some() {
                continue;
            }
            self.entries.push(entry);
        }
    }

    pub fn states_for(
        &self,
        conversation_id: &str,
        message_key: &str,
        open_urls: &[&str],
    ) -> Vec<Option<DownloadState>> {
        open_urls
            .iter()
            .map(|open_url| {
                self.state(&DownloadKey::new(conversation_id, message_key, open_url))
                    .cloned()
            })
            .collect()
    }

    pub fn begin(&mut self, key: &DownloadKey, name: &str, source: &str) -> bool {
        if matches!(self.state(key), Some(DownloadState::Saving(_))) {
            return false;
        }
        self.entries.retain(|entry| &entry.key != key);
        self.entries.push(DownloadEntry {
            key: key.clone(),
            name: name.to_owned(),
            source: source.to_owned(),
            state: DownloadState::Saving(0),
        });
        self.prune_history();
        true
    }

    fn prune_history(&mut self) {
        let mut excess = self
            .entries
            .iter()
            .filter(|entry| !matches!(entry.state, DownloadState::Saving(_)))
            .count()
            .saturating_sub(MAX_HISTORY_ENTRIES);
        if excess == 0 {
            return;
        }
        self.entries.retain(|entry| {
            if excess > 0 && !matches!(entry.state, DownloadState::Saving(_)) {
                excess -= 1;
                false
            } else {
                true
            }
        });
    }

    pub fn set_progress(&mut self, key: &DownloadKey, percent: u8) {
        if let Some(entry) = self.entries.iter_mut().find(|entry| &entry.key == key)
            && matches!(entry.state, DownloadState::Saving(_))
        {
            entry.state = DownloadState::Saving(percent.min(100));
        }
    }

    pub fn finish(&mut self, key: &DownloadKey, outcome: Result<PathBuf, String>) {
        let Some(entry) = self.entries.iter_mut().find(|entry| &entry.key == key) else {
            return;
        };
        if !matches!(entry.state, DownloadState::Saving(_)) {
            return;
        }
        let mut saved_path = None;
        entry.state = match outcome {
            Ok(path) => {
                if let Some(name) = path.file_name() {
                    let name = name.to_string_lossy();
                    if !name.is_empty() {
                        entry.name = name.into_owned();
                    }
                }
                saved_path = Some(path.clone());
                DownloadState::Saved(path)
            }
            Err(reason) => DownloadState::Failed(reason),
        };
        if let Some(path) = saved_path {
            let current = key.clone();
            self.entries.retain(|entry| {
                entry.key == current
                    || !matches!(&entry.state, DownloadState::Saved(saved) if saved == &path)
            });
        }
        self.prune_history();
    }
}

fn is_format_character(character: char) -> bool {
    matches!(
        character,
        '\u{ad}'
            | '\u{61c}'
            | '\u{200b}'..='\u{200f}'
            | '\u{202a}'..='\u{202e}'
            | '\u{2060}'..='\u{2064}'
            | '\u{2066}'..='\u{2069}'
            | '\u{feff}'
    )
}

fn is_reserved_windows_name(name: &str) -> bool {
    let stem = name.split('.').next().unwrap_or_default().trim_end();
    let upper = stem.to_ascii_uppercase();
    matches!(upper.as_str(), "CON" | "PRN" | "AUX" | "NUL")
        || ["COM", "LPT"].iter().any(|prefix| {
            upper
                .strip_prefix(prefix)
                .is_some_and(|number| matches!(number.as_bytes(), [b'1'..=b'9']))
        })
}

pub fn safe_file_name(name: &str) -> String {
    let cleaned: String = name
        .chars()
        .filter(|character| !is_format_character(*character))
        .map(|character| {
            if character.is_control() || "/\\:*?\"<>|".contains(character) {
                '_'
            } else {
                character
            }
        })
        .collect();
    let trimmed = cleaned.trim_start().trim_end_matches([' ', '.']);
    if trimmed.is_empty() {
        FALLBACK_FILE_NAME.to_owned()
    } else if is_reserved_windows_name(trimmed) {
        format!("_{trimmed}")
    } else if let Some(rest) = trimmed.strip_prefix('.') {
        // The sender names the file: a hidden one can be a shell's or program's settings.
        format!("_{rest}")
    } else {
        trimmed.to_owned()
    }
}

#[cfg(not(windows))]
fn split_extension(file_name: &str) -> (&str, &str) {
    match file_name.rfind('.') {
        Some(dot) if dot > 0 && file_name.len() - dot <= MAX_EXTENSION_LENGTH => {
            file_name.split_at(dot)
        }
        _ => (file_name, ""),
    }
}

#[cfg(not(windows))]
fn truncate_on_boundary(text: &str, max_bytes: usize) -> &str {
    let mut end = max_bytes.min(text.len());
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    &text[..end]
}

#[cfg(not(windows))]
pub fn numbered_name(file_name: &str, number: usize) -> String {
    let (stem, extension) = split_extension(file_name);
    let suffix = if number == 0 {
        String::new()
    } else {
        format!(" ({number})")
    };
    let budget = MAX_NAME_LENGTH.saturating_sub(suffix.len() + extension.len());
    format!("{}{suffix}{extension}", truncate_on_boundary(stem, budget))
}

#[cfg(windows)]
pub fn numbered_name(file_name: &str, number: usize) -> String {
    numbered_windows_name(OsStr::new(file_name), number)
        .into_string()
        .expect("numbering a valid Unicode name preserves UTF-16 surrogate pairs")
}

fn numbered_os_name(file_name: &OsStr, number: usize) -> OsString {
    // Try the exact selected path before applying the budget to numbered alternatives.
    if number == 0 {
        return file_name.to_owned();
    }
    #[cfg(windows)]
    return numbered_windows_name(file_name, number);
    #[cfg(not(windows))]
    match file_name.to_str() {
        Some(file_name) => numbered_name(file_name, number).into(),
        None => numbered_raw_os_name(file_name, number),
    }
}

#[cfg(unix)]
fn numbered_raw_os_name(file_name: &OsStr, number: usize) -> OsString {
    use std::os::unix::ffi::{OsStrExt, OsStringExt};
    let bytes = file_name.as_bytes();
    let (stem, extension) = match bytes.iter().rposition(|&byte| byte == b'.') {
        Some(dot) if dot > 0 && bytes.len() - dot <= MAX_EXTENSION_LENGTH => {
            (&bytes[..dot], &bytes[dot..])
        }
        _ => (bytes, &b""[..]),
    };
    let suffix = if number == 0 {
        String::new()
    } else {
        format!(" ({number})")
    };
    let budget = MAX_NAME_LENGTH.saturating_sub(suffix.len() + extension.len());
    let mut end = stem.len().min(budget);
    while end > 0 && end < stem.len() && (stem[end] & 0xc0) == 0x80 {
        end -= 1;
    }
    let mut out = Vec::with_capacity(end + suffix.len() + extension.len());
    out.extend_from_slice(&stem[..end]);
    out.extend_from_slice(suffix.as_bytes());
    out.extend_from_slice(extension);
    OsString::from_vec(out)
}

#[cfg(windows)]
fn numbered_windows_name(file_name: &OsStr, number: usize) -> OsString {
    use std::os::windows::ffi::{OsStrExt, OsStringExt};
    let units: Vec<u16> = file_name.encode_wide().collect();
    let (stem, extension) = match units.iter().rposition(|&unit| unit == u16::from(b'.')) {
        Some(dot) if dot > 0 && units.len() - dot <= MAX_EXTENSION_LENGTH => {
            (&units[..dot], &units[dot..])
        }
        _ => (&units[..], &[][..]),
    };
    let suffix: Vec<u16> = if number == 0 {
        Vec::new()
    } else {
        format!(" ({number})").encode_utf16().collect()
    };
    let budget = MAX_NAME_LENGTH.saturating_sub(suffix.len() + extension.len());
    let mut end = stem.len().min(budget);
    if end > 0
        && end < stem.len()
        && (0xdc00..=0xdfff).contains(&stem[end])
        && (0xd800..=0xdbff).contains(&stem[end - 1])
    {
        end -= 1;
    }
    let mut out = Vec::with_capacity(end + suffix.len() + extension.len());
    out.extend_from_slice(&stem[..end]);
    out.extend_from_slice(&suffix);
    out.extend_from_slice(extension);
    OsString::from_wide(&out)
}

#[cfg(not(any(unix, windows)))]
fn numbered_raw_os_name(file_name: &OsStr, number: usize) -> OsString {
    OsString::from(numbered_name(&file_name.to_string_lossy(), number))
}

pub fn pick_downloads_directory(download: Option<PathBuf>, home: Option<PathBuf>) -> PathBuf {
    download
        .or_else(|| home.map(|home| home.join("Downloads")))
        .unwrap_or_else(std::env::temp_dir)
}

pub fn downloads_directory() -> PathBuf {
    let directories = directories::UserDirs::new();
    pick_downloads_directory(
        directories
            .as_ref()
            .and_then(|directories| directories.download_dir().map(Path::to_path_buf)),
        directories
            .as_ref()
            .map(|directories| directories.home_dir().to_path_buf()),
    )
}

/// Local setting, like Teams' "Always ask where to save files": off by default.
pub fn load_ask_where(store: &store::Store) -> bool {
    store.meta(ASK_KEY).ok().flatten().as_deref() == Some("1")
}

pub fn save_ask_where(store: &store::Store, ask: bool) {
    if let Err(error) = store.set_meta(ASK_KEY, if ask { "1" } else { "0" }) {
        log::warn!("saving {ASK_KEY} failed: {error}");
    }
}

pub fn demo_directory() -> PathBuf {
    std::env::temp_dir().join(DEMO_DIRECTORY)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RevealTarget {
    File(PathBuf),
    Folder(PathBuf),
}

pub fn reveal_target(path: &Path, exists: bool, fallback_folder: PathBuf) -> RevealTarget {
    if exists {
        RevealTarget::File(path.to_path_buf())
    } else {
        RevealTarget::Folder(fallback_folder)
    }
}

/// The folder to show when a saved file is gone: its folder if it still exists, else Downloads.
pub fn saved_folder(path: &Path) -> PathBuf {
    path.parent()
        .filter(|folder| folder.is_dir())
        .map(Path::to_path_buf)
        .unwrap_or_else(downloads_directory)
}

fn home_dir() -> Option<&'static Path> {
    static HOME: std::sync::OnceLock<Option<PathBuf>> = std::sync::OnceLock::new();
    HOME.get_or_init(|| directories::UserDirs::new().map(|d| d.home_dir().to_path_buf()))
        .as_deref()
}

/// The path for a tooltip: the home folder shown as `~`, except on Windows, which has no such habit.
pub fn display_path(path: &Path, home: Option<&Path>) -> String {
    #[cfg(not(windows))]
    if let Some(rest) = home.and_then(|home| path.strip_prefix(home).ok()) {
        return Path::new("~").join(rest).display().to_string();
    }
    let _ = home;
    path.display().to_string()
}

#[cfg_attr(not(windows), allow(dead_code))]
pub fn explorer_select_argument(path: &Path) -> String {
    format!("/select,\"{}\"", path.display())
}

pub fn reveal_in_file_manager(path: &Path) {
    let mut command = reveal_command(path);
    if let Ok(mut child) = command.spawn() {
        std::thread::spawn(move || {
            let _ = child.wait();
        });
    }
}

#[cfg(windows)]
fn reveal_command(path: &Path) -> std::process::Command {
    use std::os::windows::process::CommandExt as _;
    let mut command = std::process::Command::new("explorer.exe");
    command.raw_arg(explorer_select_argument(path));
    command
}

#[cfg(target_os = "macos")]
fn reveal_command(path: &Path) -> std::process::Command {
    let mut command = std::process::Command::new("open");
    command.arg("-R").arg(path);
    command
}

#[cfg(not(any(windows, target_os = "macos")))]
fn reveal_command(path: &Path) -> std::process::Command {
    let mut command = std::process::Command::new("xdg-open");
    command.arg(path.parent().unwrap_or(path));
    #[cfg(target_os = "linux")]
    crate::linux_gpu::keep_from(&mut command);
    #[cfg(target_os = "linux")]
    crate::linux_fonts::keep_from(&mut command);
    command
}

#[cfg(unix)]
type FileIdentity = (u64, u64);
#[cfg(windows)]
type FileIdentity = (u32, u64);
#[cfg(not(any(unix, windows)))]
type FileIdentity = std::time::SystemTime;

/// The file a user confirmed they want to replace, identified at confirmation time.
///
/// The retained open handle keeps the original file alive, so its identity cannot be reused by
/// a successor while the download runs. On Windows it is released immediately before the final
/// rename (MoveFileEx cannot replace an open file). Only regular files are accepted.
pub struct Replacement {
    identity: FileIdentity,
    #[cfg(any(unix, windows))]
    _handle: std::fs::File,
}

#[cfg(target_os = "linux")]
const OPEN_NONBLOCK: i32 = 0o4000;
#[cfg(target_os = "macos")]
const OPEN_NONBLOCK: i32 = 0x0004;
#[cfg(all(unix, not(any(target_os = "linux", target_os = "macos"))))]
const OPEN_NONBLOCK: i32 = 0;

#[cfg(unix)]
fn open_confirmed_file(path: &Path) -> Option<std::fs::File> {
    use std::os::unix::fs::OpenOptionsExt;
    let mut options = std::fs::OpenOptions::new();
    options.read(true).custom_flags(OPEN_NONBLOCK);
    let file = options.open(path).ok()?;
    file.metadata().ok()?.is_file().then_some(file)
}

#[cfg(windows)]
fn open_confirmed_file(path: &Path) -> Option<std::fs::File> {
    use std::os::windows::fs::OpenOptionsExt;
    let mut options = std::fs::OpenOptions::new();
    // FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE so the final replace can proceed.
    options.read(true).share_mode(0x0000_0007);
    let file = options.open(path).ok()?;
    file.metadata().ok()?.is_file().then_some(file)
}

impl Replacement {
    /// Captures the identity of the regular file currently at `target`, or `None` otherwise.
    pub fn confirm(target: &Path) -> Option<Self> {
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            let handle = open_confirmed_file(target)?;
            let metadata = handle.metadata().ok()?;
            Some(Self {
                identity: (metadata.dev(), metadata.ino()),
                _handle: handle,
            })
        }
        #[cfg(windows)]
        {
            let handle = open_confirmed_file(target)?;
            Some(Self {
                identity: file_identity_of(&handle)?,
                _handle: handle,
            })
        }
        #[cfg(not(any(unix, windows)))]
        {
            Some(Self {
                identity: file_identity(target)?,
            })
        }
    }
}

#[cfg(windows)]
fn file_identity_of(file: &std::fs::File) -> Option<FileIdentity> {
    use std::os::windows::io::AsRawHandle;
    use windows::Win32::Foundation::HANDLE;
    use windows::Win32::Storage::FileSystem::{
        BY_HANDLE_FILE_INFORMATION, GetFileInformationByHandle,
    };
    let mut info = BY_HANDLE_FILE_INFORMATION::default();
    unsafe { GetFileInformationByHandle(HANDLE(file.as_raw_handle()), &mut info) }.ok()?;
    let index = (u64::from(info.nFileIndexHigh) << 32) | u64::from(info.nFileIndexLow);
    Some((info.dwVolumeSerialNumber, index))
}

fn file_identity(path: &Path) -> Option<FileIdentity> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let metadata = std::fs::metadata(path).ok()?;
        Some((metadata.dev(), metadata.ino()))
    }
    #[cfg(windows)]
    {
        let file = open_confirmed_file(path)?;
        file_identity_of(&file)
    }
    #[cfg(not(any(unix, windows)))]
    {
        std::fs::metadata(path).ok()?.modified().ok()
    }
}

/// The original directory chosen for a batch. Keep the directory handle alive so a
/// removed directory's identity cannot be recycled while failed entries can be retried.
#[derive(Debug, Clone)]
pub struct BulkDestination {
    directory: PathBuf,
    identity: FileIdentity,
    #[cfg(any(unix, windows))]
    _handle: std::sync::Arc<std::fs::File>,
}

#[cfg(unix)]
fn open_bulk_directory(path: &Path) -> Option<std::fs::File> {
    use std::os::unix::fs::OpenOptionsExt;
    // Open only an identity/search handle, not a directory listing. A directory
    // can allow creating files while denying permission to list its contents.
    #[cfg(target_os = "linux")]
    let flags = libc::O_PATH | libc::O_DIRECTORY;
    #[cfg(target_os = "macos")]
    let flags = libc::O_SEARCH;
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    let flags = OPEN_NONBLOCK;
    let file = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(flags)
        .open(path)
        .ok()?;
    file.metadata().ok()?.is_dir().then_some(file)
}

#[cfg(windows)]
fn open_bulk_directory(path: &Path) -> Option<std::fs::File> {
    use std::os::windows::fs::OpenOptionsExt;
    // FILE_FLAG_BACKUP_SEMANTICS opens a directory; allow normal directory operations.
    let file = std::fs::OpenOptions::new()
        .read(true)
        .share_mode(0x0000_0007)
        .custom_flags(0x0200_0000)
        .open(path)
        .ok()?;
    file.metadata().ok()?.is_dir().then_some(file)
}

#[cfg(unix)]
fn directory_handle_identity(file: &std::fs::File) -> Option<FileIdentity> {
    use std::os::unix::fs::MetadataExt;
    let metadata = file.metadata().ok()?;
    Some((metadata.dev(), metadata.ino()))
}

#[cfg(windows)]
fn directory_handle_identity(file: &std::fs::File) -> Option<FileIdentity> {
    file_identity_of(file)
}

impl BulkDestination {
    pub fn confirm(directory: &Path) -> Option<Self> {
        #[cfg(any(unix, windows))]
        {
            let handle = open_bulk_directory(directory)?;
            Some(Self {
                directory: directory.to_path_buf(),
                identity: directory_handle_identity(&handle)?,
                _handle: std::sync::Arc::new(handle),
            })
        }
        #[cfg(not(any(unix, windows)))]
        {
            let _ = directory;
            None
        }
    }

    pub fn matches(&self, target: &Path) -> bool {
        if target_directory(target) != self.directory {
            return false;
        }
        #[cfg(any(unix, windows))]
        {
            open_bulk_directory(&self.directory)
                .and_then(|handle| directory_handle_identity(&handle))
                .as_ref()
                == Some(&self.identity)
        }
        #[cfg(not(any(unix, windows)))]
        false
    }

    fn check(&self, target: &Path) -> std::io::Result<()> {
        if self.matches(target) {
            Ok(())
        } else {
            Err(std::io::Error::other(tr("shared_tab.bulk_retry_session")))
        }
    }
}

/// Opens a directory without following a trailing symlink.
pub fn open_root_directory(path: &Path) -> Result<std::fs::File, String> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        let file = std::fs::OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW)
            .open(path)
            .map_err(|e| e.to_string())?;
        if !file.metadata().map_err(|e| e.to_string())?.is_dir() {
            return Err("selected path is not a folder".into());
        }
        Ok(file)
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        let meta = std::fs::symlink_metadata(path).map_err(|e| e.to_string())?;
        if meta.file_type().is_symlink() || !meta.is_dir() {
            return Err("symbolic links cannot be uploaded as folders".into());
        }
        // FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT
        let file = std::fs::OpenOptions::new()
            .read(true)
            .share_mode(0x0000_0007)
            .custom_flags(0x0200_0000 | 0x0020_0000)
            .open(path)
            .map_err(|e| e.to_string())?;
        if !file.metadata().map_err(|e| e.to_string())?.is_dir() {
            return Err("selected path is not a folder".into());
        }
        Ok(file)
    }
}

/// Reads a regular file under `root` by traversing `rel_dir` + `file_name` without following symlinks.
pub fn read_relative_file(
    root: &std::fs::File,
    root_path: &Path,
    rel_dir: &[String],
    file_name: &str,
    max_bytes: u64,
) -> Result<Vec<u8>, String> {
    use std::io::Read;

    #[cfg(unix)]
    let _ = root_path;

    #[cfg(unix)]
    let mut file = {
        use std::ffi::CString;
        use std::os::unix::io::{AsRawFd, FromRawFd};

        fn openat_checked(
            dir_fd: std::os::unix::io::RawFd,
            segment: &str,
            flags: libc::c_int,
        ) -> Result<std::fs::File, String> {
            if segment.is_empty()
                || segment == "."
                || segment == ".."
                || segment.contains('/')
                || segment.contains('\0')
            {
                return Err("invalid path segment".into());
            }
            let c_name = CString::new(segment).map_err(|e| e.to_string())?;
            let fd = unsafe { libc::openat(dir_fd, c_name.as_ptr(), flags) };
            if fd < 0 {
                return Err(std::io::Error::last_os_error().to_string());
            }
            Ok(unsafe { std::fs::File::from_raw_fd(fd) })
        }

        let mut current: Option<std::fs::File> = None;
        for segment in rel_dir {
            let parent_fd = current.as_ref().map_or(root.as_raw_fd(), |f| f.as_raw_fd());
            let next = openat_checked(
                parent_fd,
                segment,
                libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW,
            )?;
            current = Some(next);
        }
        let parent_fd = current.as_ref().map_or(root.as_raw_fd(), |f| f.as_raw_fd());
        openat_checked(parent_fd, file_name, libc::O_RDONLY | libc::O_NOFOLLOW)?
    };

    #[cfg(windows)]
    let mut file = {
        use std::os::windows::fs::OpenOptionsExt;
        let expected_id = directory_handle_identity(root)
            .ok_or_else(|| "cannot verify root folder identity".to_owned())?;
        let reopened = open_root_directory(root_path)?;
        let current_id = directory_handle_identity(&reopened)
            .ok_or_else(|| "cannot verify root folder identity".to_owned())?;
        if current_id != expected_id {
            return Err("selected root folder changed".into());
        }
        let mut current = root_path.to_path_buf();
        for segment in rel_dir {
            if segment.is_empty()
                || segment == "."
                || segment == ".."
                || segment.contains('/')
                || segment.contains('\\')
                || segment.contains('\0')
            {
                return Err("invalid path segment".into());
            }
            current.push(segment);
            let meta = std::fs::symlink_metadata(&current).map_err(|e| e.to_string())?;
            if meta.file_type().is_symlink() || !meta.is_dir() {
                return Err("refused to traverse symlink".into());
            }
        }
        current.push(file_name);
        let meta = std::fs::symlink_metadata(&current).map_err(|e| e.to_string())?;
        if meta.file_type().is_symlink() || !meta.is_file() {
            return Err("refused to read symlink or non-regular file".into());
        }
        std::fs::OpenOptions::new()
            .read(true)
            .custom_flags(0x0020_0000)
            .open(&current)
            .map_err(|e| e.to_string())?
    };

    let meta = file.metadata().map_err(|e| e.to_string())?;
    if !meta.is_file() || meta.len() == 0 || meta.len() > max_bytes {
        return Err("file is not a regular file or exceeds size limit".into());
    }
    let mut bytes = Vec::with_capacity(meta.len() as usize);
    std::io::Read::by_ref(&mut file)
        .take(max_bytes + 1)
        .read_to_end(&mut bytes)
        .map_err(|e| e.to_string())?;
    if bytes.len() as u64 > max_bytes || bytes.is_empty() {
        return Err("file is empty or exceeds size limit".into());
    }
    Ok(bytes)
}

pub struct PartFile {
    file: tempfile::NamedTempFile,
    target: PathBuf,
    replacement: Option<Replacement>,
    bulk_destination: Option<BulkDestination>,
}

/// The name the save dialog proposes: the first one in `directory` that is not taken.
pub fn free_name(directory: &Path, file_name: &str) -> String {
    let file_name = safe_file_name(file_name);
    (0usize..)
        .map(|number| numbered_name(&file_name, number))
        .find(|name| !directory.join(name).exists())
        .expect("the numbering never runs out")
}

/// Choose distinct safe targets in selection order without creating files.
/// PartFile still claims a free name at completion to handle filesystem races.
pub fn bulk_targets<'a>(
    directory: &Path,
    names: impl IntoIterator<Item = &'a str>,
) -> Vec<PathBuf> {
    let mut reserved = std::collections::HashSet::new();
    names
        .into_iter()
        .map(|name| {
            let safe = safe_file_name(name);
            let candidate = (0usize..)
                .map(|number| numbered_name(&safe, number))
                .find(|candidate| {
                    // Be conservative even on case-sensitive filesystems. A dangling
                    // symlink is taken too; PartFile will additionally protect the final claim.
                    !reserved.contains(&candidate.to_lowercase())
                        && std::fs::symlink_metadata(directory.join(candidate)).is_err()
                })
                .expect("the numbering never runs out");
            reserved.insert(candidate.to_lowercase());
            directory.join(candidate)
        })
        .collect()
}

fn target_directory(path: &Path) -> &Path {
    match path.parent() {
        Some(parent) if !parent.as_os_str().is_empty() => parent,
        _ => Path::new("."),
    }
}

impl PartFile {
    /// Writes a short, randomly named `.part` file next to `target` (same folder, so the rename
    /// stays on one filesystem). `finish` renames it over `target` only when `replacement` names
    /// the same file that is still there (the user confirmed replacing it); otherwise it claims a
    /// free name. Dropping it unfinished deletes it.
    pub fn create_at(target: &Path, replacement: Option<Replacement>) -> std::io::Result<Self> {
        Self::create_inner(target, replacement, None, false)
    }

    fn create_inner(
        target: &Path,
        replacement: Option<Replacement>,
        bulk_destination: Option<BulkDestination>,
        private_archive: bool,
    ) -> std::io::Result<Self> {
        target
            .file_name()
            .ok_or_else(|| std::io::Error::other("the target has no file name"))?;
        let directory = target_directory(target);
        if let Some(destination) = &bulk_destination {
            destination.check(target)?;
        } else {
            std::fs::create_dir_all(directory)?;
        }
        // tempfile passes both paths straight to Win32. Use the extended form of the
        // directory for staging, so even a long parent path can be published.
        #[cfg(windows)]
        let publish_directory = directory.canonicalize()?;
        #[cfg(windows)]
        let directory = publish_directory.as_path();
        let mut builder = tempfile::Builder::new();
        builder.suffix(PART_SUFFIX);
        // tempfile defaults to 0600; a download gets the usual 0666 minus the user's umask.
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            builder.permissions(std::fs::Permissions::from_mode(if private_archive {
                0o600
            } else {
                0o666
            }));
        }
        #[cfg(not(unix))]
        let _ = private_archive;
        let file = builder.tempfile_in(directory)?;
        if let Some(destination) = &bulk_destination {
            destination.check(target)?;
        }
        Ok(PartFile {
            file,
            target: target.to_path_buf(),
            replacement,
            bulk_destination,
        })
    }

    /// A batch must still target the directory approved by the user.
    pub fn create_bulk(target: &Path, destination: BulkDestination) -> std::io::Result<Self> {
        Self::create_inner(target, None, Some(destination), false)
    }

    // Archive staging may combine many sensitive documents. On Unix create
    // with private mode from the start, not a chmod after opening the file.
    fn create_private_archive(
        target: &Path,
        destination: BulkDestination,
    ) -> std::io::Result<Self> {
        Self::create_inner(target, None, Some(destination), true)
    }

    pub fn write(&mut self, bytes: &[u8]) -> std::io::Result<()> {
        self.file.write_all(bytes)
    }

    /// Returns the path actually written. A target that did not exist at `create_at` is claimed
    /// with create_new, so a download that finished first is never overwritten: this one moves
    /// to the next numbered name.
    ///
    /// When the user confirmed replacing an existing file, `finish` checks that the same file is
    /// still at `target` before renaming over it. There is still a narrow window between that check
    /// and the unconditional rename: another writer replacing `target` in that window would be
    /// overwritten. Closing it would need an atomic conditional-replace primitive.
    pub fn finish(self) -> std::io::Result<PathBuf> {
        self.finish_from(None)
    }

    pub fn finish_from(self, source_url: Option<&str>) -> std::io::Result<PathBuf> {
        self.finish_with_mark(false, |path| mark_internet(path, source_url))
    }

    /// Bulk saves never replace anything, even when another process writes a
    /// chosen name while the download is finishing.
    pub fn finish_bulk_from(self, source_url: Option<&str>) -> std::io::Result<PathBuf> {
        self.finish_with_mark(true, |path| mark_internet(path, source_url))
    }

    fn finish_with_mark(
        self,
        no_clobber: bool,
        mark: impl FnOnce(&Path) -> std::io::Result<()>,
    ) -> std::io::Result<PathBuf> {
        self.finish_with_mark_guarded(no_clobber, mark, None, || Ok(()))
    }

    fn finish_with_mark_guarded(
        mut self,
        no_clobber: bool,
        mark: impl FnOnce(&Path) -> std::io::Result<()>,
        max_names: Option<usize>,
        mut check: impl FnMut() -> std::io::Result<()>,
    ) -> std::io::Result<PathBuf> {
        check()?;
        if let Some(destination) = &self.bulk_destination {
            destination.check(&self.target)?;
        }
        self.file.flush()?;
        if let Err(error) = mark(self.file.path()) {
            crate::diagnostics::record(&format!(
                "download: could not mark internet origin: {error}"
            ));
        }
        #[cfg(windows)]
        let extended_target = {
            let directory = target_directory(&self.target).canonicalize()?;
            // The original folder may have changed during the download. Do not
            // publish to the old folder and then report the new folder as Saved.
            if self.file.path().parent() != Some(directory.as_path()) {
                return Err(std::io::Error::other("the download folder changed"));
            }
            directory.join(self.target.file_name().unwrap())
        };
        #[cfg(windows)]
        let target = extended_target.as_path();
        #[cfg(not(windows))]
        let target = self.target.as_path();
        if !no_clobber
            && let Some(replacement) = &self.replacement
            && file_identity(target).as_ref() == Some(&replacement.identity)
        {
            // MoveFileEx cannot replace a file while another handle to it is open, so release the
            // Windows confirmation handle immediately before the rename. Unix can keep it open.
            #[cfg(windows)]
            drop(self.replacement.take());
            self.file.persist(target).map_err(|error| error.error)?;
            return Ok(self.target);
        }
        let file_name = target.file_name().unwrap();
        for number in 0usize.. {
            if max_names.is_some_and(|max| number >= max) {
                return Err(std::io::Error::other(
                    "no available archive name within limit",
                ));
            }
            check()?;
            let numbered = numbered_os_name(file_name, number);
            let candidate = target.with_file_name(&numbered);
            if no_clobber {
                if let Some(destination) = &self.bulk_destination {
                    destination.check(&self.target)?;
                }
                // Use the tempfile no-replace primitive instead of creating a
                // placeholder and then doing an unconditional overwrite.
                check()?;
                match self.file.persist_noclobber(&candidate) {
                    Ok(_) => return Ok(self.target.with_file_name(numbered)),
                    Err(error) if error.error.kind() == std::io::ErrorKind::AlreadyExists => {
                        self.file = error.file;
                        continue;
                    }
                    Err(error) => return Err(error.error),
                }
            }
            // Close the claim file before persist: Windows cannot replace an open file.
            match std::fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&candidate)
                .map(drop)
            {
                Ok(()) => {
                    return match self.file.persist(&candidate) {
                        Ok(_) => Ok(self.target.with_file_name(numbered)),
                        Err(error) => {
                            let _ = std::fs::remove_file(&candidate);
                            Err(error.error)
                        }
                    };
                }
                Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {}
                Err(error) => return Err(error),
            }
        }
        unreachable!("the numbering never runs out")
    }
}

pub fn mark_download(path: &Path, source_url: Option<&str>) {
    if let Err(error) = mark_internet(path, source_url) {
        crate::diagnostics::record(format!("download: could not mark internet origin: {error}"));
    }
}

// Mark before publication; metadata follows the rename. Filesystems without security
// metadata support still allow saving, with the marking failure recorded in diagnostics.
fn mark_internet(path: &Path, source_url: Option<&str>) -> std::io::Result<()> {
    #[cfg(windows)]
    {
        let mut ads = path.as_os_str().to_owned();
        ads.push(":Zone.Identifier");
        let mut zone = String::from("[ZoneTransfer]\r\nZoneId=3\r\n");
        if let Some(url) = source_url {
            zone.push_str("HostUrl=");
            zone.extend(
                url.split(['?', '#'])
                    .next()
                    .unwrap_or_default()
                    .chars()
                    .filter(|c| !c.is_control()),
            );
            zone.push_str("\r\n");
        }
        std::fs::write(Path::new(&ads), zone)?;
    }
    #[cfg(target_os = "macos")]
    {
        use std::os::unix::ffi::OsStrExt as _;
        let path = std::ffi::CString::new(path.as_os_str().as_bytes())?;
        let value = format!("0081;{:x};Rusty Teams;", chrono::Utc::now().timestamp());
        let result = unsafe {
            libc::setxattr(
                path.as_ptr(),
                c"com.apple.quarantine".as_ptr(),
                value.as_ptr().cast(),
                value.len(),
                0,
                0,
            )
        };
        if result != 0 {
            return Err(std::io::Error::last_os_error());
        }
    }
    let _ = (path, source_url);
    Ok(())
}

pub fn write_demo_file(
    target: &Path,
    replacement: Option<Replacement>,
) -> std::io::Result<PathBuf> {
    let mut part = PartFile::create_at(target, replacement)?;
    part.write(DEMO_CONTENT)?;
    part.finish()
}

pub fn write_demo_bulk_file(
    target: &Path,
    destination: BulkDestination,
) -> std::io::Result<PathBuf> {
    let mut part = PartFile::create_bulk(target, destination)?;
    part.write(DEMO_CONTENT)?;
    part.finish_bulk_from(None)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(any(target_os = "linux", target_os = "macos"))]
    #[test]
    fn bulk_destination_allows_writable_searchable_non_listable_directory() {
        use std::os::unix::fs::PermissionsExt;
        let root = tempfile::tempdir().unwrap();
        let approved = root.path().join("upload-only");
        std::fs::create_dir(&approved).unwrap();
        std::fs::set_permissions(&approved, std::fs::Permissions::from_mode(0o300)).unwrap();
        let target = approved.join("report.txt");
        let outcome = (|| {
            let destination = BulkDestination::confirm(&approved)
                .ok_or_else(|| std::io::Error::other("could not identify the directory"))?;
            let mut part = PartFile::create_bulk(&target, destination)?;
            part.write(b"synthetic content")?;
            part.finish_bulk_from(None)
        })();
        // Restore listing permission even on an error so the temporary tree can be cleaned.
        std::fs::set_permissions(&approved, std::fs::Permissions::from_mode(0o700)).unwrap();
        assert_eq!(outcome.unwrap(), target);
        assert_eq!(std::fs::read(&target).unwrap(), b"synthetic content");
    }

    #[test]
    fn bulk_destination_refuses_a_replaced_or_missing_directory() {
        let root = tempfile::tempdir().unwrap();
        let approved = root.path().join("approved");
        std::fs::create_dir(&approved).unwrap();
        let target = approved.join("report.txt");
        let destination = BulkDestination::confirm(&approved).unwrap();
        assert!(destination.matches(&target));
        std::fs::rename(&approved, root.path().join("old")).unwrap();
        assert!(!destination.matches(&target));
        assert!(PartFile::create_bulk(&target, destination.clone()).is_err());
        assert!(!approved.exists());
        std::fs::create_dir(&approved).unwrap();
        assert!(!destination.matches(&target));
        assert!(PartFile::create_bulk(&target, destination).is_err());
        assert!(std::fs::read_dir(&approved).unwrap().next().is_none());
    }

    #[cfg(unix)]
    #[test]
    fn bulk_destination_refuses_publication_after_staging_in_a_moved_directory() {
        let root = tempfile::tempdir().unwrap();
        let approved = root.path().join("approved");
        let moved = root.path().join("moved");
        std::fs::create_dir(&approved).unwrap();
        let target = approved.join("report.txt");
        let mut part =
            PartFile::create_bulk(&target, BulkDestination::confirm(&approved).unwrap()).unwrap();
        part.write(b"synthetic content").unwrap();
        std::fs::rename(&approved, &moved).unwrap();
        std::fs::create_dir(&approved).unwrap();
        assert!(part.finish_bulk_from(None).is_err());
        assert!(std::fs::read_dir(&approved).unwrap().next().is_none());
        assert!(!moved.join("report.txt").exists());
        // NamedTempFile's path-based cleanup cannot find a partial moved with its parent.
        // Do not mistake an orphaned partial in the original directory for a completed save.
        for entry in std::fs::read_dir(&moved).unwrap() {
            assert!(
                entry
                    .unwrap()
                    .path()
                    .extension()
                    .is_some_and(|ext| ext == "part")
            );
        }
    }

    #[test]
    fn unsupported_internet_metadata_does_not_discard_a_download() {
        let directory = tempfile::tempdir().unwrap();
        let target = directory.path().join("download.txt");
        let mut part = PartFile::create_at(&target, None).unwrap();
        part.write(b"download").unwrap();
        let path = part
            .finish_with_mark(false, |_| {
                Err(std::io::Error::new(
                    std::io::ErrorKind::Unsupported,
                    "metadata unsupported",
                ))
            })
            .unwrap();
        assert_eq!(path, target);
        assert_eq!(std::fs::read(path).unwrap(), b"download");
    }

    #[cfg(any(windows, target_os = "macos"))]
    #[test]
    fn finished_download_retains_its_internet_mark() {
        let directory = tempfile::tempdir().unwrap();
        let mut part = PartFile::create_at(&directory.path().join("download.txt"), None).unwrap();
        part.write(b"download").unwrap();
        let path = part
            .finish_from(Some("https://files.example/download?secret=token#fragment"))
            .unwrap();
        #[cfg(windows)]
        {
            let mut ads = path.as_os_str().to_owned();
            ads.push(":Zone.Identifier");
            let zone = std::fs::read_to_string(Path::new(&ads)).unwrap();
            assert!(zone.contains("ZoneId=3\r\n"));
            assert!(zone.contains("HostUrl=https://files.example/download\r\n"));
            assert!(!zone.contains("secret"));
            assert!(!zone.contains("fragment"));
        }
        #[cfg(target_os = "macos")]
        {
            use std::os::unix::ffi::OsStrExt as _;
            let path = std::ffi::CString::new(path.as_os_str().as_bytes()).unwrap();
            let mut value = [0u8; 256];
            let size = unsafe {
                libc::getxattr(
                    path.as_ptr(),
                    c"com.apple.quarantine".as_ptr(),
                    value.as_mut_ptr().cast(),
                    value.len(),
                    0,
                    0,
                )
            };
            assert!(size > 0);
            assert!(value[..size as usize].starts_with(b"0081;"));
        }
    }

    #[test]
    fn numbering_goes_before_the_extension_in_brackets() {
        assert_eq!(numbered_name("plan.pdf", 0), "plan.pdf");
        assert_eq!(numbered_name("plan.pdf", 1), "plan (1).pdf");
        assert_eq!(numbered_name("plan.pdf", 12), "plan (12).pdf");
        assert_eq!(numbered_name("a.tar.gz", 2), "a.tar (2).gz");
        assert_eq!(numbered_name("README", 3), "README (3)");
        assert_eq!(numbered_name(".env", 1), ".env (1)");
    }

    #[test]
    fn the_proposed_name_skips_names_that_exist() {
        let directory = tempfile::tempdir().unwrap();
        assert_eq!(free_name(directory.path(), "plan.pdf"), "plan.pdf");
        std::fs::write(directory.path().join("plan.pdf"), b"").unwrap();
        assert_eq!(free_name(directory.path(), "plan.pdf"), "plan (1).pdf");
        std::fs::write(directory.path().join("plan (1).pdf"), b"").unwrap();
        assert_eq!(free_name(directory.path(), "plan.pdf"), "plan (2).pdf");
        assert_eq!(free_name(directory.path(), "../x.pdf"), "_._x.pdf");
    }

    #[test]
    fn numbered_names_fit_within_255_units() {
        let long = format!("{}.pdf", "x".repeat(400));
        for number in [0, 1, 123] {
            let name = numbered_name(&long, number);
            assert!(name.len() <= 255, "{}", name.len());
            assert!(name.ends_with(".pdf"));
        }
        assert!(numbered_name(&long, 12).ends_with(" (12).pdf"));
        let wide_stem = "\u{e4}".repeat(200);
        let wide = format!("{wide_stem}.txt");
        let name = numbered_name(&wide, 1);
        #[cfg(not(windows))]
        assert!(name.len() <= 255);
        #[cfg(windows)]
        assert_eq!(name, format!("{wide_stem} (1).txt"));
        assert!(name.ends_with(" (1).txt"));
        let huge_extension = format!("a.{}", "e".repeat(400));
        assert!(numbered_name(&huge_extension, 0).len() <= 255);
    }

    #[test]
    fn trailing_spaces_and_dots_go_together() {
        assert_eq!(safe_file_name("report ."), "report");
        assert_eq!(safe_file_name("report. . "), "report");
        assert_eq!(safe_file_name("  a.txt"), "a.txt");
    }

    #[test]
    fn windows_reserved_names_get_a_prefix() {
        assert_eq!(safe_file_name("CON"), "_CON");
        assert_eq!(safe_file_name("nul.txt"), "_nul.txt");
        assert_eq!(safe_file_name("Com1.tar.gz"), "_Com1.tar.gz");
        assert_eq!(safe_file_name("lpt9"), "_lpt9");
        assert_eq!(safe_file_name("COM0"), "COM0");
        assert_eq!(safe_file_name("console.txt"), "console.txt");
    }

    #[test]
    fn direction_overrides_and_format_characters_are_removed() {
        assert_eq!(safe_file_name("a\u{202e}fdp.exe"), "afdp.exe");
        assert_eq!(safe_file_name("\u{2066}b\u{2069}.txt\u{200f}"), "b.txt");
        assert_eq!(safe_file_name("\u{feff}c.txt"), "c.txt");
    }

    #[test]
    fn file_names_lose_path_parts_and_reserved_characters() {
        assert_eq!(safe_file_name("../a/b.pdf"), "_._a_b.pdf");
        assert_eq!(safe_file_name("q: 1?.txt"), "q_ 1_.txt");
        assert_eq!(safe_file_name("  "), "file");
        assert_eq!(safe_file_name("..."), "file");
        assert_eq!(safe_file_name(".zshenv"), "_zshenv");
        assert_eq!(safe_file_name("\u{200b} .zshenv"), "_zshenv");
    }

    #[test]
    fn downloads_directory_falls_back_to_a_folder_in_home_then_temp() {
        let download = Some(PathBuf::from("/dl"));
        let home = Some(PathBuf::from("/home/me"));
        assert_eq!(
            pick_downloads_directory(download.clone(), home.clone()),
            PathBuf::from("/dl")
        );
        assert_eq!(
            pick_downloads_directory(None, home),
            PathBuf::from("/home/me/Downloads")
        );
        assert_eq!(pick_downloads_directory(None, None), std::env::temp_dir());
    }

    #[test]
    fn click_starts_reveals_or_waits_by_state() {
        let path = PathBuf::from("/d/a.pdf");
        assert_eq!(click_action(None), ClickAction::Start);
        assert_eq!(
            click_action(Some(&DownloadState::Failed("x".into()))),
            ClickAction::Start
        );
        assert_eq!(
            click_action(Some(&DownloadState::Saving(5))),
            ClickAction::Ignore
        );
        assert_eq!(
            click_action(Some(&DownloadState::Saved(path.clone()))),
            ClickAction::Reveal(path)
        );
    }

    fn key(message: &str, url: &str) -> DownloadKey {
        DownloadKey::new("chat", message, url)
    }

    #[test]
    fn states_move_from_saving_to_saved_or_failed() {
        let mut downloads = Downloads::default();
        let key = key("m1", "u");
        assert!(downloads.begin(&key, "a.pdf", "Chat"));
        assert!(!downloads.begin(&key, "a.pdf", "Chat"));
        downloads.set_progress(&key, 42);
        assert_eq!(downloads.state(&key), Some(&DownloadState::Saving(42)));
        downloads.finish(&key, Err("offline".into()));
        assert_eq!(
            downloads.state(&key),
            Some(&DownloadState::Failed("offline".into()))
        );
        assert!(downloads.begin(&key, "a.pdf", "Chat"));
        assert_eq!(downloads.state(&key), Some(&DownloadState::Saving(0)));
        downloads.finish(&key, Ok(PathBuf::from("/d/a.pdf")));
        assert_eq!(
            downloads.state(&key),
            Some(&DownloadState::Saved(PathBuf::from("/d/a.pdf")))
        );
    }

    #[test]
    fn late_progress_and_results_do_not_change_settled_states() {
        let mut downloads = Downloads::default();
        let key = key("m1", "u");
        downloads.set_progress(&key, 10);
        downloads.finish(&key, Ok(PathBuf::from("/x")));
        assert_eq!(downloads.state(&key), None);
        downloads.begin(&key, "a.pdf", "Chat");
        downloads.finish(&key, Ok(PathBuf::from("/d/a.pdf")));
        downloads.set_progress(&key, 50);
        assert!(matches!(
            downloads.state(&key),
            Some(DownloadState::Saved(_))
        ));
        let failed = self::key("m2", "u");
        downloads.begin(&failed, "b.pdf", "Chat");
        downloads.finish(&failed, Err("offline".into()));
        downloads.set_progress(&failed, 50);
        downloads.finish(&failed, Ok(PathBuf::from("/d/b.pdf")));
        assert_eq!(
            downloads.state(&failed),
            Some(&DownloadState::Failed("offline".into()))
        );
    }

    #[test]
    fn states_are_kept_per_conversation_message_and_url() {
        let mut downloads = Downloads::default();
        downloads.begin(&DownloadKey::new("chat", "m1", "u2"), "a.pdf", "Chat");
        downloads.begin(&DownloadKey::new("chat", "m2", "u1"), "b.pdf", "Chat");
        downloads.begin(&DownloadKey::new("other", "m1", "u1"), "c.pdf", "Other");
        let states = downloads.states_for("chat", "m1", &["u1", "u2"]);
        assert_eq!(states, vec![None, Some(DownloadState::Saving(0))]);
    }

    #[test]
    fn entries_keep_the_name_and_source_in_start_order() {
        let mut downloads = Downloads::default();
        let first = DownloadKey::new("chat", "m1", "u1");
        let second = DownloadKey::new("chat", "m2", "u2");
        downloads.begin(&first, "report.pdf", "Design");
        downloads.begin(&second, "notes.txt", "Weekly sync");
        let entries = downloads.entries();
        assert_eq!(entries.len(), 2);
        assert_eq!(
            (entries[0].name.as_str(), entries[0].source.as_str()),
            ("report.pdf", "Design")
        );
        assert_eq!(
            (entries[1].name.as_str(), entries[1].source.as_str()),
            ("notes.txt", "Weekly sync")
        );
        downloads.finish(&first, Ok(PathBuf::from("/d/report.pdf")));
        assert_eq!(
            downloads.entry(&first).map(|entry| &entry.state),
            Some(&DownloadState::Saved(PathBuf::from("/d/report.pdf")))
        );
    }

    #[test]
    fn retrying_moves_the_entry_to_the_end() {
        let mut downloads = Downloads::default();
        let first = DownloadKey::new("chat", "m1", "u1");
        let second = DownloadKey::new("chat", "m2", "u2");
        downloads.begin(&first, "report.pdf", "Design");
        downloads.begin(&second, "notes.txt", "Weekly sync");
        downloads.finish(&first, Err("offline".into()));
        assert!(downloads.begin(&first, "report.pdf", "Design"));
        let names: Vec<&str> = downloads
            .entries()
            .iter()
            .map(|entry| entry.name.as_str())
            .collect();
        assert_eq!(names, ["notes.txt", "report.pdf"]);
        assert_eq!(downloads.state(&first), Some(&DownloadState::Saving(0)));
    }

    #[test]
    fn finishing_uses_the_saved_file_name() {
        let mut downloads = Downloads::default();
        let key = DownloadKey::new("chat", "m1", "u1");
        downloads.begin(&key, "report.pdf", "Design");
        downloads.finish(&key, Ok(PathBuf::from("/d/report (1).pdf")));
        assert_eq!(
            downloads.entry(&key).map(|entry| entry.name.as_str()),
            Some("report (1).pdf")
        );
    }

    #[test]
    fn only_saved_entries_are_restored_after_a_restart() {
        let mut downloads = Downloads::default();
        let saved = DownloadKey::new("chat", "m1", "u1");
        let failed = DownloadKey::new("chat", "m2", "u2");
        downloads.begin(&saved, "a.pdf", "Design");
        downloads.finish(&saved, Ok(PathBuf::from("/d/a.pdf")));
        downloads.begin(&failed, "b.pdf", "Design");
        downloads.finish(&failed, Err("offline".into()));
        let saved_entries = downloads.saved_entries();
        assert_eq!(saved_entries.len(), 1);
        assert_eq!(saved_entries[0].key, saved);
        let mut restored = Downloads::default();
        restored.restore_saved(saved_entries);
        assert_eq!(
            restored.state(&saved),
            Some(&DownloadState::Saved(PathBuf::from("/d/a.pdf")))
        );
        assert_eq!(restored.state(&failed), None);
    }

    #[test]
    fn a_missing_saved_file_falls_back_to_an_existing_folder() {
        let directory = tempfile::tempdir().unwrap();
        let gone = directory.path().join("gone.pdf");
        assert_eq!(saved_folder(&gone), directory.path());
        assert_eq!(
            saved_folder(Path::new("/nonexistent-folder/gone.pdf")),
            downloads_directory()
        );
    }

    #[test]
    fn button_follows_the_state() {
        let idle = button_look(None);
        assert_eq!(
            (idle.symbol, idle.tooltip.as_str()),
            ("download", "Download")
        );
        assert!(idle.clickable);
        let saving = button_look(Some(&DownloadState::Saving(42)));
        assert_eq!(saving.percent, Some(42));
        assert!(!saving.clickable);
        let saved = button_look(Some(&DownloadState::Saved(PathBuf::from("/a"))));
        assert_eq!(
            (saved.symbol, saved.tooltip.as_str()),
            ("folder_open", "Show in folder: /a")
        );
        let failed = button_look(Some(&DownloadState::Failed("HTTP 404".into())));
        assert_eq!(failed.symbol, "refresh");
        assert_eq!(failed.tooltip, "Save failed: HTTP 404. Click to retry");
        assert_eq!(percent_label(42), "42 %");
    }

    #[test]
    fn progress_bar_only_while_saving() {
        assert_eq!(
            progress_fraction(Some(&DownloadState::Saving(50))),
            Some(0.5)
        );
        assert_eq!(progress_fraction(None), None);
        assert_eq!(
            progress_fraction(Some(&DownloadState::Saved(PathBuf::new()))),
            None
        );
    }

    #[test]
    fn missing_file_falls_back_to_the_folder() {
        let path = Path::new("/d/a.pdf");
        assert_eq!(
            reveal_target(path, true, PathBuf::from("/d")),
            RevealTarget::File(path.to_path_buf())
        );
        assert_eq!(
            reveal_target(path, false, PathBuf::from("/d")),
            RevealTarget::Folder(PathBuf::from("/d"))
        );
    }

    #[test]
    fn asking_where_to_save_is_off_until_turned_on() {
        let store = store::Store::open_in_memory().unwrap();
        assert!(!load_ask_where(&store));
        save_ask_where(&store, true);
        assert!(load_ask_where(&store));
        save_ask_where(&store, false);
        assert!(!load_ask_where(&store));
    }

    #[cfg(not(windows))]
    #[test]
    fn home_shows_as_a_tilde() {
        let home = Some(Path::new("/home/me"));
        assert_eq!(
            display_path(Path::new("/home/me/Downloads/a.pdf"), home),
            "~/Downloads/a.pdf"
        );
        assert_eq!(display_path(Path::new("/srv/a.pdf"), home), "/srv/a.pdf");
        assert_eq!(display_path(Path::new("/srv/a.pdf"), None), "/srv/a.pdf");
    }

    #[test]
    fn explorer_gets_the_path_quoted_after_select() {
        assert_eq!(
            explorer_select_argument(Path::new("C:\\Users\\me\\Downloads\\a b.pdf")),
            "/select,\"C:\\Users\\me\\Downloads\\a b.pdf\""
        );
    }

    #[test]
    fn bulk_selection_skips_saved_and_running_downloads() {
        assert!(bulk_download_should_start(None));
        assert!(bulk_download_should_start(Some(&DownloadState::Failed(
            "offline".into()
        ))));
        assert!(!bulk_download_should_start(Some(&DownloadState::Saving(0))));
        assert!(!bulk_download_should_start(Some(&DownloadState::Saved(
            PathBuf::from("existing.txt")
        ))));
    }

    #[test]
    fn bulk_publication_preserves_preexisting_and_concurrent_targets() {
        let directory = tempfile::tempdir().unwrap();
        let target = directory.path().join("report.txt");
        let mut first = PartFile::create_at(&target, None).unwrap();
        let mut second = PartFile::create_at(&target, None).unwrap();
        first.write(b"one").unwrap();
        second.write(b"two").unwrap();
        std::fs::write(&target, b"existing").unwrap();
        let first_path = first.finish_bulk_from(None).unwrap();
        let second_path = second.finish_bulk_from(None).unwrap();
        assert_eq!(first_path, directory.path().join("report (1).txt"));
        assert_eq!(second_path, directory.path().join("report (2).txt"));
        assert_eq!(std::fs::read(&target).unwrap(), b"existing");
        assert_eq!(std::fs::read(first_path).unwrap(), b"one");
        assert_eq!(std::fs::read(second_path).unwrap(), b"two");
        assert_eq!(part_files(directory.path()), 0);
    }

    #[test]
    fn bulk_targets_are_distinct_safe_and_never_choose_existing_names() {
        let directory = tempfile::tempdir().unwrap();
        std::fs::write(directory.path().join("Report.pdf"), b"original").unwrap();
        let paths = bulk_targets(
            directory.path(),
            [
                "Report.pdf",
                "Report.pdf",
                "report (1).pdf",
                "../bad.txt",
                "CON",
            ],
        );
        assert_eq!(paths[0], directory.path().join("Report (1).pdf"));
        assert_eq!(paths[1], directory.path().join("Report (2).pdf"));
        for path in &paths {
            assert_eq!(path.parent(), Some(directory.path()));
        }
        assert_eq!(
            paths
                .iter()
                .map(|path| path.file_name().unwrap().to_string_lossy().to_lowercase())
                .collect::<std::collections::HashSet<_>>()
                .len(),
            paths.len()
        );
        assert_eq!(paths[4], directory.path().join("_CON"));
        assert_eq!(
            std::fs::read(directory.path().join("Report.pdf")).unwrap(),
            b"original"
        );
        assert_eq!(std::fs::read_dir(directory.path()).unwrap().count(), 1);
    }

    #[test]
    fn part_file_is_renamed_on_finish() {
        let directory = tempfile::tempdir().unwrap();
        let target = directory.path().join("a.txt");
        let mut part = PartFile::create_at(&target, None).unwrap();
        part.write(b"hi").unwrap();
        assert_eq!(part_files(directory.path()), 1);
        assert_eq!(part.finish().unwrap(), target);
        assert_eq!(std::fs::read(&target).unwrap(), b"hi");
        assert_eq!(part_files(directory.path()), 0);
    }

    #[test]
    fn a_full_length_name_survives_staging_and_a_collision() {
        let directory = tempfile::tempdir().unwrap();
        let name = format!("{}.pdf", "x".repeat(251));
        let target = directory.path().join(&name);
        assert_eq!(free_name(directory.path(), &name), name);
        let mut first = PartFile::create_at(&target, None).unwrap();
        let mut second = PartFile::create_at(&target, None).unwrap();
        first.write(b"first").unwrap();
        second.write(b"second").unwrap();
        assert_eq!(first.finish().unwrap(), target);
        let numbered = directory
            .path()
            .join(format!("{} (1).pdf", "x".repeat(247)));
        assert_eq!(second.finish().unwrap(), numbered);
        assert_eq!(std::fs::read(target).unwrap(), b"first");
        assert_eq!(std::fs::read(numbered).unwrap(), b"second");
        assert_eq!(part_files(directory.path()), 0);
    }

    #[cfg(windows)]
    #[test]
    fn save_as_uses_the_selected_windows_name_even_over_255_utf8_bytes() {
        let directory = tempfile::tempdir().unwrap();
        let target = directory.path().join(format!("{}.pdf", "é".repeat(130)));
        let part = PartFile::create_at(&target, None).unwrap();
        assert_eq!(part.finish().unwrap(), target);
    }

    #[cfg(windows)]
    #[test]
    fn save_as_replaces_and_reports_the_selected_path_in_a_long_windows_directory() {
        use std::os::windows::ffi::OsStrExt as _;

        let directory = tempfile::tempdir().unwrap();
        let base_length = directory.path().as_os_str().encode_wide().count();
        // Put both the staging file and destination over MAX_PATH.
        let nested = directory
            .path()
            .join("a".repeat(248usize.saturating_sub(base_length)));
        let target = nested.join("the selected report.pdf");
        assert!(target.as_os_str().encode_wide().count() > 260);
        std::fs::create_dir_all(&nested).unwrap();
        std::fs::write(&target, b"old").unwrap();

        let replacement = Replacement::confirm(&target).unwrap();
        let mut part = PartFile::create_at(&target, Some(replacement)).unwrap();
        assert!(matches!(
            part.file.path().components().next(),
            Some(std::path::Component::Prefix(prefix)) if prefix.kind().is_verbatim()
        ));
        part.write(b"new").unwrap();

        assert_eq!(part.finish().unwrap(), target);
        assert_eq!(std::fs::read(target).unwrap(), b"new");
        assert_eq!(part_files(&nested), 0);
    }

    #[cfg(windows)]
    #[test]
    fn numbered_windows_names_keep_valid_unicode_stems() {
        let directory = tempfile::tempdir().unwrap();
        let stem = "é".repeat(124);
        let name = format!("{stem}.pdf");
        let numbered = format!("{stem} (1).pdf");
        std::fs::write(directory.path().join(&name), b"existing").unwrap();
        assert_eq!(free_name(directory.path(), &name), numbered);
        assert_eq!(numbered_os_name(OsStr::new(&name), 1), numbered.as_str());
    }

    #[cfg(windows)]
    #[test]
    fn windows_numbering_does_not_split_a_surrogate_pair() {
        let name = format!("{}{}.pdf", "x".repeat(246), '😀');
        let expected = format!("{} (1).pdf", "x".repeat(246));
        assert_eq!(numbered_name(&name, 1), expected);
        assert_eq!(numbered_os_name(OsStr::new(&name), 1), expected.as_str());
    }

    #[test]
    fn a_missing_download_folder_is_created() {
        let directory = tempfile::tempdir().unwrap();
        let target = directory.path().join("Downloads").join("a.txt");
        let mut part = PartFile::create_at(&target, None).unwrap();
        part.write(b"hi").unwrap();
        assert_eq!(part.finish().unwrap(), target);
    }

    fn part_files(directory: &Path) -> usize {
        std::fs::read_dir(directory)
            .unwrap()
            .filter(|entry| {
                entry
                    .as_ref()
                    .unwrap()
                    .path()
                    .extension()
                    .is_some_and(|e| e == "part")
            })
            .count()
    }

    #[test]
    fn downloads_to_one_target_do_not_share_or_touch_part_files() {
        let directory = tempfile::tempdir().unwrap();
        let target = directory.path().join("a.txt");
        let theirs = directory.path().join("a.txt.part");
        std::fs::write(&theirs, b"mine").unwrap();
        let mut first = PartFile::create_at(&target, None).unwrap();
        let mut second = PartFile::create_at(&target, None).unwrap();
        first.write(b"first").unwrap();
        second.write(b"second").unwrap();
        let first_path = first.finish().unwrap();
        let second_path = second.finish().unwrap();
        let numbered = directory.path().join("a (1).txt");
        assert_eq!(first_path, target);
        assert_eq!(second_path, numbered);
        assert_eq!(std::fs::read(&target).unwrap(), b"first");
        assert_eq!(std::fs::read(&numbered).unwrap(), b"second");
        assert_eq!(std::fs::read(&theirs).unwrap(), b"mine");
        assert_eq!(std::fs::read_dir(directory.path()).unwrap().count(), 3);
    }

    #[test]
    fn dropping_unfinished_removes_the_part_and_keeps_an_existing_target() {
        let directory = tempfile::tempdir().unwrap();
        let target = directory.path().join("a.txt");
        std::fs::write(&target, b"old").unwrap();
        let mut part = PartFile::create_at(&target, None).unwrap();
        part.write(b"hi").unwrap();
        drop(part);
        assert_eq!(std::fs::read_dir(directory.path()).unwrap().count(), 1);
        assert_eq!(std::fs::read(&target).unwrap(), b"old");
    }

    #[test]
    fn a_failed_download_claims_no_name() {
        let directory = tempfile::tempdir().unwrap();
        let mut part = PartFile::create_at(&directory.path().join("a.txt"), None).unwrap();
        part.write(b"hi").unwrap();
        drop(part);
        assert_eq!(std::fs::read_dir(directory.path()).unwrap().count(), 0);
    }

    #[test]
    fn replacement_confirmation_rejects_non_regular_targets() {
        let directory = tempfile::tempdir().unwrap();
        let folder = directory.path().join("folder");
        std::fs::create_dir(&folder).unwrap();
        assert!(Replacement::confirm(&folder).is_none());
    }

    #[test]
    fn finishing_replaces_the_file_the_user_chose() {
        let directory = tempfile::tempdir().unwrap();
        let target = directory.path().join("a.txt");
        std::fs::write(&target, b"old").unwrap();
        let replacement = Replacement::confirm(&target).unwrap();
        let mut part = PartFile::create_at(&target, Some(replacement)).unwrap();
        part.write(b"new").unwrap();
        assert_eq!(part.finish().unwrap(), target);
        assert_eq!(std::fs::read(&target).unwrap(), b"new");
        assert_eq!(std::fs::read_dir(directory.path()).unwrap().count(), 1);
    }

    #[test]
    fn unconfirmed_existing_target_is_not_overwritten() {
        let directory = tempfile::tempdir().unwrap();
        let target = directory.path().join("a.txt");
        std::fs::write(&target, b"old").unwrap();
        let mut part = PartFile::create_at(&target, None).unwrap();
        part.write(b"new").unwrap();
        assert_eq!(part.finish().unwrap(), directory.path().join("a (1).txt"));
        assert_eq!(std::fs::read(&target).unwrap(), b"old");
        assert_eq!(
            std::fs::read(directory.path().join("a (1).txt")).unwrap(),
            b"new"
        );
    }

    #[test]
    fn confirmed_replacement_does_not_overwrite_a_new_target() {
        let directory = tempfile::tempdir().unwrap();
        let target = directory.path().join("a.txt");
        std::fs::write(&target, b"old").unwrap();
        let replacement = Replacement::confirm(&target).unwrap();
        let mut part = PartFile::create_at(&target, Some(replacement)).unwrap();
        std::fs::remove_file(&target).unwrap();
        std::fs::write(&target, b"successor").unwrap();
        part.write(b"new").unwrap();
        assert_eq!(part.finish().unwrap(), directory.path().join("a (1).txt"));
        assert_eq!(std::fs::read(&target).unwrap(), b"successor");
        assert_eq!(
            std::fs::read(directory.path().join("a (1).txt")).unwrap(),
            b"new"
        );
    }

    #[test]
    fn replacement_confirmation_requires_target_at_confirmation() {
        let directory = tempfile::tempdir().unwrap();
        let target = directory.path().join("a.txt");
        let replacement = Replacement::confirm(&target);
        assert!(replacement.is_none());
        let mut part = PartFile::create_at(&target, replacement).unwrap();
        std::fs::write(&target, b"successor").unwrap();
        part.write(b"new").unwrap();
        assert_eq!(part.finish().unwrap(), directory.path().join("a (1).txt"));
        assert_eq!(std::fs::read(&target).unwrap(), b"successor");
        assert_eq!(
            std::fs::read(directory.path().join("a (1).txt")).unwrap(),
            b"new"
        );
    }

    #[test]
    fn confirmed_replacement_survives_target_growth() {
        let directory = tempfile::tempdir().unwrap();
        let target = directory.path().join("a.txt");
        std::fs::write(&target, b"old").unwrap();
        let replacement = Replacement::confirm(&target).unwrap();
        std::fs::OpenOptions::new()
            .append(true)
            .open(&target)
            .unwrap()
            .write_all(b" more")
            .unwrap();
        let mut part = PartFile::create_at(&target, Some(replacement)).unwrap();
        part.write(b"new").unwrap();
        assert_eq!(part.finish().unwrap(), target);
        assert_eq!(std::fs::read(&target).unwrap(), b"new");
    }

    #[test]
    fn history_keeps_active_downloads_and_the_newest_finished_entries() {
        let mut downloads = Downloads::default();
        for index in 0..MAX_HISTORY_ENTRIES + 3 {
            let key = DownloadKey::new("chat", &format!("m{index}"), "url");
            assert!(downloads.begin(&key, "file", "source"));
            downloads.finish(&key, Ok(PathBuf::from(format!("/tmp/f{index}"))));
        }
        let active = DownloadKey::new("chat", "active", "url");
        assert!(downloads.begin(&active, "active", "source"));
        assert_eq!(downloads.entries().len(), MAX_HISTORY_ENTRIES + 1);
        assert!(downloads.entry(&active).is_some());
        assert!(
            downloads
                .entry(&DownloadKey::new("chat", "m0", "url"))
                .is_none()
        );
        assert!(
            downloads
                .entry(&DownloadKey::new(
                    "chat",
                    &format!("m{}", MAX_HISTORY_ENTRIES + 2),
                    "url"
                ))
                .is_some()
        );
    }

    #[cfg(unix)]
    #[test]
    fn non_utf8_saved_paths_do_not_break_history_serialization() {
        use std::ffi::OsString;
        use std::os::unix::ffi::OsStringExt;
        let entry = DownloadEntry {
            key: DownloadKey::new("chat", "m1", "url"),
            name: "a.txt".to_owned(),
            source: "Design".to_owned(),
            state: DownloadState::Saved(PathBuf::from(OsString::from_vec(vec![
                b'/', b't', b'm', b'p', b'/', 0xff,
            ]))),
        };
        let original = entry.key.clone();
        let expected = match &entry.state {
            DownloadState::Saved(path) => path.as_os_str().as_encoded_bytes().to_vec(),
            _ => unreachable!(),
        };
        let json = serde_json::to_string(&[entry]).unwrap();
        let restored: Vec<DownloadEntry> = serde_json::from_str(&json).unwrap();
        assert_eq!(restored[0].key, original);
        let DownloadState::Saved(path) = &restored[0].state else {
            panic!("expected saved entry");
        };
        assert_eq!(path.as_os_str().as_encoded_bytes(), expected);
    }

    #[cfg(unix)]
    #[test]
    fn numbered_fallback_keeps_non_utf8_basename_bytes() {
        use std::os::unix::ffi::{OsStrExt, OsStringExt};
        let name = OsString::from_vec(vec![b'a', 0xff, b'.', b't', b'x', b't']);
        assert_eq!(
            numbered_os_name(&name, 0).as_bytes(),
            &[b'a', 0xff, b'.', b't', b'x', b't']
        );
        assert_eq!(
            numbered_os_name(&name, 1).as_bytes(),
            &[b'a', 0xff, b' ', b'(', b'1', b')', b'.', b't', b'x', b't']
        );
    }

    #[cfg(windows)]
    #[test]
    fn windows_non_unicode_saved_paths_round_trip_through_history() {
        use std::ffi::OsString;
        use std::os::windows::ffi::{OsStrExt, OsStringExt};
        let wide = vec![0x61, 0xd800, 0x62];
        let entry = DownloadEntry {
            key: DownloadKey::new("chat", "m1", "url"),
            name: "a.txt".to_owned(),
            source: "Design".to_owned(),
            state: DownloadState::Saved(PathBuf::from(OsString::from_wide(&wide))),
        };
        let original = entry.key.clone();
        let json = serde_json::to_string(&[entry]).unwrap();
        let restored: Vec<DownloadEntry> = serde_json::from_str(&json).unwrap();
        assert_eq!(restored[0].key, original);
        let DownloadState::Saved(path) = &restored[0].state else {
            panic!("expected saved entry");
        };
        assert_eq!(path.as_os_str().encode_wide().collect::<Vec<_>>(), wide);
    }

    #[cfg(windows)]
    #[test]
    fn legacy_utf8_bytes_in_history_still_deserialize_on_windows() {
        let json = r#"[{"key":{"conversation_id":"chat","message_key":"m1","open_url":"url"},"name":"a.txt","source":"Design","state":{"Saved":[67,58,92,97,46,116,120,116]}}]"#;
        let restored: Vec<DownloadEntry> = serde_json::from_str(json).unwrap();
        assert_eq!(
            restored[0].state,
            DownloadState::Saved(PathBuf::from("C:\\a.txt"))
        );
    }
}
