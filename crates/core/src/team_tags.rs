use chatsvc::pins::{TagChange, TagMember, TagOutcome, TagPolicy, TeamTagSettings, TeamTags};

use crate::engine::SyncEngine;
use crate::error::{Error, Result};
use crate::remote::Remote;

impl<R: Remote> SyncEngine<R> {
    /// The tags of a team and what the organization allows. The tags are empty where it turned
    /// them off.
    pub async fn tags_to_manage(&self, team_id: &str) -> Result<(TagPolicy, TeamTags)> {
        let thread = self.team_thread(team_id)?;
        let policy = self.remote.tag_policy().await?;
        let tags = if policy.enabled() {
            self.remote.tags_to_manage(&thread).await?
        } else {
            TeamTags::default()
        };
        Ok((policy, tags))
    }

    pub async fn tag_policy(&self) -> Result<TagPolicy> {
        self.remote.tag_policy().await
    }

    pub async fn change_tag_settings(
        &self,
        team_id: &str,
        settings: &TeamTagSettings,
    ) -> Result<TeamTagSettings> {
        let thread = self.team_thread(team_id)?;
        let changed = self.remote.change_tag_settings(&thread, settings).await;
        self.forget_team_tags(team_id);
        changed
    }

    pub async fn tag_members(&self, team_id: &str, tag_id: &str) -> Result<Vec<TagMember>> {
        let thread = self.team_thread(team_id)?;
        self.remote.tag_members(&thread, tag_id).await
    }

    pub async fn change_tag(&self, team_id: &str, change: &TagChange) -> Result<TagOutcome> {
        let nobody = match change {
            TagChange::Create { people, .. }
            | TagChange::AddPeople { people, .. }
            | TagChange::RemovePeople { people, .. } => people.is_empty(),
            TagChange::Rename { .. } | TagChange::Delete { .. } => false,
        };
        if nobody {
            return Err(Error::Unsupported("a tag needs people"));
        }
        let thread = self.team_thread(team_id)?;
        let outcome = self.remote.change_tag(&thread, change).await;
        self.forget_team_tags(team_id);
        outcome
    }
}
