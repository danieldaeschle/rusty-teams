use chatsvc::{WorkflowPlace, WorkflowTemplates};

use crate::engine::SyncEngine;
use crate::error::Result;
use crate::remote::Remote;

impl<R: Remote> SyncEngine<R> {
    pub async fn workflow_templates(&self, place: &WorkflowPlace) -> Result<WorkflowTemplates> {
        self.remote.workflow_templates(place).await
    }
}
