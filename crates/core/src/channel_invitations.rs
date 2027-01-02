use std::collections::HashMap;

use chatsvc::{ActivityRange, ChannelInvitation, InvitationState, TeamsActivity};
use chrono::{DateTime, Utc};

use crate::engine::SyncEngine;
use crate::error::Result;
use crate::join_requests::user_id;
use crate::remote::Remote as _;

/// Somebody asks the user to bring a shared channel into a team of theirs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReceivedInvitation {
    pub id: String,
    pub state: InvitationState,
    pub channel_id: String,
    pub channel_name: String,
    /// The organization of the channel, when it is not that of the user.
    pub external: bool,
    pub organization: Option<String>,
    pub inviter_id: String,
    pub inviter_name: String,
    pub team_name: Option<String>,
    pub expires_at: Option<DateTime<Utc>>,
}

fn received(
    invitation: ChannelInvitation,
    names: &HashMap<String, String>,
    my_tenant_id: Option<&str>,
) -> ReceivedInvitation {
    let inviter_id = user_id(&invitation.inviter_mri).to_owned();
    ReceivedInvitation {
        inviter_name: names.get(&inviter_id).cloned().unwrap_or_default(),
        external: match (&invitation.tenant_id, my_tenant_id) {
            (Some(theirs), Some(mine)) => !theirs.eq_ignore_ascii_case(mine),
            _ => false,
        },
        id: invitation.id,
        state: invitation.state,
        channel_id: invitation.channel_id,
        channel_name: invitation.channel_name,
        organization: invitation.organization,
        inviter_id,
        team_name: invitation.team_name,
        expires_at: invitation.expires_at,
    }
}

impl SyncEngine {
    pub async fn channel_invitations(&self) -> Result<Vec<ReceivedInvitation>> {
        let invitations = self.folder_source()?.channel_invitations().await?;
        if invitations.is_empty() {
            return Ok(Vec::new());
        }
        let mut people: Vec<String> = (invitations.iter())
            .map(|invitation| user_id(&invitation.inviter_mri).to_owned())
            .filter(|id| !id.is_empty())
            .collect();
        people.sort();
        people.dedup();
        // An invitation can be answered without the name of who sent it.
        let profiles = match self.remote.people_profiles(&people).await {
            Ok(profiles) => profiles,
            Err(error) => {
                self.report(format!("channel invitations: no names: {error}"));
                Vec::new()
            }
        };
        let names: HashMap<String, String> = (profiles.into_iter())
            .filter_map(|profile| Some((profile.user_id, profile.display_name?)))
            .collect();
        let mine = self.my_tenant_id().await.ok();
        Ok((invitations.into_iter())
            .map(|invitation| received(invitation, &names, mine.as_deref()))
            .collect())
    }

    pub async fn accept_channel_invitation(&self, id: &str, team_thread_id: &str) -> Result<()> {
        self.folder_source()?
            .accept_channel_invitation(id, team_thread_id)
            .await
    }

    pub async fn decline_channel_invitation(&self, id: &str) -> Result<()> {
        self.folder_source()?.decline_channel_invitation(id).await
    }

    pub async fn remove_channel_invitation(&self, id: &str) -> Result<()> {
        self.folder_source()?.remove_channel_invitation(id).await
    }

    pub async fn teams_activity(&self, range: ActivityRange) -> Result<TeamsActivity> {
        let activity = self.folder_source()?.teams_activity(range).await?;
        if let Some(reason) = &activity.cut_off {
            self.report(format!("team activity: some teams are missing: {reason}"));
        }
        Ok(activity)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_channel_of_another_organization_is_external() {
        let invitation = ChannelInvitation {
            id: "one".into(),
            state: InvitationState::Sent,
            channel_id: "19:shared@thread.tacv2".into(),
            channel_name: "Partners".into(),
            tenant_id: Some("Mine".into()),
            organization: None,
            inviter_mri: "8:orgid:ada".into(),
            team_name: None,
            expires_at: None,
        };
        let names = HashMap::from([("ada".to_owned(), "Ada".to_owned())]);
        let own = received(invitation.clone(), &names, Some("mine"));
        assert_eq!((own.inviter_name.as_str(), own.external), ("Ada", false));
        assert!(received(invitation.clone(), &names, Some("other")).external);
        assert!(!received(invitation, &names, None).external);
    }
}
