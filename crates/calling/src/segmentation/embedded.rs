use std::ffi::OsStr;
use std::io::Read as _;
use std::path::{Path, PathBuf};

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

pub fn onnxruntime_path() -> Option<PathBuf> {
    if COMPRESSED.is_empty() {
        return None;
    }
    #[cfg(windows)]
    let directory = std::env::current_exe().ok()?.parent()?.to_path_buf();
    #[cfg(target_os = "linux")]
    let directory = linux_cache_directory();
    extract_into(&directory, COMPRESSED, LIBRARY_PREFIX, LIBRARY_SUFFIX)
}

#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
fn linux_cache_directory() -> PathBuf {
    linux_cache_directory_from(
        std::env::var_os("XDG_CACHE_HOME").as_deref(),
        std::env::var_os("HOME").as_deref(),
        &std::env::temp_dir(),
    )
}

#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
fn linux_cache_directory_from(
    xdg_cache_home: Option<&OsStr>,
    home: Option<&OsStr>,
    temp_directory: &Path,
) -> PathBuf {
    if let Some(cache_home) = xdg_cache_home
        .map(Path::new)
        .filter(|path| path.is_absolute())
    {
        return cache_home.join("rusty-teams").join("onnxruntime");
    }
    if let Some(home_directory) = home.filter(|value| !value.is_empty()).map(Path::new) {
        return home_directory
            .join(".cache")
            .join("rusty-teams")
            .join("onnxruntime");
    }
    temp_directory.join("rusty-teams-onnxruntime")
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
    std::fs::create_dir_all(directory).ok()?;
    let name = format!("{prefix}{:08x}{suffix}", fingerprint(compressed));
    let path = directory.join(&name);
    if path.is_file() && path.metadata().is_ok_and(|metadata| metadata.len() > 0) {
        return Some(path);
    }
    remove_older(directory, &name, prefix, suffix);
    let mut library = Vec::new();
    flate2::read::DeflateDecoder::new(compressed)
        .read_to_end(&mut library)
        .ok()?;
    let partial = directory.join(format!(".{name}.{}.partial", std::process::id()));
    std::fs::write(&partial, &library).ok()?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        if std::fs::set_permissions(&partial, std::fs::Permissions::from_mode(0o755)).is_err() {
            let _ = std::fs::remove_file(&partial);
            return None;
        }
    }
    if let Err(error) = std::fs::rename(&partial, &path) {
        let _ = std::fs::remove_file(&partial);
        if path.is_file() && path.metadata().is_ok_and(|metadata| metadata.len() > 0) {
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
    use std::io::Write as _;

    fn deflate(bytes: &[u8]) -> Vec<u8> {
        let mut encoder =
            flate2::write::DeflateEncoder::new(Vec::new(), flate2::Compression::fast());
        encoder.write_all(bytes).unwrap();
        encoder.finish().unwrap()
    }

    #[test]
    fn extract_into_inflates_reuses_and_prunes_older_versions() {
        let tempdir = tempfile::tempdir().unwrap();
        let stale = tempdir.path().join("libonnxruntime-00000000.so");
        let unrelated = tempdir.path().join("keep-me.txt");
        std::fs::write(&stale, b"old").unwrap();
        std::fs::write(&unrelated, b"keep").unwrap();

        let payload = b"onnxruntime test payload";
        let compressed = deflate(payload);
        let first =
            extract_into(tempdir.path(), &compressed, "libonnxruntime-", ".so").expect("extracted");
        assert_eq!(std::fs::read(&first).unwrap(), payload);
        assert!(!stale.exists(), "older library should be removed");
        assert!(unrelated.exists(), "unrelated files must stay");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            let mode = std::fs::metadata(&first).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o755);
        }

        let second =
            extract_into(tempdir.path(), &compressed, "libonnxruntime-", ".so").expect("reused");
        assert_eq!(first, second);
        assert!(
            extract_into(tempdir.path(), &[], "libonnxruntime-", ".so").is_none(),
            "empty payload extracts nothing"
        );
    }

    #[test]
    fn linux_cache_directory_prefers_absolute_xdg_cache_then_home_then_temp() {
        let temp = Path::new("/tmp/fallback");
        assert_eq!(
            linux_cache_directory_from(
                Some(OsStr::new("/custom/cache")),
                Some(OsStr::new("/home/alice")),
                temp
            ),
            PathBuf::from("/custom/cache/rusty-teams/onnxruntime")
        );
        assert_eq!(
            linux_cache_directory_from(
                Some(OsStr::new("relative/cache")),
                Some(OsStr::new("/home/alice")),
                temp
            ),
            PathBuf::from("/home/alice/.cache/rusty-teams/onnxruntime")
        );
        assert_eq!(
            linux_cache_directory_from(None, Some(OsStr::new("")), temp),
            PathBuf::from("/tmp/fallback/rusty-teams-onnxruntime")
        );
        assert_eq!(
            linux_cache_directory_from(None, None, temp),
            PathBuf::from("/tmp/fallback/rusty-teams-onnxruntime")
        );
    }
}
