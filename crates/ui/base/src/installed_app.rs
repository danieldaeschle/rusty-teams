//! The entry that the Windows setup program (`packaging/windows/rusty-teams.iss`) left in the list of
//! installed apps.

use std::path::Path;

use crate::registry;

const ENTRY: &str = "Software\\Microsoft\\Windows\\CurrentVersion\\Uninstall\\{5F0B7C0E-6B0B-4B7E-9C39-8E1D2B6A7C41}_is1";

/// The app updates itself, so the version in the list would stay the one of the setup program.
pub fn keep_version() {
    let (Some(tag), Ok(app)) = (crate::version::release_tag(), std::env::current_exe()) else {
        return;
    };
    let version = tag.trim_start_matches('v');
    let installed_here =
        registry::read(ENTRY, "InstallLocation").is_some_and(|folder| is_in_folder(&app, &folder));
    if !installed_here || registry::read(ENTRY, "DisplayVersion").as_deref() == Some(version) {
        return;
    }
    if let Err(error) = registry::write(ENTRY, "DisplayVersion", version) {
        log::info!("version of the installed app not written: {error}");
    }
}

fn is_in_folder(app: &Path, folder: &str) -> bool {
    app.parent().is_some_and(|parent| {
        let parent = parent.to_string_lossy();
        parent
            .trim_end_matches('\\')
            .eq_ignore_ascii_case(folder.trim_end_matches('\\'))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_copy_in_the_installed_folder_counts() {
        let app = Path::new("C:\\Users\\me\\Programs\\Rusty Teams\\teams.exe");
        assert!(is_in_folder(app, "c:\\users\\me\\Programs\\Rusty Teams\\"));
        assert!(!is_in_folder(app, "C:\\Users\\me\\Programs\\"));
        assert!(!is_in_folder(app, ""));
    }

    #[test]
    fn the_setup_program_uses_the_same_id() {
        let script = include_str!("../../../../packaging/windows/rusty-teams.iss");
        let id = script
            .lines()
            .find_map(|line| line.trim_end().strip_prefix("AppId={"))
            .unwrap();
        assert!(ENTRY.ends_with(&format!("\\{id}_is1")));
    }
}
