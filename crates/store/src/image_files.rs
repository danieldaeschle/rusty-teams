use std::borrow::Cow;
use std::collections::HashMap;
use std::fs;
use std::io::Read as _;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock, PoisonError};
use std::time::SystemTime;

use crate::error::{Error, Result};

const FNV_OFFSET: u128 = 0x6c62272e07bb014262b821756295c58d;
const FNV_PRIME: u128 = 0x0000000001000000000000000000013b;
const TEMP_EXTENSION: &str = "part";
const GZIP_MAGIC: [u8; 2] = [0x1f, 0x8b];
const MAX_UNPACKED_BYTES: u64 = 64 * 1024 * 1024;

struct Entry {
    path: PathBuf,
    size: u64,
    last_used: SystemTime,
}

/// Image files in one directory, evicted least recently used first once the total exceeds the cap.
pub struct ImageFileCache {
    directory: PathBuf,
    max_total_bytes: u64,
    entries: Mutex<HashMap<String, Entry>>,
}

impl ImageFileCache {
    /// Indexes the files already in `directory`, so the cache survives restarts.
    pub fn open(directory: &Path, max_total_bytes: u64) -> Result<Self> {
        fs::create_dir_all(directory)?;
        let mut entries = HashMap::new();
        for file in fs::read_dir(directory)?.flatten() {
            let path = file.path();
            let Some(name) = path
                .file_stem()
                .and_then(|stem| stem.to_str())
                .map(str::to_owned)
            else {
                continue;
            };
            if path
                .extension()
                .is_some_and(|extension| extension == TEMP_EXTENSION)
            {
                // A partial write can still be in flight in another instance on this
                // folder (the engine downloads pictures while the UI indexes the folder
                // in the background on first use): never remove it here, or the owner's
                // rename fails and the completed download is discarded. No mtime check
                // can prove a writer is gone, and a check-then-remove on the pathname
                // has a race of its own. Partial files are never indexed; the owner's
                // next put overwrites its own partial and renames it away.
                continue;
            }
            let Ok(metadata) = file.metadata() else {
                continue;
            };
            entries.insert(
                name,
                Entry {
                    size: metadata.len(),
                    last_used: metadata.modified().unwrap_or(SystemTime::UNIX_EPOCH),
                    path,
                },
            );
        }
        Ok(ImageFileCache {
            directory: directory.to_owned(),
            max_total_bytes,
            entries: Mutex::new(entries),
        })
    }

    /// The one index of `directory` in this process: the first call reads the folder, later ones share
    /// it. Every engine and lookup of one account then keeps one size budget, and no later read deletes a
    /// download another is writing. The first caller's `max_total_bytes` holds for all of them; the app
    /// always passes `teams_core::IMAGE_CACHE_MAX_BYTES`.
    pub fn shared(directory: &Path, max_total_bytes: u64) -> Result<Arc<Self>> {
        static SHARED: OnceLock<Mutex<HashMap<PathBuf, Arc<ImageFileCache>>>> = OnceLock::new();
        // Held while the first caller reads the folder: a second one waits for that index, not its own.
        // A read that panicked inserted nothing, so the map is still sound for the next caller.
        let mut shared = SHARED
            .get_or_init(Mutex::default)
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if let Some(index) = shared.get(directory) {
            return Ok(index.clone());
        }
        let index = Arc::new(Self::open(directory, max_total_bytes)?);
        shared.insert(directory.to_owned(), index.clone());
        Ok(index)
    }

    /// Marks the file as used. A file saved compressed cannot be drawn: it is removed, so it is
    /// downloaded again.
    pub fn path(&self, key: &str) -> Option<PathBuf> {
        let mut entries = self.entries.lock().ok()?;
        let entry = entries.get_mut(&file_stem(key))?;
        if !entry.path.exists() {
            entries.remove(&file_stem(key));
            return None;
        }
        if is_gzip_file(&entry.path) {
            let _ = fs::remove_file(&entry.path);
            entries.remove(&file_stem(key));
            return None;
        }
        entry.last_used = SystemTime::now();
        touch(&entry.path, entry.last_used);
        Some(entry.path.clone())
    }

    pub fn contains(&self, key: &str) -> bool {
        self.entries
            .lock()
            .is_ok_and(|entries| entries.contains_key(&file_stem(key)))
    }

    /// `extension` without the dot, e.g. `png`.
    pub fn put(&self, key: &str, bytes: &[u8], extension: &str) -> Result<PathBuf> {
        let bytes = &*unpacked(bytes);
        let stem = file_stem(key);
        let path = self.directory.join(format!("{stem}.{extension}"));
        let temporary = self.directory.join(format!("{stem}.{TEMP_EXTENSION}"));
        fs::write(&temporary, bytes)?;
        fs::rename(&temporary, &path)?;
        let mut entries = self.entries.lock().map_err(|_| Error::Poisoned)?;
        if let Some(previous) = entries.get(&stem).filter(|entry| entry.path != path) {
            let _ = fs::remove_file(&previous.path);
        }
        entries.insert(
            stem.clone(),
            Entry {
                path: path.clone(),
                size: bytes.len() as u64,
                last_used: SystemTime::now(),
            },
        );
        self.evict(&mut entries, &stem);
        Ok(path)
    }

    pub fn total_bytes(&self) -> u64 {
        self.entries
            .lock()
            .map_or(0, |entries| entries.values().map(|entry| entry.size).sum())
    }

    fn evict(&self, entries: &mut HashMap<String, Entry>, keep: &str) {
        let mut total: u64 = entries.values().map(|entry| entry.size).sum();
        if total <= self.max_total_bytes {
            return;
        }
        let mut oldest: Vec<(String, SystemTime, u64)> = entries
            .iter()
            .filter(|(stem, _)| stem.as_str() != keep)
            .map(|(stem, entry)| (stem.clone(), entry.last_used, entry.size))
            .collect();
        oldest.sort_by_key(|(stem, last_used, _)| (*last_used, stem.clone()));
        for (stem, _, size) in oldest {
            if total <= self.max_total_bytes {
                break;
            }
            if let Some(entry) = entries.remove(&stem) {
                let _ = fs::remove_file(entry.path);
            }
            total -= size;
        }
    }
}

/// The Teams CDN sometimes answers with a gzipped picture although nobody asked for one.
fn unpacked(bytes: &[u8]) -> Cow<'_, [u8]> {
    if !bytes.starts_with(&GZIP_MAGIC) {
        return Cow::Borrowed(bytes);
    }
    let mut plain = Vec::new();
    match flate2::read::GzDecoder::new(bytes)
        .take(MAX_UNPACKED_BYTES)
        .read_to_end(&mut plain)
    {
        Ok(_) => Cow::Owned(plain),
        Err(_) => Cow::Borrowed(bytes),
    }
}

fn is_gzip_file(path: &Path) -> bool {
    let mut start = [0; GZIP_MAGIC.len()];
    fs::File::open(path)
        .and_then(|mut file| file.read_exact(&mut start))
        .is_ok_and(|()| start == GZIP_MAGIC)
}

fn touch(path: &Path, time: SystemTime) {
    if let Ok(file) = fs::OpenOptions::new().write(true).open(path) {
        let _ = file.set_modified(time);
    }
}

fn file_stem(key: &str) -> String {
    let hash = key.bytes().fold(FNV_OFFSET, |hash, byte| {
        (hash ^ u128::from(byte)).wrapping_mul(FNV_PRIME)
    });
    format!("{hash:032x}")
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;

    #[test]
    fn put_then_path_returns_the_same_file() {
        let directory = tempfile::tempdir().unwrap();
        let cache = ImageFileCache::open(directory.path(), 1000).unwrap();
        assert!(cache.path("k").is_none());
        let path = cache.put("k", b"abc", "png").unwrap();
        assert_eq!(fs::read(&path).unwrap(), b"abc");
        assert_eq!(cache.path("k"), Some(path));
        assert!(cache.contains("k"));
    }

    fn gzipped(bytes: &[u8]) -> Vec<u8> {
        let mut encoder = flate2::read::GzEncoder::new(bytes, flate2::Compression::default());
        let mut packed = Vec::new();
        encoder.read_to_end(&mut packed).unwrap();
        packed
    }

    #[test]
    fn a_picture_that_arrives_gzipped_is_saved_unpacked() {
        let directory = tempfile::tempdir().unwrap();
        let cache = ImageFileCache::open(directory.path(), 1000).unwrap();
        let path = cache.put("heart", &gzipped(b"picture"), "png").unwrap();
        assert_eq!(fs::read(path).unwrap(), b"picture");
    }

    #[test]
    fn a_picture_saved_gzipped_by_an_older_version_is_fetched_again() {
        let directory = tempfile::tempdir().unwrap();
        let file = directory.path().join(format!("{}.png", file_stem("heart")));
        fs::write(&file, gzipped(b"picture")).unwrap();
        let cache = ImageFileCache::open(directory.path(), 1000).unwrap();
        assert_eq!(cache.path("heart"), None);
        assert!(!cache.contains("heart"));
        assert!(!file.exists());
    }

    #[test]
    fn least_recently_used_files_go_first() {
        let directory = tempfile::tempdir().unwrap();
        let cache = ImageFileCache::open(directory.path(), 25).unwrap();
        let first = cache.put("a", &[0; 10], "png").unwrap();
        std::thread::sleep(Duration::from_millis(5));
        cache.put("b", &[0; 10], "png").unwrap();
        std::thread::sleep(Duration::from_millis(5));
        assert!(cache.path("a").is_some());
        std::thread::sleep(Duration::from_millis(5));
        cache.put("c", &[0; 10], "png").unwrap();
        assert!(cache.contains("a") && cache.contains("c"));
        assert!(!cache.contains("b"));
        assert!(first.exists());
        assert_eq!(cache.total_bytes(), 20);
    }

    #[test]
    fn an_oversized_new_file_is_kept_and_everything_else_evicted() {
        let directory = tempfile::tempdir().unwrap();
        let cache = ImageFileCache::open(directory.path(), 10).unwrap();
        cache.put("a", &[0; 5], "png").unwrap();
        cache.put("big", &[0; 50], "png").unwrap();
        assert!(cache.contains("big") && !cache.contains("a"));
    }

    #[test]
    fn reopening_indexes_existing_files_and_leaves_partial_writes_unindexed() {
        let directory = tempfile::tempdir().unwrap();
        let cache = ImageFileCache::open(directory.path(), 100).unwrap();
        let path = cache.put("k", b"abc", "jpg").unwrap();
        let partial = directory.path().join("x.part");
        fs::write(&partial, b"zz").unwrap();
        drop(cache);
        let reopened = ImageFileCache::open(directory.path(), 100).unwrap();
        assert_eq!(reopened.path("k"), Some(path));
        assert_eq!(reopened.total_bytes(), 3);
        assert!(partial.exists(), "the index never removes a partial write");
    }

    /// Another instance on the same folder can be between the write and the rename of its
    /// own partial file while this one indexes: the partial must survive the scan, so the
    /// owner's rename still succeeds and the completed download is not discarded.
    #[test]
    fn an_in_flight_partial_write_survives_the_index_scan() {
        let directory = tempfile::tempdir().unwrap();
        let cache = ImageFileCache::open(directory.path(), 100).unwrap();
        cache.put("k", b"abc", "jpg").unwrap();
        let partial = directory.path().join("x.part");
        fs::write(&partial, b"zz").unwrap();
        drop(cache);
        let _reopened = ImageFileCache::open(directory.path(), 100).unwrap();
        let published = directory.path().join("x.jpg");
        fs::rename(&partial, &published).unwrap();
        assert_eq!(fs::read(&published).unwrap(), b"zz");
    }

    #[test]
    fn one_folder_has_one_shared_index() {
        let directory = tempfile::tempdir().unwrap();
        let engine = ImageFileCache::shared(directory.path(), 100).unwrap();
        let lookup = ImageFileCache::shared(directory.path(), 100).unwrap();
        assert!(Arc::ptr_eq(&engine, &lookup));
        let path = engine.put("k", b"abc", "png").unwrap();
        assert_eq!(lookup.path("k"), Some(path), "a download is seen at once");
    }

    #[test]
    fn sharing_an_index_does_not_read_the_folder_again() {
        let directory = tempfile::tempdir().unwrap();
        let _first = ImageFileCache::shared(directory.path(), 100).unwrap();
        // A download on its way, as the engine writes it.
        let writing = directory.path().join("k.part");
        fs::write(&writing, b"zz").unwrap();
        let _second = ImageFileCache::shared(directory.path(), 100).unwrap();
        assert!(writing.exists(), "the download is left alone");
    }

    #[test]
    fn replacing_a_key_with_another_extension_removes_the_old_file() {
        let directory = tempfile::tempdir().unwrap();
        let cache = ImageFileCache::open(directory.path(), 100).unwrap();
        let old = cache.put("k", b"a", "png").unwrap();
        let new = cache.put("k", b"b", "jpg").unwrap();
        assert!(!old.exists() && new.exists());
    }
}
