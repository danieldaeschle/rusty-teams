use std::sync::atomic::AtomicBool;

use graph::{
    DriveEntry, DriveFolder, DriveItemVersion, FolderDownloadError, FolderDownloadOperation,
    LibraryFolderManifest, LibraryManifestError, ShareLinkScope, ShareLinkType, UploadedFile,
};

use crate::engine::{Conversation, SyncEngine};
use crate::error::{Error, Result};
use crate::remote::Remote;

/// Folder archive failures remain typed without surfacing raw response data.
#[derive(Debug, thiserror::Error)]
pub enum FolderDownloadApiError {
    #[error("folder download is not supported by this transport")]
    Unsupported,
    #[error("folder manifest: {0:?}")]
    Manifest(LibraryManifestError),
    #[error("folder download: {0:?}")]
    Operation(FolderDownloadError),
}

impl<R: Remote> SyncEngine<R> {
    pub fn can_attempt_access_overview(&self) -> bool {
        self.remote.can_attempt_access_overview()
    }
    pub fn access_overview_guard(&self) -> Option<session::SessionEpochGuard> {
        self.remote.access_overview_guard()
    }

    pub async fn library_access_overview(
        &self,
        parent: &DriveFolder,
        listed: &DriveEntry,
        expected_key: (u64, u64),
        cancelled: &AtomicBool,
    ) -> std::result::Result<session::LibraryAccessOverview, session::AccessOverviewError> {
        self.remote
            .library_access_overview(parent, listed, expected_key, cancelled)
            .await
    }

    /// One explicitly approved change on the original session, exact selected file and
    /// opaque one-shot permission proof. The transport owns final authorization.
    #[allow(clippy::too_many_arguments)]
    pub async fn mutate_library_permission(
        &self,
        parent: &DriveFolder,
        listed: &DriveEntry,
        expected_key: (u64, u64),
        proof: session::PermissionMutationProof,
        change: session::PermissionChange,
        confirm_self: bool,
        cancelled: &AtomicBool,
    ) -> session::PermissionMutationResult {
        use session::{PermissionMutationRefusal as Refusal, PermissionMutationResult as Result};
        if cancelled.load(std::sync::atomic::Ordering::Acquire)
            || !self
                .remote
                .access_overview_guard()
                .is_some_and(|guard| guard.expected_key() == expected_key && guard.is_current())
        {
            return Result::Refused(Refusal::Stopped);
        }
        if listed.is_folder()
            || listed.drive_id != parent.drive_id
            || listed.id == parent.item_id
            || listed.parent_item_id.as_deref() != Some(parent.item_id.as_str())
        {
            return Result::Refused(Refusal::Changed);
        }
        self.remote
            .mutate_library_permission(
                parent,
                listed,
                expected_key,
                proof,
                change,
                confirm_self,
                cancelled,
            )
            .await
    }

    /// Native availability is only eligibility to attempt, not a promise the
    /// tenant supports direct authenticated Graph content.
    pub fn can_attempt_folder_download(&self) -> bool {
        self.remote.can_attempt_folder_download()
    }

    pub async fn prepare_folder_download(
        &self,
        parent: &DriveFolder,
        listed: &DriveEntry,
        cancelled: &AtomicBool,
    ) -> std::result::Result<Option<LibraryFolderManifest>, FolderDownloadApiError> {
        self.remote
            .prepare_folder_download(parent, listed, cancelled)
            .await
    }

    pub fn folder_download_operation<'a>(
        &'a self,
        manifest: &'a LibraryFolderManifest,
        cancelled: &'a AtomicBool,
    ) -> std::result::Result<FolderDownloadOperation<'a>, FolderDownloadApiError> {
        self.remote.folder_download_operation(manifest, cancelled)
    }

    pub async fn channel_library_root(&self, channel_id: &str) -> Result<DriveEntry> {
        let Conversation::Channel { team_id } = self.resolve(channel_id).await? else {
            return Err(Error::Unsupported("a library for a chat"));
        };
        self.remote.channel_files_root(&team_id, channel_id).await
    }

    pub async fn channel_tab_web_url(
        &self,
        channel_id: &str,
        tab_id: &str,
    ) -> Result<Option<String>> {
        let Conversation::Channel { team_id } = self.resolve(channel_id).await? else {
            return Err(Error::Unsupported("a tab link for a chat"));
        };
        self.remote
            .channel_tab_web_url(&team_id, channel_id, tab_id)
            .await
    }

    pub async fn channel_member_count(&self, channel_id: &str) -> Result<usize> {
        let Conversation::Channel { team_id } = self.resolve(channel_id).await? else {
            return Err(Error::Unsupported("a member count for a chat"));
        };
        self.remote.channel_member_count(&team_id, channel_id).await
    }

    pub async fn team_members(&self, team_id: &str) -> Result<Vec<graph::Member>> {
        let general_channel_id = self
            .store
            .team_thread_id(team_id)?
            .ok_or(Error::Unsupported("a team without its General channel"))?;
        self.remote
            .channel_members(team_id, &general_channel_id)
            .await
    }

    pub async fn library_children(&self, folder: &DriveFolder) -> Result<Vec<DriveEntry>> {
        self.remote.list_library_children(folder).await
    }

    /// The files of the channel's own folder, with the SharePoint folders that are linked to it.
    pub async fn channel_library_children(
        &self,
        channel_id: &str,
        folder: &DriveFolder,
    ) -> Result<Vec<DriveEntry>> {
        let (own, linked) = tokio::join!(
            self.library_children(folder),
            self.linked_folders(channel_id)
        );
        let mut entries = own?;
        for folder in linked {
            if !entries.iter().any(|entry| entry.id == folder.id) {
                entries.push(folder);
            }
        }
        Ok(entries)
    }

    /// Without them the channel's own files still show, so a failure is only logged.
    async fn linked_folders(&self, channel_id: &str) -> Vec<DriveEntry> {
        let Ok(source) = self.folder_source() else {
            return Vec::new();
        };
        let linked = match source.linked_folders(channel_id).await {
            Ok(linked) => linked,
            Err(error) => {
                log::warn!("channel files: linked folders failed: {error}");
                return Vec::new();
            }
        };
        let mut folders = Vec::new();
        for link in linked {
            match self.remote.drive_entry_by_url(&link.web_url).await {
                Ok(mut entry) if entry.is_folder() => {
                    entry.e_tag = None;
                    if !link.title.is_empty() {
                        entry.name = link.title;
                    }
                    folders.push(entry);
                }
                Ok(_) => {}
                Err(error) => log::warn!("channel files: a linked folder did not open: {error}"),
            }
        }
        folders
    }

    pub async fn change_library_item(
        &self,
        parent: &DriveFolder,
        entry: &DriveEntry,
        name: Option<&str>,
    ) -> Result<()> {
        self.remote.change_library_item(parent, entry, name).await
    }

    pub async fn set_library_folder_color(
        &self,
        parent: &DriveFolder,
        entry: &DriveEntry,
        color: u8,
    ) -> Result<()> {
        self.remote
            .set_library_folder_color(parent, entry, color)
            .await
    }

    pub async fn move_library_item(
        &self,
        parent: &DriveFolder,
        entry: &DriveEntry,
        destination: &DriveFolder,
    ) -> Result<()> {
        self.remote
            .move_library_item(parent, entry, destination)
            .await
    }

    pub async fn copy_library_item(
        &self,
        entry: &DriveEntry,
        destination: &DriveFolder,
    ) -> Result<()> {
        self.remote.copy_library_item(entry, destination).await
    }

    pub async fn delete_library_file_guarded(
        &self,
        parent: &DriveFolder,
        entry: &DriveEntry,
        cancelled: &AtomicBool,
    ) -> Result<bool> {
        self.remote
            .delete_library_file_guarded(parent, entry, cancelled)
            .await
    }

    pub async fn create_library_folder(
        &self,
        parent: &DriveFolder,
        name: &str,
        rename_on_conflict: bool,
    ) -> Result<DriveEntry> {
        self.remote
            .create_folder(parent, name, rename_on_conflict)
            .await
    }

    pub async fn library_item_versions(&self, entry: &DriveEntry) -> Result<Vec<DriveItemVersion>> {
        self.remote.library_item_versions(entry).await
    }

    pub async fn restore_library_item_version(
        &self,
        folder: &DriveFolder,
        entry: &DriveEntry,
        version_id: &str,
    ) -> Result<()> {
        self.remote
            .restore_library_item_version(folder, entry, version_id)
            .await
    }

    pub async fn create_library_sharing_link(
        &self,
        entry: &DriveEntry,
        link_type: ShareLinkType,
        scope: ShareLinkScope,
    ) -> Result<String> {
        self.remote
            .create_library_sharing_link(entry, link_type, scope)
            .await
    }

    pub async fn find_library_item(
        &self,
        folder: &DriveFolder,
        file_name: &str,
    ) -> Result<Option<DriveEntry>> {
        self.remote.find_folder_item(folder, file_name).await
    }

    pub async fn upload_to_library(
        &self,
        folder: &DriveFolder,
        file_name: &str,
        bytes: &[u8],
        rename_on_conflict: bool,
        progress: impl Fn(u8) + Send + Sync,
    ) -> Result<UploadedFile> {
        self.remote
            .upload_library_file(folder, file_name, bytes, rename_on_conflict, &progress)
            .await
    }

    pub async fn replace_library_file(
        &self,
        folder: &DriveFolder,
        entry: &DriveEntry,
        bytes: &[u8],
        progress: impl Fn(u8) + Send + Sync,
    ) -> Result<UploadedFile> {
        self.remote
            .replace_library_file(folder, entry, bytes, &progress)
            .await
    }
}
