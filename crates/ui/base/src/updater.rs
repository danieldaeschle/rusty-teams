#![cfg_attr(
    not(any(windows, target_os = "linux", target_os = "macos")),
    allow(dead_code)
)]

use std::io;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::LazyLock;
use std::time::Duration;

pub const POLL_INTERVAL: Duration = Duration::from_secs(15);

const UPDATE_DIRECTORY: &str = "update";
#[cfg(windows)]
const EXE_NAME: &str = "teams.exe";
#[cfg(windows)]
const OLD_EXE_NAME: &str = "teams.old.exe";
#[cfg(not(windows))]
const EXE_NAME: &str = "teams";
#[cfg(not(windows))]
const OLD_EXE_NAME: &str = "teams.old";
const PDB_NAME: &str = "teams.pdb";
const VERSION_FILE_NAME: &str = "version.txt";
#[cfg(any(target_os = "macos", test))]
const MACOS_BUNDLE_ARCHIVE: &str = "Rusty Teams.zip";
/// Homebrew on Apple silicon and on Intel.
#[cfg(any(target_os = "macos", test))]
const CASKROOMS: [&str; 2] = ["/opt/homebrew/Caskroom", "/usr/local/Caskroom"];
#[cfg(any(target_os = "macos", test))]
const MACOS_APP_NAME: &str = "Rusty Teams.app";
pub const RELAUNCH_ENV: &str = "RUSTY_TEAMS_RELAUNCH";
const CLEANUP_ATTEMPTS: u32 = 30;
const CLEANUP_INTERVAL: Duration = Duration::from_secs(1);
/// Long enough for the Linux stop after `run` to SIGTERM a hung Firefox (about 5.5 s) and
/// finish within `STOP_TIMEOUT` (6 s). The kill is only the backstop if stop hangs.
const QUIT_GRACE: Duration = Duration::from_secs(8);
const PREVIOUS_EXIT_TIMEOUT: Duration = Duration::from_secs(30);

pub fn running_version() -> &'static str {
    crate::version::build_version()
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UpdateStatus {
    UpToDate,
    Ready,
    Installing,
    Failed(String),
}

#[derive(Debug, Clone, Copy)]
pub struct IdleInputs {
    pub window_active: bool,
    pub unsent_message: bool,
    pub in_call: bool,
}

pub fn is_idle(inputs: IdleInputs) -> bool {
    !inputs.window_active && !inputs.unsent_message && !inputs.in_call
}

pub fn update_is_ready(running: &str, published: Option<&str>, update_exe_exists: bool) -> bool {
    update_exe_exists
        && published.is_some_and(|version| {
            let version = version.trim();
            !version.is_empty() && version != running
        })
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UpdatePaths {
    pub exe: PathBuf,
    pub old_exe: PathBuf,
    pub update_exe: PathBuf,
    pub version_file: PathBuf,
    pub pdb: PathBuf,
    pub update_pdb: PathBuf,
}

impl UpdatePaths {
    pub fn beside(exe: &Path) -> UpdatePaths {
        let directory = exe.parent().unwrap_or_else(|| Path::new("."));
        let update_directory = directory.join(UPDATE_DIRECTORY);
        UpdatePaths {
            exe: exe.to_owned(),
            old_exe: directory.join(OLD_EXE_NAME),
            update_exe: update_directory.join(EXE_NAME),
            version_file: update_directory.join(VERSION_FILE_NAME),
            pdb: directory.join(PDB_NAME),
            update_pdb: update_directory.join(PDB_NAME),
        }
    }

    #[cfg(any(target_os = "macos", test))]
    pub fn for_macos_bundle(bundle: &Path, staging_dir: &Path) -> UpdatePaths {
        let name = bundle.file_stem().unwrap_or_default().to_string_lossy();
        UpdatePaths {
            exe: bundle.to_owned(),
            // It is deleted at the next start, so not a name that someone gives a copy of their own.
            old_exe: bundle.with_file_name(format!(".{name}.rusty-teams-previous.app")),
            update_exe: staging_dir.join(MACOS_BUNDLE_ARCHIVE),
            version_file: staging_dir.join(VERSION_FILE_NAME),
            pdb: staging_dir.join(PDB_NAME),
            update_pdb: staging_dir.join(PDB_NAME),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FileOperation {
    RemoveIfExists(PathBuf),
    Rename { from: PathBuf, to: PathBuf },
    ReplaceIfPresent { from: PathBuf, to: PathBuf },
}

pub trait FileSystem {
    fn exists(&self, path: &Path) -> bool;
    fn rename(&self, from: &Path, to: &Path) -> io::Result<()>;
    fn remove_file(&self, path: &Path) -> io::Result<()>;
}

pub struct RealFileSystem;

impl FileSystem for RealFileSystem {
    fn exists(&self, path: &Path) -> bool {
        path.exists()
    }

    fn rename(&self, from: &Path, to: &Path) -> io::Result<()> {
        std::fs::rename(from, to)
    }

    fn remove_file(&self, path: &Path) -> io::Result<()> {
        if path.is_dir() {
            std::fs::remove_dir_all(path)
        } else {
            std::fs::remove_file(path)
        }
    }
}

#[cfg(any(target_os = "macos", test))]
pub fn macos_swap_plan(paths: &UpdatePaths, extracted_app: &Path) -> Vec<FileOperation> {
    vec![
        FileOperation::RemoveIfExists(paths.old_exe.clone()),
        FileOperation::Rename {
            from: paths.exe.clone(),
            to: paths.old_exe.clone(),
        },
        FileOperation::Rename {
            from: extracted_app.to_owned(),
            to: paths.exe.clone(),
        },
    ]
}

pub fn swap_plan(paths: &UpdatePaths) -> Vec<FileOperation> {
    vec![
        FileOperation::RemoveIfExists(paths.old_exe.clone()),
        FileOperation::Rename {
            from: paths.exe.clone(),
            to: paths.old_exe.clone(),
        },
        FileOperation::Rename {
            from: paths.update_exe.clone(),
            to: paths.exe.clone(),
        },
        FileOperation::ReplaceIfPresent {
            from: paths.update_pdb.clone(),
            to: paths.pdb.clone(),
        },
        FileOperation::RemoveIfExists(paths.version_file.clone()),
    ]
}

fn apply_operation(files: &dyn FileSystem, operation: &FileOperation) -> io::Result<()> {
    match operation {
        FileOperation::RemoveIfExists(path) => {
            if files.exists(path) {
                files.remove_file(path)?;
            }
            Ok(())
        }
        FileOperation::Rename { from, to } => files.rename(from, to),
        FileOperation::ReplaceIfPresent { from, to } => {
            if files.exists(from) {
                if files.exists(to) {
                    let _ = files.remove_file(to);
                }
                let _ = files.rename(from, to);
            }
            Ok(())
        }
    }
}

/// Runs the plan. On failure undoes the completed renames and returns the error.
pub fn apply_plan(
    files: &dyn FileSystem,
    plan: &[FileOperation],
) -> Result<Vec<FileOperation>, String> {
    let mut completed = Vec::new();
    for operation in plan {
        if let Err(error) = apply_operation(files, operation) {
            roll_back(files, &completed);
            return Err(format!("{operation:?}: {error}"));
        }
        completed.push(operation.clone());
    }
    Ok(completed)
}

pub fn roll_back(files: &dyn FileSystem, completed: &[FileOperation]) {
    for operation in completed.iter().rev() {
        if let FileOperation::Rename { from, to } = operation {
            let _ = files.rename(to, from);
        }
    }
}

const DISABLE_VARIABLE: &str = "RUSTY_TEAMS_DISABLE_UPDATES";

/// Whether an update waiting in the folder must stay there. On macOS every copy shares that folder,
/// so a copy that may not replace itself (Homebrew) can find the update of another one.
pub fn swap_forbidden() -> bool {
    // Asked by every poll, and the answer writes a file to see whether the folder allows it.
    static ALLOWED: LazyLock<bool> = LazyLock::new(self_update_allowed);
    updates_disabled() || (cfg!(target_os = "macos") && !*ALLOWED)
}

/// Set by IT to keep the installed version: no release checks, no downloads, no swaps.
pub fn updates_disabled() -> bool {
    std::env::var_os(DISABLE_VARIABLE).is_some_and(|value| !value.is_empty() && value != "0")
}

pub fn check(paths: &UpdatePaths) -> bool {
    !swap_forbidden() && staged_is_ready(paths)
}

fn staged_is_ready(paths: &UpdatePaths) -> bool {
    let published = std::fs::read_to_string(&paths.version_file).ok();
    update_is_ready(
        running_version(),
        published.as_deref(),
        paths.update_exe.exists(),
    ) && crate::release_signature::verify_file(&paths.update_exe).is_ok()
}

/// What starts this program again. After Remove its file is gone, and Linux still runs it through
/// this link.
pub fn running_program() -> std::io::Result<PathBuf> {
    let program = std::env::current_exe()?;
    if cfg!(target_os = "linux") && !program.exists() {
        return Ok(PathBuf::from("/proc/self/exe"));
    }
    Ok(program)
}

pub fn current_paths() -> Option<UpdatePaths> {
    let exe = std::env::current_exe().ok()?;
    #[cfg(target_os = "macos")]
    if let Some(bundle) = app_bundle(&exe)
        && let Some(staging_dir) = macos_staging_dir()
    {
        return Some(UpdatePaths::for_macos_bundle(&bundle, &staging_dir));
    }
    Some(UpdatePaths::beside(&exe))
}

/// `open_link` is a message link still waiting for its chat; the new version opens it.
/// `may_restart` is asked once everything is checked, right before the swap; without its yes
/// nothing changes and the result is `false`. What it returns is kept until the swap is done.
pub fn install_and_relaunch<Permit>(
    paths: &UpdatePaths,
    open_link: Option<&str>,
    may_restart: impl FnOnce() -> Option<Permit>,
) -> Result<bool, String> {
    #[cfg(target_os = "macos")]
    if paths.exe.extension().is_some_and(|ext| ext == "app") {
        return install_and_relaunch_macos(paths, open_link, may_restart);
    }
    crate::release_signature::verify_file(&paths.update_exe)?;
    let Some(_permit) = may_restart() else {
        return Ok(false);
    };
    let files = RealFileSystem;
    let completed = apply_plan(&files, &swap_plan(paths))?;
    // A message link still waiting for its chat opens in the new version.
    let arguments = crate::start_flags::restart_arguments_with_link(open_link);
    match Command::new(&paths.exe)
        .args(arguments)
        .env(RELAUNCH_ENV, std::process::id().to_string())
        .spawn()
    {
        Ok(_) => Ok(true),
        Err(error) => {
            roll_back(&files, &completed);
            Err(format!("Start: {error}"))
        }
    }
}

#[cfg(target_os = "macos")]
fn install_and_relaunch_macos<Permit>(
    paths: &UpdatePaths,
    open_link: Option<&str>,
    may_restart: impl FnOnce() -> Option<Permit>,
) -> Result<bool, String> {
    crate::release_signature::verify_file(&paths.update_exe)?;
    let parent = paths
        .exe
        .parent()
        .ok_or_else(|| "no parent directory for app bundle".to_owned())?;
    let staging_dir = tempfile::Builder::new()
        .prefix(".rusty-teams-update-")
        .tempdir_in(parent)
        .map_err(|error| format!("Temp folder: {error}"))?;
    let extract_status = Command::new("ditto")
        .args(["-x", "-k"])
        .arg(&paths.update_exe)
        .arg(staging_dir.path())
        .status()
        .map_err(|error| format!("Extract: {error}"))?;
    if !extract_status.success() {
        return Err(format!("Extract failed ({extract_status})"));
    }
    let extracted_app = find_extracted_app(staging_dir.path(), &paths.exe)?;
    let verify_status = Command::new("codesign")
        .args(["--verify", "--deep", "--strict"])
        .arg(&extracted_app)
        .status()
        .map_err(|error| format!("Verify signature: {error}"))?;
    if !verify_status.success() {
        return Err(format!("Bundle signature invalid ({verify_status})"));
    }
    let Some(_permit) = may_restart() else {
        return Ok(false);
    };
    let files = RealFileSystem;
    let completed = apply_plan(&files, &macos_swap_plan(paths, &extracted_app))?;
    let arguments = crate::start_flags::restart_arguments_with_link(open_link);
    let mut command = Command::new("open");
    command
        .arg("-n")
        .args(["--env", &format!("{RELAUNCH_ENV}={}", std::process::id())])
        .arg(&paths.exe);
    if !arguments.is_empty() {
        command.arg("--args").args(&arguments);
    }
    match command.status() {
        Ok(status) if status.success() => {
            let _ = std::fs::remove_file(&paths.version_file);
            let _ = std::fs::remove_file(&paths.update_exe);
            let _ =
                std::fs::remove_file(crate::release_signature::signature_path(&paths.update_exe));
            Ok(true)
        }
        Ok(status) => {
            roll_back(&files, &completed);
            Err(format!("Start failed ({status})"))
        }
        Err(error) => {
            roll_back(&files, &completed);
            Err(format!("Start: {error}"))
        }
    }
}

#[cfg(any(target_os = "macos", test))]
fn find_extracted_app(directory: &Path, target_bundle: &Path) -> Result<PathBuf, String> {
    let expected_name = target_bundle
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or(MACOS_APP_NAME);
    let expected = directory.join(expected_name);
    if expected.is_dir() {
        return Ok(expected);
    }
    let mut apps = std::fs::read_dir(directory)
        .map_err(|error| format!("Read extracted folder: {error}"))?
        .filter_map(|entry| entry.ok())
        .map(|entry| entry.path())
        .filter(|path| path.is_dir() && path.extension().is_some_and(|ext| ext == "app"));
    let Some(found) = apps.next() else {
        return Err("extracted archive has no .app bundle".to_owned());
    };
    if apps.next().is_some() {
        return Err("extracted archive has multiple .app bundles".to_owned());
    }
    Ok(found)
}

#[cfg(any(target_os = "macos", test))]
pub fn app_bundle(executable: &Path) -> Option<PathBuf> {
    let macos = executable.parent()?;
    if macos.file_name()?.to_str()? != "MacOS" {
        return None;
    }
    let contents = macos.parent()?;
    if contents.file_name()?.to_str()? != "Contents" {
        return None;
    }
    let bundle = contents.parent()?;
    (bundle.extension()?.to_str()? == "app").then(|| bundle.to_path_buf())
}

#[cfg(target_os = "macos")]
fn macos_staging_dir() -> Option<PathBuf> {
    directories::BaseDirs::new().map(|base| base.data_local_dir().join("RustyTeams").join("update"))
}

#[cfg(any(target_os = "macos", test))]
fn is_translocated(path: &Path) -> bool {
    path.to_string_lossy().contains("/AppTranslocation/")
}

#[cfg(any(target_os = "macos", test))]
fn is_caskroom_path(path: &Path) -> bool {
    path.components()
        .any(|component| component.as_os_str() == "Caskroom")
}

/// Homebrew moves the app to `/Applications` and leaves a link to it in
/// `Caskroom/<cask>/<version>/`, so the path of the app alone does not tell.
#[cfg(any(target_os = "macos", test))]
fn is_homebrew_bundle(bundle: &Path, caskrooms: &[&Path]) -> bool {
    if is_caskroom_path(bundle) {
        return true;
    }
    let (Ok(resolved), Some(name)) = (std::fs::canonicalize(bundle), bundle.file_name()) else {
        return false;
    };
    let folders = |parent: &Path| {
        let entries = std::fs::read_dir(parent).into_iter().flatten().flatten();
        entries.map(|entry| entry.path()).collect::<Vec<_>>()
    };
    is_caskroom_path(&resolved)
        || caskrooms
            .iter()
            .flat_map(|caskroom| folders(caskroom))
            .flat_map(|cask| folders(&cask))
            .any(|version| {
                std::fs::canonicalize(version.join(name)).is_ok_and(|linked| linked == resolved)
            })
}

#[cfg(target_os = "macos")]
fn is_dir_writable(dir: &Path) -> bool {
    tempfile::NamedTempFile::new_in(dir).is_ok()
}

#[cfg(any(target_os = "macos", test))]
fn macos_update_allowed(executable: &Path, writable: impl FnOnce(&Path) -> bool) -> bool {
    let Some(bundle) = app_bundle(executable) else {
        return false;
    };
    if is_translocated(executable) || is_homebrew_bundle(&bundle, &CASKROOMS.map(Path::new)) {
        return false;
    }
    bundle.parent().is_some_and(writable)
}

pub fn previous_process_id(relaunch_value: &str) -> Option<u32> {
    relaunch_value.trim().parse().ok()
}

pub fn wait_for_previous_exit(relaunch_value: &str) {
    if let Some(process_id) = previous_process_id(relaunch_value) {
        platform::wait_for_exit(process_id, PREVIOUS_EXIT_TIMEOUT);
    }
}

pub fn exit_after_grace() {
    std::thread::spawn(|| {
        std::thread::sleep(QUIT_GRACE);
        exit_now();
    });
}

/// Skips DLL unload, which takes seconds with WebRTC and WebView2 loaded and keeps the database locked.
pub fn exit_now() -> ! {
    platform::terminate_current();
    std::process::exit(0)
}

#[cfg(windows)]
mod platform {
    use std::time::Duration;

    use windows::Win32::Foundation::CloseHandle;
    use windows::Win32::System::Threading::{
        GetCurrentProcess, OpenProcess, PROCESS_SYNCHRONIZE, TerminateProcess, WaitForSingleObject,
    };

    pub fn terminate_current() {
        let _ = unsafe { TerminateProcess(GetCurrentProcess(), 0) };
    }

    pub fn wait_for_exit(process_id: u32, timeout: Duration) {
        let Ok(handle) = (unsafe { OpenProcess(PROCESS_SYNCHRONIZE, false, process_id) }) else {
            return;
        };
        unsafe {
            WaitForSingleObject(handle, timeout.as_millis() as u32);
            let _ = CloseHandle(handle);
        }
    }
}

#[cfg(target_os = "macos")]
mod platform {
    use std::time::{Duration, Instant};

    pub fn wait_for_exit(process_id: u32, timeout: Duration) {
        let Ok(pid) = libc::pid_t::try_from(process_id) else {
            return;
        };
        let deadline = Instant::now() + timeout;
        while Instant::now() < deadline {
            // `kill(pid, 0)` returns -1 with ESRCH once the previous process has exited.
            if unsafe { libc::kill(pid, 0) } == -1
                && std::io::Error::last_os_error().raw_os_error() == Some(libc::ESRCH)
            {
                return;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
    }

    pub fn terminate_current() {}
}

#[cfg(not(any(windows, target_os = "macos")))]
mod platform {
    use std::time::Duration;

    pub fn wait_for_exit(_process_id: u32, _timeout: Duration) {}

    pub fn terminate_current() {}
}

/// Whether this build may replace itself from GitHub releases. On Linux only the copy
/// installed in `~/.local/share/rusty-teams` updates; a binary run from a
/// build folder or a package location is left alone. On macOS only a writable, non-Homebrew,
/// non-translocated `.app` bundle updates itself by replacing the whole `.app`.
pub fn self_update_allowed() -> bool {
    if !crate::release_signature::required() {
        return false;
    }
    #[cfg(target_os = "linux")]
    {
        return std::env::current_exe().is_ok_and(|executable| {
            crate::linux_desktop::Layout::current()
                .is_some_and(|layout| crate::linux_desktop::is_installed(&executable, &layout))
        });
    }
    #[cfg(target_os = "macos")]
    {
        // Releases carry no app for Intel, those copies point at the release page.
        return cfg!(target_arch = "aarch64")
            && std::env::current_exe()
                .is_ok_and(|executable| macos_update_allowed(&executable, is_dir_writable));
    }
    #[cfg(windows)]
    {
        return true;
    }
    #[cfg(not(any(windows, target_os = "linux", target_os = "macos")))]
    {
        false
    }
}

/// Reading the new exe once lets the Windows virus scanner finish before the restart,
/// which otherwise blocks process start for seconds. Off Windows the updater requires no
/// scanner, so the read would only copy the whole binary through memory on every update.
pub fn prescan(update_exe: &Path) {
    #[cfg(windows)]
    if let Ok(mut file) = std::fs::File::open(update_exe) {
        let _ = io::copy(&mut file, &mut io::sink());
    }
    #[cfg(not(windows))]
    let _ = update_exe;
}

pub fn clean_up_old_binary() {
    let Some(paths) = current_paths() else {
        return;
    };
    if !paths.old_exe.exists() {
        return;
    }
    std::thread::spawn(move || {
        for _ in 0..CLEANUP_ATTEMPTS {
            let removed = if paths.old_exe.is_dir() {
                std::fs::remove_dir_all(&paths.old_exe)
            } else {
                std::fs::remove_file(&paths.old_exe)
            };
            if removed.is_ok() || !paths.old_exe.exists() {
                return;
            }
            std::thread::sleep(CLEANUP_INTERVAL);
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    fn idle() -> IdleInputs {
        IdleInputs {
            window_active: false,
            unsent_message: false,
            in_call: false,
        }
    }

    #[test]
    fn idle_needs_all_conditions_and_no_call() {
        assert!(is_idle(idle()));
        assert!(!is_idle(IdleInputs {
            window_active: true,
            ..idle()
        }));
        assert!(!is_idle(IdleInputs {
            unsent_message: true,
            ..idle()
        }));
        assert!(!is_idle(IdleInputs {
            in_call: true,
            ..idle()
        }));
    }

    #[test]
    fn update_needs_a_different_version_and_an_exe() {
        assert!(update_is_ready("a-1", Some("b-2\n"), true));
        assert!(!update_is_ready("a-1", Some("a-1\n"), true));
        assert!(!update_is_ready("a-1", Some("b-2"), false));
        assert!(!update_is_ready("a-1", None, true));
        assert!(!update_is_ready("a-1", Some("  \n"), true));
    }

    #[test]
    fn plan_lists_the_operations_in_order() {
        let paths = UpdatePaths::beside(&Path::new("/app").join(EXE_NAME));
        assert_eq!(paths.update_exe, Path::new("/app/update").join(EXE_NAME));
        let plan = swap_plan(&paths);
        assert_eq!(plan.len(), 5);
        assert_eq!(
            plan[1],
            FileOperation::Rename {
                from: paths.exe.clone(),
                to: paths.old_exe.clone()
            }
        );
        assert_eq!(
            plan[2],
            FileOperation::Rename {
                from: paths.update_exe.clone(),
                to: paths.exe.clone()
            }
        );
    }

    fn install(directory: &Path) -> UpdatePaths {
        let paths = UpdatePaths::beside(&directory.join(EXE_NAME));
        fs::create_dir_all(paths.update_exe.parent().unwrap()).unwrap();
        fs::write(&paths.exe, "old").unwrap();
        fs::write(&paths.update_exe, "new").unwrap();
        fs::write(&paths.version_file, "b-2").unwrap();
        paths
    }

    #[cfg(unix)]
    #[test]
    fn a_keyless_build_installs_a_locally_staged_executable() {
        use std::os::unix::fs::PermissionsExt as _;

        assert!(!crate::release_signature::required());
        let directory = tempfile::tempdir().unwrap();
        let paths = install(directory.path());
        fs::write(&paths.update_exe, "#!/bin/sh\nexit 0\n").unwrap();
        fs::set_permissions(&paths.update_exe, fs::Permissions::from_mode(0o755)).unwrap();
        assert!(staged_is_ready(&paths));
        assert!(!install_and_relaunch(&paths, None, || None::<()>).unwrap());
        assert!(paths.update_exe.exists() && !paths.old_exe.exists());
        assert!(install_and_relaunch(&paths, None, || Some(())).unwrap());
        assert_eq!(
            fs::read_to_string(&paths.exe).unwrap(),
            "#!/bin/sh\nexit 0\n"
        );
        assert_eq!(fs::read_to_string(&paths.old_exe).unwrap(), "old");
        assert!(!paths.update_exe.exists());
        assert!(!paths.version_file.exists());
    }

    #[test]
    fn swap_replaces_the_exe_and_keeps_the_old_one() {
        let directory = tempfile::tempdir().unwrap();
        let paths = install(directory.path());
        apply_plan(&RealFileSystem, &swap_plan(&paths)).unwrap();
        assert_eq!(fs::read_to_string(&paths.exe).unwrap(), "new");
        assert_eq!(fs::read_to_string(&paths.old_exe).unwrap(), "old");
        assert!(!paths.update_exe.exists());
        assert!(!paths.version_file.exists());
    }

    #[test]
    fn swap_moves_the_symbols_along_and_works_without_them() {
        let directory = tempfile::tempdir().unwrap();
        let paths = install(directory.path());
        apply_plan(&RealFileSystem, &swap_plan(&paths)).unwrap();
        assert!(!paths.pdb.exists());
        let paths = install(directory.path());
        fs::write(&paths.pdb, "old symbols").unwrap();
        fs::write(&paths.update_pdb, "new symbols").unwrap();
        apply_plan(&RealFileSystem, &swap_plan(&paths)).unwrap();
        assert_eq!(fs::read_to_string(&paths.pdb).unwrap(), "new symbols");
        assert!(!paths.update_pdb.exists());
    }

    #[test]
    fn swap_replaces_a_leftover_old_exe() {
        let directory = tempfile::tempdir().unwrap();
        let paths = install(directory.path());
        fs::write(&paths.old_exe, "stale").unwrap();
        apply_plan(&RealFileSystem, &swap_plan(&paths)).unwrap();
        assert_eq!(fs::read_to_string(&paths.old_exe).unwrap(), "old");
    }

    struct FailingRename {
        fail_on: PathBuf,
    }

    impl FileSystem for FailingRename {
        fn exists(&self, path: &Path) -> bool {
            path.exists()
        }

        fn rename(&self, from: &Path, to: &Path) -> io::Result<()> {
            if from == self.fail_on {
                return Err(io::Error::other("locked"));
            }
            std::fs::rename(from, to)
        }

        fn remove_file(&self, path: &Path) -> io::Result<()> {
            std::fs::remove_file(path)
        }
    }

    #[test]
    fn failed_step_rolls_back_so_teams_exe_survives() {
        let directory = tempfile::tempdir().unwrap();
        let paths = install(directory.path());
        let files = FailingRename {
            fail_on: paths.update_exe.clone(),
        };
        let error = apply_plan(&files, &swap_plan(&paths)).unwrap_err();
        assert!(error.contains("locked"));
        assert_eq!(fs::read_to_string(&paths.exe).unwrap(), "old");
        assert!(!paths.old_exe.exists());
        assert_eq!(fs::read_to_string(&paths.update_exe).unwrap(), "new");
        assert!(paths.version_file.exists());
    }

    #[test]
    fn relaunch_value_carries_the_previous_process_id() {
        assert_eq!(previous_process_id("4242"), Some(4242));
        assert_eq!(previous_process_id(""), None);
    }

    #[test]
    fn running_version_is_set() {
        assert!(!running_version().is_empty());
    }

    #[test]
    fn macos_bundle_and_fallbacks_are_detected() {
        let app_exe = Path::new("/nonexistent/Applications/Rusty Teams.app/Contents/MacOS/teams");
        assert_eq!(
            app_bundle(app_exe),
            Some(PathBuf::from("/nonexistent/Applications/Rusty Teams.app"))
        );
        assert_eq!(app_bundle(Path::new("/usr/local/bin/teams")), None);

        assert!(macos_update_allowed(app_exe, |_| true));
        assert!(!macos_update_allowed(app_exe, |_| false));
        assert!(!macos_update_allowed(
            Path::new("/usr/local/bin/teams"),
            |_| true
        ));
        assert!(!macos_update_allowed(
            Path::new(
                "/private/var/folders/x/AppTranslocation/1A2B/d/Rusty Teams.app/Contents/MacOS/teams"
            ),
            |_| true
        ));
        assert!(!macos_update_allowed(
            Path::new(
                "/opt/homebrew/Caskroom/rusty-teams/0.12.0/Rusty Teams.app/Contents/MacOS/teams"
            ),
            |_| true
        ));
    }

    #[cfg(unix)]
    #[test]
    fn a_homebrew_copy_is_known_by_the_link_in_the_caskroom() {
        let directory = tempfile::tempdir().unwrap();
        let bundle = directory.path().join("Applications/Rusty Teams.app");
        let version = directory.path().join("Homebrew/rusty-teams/0.12.0");
        fs::create_dir_all(&bundle).unwrap();
        fs::create_dir_all(&version).unwrap();
        let caskroom = directory.path().join("Homebrew");
        assert!(!is_homebrew_bundle(&bundle, &[&caskroom]));
        std::os::unix::fs::symlink(&bundle, version.join("Rusty Teams.app")).unwrap();
        assert!(is_homebrew_bundle(&bundle, &[&caskroom]));
        assert!(!is_homebrew_bundle(&bundle, &[]));
    }

    #[test]
    fn macos_swap_plan_replaces_bundle_and_rolls_back_on_error() {
        let directory = tempfile::tempdir().unwrap();
        let apps = directory.path().join("Applications");
        let staging = directory.path().join("staging");
        let extracted = directory.path().join("extracted");
        let bundle = apps.join("Rusty Teams.app");
        let extracted_app = extracted.join("Rusty Teams.app");
        fs::create_dir_all(bundle.join("Contents/MacOS")).unwrap();
        fs::write(bundle.join("Contents/MacOS/teams"), "old").unwrap();
        fs::create_dir_all(extracted_app.join("Contents/MacOS")).unwrap();
        fs::write(extracted_app.join("Contents/MacOS/teams"), "new").unwrap();
        fs::create_dir_all(&staging).unwrap();

        let paths = UpdatePaths::for_macos_bundle(&bundle, &staging);
        fs::write(&paths.version_file, "v0.99.0").unwrap();
        assert_eq!(
            paths.old_exe,
            apps.join(".Rusty Teams.rusty-teams-previous.app")
        );

        let files = FailingRename {
            fail_on: extracted_app.clone(),
        };
        assert!(apply_plan(&files, &macos_swap_plan(&paths, &extracted_app)).is_err());
        assert_eq!(
            fs::read_to_string(bundle.join("Contents/MacOS/teams")).unwrap(),
            "old"
        );
        assert!(!paths.old_exe.exists());

        apply_plan(&RealFileSystem, &macos_swap_plan(&paths, &extracted_app)).unwrap();
        assert_eq!(
            fs::read_to_string(bundle.join("Contents/MacOS/teams")).unwrap(),
            "new"
        );
        assert_eq!(
            fs::read_to_string(paths.old_exe.join("Contents/MacOS/teams")).unwrap(),
            "old"
        );
        assert!(paths.version_file.exists());
    }
}
