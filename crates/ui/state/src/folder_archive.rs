//! Folder archive adapter: freeze a single folder or explicit selection and bind
//! its immutable plan to the original engine, or the synthetic demo library.
//! The caller owns the picker, org/window cancellation and history entry.

use std::{
    collections::{HashSet, VecDeque},
    io,
    path::PathBuf,
    sync::{
        Arc, Weak,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

use app_base::downloads::BulkDestination;
use app_base::downloads::folder_zip::bridge::{
    FolderZipBridgeError, FolderZipSource, download_folder_zip_with_stopping,
};
use app_base::downloads::folder_zip::{
    FolderZipEntry, FolderZipKind, FolderZipPlan, ZipPublicationCheck,
};
use app_demo::demo_library::DemoLibrary;
use teams_core::{
    DriveEntry, DriveFolder, FolderDownloadApiError, FolderDownloadError, FolderDownloadOperation,
    LibraryFolderManifest, LibraryManifestKind, LibrarySelectedArchiveContext,
    PreparedSelectedLibraryArchive, SelectedArchiveGuard,
};
use tokio::time::Instant;

use crate::backend::Engine;

const ARCHIVE_DEADLINE: Duration = Duration::from_secs(15 * 60);
const MAX_NODES: usize = 500;
const MAX_SELECTED_ROOTS: usize = 50;
const MAX_DEPTH: usize = 16;

#[derive(Debug)]
pub enum FolderArchiveError {
    Prepare(FolderDownloadApiError),
    Plan(io::Error),
    Stopped,
    Save(FolderZipBridgeError<FolderDownloadError>),
    DemoSave(FolderZipBridgeError<&'static str>),
}

enum Backend {
    Work {
        engine: Weak<Engine>,
        manifest: LibraryFolderManifest,
    },
    Selected(PreparedSelectedLibraryArchive),
    Demo,
}

/// This plan is valid only for the original selected folder and engine.
/// The UI must additionally validate the frozen selection/generation and
/// original organization visibility before choosing and confirming a target.
pub struct PreparedFolderArchive {
    backend: Backend,
    plan: FolderZipPlan,
    files: usize,
    bytes: u64,
}

impl PreparedFolderArchive {
    pub fn file_count(&self) -> usize {
        self.files
    }
    pub fn total_bytes(&self) -> u64 {
        self.bytes
    }
    pub fn suggested_name(&self) -> String {
        self.plan.suggested_archive_name()
    }
    pub fn matches(&self, demo: bool, engine: Option<&Arc<Engine>>) -> bool {
        match &self.backend {
            Backend::Demo => demo,
            Backend::Selected(prepared) => {
                !demo && engine.is_some_and(|engine| prepared.matches(engine))
            }
            Backend::Work {
                engine: original, ..
            } => {
                !demo
                    && original
                        .upgrade()
                        .zip(engine)
                        .is_some_and(|(original, current)| Arc::ptr_eq(&original, current))
            }
        }
    }

    pub async fn prepare_work(
        engine: &Arc<Engine>,
        parent: &DriveFolder,
        listed: &DriveEntry,
        cancelled: &AtomicBool,
    ) -> Result<Self, FolderArchiveError> {
        if cancelled.load(Ordering::Acquire) {
            return Err(FolderArchiveError::Stopped);
        }
        let manifest = engine
            .prepare_folder_download(parent, listed, cancelled)
            .await
            .map_err(FolderArchiveError::Prepare)?
            .ok_or(FolderArchiveError::Stopped)?;
        let entries = manifest
            .entries()
            .iter()
            .map(|e| FolderZipEntry {
                id: e.id.clone(),
                components: e.components.clone(),
                kind: match e.kind {
                    LibraryManifestKind::Folder => FolderZipKind::Folder,
                    LibraryManifestKind::File { size } => FolderZipKind::File { size },
                },
            })
            .collect();
        Self::from_entries(
            Backend::Work {
                engine: Arc::downgrade(engine),
                manifest,
            },
            entries,
            None,
        )
    }

    pub async fn prepare_work_selection(
        context: LibrarySelectedArchiveContext,
        cancelled: &AtomicBool,
    ) -> Result<Self, FolderArchiveError> {
        let prepared = context
            .prepare(cancelled)
            .await
            .map_err(FolderArchiveError::Prepare)?
            .ok_or(FolderArchiveError::Stopped)?;
        let entries = prepared
            .manifest()
            .entries()
            .iter()
            .map(|e| FolderZipEntry {
                id: e.id.clone(),
                components: e.components.clone(),
                kind: match e.kind {
                    LibraryManifestKind::Folder => FolderZipKind::Folder,
                    LibraryManifestKind::File { size } => FolderZipKind::File { size },
                },
            })
            .collect();
        let roots = prepared.root_ids().to_vec();
        let plan = Self::from_entries(Backend::Selected(prepared), entries, Some(&roots))?;
        let Backend::Selected(prepared) = &plan.backend else {
            unreachable!()
        };
        if cancelled.load(Ordering::Acquire) || !prepared.guard().is_current() {
            return Err(FolderArchiveError::Stopped);
        }
        Ok(plan)
    }

    /// Demo bytes are explicitly synthetic, based on the actual demo library
    /// hierarchy and displayed sizes. No cloud requests or real files.
    pub fn prepare_demo(
        library: &DemoLibrary,
        parent: &DriveFolder,
        listed: &DriveEntry,
    ) -> Result<Self, FolderArchiveError> {
        if !listed.is_folder() {
            return Err(FolderArchiveError::Plan(io::Error::other(
                "invalid demo folder",
            )));
        }
        let entries = Self::demo_entries(library, parent, std::slice::from_ref(listed))?;
        Self::from_entries(Backend::Demo, entries, None)
    }

    pub fn prepare_demo_selection(
        library: &DemoLibrary,
        parent: &DriveFolder,
        listed: &[DriveEntry],
    ) -> Result<Self, FolderArchiveError> {
        if !(2..=MAX_SELECTED_ROOTS).contains(&listed.len())
            || !listed.iter().any(DriveEntry::is_folder)
        {
            return Err(FolderArchiveError::Plan(io::Error::other(
                "invalid demo selection",
            )));
        }
        let entries = Self::demo_entries(library, parent, listed)?;
        // The shared breadth-first scan emits each directly selected root
        // before any descendants. Demo IDs are synthetic local-only.
        let roots = (0..listed.len())
            .map(|i| format!("demo-{i}"))
            .collect::<Vec<_>>();
        Self::from_entries(Backend::Demo, entries, Some(&roots))
    }

    fn demo_entries(
        library: &DemoLibrary,
        parent: &DriveFolder,
        listed: &[DriveEntry],
    ) -> Result<Vec<FolderZipEntry>, FolderArchiveError> {
        let invalid = || FolderArchiveError::Plan(io::Error::other("invalid demo folder"));
        let current = library.children(&parent.item_id);
        if listed.is_empty()
            || listed.iter().any(|entry| {
                parent.drive_id != entry.drive_id
                    || entry.parent_item_id.as_deref() != Some(parent.item_id.as_str())
                    || !current.iter().any(|actual| actual == entry)
            })
        {
            return Err(invalid());
        }
        let mut pending = listed
            .iter()
            .map(|entry| (entry.clone(), vec![entry.name.clone()]))
            .collect::<VecDeque<_>>();
        let mut ids = HashSet::from([parent.item_id.clone()]);
        let mut entries = Vec::new();
        while let Some((entry, components)) = pending.pop_front() {
            if entries.len() >= MAX_NODES
                || components.len() > MAX_DEPTH
                || entry.drive_id != parent.drive_id
                || !ids.insert(entry.id.clone())
            {
                return Err(invalid());
            }
            let kind = if entry.is_folder() {
                let children = library.children(&entry.id);
                if children.len() != entry.child_count.unwrap_or(0) as usize
                    || entries.len() + pending.len() + children.len() >= MAX_NODES
                {
                    return Err(invalid());
                }
                for child in children {
                    if child.parent_item_id.as_deref() != Some(entry.id.as_str()) {
                        return Err(invalid());
                    }
                    let mut path = components.clone();
                    path.push(child.name.clone());
                    pending.push_back((child, path));
                }
                FolderZipKind::Folder
            } else {
                FolderZipKind::File { size: entry.size }
            };
            // Demo IDs contain names/spaces; use local opaque IDs, not
            // SharePoint IDs, and never turn them into a remote request.
            entries.push(FolderZipEntry {
                id: format!("demo-{}", entries.len()),
                components,
                kind,
            });
        }
        Ok(entries)
    }

    fn from_entries(
        backend: Backend,
        entries: Vec<FolderZipEntry>,
        roots: Option<&[String]>,
    ) -> Result<Self, FolderArchiveError> {
        let files = entries
            .iter()
            .filter(|e| matches!(e.kind, FolderZipKind::File { .. }))
            .count();
        let plan = match roots {
            Some(roots) => FolderZipPlan::new_selection(entries, roots),
            None => FolderZipPlan::new(entries),
        }
        .map_err(FolderArchiveError::Plan)?;
        let bytes = plan.total_file_bytes();
        Ok(Self {
            backend,
            plan,
            files,
            bytes,
        })
    }

    /// Use the same shared cancellation flag for Graph operation and blocking
    /// local publisher. The source remains alive through worker join, so the
    /// weak positive receipt cannot outlive the operation. No automatic retry.
    pub async fn save(
        self,
        demo: bool,
        engine: Option<&Arc<Engine>>,
        target: PathBuf,
        destination: BulkDestination,
        cancelled: Arc<AtomicBool>,
        progress: impl FnMut(u64, u64) + Send,
    ) -> Result<PathBuf, FolderArchiveError> {
        self.save_with_stopping(
            demo,
            engine,
            target,
            destination,
            cancelled,
            progress,
            || {},
        )
        .await
    }

    pub async fn save_with_stopping(
        self,
        demo: bool,
        engine: Option<&Arc<Engine>>,
        target: PathBuf,
        destination: BulkDestination,
        cancelled: Arc<AtomicBool>,
        progress: impl FnMut(u64, u64) + Send,
        on_stopping: impl FnMut() + Send,
    ) -> Result<PathBuf, FolderArchiveError> {
        if !self.matches(demo, engine) || cancelled.load(Ordering::Acquire) {
            return Err(FolderArchiveError::Stopped);
        }
        let deadline = Instant::now() + ARCHIVE_DEADLINE;
        match self.backend {
            Backend::Work { manifest, .. } => {
                let engine = engine.ok_or(FolderArchiveError::Stopped)?;
                let operation = engine
                    .folder_download_operation(&manifest, &cancelled)
                    .map_err(FolderArchiveError::Prepare)?;
                // Both borrows remain in this owning async call until the
                // worker finishes; only a non-owning receipt crosses threads.
                download_folder_zip_with_stopping(
                    self.plan,
                    target,
                    destination,
                    cancelled.clone(),
                    deadline,
                    WorkSource {
                        operation,
                        selected: None,
                    },
                    progress,
                    on_stopping,
                )
                .await
                .map_err(FolderArchiveError::Save)
            }
            Backend::Selected(prepared) => {
                let engine = engine.ok_or(FolderArchiveError::Stopped)?;
                if !prepared.matches(engine) {
                    return Err(FolderArchiveError::Stopped);
                }
                let operation = engine
                    .folder_download_operation(prepared.manifest(), &cancelled)
                    .map_err(FolderArchiveError::Prepare)?;
                download_folder_zip_with_stopping(
                    self.plan,
                    target,
                    destination,
                    cancelled.clone(),
                    deadline,
                    WorkSource {
                        operation,
                        selected: Some(prepared.guard()),
                    },
                    progress,
                    on_stopping,
                )
                .await
                .map_err(FolderArchiveError::Save)
            }
            Backend::Demo => download_folder_zip_with_stopping(
                self.plan,
                target,
                destination,
                cancelled,
                deadline,
                DemoSource { remaining: None },
                progress,
                on_stopping,
            )
            .await
            .map_err(FolderArchiveError::DemoSave),
        }
    }
}

struct WorkSource<'a> {
    operation: FolderDownloadOperation<'a>,
    selected: Option<SelectedArchiveGuard>,
}
impl WorkSource<'_> {
    fn check_selection(&self) -> Result<(), FolderDownloadError> {
        if self
            .selected
            .as_ref()
            .is_none_or(SelectedArchiveGuard::is_current)
        {
            Ok(())
        } else {
            Err(FolderDownloadError::Stopped)
        }
    }
}
impl FolderZipSource for WorkSource<'_> {
    type Error = FolderDownloadError;
    async fn open(&mut self, entry: &FolderZipEntry) -> Result<(), Self::Error> {
        self.check_selection()?;
        self.operation.open_file(&entry.id).await?;
        self.check_selection()
    }
    async fn next_chunk(&mut self) -> Result<Option<Vec<u8>>, Self::Error> {
        self.check_selection()?;
        let chunk = self.operation.read_next().await?;
        self.check_selection()?;
        Ok(chunk)
    }
    async fn verify_final(&mut self) -> Result<ZipPublicationCheck, Self::Error> {
        self.check_selection()?;
        self.operation.verify_before_publish().await?;
        self.check_selection()?;
        let receipt = self
            .operation
            .publication_guard()
            .ok_or(FolderDownloadError::Stopped)?;
        let selected = self.selected.clone();
        Ok(Box::new(move || {
            receipt.is_current()
                && selected
                    .as_ref()
                    .is_none_or(SelectedArchiveGuard::is_current)
        }))
    }
    fn is_current(&self) -> bool {
        self.operation.is_current() && self.check_selection().is_ok()
    }
}

struct DemoSource {
    remaining: Option<u64>,
}
impl FolderZipSource for DemoSource {
    type Error = &'static str;
    async fn open(&mut self, entry: &FolderZipEntry) -> Result<(), Self::Error> {
        if self.remaining.is_some() {
            return Err("demo file already open");
        }
        let FolderZipKind::File { size } = entry.kind else {
            return Err("not a demo file");
        };
        self.remaining = Some(size);
        Ok(())
    }
    async fn next_chunk(&mut self) -> Result<Option<Vec<u8>>, Self::Error> {
        let remaining = self.remaining.ok_or("no demo file")?;
        if remaining == 0 {
            self.remaining = None;
            return Ok(None);
        }
        let count = remaining.min(64 * 1024) as usize;
        self.remaining = Some(remaining - count as u64);
        // Generated demo-only bytes, not a purported Office document.
        let pattern = b"Rusty Teams synthetic demo file\n";
        Ok(Some(
            (0..count).map(|i| pattern[i % pattern.len()]).collect(),
        ))
    }
    async fn verify_final(&mut self) -> Result<ZipPublicationCheck, Self::Error> {
        if self.remaining.is_some() {
            return Err("unfinished demo file");
        }
        Ok(Box::new(|| true))
    }
    fn is_current(&self) -> bool {
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[tokio::test]
    async fn selected_archive_demo_actual_multiple_roots_and_direct_file() {
        let mut demo = DemoLibrary::default();
        let root = demo.root("demo-channel", "General");
        let listed = demo.children(&root.id);
        let selected = listed
            .iter()
            .filter(|entry| {
                matches!(
                    entry.name.as_str(),
                    "Specs" | "Meeting notes" | "Postmortem-Draft.docx"
                )
            })
            .cloned()
            .collect::<Vec<_>>();
        assert_eq!(selected.len(), 3);
        let prepared =
            PreparedFolderArchive::prepare_demo_selection(&demo, &root.folder(), &selected)
                .unwrap();
        assert_eq!(prepared.file_count(), 6);
        assert_eq!(prepared.total_bytes(), 1_332_100);
        assert_eq!(prepared.suggested_name(), "Archive.zip");
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("Archive.zip");
        fs::write(&target, b"existing").unwrap();
        let saved = prepared
            .save(
                true,
                None,
                target.clone(),
                BulkDestination::confirm(dir.path()).unwrap(),
                Arc::new(AtomicBool::new(false)),
                |_, _| {},
            )
            .await
            .unwrap();
        assert_ne!(saved, target);
        assert_eq!(fs::read(&target).unwrap(), b"existing");
        let bytes = fs::read(saved).unwrap();
        for name in [
            b"Specs/2026/Settings-spec-v3.docx".as_slice(),
            b"Meeting notes/Weekly-sync-notes.docx",
            b"Postmortem-Draft.docx",
        ] {
            assert!(bytes.windows(name.len()).any(|window| window == name));
        }
        assert_eq!(demo.children(&root.id), listed);
        assert!(
            PreparedFolderArchive::prepare_demo_selection(
                &demo,
                &root.folder(),
                &[selected[0].clone(), selected[0].clone()]
            )
            .is_err()
        );
        let files = listed
            .iter()
            .filter(|entry| !entry.is_folder())
            .take(2)
            .cloned()
            .collect::<Vec<_>>();
        assert!(
            PreparedFolderArchive::prepare_demo_selection(&demo, &root.folder(), &files).is_err()
        );
        assert!(demo.rename_item(&root.id, &selected[0].id, "Changed"));
        assert!(
            PreparedFolderArchive::prepare_demo_selection(&demo, &root.folder(), &selected)
                .is_err()
        );
    }

    #[tokio::test]
    async fn folder_archive_demo_actual_nested_library_uses_verified_bridge() {
        let mut demo = DemoLibrary::default();
        let root = demo.root("demo-channel", "General");
        let specs = demo
            .children(&root.id)
            .into_iter()
            .find(|e| e.name == "Specs")
            .unwrap();
        let prepared = PreparedFolderArchive::prepare_demo(&demo, &root.folder(), &specs).unwrap();
        assert_eq!(prepared.file_count(), 3);
        assert_eq!(prepared.total_bytes(), 812_000 + 64_300 + 120_500);
        assert_eq!(prepared.suggested_name(), "Specs.zip");
        let dir = tempfile::tempdir().unwrap();
        let saved = prepared
            .save(
                true,
                None,
                dir.path().join("Specs.zip"),
                BulkDestination::confirm(dir.path()).unwrap(),
                Arc::new(AtomicBool::new(false)),
                |_, _| {},
            )
            .await
            .unwrap();
        // Stored archive: verify actual original nested paths and payload.
        let bytes = fs::read(saved).unwrap();
        assert!(bytes.starts_with(b"PK\x03\x04"));
        for name in [
            b"Specs/2026/Settings-spec-v3.docx".as_slice(),
            b"Specs/API-Design.pdf",
            b"Specs/Data-model.xlsx",
            b"Rusty Teams synthetic demo file",
        ] {
            assert!(bytes.windows(name.len()).any(|w| w == name));
        }
    }

    #[tokio::test]
    async fn folder_archive_demo_refuses_changed_backend_and_stale_selection() {
        let mut demo = DemoLibrary::default();
        let root = demo.root("demo-channel", "General");
        let specs = demo
            .children(&root.id)
            .into_iter()
            .find(|e| e.name == "Specs")
            .unwrap();
        let prepared = PreparedFolderArchive::prepare_demo(&demo, &root.folder(), &specs).unwrap();
        let dir = tempfile::tempdir().unwrap();
        assert!(matches!(
            prepared
                .save(
                    false,
                    None,
                    dir.path().join("Specs.zip"),
                    BulkDestination::confirm(dir.path()).unwrap(),
                    Arc::new(AtomicBool::new(false)),
                    |_, _| {}
                )
                .await,
            Err(FolderArchiveError::Stopped)
        ));
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 0);
        assert!(demo.rename_item(&root.id, &specs.id, "Changed"));
        assert!(PreparedFolderArchive::prepare_demo(&demo, &root.folder(), &specs).is_err());
    }
}
