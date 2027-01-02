//! A post that is in several channels at once.
use std::collections::BTreeSet;

use chatsvc::cross_posts::{CrossPost, FailedChannels};
use graph::{Recipient, ShareRole, UploadedFile};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use store::MessageRecord;

use crate::engine::SyncEngine;
use crate::events::CoreEvent;
use crate::remote::Remote;
use crate::stored::{AttachmentInfo, attachments};
use crate::{Error, Result};

pub const CROSS_POST_TYPE: &str = "application/vnd.rusty-teams.cross-post";
pub(crate) const CROSS_POST_ID: &str = "crossPostId";

/// What did not reach every channel.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum CrossPostChange {
    #[default]
    Post,
    Edit,
    Delete,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CrossPostMark {
    pub id: String,
    #[serde(default)]
    pub change: CrossPostChange,
    /// The channels `change` did not reach. Only this device knows, as in Teams.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub failed_channels: Vec<String>,
    #[serde(default)]
    pub can_retry: bool,
}

impl CrossPostMark {
    pub(crate) fn of_native(native: &Value) -> Option<Self> {
        let id = chatsvc::id_text(&native["properties"][CROSS_POST_ID])?;
        Some(CrossPostMark {
            id,
            ..CrossPostMark::default()
        })
    }

    fn after(id: &str, change: CrossPostChange, failed: FailedChannels) -> Self {
        CrossPostMark {
            id: id.to_owned(),
            change,
            failed_channels: failed.channel_ids,
            can_retry: failed.can_retry,
        }
    }

    pub(crate) fn attachment(&self) -> Value {
        json!({ "contentType": CROSS_POST_TYPE, "content": json!(self).to_string() })
    }

    pub fn from_attachments(attachments: &[AttachmentInfo]) -> Option<Self> {
        let mark = (attachments.iter())
            .find(|attachment| attachment.content_type.as_deref() == Some(CROSS_POST_TYPE))?;
        serde_json::from_str(mark.content.as_deref()?).ok()
    }
}

impl CrossPostMark {
    /// The post is still in a channel after a delete everywhere, also when it is gone here.
    pub fn is_left_somewhere(&self) -> bool {
        self.change == CrossPostChange::Delete && !self.failed_channels.is_empty()
    }
}

impl From<CrossPost> for CrossPostMark {
    fn from(post: CrossPost) -> Self {
        CrossPostMark::after(&post.id, CrossPostChange::Post, post.failed)
    }
}

impl<R: Remote> SyncEngine<R> {
    fn cross_post(
        &self,
        channel_id: &str,
        message_id: &str,
    ) -> Result<(CrossPostMark, MessageRecord)> {
        let record = (self.store)
            .messages_by_id(channel_id, &[message_id.to_owned()])?
            .remove(message_id);
        record
            .and_then(|record| {
                Some((
                    CrossPostMark::from_attachments(&attachments(&record))?,
                    record,
                ))
            })
            .ok_or(Error::Unsupported("changing this post in several channels"))
    }

    /// Keeps which channels a change did not reach.
    fn keep_outcome(&self, channel_id: &str, message_id: &str, mark: &CrossPostMark) -> Result<()> {
        let (_, mut record) = self.cross_post(channel_id, message_id)?;
        let mut all: Vec<Value> =
            serde_json::from_str(&record.attachments_json).unwrap_or_default();
        all.retain(|attachment| attachment["content_type"] != CROSS_POST_TYPE);
        all.push(json!({ "content_type": CROSS_POST_TYPE, "content": json!(mark).to_string() }));
        record.attachments_json = Value::Array(all).to_string();
        let delta = self.ingest(channel_id, vec![record])?;
        self.announce(channel_id, !delta.is_empty());
        Ok(())
    }

    pub(crate) fn keep_edit_outcome(
        &self,
        channel_id: &str,
        message_id: &str,
        failed: FailedChannels,
    ) -> Result<()> {
        if let Ok((mark, _)) = self.cross_post(channel_id, message_id) {
            // The post itself is still missing there, so posting it is what to try again.
            let missing = mark.change == CrossPostChange::Post && !mark.failed_channels.is_empty();
            let missed_more =
                (failed.channel_ids.iter()).any(|channel| !mark.failed_channels.contains(channel));
            if missing && !missed_more {
                return Ok(());
            }
            let after = CrossPostMark::after(&mark.id, CrossPostChange::Edit, failed);
            if after.failed_channels != mark.failed_channels || after.change != mark.change {
                return self.keep_outcome(channel_id, message_id, &after);
            }
        }
        Ok(())
    }

    /// Lets the teams of the other channels read the files of a post.
    pub async fn share_with_teams(
        &self,
        channel_id: &str,
        other_channels: &[String],
        files: &[UploadedFile],
    ) -> Result<()> {
        if files.is_empty() {
            return Ok(());
        }
        let mut teams = BTreeSet::new();
        for id in other_channels {
            teams.extend(self.store.channel(id)?.map(|channel| channel.team_id));
        }
        // Only a standard channel keeps its files where its whole team can read them.
        if let Some(channel) = self.store.channel(channel_id)?
            && (channel.membership_type.as_deref()).is_none_or(|kind| kind == "standard")
        {
            teams.remove(&channel.team_id);
        }
        let teams: Vec<_> = teams.into_iter().map(Recipient::ObjectId).collect();
        if teams.is_empty() {
            return Ok(());
        }
        let mut outcome = Ok(());
        for file in files {
            let shared = (self.remote)
                .share_file(file, &teams, ShareRole::Read)
                .await;
            outcome = outcome.and(shared.map(|_| ()));
        }
        outcome
    }

    /// For a post that went out although [`Self::share_with_teams`] failed.
    pub fn announce_files_not_shared(&self) {
        let _ = self.events.send(CoreEvent::PostFilesNotShared);
    }

    /// The same for the files that an edit adds to a post.
    pub async fn share_edited_files(
        &self,
        channel_id: &str,
        message_id: &str,
        files: &[UploadedFile],
    ) -> Result<()> {
        if files.is_empty() || self.cross_post_id(channel_id, message_id)?.is_none() {
            return Ok(());
        }
        let mut others = self.cross_post_channels(channel_id, message_id).await?;
        others.retain(|channel| channel != channel_id);
        self.share_with_teams(channel_id, &others, files).await
    }

    /// Every channel a post is in.
    pub async fn cross_post_channels(
        &self,
        channel_id: &str,
        message_id: &str,
    ) -> Result<Vec<String>> {
        let (mark, _) = self.cross_post(channel_id, message_id)?;
        self.remote.cross_post_channels(&mark.id).await
    }

    /// Tries the channels again that the last change did not reach.
    pub async fn retry_cross_post(&self, channel_id: &str, message_id: &str) -> Result<()> {
        let (mark, _) = self.cross_post(channel_id, message_id)?;
        if mark.change == CrossPostChange::Delete {
            return self.delete_cross_post(channel_id, message_id).await;
        }
        let failed = match mark.change {
            CrossPostChange::Edit => {
                (self.remote)
                    .repeat_cross_post_edit(&mark.id, channel_id, message_id)
                    .await?
            }
            _ => self.remote.retry_cross_post(&mark.id).await?,
        };
        let after = CrossPostMark::after(&mark.id, mark.change, failed);
        self.keep_outcome(channel_id, message_id, &after)
    }

    /// Leaves the channels out that a change did not reach.
    pub fn forget_failed_channels(&self, channel_id: &str, message_id: &str) -> Result<()> {
        let (mark, _) = self.cross_post(channel_id, message_id)?;
        let after = CrossPostMark {
            id: mark.id,
            ..CrossPostMark::default()
        };
        self.keep_outcome(channel_id, message_id, &after)
    }

    /// Deletes the post in every channel. It stays here while it is left in one of them.
    pub async fn delete_cross_post(&self, channel_id: &str, message_id: &str) -> Result<()> {
        let (mark, _) = self.cross_post(channel_id, message_id)?;
        let failed = self.remote.delete_cross_post(&mark.id).await?;
        let done = failed.channel_ids.is_empty();
        let after = CrossPostMark::after(&mark.id, CrossPostChange::Delete, failed);
        self.keep_outcome(channel_id, message_id, &after)?;
        match done {
            true => self.store_deleted(channel_id, message_id),
            false => Ok(()),
        }
    }

    pub(crate) fn cross_post_id(
        &self,
        channel_id: &str,
        message_id: &str,
    ) -> Result<Option<String>> {
        let record = (self.store)
            .messages_by_id(channel_id, &[message_id.to_owned()])?
            .remove(message_id);
        Ok(record
            .and_then(|record| CrossPostMark::from_attachments(&attachments(&record)))
            .map(|mark| mark.id))
    }
}
