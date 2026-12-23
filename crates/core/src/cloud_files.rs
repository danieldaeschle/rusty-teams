use chatsvc::substrate_search::{QueryRequest, QueryScope, SearchFile, SearchSession};
use graph::{CloudFile, DriveEntry, DriveFolder, FileReference, QuickSite, UploadedFile};

use crate::engine::SyncEngine;
use crate::error::{Error, Result};
use crate::events::CoreEvent;
use crate::remote::Remote;
use crate::stored::FileKind;

const RECENT_FETCH: usize = 40;
pub const RECENT_SHOWN: usize = 20;
const SEARCH_SIZE: usize = 20;

pub(crate) fn recent_documents(files: Vec<CloudFile>) -> Vec<CloudFile> {
    files
        .into_iter()
        .filter(|file| FileKind::from_name(&file.name).is_document())
        .take(RECENT_SHOWN)
        .collect()
}

fn found_file(file: SearchFile) -> Option<CloudFile> {
    Some(CloudFile {
        name: file.name,
        size: file.size.unwrap_or(0),
        web_url: file.url?,
        drive_id: None,
        item_id: None,
        last_opened: file.modified_at,
    })
}

impl<R: Remote> SyncEngine<R> {
    /// The documents Teams lists under "Recent cloud files", newest first.
    pub async fn recent_cloud_files(&self) -> Result<Vec<CloudFile>> {
        Ok(recent_documents(
            self.remote.recent_files(RECENT_FETCH).await?,
        ))
    }

    /// The picker's Home list: every recently opened file with its owner, newest first.
    pub async fn picker_recent(&self) -> Result<Vec<(CloudFile, Option<String>)>> {
        let (files, owners) = self.remote.recent_files_with_owners(RECENT_FETCH).await?;
        Ok(files
            .into_iter()
            .map(|file| {
                let owner = owners
                    .iter()
                    .find(|(id, _)| file.item_id.as_deref() == Some(id))
                    .map(|(_, owner)| owner.clone());
                (file, owner)
            })
            .collect())
    }

    pub async fn picker_shared(&self) -> Result<Vec<DriveEntry>> {
        self.remote.shared_with_me().await
    }

    pub async fn picker_sites(&self) -> Result<Vec<QuickSite>> {
        self.remote.quick_access_sites().await
    }

    /// The root of the user's OneDrive, or of a site's document library, as a folder to list.
    pub async fn picker_root(&self, site_id: Option<&str>) -> Result<DriveFolder> {
        self.remote.drive_root(site_id).await
    }

    pub async fn picker_folder(&self, folder: &DriveFolder) -> Result<Vec<DriveEntry>> {
        let mut entries = self.remote.list_children(folder).await?;
        entries.sort_by_cached_key(|entry| (!entry.is_folder(), store::name_sort_key(&entry.name)));
        Ok(entries)
    }

    pub async fn search_cloud_files(
        &self,
        search_session: &SearchSession,
        text: &str,
    ) -> Result<Vec<CloudFile>> {
        let request = QueryRequest {
            size: SEARCH_SIZE,
            ..QueryRequest::new(text, QueryScope::Files)
        };
        let results = self.server_query(search_session, &request).await?;
        Ok(results
            .files
            .items
            .into_iter()
            .filter_map(found_file)
            .collect())
    }

    /// Resolve a picked file without changing who can access it.
    pub async fn resolve_cloud_file(&self, file: &CloudFile) -> Result<UploadedFile> {
        // Resolve under the same lock as retries, even for search results with only a URL.
        let guard = self.discard_lock.lock().await;
        let home_guard = match &self.home_engine {
            Some(home) => Some(home.discard_lock.lock().await),
            None => None,
        };
        let uploaded = self.remote.cloud_file_reference(file).await?;
        uploaded
            .reference()
            .ok_or_else(|| Error::Unsupported("a cloud file without an eTag"))?;
        for owner in [Some(self), self.home_engine.as_deref()]
            .into_iter()
            .flatten()
        {
            owner
                .store
                .finish_discard(&uploaded.drive_id, &uploaded.item_id, &uploaded.etag)?;
        }
        drop((guard, home_guard));
        Ok(uploaded)
    }

    /// Grant access only for a cloud file included in a submitted message.
    pub async fn share_cloud_attachment(
        &self,
        conversation_id: &str,
        uploaded: &UploadedFile,
        reference: &FileReference,
    ) -> Result<FileReference> {
        let mut reference = reference.clone();
        match self.share_attachment(conversation_id, uploaded).await {
            Ok(Some(link)) if !link.is_empty() => reference.content_url = link,
            Ok(_) => {}
            Err(Error::Graph(graph::Error::SharingDenied(_))) => {
                let _ = self.events.send(CoreEvent::AttachmentNotShared);
            }
            Err(error) => return Err(error),
        }
        Ok(reference)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn file(name: &str) -> CloudFile {
        CloudFile {
            name: name.to_owned(),
            size: 0,
            web_url: format!("https://x/{name}"),
            drive_id: None,
            item_id: None,
            last_opened: None,
        }
    }

    #[test]
    fn recent_cloud_files_keep_documents_like_teams() {
        let names: Vec<String> = recent_documents(vec![
            file("a.pdf"),
            file("clip.mp4"),
            file("b.pptx"),
            file("c.jpg"),
            file("d.xlsx"),
        ])
        .into_iter()
        .map(|file| file.name)
        .collect();
        assert_eq!(names, ["a.pdf", "b.pptx", "d.xlsx"]);
    }
}
