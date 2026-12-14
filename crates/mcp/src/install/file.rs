use std::ffi::OsString;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};

use super::error::InstallError;

pub(super) fn read_if_exists(path: &Path) -> Result<Option<String>, InstallError> {
    match fs::read_to_string(path) {
        Ok(contents) => Ok(Some(contents)),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(InstallError::io(path, error)),
    }
}

fn sibling(path: &Path, prefix: &str, suffix: &str) -> PathBuf {
    let mut name = OsString::from(prefix);
    name.push(path.file_name().unwrap_or_default());
    name.push(suffix);
    path.with_file_name(name)
}

pub(super) fn write_atomic(path: &Path, contents: &str) -> Result<(), InstallError> {
    let resolved = fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    let path = resolved.as_path();
    let existing = fs::metadata(path).ok();
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|error| InstallError::io(parent, error))?;
    }
    if existing.is_some() {
        let backup = sibling(path, "", ".bak-rusty-teams");
        if !backup.exists() {
            // Create privately before copying: fs::copy inherits the source mode.
            let contents = fs::read(path).map_err(|error| InstallError::io(path, error))?;
            write_temporary(&backup, &contents)
                .map_err(|error| InstallError::io(&backup, error))?;
        }
        #[cfg(unix)]
        fs::set_permissions(&backup, std::os::unix::fs::PermissionsExt::from_mode(0o600))
            .map_err(|error| InstallError::io(&backup, error))?;
    }
    let temporary = sibling(path, ".", ".rusty-teams.tmp");
    let result = write_temporary(&temporary, contents.as_bytes())
        .and_then(|()| fs::rename(&temporary, path));
    if let Err(error) = result {
        let _ = fs::remove_file(&temporary);
        return Err(InstallError::io(path, error));
    }
    Ok(())
}

fn write_temporary(temporary: &Path, contents: &[u8]) -> std::io::Result<()> {
    let mut options = fs::OpenOptions::new();
    options.write(true).create(true).truncate(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    let mut file = options.open(temporary)?;
    #[cfg(unix)]
    file.set_permissions(std::os::unix::fs::PermissionsExt::from_mode(0o600))?;
    file.write_all(contents)?;
    file.sync_all()?;
    Ok(())
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    #[test]
    fn config_and_backup_are_private_even_if_the_old_files_were_public() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.json");
        fs::write(&path, "old token").unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o644)).unwrap();
        write_atomic(&path, "new token").unwrap();
        let backup = sibling(&path, "", ".bak-rusty-teams");
        assert_eq!(fs::read_to_string(&backup).unwrap(), "old token");
        for file in [&path, &backup] {
            assert_eq!(
                fs::metadata(file).unwrap().permissions().mode() & 0o777,
                0o600
            );
            fs::set_permissions(file, fs::Permissions::from_mode(0o644)).unwrap();
        }
        write_atomic(&path, "next token").unwrap();
        for file in [&path, &backup] {
            assert_eq!(
                fs::metadata(file).unwrap().permissions().mode() & 0o777,
                0o600
            );
        }
    }
}
