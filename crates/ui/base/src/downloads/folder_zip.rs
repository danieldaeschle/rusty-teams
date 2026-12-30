//! Local archive preparation only. No Graph calls, picker or download-history
//! integration. The future caller must provide independently verified bytes
//! and keep its session/context current until publication.

use std::collections::{HashMap, HashSet};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

use unicode_general_category::{GeneralCategory, get_general_category};
use unicode_normalization::UnicodeNormalization;
use zip::{CompressionMethod, ZipWriter, write::SimpleFileOptions};

use super::{BulkDestination, PartFile};

pub mod bridge;

const MAX_ENTRIES: usize = 500;
const MAX_SELECTED_ROOTS: usize = 50;
const MAX_DEPTH: usize = 16;
// Initial supported archive size leaves ample room for local/central headers
// below the ZIP64 threshold. Increase only after actual large-file validation.
const MAX_BYTES: u64 = 3 * 1024 * 1024 * 1024;
const MAX_NAMES: usize = 100;
const MAX_PATH_BYTES: usize = 2048;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FolderZipKind {
    Folder,
    File { size: u64 },
}

#[derive(Clone, Debug)]
pub struct FolderZipEntry {
    pub id: String,
    pub components: Vec<String>,
    pub kind: FolderZipKind,
}

/// An immutable, complete, validated plan. Validation happens before staging
/// any filesystem object; the caller cannot inject a raw ZIP entry path.
pub struct FolderZipPlan {
    entries: Vec<FolderZipEntry>,
    total: u64,
    multiple: bool,
}

fn invalid() -> io::Error {
    io::Error::new(
        io::ErrorKind::InvalidData,
        "invalid folder archive plan or content",
    )
}

fn component_ok(name: &str) -> bool {
    if name.is_empty()
        || name.len() > 255
        || name.trim() != name
        || name.ends_with('.')
        || matches!(name, "." | "..")
        || name.chars().any(|c| {
            c.is_control()
                || get_general_category(c) == GeneralCategory::Format
                || matches!(c, '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|')
        })
    {
        return false;
    }
    let stem = name
        .split('.')
        .next()
        .unwrap_or("")
        .trim_end()
        .to_ascii_uppercase();
    !(matches!(
        stem.as_str(),
        "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$"
    ) || ["COM", "LPT"].iter().any(|p| {
        stem.strip_prefix(*p).is_some_and(|s| {
            matches!(
                s,
                "1" | "2" | "3" | "4" | "5" | "6" | "7" | "8" | "9" | "¹" | "²" | "³"
            )
        })
    }))
}

fn collision_key(name: &str) -> io::Result<String> {
    let normalized: String = name.nfkc().collect();
    if !component_ok(name) || !component_ok(&normalized) {
        return Err(invalid());
    }
    // A conservative cross-platform collision check, not a promise that
    // every conceivable extractor/filesystem has identical Unicode rules.
    let key: String = normalized
        .chars()
        .flat_map(char::to_uppercase)
        .nfkc()
        .collect();
    if !component_ok(&key) {
        return Err(invalid());
    }
    Ok(key)
}

impl FolderZipPlan {
    pub fn new(entries: Vec<FolderZipEntry>) -> io::Result<Self> {
        Self::validate(entries, None)
    }

    /// Explicit selection-only constructor. The frozen selected root identities
    /// must match the complete root set exactly. File-only selections continue
    /// to use the ordinary bulk download flow, not this archive.
    pub fn new_selection(
        entries: Vec<FolderZipEntry>,
        expected_root_ids: &[String],
    ) -> io::Result<Self> {
        Self::validate(entries, Some(expected_root_ids))
    }

    fn validate(
        mut entries: Vec<FolderZipEntry>,
        selection: Option<&[String]>,
    ) -> io::Result<Self> {
        if entries.is_empty() || entries.len() > MAX_ENTRIES {
            return Err(invalid());
        }
        let mut ids = HashSet::new();
        let mut names = HashSet::new();
        let mut paths = HashMap::new();
        let mut total = 0u64;
        for entry in &entries {
            if entry.id.is_empty()
                || entry.id.len() > 512
                || !entry
                    .id
                    .bytes()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'!' | b'-' | b'_'))
                || !ids.insert(entry.id.as_str())
                || entry.components.is_empty()
                || entry.components.len() > MAX_DEPTH
                || entry.components.iter().map(|p| p.len() + 1).sum::<usize>() > MAX_PATH_BYTES
            {
                return Err(invalid());
            }
            let key = entry
                .components
                .iter()
                .map(|c| collision_key(c))
                .collect::<io::Result<Vec<_>>>()?;
            if !names.insert(key)
                || paths
                    .insert(entry.components.as_slice(), entry.kind)
                    .is_some()
            {
                return Err(invalid());
            }
            if let FolderZipKind::File { size } = entry.kind {
                total = total
                    .checked_add(size)
                    .filter(|sum| *sum <= MAX_BYTES)
                    .ok_or_else(invalid)?;
            }
        }
        // Every raw parent must be an explicit directory. Preserve the
        // existing one-folder constructor; only an explicit selection may
        // approve multiple independent roots.
        let roots: Vec<_> = entries.iter().filter(|e| e.components.len() == 1).collect();
        if let Some(expected) = selection {
            if !(2..=MAX_SELECTED_ROOTS).contains(&expected.len())
                || expected.len() != roots.len()
                || !roots
                    .iter()
                    .any(|entry| entry.kind == FolderZipKind::Folder)
            {
                return Err(invalid());
            }
            let expected: HashSet<_> = expected.iter().map(String::as_str).collect();
            let observed: HashSet<_> = roots.iter().map(|entry| entry.id.as_str()).collect();
            if expected != observed {
                return Err(invalid());
            }
        } else if roots.len() != 1 || roots[0].kind != FolderZipKind::Folder {
            return Err(invalid());
        }
        for entry in &entries {
            if entry.components.len() > 1
                && paths.get(&entry.components[..entry.components.len() - 1])
                    != Some(&FolderZipKind::Folder)
            {
                return Err(invalid());
            }
        }
        // Parent-before-child canonical order. Preserve original names, never
        // sanitize/truncate inner paths or merge colliding entries.
        entries.sort_by(|a, b| a.components.cmp(&b.components));
        Ok(Self {
            entries,
            total,
            multiple: selection.is_some(),
        })
    }

    /// Preserve the root name and extension where possible, but respect the
    /// same byte and normalized-name constraints the publisher enforces on
    /// all platforms. Do not propose a default that the writer will reject.
    pub fn suggested_archive_name(&self) -> String {
        if self.multiple {
            return "Archive.zip".into();
        }
        let mut stem = self.entries[0].components[0].clone();
        loop {
            let candidate = format!("{}.zip", stem.trim_end_matches([' ', '.']));
            if !stem.is_empty() && collision_key(&candidate).is_ok() {
                return candidate;
            }
            if stem.pop().is_none() {
                return "Archive.zip".into();
            }
        }
    }

    pub fn total_file_bytes(&self) -> u64 {
        self.total
    }
}

fn check_cancel(cancelled: &AtomicBool) -> io::Result<()> {
    if cancelled.load(Ordering::Acquire) {
        Err(io::Error::new(
            io::ErrorKind::Interrupted,
            "folder archive cancelled",
        ))
    } else {
        Ok(())
    }
}

/// Write one new local ZIP through the existing guarded no-clobber publisher.
/// This synchronous primitive has no network or user-facing caller. A future
/// asynchronous orchestrator must bound its readers and overall time; this
/// function bounds emitted bytes, not a blocking reader's latency.
/// Positive source verification returns a check valid until local publication.
/// It must not retain credentials and must be safe to run on the blocking
/// writer. The check is evaluated before every no-clobber attempt.
pub type ZipPublicationCheck = Box<dyn Fn() -> bool + Send + Sync>;

pub fn write_folder_zip<R: Read>(
    plan: &FolderZipPlan,
    target: &Path,
    destination: BulkDestination,
    cancelled: &AtomicBool,
    mut open_file: impl FnMut(&FolderZipEntry) -> io::Result<R>,
    verify_before_publish: impl FnOnce() -> io::Result<ZipPublicationCheck>,
) -> io::Result<PathBuf> {
    check_cancel(cancelled)?;
    let name = target
        .file_name()
        .and_then(|n| n.to_str())
        .ok_or_else(invalid)?;
    collision_key(name)?;
    if !target
        .extension()
        .and_then(|n| n.to_str())
        .is_some_and(|n| n.eq_ignore_ascii_case("zip"))
    {
        return Err(invalid());
    }
    let mut part = PartFile::create_private_archive(target, destination)?;
    let mut total = 0u64;
    {
        let mut zip = ZipWriter::new(part.file.as_file_mut());
        let opts = SimpleFileOptions::default().compression_method(CompressionMethod::Stored);
        let mut buffer = vec![0u8; 64 * 1024];
        for entry in &plan.entries {
            check_cancel(cancelled)?;
            let path = entry.components.join("/");
            match entry.kind {
                FolderZipKind::Folder => {
                    zip.add_directory(path, opts.unix_permissions(0o700))
                        .map_err(|_| invalid())?;
                }
                FolderZipKind::File { size } => {
                    let mut reader = open_file(entry)?;
                    check_cancel(cancelled)?;
                    zip.start_file(path, opts.unix_permissions(0o600))
                        .map_err(|_| invalid())?;
                    let mut remaining = size;
                    while remaining != 0 {
                        check_cancel(cancelled)?;
                        let want = remaining.min(buffer.len() as u64) as usize;
                        let n = reader.read(&mut buffer[..want])?;
                        check_cancel(cancelled)?;
                        if n == 0 || n > want {
                            return Err(invalid());
                        }
                        zip.write_all(&buffer[..n])?;
                        remaining -= n as u64;
                        total = total
                            .checked_add(n as u64)
                            .filter(|sum| *sum <= plan.total)
                            .ok_or_else(invalid)?;
                    }
                    // Require an exact EOF, including empty files. Do not silently
                    // truncate a source whose bytes exceed the validated metadata.
                    check_cancel(cancelled)?;
                    if reader.read(&mut buffer[..1])? != 0 {
                        return Err(invalid());
                    }
                    check_cancel(cancelled)?;
                }
            }
        }
        if total != plan.total {
            return Err(invalid());
        }
        check_cancel(cancelled)?;
        zip.finish().map_err(|_| invalid())?;
    }
    check_cancel(cancelled)?;
    // The future owning async operation must positively verify the complete
    // remote manifest after the central directory has been written, even for
    // an empty folder. Channel closure or failure must return an error.
    let verified = verify_before_publish()?;
    check_cancel(cancelled)?;
    // No signed URL as origin metadata. Bound name attempts and recheck
    // cancellation before each no-replace call. Publication remains cooperative,
    // not atomic with cancellation or a malicious directory swap.
    part.finish_with_mark_guarded(
        true,
        |path| super::mark_internet(path, None),
        Some(MAX_NAMES),
        || {
            check_cancel(cancelled)?;
            if !verified() {
                return Err(io::Error::new(
                    io::ErrorKind::Interrupted,
                    "folder archive context changed",
                ));
            }
            check_cancel(cancelled)
        },
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{fs, io::Cursor};
    use zip::ZipArchive;

    fn write_folder_zip<R: Read>(
        plan: &FolderZipPlan,
        target: &Path,
        destination: BulkDestination,
        cancelled: &AtomicBool,
        open_file: impl FnMut(&FolderZipEntry) -> io::Result<R>,
    ) -> io::Result<PathBuf> {
        super::write_folder_zip(plan, target, destination, cancelled, open_file, || {
            Ok(Box::new(|| true))
        })
    }

    fn entry(id: &str, path: &[&str], kind: FolderZipKind) -> FolderZipEntry {
        FolderZipEntry {
            id: id.into(),
            components: path.iter().map(|s| (*s).into()).collect(),
            kind,
        }
    }

    fn fixture() -> FolderZipPlan {
        FolderZipPlan::new(vec![
            entry(
                "file",
                &["Archive", "Nested", "Résumé.txt"],
                FolderZipKind::File { size: 3 },
            ),
            entry("root", &["Archive"], FolderZipKind::Folder),
            entry("nested", &["Archive", "Nested"], FolderZipKind::Folder),
            entry("empty", &["Archive", "Vide"], FolderZipKind::Folder),
            entry(
                "zero",
                &["Archive", "zero.txt"],
                FolderZipKind::File { size: 0 },
            ),
        ])
        .unwrap()
    }

    fn no_parts(directory: &Path) {
        assert!(
            fs::read_dir(directory).unwrap().all(|e| !e
                .unwrap()
                .file_name()
                .to_string_lossy()
                .ends_with(".part"))
        );
    }

    fn selection_entries() -> Vec<FolderZipEntry> {
        vec![
            entry("alpha", &["Alpha"], FolderZipKind::Folder),
            entry("nested", &["Alpha", "Empty"], FolderZipKind::Folder),
            entry(
                "inner",
                &["Alpha", "Inner.txt"],
                FolderZipKind::File { size: 2 },
            ),
            entry("beta", &["Beta"], FolderZipKind::Folder),
            entry("direct", &["Z.txt"], FolderZipKind::File { size: 3 }),
        ]
    }

    fn selected_ids() -> Vec<String> {
        ["alpha", "beta", "direct"]
            .into_iter()
            .map(str::to_owned)
            .collect()
    }

    #[test]
    fn selected_zip_preserves_independent_roots_and_no_clobber() {
        let entries = selection_entries();
        assert!(FolderZipPlan::new(entries.clone()).is_err());
        let plan = FolderZipPlan::new_selection(entries, &selected_ids()).unwrap();
        assert_eq!(plan.suggested_archive_name(), "Archive.zip");
        assert_eq!(plan.total_file_bytes(), 5);
        let directory = tempfile::tempdir().unwrap();
        let target = directory.path().join(plan.suggested_archive_name());
        fs::write(&target, b"existing").unwrap();
        let path = write_folder_zip(
            &plan,
            &target,
            BulkDestination::confirm(directory.path()).unwrap(),
            &AtomicBool::new(false),
            |entry| {
                Ok(Cursor::new(match entry.id.as_str() {
                    "direct" => b"xyz".to_vec(),
                    "inner" => b"ab".to_vec(),
                    _ => panic!("unexpected source"),
                }))
            },
        )
        .unwrap();
        assert_ne!(path, target);
        assert_eq!(fs::read(&target).unwrap(), b"existing");
        let mut zip = ZipArchive::new(fs::File::open(path).unwrap()).unwrap();
        assert_eq!(zip.len(), 5);
        for folder in ["Alpha/", "Alpha/Empty/", "Beta/"] {
            assert!(zip.by_name(folder).unwrap().is_dir());
        }
        let mut bytes = Vec::new();
        zip.by_name("Z.txt")
            .unwrap()
            .read_to_end(&mut bytes)
            .unwrap();
        assert_eq!(bytes, b"xyz");
        bytes.clear();
        zip.by_name("Alpha/Inner.txt")
            .unwrap()
            .read_to_end(&mut bytes)
            .unwrap();
        assert_eq!(bytes, b"ab");
        no_parts(directory.path());
    }

    #[test]
    fn selected_zip_rejects_unapproved_collision_missing_parent_and_aggregate_size() {
        let ids = selected_ids();
        for bad in [
            vec!["alpha".into(), "beta".into(), "unapproved".into()],
            vec!["alpha".into(), "alpha".into(), "direct".into()],
            vec!["alpha".into(), "beta".into()],
        ] {
            assert!(FolderZipPlan::new_selection(selection_entries(), &bad).is_err());
        }
        let mut entries = selection_entries();
        entries[3].components = vec!["ALPHA".into()];
        assert!(FolderZipPlan::new_selection(entries, &ids).is_err());
        let mut entries = selection_entries();
        entries[1].components = vec!["Z.txt".into(), "Child".into()];
        assert!(FolderZipPlan::new_selection(entries, &ids).is_err());
        let mut entries = selection_entries();
        entries[2].kind = FolderZipKind::File { size: MAX_BYTES };
        assert!(FolderZipPlan::new_selection(entries, &ids).is_err());
        let mut entries = selection_entries();
        entries[3].components = vec!["Ａlpha".into()];
        assert!(FolderZipPlan::new_selection(entries, &ids).is_err());
    }

    #[test]
    fn selected_zip_last_file_failure_never_publishes_any_archive() {
        let plan = FolderZipPlan::new_selection(selection_entries(), &selected_ids()).unwrap();
        let directory = tempfile::tempdir().unwrap();
        let target = directory.path().join("Archive.zip");
        let reached = AtomicBool::new(false);
        let result = super::write_folder_zip(
            &plan,
            &target,
            BulkDestination::confirm(directory.path()).unwrap(),
            &AtomicBool::new(false),
            |entry| {
                if entry.id == "direct" {
                    assert!(reached.load(Ordering::Acquire));
                    Err(io::Error::other("last file failed"))
                } else {
                    reached.store(true, Ordering::Release);
                    Ok(Cursor::new(b"ab".to_vec()))
                }
            },
            || panic!("failed archive must not reach publication gate"),
        );
        assert!(result.is_err());
        assert!(!target.exists());
        no_parts(directory.path());
    }

    #[test]
    fn folder_zip_preserves_exact_hierarchy_and_never_clobbers() {
        let directory = tempfile::tempdir().unwrap();
        let target = directory.path().join("Archive.zip");
        let approved = BulkDestination::confirm(directory.path()).unwrap();
        fs::write(&target, b"existing").unwrap();
        let path = write_folder_zip(
            &fixture(),
            &target,
            approved,
            &AtomicBool::new(false),
            |entry| {
                Ok(Cursor::new(if entry.id == "file" {
                    b"abc".to_vec()
                } else {
                    Vec::new()
                }))
            },
        )
        .unwrap();
        assert_ne!(path, target);
        assert_eq!(fs::read(&target).unwrap(), b"existing");
        no_parts(directory.path());
        let mut zip = ZipArchive::new(fs::File::open(path).unwrap()).unwrap();
        assert_eq!(zip.len(), 5);
        assert!(zip.by_name("Archive/Vide/").unwrap().is_dir());
        assert!(zip.by_name("Archive/Nested/").unwrap().is_dir());
        assert_eq!(zip.by_name("Archive/zero.txt").unwrap().size(), 0);
        let mut bytes = Vec::new();
        zip.by_name("Archive/Nested/Résumé.txt")
            .unwrap()
            .read_to_end(&mut bytes)
            .unwrap();
        assert_eq!(bytes, b"abc");
    }

    #[test]
    fn folder_zip_rejects_unsafe_names_aliases_and_missing_parents() {
        for name in [
            "..",
            ".",
            "",
            "a/b",
            "a\\b",
            "CON.txt",
            "com¹.txt",
            "x:secret",
            "x\u{202e}txt",
            "x\u{200b}",
            "trailing.",
            "trailing ",
            "ＣＯＮ.txt",
            "x／y",
            "x：y",
        ] {
            assert!(
                FolderZipPlan::new(vec![
                    entry("r", &["Archive"], FolderZipKind::Folder),
                    entry("f", &["Archive", name], FolderZipKind::File { size: 0 }),
                ])
                .is_err(),
                "{name:?}"
            );
        }
        for (one, two) in [
            ("Report", "report"),
            ("Résumé", "Re\u{301}sume\u{301}"),
            ("straße", "STRASSE"),
        ] {
            assert!(
                FolderZipPlan::new(vec![
                    entry("r", &["Archive"], FolderZipKind::Folder),
                    entry("a", &["Archive", one], FolderZipKind::Folder),
                    entry("b", &["Archive", two], FolderZipKind::File { size: 0 }),
                ])
                .is_err()
            );
        }
        assert!(
            FolderZipPlan::new(vec![
                entry("r", &["Archive"], FolderZipKind::Folder),
                entry(
                    "f",
                    &["Archive", "Missing", "x"],
                    FolderZipKind::File { size: 0 }
                ),
            ])
            .is_err()
        );
        assert!(
            FolderZipPlan::new(vec![
                entry("r", &["Archive"], FolderZipKind::Folder),
                entry(
                    "f",
                    &["Archive", "x"],
                    FolderZipKind::File {
                        size: MAX_BYTES + 1
                    }
                ),
            ])
            .is_err()
        );
    }

    #[test]
    fn folder_zip_short_long_read_error_or_cancel_never_publish() {
        let directory = tempfile::tempdir().unwrap();
        let target = directory.path().join("Archive.zip");
        for bytes in [b"ab".to_vec(), b"abcd".to_vec()] {
            let approved = BulkDestination::confirm(directory.path()).unwrap();
            assert!(
                write_folder_zip(
                    &fixture(),
                    &target,
                    approved,
                    &AtomicBool::new(false),
                    |_| Ok(Cursor::new(bytes.clone()))
                )
                .is_err()
            );
            assert!(!target.exists());
            no_parts(directory.path());
        }
        let approved = BulkDestination::confirm(directory.path()).unwrap();
        assert!(
            write_folder_zip(
                &fixture(),
                &target,
                approved,
                &AtomicBool::new(false),
                |_| -> io::Result<Cursor<Vec<u8>>> {
                    Err(io::Error::other("synthetic read error"))
                }
            )
            .is_err()
        );
        assert!(!target.exists());
        no_parts(directory.path());

        struct CancelOnEof<'a>(&'a AtomicBool, Cursor<Vec<u8>>);
        impl Read for CancelOnEof<'_> {
            fn read(&mut self, bytes: &mut [u8]) -> io::Result<usize> {
                let read = self.1.read(bytes)?;
                if read == 0 {
                    self.0.store(true, Ordering::Release);
                }
                Ok(read)
            }
        }
        let cancel = AtomicBool::new(false);
        let approved = BulkDestination::confirm(directory.path()).unwrap();
        assert!(
            write_folder_zip(&fixture(), &target, approved, &cancel, |_| Ok(CancelOnEof(
                &cancel,
                Cursor::new(b"abc".to_vec())
            )))
            .is_err()
        );
        assert!(!target.exists());
        no_parts(directory.path());
    }

    #[test]
    fn folder_zip_mid_read_failure_never_reaches_gate() {
        struct Broken(bool);
        impl Read for Broken {
            fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
                if self.0 {
                    return Err(io::Error::other("synthetic read failure"));
                }
                self.0 = true;
                buf[0] = b'a';
                Ok(1)
            }
        }
        let directory = tempfile::tempdir().unwrap();
        let target = directory.path().join("Archive.zip");
        let verified = AtomicBool::new(false);
        assert!(
            super::write_folder_zip(
                &fixture(),
                &target,
                BulkDestination::confirm(directory.path()).unwrap(),
                &AtomicBool::new(false),
                |_| Ok(Broken(false)),
                || {
                    verified.store(true, Ordering::Release);
                    Ok(Box::new(|| true))
                }
            )
            .is_err()
        );
        assert!(!verified.load(Ordering::Acquire));
        assert!(!target.exists());
        no_parts(directory.path());
    }

    #[test]
    fn folder_zip_suggested_name_preserves_extension_and_byte_limit() {
        for root in ["a".repeat(255), "é".repeat(127), "ß".repeat(127)] {
            let plan =
                FolderZipPlan::new(vec![entry("r", &[&root], FolderZipKind::Folder)]).unwrap();
            let suggested = plan.suggested_archive_name();
            assert!(suggested.ends_with(".zip") && suggested.len() <= 255);
            assert!(collision_key(&suggested).is_ok());
        }
    }

    #[test]
    fn folder_zip_rechecks_publication_context_at_claim() {
        let directory = tempfile::tempdir().unwrap();
        let target = directory.path().join("Archive.zip");
        let plan =
            FolderZipPlan::new(vec![entry("r", &["Archive"], FolderZipKind::Folder)]).unwrap();
        let checks = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let captured = checks.clone();
        let result = super::write_folder_zip(
            &plan,
            &target,
            BulkDestination::confirm(directory.path()).unwrap(),
            &AtomicBool::new(false),
            |_| -> io::Result<Cursor<Vec<u8>>> { panic!("no file") },
            move || {
                Ok(Box::new(move || {
                    captured.fetch_add(1, Ordering::AcqRel) == 0
                }))
            },
        );
        assert!(result.is_err());
        assert!(checks.load(Ordering::Acquire) >= 2);
        assert!(!target.exists());
        no_parts(directory.path());
    }

    #[test]
    fn folder_zip_requires_final_gate_even_for_empty_folder() {
        let directory = tempfile::tempdir().unwrap();
        let target = directory.path().join("Archive.zip");
        let plan =
            FolderZipPlan::new(vec![entry("r", &["Archive"], FolderZipKind::Folder)]).unwrap();
        let mut verified = false;
        let result = super::write_folder_zip(
            &plan,
            &target,
            BulkDestination::confirm(directory.path()).unwrap(),
            &AtomicBool::new(false),
            |_| -> io::Result<Cursor<Vec<u8>>> { panic!("no file") },
            || {
                verified = true;
                assert!(!target.exists());
                Err(io::Error::other("remote verification failed"))
            },
        );
        assert!(verified && result.is_err());
        assert!(!target.exists());
        no_parts(directory.path());
        let path = write_folder_zip(
            &plan,
            &target,
            BulkDestination::confirm(directory.path()).unwrap(),
            &AtomicBool::new(false),
            |_| -> io::Result<Cursor<Vec<u8>>> { panic!("no file") },
        )
        .unwrap();
        let mut zip = ZipArchive::new(fs::File::open(&path).unwrap()).unwrap();
        assert_eq!(zip.len(), 1);
        assert!(zip.by_name("Archive/").unwrap().is_dir());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(fs::metadata(path).unwrap().permissions().mode() & 0o077, 0);
        }
        #[cfg(windows)]
        super::super::private_archive_windows::check(&fs::File::open(&path).unwrap()).unwrap();
    }

    #[test]
    fn folder_zip_final_gate_cancellation_and_late_target_appearance() {
        let directory = tempfile::tempdir().unwrap();
        let target = directory.path().join("Archive.zip");
        let plan =
            FolderZipPlan::new(vec![entry("r", &["Archive"], FolderZipKind::Folder)]).unwrap();
        let cancel = AtomicBool::new(false);
        let result = super::write_folder_zip(
            &plan,
            &target,
            BulkDestination::confirm(directory.path()).unwrap(),
            &cancel,
            |_| -> io::Result<Cursor<Vec<u8>>> { panic!("no file") },
            || {
                cancel.store(true, Ordering::Release);
                Ok(Box::new(|| true))
            },
        );
        assert!(result.is_err() && !target.exists());
        no_parts(directory.path());
        cancel.store(false, Ordering::Release);
        let path = super::write_folder_zip(
            &plan,
            &target,
            BulkDestination::confirm(directory.path()).unwrap(),
            &cancel,
            |_| -> io::Result<Cursor<Vec<u8>>> { panic!("no file") },
            || {
                fs::write(&target, b"competitor")?;
                Ok(Box::new(|| true))
            },
        )
        .unwrap();
        assert_ne!(path, target);
        assert_eq!(fs::read(&target).unwrap(), b"competitor");
        no_parts(directory.path());
    }

    #[test]
    fn folder_zip_late_directory_swap_and_bounded_names_fail_closed() {
        let directory = tempfile::tempdir().unwrap();
        let approved_path = directory.path().join("approved");
        fs::create_dir(&approved_path).unwrap();
        let target = approved_path.join("Archive.zip");
        let moved = directory.path().join("moved");
        let plan =
            FolderZipPlan::new(vec![entry("r", &["Archive"], FolderZipKind::Folder)]).unwrap();
        assert!(
            super::write_folder_zip(
                &plan,
                &target,
                BulkDestination::confirm(&approved_path).unwrap(),
                &AtomicBool::new(false),
                |_| -> io::Result<Cursor<Vec<u8>>> { panic!("no file") },
                || {
                    fs::rename(&approved_path, &moved)?;
                    fs::create_dir(&approved_path)?;
                    Ok(Box::new(|| true))
                }
            )
            .is_err()
        );
        assert!(!target.exists() && !moved.join("Archive.zip").exists());
        no_parts(&approved_path);
        // Existing PartFile limitation: a move of the original directory can
        // orphan the old .part; never remove a guessed file in a new directory.
        for n in 0..MAX_NAMES {
            fs::write(
                target.with_file_name(super::super::numbered_os_name(
                    target.file_name().unwrap(),
                    n,
                )),
                b"existing",
            )
            .unwrap();
        }
        assert!(
            write_folder_zip(
                &plan,
                &target,
                BulkDestination::confirm(&approved_path).unwrap(),
                &AtomicBool::new(false),
                |_| -> io::Result<Cursor<Vec<u8>>> { panic!("no file") }
            )
            .is_err()
        );
        assert_eq!(fs::read_dir(&approved_path).unwrap().count(), MAX_NAMES);
        no_parts(&approved_path);
    }

    #[test]
    fn folder_zip_destination_replacement_is_rejected() {
        let directory = tempfile::tempdir().unwrap();
        let approved_path = directory.path().join("approved");
        fs::create_dir(&approved_path).unwrap();
        let target = approved_path.join("Archive.zip");
        let approved = BulkDestination::confirm(&approved_path).unwrap();
        fs::rename(&approved_path, directory.path().join("original")).unwrap();
        fs::create_dir(&approved_path).unwrap();
        assert!(
            write_folder_zip(
                &fixture(),
                &target,
                approved,
                &AtomicBool::new(false),
                |_| Ok(Cursor::new(b"abc".to_vec()))
            )
            .is_err()
        );
        assert!(!target.exists());
        no_parts(&approved_path);
    }
}
