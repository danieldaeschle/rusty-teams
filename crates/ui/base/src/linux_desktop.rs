//! Desktop integration on Linux: the install folder (`~/.local/share/rusty-teams`),
//! the `.desktop` entry and the menu icon.

use std::fs;
use std::io;
use std::io::Write as _;
use std::os::unix::fs::OpenOptionsExt as _;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};

/// Matches the window's app id, so KDE pairs the window with the entry.
pub const DESKTOP_ID: &str = "rusty-teams";
/// Name the `.desktop` entry, the tray and `hicolor` use for the icon.
pub const ICON_NAME: &str = "rusty-teams";
pub const BINARY_FILE_NAME: &str = "teams";
pub const ICON_SIZES: [u32; 7] = [256, 128, 64, 48, 32, 24, 16];
const INSTALL_FOLDER: &str = "rusty-teams";
const DONT_ASK_META_KEY: &str = "linux.install.dont_ask";

/// Cargo marks its target folder with `CACHEDIR.TAG`; a binary in
/// `target/<profile>/` is build output and is copied, not moved, on install.
pub fn is_build_output(executable: &Path) -> bool {
    executable
        .parent()
        .and_then(Path::parent)
        .is_some_and(|target| target.join("CACHEDIR.TAG").is_file())
}

/// Paths below the XDG data folder (`~/.local/share`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Layout {
    data_dir: PathBuf,
}

impl Layout {
    pub fn new(data_dir: impl Into<PathBuf>) -> Layout {
        Layout {
            data_dir: data_dir.into(),
        }
    }

    pub fn current() -> Option<Layout> {
        directories::BaseDirs::new().map(|base| Layout::new(base.data_dir()))
    }

    pub fn applications_dir(&self) -> PathBuf {
        self.data_dir.join("applications")
    }

    pub fn install_dir(&self) -> PathBuf {
        self.data_dir.join(INSTALL_FOLDER)
    }

    pub fn installed_binary(&self) -> PathBuf {
        self.install_dir().join(BINARY_FILE_NAME)
    }

    pub fn desktop_file(&self) -> PathBuf {
        self.applications_dir()
            .join(format!("{DESKTOP_ID}.desktop"))
    }

    fn account_desktop_file(&self, account: &str) -> PathBuf {
        self.applications_dir()
            .join(format!("{DESKTOP_ID}-{account}.desktop"))
    }

    pub fn icons_dir(&self) -> PathBuf {
        self.data_dir.join("icons").join("hicolor")
    }

    /// Where the tray's one-colour glyphs go, see `notify::platform::linux_tray`.
    pub fn tray_glyph_file(&self, name: &str) -> PathBuf {
        self.icons_dir()
            .join("symbolic")
            .join("apps")
            .join(format!("{name}.svg"))
    }

    pub fn icon_file(&self, size: u32) -> PathBuf {
        self.icons_dir()
            .join(format!("{size}x{size}"))
            .join("apps")
            .join(format!("{ICON_NAME}.png"))
    }

    /// Present while the user's `hicolor` holds an app icon they chose over the default;
    /// the AppImage's AppRun then leaves those icons alone.
    pub fn chosen_icon_marker(&self) -> PathBuf {
        self.install_dir().join("chosen-app-icon")
    }

    pub fn largest_icon(&self) -> PathBuf {
        self.icon_file(ICON_SIZES[0])
    }
}

pub fn is_installed(executable: &Path, layout: &Layout) -> bool {
    let install_dir = layout.install_dir();
    let canonical = |path: &Path| fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    executable
        .parent()
        .is_some_and(|parent| canonical(parent) == canonical(&install_dir))
}

/// Installed by a deb/rpm (under `/usr` or `/opt`), a Flatpak (under `/app`), Nix (under
/// `/nix/store`) or started from an AppImage, whose runtime sets `APPIMAGE`. Those bring their
/// own menu entry and updates, so the app does not offer to install itself (and, outside the
/// install folder, never updates itself).
pub fn is_packaged(executable: &Path, appimage: Option<&std::ffi::OsStr>) -> bool {
    appimage.is_some_and(|path| !path.is_empty())
        || executable.starts_with("/usr")
        || executable.starts_with("/opt")
        || executable.starts_with("/app")
        || executable.starts_with("/nix/store")
}

pub fn should_offer_install(executable: &Path, layout: &Layout, dont_ask: bool) -> bool {
    !dont_ask && !is_installed(executable, layout)
}

pub fn dont_ask_again(store: &store::Store) -> bool {
    store.meta(DONT_ASK_META_KEY).ok().flatten().as_deref() == Some("1")
}

pub fn set_dont_ask_again(store: &store::Store) {
    let _ = store.set_meta(DONT_ASK_META_KEY, "1");
}

/// Brings the install question back on the next start.
pub fn ask_again(store: &store::Store) {
    let _ = store.set_meta(DONT_ASK_META_KEY, "0");
}

/// The tray's one-colour glyph in the user's `hicolor`.
pub const TRAY_GLYPH_NAME: &str = "rusty-teams-tray-symbolic";
/// Glyphs earlier versions installed. The unread one went when the tray icon took over the
/// presence dot; it is deleted so no name the app no longer serves is left behind.
pub const STALE_TRAY_GLYPH_NAMES: [&str; 1] = ["rusty-teams-tray-unread-symbolic"];

/// License texts `site/install.sh` puts next to the binary.
const INSTALLER_NOTICES: [&str; 2] = ["teams-LICENSE", "teams-THIRD_PARTY_LICENSES"];

/// Removes the menu entry and the installed binary (with a staged update). Sign-in
/// and cache stay. A running installed copy keeps running.
pub fn uninstall(layout: &Layout) -> io::Result<()> {
    remove(layout.chosen_icon_marker())?;
    remove(layout.desktop_file())?;
    for entry in fs::read_dir(layout.applications_dir())
        .into_iter()
        .flatten()
        .flatten()
    {
        if entry
            .file_name()
            .to_str()
            .is_some_and(is_account_entry_name)
            && fs::read_to_string(entry.path()).is_ok_and(|text| text.contains(ACCOUNT_CLASS))
        {
            if let Some(account) = entry
                .path()
                .file_stem()
                .and_then(|s| s.to_str())
                .and_then(|s| s.strip_prefix("rusty-teams-"))
                && fs::read_to_string(entry.path()).is_ok_and(|text| {
                    text.lines()
                        .any(|line| line == format!("Icon={ACCOUNT_ICON_PREFIX}{account}"))
                })
            {
                remove(
                    layout
                        .largest_icon()
                        .with_file_name(format!("{ACCOUNT_ICON_PREFIX}{account}.png")),
                )?;
            }
            remove(entry.path())?;
        }
    }
    let install_dir = layout.install_dir();
    remove(layout.installed_binary())?;
    remove(install_dir.join(format!("{BINARY_FILE_NAME}.old")))?;
    for name in INSTALLER_NOTICES {
        remove(install_dir.join(name))?;
    }
    if install_dir.join("update").is_dir() {
        fs::remove_dir_all(install_dir.join("update"))?;
    }
    for size in ICON_SIZES {
        remove(layout.icon_file(size))?;
    }
    remove(layout.tray_glyph_file(TRAY_GLYPH_NAME))?;
    for name in STALE_TRAY_GLYPH_NAMES {
        remove(layout.tray_glyph_file(name))?;
    }
    // Only when empty: anything else in there belongs to the user.
    let _ = fs::remove_dir(&install_dir);
    refresh_desktop_caches(layout);
    Ok(())
}

/// Deletes a file; one that is already gone is fine.
fn remove(path: PathBuf) -> io::Result<()> {
    match fs::remove_file(&path) {
        Err(error) if error.kind() != io::ErrorKind::NotFound => Err(error),
        _ => Ok(()),
    }
}

/// Puts the binary into the install folder (copied when it is build output, moved
/// otherwise), writes the `.desktop` entry and returns the new path. An older
/// installed binary is replaced.
pub fn install_binary(executable: &Path, layout: &Layout) -> io::Result<PathBuf> {
    let target = layout.installed_binary();
    fs::create_dir_all(layout.install_dir())?;
    // Check the launcher can be replaced BEFORE touching the download: a
    // linked or unwritable existing entry would fail the entry write only
    // after the binary was already moved and the icons installed.
    writable_target_permissions(&layout.desktop_file())?;
    if fs::canonicalize(executable).ok() != fs::canonicalize(&target).ok() {
        if is_build_output(executable) {
            copy_file(executable, &target)?;
        } else {
            move_file(executable, &target)?;
        }
    }
    make_executable(&target)?;
    install_icon(layout, crate::app_icon::ORIGINAL).map_err(io::Error::other)?;
    write_desktop_entry(layout, &target)?;
    refresh_desktop_caches(layout);
    Ok(target)
}

/// `rename`, or copy and delete when the source is on another file system.
fn move_file(from: &Path, to: &Path) -> io::Result<()> {
    if fs::rename(from, to).is_ok() {
        return Ok(());
    }
    copy_file(from, to)?;
    let _ = fs::remove_file(from);
    Ok(())
}

/// Copies through a temporary file and renames it into place, so a running older
/// binary at `to` is replaced instead of written over.
fn copy_file(from: &Path, to: &Path) -> io::Result<()> {
    let partial = to.with_extension("partial");
    fs::copy(from, &partial)?;
    fs::rename(&partial, to).inspect_err(|_| {
        let _ = fs::remove_file(&partial);
    })
}

fn make_executable(path: &Path) -> io::Result<()> {
    use std::os::unix::fs::PermissionsExt as _;
    let mut permissions = fs::metadata(path)?.permissions();
    permissions.set_mode(permissions.mode() | 0o755);
    fs::set_permissions(path, permissions)
}

/// Quotes a path for the `Exec` key of a desktop entry.
fn exec_quoted(path: &Path) -> String {
    let mut quoted = String::from("\"");
    for character in path.display().to_string().chars() {
        if matches!(character, '"' | '`' | '$' | '\\') {
            quoted.push('\\');
        }
        if character == '%' {
            quoted.push('%');
        }
        quoted.push(character);
    }
    quoted.push('"');
    // Desktop entries unescape the value once before parsing the Exec arguments.
    quoted.replace('\\', r"\\")
}

/// The entry declares `StartupNotify=false`: the app never completes a
/// startup-notification sequence, and a launcher that waits for one (GNOME
/// Shell) keeps the busy cursor until the launch times out.
pub fn desktop_entry(executable: &Path) -> String {
    format!(
        "[Desktop Entry]\n\
         Type=Application\n\
         Name={name}\n\
         GenericName=Microsoft Teams client\n\
         Comment=A fast, native Microsoft Teams chat client\n\
         Exec={exec}\n\
         TryExec={try_exec}\n\
         Icon={ICON_NAME}\n\
         StartupWMClass={DESKTOP_ID}\n\
         StartupNotify=false\n\
         Terminal=false\n\
         Categories=Network;InstantMessaging;Chat;\n\
         Keywords=Teams;Chat;Microsoft;\n",
        name = crate::APP_NAME,
        exec = exec_quoted(executable),
        try_exec = executable.display().to_string().replace('\\', r"\\"),
    )
}

// Keep generated icons separate from user-installed app-id overrides.
const ACCOUNT_ICON_PREFIX: &str = "rusty-teams.generated-";
const ACCOUNT_CLASS: &str = "StartupWMClass=rusty-teams-";

fn is_account_entry_name(name: &str) -> bool {
    name.starts_with("rusty-teams-") && name.ends_with(".desktop")
}

/// The windows of `--account work` have the app id `rusty-teams-work`, and Wayland takes a
/// window's icon only from the entry of that name. `NoDisplay` keeps it out of the menu.
fn account_desktop_entry(executable: &Path, account: &str) -> String {
    let exec = exec_quoted(executable);
    desktop_entry(executable)
        .replacen(
            &format!("Icon={ICON_NAME}\n"),
            &format!("Icon={ACCOUNT_ICON_PREFIX}{account}\n"),
            1,
        )
        .replacen(
            &format!("Exec={exec}\n"),
            &format!(
                "Exec={exec} {} {account}\nNoDisplay=true\n",
                store::account::ACCOUNT_FLAG
            ),
            1,
        )
        .replacen(
            &format!("StartupWMClass={DESKTOP_ID}\n"),
            &format!("{ACCOUNT_CLASS}{account}\n"),
            1,
        )
}

/// Writes the entry of a named account once, atomically (see `write_entry`).
/// Returns true when it wrote one. The absent-check and the publication are not
/// one atomic step: an entry created in between can be overwritten by the
/// publication (last publisher wins), exactly as with the previous in-place
/// write (a no-replace publication such as a hard link would close it; out of
/// scope for #1604).
pub fn write_account_desktop_entry(layout: &Layout, executable: &Path, account: &str) -> bool {
    let path = layout.account_desktop_file(account);
    let fresh = account_desktop_entry(executable, account);
    if fs::symlink_metadata(&path).is_ok() {
        // Upgrade only untouched entries generated by the preceding version.
        let old = fresh.replacen(
            &format!("Icon={ACCOUNT_ICON_PREFIX}{account}\n"),
            &format!("Icon={ICON_NAME}\n"),
            1,
        );
        return replace_entry_if_unchanged(&path, &old, &fresh);
    }
    fs::create_dir_all(layout.applications_dir()).is_ok() && write_entry(&path, &fresh).is_ok()
}

/// Writes the menu entry atomically (see `write_entry`), so an interrupted
/// install or replace leaves no truncated entry behind.
pub fn write_desktop_entry(layout: &Layout, executable: &Path) -> io::Result<()> {
    fs::create_dir_all(layout.applications_dir())?;
    write_entry(&layout.desktop_file(), &desktop_entry(executable))
}

/// Keys the current template gained over the previous one. An entry that still
/// matches the previous template byte for byte gets them on the next start, so
/// an update reaches existing installs; a customized entry is left untouched.
const TEMPLATE_ADDITIONS: [&str; 1] = ["StartupNotify=false\n"];

/// Replaces `path` with `fresh` only while it still holds `expected`, through a
/// temporary file renamed into place like `copy_file` does for the binary. A
/// failed or interrupted write leaves the previous entry intact instead of a
/// truncated one, and an edit another writer made before the re-check below is
/// detected and left untouched. Residual windows are accepted and documented
/// here: between the metadata/read pair of the re-check, and between the last
/// check and the rename (a few syscalls each); closing them needs writers that
/// cooperate. The temporary file is created with `create_new` under a per-attempt
/// name (pid + nonce), so it never clobbers or follows a file another writer left
/// behind and a leftover file cannot block a later start; only the files this
/// call created are cleaned up. The permission copy is required: if it fails the
/// migration aborts and retries on the next start rather than installing default
/// bits over a restrictive entry. The temporary file carries restrictive bits
/// (0600) from creation, and an existing target must be one this process could
/// have written in place: a read-only target is not migrated, because the rename
/// would otherwise need only directory authority. Owner, group and ACLs are not
/// preserved by the mode-bit copy (single-user ~/.local installs are unaffected).
/// Returns true when it replaced the entry.
fn replace_entry_if_unchanged(path: &Path, expected: &str, fresh: &str) -> bool {
    replace_entry_at(path, &partial_path(path), expected, fresh)
}

/// The temporary file for one attempt: same directory as the entry (the rename
/// must stay on one file system), named with this process's id plus a nanosecond
/// nonce so a leftover file from a killed attempt cannot collide with a later
/// start that reuses the pid.
fn partial_path(path: &Path) -> PathBuf {
    let nonce = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_nanos());
    path.with_extension(format!("partial-{}-{nonce}", std::process::id()))
}

/// Writes `contents` to `path` through the per-attempt temporary file, so an
/// interrupted first write leaves no truncated entry behind: either no entry
/// (the missing-entry path repairs it) or a complete one. When `path` already
/// exists its permission bits are carried over, it must be a regular file we
/// could have written in place (linked or special destinations are externally
/// owned and refused, like AppRun treats them), and a read-only target is not
/// replaced (rename would only need directory authority). Owner, group and
/// ACLs are not preserved when an existing target is replaced (single-user
/// ~/.local installs are unaffected). Returns the io result.
fn write_entry(path: &Path, contents: &str) -> io::Result<()> {
    write_entry_at(path, &partial_path(path), contents)
}

/// The permission bits of an existing target this process could have written
/// in place, or `None` for a first write. Non-regular destinations (symlinks,
/// special files) are refused: they are externally owned (AppRun treats linked
/// launchers the same way) and a rename would detach the link. A target we
/// could not have written is refused too, preserving the old in-place EACCES
/// semantics that a bare rename would bypass with directory authority alone.
/// The bits are read as late as possible, just before the rename; the checks
/// and the rename are separate syscalls, so a chmod or a type swap in those
/// windows can still be lost — closing them needs writers that cooperate or
/// kernel no-replace/exchange operations.
fn writable_target_permissions(path: &Path) -> io::Result<Option<fs::Permissions>> {
    let metadata = match fs::symlink_metadata(path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error),
    };
    if !metadata.file_type().is_file() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "refusing to replace a non-regular launcher entry",
        ));
    }
    fs::OpenOptions::new().write(true).open(path)?;
    Ok(Some(fs::metadata(path)?.permissions()))
}

/// The attempt behind `write_entry` with an explicit temporary path, so tests
/// can inject collisions deterministically. A `create_new` collision propagates
/// without cleanup because this call created nothing; every later error removes
/// only the temporary file this call created. The temporary file starts with
/// restrictive bits (0600, owner-only), so a killed attempt before the
/// permission alignment never leaves a staged copy more permissive than that
/// behind; the bits are then aligned to the target's before the rename. Owner,
/// group and ACLs are not preserved by the
/// mode-bit copy when a target is replaced (single-user ~/.local installs are
/// unaffected).
fn write_entry_at(path: &Path, partial: &Path, contents: &str) -> io::Result<()> {
    write_bytes_at(path, partial, contents.as_bytes())
}

fn write_bytes_at(path: &Path, partial: &Path, contents: &[u8]) -> io::Result<()> {
    let mut file = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(partial)?;
    if let Err(error) = file.write_all(contents) {
        let _ = fs::remove_file(partial);
        return Err(error);
    }
    let permissions = match writable_target_permissions(path) {
        Ok(permissions) => permissions,
        Err(error) => {
            let _ = fs::remove_file(partial);
            return Err(error);
        }
    };
    if let Some(permissions) = permissions {
        if let Err(error) = fs::set_permissions(partial, permissions) {
            let _ = fs::remove_file(partial);
            return Err(error);
        }
    }
    if let Err(error) = fs::rename(partial, path) {
        let _ = fs::remove_file(partial);
        return Err(error);
    }
    Ok(())
}

fn replace_entry_at(path: &Path, partial: &Path, expected: &str, fresh: &str) -> bool {
    let Ok(mut file) = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(partial)
    else {
        // Not created by this call: leave whatever is there alone.
        return false;
    };
    if file.write_all(fresh.as_bytes()).is_err() {
        let _ = fs::remove_file(partial);
        return false;
    }
    // Re-check first: the target must still be a regular file holding the
    // expected bytes.
    let unchanged = fs::symlink_metadata(path).is_ok_and(|metadata| metadata.file_type().is_file())
        && fs::read_to_string(path).is_ok_and(|now| now == expected);
    if !unchanged {
        let _ = fs::remove_file(partial);
        return false;
    }
    // The migration requires an existing target: if it vanished after the
    // re-check, abort and retry on the next start instead of treating the
    // disappearance as a first write (see writable_target_permissions).
    let permissions = match writable_target_permissions(path) {
        Ok(Some(permissions)) => permissions,
        _ => {
            let _ = fs::remove_file(partial);
            return false;
        }
    };
    if fs::set_permissions(partial, permissions).is_err() {
        let _ = fs::remove_file(partial);
        return false;
    }
    fs::rename(partial, path)
        .inspect_err(|_| {
            let _ = fs::remove_file(partial);
        })
        .is_ok()
}

/// Rewrites the menu entry only when it is a regular file byte-identical to the
/// previous template, adding the keys it gained since. A symlink, a special file
/// or any customization is left untouched, like AppRun leaves foreign launchers.
/// The rewrite goes through `replace_entry_if_unchanged`, so a failed or
/// interrupted write cannot damage the entry and an edit made before its
/// re-check is left untouched; the residual windows around the re-check are
/// documented on the helper.
/// Returns true when it rewrote the entry.
pub fn migrate_desktop_entry(layout: &Layout, executable: &Path) -> bool {
    let path = layout.desktop_file();
    let Ok(metadata) = fs::symlink_metadata(&path) else {
        return false;
    };
    if !metadata.file_type().is_file() {
        return false;
    }
    let Ok(existing) = fs::read_to_string(&path) else {
        return false;
    };
    let fresh = desktop_entry(executable);
    let mut previous = fresh.clone();
    for key in TEMPLATE_ADDITIONS {
        previous = previous.replacen(key, "", 1);
    }
    if existing != previous {
        return false;
    }
    replace_entry_if_unchanged(&path, &previous, &fresh)
}

/// Lets the menu and task manager pick up a new entry or icon right away. Every tool
/// is optional; whatever is missing is skipped.
pub fn refresh_desktop_caches(layout: &Layout) {
    let applications = layout.applications_dir();
    let icons = layout.icons_dir();
    std::thread::spawn(move || {
        let run = |program: &str, arguments: &[&std::ffi::OsStr]| {
            let _ = std::process::Command::new(program)
                .args(arguments)
                .stdin(std::process::Stdio::null())
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .status();
        };
        run("update-desktop-database", &[applications.as_os_str()]);
        run(
            "gtk-update-icon-cache",
            &["-f".as_ref(), "-t".as_ref(), icons.as_os_str()],
        );
        run("kbuildsycoca6", &[]);
        run("kbuildsycoca5", &[]);
    });
}

fn write_account_icon(layout: &Layout, account: &str, bytes: &[u8]) -> io::Result<bool> {
    let path = layout
        .largest_icon()
        .with_file_name(format!("{ACCOUNT_ICON_PREFIX}{account}.png"));
    if fs::read(&path).is_ok_and(|old| old == bytes) {
        return Ok(false);
    }
    fs::create_dir_all(path.parent().unwrap())?;
    write_bytes_at(&path, &partial_path(&path), bytes)?;
    Ok(true)
}

/// GNOME and KDE draw the dock and app grid from the `.desktop` entry's icon, which a
/// Wayland window cannot replace, so the chosen app icon goes into the user's `hicolor`.
/// Writes run one at a time and only the latest choice is applied.
pub fn show_app_icon(bytes: std::sync::Arc<[u8]>, is_default: bool) {
    static LATEST: AtomicU64 = AtomicU64::new(0);
    static WRITING: Mutex<()> = Mutex::new(());
    // A Flatpak's data folder and icon name are its own; nothing reads a copy written there.
    if std::env::var_os("FLATPAK_ID").is_some() {
        return;
    }
    let Some(layout) = Layout::current() else {
        return;
    };
    let request = LATEST.fetch_add(1, Ordering::SeqCst) + 1;
    std::thread::spawn(move || {
        let _writing = WRITING
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if LATEST.load(Ordering::SeqCst) != request {
            return;
        }
        if let Some(account) = store::account::process().name() {
            match write_account_icon(&layout, account, &bytes) {
                Ok(true) => refresh_desktop_caches(&layout),
                Ok(false) => {}
                Err(error) => log::warn!("could not update account icon: {error}"),
            }
            return;
        }
        let plan = icon_plan(&layout, &bytes, is_default);
        let applied = match plan {
            IconPlan::Keep => true,
            IconPlan::Write => install_icon(&layout, &bytes).is_ok(),
            IconPlan::Remove => ICON_SIZES
                .iter()
                .all(|size| remove(layout.icon_file(*size)).is_ok()),
        };
        let changed = applied && plan != IconPlan::Keep;
        let marker = layout.chosen_icon_marker();
        if is_default {
            if applied {
                let _ = remove(marker);
            }
        } else if fs::create_dir_all(layout.install_dir()).is_ok() {
            let _ = fs::write(marker, b"");
        }
        if changed {
            refresh_desktop_caches(&layout);
        }
    });
}

#[derive(Debug, PartialEq, Eq)]
enum IconPlan {
    Keep,
    Write,
    Remove,
}

/// A chosen icon is written when the user's copy differs. For the default icon only a copy
/// this app wrote (one of the `alternatives`) is replaced: the installers (AppRun, self-install) put
/// their own default there, and a package (deb, rpm) ships it system-wide, where a user
/// copy would hide its updates, so then the copy is removed instead.
fn icon_plan(layout: &Layout, bytes: &[u8], is_default: bool) -> IconPlan {
    if !is_default {
        let current = fs::read(layout.largest_icon()).ok();
        return match (current, resized_png(bytes, ICON_SIZES[0])) {
            (Some(current), Some(wanted)) if current == wanted => IconPlan::Keep,
            _ => IconPlan::Write,
        };
    }
    // The marker outlives icons that no longer exist (the removed Microsoft Teams one).
    let ours = layout.chosen_icon_marker().exists();
    match ours {
        false => IconPlan::Keep,
        true if layout.desktop_file().exists() => IconPlan::Write,
        true => IconPlan::Remove,
    }
}

fn resized_png(bytes: &[u8], size: u32) -> Option<Vec<u8>> {
    let decoded = image::load_from_memory(bytes).ok()?;
    let resized = decoded.resize_exact(size, size, image::imageops::FilterType::Lanczos3);
    let mut png = Vec::new();
    resized
        .write_to(&mut io::Cursor::new(&mut png), image::ImageFormat::Png)
        .ok()?;
    Some(png)
}

/// Writes the menu icon into `hicolor` in every size of [`ICON_SIZES`].
pub fn install_icon(layout: &Layout, bytes: &[u8]) -> Result<(), String> {
    image::load_from_memory(bytes).map_err(|error| error.to_string())?;
    for size in ICON_SIZES {
        let png = resized_png(bytes, size).ok_or("the icon could not be resized")?;
        let path = layout.icon_file(size);
        if let Some(directory) = path.parent() {
            fs::create_dir_all(directory).map_err(|error| error.to_string())?;
        }
        let partial = path.with_extension("partial");
        fs::write(&partial, &png).map_err(|error| error.to_string())?;
        fs::rename(&partial, &path).map_err(|error| error.to_string())?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn png(size: u32) -> Vec<u8> {
        let image = image::RgbaImage::from_pixel(size, size, image::Rgba([80, 90, 200, 255]));
        let mut bytes = Vec::new();
        image::DynamicImage::ImageRgba8(image)
            .write_to(&mut io::Cursor::new(&mut bytes), image::ImageFormat::Png)
            .unwrap();
        bytes
    }

    #[test]
    fn layout_follows_the_xdg_data_folder() {
        let layout = Layout::new("/home/a/.local/share");
        assert_eq!(
            layout.installed_binary(),
            Path::new("/home/a/.local/share/rusty-teams/teams")
        );
        assert_eq!(
            layout.desktop_file(),
            Path::new("/home/a/.local/share/applications/rusty-teams.desktop")
        );
        assert_eq!(
            layout.icon_file(48),
            Path::new("/home/a/.local/share/icons/hicolor/48x48/apps/rusty-teams.png")
        );
    }

    #[test]
    fn package_and_appimage_installs_count_as_packaged() {
        use std::ffi::OsStr;
        assert!(is_packaged(Path::new("/usr/bin/teams"), None));
        assert!(is_packaged(Path::new("/opt/rusty-teams/teams"), None));
        assert!(is_packaged(Path::new("/app/bin/teams"), None));
        assert!(is_packaged(
            Path::new("/nix/store/0c9yrd3m1s3jvw0fsgnmj4bz4ga7bykq-rusty-teams-0.7.0/bin/teams"),
            None
        ));
        assert!(!is_packaged(Path::new("/nix/storeroom/teams"), None));
        assert!(is_packaged(
            Path::new("/tmp/.mount_teamsAbc/usr/bin/teams"),
            Some(OsStr::new("/home/a/Apps/rusty-teams.AppImage"))
        ));
        assert!(!is_packaged(Path::new("/home/a/Downloads/teams"), None));
        assert!(!is_packaged(
            Path::new("/home/a/.local/share/rusty-teams/teams"),
            Some(OsStr::new(""))
        ));
        assert!(!is_packaged(Path::new("/usrlocal/teams"), None));
    }

    #[test]
    fn the_entry_starts_the_binary_and_matches_the_window() {
        let entry = desktop_entry(Path::new(r#"/home/a/my "$`\test/rusty-teams/teams"#));
        assert!(entry.starts_with("[Desktop Entry]\n"));
        assert!(
            entry
                .lines()
                .any(|line| { line == r#"Exec="/home/a/my \\"\\$\\`\\\\test/rusty-teams/teams""# })
        );
        assert!(
            entry
                .lines()
                .any(|line| { line == r#"TryExec=/home/a/my "$`\\test/rusty-teams/teams"# })
        );
        assert!(entry.contains("Icon=rusty-teams\n"));
        assert!(entry.contains("StartupWMClass=rusty-teams\n"));
        assert!(entry.contains("StartupNotify=false\n"));
    }

    fn assert_installed(installed: &Path, layout: &Layout, content: &[u8]) {
        use std::os::unix::fs::PermissionsExt as _;
        assert_eq!(installed, layout.installed_binary());
        assert_eq!(fs::read(installed).unwrap(), content);
        assert_eq!(
            fs::metadata(installed).unwrap().permissions().mode() & 0o111,
            0o111
        );
        let entry = fs::read_to_string(layout.desktop_file()).unwrap();
        assert!(entry.contains(&installed.display().to_string()));
        assert!(!should_offer_install(installed, layout, false));
    }

    #[test]
    fn install_moves_a_downloaded_binary_and_writes_the_entry() {
        let home = tempfile::tempdir().unwrap();
        let downloads = home.path().join("Downloads");
        fs::create_dir_all(&downloads).unwrap();
        let binary = downloads.join("teams");
        fs::write(&binary, b"v1").unwrap();
        let layout = Layout::new(home.path().join("share"));
        assert!(should_offer_install(&binary, &layout, false));
        assert!(!should_offer_install(&binary, &layout, true));

        let installed = install_binary(&binary, &layout).unwrap();

        assert!(!binary.exists());
        assert_installed(&installed, &layout, b"v1");
        assert_eq!(install_binary(&installed, &layout).unwrap(), installed);
        assert_eq!(fs::read(&installed).unwrap(), b"v1");
    }

    #[test]
    fn install_copies_build_output_and_replaces_an_older_install() {
        let home = tempfile::tempdir().unwrap();
        let target = home.path().join("repo").join("target");
        fs::create_dir_all(target.join("release")).unwrap();
        fs::write(
            target.join("CACHEDIR.TAG"),
            b"Signature: 8a477f597d28d172789f06886806bc55",
        )
        .unwrap();
        let binary = target.join("release").join("teams");
        let layout = Layout::new(home.path().join("share"));
        fs::write(&binary, b"v1").unwrap();
        install_binary(&binary, &layout).unwrap();
        fs::write(&binary, b"v2").unwrap();

        let installed = install_binary(&binary, &layout).unwrap();

        assert!(is_build_output(&binary));
        assert!(binary.exists());
        assert_installed(&installed, &layout, b"v2");
        assert!(!layout.install_dir().join("teams.partial").exists());
    }

    #[test]
    fn a_named_account_gets_a_hidden_entry_for_its_window_icon() {
        let folder = tempfile::tempdir().unwrap();
        let layout = Layout::new(folder.path());
        let teams = Path::new("/opt/my apps/teams");
        assert!(write_account_desktop_entry(&layout, teams, "work"));
        assert!(!write_account_desktop_entry(&layout, teams, "work"));
        let path = layout.applications_dir().join("rusty-teams-work.desktop");
        let entry = fs::read_to_string(&path).unwrap();
        for line in [
            "Exec=\"/opt/my apps/teams\" --account work",
            "NoDisplay=true",
            "Icon=rusty-teams.generated-work",
            "StartupWMClass=rusty-teams-work",
        ] {
            assert!(entry.lines().any(|found| found == line), "{line}: {entry}");
        }
        let old = entry.replace("Icon=rusty-teams.generated-work", "Icon=rusty-teams");
        fs::write(&path, old).unwrap();
        assert!(write_account_desktop_entry(&layout, teams, "work"));
        assert_eq!(fs::read_to_string(&path).unwrap(), entry);
        let custom = layout.largest_icon().with_file_name("rusty-teams-work.png");
        fs::create_dir_all(custom.parent().unwrap()).unwrap();
        fs::write(&custom, b"custom").unwrap();
        assert!(write_account_icon(&layout, "work", b"work").unwrap());
        assert!(!write_account_icon(&layout, "work", b"work").unwrap());
        let icon = layout
            .largest_icon()
            .with_file_name("rusty-teams.generated-work.png");
        assert!(write_account_icon(&layout, "other", b"other").unwrap());
        assert_eq!(fs::read(&icon).unwrap(), b"work");
        assert!(!layout.largest_icon().exists());
        let foreign = layout.applications_dir().join("rusty-teams-mine.desktop");
        fs::write(&foreign, "[Desktop Entry]\n").unwrap();
        uninstall(&layout).unwrap();
        assert!(!path.exists() && !icon.exists() && foreign.exists());
        assert_eq!(fs::read(custom).unwrap(), b"custom");
    }

    #[test]
    fn uninstall_removes_entry_binary_and_update_but_keeps_other_files() {
        let home = tempfile::tempdir().unwrap();
        let layout = Layout::new(home.path().join("share"));
        let downloads = home.path().join("Downloads");
        fs::create_dir_all(&downloads).unwrap();
        fs::write(downloads.join("teams"), b"v1").unwrap();
        install_binary(&downloads.join("teams"), &layout).unwrap();
        fs::create_dir_all(layout.install_dir().join("update")).unwrap();
        fs::write(layout.install_dir().join("update").join("teams"), b"v2").unwrap();
        for notice in INSTALLER_NOTICES {
            fs::write(layout.install_dir().join(notice), b"MIT").unwrap();
        }

        uninstall(&layout).unwrap();

        assert!(!layout.desktop_file().exists());
        assert!(!layout.install_dir().exists());
        assert!(!layout.largest_icon().exists());
        uninstall(&layout).unwrap();

        fs::create_dir_all(layout.install_dir()).unwrap();
        fs::write(layout.install_dir().join("notes.txt"), b"mine").unwrap();
        uninstall(&layout).unwrap();
        assert!(layout.install_dir().join("notes.txt").exists());
    }

    #[test]
    fn a_chosen_icon_is_written_only_when_it_differs() {
        let folder = tempfile::tempdir().unwrap();
        let layout = Layout::new(folder.path());
        let red = colored_png([200, 60, 40, 255]);
        assert_eq!(icon_plan(&layout, &red, false), IconPlan::Write);
        install_icon(&layout, &red).unwrap();
        assert_eq!(icon_plan(&layout, &red, false), IconPlan::Keep);
    }

    #[test]
    fn the_default_icon_replaces_only_a_copy_this_app_wrote() {
        let folder = tempfile::tempdir().unwrap();
        let layout = Layout::new(folder.path());
        let (blue, red) = (png(300), colored_png([200, 60, 40, 255]));
        // Nothing there, or the installer's own default: left alone.
        assert_eq!(icon_plan(&layout, &blue, true), IconPlan::Keep);
        install_icon(&layout, &colored_png([10, 200, 10, 255])).unwrap();
        assert_eq!(icon_plan(&layout, &blue, true), IconPlan::Keep);
        // A chosen icon from before: removed for a package, restored for a self-install.
        install_icon(&layout, &red).unwrap();
        fs::create_dir_all(layout.install_dir()).unwrap();
        fs::write(layout.chosen_icon_marker(), b"").unwrap();
        assert_eq!(icon_plan(&layout, &blue, true), IconPlan::Remove);
        fs::create_dir_all(layout.applications_dir()).unwrap();
        fs::write(layout.desktop_file(), "[Desktop Entry]\n").unwrap();
        assert_eq!(icon_plan(&layout, &blue, true), IconPlan::Write);
    }

    fn colored_png(rgba: [u8; 4]) -> Vec<u8> {
        let image = image::RgbaImage::from_pixel(300, 300, image::Rgba(rgba));
        let mut bytes = Vec::new();
        image::DynamicImage::ImageRgba8(image)
            .write_to(&mut io::Cursor::new(&mut bytes), image::ImageFormat::Png)
            .unwrap();
        bytes
    }

    #[test]
    fn the_icon_lands_in_every_size() {
        let home = tempfile::tempdir().unwrap();
        let layout = Layout::new(home.path());
        install_icon(&layout, &png(300)).unwrap();
        for size in ICON_SIZES {
            let written = image::open(layout.icon_file(size)).unwrap();
            assert_eq!((written.width(), written.height()), (size, size));
        }
        assert!(install_icon(&layout, b"not an image").is_err());
    }

    #[test]
    fn an_unmodified_old_entry_gains_the_new_keys() {
        let home = tempfile::tempdir().unwrap();
        let layout = Layout::new(home.path());
        let executable = layout.installed_binary();
        let fresh = desktop_entry(&executable);
        let previous = fresh.replacen("StartupNotify=false\n", "", 1);
        fs::create_dir_all(layout.applications_dir()).unwrap();
        fs::write(layout.desktop_file(), &previous).unwrap();
        assert!(migrate_desktop_entry(&layout, &executable));
        assert_eq!(fs::read_to_string(layout.desktop_file()).unwrap(), fresh);
        // Already migrated: left alone.
        assert!(!migrate_desktop_entry(&layout, &executable));
    }

    #[test]
    fn a_customized_entry_is_never_rewritten() {
        let home = tempfile::tempdir().unwrap();
        let layout = Layout::new(home.path());
        let executable = layout.installed_binary();
        let previous = desktop_entry(&executable).replacen("StartupNotify=false\n", "", 1);
        fs::create_dir_all(layout.applications_dir()).unwrap();
        // An extra key, or a different Exec line: both count as customization.
        let other_exec = previous.replacen(
            &format!("Exec={}\n", exec_quoted(&executable)),
            "Exec=/usr/bin/other\n",
            1,
        );
        assert_ne!(other_exec, previous);
        for customized in [format!("{previous}X-Custom=1\n"), other_exec] {
            fs::write(layout.desktop_file(), &customized).unwrap();
            assert!(!migrate_desktop_entry(&layout, &executable));
            assert_eq!(
                fs::read_to_string(layout.desktop_file()).unwrap(),
                customized
            );
        }
    }

    #[test]
    fn a_linked_entry_is_never_rewritten() {
        let home = tempfile::tempdir().unwrap();
        let layout = Layout::new(home.path());
        let executable = layout.installed_binary();
        let previous = desktop_entry(&executable).replacen("StartupNotify=false\n", "", 1);
        fs::create_dir_all(layout.applications_dir()).unwrap();
        let target = home.path().join("elsewhere.desktop");
        fs::write(&target, &previous).unwrap();
        std::os::unix::fs::symlink(&target, layout.desktop_file()).unwrap();
        assert!(!migrate_desktop_entry(&layout, &executable));
        assert_eq!(fs::read_to_string(&target).unwrap(), previous);
    }

    #[test]
    fn a_leftover_temporary_file_is_not_clobbered_and_the_migration_retries() {
        let home = tempfile::tempdir().unwrap();
        let layout = Layout::new(home.path());
        let executable = layout.installed_binary();
        let fresh = desktop_entry(&executable);
        let previous = fresh.replacen("StartupNotify=false\n", "", 1);
        fs::create_dir_all(layout.applications_dir()).unwrap();
        fs::write(layout.desktop_file(), &previous).unwrap();
        // A leftover temporary file at the attempt's path: create_new refuses
        // to clobber it, so the attempt aborts and both files stay byte-identical.
        let partial = layout.desktop_file().with_extension("partial-test");
        fs::write(&partial, "someone else's file").unwrap();

        assert!(!replace_entry_at(
            &layout.desktop_file(),
            &partial,
            &previous,
            &fresh
        ));
        assert_eq!(fs::read_to_string(layout.desktop_file()).unwrap(), previous);
        assert_eq!(fs::read_to_string(&partial).unwrap(), "someone else's file");

        // A skipped attempt can be retried: the real migration runs end to end
        // and leaves no temporary file behind (the per-attempt name is not
        // predictable, so the directory is scanned for leftovers).
        fs::remove_file(&partial).unwrap();
        assert!(migrate_desktop_entry(&layout, &executable));
        assert_eq!(fs::read_to_string(layout.desktop_file()).unwrap(), fresh);
        let leftovers: Vec<_> = fs::read_dir(layout.applications_dir())
            .unwrap()
            .filter_map(|entry| entry.ok())
            .filter(|entry| entry.file_name().to_string_lossy().contains(".partial-"))
            .collect();
        assert!(
            leftovers.is_empty(),
            "leftover temporary files: {leftovers:?}"
        );
    }

    #[test]
    fn an_edit_made_after_the_first_check_is_not_overwritten() {
        let home = tempfile::tempdir().unwrap();
        let path = home.path().join("rusty-teams.desktop");
        let partial = home.path().join("rusty-teams.partial-test");
        let previous = "[Desktop Entry]\nExec=/old\n";
        let fresh = "[Desktop Entry]\nExec=/old\nStartupNotify=false\n";
        // Another writer saved the entry after the first byte-match check.
        let edited = "[Desktop Entry]\nExec=/usr/bin/other\n";
        fs::write(&path, edited).unwrap();

        assert!(!replace_entry_at(&path, &partial, previous, fresh));
        assert_eq!(fs::read_to_string(&path).unwrap(), edited);
        assert!(!partial.exists());

        // While the entry still holds the expected bytes, the replace goes
        // through and keeps the entry's permission bits across the rename.
        use std::os::unix::fs::PermissionsExt as _;
        fs::write(&path, previous).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
        assert!(replace_entry_at(&path, &partial, previous, fresh));
        assert_eq!(fs::read_to_string(&path).unwrap(), fresh);
        assert_eq!(
            fs::metadata(&path).unwrap().permissions().mode() & 0o777,
            0o600
        );
        assert!(!partial.exists());
    }

    #[test]
    fn a_symlink_appearing_before_the_rename_is_not_replaced() {
        let home = tempfile::tempdir().unwrap();
        let path = home.path().join("rusty-teams.desktop");
        let partial = home.path().join("rusty-teams.partial-test");
        let previous = "[Desktop Entry]\nExec=/old\n";
        let fresh = "[Desktop Entry]\nExec=/old\nStartupNotify=false\n";
        // The entry was swapped for a symlink whose referent holds the expected
        // bytes: the re-check must see the link, not the referent.
        let referent = home.path().join("elsewhere.desktop");
        fs::write(&referent, previous).unwrap();
        std::os::unix::fs::symlink(&referent, &path).unwrap();

        assert!(!replace_entry_at(&path, &partial, previous, fresh));
        assert!(
            fs::symlink_metadata(&path)
                .unwrap()
                .file_type()
                .is_symlink()
        );
        assert_eq!(fs::read_to_string(&referent).unwrap(), previous);
        assert!(!partial.exists());
    }

    #[test]
    fn a_first_write_collision_leaves_both_files_intact() {
        let home = tempfile::tempdir().unwrap();
        let path = home.path().join("rusty-teams.desktop");
        let partial = home.path().join("rusty-teams.partial-test");
        // A leftover temporary file at the attempt's path: create_new refuses
        // to clobber it, the error propagates and nothing is touched.
        fs::write(&partial, "someone else's file").unwrap();

        assert!(write_entry_at(&path, &partial, "[Desktop Entry]\n").is_err());
        assert!(!path.exists());
        assert_eq!(fs::read_to_string(&partial).unwrap(), "someone else's file");

        // Same with an existing entry: the old content survives the collision.
        fs::write(&path, "[Desktop Entry]\nExec=/old\n").unwrap();
        assert!(write_entry_at(&path, &partial, "[Desktop Entry]\nExec=/new\n").is_err());
        assert_eq!(
            fs::read_to_string(&path).unwrap(),
            "[Desktop Entry]\nExec=/old\n"
        );
        assert_eq!(fs::read_to_string(&partial).unwrap(), "someone else's file");
    }

    #[test]
    fn a_first_write_leaves_no_temporary_file_and_keeps_permissions() {
        use std::os::unix::fs::PermissionsExt as _;
        let home = tempfile::tempdir().unwrap();
        let layout = Layout::new(home.path());
        let executable = layout.installed_binary();
        let no_leftovers = |layout: &Layout| {
            fs::read_dir(layout.applications_dir())
                .unwrap()
                .filter_map(|entry| entry.ok())
                .filter(|entry| entry.file_name().to_string_lossy().contains(".partial-"))
                .count()
                == 0
        };

        // Fresh install: the entry appears complete and no temp file is left.
        write_desktop_entry(&layout, &executable).unwrap();
        assert_eq!(
            fs::read_to_string(layout.desktop_file()).unwrap(),
            desktop_entry(&executable)
        );
        assert!(no_leftovers(&layout));

        // Replace flow: the new content lands atomically and the existing
        // permission bits survive the rename.
        fs::write(layout.desktop_file(), "[Desktop Entry]\nExec=/old\n").unwrap();
        fs::set_permissions(layout.desktop_file(), fs::Permissions::from_mode(0o600)).unwrap();
        write_desktop_entry(&layout, &executable).unwrap();
        assert_eq!(
            fs::read_to_string(layout.desktop_file()).unwrap(),
            desktop_entry(&executable)
        );
        assert_eq!(
            fs::metadata(layout.desktop_file())
                .unwrap()
                .permissions()
                .mode()
                & 0o777,
            0o600
        );
        assert!(no_leftovers(&layout));
    }

    #[test]
    fn a_read_only_entry_is_not_replaced() {
        use std::os::unix::fs::PermissionsExt as _;
        let home = tempfile::tempdir().unwrap();
        // Privileged runners (root, CAP_DAC_OVERRIDE) can open a 0444 file for
        // writing, which would make the refusal assertions fail: skip there.
        let probe = home.path().join("probe");
        fs::write(&probe, b"").unwrap();
        fs::set_permissions(&probe, fs::Permissions::from_mode(0o444)).unwrap();
        if fs::OpenOptions::new().write(true).open(&probe).is_ok() {
            eprintln!("skipping: this runner can write read-only files (privileged)");
            return;
        }
        let layout = Layout::new(home.path());
        let executable = layout.installed_binary();
        let fresh = desktop_entry(&executable);
        let previous = fresh.replacen("StartupNotify=false\n", "", 1);
        fs::create_dir_all(layout.applications_dir()).unwrap();
        fs::write(layout.desktop_file(), &previous).unwrap();
        fs::set_permissions(layout.desktop_file(), fs::Permissions::from_mode(0o444)).unwrap();

        // The old in-place write was refused (EACCES); the rename must not
        // bypass that with directory authority alone.
        assert!(!migrate_desktop_entry(&layout, &executable));
        assert_eq!(fs::read_to_string(layout.desktop_file()).unwrap(), previous);
        let partial = home.path().join("partial-test");
        assert!(write_entry_at(&layout.desktop_file(), &partial, &fresh).is_err());
        assert_eq!(fs::read_to_string(layout.desktop_file()).unwrap(), previous);
        assert!(!partial.exists());

        // With write permission restored, the migration retries and succeeds.
        fs::set_permissions(layout.desktop_file(), fs::Permissions::from_mode(0o644)).unwrap();
        assert!(migrate_desktop_entry(&layout, &executable));
        assert_eq!(fs::read_to_string(layout.desktop_file()).unwrap(), fresh);
    }

    #[test]
    fn a_symlinked_entry_is_not_replaced_by_the_first_write() {
        let home = tempfile::tempdir().unwrap();
        let path = home.path().join("rusty-teams.desktop");
        let partial = home.path().join("partial-test");
        let referent = home.path().join("elsewhere.desktop");
        fs::write(&referent, "[Desktop Entry]\nExec=/external\n").unwrap();
        std::os::unix::fs::symlink(&referent, &path).unwrap();

        // Linked destinations are externally owned: the first-write path
        // refuses instead of detaching the link (AppRun treats them the same).
        assert!(write_entry_at(&path, &partial, "[Desktop Entry]\nExec=/new\n").is_err());
        assert!(
            fs::symlink_metadata(&path)
                .unwrap()
                .file_type()
                .is_symlink()
        );
        assert_eq!(
            fs::read_to_string(&referent).unwrap(),
            "[Desktop Entry]\nExec=/external\n"
        );
        assert!(!partial.exists());
    }

    #[test]
    fn a_new_entry_is_created_with_restrictive_permissions() {
        use std::os::unix::fs::PermissionsExt as _;
        let home = tempfile::tempdir().unwrap();
        let layout = Layout::new(home.path());
        let executable = layout.installed_binary();

        write_desktop_entry(&layout, &executable).unwrap();
        // The staged copy is 0600 from creation and no target existed to copy
        // bits from, so the new entry keeps the restrictive bits.
        assert_eq!(
            fs::metadata(layout.desktop_file())
                .unwrap()
                .permissions()
                .mode()
                & 0o777,
            0o600
        );
    }

    #[test]
    fn an_install_with_an_unreplaceable_launcher_keeps_the_download() {
        let home = tempfile::tempdir().unwrap();
        let downloads = home.path().join("Downloads");
        fs::create_dir_all(&downloads).unwrap();
        let binary = downloads.join("teams");
        fs::write(&binary, b"v1").unwrap();
        let layout = Layout::new(home.path().join("share"));
        // A linked launcher is externally owned: the install must refuse
        // BEFORE moving the download (Greptile P1 on #1657).
        fs::create_dir_all(layout.applications_dir()).unwrap();
        let referent = home.path().join("elsewhere.desktop");
        fs::write(&referent, "[Desktop Entry]\n").unwrap();
        std::os::unix::fs::symlink(&referent, layout.desktop_file()).unwrap();

        assert!(install_binary(&binary, &layout).is_err());
        assert!(
            binary.exists(),
            "the download must not be moved when the launcher cannot be replaced"
        );
        assert!(!layout.installed_binary().exists());
        assert!(
            fs::symlink_metadata(layout.desktop_file())
                .unwrap()
                .file_type()
                .is_symlink()
        );
    }
}
