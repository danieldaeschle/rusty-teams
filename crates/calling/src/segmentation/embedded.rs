use std::ffi::OsStr;
use std::io::{Read as _, Write as _};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

#[cfg(all(embedded_onnxruntime, windows))]
const COMPRESSED: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/onnxruntime.dll.deflate"));
#[cfg(all(embedded_onnxruntime, target_os = "linux"))]
const COMPRESSED: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/libonnxruntime.so.deflate"));
#[cfg(not(embedded_onnxruntime))]
const COMPRESSED: &[u8] = &[];

#[cfg(windows)]
const LIBRARY_PREFIX: &str = "onnxruntime-";
#[cfg(windows)]
const LIBRARY_SUFFIX: &str = ".dll";

#[cfg(target_os = "linux")]
const LIBRARY_PREFIX: &str = "libonnxruntime-";
#[cfg(target_os = "linux")]
const LIBRARY_SUFFIX: &str = ".so";

static PARTIAL_SEQUENCE: AtomicU64 = AtomicU64::new(0);

pub fn onnxruntime_path() -> Option<PathBuf> {
    if COMPRESSED.is_empty() {
        return None;
    }
    #[cfg(windows)]
    let directory = std::env::current_exe().ok()?.parent()?.to_path_buf();
    #[cfg(target_os = "linux")]
    let directory = linux_cache_directory()?;
    extract_into(&directory, COMPRESSED, LIBRARY_PREFIX, LIBRARY_SUFFIX)
}

#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
fn linux_cache_directory() -> Option<PathBuf> {
    linux_cache_directory_from(
        std::env::var_os("XDG_CACHE_HOME").as_deref(),
        std::env::var_os("HOME").as_deref(),
    )
}

#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
fn linux_cache_directory_from(
    xdg_cache_home: Option<&OsStr>,
    home: Option<&OsStr>,
) -> Option<PathBuf> {
    if let Some(cache_home) = xdg_cache_home
        .map(Path::new)
        .filter(|path| path.is_absolute())
    {
        return Some(cache_home.join("rusty-teams").join("onnxruntime"));
    }
    if let Some(home_directory) = home.map(Path::new).filter(|path| path.is_absolute()) {
        return Some(
            home_directory
                .join(".cache")
                .join("rusty-teams")
                .join("onnxruntime"),
        );
    }
    None
}

#[cfg(unix)]
fn is_private_owned_metadata(metadata: &std::fs::Metadata) -> bool {
    use std::os::unix::fs::MetadataExt as _;
    let current_uid = unsafe { libc::geteuid() };
    metadata.uid() == current_uid && metadata.mode() & 0o022 == 0
}

#[cfg(unix)]
fn ancestors_are_trusted(directory: &Path, current_uid: u32) -> bool {
    use std::os::unix::fs::MetadataExt as _;
    for ancestor in directory.ancestors().skip(1) {
        if ancestor.as_os_str().is_empty() {
            continue;
        }
        let Ok(metadata) = std::fs::metadata(ancestor) else {
            // Ancestor does not exist yet; DirBuilder will create it privately.
            continue;
        };
        if !metadata.file_type().is_dir() {
            return false;
        }
        let owner = metadata.uid();
        if owner != 0 && owner != current_uid {
            return false;
        }
        let mode = metadata.mode();
        if mode & 0o002 != 0 && mode & 0o1000 == 0 {
            return false;
        }
    }
    true
}

fn ensure_private_directory(directory: &Path) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::{DirBuilderExt as _, MetadataExt as _, PermissionsExt as _};
        let current_uid = unsafe { libc::geteuid() };
        if !ancestors_are_trusted(directory, current_uid) {
            return false;
        }
        if !directory.exists()
            && std::fs::DirBuilder::new()
                .recursive(true)
                .mode(0o700)
                .create(directory)
                .is_err()
        {
            return false;
        }
        let Ok(metadata) = std::fs::symlink_metadata(directory) else {
            return false;
        };
        if !metadata.file_type().is_dir() || metadata.uid() != current_uid {
            return false;
        }
        if metadata.mode() & 0o022 != 0 {
            if std::fs::set_permissions(directory, std::fs::Permissions::from_mode(0o700)).is_err()
            {
                return false;
            }
            let Ok(updated) = std::fs::symlink_metadata(directory) else {
                return false;
            };
            return updated.file_type().is_dir() && is_private_owned_metadata(&updated);
        }
        true
    }
    #[cfg(not(unix))]
    {
        std::fs::create_dir_all(directory).is_ok()
    }
}

fn is_trusted_existing_library(path: &Path) -> bool {
    let Ok(metadata) = std::fs::symlink_metadata(path) else {
        return false;
    };
    if !metadata.file_type().is_file() || metadata.len() == 0 {
        return false;
    }
    #[cfg(unix)]
    {
        is_private_owned_metadata(&metadata)
    }
    #[cfg(not(unix))]
    {
        true
    }
}

fn create_partial_file(path: &Path) -> std::io::Result<std::fs::File> {
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        options.mode(0o700).custom_flags(libc::O_NOFOLLOW);
    }
    options.open(path)
}

fn extract_into(
    directory: &Path,
    compressed: &[u8],
    prefix: &str,
    suffix: &str,
) -> Option<PathBuf> {
    if compressed.is_empty() {
        return None;
    }
    if !ensure_private_directory(directory) {
        return None;
    }
    let name = format!("{prefix}{:08x}{suffix}", fingerprint(compressed));
    let path = directory.join(&name);
    if is_trusted_existing_library(&path) {
        return Some(path);
    }
    remove_older(directory, &name, prefix, suffix);
    let mut library = Vec::new();
    flate2::read::DeflateDecoder::new(compressed)
        .read_to_end(&mut library)
        .ok()?;
    let sequence = PARTIAL_SEQUENCE.fetch_add(1, Ordering::Relaxed);
    let partial = directory.join(format!(".{name}.{}.{sequence}.partial", std::process::id()));
    let mut file = create_partial_file(&partial).ok()?;
    if file.write_all(&library).is_err() || file.sync_all().is_err() {
        drop(file);
        let _ = std::fs::remove_file(&partial);
        return None;
    }
    drop(file);
    if let Err(error) = std::fs::rename(&partial, &path) {
        let _ = std::fs::remove_file(&partial);
        if is_trusted_existing_library(&path) {
            return Some(path);
        }
        log::debug!("failed to place embedded onnxruntime library: {error}");
        return None;
    }
    Some(path)
}

fn remove_older(directory: &Path, current: &str, prefix: &str, suffix: &str) {
    for entry in std::fs::read_dir(directory).into_iter().flatten().flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        if name.starts_with(prefix) && name.ends_with(suffix) && name != current {
            let _ = std::fs::remove_file(entry.path());
        }
    }
}

fn fingerprint(bytes: &[u8]) -> u32 {
    bytes.iter().fold(0x811c_9dc5u32, |hash, &byte| {
        (hash ^ u32::from(byte)).wrapping_mul(0x0100_0193)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn deflate(bytes: &[u8]) -> Vec<u8> {
        let mut encoder =
            flate2::write::DeflateEncoder::new(Vec::new(), flate2::Compression::fast());
        encoder.write_all(bytes).unwrap();
        encoder.finish().unwrap()
    }

    #[test]
    fn extract_into_inflates_reuses_and_prunes_older_versions() {
        // In a user namespace (`scripts/linux-runner.sh`) root's folders belong to nobody, and
        // the check rightly refuses those.
        #[cfg(target_os = "linux")]
        if !ancestors_are_trusted(Path::new("/tmp"), unsafe { libc::geteuid() }) {
            return;
        }
        let tempdir = tempfile::tempdir().unwrap();
        let target_directory = tempdir.path().join("private");
        let compressed = deflate(b"onnxruntime test payload");
        let first = extract_into(&target_directory, &compressed, "libonnxruntime-", ".so")
            .expect("extracted");
        let stale = target_directory.join("libonnxruntime-00000000.so");
        let unrelated = target_directory.join("keep-me.txt");
        std::fs::write(&stale, b"old").unwrap();
        std::fs::write(&unrelated, b"keep").unwrap();
        // Force re-extraction to verify pruning of older versions.
        std::fs::remove_file(&first).unwrap();

        let extracted = extract_into(&target_directory, &compressed, "libonnxruntime-", ".so")
            .expect("re-extracted");
        assert_eq!(
            std::fs::read(&extracted).unwrap(),
            b"onnxruntime test payload"
        );
        assert!(!stale.exists(), "older library should be removed");
        assert!(unrelated.exists(), "unrelated files must stay");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            let dir_mode = std::fs::metadata(&target_directory)
                .unwrap()
                .permissions()
                .mode()
                & 0o777;
            assert_eq!(dir_mode, 0o700);
            let file_mode = std::fs::metadata(&extracted).unwrap().permissions().mode() & 0o777;
            assert_eq!(file_mode, 0o700);
        }

        let second =
            extract_into(&target_directory, &compressed, "libonnxruntime-", ".so").expect("reused");
        assert_eq!(extracted, second);
        assert!(
            extract_into(&target_directory, &[], "libonnxruntime-", ".so").is_none(),
            "empty payload extracts nothing"
        );
    }

    #[cfg(unix)]
    #[test]
    fn extract_into_refuses_symlink_directory() {
        let tempdir = tempfile::tempdir().unwrap();
        let real_directory = tempdir.path().join("real");
        std::fs::create_dir(&real_directory).unwrap();
        let symlink_directory = tempdir.path().join("link");
        std::os::unix::fs::symlink(&real_directory, &symlink_directory).unwrap();

        let compressed = deflate(b"onnxruntime test payload");
        assert!(
            extract_into(&symlink_directory, &compressed, "libonnxruntime-", ".so").is_none(),
            "symlink cache directory must be refused"
        );
    }

    #[cfg(unix)]
    #[test]
    fn extract_into_refuses_world_writable_non_sticky_ancestor() {
        use std::os::unix::fs::PermissionsExt as _;
        let tempdir = tempfile::tempdir().unwrap();
        let unsafe_parent = tempdir.path().join("world-writable");
        std::fs::create_dir(&unsafe_parent).unwrap();
        std::fs::set_permissions(&unsafe_parent, std::fs::Permissions::from_mode(0o777)).unwrap();
        let target_directory = unsafe_parent.join("onnxruntime");

        let compressed = deflate(b"onnxruntime test payload");
        assert!(
            extract_into(&target_directory, &compressed, "libonnxruntime-", ".so").is_none(),
            "world-writable non-sticky ancestor must be refused"
        );
        assert!(!target_directory.exists());
    }

    #[test]
    #[cfg(target_os = "linux")]
    fn linux_cache_directory_prefers_absolute_xdg_cache_then_home_and_skips_shared_temp() {
        assert_eq!(
            linux_cache_directory_from(
                Some(OsStr::new("/custom/cache")),
                Some(OsStr::new("/home/alice")),
            ),
            Some(PathBuf::from("/custom/cache/rusty-teams/onnxruntime"))
        );
        assert_eq!(
            linux_cache_directory_from(
                Some(OsStr::new("relative/cache")),
                Some(OsStr::new("/home/alice")),
            ),
            Some(PathBuf::from("/home/alice/.cache/rusty-teams/onnxruntime"))
        );
        assert_eq!(
            linux_cache_directory_from(None, Some(OsStr::new("relative/home"))),
            None
        );
        assert_eq!(linux_cache_directory_from(None, Some(OsStr::new(""))), None);
        assert_eq!(linux_cache_directory_from(None, None), None);
    }
}
