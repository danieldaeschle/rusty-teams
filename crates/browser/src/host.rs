//! Inside a Flatpak the host's browsers are neither visible nor startable from the sandbox, so
//! lookups and processes go to the host through `flatpak-spawn --host`. The debug port and the
//! profile under `~/.var/app` are the same on both sides.

use std::collections::HashSet;
use std::ffi::{OsStr, OsString};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::OnceLock;

const FLATPAK_INFO: &str = "/.flatpak-info";
const LIST_DIRECTORIES: &str = r#"for directory in "$@"; do for entry in "$directory"/*; do [ -f "$entry" ] && printf '%s\n' "$entry"; done; done"#;

pub(crate) fn in_flatpak() -> bool {
    static IN_FLATPAK: OnceLock<bool> = OnceLock::new();
    *IN_FLATPAK.get_or_init(|| Path::new(FLATPAK_INFO).exists())
}

/// `program` on the host: wrapped in `flatpak-spawn --host` inside a Flatpak.
pub(crate) fn command(program: impl AsRef<OsStr>) -> Command {
    if in_flatpak() {
        let mut command = Command::new("flatpak-spawn");
        command.arg("--host").arg(program);
        command
    } else {
        Command::new(program)
    }
}

/// The host's `$XDG_DATA_HOME`. Inside a Flatpak that variable names the app's own
/// `~/.var/app/<app ID>/data`; Flatpak passes the host's value as `HOST_XDG_DATA_HOME` when it
/// is set, else the host uses the default `~/.local/share`.
pub(crate) fn data_dir() -> Option<PathBuf> {
    let base = directories::BaseDirs::new()?;
    if !in_flatpak() {
        return Some(base.data_dir().to_path_buf());
    }
    Some(
        std::env::var_os("HOST_XDG_DATA_HOME")
            .filter(|value| Path::new(value).is_absolute())
            .map_or_else(|| base.home_dir().join(".local/share"), PathBuf::from),
    )
}

/// [`command`] for a browser on the debugging pipe: inside a Flatpak, `flatpak-spawn` passes the
/// pipe's descriptors 3 and 4 on to the host process under the same numbers, and with
/// `--watch-bus` ends that process when the app's bus connection goes, so no host browser
/// outlives the app.
pub(crate) fn command_with_pipe_fds(program: impl AsRef<OsStr>) -> Command {
    if in_flatpak() {
        let mut command = Command::new("flatpak-spawn");
        command
            .arg("--host")
            .arg("--watch-bus")
            .arg("--forward-fd=3")
            .arg("--forward-fd=4")
            .arg(program);
        command
    } else {
        Command::new(program)
    }
}

/// The host's `PATH`, read once inside a Flatpak.
pub(crate) fn path_variable() -> OsString {
    if !in_flatpak() {
        return std::env::var_os("PATH").unwrap_or_default();
    }
    static HOST_PATH: OnceLock<OsString> = OnceLock::new();
    HOST_PATH
        .get_or_init(|| {
            command("printenv")
                .arg("PATH")
                .output()
                .map(|output| String::from_utf8_lossy(&output.stdout).trim().into())
                .unwrap_or_default()
        })
        .clone()
}

/// Whether `path` is a file on the host. Files in the host's `PATH` directories are listed in
/// one call, so probing every browser name in every directory stays cheap.
pub(crate) fn is_file(path: &Path) -> bool {
    if !in_flatpak() {
        return path.is_file();
    }
    let (directories, files) = host_path_files();
    if path
        .parent()
        .is_some_and(|parent| directories.contains(parent))
    {
        return files.contains(path);
    }
    command("test")
        .arg("-f")
        .arg(path)
        .status()
        .is_ok_and(|status| status.success())
}

/// Reads a small host file (for example Ubuntu's `/usr/bin/firefox` wrapper). Inside a Flatpak
/// the sandbox cannot see that path, so the read goes through `flatpak-spawn --host`.
pub(crate) fn read_to_string(path: &Path) -> Option<String> {
    if !in_flatpak() {
        return std::fs::read_to_string(path).ok();
    }
    let output = command("cat").arg(path).output().ok()?;
    output
        .status
        .success()
        .then(|| String::from_utf8_lossy(&output.stdout).into_owned())
}

/// One symlink hop of `path` on the host. Relative targets stay relative to the link's parent.
pub(crate) fn read_link(path: &Path) -> Option<PathBuf> {
    if !in_flatpak() {
        return std::fs::read_link(path).ok();
    }
    let output = command("readlink").arg(path).output().ok()?;
    if !output.status.success() {
        return None;
    }
    let text = String::from_utf8_lossy(&output.stdout);
    let text = text.trim();
    (!text.is_empty()).then(|| PathBuf::from(text))
}

/// Canonical path of `path` on the host, when it exists.
pub(crate) fn canonicalize(path: &Path) -> Option<PathBuf> {
    if !in_flatpak() {
        return path.canonicalize().ok();
    }
    let output = command("readlink")
        .args(["-f", "--"])
        .arg(path)
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let text = String::from_utf8_lossy(&output.stdout);
    let text = text.trim();
    (!text.is_empty()).then(|| PathBuf::from(text))
}

/// Length of a host file, when `path` is a regular file.
pub(crate) fn file_len(path: &Path) -> Option<u64> {
    if !in_flatpak() {
        let metadata = std::fs::metadata(path).ok()?;
        return metadata.is_file().then_some(metadata.len());
    }
    if !is_file(path) {
        return None;
    }
    let output = command("stat")
        .args(["-L", "-c", "%s", "--"])
        .arg(path)
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    String::from_utf8_lossy(&output.stdout).trim().parse().ok()
}

/// Whether `path` is a file on the host right now, bypassing the cached `PATH` listing.
pub(crate) fn exists_now(path: &Path) -> bool {
    if !in_flatpak() {
        return path.is_file();
    }
    command("test")
        .arg("-f")
        .arg(path)
        .status()
        .is_ok_and(|status| status.success())
}

/// Whether `path` is an executable file on the host for the current user.
pub(crate) fn is_executable(path: &Path) -> bool {
    if in_flatpak() {
        return command("test")
            .arg("-x")
            .arg(path)
            .status()
            .is_ok_and(|status| status.success());
    }
    #[cfg(unix)]
    {
        use std::ffi::CString;
        use std::os::unix::ffi::OsStrExt;
        let Ok(c_path) = CString::new(path.as_os_str().as_bytes()) else {
            return false;
        };
        path.is_file() && unsafe { libc::access(c_path.as_ptr(), libc::X_OK) == 0 }
    }
    #[cfg(not(unix))]
    {
        path.is_file()
    }
}

fn host_path_files() -> &'static (HashSet<PathBuf>, HashSet<PathBuf>) {
    static LISTING: OnceLock<(HashSet<PathBuf>, HashSet<PathBuf>)> = OnceLock::new();
    LISTING.get_or_init(|| {
        let directories: HashSet<PathBuf> = std::env::split_paths(&path_variable()).collect();
        let output = command("sh")
            .args(["-c", LIST_DIRECTORIES, "sh"])
            .args(&directories)
            .output();
        let files = output
            .map(|output| {
                String::from_utf8_lossy(&output.stdout)
                    .lines()
                    .map(PathBuf::from)
                    .collect()
            })
            .unwrap_or_default();
        (directories, files)
    })
}
