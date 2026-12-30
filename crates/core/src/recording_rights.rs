use chatsvc::workplace::WorkplacePolicy;
use chatsvc::{RecordingPolicy, SafeLinksPolicy, StorylinePolicy};

use crate::engine::SyncEngine;
use crate::error::Result;
use crate::remote::Remote;

impl<R: Remote> SyncEngine<R> {
    pub async fn recording_policy(&self) -> Result<RecordingPolicy> {
        self.remote.recording_policy().await
    }

    pub async fn workplace_policy(&self) -> Result<WorkplacePolicy> {
        self.remote.workplace_policy().await
    }

    pub async fn priority_contacts(&self) -> Result<Vec<String>> {
        self.remote.priority_contacts().await
    }

    pub async fn set_priority_contact(&self, user_id: &str, priority: bool) -> Result<()> {
        self.remote.set_priority_contact(user_id, priority).await
    }

    pub async fn safe_links_policy(&self) -> Result<SafeLinksPolicy> {
        self.remote.safe_links_policy().await
    }

    pub async fn allow_priority_messages(&self) -> Result<bool> {
        self.remote.allow_priority_messages().await
    }

    pub async fn storyline_policy(&self) -> Result<StorylinePolicy> {
        self.remote.storyline_policy().await
    }
}
