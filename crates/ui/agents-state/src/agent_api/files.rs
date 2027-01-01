//! Files of messages that agents asked for (`get_file`), saved in a folder of the app.

use std::io;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use agent_source::image_scale::downscale;
use app_base::downloads::{PartFile, free_name};
use mcp::{FilePicture, SavedFile, SourceError};
use store::SavedRecording;
use store::account::Account;
use teams_core::{FileCard, FileKind};
use tempfile::TempDir;

use crate::backend::Engine;
use crate::runtime;

/// In the account's data folder, so a sign-out removes it.
pub const AGENT_FILES_FOLDER: &str = "agent-files";
const KEPT_FOR: Duration = Duration::from_secs(7 * 24 * 60 * 60);
const CLEANUP_INTERVAL: Duration = Duration::from_secs(24 * 60 * 60);
const FOLDER_PREFIX: &str = "file-";
/// Keeps the whole path under the 260 characters that Windows programs can open.
const MAX_NAME_CHARS: usize = 80;
const MAX_BYTES: u64 = 50 * 1024 * 1024;
/// A text up to this size is also returned itself, for an agent that cannot read the path.
const MAX_TEXT_BYTES: u64 = 64 * 1024;

/// A run with `--database` has a folder of its own beside its database, as for opened pictures.
pub fn folder(account: &Account, database: Option<&Path>) -> Option<PathBuf> {
    match database {
        Some(database) => Some(database.with_extension(AGENT_FILES_FOLDER)),
        None => Some(account.data_local_dir()?.join(AGENT_FILES_FOLDER)),
    }
}

/// Removes old files now and then once a day, for an app that runs for weeks.
pub fn keep_clean(folder: PathBuf) {
    drop(runtime::spawn(async move {
        loop {
            remove_old(&folder, SystemTime::now());
            tokio::time::sleep(CLEANUP_INTERVAL).await;
        }
    }));
}

/// Removes the files that were saved more than a week ago.
fn remove_old(parent: &Path, now: SystemTime) {
    for entry in std::fs::read_dir(parent).into_iter().flatten().flatten() {
        if !entry
            .file_name()
            .to_string_lossy()
            .starts_with(FOLDER_PREFIX)
        {
            continue;
        }
        let changed = entry.metadata().and_then(|metadata| metadata.modified());
        let age = changed
            .ok()
            .and_then(|changed| now.duration_since(changed).ok());
        if age.is_some_and(|age| age > KEPT_FOR) {
            let _ = std::fs::remove_dir_all(entry.path());
        }
    }
}

#[cfg(unix)]
fn only_for_the_user(path: &Path, mode: u32) -> io::Result<()> {
    use std::os::unix::fs::PermissionsExt as _;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode))
}

/// The data folder is in the user's profile, which other users cannot read.
#[cfg(not(unix))]
fn only_for_the_user(_path: &Path, _mode: u32) -> io::Result<()> {
    Ok(())
}

/// The name with its middle cut out if it is long, so the extension stays.
fn short_name(name: &str) -> String {
    let count = name.chars().count();
    if count <= MAX_NAME_CHARS {
        return name.to_owned();
    }
    let end = MAX_NAME_CHARS / 4;
    let start = MAX_NAME_CHARS - end;
    name.chars()
        .take(start)
        .chain(name.chars().skip(count - end))
        .collect()
}

/// A download in a new folder of its own, so it never meets another file. Dropping it unfinished
/// deletes both.
struct Download {
    // Before the folder: Windows cannot delete a folder with an open file.
    part: PartFile,
    folder: TempDir,
    size: u64,
    max_bytes: u64,
}

impl Download {
    fn create(parent: &Path, name: &str) -> io::Result<Self> {
        let parent = std::path::absolute(parent)?;
        std::fs::create_dir_all(&parent)?;
        only_for_the_user(&parent, 0o700)?;
        let folder = tempfile::Builder::new()
            .prefix(FOLDER_PREFIX)
            .tempdir_in(&parent)?;
        only_for_the_user(folder.path(), 0o700)?;
        let name = short_name(&mcp::without_hidden_characters(name));
        let name = free_name(folder.path(), &name);
        Ok(Download {
            part: PartFile::create_at(&folder.path().join(name), None)?,
            folder,
            size: 0,
            max_bytes: MAX_BYTES,
        })
    }

    fn write(&mut self, bytes: &[u8]) -> io::Result<()> {
        self.size += bytes.len() as u64;
        if self.size > self.max_bytes {
            return Err(io::ErrorKind::FileTooLarge.into());
        }
        self.part.write(bytes)
    }

    /// The saved file and its folder, which goes with the file unless it is kept.
    fn finish(self, source_url: &str) -> io::Result<(PathBuf, TempDir)> {
        let path = self.part.finish_from(Some(source_url))?;
        only_for_the_user(&path, 0o600)?;
        Ok((path, self.folder))
    }
}

fn too_large() -> SourceError {
    SourceError::Failed(format!(
        "the file is larger than {} MB, ask the user to download it",
        MAX_BYTES / (1024 * 1024)
    ))
}

fn not_saved(error: io::Error) -> SourceError {
    SourceError::Failed(format!("the file could not be saved: {error}"))
}

pub async fn download(
    engine: &Engine,
    card: &FileCard,
    parent: &Path,
    max_edge: u32,
) -> Result<SavedFile, SourceError> {
    let mut file = Download::create(parent, &card.name).map_err(not_saved)?;
    engine
        .download_file_up_to(&card.open_url, MAX_BYTES, |bytes| file.write(bytes))
        .await
        .map_err(|error| match error {
            teams_core::Error::Io(error) if error.kind() == io::ErrorKind::FileTooLarge => {
                too_large()
            }
            teams_core::Error::Io(error) => not_saved(error),
            error => SourceError::Failed(format!("the file could not be downloaded: {error}")),
        })?;
    let (path, folder) = file.finish(&card.open_url).map_err(not_saved)?;
    let kind = card.kind;
    let saved = tokio::task::spawn_blocking(move || saved_file(path, kind, max_edge))
        .await
        .map_err(|error| SourceError::Failed(error.to_string()))?
        .map_err(not_saved)?;
    let _ = folder.keep();
    Ok(saved)
}

/// A meeting recording, which has no size limit.
pub async fn download_recording(
    engine: &Engine,
    recording: &SavedRecording,
    parent: &Path,
) -> Result<SavedFile, SourceError> {
    let name = recording_name(recording.name.as_deref());
    let mut file = Download::create(parent, &name).map_err(not_saved)?;
    file.max_bytes = u64::MAX;
    engine
        .download_file(&recording.url, |bytes| file.write(bytes), |_| {})
        .await
        .map_err(|error| match error {
            teams_core::Error::Io(error) => not_saved(error),
            error => SourceError::Failed(format!("the recording could not be downloaded: {error}")),
        })?;
    let size = file.size;
    let (path, folder) = file.finish(&recording.url).map_err(not_saved)?;
    let _ = folder.keep();
    Ok(SavedFile {
        path,
        size,
        text: None,
        picture: None,
    })
}

/// Teams always sends an mp4, also when the name of the recording does not say so.
fn recording_name(name: Option<&str>) -> String {
    let name = name.unwrap_or("recording");
    match name.to_lowercase().ends_with(".mp4") {
        true => name.to_owned(),
        false => format!("{name}.mp4"),
    }
}

/// A picture of a message, saved as it was sent. Teams gives it no name, so it gets `stem`.
pub fn save_picture(
    parent: &Path,
    stem: &str,
    source_url: &str,
    bytes: &[u8],
) -> Result<SavedFile, SourceError> {
    let extension = image::guess_format(bytes)
        .ok()
        .and_then(|format| format.extensions_str().first().copied())
        .unwrap_or("bin");
    let save = || {
        let mut file = Download::create(parent, &format!("{stem}.{extension}"))?;
        file.write(bytes)?;
        let (path, folder) = file.finish(source_url)?;
        let _ = folder.keep();
        Ok(path)
    };
    let path = save().map_err(not_saved)?;
    Ok(SavedFile {
        path,
        size: bytes.len() as u64,
        text: None,
        picture: None,
    })
}

fn saved_file(path: PathBuf, kind: FileKind, max_edge: u32) -> io::Result<SavedFile> {
    let size = path.metadata()?.len();
    let mut saved = SavedFile {
        path,
        size,
        text: None,
        picture: None,
    };
    if kind != FileKind::Image && size > MAX_TEXT_BYTES {
        return Ok(saved);
    }
    let bytes = std::fs::read(&saved.path)?;
    if kind == FileKind::Image {
        saved.picture = downscale(&bytes, max_edge).ok().map(|picture| FilePicture {
            bytes: picture.bytes,
            mime_type: picture.mime_type.to_owned(),
            width: picture.width,
            height: picture.height,
        });
    }
    if saved.picture.is_none() && size <= MAX_TEXT_BYTES {
        saved.text = String::from_utf8(bytes)
            .ok()
            .filter(|text| !text.contains('\0'));
    }
    Ok(saved)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn save(parent: &Path, name: &str, bytes: &[u8]) -> PathBuf {
        let mut file = Download::create(parent, name).unwrap();
        file.write(bytes).unwrap();
        let (path, folder) = file.finish("https://example.sharepoint.com/file").unwrap();
        let _ = folder.keep();
        path
    }

    #[test]
    fn a_name_from_a_message_stays_inside_a_folder_of_its_own() {
        let data = tempfile::tempdir().unwrap();
        let parent = data.path().join(AGENT_FILES_FOLDER);
        for (name, expected) in [
            ("report.pdf", "report.pdf"),
            ("../../.ssh/config", "_._.._.ssh_config"),
            ("/etc/passwd", "_etc_passwd"),
            ("..", "file"),
            ("", "file"),
            ("a\u{202e}fdp\u{2028}\u{e0041}.exe", "afdp.exe"),
        ] {
            let path = save(&parent, name, b"x");
            assert!(path.is_absolute());
            assert_eq!(path.file_name().unwrap(), expected, "{name:?}");
            assert_eq!(path.parent().unwrap().parent(), Some(parent.as_path()));
        }
    }

    #[test]
    fn a_picture_is_saved_unchanged_with_its_own_extension() {
        let parent = tempfile::tempdir().unwrap();
        let gif = b"GIF89a\x01\x00\x01\x00\x00\x00\x00;";
        let saved = save_picture(
            parent.path(),
            "1700000000000",
            "https://example.sharepoint.com/file",
            gif,
        )
        .unwrap();
        assert_eq!(saved.path.file_name().unwrap(), "1700000000000.gif");
        assert_eq!(std::fs::read(&saved.path).unwrap(), gif);
        assert_eq!(saved.size, gif.len() as u64);
    }

    #[test]
    fn a_long_name_is_shortened_and_keeps_its_extension() {
        let parent = tempfile::tempdir().unwrap();
        for (name, extension) in [
            (format!("{}.pdf", "\u{e4}".repeat(300)), ".pdf"),
            (format!("report{}{}", ".".repeat(250), "x".repeat(40)), "x"),
        ] {
            let path = save(parent.path(), &name, b"x");
            let saved = path.file_name().unwrap().to_str().unwrap();
            assert_eq!(saved.chars().count(), MAX_NAME_CHARS);
            assert!(saved.ends_with(extension), "{saved}");
            assert_eq!(std::fs::read(&path).unwrap(), b"x");
        }
    }

    #[test]
    fn a_file_that_is_not_kept_goes_with_its_folder() {
        let parent = tempfile::tempdir().unwrap();
        let file = Download::create(parent.path(), "a.txt").unwrap();
        drop(file.finish("https://example.sharepoint.com/file").unwrap());
        assert_eq!(std::fs::read_dir(parent.path()).unwrap().count(), 0);
    }

    #[test]
    fn two_files_of_one_name_do_not_meet() {
        let parent = tempfile::tempdir().unwrap();
        let first = save(parent.path(), "a.txt", b"first");
        let second = save(parent.path(), "a.txt", b"second");
        assert_ne!(first, second);
        assert_eq!(std::fs::read(first).unwrap(), b"first");
        assert_eq!(std::fs::read(second).unwrap(), b"second");
    }

    #[cfg(unix)]
    #[test]
    fn only_the_user_can_read_a_saved_file() {
        use std::os::unix::fs::PermissionsExt as _;
        let data = tempfile::tempdir().unwrap();
        let parent = data.path().join(AGENT_FILES_FOLDER);
        let path = save(&parent, "a.sh", b"echo");
        let mode = |path: &Path| path.metadata().unwrap().permissions().mode() & 0o777;
        assert_eq!(mode(&path), 0o600);
        assert_eq!(mode(path.parent().unwrap()), 0o700);
        assert_eq!(mode(&parent), 0o700);
    }

    #[test]
    fn a_file_over_the_limit_leaves_nothing_behind() {
        let parent = tempfile::tempdir().unwrap();
        let mut file = Download::create(parent.path(), "a.bin").unwrap();
        file.write(b"x").unwrap();
        file.size = MAX_BYTES;
        let error = file.write(b"x").unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::FileTooLarge);
        drop(file);
        assert_eq!(std::fs::read_dir(parent.path()).unwrap().count(), 0);
    }

    #[test]
    fn a_recording_is_an_mp4_and_may_be_larger_than_other_files() {
        assert_eq!(recording_name(Some("Sync.MP4")), "Sync.MP4");
        assert_eq!(recording_name(Some("Release 4.3")), "Release 4.3.mp4");
        assert_eq!(recording_name(None), "recording.mp4");

        let parent = tempfile::tempdir().unwrap();
        let mut file = Download::create(parent.path(), "a.mp4").unwrap();
        file.max_bytes = u64::MAX;
        file.size = MAX_BYTES;
        file.write(b"x").unwrap();
    }

    #[test]
    fn files_go_after_a_week() {
        let parent = tempfile::tempdir().unwrap();
        let path = save(parent.path(), "a.txt", b"x");
        let other = parent.path().join("other");
        std::fs::create_dir(&other).unwrap();
        let now = SystemTime::now();
        remove_old(parent.path(), now);
        assert!(path.exists());
        remove_old(parent.path(), now + KEPT_FOR + Duration::from_secs(60));
        assert!(!path.parent().unwrap().exists());
        assert!(other.exists());
    }

    #[test]
    fn small_text_and_pictures_come_back_themselves() {
        let parent = tempfile::tempdir().unwrap();
        let saved = |name: &str, bytes: &[u8]| {
            let path = save(parent.path(), name, bytes);
            saved_file(path, FileKind::from_name(name), 100).unwrap()
        };
        let text = saved("a.csv", b"a,b\n1,2\n");
        assert_eq!(text.text.as_deref(), Some("a,b\n1,2\n"));
        assert_eq!(text.size, 8);
        assert_eq!(saved("a.bin", b"a\0b").text, None);
        let long = vec![b'a'; MAX_TEXT_BYTES as usize + 1];
        assert_eq!(saved("a.txt", &long).text, None);

        let mut png = Vec::new();
        image::RgbImage::new(400, 200)
            .write_to(&mut io::Cursor::new(&mut png), image::ImageFormat::Png)
            .unwrap();
        let picture = saved("a.png", &png);
        assert_eq!(picture.text, None);
        assert_eq!(picture.size, png.len() as u64);
        let shown = picture.picture.unwrap();
        assert_eq!((shown.width, shown.height), (100, 50));
        assert!(saved("broken.png", b"\x89PNG\0").picture.is_none());
    }

    #[test]
    fn a_run_with_a_custom_database_saves_beside_it() {
        let account = Account::named("agent-files-test").unwrap();
        let data = account.data_local_dir().unwrap();
        assert_eq!(folder(&account, None), Some(data.join(AGENT_FILES_FOLDER)));
        assert_eq!(
            folder(&account, Some(Path::new("/tmp/cache.sqlite3"))),
            Some(PathBuf::from("/tmp/cache.agent-files"))
        );
    }
}
