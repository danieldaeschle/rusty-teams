use graph::{
    DriveEntry, DriveFolder, LibraryConflict, LibraryTransfer, LibraryUpload, LibraryUploadEvent,
    UploadDestination, UploadedFile,
};

use crate::engine::{Conversation, SyncEngine};
use crate::error::{Error, Result};
use crate::remote::Remote;

impl<R: Remote> SyncEngine<R> {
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

    pub async fn library_children_for_download(
        &self,
        folder: &DriveFolder,
        max_entries: usize,
        cancelled: &std::sync::atomic::AtomicBool,
    ) -> Result<Vec<DriveEntry>> {
        self.remote
            .list_children_for_download(folder, max_entries, cancelled)
            .await
    }

    pub async fn library_children(&self, folder: &DriveFolder) -> Result<Vec<DriveEntry>> {
        self.remote.list_children(folder).await
    }

    pub async fn create_library_folder(
        &self,
        parent: &DriveFolder,
        name: &str,
    ) -> Result<DriveEntry> {
        self.remote.create_folder(parent, name).await
    }

    pub async fn library_conflict(
        &self,
        folder: &DriveFolder,
        name: &str,
    ) -> Result<Option<LibraryConflict>> {
        self.remote.library_conflict(folder, name).await
    }

    pub async fn rename_library_item(
        &self,
        folder: &DriveFolder,
        entry: &DriveEntry,
        name: &str,
    ) -> Result<()> {
        self.remote.rename_library_item(folder, entry, name).await
    }

    pub async fn delete_library_item(
        &self,
        folder: &DriveFolder,
        entry: &DriveEntry,
        cancelled: &std::sync::atomic::AtomicBool,
    ) -> Result<bool> {
        self.remote
            .delete_library_item(folder, entry, cancelled)
            .await
    }

    pub async fn library_destination(&self, folder: &DriveFolder) -> Result<DriveFolder> {
        self.remote.library_destination(folder).await
    }

    pub async fn ensure_library_folder(
        &self,
        folder: &DriveFolder,
        name: &str,
    ) -> Result<DriveFolder> {
        self.remote.ensure_library_folder(folder, name).await
    }

    pub async fn transfer_library_item(
        &self,
        parent: &DriveFolder,
        entry: &DriveEntry,
        destination: &DriveFolder,
        action: LibraryTransfer,
        cancelled: &std::sync::atomic::AtomicBool,
    ) -> Result<bool> {
        self.remote
            .transfer_library_item(parent, entry, destination, action, cancelled)
            .await
    }

    pub async fn upload_library_file(
        &self,
        folder: &DriveFolder,
        name: &str,
        bytes: &[u8],
        decision: &LibraryUpload,
        progress: impl Fn(LibraryUploadEvent) + Send + Sync,
    ) -> Result<UploadedFile> {
        self.remote
            .upload_library_file(folder, name, bytes, decision, &progress)
            .await
    }

    pub async fn upload_to_library(
        &self,
        folder: &DriveFolder,
        file_name: &str,
        bytes: &[u8],
        progress: impl Fn(u8) + Send + Sync,
    ) -> Result<UploadedFile> {
        self.remote
            .upload_file(
                &UploadDestination::Folder(folder.clone()),
                file_name,
                bytes,
                &progress,
            )
            .await
    }
}

/// A server-side missing item/session needs a fresh lookup, never an implicit overwrite.
pub fn is_library_upload_missing(error: &Error) -> bool {
    matches!(
        error,
        Error::Graph(graph::Error::Session(session::Error::Api {
            status: 404,
            ..
        }))
    )
}

/// Only an explicit conflict or failed precondition can return to the user's choice.
pub fn is_library_upload_conflict(error: &Error) -> bool {
    matches!(
        error,
        Error::Graph(graph::Error::LibraryConflictChanged)
            | Error::Graph(graph::Error::Session(session::Error::Api {
                status: 409 | 412,
                ..
            }))
    )
}

/// Safe diagnostic summary: no URL, filename, identifier, response body or token.
pub fn library_error_status(error: &Error) -> String {
    match error {
        Error::Graph(graph::Error::Session(session::Error::Api { status, .. })) => {
            format!("HTTP {status}")
        }
        Error::Graph(graph::Error::LibraryConflictChanged) => "conflict changed".into(),
        Error::Graph(graph::Error::Parse(_)) => "invalid response".into(),
        Error::Graph(graph::Error::Session(_)) => "session failure".into(),
        _ => "operation failed".into(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_explicit_upload_conflicts_prompt_again_and_diagnostics_hide_response_data() {
        for status in [401, 403, 404, 409, 412, 429, 500] {
            let error = Error::Graph(graph::Error::Session(session::Error::api(
                status,
                "https://example.invalid/sensitive-path",
                serde_json::json!({"error": {"message": "sensitive-detail"}}),
            )));
            assert_eq!(
                is_library_upload_conflict(&error),
                matches!(status, 409 | 412)
            );
            assert_eq!(is_library_upload_missing(&error), status == 404);
            assert_eq!(library_error_status(&error), format!("HTTP {status}"));
        }
        assert!(is_library_upload_conflict(&Error::Graph(
            graph::Error::LibraryConflictChanged
        )));
    }
}
