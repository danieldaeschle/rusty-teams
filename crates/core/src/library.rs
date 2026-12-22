use graph::{DriveEntry, DriveFolder, FolderColorFailure, UploadDestination, UploadedFile};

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

    pub async fn library_children_for_color_verification(
        &self,
        folder: &DriveFolder,
        target: &DriveEntry,
    ) -> Result<(Vec<DriveEntry>, Option<u8>)> {
        self.remote
            .list_children_for_color_verification(folder, target)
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

    pub async fn set_library_folder_color(
        &self,
        parent: &DriveFolder,
        entry: &DriveEntry,
        color: u8,
        phase: impl Fn(&'static str, Option<u16>) + Send + Sync,
    ) -> std::result::Result<(), FolderColorFailure> {
        self.remote
            .set_library_folder_color(parent, entry, color, &phase)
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

/// Return only numeric HTTP status for color readback diagnostics.
pub fn folder_color_readback_status(error: &Error) -> Option<u16> {
    match error {
        Error::Graph(graph::Error::Session(session::Error::Api { status, .. })) => Some(*status),
        _ => None,
    }
}
