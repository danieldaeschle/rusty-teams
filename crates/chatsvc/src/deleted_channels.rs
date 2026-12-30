//! The channels of a team that were deleted, and bringing one back.

use chrono::{DateTime, Utc};
use serde_json::{Value, json};
use session::{Method, Request};

use crate::error::Result;
use crate::language_settings::with_headers;
use crate::messages::{encode, ensure_success};
use crate::pins::CsaTransport;
use crate::team_admin::{ExistingChannel, Mailbox, TeamAdmin, refusal, with_anchor};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeletedChannel {
    pub id: String,
    pub name: String,
    /// "Standard", "Private" or "Shared".
    pub channel_type: String,
    pub deleted_at: Option<DateTime<Utc>>,
    pub substrate_group_id: Option<String>,
}

fn deleted_channels(answer: &Value) -> Vec<DeletedChannel> {
    let channels = answer.as_array().or_else(|| answer["value"].as_array());
    let channel = |channel: &Value| {
        if channel["channelState"].as_str() != Some("Deleted") {
            return None;
        }
        let text = |key: &str| {
            let text = channel[key].as_str().filter(|text| !text.is_empty());
            text.map(str::to_owned)
        };
        let deleted_at = text("deleteTime").and_then(|time| time.parse().ok());
        Some(DeletedChannel {
            id: text("objectId")?,
            name: text("displayName")?,
            channel_type: text("channelType").unwrap_or_else(|| "Standard".to_owned()),
            deleted_at,
            substrate_group_id: text("substrateGroupId"),
        })
    };
    channels.into_iter().flatten().filter_map(channel).collect()
}

impl<T: CsaTransport> TeamAdmin<T> {
    pub async fn deleted_channels(&self, team_thread_id: &str) -> Result<Vec<DeletedChannel>> {
        let kinds = ["standard", "private", "shared"]
            .map(|kind| json!({"Type": kind, "State": ["deleted"]}));
        let request = Request::with_body(
            Method::Put,
            self.teams_url(&format!("{}/allchannels", encode(team_thread_id))),
            json!({"Channels": kinds}),
        );
        let answer = self.middle_tier.send(with_headers(request)).await?;
        ensure_success(&answer)?;
        Ok(deleted_channels(&answer.body))
    }

    pub async fn restore_channel(
        &self,
        channel: ExistingChannel<'_>,
        mailbox: Mailbox<'_>,
    ) -> Result<()> {
        let answer = match channel.substrate_group_id {
            None => {
                let url = format!("{}/restore", self.middle_tier_channel_url(channel));
                let mut request = Request::get(url);
                request.method = Method::Patch;
                self.middle_tier.send(with_headers(request)).await?
            }
            Some(substrate_group_id) => {
                let channel_url =
                    self.provisioning_channel_path(channel, substrate_group_id, mailbox);
                let mut request = Request::get(format!("{channel_url}/restore"));
                request.method = Method::Patch;
                self.provisioning
                    .send(with_anchor(request, mailbox))
                    .await?
            }
        };
        refusal(&answer.body, "restore channel")?;
        ensure_success(&answer)
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::deleted_channels;

    #[test]
    fn only_deleted_channels_are_listed() {
        let answer = json!([
            {"objectId": "19:a@thread.tacv2", "displayName": "Old", "channelState": "Deleted",
             "channelType": "Private", "deleteTime": "2026-12-20T09:30:00Z", "substrateGroupId": "g"},
            {"objectId": "19:b@thread.tacv2", "displayName": "New", "channelState": "Active"},
            {"objectId": "19:c@thread.tacv2", "displayName": "Odd", "channelState": "Deleted",
             "deleteTime": "", "substrateGroupId": ""},
        ]);
        let listed = deleted_channels(&answer);
        assert_eq!(listed.len(), 2);
        assert_eq!(listed[0].substrate_group_id.as_deref(), Some("g"));
        assert!(listed[0].deleted_at.is_some());
        assert_eq!(listed[1].channel_type, "Standard");
        assert_eq!(
            (listed[1].deleted_at, &listed[1].substrate_group_id),
            (None, &None)
        );
        assert_eq!(deleted_channels(&json!({"value": answer})).len(), 2);
    }
}
