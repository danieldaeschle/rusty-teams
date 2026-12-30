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
    let mut target = PathBuf::from(to);
    if to.ends_with(['/', std::path::MAIN_SEPARATOR]) || target.is_dir() {
        std::fs::create_dir_all(&target).map_err(|error| not_written(&target, &error))?;
        // The name comes from a message, so only its last part counts.
        let name = Path::new(name)
            .file_name()
            .ok_or_else(|| Failure::internal("the file has no name"))?;
        target.push(name);
    }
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
    use super::copy;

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
