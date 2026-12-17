use std::io;
use std::path::Path;

pub const AUTOSTART_FLAG: &str = "--autostart";
const BACKGROUND_META_KEY: &str = "startup.open_in_background";
#[cfg(any(all(not(windows), not(target_os = "macos")), test))]
const ENTRY_ID: &str = "rusty-teams";
/// The bundle id. System Settings > Login Items lists the agent under the app.
#[cfg(any(target_os = "macos", test))]
const BUNDLE_ID: &str = "org.rusty-teams.teams";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct StartupSettings {
    pub auto_start: bool,
    pub open_in_background: bool,
}

impl StartupSettings {
    pub fn load(store: &store::Store, read_system: bool) -> StartupSettings {
        StartupSettings {
            auto_start: read_system && is_enabled(&crate::app_name()),
            open_in_background: store.meta(BACKGROUND_META_KEY).ok().flatten().as_deref()
                == Some("1"),
        }
    }

    pub fn save_background(&self, store: &store::Store) {
        let _ = store.set_meta(
            BACKGROUND_META_KEY,
            if self.open_in_background { "1" } else { "0" },
        );
    }

    pub fn starts_hidden(&self, launched_by_autostart: bool) -> bool {
        launched_by_autostart && self.auto_start && self.open_in_background
    }
}

pub fn launch_command(executable: &Path) -> String {
    command_with(executable, &store::account::process().arguments())
}

fn command_with(executable: &Path, account: &[String]) -> String {
    let account: String = account
        .iter()
        .map(|argument| format!(" {argument}"))
        .collect();
    format!("\"{}\"{account} {AUTOSTART_FLAG}", executable.display())
}

pub fn desktop_entry(name: &str, executable: &Path) -> String {
    format!(
        "[Desktop Entry]\nType=Application\nName={name}\nExec={}\nX-GNOME-Autostart-enabled=true\n",
        launch_command(executable)
    )
}

pub fn launched_by_autostart(arguments: impl IntoIterator<Item = String>) -> bool {
    arguments
        .into_iter()
        .any(|argument| argument == AUTOSTART_FLAG)
}

#[cfg(all(not(windows), not(target_os = "macos")))]
fn entry_path() -> Option<std::path::PathBuf> {
    directories::BaseDirs::new().map(|base| {
        base.config_dir()
            .join("autostart")
            .join(entry_file_name(store::account::process().name()))
    })
}

#[cfg(any(all(not(windows), not(target_os = "macos")), test))]
fn entry_file_name(account: Option<&str>) -> String {
    format!("{}.desktop", store::account::scoped_for(ENTRY_ID, account))
}

#[cfg(all(not(windows), not(target_os = "macos")))]
fn entry(name: &str) -> io::Result<String> {
    Ok(desktop_entry(
        name,
        &stable_executable(std::env::current_exe()?),
    ))
}

/// macOS reads no XDG autostart folder: a login item is a LaunchAgent that runs at login.
#[cfg(target_os = "macos")]
fn entry_path() -> Option<std::path::PathBuf> {
    directories::BaseDirs::new().map(|base| {
        base.home_dir().join("Library/LaunchAgents").join(format!(
            "{}.plist",
            launch_agent_label(store::account::process().name())
        ))
    })
}

#[cfg(any(target_os = "macos", test))]
fn launch_agent_label(account: Option<&str>) -> String {
    store::account::scoped_for(BUNDLE_ID, account).into_owned()
}

#[cfg(target_os = "macos")]
fn entry(_name: &str) -> io::Result<String> {
    let executable = installed_executable()?;
    let account = store::account::process();
    Ok(launch_agent(
        &launch_agent_label(account.name()),
        &executable,
        &account.arguments(),
    ))
}

/// The running app, unless macOS runs it from a translocated copy.
#[cfg(target_os = "macos")]
fn installed_executable() -> io::Result<std::path::PathBuf> {
    let executable = std::env::current_exe()?;
    if is_translocated(&executable) {
        return Err(io::Error::other(
            "move Rusty Teams to the Applications folder first",
        ));
    }
    Ok(executable)
}

/// An app opened from Downloads without moving it runs from a copy that is gone after a restart.
#[cfg(any(target_os = "macos", test))]
fn is_translocated(executable: &Path) -> bool {
    executable.to_string_lossy().contains("/AppTranslocation/")
}

#[cfg(any(target_os = "macos", test))]
fn launch_agent(label: &str, executable: &Path, account: &[String]) -> String {
    let arguments = program_arguments(executable, account);
    let label = xml_escape(label);
    format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
    <key>Label</key>
    <string>{label}</string>
    <key>ProgramArguments</key>
    <array>
{arguments}    </array>
    <key>RunAtLoad</key>
    <true/>
    <key>LimitLoadToSessionType</key>
    <string>Aqua</string>
    <key>ProcessType</key>
    <string>Interactive</string>
    <key>AbandonProcessGroup</key>
    <true/>
    <key>AssociatedBundleIdentifiers</key>
    <string>{BUNDLE_ID}</string>
</dict>
</plist>
"#
    )
}

/// One `<string>` line per argument: the app, its account and the autostart flag.
#[cfg(any(target_os = "macos", test))]
fn program_arguments(executable: &Path, account: &[String]) -> String {
    std::iter::once(executable.display().to_string())
        .chain(account.iter().cloned())
        .chain(std::iter::once(AUTOSTART_FLAG.to_owned()))
        .map(|argument| format!("        <string>{}</string>\n", xml_escape(&argument)))
        .collect()
}

#[cfg(any(target_os = "macos", test))]
fn xml_escape(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

#[cfg(all(not(windows), not(target_os = "macos")))]
pub fn is_enabled(_name: &str) -> bool {
    entry_path().is_some_and(|path| path.is_file())
}

/// Turning the item off under System Settings > General > Login Items keeps the plist.
#[cfg(target_os = "macos")]
pub fn is_enabled(_name: &str) -> bool {
    entry_path().is_some_and(|path| path.is_file() && !needs_approval(&path))
}

#[cfg(not(windows))]
pub fn set_enabled(name: &str, enabled: bool) -> io::Result<()> {
    let path = entry_path().ok_or_else(|| io::Error::other("no config directory"))?;
    if !enabled {
        return match std::fs::remove_file(&path) {
            Err(error) if error.kind() != io::ErrorKind::NotFound => Err(error),
            _ => Ok(()),
        };
    }
    if let Some(directory) = path.parent() {
        std::fs::create_dir_all(directory)?;
    }
    std::fs::write(&path, entry(name)?)?;
    ensure_allowed(&path)
}

#[cfg(all(not(windows), not(target_os = "macos")))]
fn ensure_allowed(_path: &Path) -> io::Result<()> {
    Ok(())
}

/// Shows the Login Items settings when the user switched the item off there before.
#[cfg(target_os = "macos")]
fn ensure_allowed(path: &Path) -> io::Result<()> {
    if !needs_approval(path) {
        return Ok(());
    }
    // SAFETY: a class method without arguments.
    unsafe { objc2_service_management::SMAppService::openSystemSettingsLoginItems() };
    Err(io::Error::other(
        "allow Rusty Teams under System Settings > General > Login Items",
    ))
}

#[cfg(target_os = "macos")]
fn needs_approval(plist: &Path) -> bool {
    use objc2_foundation::{NSString, NSURL};
    use objc2_service_management::{SMAppService, SMAppServiceStatus};
    let url = NSURL::fileURLWithPath(&NSString::from_str(&plist.to_string_lossy()));
    // SAFETY: `url` is a valid file URL that outlives the call.
    let status = unsafe { SMAppService::statusForLegacyURL(&url) };
    status == SMAppServiceStatus::RequiresApproval
}

/// A Nix store path changes with every update, so a Nix install starts by name from `PATH`,
/// where the user's profile links the current version.
#[cfg(any(all(not(windows), not(target_os = "macos")), test))]
fn stable_executable(executable: std::path::PathBuf) -> std::path::PathBuf {
    match executable.file_name() {
        Some(name) if executable.starts_with("/nix/store") => name.into(),
        _ => executable,
    }
}

#[cfg(windows)]
const RUN_KEY: &str = "Software\\Microsoft\\Windows\\CurrentVersion\\Run";

#[cfg(windows)]
fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain(std::iter::once(0)).collect()
}

#[cfg(windows)]
pub fn is_enabled(name: &str) -> bool {
    use windows::Win32::System::Registry::{HKEY_CURRENT_USER, RRF_RT_REG_SZ, RegGetValueW};
    use windows::core::PCWSTR;
    let (key, value) = (wide(RUN_KEY), wide(name));
    unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            PCWSTR(key.as_ptr()),
            PCWSTR(value.as_ptr()),
            RRF_RT_REG_SZ,
            None,
            None,
            None,
        )
        .is_ok()
    }
}

#[cfg(windows)]
pub fn set_enabled(name: &str, enabled: bool) -> io::Result<()> {
    use windows::Win32::Foundation::ERROR_FILE_NOT_FOUND;
    use windows::Win32::System::Registry::{
        HKEY_CURRENT_USER, REG_SZ, RegDeleteKeyValueW, RegSetKeyValueW,
    };
    use windows::core::PCWSTR;
    let (key, value) = (wide(RUN_KEY), wide(name));
    let status = if enabled {
        let command = wide(&launch_command(&std::env::current_exe()?));
        unsafe {
            RegSetKeyValueW(
                HKEY_CURRENT_USER,
                PCWSTR(key.as_ptr()),
                PCWSTR(value.as_ptr()),
                REG_SZ.0,
                Some(command.as_ptr().cast()),
                (command.len() * size_of::<u16>()) as u32,
            )
        }
    } else {
        match unsafe {
            RegDeleteKeyValueW(
                HKEY_CURRENT_USER,
                PCWSTR(key.as_ptr()),
                PCWSTR(value.as_ptr()),
            )
        } {
            ERROR_FILE_NOT_FOUND => return Ok(()),
            status => status,
        }
    };
    status
        .ok()
        .map_err(|error| io::Error::other(error.message()))
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use super::{
        AUTOSTART_FLAG, StartupSettings, command_with, desktop_entry, entry_file_name,
        is_translocated, launch_agent, launch_agent_label, launch_command, launched_by_autostart,
        stable_executable,
    };

    #[test]
    fn background_choice_survives_a_restart_and_only_applies_to_autostart() {
        let store = store::Store::open_in_memory().unwrap();
        let loaded = StartupSettings::load(&store, false);
        assert_eq!(loaded, StartupSettings::default());
        let settings = StartupSettings {
            auto_start: true,
            open_in_background: true,
        };
        settings.save_background(&store);
        assert!(StartupSettings::load(&store, false).open_in_background);
        assert!(settings.starts_hidden(true));
        assert!(!settings.starts_hidden(false));
        assert!(
            !StartupSettings {
                auto_start: false,
                ..settings
            }
            .starts_hidden(true)
        );
    }

    #[test]
    fn the_start_command_quotes_the_path_and_marks_the_autostart() {
        let command = launch_command(Path::new("/opt/rusty teams/teams"));
        assert_eq!(
            command,
            format!("\"/opt/rusty teams/teams\" {AUTOSTART_FLAG}")
        );
        let entry = desktop_entry("Rusty Teams", Path::new("/opt/teams"));
        assert!(entry.starts_with("[Desktop Entry]\n"));
        assert!(entry.contains(&format!("Exec=\"/opt/teams\" {AUTOSTART_FLAG}\n")));
        assert!(entry.contains("Name=Rusty Teams\n"));
    }

    #[test]
    fn an_account_starts_itself_and_has_its_own_entry() {
        let account = ["--account".to_owned(), "work".to_owned()];
        assert_eq!(
            command_with(Path::new("/opt/teams"), &account),
            format!("\"/opt/teams\" --account work {AUTOSTART_FLAG}")
        );
        assert_eq!(entry_file_name(None), "rusty-teams.desktop");
        assert_eq!(entry_file_name(Some("work")), "rusty-teams-work.desktop");
    }

    #[test]
    fn a_nix_install_starts_by_name_so_an_update_keeps_the_entry_working() {
        let store_path =
            Path::new("/nix/store/0c9yrd3m1s3jvw0fsgnmj4bz4ga7bykq-rusty-teams-0.7.0/bin/teams");
        let entry = desktop_entry("Rusty Teams", &stable_executable(store_path.to_path_buf()));
        assert!(entry.contains(&format!("Exec=\"teams\" {AUTOSTART_FLAG}\n")));
        assert_eq!(
            stable_executable("/usr/bin/teams".into()),
            Path::new("/usr/bin/teams")
        );
        assert_eq!(
            stable_executable("/home/a/.local/share/rusty-teams/teams".into()),
            Path::new("/home/a/.local/share/rusty-teams/teams")
        );
    }

    #[test]
    fn a_mac_login_item_is_a_launch_agent_that_runs_the_app_at_login() {
        assert_eq!(launch_agent_label(None), "org.rusty-teams.teams");
        assert_eq!(
            launch_agent_label(Some("work")),
            "org.rusty-teams.teams-work"
        );
        let agent = launch_agent(
            "org.rusty-teams.teams-work",
            Path::new("/Applications/R&D/Rusty Teams.app/Contents/MacOS/teams"),
            &["--account".to_owned(), "work".to_owned()],
        );
        assert!(agent.contains("<string>org.rusty-teams.teams-work</string>"));
        let arguments = [
            "/Applications/R&amp;D/Rusty Teams.app/Contents/MacOS/teams",
            "--account",
            "work",
            AUTOSTART_FLAG,
        ]
        .map(|argument| format!("        <string>{argument}</string>\n"))
        .concat();
        assert!(agent.contains(&format!("    <array>\n{arguments}    </array>\n")));
        assert!(agent.contains("<key>RunAtLoad</key>\n    <true/>"));
        assert!(agent.contains("<key>AbandonProcessGroup</key>\n    <true/>"));
        assert!(agent.contains("<string>org.rusty-teams.teams</string>\n</dict>"));
    }

    #[test]
    fn a_mac_app_run_from_a_translocated_copy_is_recognised() {
        assert!(is_translocated(Path::new(
            "/private/var/folders/x/AppTranslocation/1A2B/d/Rusty Teams.app/Contents/MacOS/teams"
        )));
        assert!(!is_translocated(Path::new(
            "/Applications/Rusty Teams.app/Contents/MacOS/teams"
        )));
    }

    #[test]
    fn only_the_autostart_flag_marks_a_background_start() {
        assert!(launched_by_autostart([
            "--demo".into(),
            AUTOSTART_FLAG.into()
        ]));
        assert!(!launched_by_autostart(["--demo".to_owned()]));
    }
}
