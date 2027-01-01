//! Invites for a team of the user to somebody else's shared channel. The user answers for the team.

use chrono::{DateTime, Utc};
use serde_json::{Value, json};
use session::{Method, Request};

use crate::error::Result;
use crate::language_settings::with_headers;
use crate::messages::{encode, ensure_success};
use crate::pins::CsaTransport;
use crate::team_admin::TeamAdmin;

const INVITATIONS: &str = "users/me/invitations";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InvitationState {
    /// Waits for the answer of the user.
    Sent,
    /// Teams checks the team the user accepted for.
    Validating,
    /// The owner of the channel has to agree.
    Pending,
    /// The owner of the channel said no.
    Declined,
    Revoked,
    Other,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChannelInvitation {
    pub id: String,
    pub state: InvitationState,
    pub channel_id: String,
    pub channel_name: String,
    /// The organization the channel belongs to.
    pub tenant_id: Option<String>,
    pub organization: Option<String>,
    pub inviter_mri: String,
    /// The team the user accepted for.
    pub team_name: Option<String>,
    pub expires_at: Option<DateTime<Utc>>,
}

fn filled(value: &Value) -> Option<String> {
    let text = value.as_str()?;
    (!text.is_empty()).then(|| text.to_owned())
}

fn invitation(value: &Value) -> Option<ChannelInvitation> {
    let channel_id = filled(&value["channelPrefixedId"]);
    Some(ChannelInvitation {
        id: filled(&value["id"])?,
        state: match value["state"].as_str().unwrap_or_default() {
            "Sent" => InvitationState::Sent,
            "Validating" => InvitationState::Validating,
            "Pending" => InvitationState::Pending,
            "Declined" => InvitationState::Declined,
            "Revoked" => InvitationState::Revoked,
            _ => InvitationState::Other,
        },
        channel_id: filled(&value["channelThreadId"]).unwrap_or_default(),
        channel_name: filled(&value["channelDisplayName"]).unwrap_or_default(),
        // `OID:<id>@<tenant>`
        tenant_id: channel_id.and_then(|id| Some(id.rsplit_once('@')?.1.to_owned())),
        organization: filled(&value["channelOrganizationName"]),
        inviter_mri: filled(&value["inviterMri"]).unwrap_or_default(),
        team_name: filled(&value["inviteeTeamDetails"]["displayName"]),
        expires_at: value["systemExpirationDateTime"]
            .as_str()
            .and_then(|text| DateTime::parse_from_rfc3339(text).ok())
            .map(|time| time.to_utc()),
    })
}

impl<T: CsaTransport> TeamAdmin<T> {
    pub async fn channel_invitations(&self) -> Result<Vec<ChannelInvitation>> {
        let request = Request::get(self.provisioning_url(INVITATIONS));
        let answer = self.provisioning.send(with_headers(request)).await?;
        ensure_success(&answer)?;
        let listed = answer.body["invitations"].as_array().into_iter().flatten();
        Ok(listed.filter_map(invitation).collect())
    }

    /// The owner of the channel still has to agree.
    pub async fn accept_channel_invitation(&self, id: &str, team_thread_id: &str) -> Result<()> {
        let path = format!("{INVITATIONS}/{}/accept", encode(id));
        let body = json!({"targetTeamThreadMri": team_thread_id});
        self.write_invitation(Request::with_body(
            Method::Post,
            self.provisioning_url(&path),
            body,
        ))
        .await
    }

    pub async fn decline_channel_invitation(&self, id: &str) -> Result<()> {
        let path = format!("{INVITATIONS}/{}/decline", encode(id));
        let mut request = Request::get(self.provisioning_url(&path));
        request.method = Method::Post;
        self.write_invitation(request).await
    }

    /// Clears one from the list, after the owner of the channel said no.
    pub async fn remove_channel_invitation(&self, id: &str) -> Result<()> {
        let path = format!("{INVITATIONS}/{}", encode(id));
        self.write_invitation(Request::delete(self.provisioning_url(&path)))
            .await
    }

    async fn write_invitation(&self, request: Request) -> Result<()> {
        let answer = self.provisioning.send(with_headers(request)).await?;
        ensure_success(&answer)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_invitation_is_read_and_one_without_id_is_left_out() {
        let read = invitation(&json!({
            "id": "one",
            "state": "Pending",
            "channelThreadId": "19:shared@thread.tacv2",
            "channelPrefixedId": "OID:channel@partner",
            "channelDisplayName": "Partners",
            "channelOrganizationName": "Fabrikam",
            "inviterMri": "8:orgid:ada",
            "inviteeTeamDetails": {"displayName": "Platform"},
            "systemExpirationDateTime": "2026-10-01T08:00:00.1234567Z",
        }))
        .unwrap();
        assert_eq!(read.state, InvitationState::Pending);
        assert_eq!(read.tenant_id.as_deref(), Some("partner"));
        assert_eq!(read.team_name.as_deref(), Some("Platform"));
        assert!(read.expires_at.is_some());
        let bare = invitation(&json!({"id": "two", "state": "New"})).unwrap();
        assert_eq!((bare.state, bare.tenant_id), (InvitationState::Other, None));
        assert!(invitation(&json!({"state": "Sent"})).is_none());
    }
}
