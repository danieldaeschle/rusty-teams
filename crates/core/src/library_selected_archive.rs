//! Opaque single-use selected archive preparation for one known channel.
//! No URLs, credentials or strong engine retained by the unconfirmed context.

use std::{
    collections::HashSet,
    sync::{
        Arc, Weak,
        atomic::{AtomicBool, Ordering},
    },
};

use graph::{DriveEntry, DriveFolder, Graph, LibraryFolderManifest};
use session::SessionEpochGuard;

use crate::{FolderDownloadApiError, SyncEngine, error::Result};

const MAX_ROOTS: usize = 50;

#[derive(Clone)]
pub struct SelectedArchiveGuard {
    engine: Weak<SyncEngine<Graph>>,
    session: SessionEpochGuard,
    channel_id: String,
    team_id: String,
}

impl SelectedArchiveGuard {
    pub fn is_current(&self) -> bool {
        let Some(engine) = self.engine.upgrade() else {
            return false;
        };
        self.session.is_current()
            && engine.remote.session().cache_key() == self.session.expected_key()
            && engine.remote.session().is_native()
            && engine
                .store
                .channel(&self.channel_id)
                .ok()
                .flatten()
                .is_some_and(|channel| channel.team_id == self.team_id)
    }

    pub fn matches(&self, engine: &Arc<SyncEngine<Graph>>) -> bool {
        self.engine
            .upgrade()
            .is_some_and(|original| Arc::ptr_eq(&original, engine))
            && self.is_current()
    }
}

pub struct LibrarySelectedArchiveContext {
    guard: SelectedArchiveGuard,
    parent: DriveFolder,
    entries: Vec<DriveEntry>,
}

/// Immutable native manifest bound to the exact selected roots and original
/// engine, account session, channel and team. The UI separately owns the
/// visible generation/org epoch and cancellation flag through confirmation.
pub struct PreparedSelectedLibraryArchive {
    guard: SelectedArchiveGuard,
    manifest: LibraryFolderManifest,
    root_ids: Vec<String>,
}

impl PreparedSelectedLibraryArchive {
    pub fn guard(&self) -> SelectedArchiveGuard {
        self.guard.clone()
    }
    pub fn manifest(&self) -> &LibraryFolderManifest {
        &self.manifest
    }
    pub fn root_ids(&self) -> &[String] {
        &self.root_ids
    }
    pub fn matches(&self, engine: &Arc<SyncEngine<Graph>>) -> bool {
        self.guard.matches(engine)
    }
}

fn identity_only(entry: &DriveEntry) -> DriveEntry {
    DriveEntry {
        drive_id: entry.drive_id.clone(),
        id: entry.id.clone(),
        name: entry.name.clone(),
        size: entry.size,
        child_count: entry.child_count,
        parent_item_id: entry.parent_item_id.clone(),
        e_tag: entry.e_tag.clone(),
        web_url: String::new(),
        download_url: None,
        modified_at: None,
        modified_by: None,
        folder_color: None,
    }
}

impl SyncEngine<Graph> {
    /// Local eligibility and exact original selection only, not a proof of
    /// channel-folder ancestry. The caller must pin the actual visible
    /// channel library and explicit selected canonical entries, and register
    /// org/window cancellation before invoking this read-only preparation.
    pub fn library_selected_archive_context(
        self: &Arc<Self>,
        channel_id: &str,
        parent: &DriveFolder,
        listed: &[DriveEntry],
    ) -> Result<Option<LibrarySelectedArchiveContext>> {
        let session = self.remote.session();
        if !session.is_native()
            || session.is_revoked()
            || !(2..=MAX_ROOTS).contains(&listed.len())
            || !listed.iter().any(DriveEntry::is_folder)
        {
            return Ok(None);
        }
        let mut ids = HashSet::new();
        let mut names = HashSet::new();
        if listed.iter().any(|entry| {
            !entry.can_modify_in(parent)
                || !ids.insert(entry.id.as_str())
                || !names.insert(entry.name.to_lowercase())
        }) {
            return Ok(None);
        }
        let Some(channel) = self.store.channel(channel_id)? else {
            return Ok(None);
        };
        let Some(session) = session.epoch_guard(session.cache_key()) else {
            return Ok(None);
        };
        Ok(Some(LibrarySelectedArchiveContext {
            guard: SelectedArchiveGuard {
                engine: Arc::downgrade(self),
                session,
                channel_id: channel_id.into(),
                team_id: channel.team_id,
            },
            parent: parent.clone(),
            entries: listed.iter().map(identity_only).collect(),
        }))
    }
}

impl LibrarySelectedArchiveContext {
    pub fn is_current(&self) -> bool {
        self.guard.is_current()
    }

    /// Consume the context once; only metadata, no file bytes or destination.
    /// No plan is returned if the original guard or cancellation has changed.
    pub async fn prepare(
        self,
        cancelled: &AtomicBool,
    ) -> std::result::Result<Option<PreparedSelectedLibraryArchive>, FolderDownloadApiError> {
        if cancelled.load(Ordering::Acquire) || !self.is_current() {
            return Ok(None);
        }
        let Some(engine) = self.guard.engine.upgrade() else {
            return Ok(None);
        };
        if !self.guard.matches(&engine) {
            return Ok(None);
        }
        let key = self.guard.session.expected_key();
        let result = engine
            .remote
            .prepare_selected_folder_download(&self.parent, &self.entries, key, cancelled)
            .await;
        if cancelled.load(Ordering::Acquire) || !self.guard.matches(&engine) {
            return Ok(None);
        }
        let Some(manifest) = result.map_err(FolderDownloadApiError::Manifest)? else {
            return Ok(None);
        };
        Ok(Some(PreparedSelectedLibraryArchive {
            guard: self.guard,
            manifest,
            root_ids: self.entries.into_iter().map(|entry| entry.id).collect(),
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    struct NoReads;
    impl session::Transport for NoReads {
        fn check(&self) -> session::BoxFuture<'_, session::Result<()>> {
            Box::pin(async { Ok(()) })
        }
        fn open(
            &self,
            _: session::App,
            _: bool,
        ) -> session::BoxFuture<'_, session::Result<Option<session::OpenedTab>>> {
            panic!("no remote request before a current explicit selection")
        }
        fn wake(&self, _: session::App) -> session::BoxFuture<'_, session::Result<()>> {
            panic!("no wake")
        }
        fn diagnose(
            &self,
            _: &'static [session::App],
        ) -> session::BoxFuture<'_, session::Result<session::Diagnosis>> {
            panic!("no diagnosis")
        }
    }

    async fn engine(native_http: bool) -> Arc<SyncEngine<Graph>> {
        let session = session::Session::with_transport(
            Arc::new(NoReads),
            session::SessionConfig {
                native_http,
                ..Default::default()
            },
        )
        .await
        .unwrap();
        let store = Arc::new(store::Store::open_in_memory().unwrap());
        store
            .upsert_teams(&[
                store::TeamRecord {
                    id: "team".into(),
                    name: "Team".into(),
                },
                store::TeamRecord {
                    id: "other".into(),
                    name: "Other".into(),
                },
            ])
            .unwrap();
        store
            .upsert_channels(&[store::ChannelRecord {
                id: "channel".into(),
                team_id: "team".into(),
                name: "Channel".into(),
                membership_type: Some("standard".into()),
                last_message_at: None,
                unread: false,
            }])
            .unwrap();
        Arc::new(SyncEngine::new(Graph::new(session), store))
    }

    fn items() -> (DriveFolder, Vec<DriveEntry>) {
        let parent = DriveFolder {
            drive_id: "b!drive".into(),
            item_id: "parent".into(),
        };
        let folder=serde_json::from_value(json!({"id":"folder","name":"Folder","folder":{},"eTag":"v1","webUrl":"https://private.example/folder","parentReference":{"driveId":"b!drive","id":"parent"}})).unwrap();
        let file=serde_json::from_value(json!({"id":"file","name":"Report.docx","file":{},"size":42,"eTag":"v2","webUrl":"https://private.example/file","@microsoft.graph.downloadUrl":"https://private.example/signed","parentReference":{"driveId":"b!drive","id":"parent"}})).unwrap();
        (parent, vec![folder, file])
    }

    #[tokio::test]
    async fn selected_archive_context_refuses_page_only_unknown_and_direct_selection_mismatch() {
        let (parent, entries) = items();
        let page = engine(false).await;
        assert!(
            page.library_selected_archive_context("channel", &parent, &entries)
                .unwrap()
                .is_none()
        );
        let native = engine(true).await;
        assert!(
            native
                .library_selected_archive_context("unknown", &parent, &entries)
                .unwrap()
                .is_none()
        );
        assert!(
            native
                .library_selected_archive_context("channel", &parent, &entries[..1])
                .unwrap()
                .is_none()
        );
        assert!(
            native
                .library_selected_archive_context(
                    "channel",
                    &parent,
                    &[entries[0].clone(), entries[0].clone()]
                )
                .unwrap()
                .is_none()
        );
        let mut wrong = entries.clone();
        wrong[1].parent_item_id = Some("other".into());
        assert!(
            native
                .library_selected_archive_context("channel", &parent, &wrong)
                .unwrap()
                .is_none()
        );
        let context = native
            .library_selected_archive_context("channel", &parent, &entries)
            .unwrap()
            .unwrap();
        assert!(
            context
                .entries
                .iter()
                .all(|e| e.web_url.is_empty() && e.download_url.is_none())
        );
        assert!(context.is_current());
        native.remote.session().end_token_cooldowns();
        assert!(!context.is_current());
        assert!(
            context
                .prepare(&AtomicBool::new(false))
                .await
                .unwrap()
                .is_none()
        );
    }

    #[tokio::test]
    async fn selected_archive_context_stopped_changed_team_and_dropped_engine_never_read() {
        let (parent, entries) = items();
        let native = engine(true).await;
        let context = native
            .library_selected_archive_context("channel", &parent, &entries)
            .unwrap()
            .unwrap();
        assert!(
            context
                .prepare(&AtomicBool::new(true))
                .await
                .unwrap()
                .is_none()
        );
        let context = native
            .library_selected_archive_context("channel", &parent, &entries)
            .unwrap()
            .unwrap();
        let mut channel = native.store.channel("channel").unwrap().unwrap();
        channel.team_id = "other".into();
        native.store.upsert_channels(&[channel]).unwrap();
        assert!(!context.is_current());
        assert!(
            context
                .prepare(&AtomicBool::new(false))
                .await
                .unwrap()
                .is_none()
        );
        let context = native
            .library_selected_archive_context("channel", &parent, &entries)
            .unwrap()
            .unwrap();
        let other = engine(true).await;
        assert!(!context.guard.matches(&other));
        drop(native);
        assert!(!context.is_current());
        assert!(
            context
                .prepare(&AtomicBool::new(false))
                .await
                .unwrap()
                .is_none()
        );
    }
}
