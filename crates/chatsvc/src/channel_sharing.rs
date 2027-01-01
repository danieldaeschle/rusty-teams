//! Sharing a shared channel with more people, with a team of the user, or with the team of
//! somebody else, whose owner gets an invite.

use serde_json::{Value, json};
use session::{Method, Request};

use crate::error::Result;
use crate::language_settings::with_headers;
use crate::messages::{encode, ensure_success};
use crate::pins::CsaTransport;
use crate::team_admin::{TeamAdmin, substrate_channel_id};

const PEOPLE_BATCH: usize = 20;
const MEMBER_ROLE: u8 = 1;
const ALREADY_THERE: &str = "ActiveLinkFound";

/// The group behind a shared channel, in the organization that owns it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SharedChannel<'a> {
    /// The team that owns the channel.
    pub team_group_id: &'a str,
    pub substrate_group_id: &'a str,
    pub tenant_id: &'a str,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ChannelShare {
    People(Vec<String>),
    /// Each of them accepts the invite for a team of theirs.
    TeamOwners(Vec<String>),
    /// A team the user owns.
    Team {
        group_id: String,
        thread_id: String,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ShareProblem {
    OtherOrg,
    ExternalPolicy,
    TooManyInvites,
    Guest,
    Unknown,
}

/// Somebody the channel could not be shared with.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ShareRefusal {
    pub user_id: String,
    pub problem: ShareProblem,
}

fn prefixed(id: &str, tenant_id: &str) -> String {
    format!("OID:{id}@{tenant_id}")
}

/// The id inside `OID:<id>@<tenant>` or `8:orgid:<id>`.
fn bare_id(id: &str) -> String {
    let id = id.split('@').next().unwrap_or(id);
    id.rsplit(':').next().unwrap_or(id).to_owned()
}

fn invite_refusals(answer: &Value) -> Vec<ShareRefusal> {
    let errors = answer["errors"].as_array().into_iter().flatten();
    errors
        .map(|error| {
            let user = (error["userPrefixedId"].as_str()).or_else(|| error["userId"].as_str());
            ShareRefusal {
                user_id: bare_id(user.unwrap_or_default()),
                problem: match error["errorCode"].as_str().unwrap_or_default() {
                    "XtapUnauthorized" => ShareProblem::OtherOrg,
                    "InviterUserPoliciesForbidExternalSharing" => ShareProblem::ExternalPolicy,
                    "InviteeMaxInvites" => ShareProblem::TooManyInvites,
                    "GuestOrExternallyAuthenticatedUserNotAllowed" => ShareProblem::Guest,
                    _ => ShareProblem::Unknown,
                },
            }
        })
        .collect()
}

fn member_refusals(answer: &Value) -> Vec<ShareRefusal> {
    let refused = answer["multipleStatus"].as_array().into_iter().flatten();
    refused
        .filter(|status| status["statusSubCode"] != ALREADY_THERE)
        .map(|status| ShareRefusal {
            user_id: bare_id(status["id"].as_str().unwrap_or_default()),
            problem: match status["statusSubCode"].as_str().unwrap_or_default() {
                "RoleCannotBeGuestForSharedChannelUser"
                | "ChannelSharingToExternalUserForbidden"
                | "ParentTeamAddingGuestsForbidden" => ShareProblem::Guest,
                _ => ShareProblem::Unknown,
            },
        })
        .collect()
}

impl<T: CsaTransport> TeamAdmin<T> {
    /// Returns the people it did not work for.
    pub async fn share_channel(
        &self,
        channel: SharedChannel<'_>,
        with: &ChannelShare,
    ) -> Result<Vec<ShareRefusal>> {
        let tenant = channel.tenant_id;
        let id = substrate_channel_id(channel.substrate_group_id, tenant);
        match with {
            ChannelShare::People(people) => {
                let team = encode(channel.team_group_id);
                let path = format!(
                    "teams/{team}/channels/{}/users?forceSync=false",
                    encode(&id)
                );
                let mut refused = Vec::new();
                for (index, batch) in people.chunks(PEOPLE_BATCH).enumerate() {
                    let users: Vec<Value> = (batch.iter())
                        .map(|user| json!({"id": prefixed(user, tenant), "role": MEMBER_ROLE}))
                        .collect();
                    match self.post_share(&path, json!({"users": users})).await {
                        Ok(answer) => refused.extend(member_refusals(&answer)),
                        Err(error) if index == 0 => return Err(error),
                        Err(_) => refused.extend(batch.iter().map(|user| ShareRefusal {
                            user_id: user.clone(),
                            problem: ShareProblem::Unknown,
                        })),
                    }
                }
                Ok(refused)
            }
            ChannelShare::TeamOwners(owners) => {
                let owners: Vec<String> =
                    owners.iter().map(|user| prefixed(user, tenant)).collect();
                let body = json!({"channelGroupId": id, "userPrefixedIds": owners});
                let path = format!("channels/{}/invitations", encode(&id));
                Ok(invite_refusals(&self.post_share(&path, body).await?))
            }
            ChannelShare::Team {
                group_id,
                thread_id,
            } => {
                let body = json!({
                    "teamPrefixedId": prefixed(group_id, tenant),
                    "teamThreadId": thread_id,
                });
                let options = "forceSync=false&allowAllTeams=true";
                let path = format!("channels/{}/linkedTeams?{options}", encode(&id));
                self.post_share(&path, body).await?;
                Ok(Vec::new())
            }
        }
    }

    /// The thread ids of the teams that see the channel, its own team too when it does.
    pub async fn teams_sharing_channel(&self, channel_id: &str) -> Result<Vec<String>> {
        let path = format!("channels/internal/{}/sharedWithTeams", encode(channel_id));
        let request = Request::get(self.provisioning_url(&path));
        let answer = self.provisioning.send(with_headers(request)).await?;
        ensure_success(&answer)?;
        let teams = answer.body["linkedTeams"].as_array().into_iter().flatten();
        Ok(teams
            .filter_map(|team| Some(team["teamThreadId"].as_str()?.to_owned()))
            .collect())
    }

    async fn post_share(&self, path: &str, body: Value) -> Result<Value> {
        let request = Request::with_body(Method::Post, self.provisioning_url(path), body);
        let answer = self.provisioning.send(with_headers(request)).await?;
        ensure_success(&answer)?;
        Ok(answer.body)
    }

    pub(crate) fn provisioning_url(&self, path: &str) -> String {
        format!(
            "https://teams.cloud.microsoft/fabric/{}/templates/api/{path}",
            self.region
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_people_teams_refused_are_named_with_the_reason() {
        let refusal = |user_id: &str, problem| ShareRefusal {
            user_id: user_id.to_owned(),
            problem,
        };
        let invites = json!({"errors": [
            {"errorCode": "InviteeMaxInvites", "userPrefixedId": "OID:ada@tenant"},
            {"errorCode": "XtapUnauthorized", "userId": "8:orgid:ben"},
            {"errorCode": "SomethingNew", "userPrefixedId": "OID:cem@tenant"},
        ]});
        assert_eq!(
            invite_refusals(&invites),
            [
                refusal("ada", ShareProblem::TooManyInvites),
                refusal("ben", ShareProblem::OtherOrg),
                refusal("cem", ShareProblem::Unknown),
            ]
        );
        assert!(invite_refusals(&json!({})).is_empty());
        let members = json!({"multipleStatus": [
            {"statusSubCode": "ParentTeamAddingGuestsForbidden", "id": "OID:ada@tenant"},
            {"statusSubCode": "ActiveLinkFound", "id": "OID:ben@tenant"},
        ]});
        assert_eq!(
            member_refusals(&members),
            [refusal("ada", ShareProblem::Guest)]
        );
    }
}
