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
        if fs::symlink_metadata(&backup).is_err() {
            copy_to_new(path, &backup).map_err(|error| InstallError::io(&backup, error))?;
        }
    }
    let temporary = sibling(path, ".", ".rusty-teams.tmp");
    let result = remove_if_present(&temporary)
        .and_then(|()| write_temporary(&temporary, contents, existing.as_ref()))
        .and_then(|()| fs::rename(&temporary, path));
    if let Err(error) = result {
        let _ = fs::remove_file(&temporary);
        return Err(InstallError::io(path, error));
    }
    Ok(())
}

fn remove_if_present(path: &Path) -> std::io::Result<()> {
    match fs::remove_file(path) {
        Err(error) if error.kind() != std::io::ErrorKind::NotFound => Err(error),
        _ => Ok(()),
    }
}

/// Opened only when nothing, not even a link, is at `path` yet, readable by this user alone.
fn create_private(path: &Path) -> std::io::Result<fs::File> {
    let mut options = fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    options.open(path)
}

fn copy_to_new(source: &Path, target: &Path) -> std::io::Result<()> {
    let mut reader = fs::File::open(source)?;
    let mut writer = create_private(target)?;
    std::io::copy(&mut reader, &mut writer)?;
    writer.sync_all()
}

fn write_temporary(
    temporary: &Path,
    contents: &str,
    existing: Option<&fs::Metadata>,
) -> std::io::Result<()> {
    let mut file = create_private(temporary)?;
    file.write_all(contents.as_bytes())?;
    file.sync_all()?;
    if let Some(metadata) = existing {
        file.set_permissions(owner_only(metadata.permissions()))?;
    }
    Ok(())
}

/// The file holds the MCP token, so group and others lose every right it had.
fn owner_only(permissions: fs::Permissions) -> fs::Permissions {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::Permissions::from_mode(permissions.mode() & 0o700)
    }
    #[cfg(not(unix))]
    {
        permissions
    }
}
