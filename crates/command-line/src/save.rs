use std::fs::OpenOptions;
use std::io::{ErrorKind, Write as _};
use std::path::{Path, PathBuf};

use crate::failure::Failure;

/// Copies a file the app saved to where `--to` says: `-` is the output, a folder or a path that
/// ends with `/` takes the file under `name`, anything else is the file itself. An existing file
/// stays and is an error.
pub fn copy(from: &Path, to: &str, name: &str) -> Result<Option<PathBuf>, Failure> {
    let mut source = std::fs::File::open(from).map_err(Failure::internal)?;
    if to == "-" {
        let mut output = std::io::stdout().lock();
        std::io::copy(&mut source, &mut output)?;
        output.flush()?;
        return Ok(None);
    }
    let target = target(to, name)?;
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&target)
        .map_err(|error| not_written(&target, &error))?;
    if let Err(error) = std::io::copy(&mut source, &mut file) {
        drop(file);
        let _ = std::fs::remove_file(&target);
        return Err(not_written(&target, &error));
    }
    Ok(Some(target))
}

/// Makes the folder if `to` is one.
fn target(to: &str, name: &str) -> Result<PathBuf, Failure> {
    let mut target = PathBuf::from(to);
    if to.ends_with(['/', std::path::MAIN_SEPARATOR]) || target.is_dir() {
        std::fs::create_dir_all(&target).map_err(|error| not_written(&target, &error))?;
        // The name comes from a message, so only its last part counts.
        let name = Path::new(name)
            .file_name()
            .ok_or_else(|| Failure::internal("the file has no name"))?;
        target.push(name);
    }
    Ok(target)
}

/// Makes the folder `--to` names and fails if `name` is in it already, before a long download.
pub fn prepare(to: &str, name: &str) -> Result<(), Failure> {
    if to == "-" {
        return Ok(());
    }
    let target = target(to, name)?;
    match target.symlink_metadata() {
        Ok(_) => Err(not_written(&target, &ErrorKind::AlreadyExists.into())),
        Err(_) => Ok(()),
    }
}

/// Like `copy`, for a file that can be gigabytes: the app does not keep it, the target shows up
/// only when it is complete, and after a failure the error says where the app has it.
pub fn take(from: &Path, to: &str, name: &str) -> Result<Option<PathBuf>, Failure> {
    let taken = match to {
        "-" => copy(from, to, name),
        _ => target(to, name).and_then(|target| {
            place(from, &target).map_err(|error| not_written(&target, &error))?;
            Ok(Some(target))
        }),
    };
    match taken {
        Ok(taken) => {
            let _ = std::fs::remove_file(from);
            // Only the empty folder the app made for this file.
            if let Some(folder) = from.parent() {
                let _ = std::fs::remove_dir(folder);
            }
            Ok(taken)
        }
        Err(failure) => Err(Failure::new(
            &failure.code,
            format!(
                "{} (for a week the video is in {})",
                failure.message,
                from.display()
            ),
        )),
    }
}

/// A link is instant and overwrites nothing. Another disk needs a copy first.
fn place(from: &Path, target: &Path) -> std::io::Result<()> {
    match std::fs::hard_link(from, target) {
        Err(error) if error.kind() != ErrorKind::AlreadyExists => {}
        done => return done,
    }
    let folder = match target.parent() {
        Some(folder) if !folder.as_os_str().is_empty() => folder,
        _ => Path::new("."),
    };
    let mut part = tempfile::Builder::new()
        .prefix(".teams-")
        .suffix(".part")
        .tempfile_in(folder)?;
    std::io::copy(&mut std::fs::File::open(from)?, &mut part)?;
    part.persist_noclobber(target)?;
    Ok(())
}

fn not_written(path: &Path, error: &std::io::Error) -> Failure {
    match error.kind() {
        ErrorKind::AlreadyExists => Failure::new(
            "file_exists",
            format!("{} is there already", path.display()),
        ),
        _ => Failure::argument(format!("cannot write {}: {error}", path.display())),
    }
}

#[cfg(test)]
mod tests {
    use super::{copy, prepare, take};

    #[test]
    fn a_recording_leaves_the_app_only_once_it_is_saved() {
        let parent = tempfile::tempdir().unwrap();
        let to = format!("{}/videos/", parent.path().display());
        let out = parent.path().join("videos").join("Sync.mp4");
        let folder = parent.path().join("file-1");
        let from = folder.join("Sync.mp4");
        for first in [true, false] {
            std::fs::create_dir(&folder).unwrap();
            std::fs::write(&from, if first { "video" } else { "again" }).unwrap();
            assert_eq!(prepare(&to, "Sync.mp4").is_ok(), first);
            match take(&from, &to, "Sync.mp4") {
                Ok(saved) => assert_eq!(saved.as_deref(), Some(out.as_path())),
                Err(failure) => {
                    assert!(!first && failure.message.contains(from.to_str().unwrap()));
                    assert_eq!(failure.exit_code(), 2);
                }
            }
            assert_eq!(folder.exists(), !first);
        }
        assert_eq!(std::fs::read(&out).unwrap(), b"video");
        assert!(prepare("-", "Sync.mp4").is_ok());
    }

    #[test]
    fn a_folder_takes_the_name_and_nothing_is_overwritten() {
        let folder = tempfile::tempdir().unwrap();
        let from = folder.path().join("source");
        std::fs::write(&from, b"new").unwrap();
        let into = format!("{}/files/", folder.path().display());
        let saved = copy(&from, &into, "../../17-plan.pdf").unwrap().unwrap();
        assert_eq!(saved, folder.path().join("files").join("17-plan.pdf"));
        assert_eq!(std::fs::read(&saved).unwrap(), b"new");

        std::fs::write(&saved, b"mine").unwrap();
        let again = copy(&from, &into, "17-plan.pdf").unwrap_err();
        assert_eq!(again.exit_code(), 2);
        assert_eq!(std::fs::read(&saved).unwrap(), b"mine");

        let named = folder.path().join("own-name.pdf");
        copy(&from, named.to_str().unwrap(), "17-plan.pdf").unwrap();
        assert_eq!(std::fs::read(&named).unwrap(), b"new");
    }
}
