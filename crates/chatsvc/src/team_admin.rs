use serde_json::{Value, json};
use session::{Method, Request, SPACES, Scope, Session};

use crate::error::{Error, Result};
use crate::language_settings::with_headers;
use crate::messages::{encode, ensure_success};
use crate::pins::{CsaTransport, DEFAULT_REGION, SessionTransport};

const MIDDLE_TIER_SCOPE: &str = "user_impersonation";
const PROVISIONING_RESOURCE: &str = "https://templates.teams.microsoft.com";
const PROVISIONING_SCOPE: &str = ".default";
const ANCHOR_HEADER: &str = "X-AnchorMailbox";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ChannelPrivacy {
    Standard,
    Private,
    /// With everyone on the team, or only with the people who are added to it.
    Shared {
        with_team: bool,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct NewChannel<'a> {
    pub team_thread_id: &'a str,
    pub group_id: &'a str,
    pub name: &'a str,
    pub description: &'a str,
    pub privacy: ChannelPrivacy,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ExistingChannel<'a> {
    pub team_thread_id: &'a str,
    pub group_id: &'a str,
    pub channel_id: &'a str,
    pub substrate_group_id: Option<&'a str>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ChannelEdit<'a> {
    pub name: Option<&'a str>,
    pub description: Option<&'a str>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Mailbox<'a> {
    pub object_id: &'a str,
    pub tenant_id: &'a str,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LeaveTeamOutcome {
    Left,
    /// A team keeps at least one owner.
    LastOwner,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TeamMemberChange {
    MakeOwner,
    MakeMember,
    Remove,
}

impl TeamMemberChange {
    fn update_type(self) -> &'static str {
        match self {
            TeamMemberChange::MakeOwner => "Promoted",
            TeamMemberChange::MakeMember => "Demoted",
            TeamMemberChange::Remove => "Left",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TeamMemberOutcome {
    Changed,
    LastOwner,
}

/// What an owner does with a whole team.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TeamChange {
    Edit {
        name: Option<String>,
        description: Option<String>,
        privacy: Option<TeamPrivacy>,
        /// From [`TeamCreation`].
        check_name: bool,
    },
    Archive {
        read_only_site: bool,
    },
    Restore,
    Delete,
}

/// What an owner does with one channel.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ChannelArchiving {
    Archive { read_only_site: bool },
    Restore,
}

fn team_edit_body(
    name: Option<&str>,
    description: Option<&str>,
    privacy: Option<TeamPrivacy>,
    check_name: bool,
) -> Value {
    let mut body = channel_edit_body(ChannelEdit { name, description });
    if let Some(privacy) = privacy {
        body["accessType"] = json!(privacy.access_type());
    }
    body["validationRequired"] = json!(check_name);
    body
}

/// The role number of a plain member in a bulk add; 1 is an owner.
const MEMBER_ROLE: u8 = 0;
const ADD_MEMBERS_BATCH: usize = 25;
const ERROR_RESULT: u64 = 2;
const ALREADY_MEMBER: &str = "UserAlreadyExists";

fn refused_users(answer: &Value) -> usize {
    let users = answer["value"]["updatedUsers"].as_array();
    users
        .into_iter()
        .flatten()
        .filter(|user| {
            let code = &user["resultCode"];
            let refused = code.as_u64() == Some(ERROR_RESULT) || code.as_str() == Some("Error");
            refused && user["errorType"].as_str() != Some(ALREADY_MEMBER)
        })
        .count()
}

/// A SharePoint folder that shows next to the channel's own files: "Class Materials" of a class
/// team, or one that somebody added to the channel.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LinkedFolder {
    pub title: String,
    pub web_url: String,
}

fn linked_folders(answer: &Value) -> Vec<LinkedFolder> {
    let folder = |entry: &Value| {
        let folder = &entry["object"];
        if !folder["type"].as_str()?.eq_ignore_ascii_case("sharepoint") {
            return None;
        }
        let path = folder["serverRelativeUrl"].as_str()?;
        let mut url = url::Url::parse(folder["siteUrl"].as_str()?).ok()?;
        if url.scheme() != "https" || path.is_empty() {
            return None;
        }
        // The path comes decoded and starts at the host, not at the site.
        url.set_path(path);
        url.set_query(None);
        url.set_fragment(None);
        Some(LinkedFolder {
            title: folder["title"].as_str().unwrap_or_default().to_owned(),
            web_url: url.into(),
        })
    };
    let entries = answer.as_array().or_else(|| answer["value"].as_array());
    entries.into_iter().flatten().filter_map(folder).collect()
}

/// A public team the user can join without asking its owners.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JoinableTeam {
    pub group_id: String,
    pub name: String,
    pub description: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JoinedByCode {
    pub team_thread_id: String,
    pub group_id: Option<String>,
}

fn joinable_teams(answer: &Value) -> Vec<JoinableTeam> {
    let text = |team: &Value, key: &str| team[key].as_str().unwrap_or_default().to_owned();
    let teams = answer["value"].as_array().into_iter().flatten();
    teams
        // Rules decide who is in a dynamic team, and a private one needs a request to its owners.
        .filter(|team| {
            team["accessType"].as_str() == Some("Public")
                && team["isDynamic"].as_bool() != Some(true)
        })
        .map(|team| JoinableTeam {
            group_id: text(team, "groupId"),
            name: text(team, "displayName"),
            description: text(team, "description"),
        })
        .filter(|team| !team.group_id.is_empty())
        .collect()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TeamPrivacy {
    Private,
    Public,
}

impl TeamPrivacy {
    fn access_type(self) -> u8 {
        match self {
            TeamPrivacy::Private => 1,
            TeamPrivacy::Public => 3,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct NewTeam<'a> {
    pub name: &'a str,
    pub description: &'a str,
    pub privacy: TeamPrivacy,
    /// From [`TeamCreation`]: the organization has rules for names, and Teams checks them.
    pub check_name: bool,
}

/// What the organization lets this user do. It is only there for somebody who may create teams.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TeamCreation {
    pub check_name: bool,
}

fn team_creation(answer: &Value) -> Option<TeamCreation> {
    let settings = answer.as_array().or_else(|| answer["value"].as_array())?;
    let settings = settings.first()?;
    let allows = |key: &str| settings[key].as_bool() == Some(true);
    allows("isUserAllowedToCreateTeam").then(|| TeamCreation {
        check_name: allows("isNameValidationRequired"),
    })
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CreateTeamOutcome {
    Created {
        team_thread_id: String,
        group_id: Option<String>,
    },
    NotAllowed,
    /// The name has a word the organization blocks, or no address can be made of it.
    NameRefused,
    /// The user has as many teams as the organization allows.
    LimitReached,
}

const NAME_REFUSALS: [&str; 4] = [
    "ContainsBlockedWord",
    "UnableToGenerateUniqueTeamAlias",
    "UnableToGenerateUniqueTeamAliasWithLongSuffix",
    "UnableToGenerateValidTeamAlias",
];

pub fn new_team_body(team: &NewTeam<'_>) -> Value {
    json!({
        "displayName": team.name,
        "description": team.description,
        "accessType": team.privacy.access_type(),
        "isTenantWide": false,
        "validationRequired": team.check_name,
    })
}

const LAST_CHANNEL_OWNER_CODE: &str = "OperationDeniedAsMemberIsLastAdminInChannel";
const LAST_OWNER_CODE: &str = "OperationDeniedAsMemberIsLastAdminInTeam";

impl Mailbox<'_> {
    fn anchor(&self) -> String {
        format!("OID:{}@{}", self.object_id, self.tenant_id)
    }
}

pub fn channel_edit_body(edit: ChannelEdit<'_>) -> Value {
    let mut body = json!({});
    if let Some(name) = edit.name {
        body["displayName"] = json!(name);
    }
    if let Some(description) = edit.description {
        body["description"] = json!(description);
    }
    body
}

pub(crate) fn substrate_channel_id(substrate_group_id: &str, tenant_id: &str) -> String {
    if substrate_group_id.starts_with("OID:") {
        substrate_group_id.to_owned()
    } else {
        format!("OID:{substrate_group_id}@{tenant_id}")
    }
}

pub fn standard_channel_body(channel: &NewChannel<'_>) -> Value {
    json!({
        "displayName": channel.name,
        "description": channel.description,
        "groupId": channel.group_id,
        "channelType": "Standard",
    })
}

/// A private or shared channel has a group of its own, the provisioning service makes it.
pub fn provisioned_channel_body(channel: &NewChannel<'_>) -> Value {
    let (channel_type, with_team) = match channel.privacy {
        ChannelPrivacy::Shared { with_team } => ("Shared", with_team),
        ChannelPrivacy::Standard | ChannelPrivacy::Private => ("Private", false),
    };
    json!({
        "spaceThreadId": channel.team_thread_id,
        "displayName": channel.name,
        "description": channel.description,
        "channelType": channel_type,
        "sharedWithParentTeam": with_team,
    })
}

pub struct TeamAdmin<T: CsaTransport = SessionTransport> {
    pub(crate) middle_tier: T,
    pub(crate) provisioning: T,
    pub(crate) region: String,
}

impl TeamAdmin<SessionTransport> {
    pub fn new(session: &Session) -> Self {
        TeamAdmin::with_transports(
            SessionTransport::with_scope(session, Scope::new(SPACES, MIDDLE_TIER_SCOPE)),
            SessionTransport::with_scope(
                session,
                Scope::new(PROVISIONING_RESOURCE, PROVISIONING_SCOPE),
            ),
            DEFAULT_REGION,
        )
    }
}

impl<T: CsaTransport> TeamAdmin<T> {
    pub fn with_transports(middle_tier: T, provisioning: T, region: &str) -> Self {
        TeamAdmin {
            middle_tier,
            provisioning,
            region: region.to_owned(),
        }
    }

    pub async fn create_channel(
        &self,
        channel: &NewChannel<'_>,
        mailbox: Mailbox<'_>,
    ) -> Result<()> {
        let answer = match channel.privacy {
            ChannelPrivacy::Standard => {
                let url = format!(
                    "https://teams.cloud.microsoft/api/mt/{}/beta/teams/{}/channels",
                    self.region,
                    encode(channel.team_thread_id)
                );
                self.middle_tier
                    .send(with_headers(Request::with_body(
                        Method::Post,
                        url,
                        standard_channel_body(channel),
                    )))
                    .await?
            }
            ChannelPrivacy::Private | ChannelPrivacy::Shared { .. } => {
                let url = format!(
                    "https://teams.cloud.microsoft/fabric/{}/templates/api/teams/{}/channels?forceSync=false",
                    self.region, channel.group_id
                );
                let request =
                    Request::with_body(Method::Post, url, provisioned_channel_body(channel));
                self.provisioning
                    .send(with_anchor(request, mailbox))
                    .await?
            }
        };
        ensure_success(&answer)
    }

    /// Send only modality. The channel editor also writes name and description.
    pub async fn set_channel_layout(
        &self,
        channel: ExistingChannel<'_>,
        threaded: bool,
    ) -> Result<()> {
        if channel.substrate_group_id.is_some() {
            return Err(Error::UnexpectedAnswer(
                "expected a standard channel".into(),
            ));
        }
        let answer = self
            .middle_tier
            .send(with_headers(Request::with_body(
                Method::Patch,
                self.middle_tier_channel_url(channel),
                json!({"chatModalityType": if threaded {"Conversational"} else {"PostReply"}}),
            )))
            .await?;
        ensure_success(&answer)
    }

    pub async fn update_channel(
        &self,
        channel: ExistingChannel<'_>,
        edit: ChannelEdit<'_>,
        mailbox: Mailbox<'_>,
    ) -> Result<()> {
        let body = channel_edit_body(edit);
        let answer = match channel.substrate_group_id {
            None => {
                self.middle_tier
                    .send(with_headers(Request::with_body(
                        Method::Patch,
                        self.middle_tier_channel_url(channel),
                        body,
                    )))
                    .await?
            }
            Some(substrate_group_id) => {
                let request = Request::with_body(
                    Method::Patch,
                    self.provisioning_channel_url(channel, substrate_group_id, mailbox),
                    body,
                );
                self.provisioning
                    .send(with_anchor(request, mailbox))
                    .await?
            }
        };
        ensure_success(&answer)
    }

    pub async fn delete_channel(
        &self,
        channel: ExistingChannel<'_>,
        mailbox: Mailbox<'_>,
    ) -> Result<()> {
        let answer = match channel.substrate_group_id {
            None => {
                self.middle_tier
                    .send(with_headers(Request::with_body(
                        Method::Delete,
                        self.middle_tier_channel_url(channel),
                        json!({}),
                    )))
                    .await?
            }
            Some(substrate_group_id) => {
                let request = Request::delete(self.provisioning_channel_url(
                    channel,
                    substrate_group_id,
                    mailbox,
                ));
                self.provisioning
                    .send(with_anchor(request, mailbox))
                    .await?
            }
        };
        ensure_success(&answer)
    }

    /// Teams sends the picture itself as the body, and calls it JSON.
    pub async fn set_team_picture(
        &self,
        team_thread_id: &str,
        group_id: &str,
        picture_base64: &str,
    ) -> Result<()> {
        let mut request = Request::get(self.teams_url(&format!(
            "{}/profilepicture?threadId={}",
            encode(group_id),
            encode(team_thread_id)
        )));
        request.method = Method::Post;
        request.body_base64 = Some(picture_base64.to_owned());
        let mut request = with_headers(request);
        request
            .headers
            .push(("Content-Type".to_owned(), "application/json".to_owned()));
        let answer = self.middle_tier.send(request).await?;
        refusal(&answer.body, "team picture")?;
        ensure_success(&answer)
    }

    pub async fn leave_channel(
        &self,
        team_thread_id: &str,
        channel_id: &str,
        my_user_id: &str,
    ) -> Result<LeaveTeamOutcome> {
        let answer = self
            .middle_tier
            .send(with_headers(Request::delete(format!(
                "https://teams.cloud.microsoft/api/mt/{}/beta/teams/{}/channels/{}/members/{}",
                self.region,
                encode(team_thread_id),
                encode(channel_id),
                encode(&format!("8:orgid:{my_user_id}"))
            ))))
            .await?;
        if answer.body.to_string().contains(LAST_CHANNEL_OWNER_CODE) {
            return Ok(LeaveTeamOutcome::LastOwner);
        }
        ensure_success(&answer).map(|()| LeaveTeamOutcome::Left)
    }

    pub async fn leave_team(
        &self,
        team_thread_id: &str,
        group_id: &str,
        my_user_id: &str,
    ) -> Result<LeaveTeamOutcome> {
        let outcome = self
            .update_membership(team_thread_id, group_id, my_user_id, "DemotedAndLeft")
            .await?;
        Ok(match outcome {
            TeamMemberOutcome::Changed => LeaveTeamOutcome::Left,
            TeamMemberOutcome::LastOwner => LeaveTeamOutcome::LastOwner,
        })
    }

    pub async fn change_team(
        &self,
        team_thread_id: &str,
        group_id: &str,
        change: &TeamChange,
    ) -> Result<()> {
        let team = format!(
            "https://teams.cloud.microsoft/api/mt/{}/beta/teams/{}",
            self.region,
            encode(team_thread_id)
        );
        let group = format!(
            "https://teams.cloud.microsoft/fabric/{}/templates/api/groups/{}",
            self.region,
            encode(group_id)
        );
        let (service, request) = match change {
            TeamChange::Edit {
                name,
                description,
                privacy,
                check_name,
            } => {
                let body = team_edit_body(
                    name.as_deref(),
                    description.as_deref(),
                    *privacy,
                    *check_name,
                );
                (
                    &self.middle_tier,
                    Request::with_body(Method::Patch, team, body),
                )
            }
            TeamChange::Archive { read_only_site } => {
                let site = if *read_only_site {
                    "?setSpoSiteReadOnlyForMembers=true"
                } else {
                    ""
                };
                let url = format!("{group}/archive{site}");
                (
                    &self.provisioning,
                    Request::with_body(Method::Post, url, Value::Null),
                )
            }
            TeamChange::Restore => (
                &self.provisioning,
                Request::with_body(Method::Post, format!("{group}/unarchive"), Value::Null),
            ),
            TeamChange::Delete => (&self.middle_tier, Request::delete(format!("{team}/delete"))),
        };
        let answer = service.send(with_headers(request)).await?;
        refusal(&answer.body, "team change")?;
        ensure_success(&answer)
    }

    /// `group_id` names the team that owns the channel.
    pub async fn archive_channel(
        &self,
        group_id: &str,
        channel_id: &str,
        change: ChannelArchiving,
    ) -> Result<()> {
        let action = match change {
            ChannelArchiving::Archive {
                read_only_site: true,
            } => "archive?setSpoSiteReadOnlyForMembers=true",
            ChannelArchiving::Archive { .. } => "archive",
            ChannelArchiving::Restore => "unarchive",
        };
        let url = format!(
            "https://teams.cloud.microsoft/fabric/{}/templates/api/teams/{}/channels/{}/{action}",
            self.region,
            encode(group_id),
            encode(channel_id)
        );
        let request = Request::with_body(Method::Post, url, Value::Null);
        let answer = self.provisioning.send(with_headers(request)).await?;
        if answer.status == 400 && already_so(&answer.body) {
            return Ok(());
        }
        refusal(&answer.body, "archive channel")?;
        ensure_success(&answer)
    }

    pub async fn change_team_member(
        &self,
        team_thread_id: &str,
        group_id: &str,
        user_id: &str,
        change: TeamMemberChange,
    ) -> Result<TeamMemberOutcome> {
        self.update_membership(team_thread_id, group_id, user_id, change.update_type())
            .await
    }

    /// Updates moderators on a shared or private channel via the provisioning service.
    pub async fn set_channel_moderators(
        &self,
        channel_id: &str,
        updates: &[crate::ModeratorUpdate],
    ) -> Result<()> {
        let users: Vec<Value> = updates
            .iter()
            .map(|update| {
                let id = update
                    .user_id
                    .strip_prefix("8:orgid:")
                    .unwrap_or(&update.user_id);
                json!({
                    "id": id,
                    "isModerator": update.is_moderator,
                })
            })
            .collect();
        let url = format!(
            "https://teams.cloud.microsoft/fabric/{}/templates/api/channels/{}/members",
            self.region,
            encode(channel_id)
        );
        let request = Request::with_body(Method::Put, url, json!({ "users": users }));
        let answer = self.provisioning.send(with_headers(request)).await?;
        ensure_success(&answer)?;
        if answer.body["results"].as_array().is_some_and(|results| {
            results
                .iter()
                .any(|r| r["status"].as_str() == Some("Failed"))
        }) {
            return Err(Error::UnexpectedAnswer(
                "channel moderator update failed".into(),
            ));
        }
        Ok(())
    }

    pub async fn linked_folders(&self, channel_id: &str) -> Result<Vec<LinkedFolder>> {
        let answer = self
            .middle_tier
            .send(with_headers(Request::get(format!(
                "https://teams.cloud.microsoft/api/mt/{}/beta/channels/{}/documentlibraries",
                self.region,
                encode(channel_id)
            ))))
            .await?;
        ensure_success(&answer)?;
        Ok(linked_folders(&answer.body))
    }

    /// Suggested teams, or those that match `query`.
    pub async fn joinable_teams(&self, query: Option<&str>) -> Result<Vec<JoinableTeam>> {
        let path = match query {
            None => "suggested?accessType=All&enableFallback=true".to_owned(),
            Some(query) => format!(
                "find?keywords={}&accessType=All&enableKeywordSearch=true&top=100&skipToken=",
                encode(query)
            ),
        };
        let answer = self
            .middle_tier
            .send(with_headers(Request::get(self.teams_url(&path))))
            .await?;
        ensure_success(&answer)?;
        Ok(joinable_teams(&answer.body))
    }

    /// `None` when the organization does not let the user create teams.
    pub async fn team_creation(&self, my_user_id: &str) -> Result<Option<TeamCreation>> {
        let answer = self
            .middle_tier
            .send(with_headers(Request::with_body(
                Method::Post,
                format!(
                    "https://teams.cloud.microsoft/api/mt/{}/beta/users/groupsSettings",
                    self.region
                ),
                json!([my_user_id]),
            )))
            .await?;
        ensure_success(&answer)?;
        Ok(team_creation(&answer.body))
    }

    pub async fn create_team(&self, team: &NewTeam<'_>) -> Result<CreateTeamOutcome> {
        let answer = self
            .middle_tier
            .send(with_headers(Request::with_body(
                Method::Post,
                self.teams_url("create"),
                new_team_body(team),
            )))
            .await?;
        let body = &answer.body;
        let code = [&body["errorCode"], &body["errors"][0]["errorCode"]]
            .into_iter()
            .filter_map(Value::as_str)
            .find(|code| !code.is_empty());
        match code {
            Some(code) if NAME_REFUSALS.contains(&code) => {
                return Ok(CreateTeamOutcome::NameRefused);
            }
            Some("AadGroupCreationLimitExceeded") => return Ok(CreateTeamOutcome::LimitReached),
            _ if answer.status == 403 => return Ok(CreateTeamOutcome::NotAllowed),
            Some(code) => return Err(Error::UnexpectedAnswer(format!("create team: {code}"))),
            None => ensure_success(&answer)?,
        }
        let team = &body["value"];
        let thread_id = team["skypeThreadId"].as_str().unwrap_or_default();
        if thread_id.is_empty() {
            return Err(Error::UnexpectedAnswer(
                "create team: no team in the answer".to_owned(),
            ));
        }
        Ok(CreateTeamOutcome::Created {
            team_thread_id: thread_id.to_owned(),
            group_id: team["siteInfo"]["groupId"].as_str().map(str::to_owned),
        })
    }

    pub async fn join_team(&self, group_id: &str) -> Result<()> {
        let mut request =
            Request::get(self.teams_url(&format!("joinRequest/{}", encode(group_id))));
        request.method = Method::Post;
        let answer = self.middle_tier.send(with_headers(request)).await?;
        refusal(&answer.body, "join team")?;
        ensure_success(&answer)
    }

    /// `None` when Teams does not know the code.
    pub async fn join_team_by_code(&self, code: &str) -> Result<Option<JoinedByCode>> {
        let answer = self
            .middle_tier
            .send(with_headers(Request::with_body(
                Method::Post,
                self.teams_url("joinByCode?restrictJoinToPublicTeam=false"),
                json!(code),
            )))
            .await?;
        if matches!(answer.status, 400 | 403 | 404) {
            return Ok(None);
        }
        ensure_success(&answer)?;
        let team = &answer.body["value"];
        Ok(team["skypeThreadId"]
            .as_str()
            .filter(|thread_id| !thread_id.is_empty())
            .map(|thread_id| JoinedByCode {
                team_thread_id: thread_id.to_owned(),
                group_id: team["siteInfo"]["groupId"].as_str().map(str::to_owned),
            }))
    }

    pub(crate) fn teams_url(&self, path: &str) -> String {
        format!(
            "https://teams.cloud.microsoft/api/mt/{}/beta/teams/{path}",
            self.region
        )
    }

    pub(crate) fn channels_url(&self, path: &str) -> String {
        format!(
            "https://teams.cloud.microsoft/api/mt/{}/beta/channels/{path}",
            self.region
        )
    }

    /// Adds them as members. The answer counts the people Teams did not take.
    pub async fn add_team_members(
        &self,
        team_thread_id: &str,
        group_id: &str,
        user_ids: &[String],
    ) -> Result<usize> {
        let mut refused = 0;
        for batch in user_ids.chunks(ADD_MEMBERS_BATCH) {
            let users: Vec<Value> = batch
                .iter()
                .map(|user_id| json!({"mri": format!("8:orgid:{user_id}"), "role": MEMBER_ROLE}))
                .collect();
            let answer = self
                .middle_tier
                .send(with_headers(Request::with_body(
                    Method::Put,
                    format!(
                        "https://teams.cloud.microsoft/api/mt/{}/beta/teams/{}/bulkUpdateRoledMembers",
                        self.region,
                        encode(team_thread_id)
                    ),
                    json!({"users": users, "groupId": group_id}),
                )))
                .await?;
            refusal(&answer.body, "add team members")?;
            ensure_success(&answer)?;
            refused += refused_users(&answer.body);
        }
        Ok(refused)
    }

    async fn update_membership(
        &self,
        team_thread_id: &str,
        group_id: &str,
        user_id: &str,
        update_type: &str,
    ) -> Result<TeamMemberOutcome> {
        let answer = self
            .middle_tier
            .send(with_headers(Request::with_body(
                Method::Put,
                format!(
                    "https://teams.cloud.microsoft/api/mt/{}/beta/teams/{}/members",
                    self.region,
                    encode(team_thread_id)
                ),
                json!({
                    "userMri": format!("8:orgid:{user_id}"),
                    "updateType": update_type,
                    "groupId": group_id,
                }),
            )))
            .await?;
        // A refusal can also come with status 200 and only the code in the body.
        match answer.body["errorCode"].as_str().unwrap_or_default() {
            LAST_OWNER_CODE => Ok(TeamMemberOutcome::LastOwner),
            "" => ensure_success(&answer).map(|()| TeamMemberOutcome::Changed),
            code => Err(Error::UnexpectedAnswer(format!(
                "team membership {update_type}: {code}"
            ))),
        }
    }

    pub(crate) fn middle_tier_channel_url(&self, channel: ExistingChannel<'_>) -> String {
        format!(
            "https://teams.cloud.microsoft/api/mt/{}/beta/teams/{}/channels/{}",
            self.region,
            encode(channel.team_thread_id),
            encode(channel.channel_id)
        )
    }

    fn provisioning_channel_url(
        &self,
        channel: ExistingChannel<'_>,
        substrate_group_id: &str,
        mailbox: Mailbox<'_>,
    ) -> String {
        let channel = self.provisioning_channel_path(channel, substrate_group_id, mailbox);
        format!("{channel}?forceSync=false")
    }

    pub(crate) fn provisioning_channel_path(
        &self,
        channel: ExistingChannel<'_>,
        substrate_group_id: &str,
        mailbox: Mailbox<'_>,
    ) -> String {
        format!(
            "https://teams.cloud.microsoft/fabric/{}/templates/api/teams/{}/channels/{}",
            self.region,
            channel.group_id,
            encode(&substrate_channel_id(substrate_group_id, mailbox.tenant_id))
        )
    }
}

/// Somebody else was faster.
fn already_so(body: &Value) -> bool {
    let text = body.to_string();
    text.contains("Channel already archived.") || text.contains("Channel already unarchived.")
}

/// A refusal can also come with status 200 and only the code in the body.
pub(crate) fn refusal(body: &Value, action: &str) -> Result<()> {
    match body["errorCode"].as_str().unwrap_or_default() {
        "" => Ok(()),
        code => Err(Error::UnexpectedAnswer(format!("{action}: {code}"))),
    }
}

pub(crate) fn with_anchor(request: Request, mailbox: Mailbox<'_>) -> Request {
    let mut request = with_headers(request);
    request
        .headers
        .push((ANCHOR_HEADER.to_owned(), mailbox.anchor()));
    request
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;

    use session::ApiResponse;

    use super::*;

    #[derive(Default)]
    struct Recorder {
        requests: Mutex<Vec<Request>>,
        refusal: Option<&'static str>,
    }

    impl CsaTransport for &Recorder {
        async fn send(&self, request: Request) -> Result<ApiResponse> {
            self.requests.lock().unwrap().push(request);
            Ok(ApiResponse {
                status: if self.refusal.is_some() { 400 } else { 200 },
                retry_after: None,
                body: self
                    .refusal
                    .map_or(Value::Null, |code| json!({"errorCode": code})),
            })
        }
    }

    struct Answer(u16, Value);

    impl CsaTransport for &Answer {
        async fn send(&self, _: Request) -> Result<ApiResponse> {
            Ok(ApiResponse {
                status: self.0,
                retry_after: None,
                body: self.1.clone(),
            })
        }
    }

    fn channel(privacy: ChannelPrivacy) -> NewChannel<'static> {
        NewChannel {
            team_thread_id: "19:team@thread.skype",
            group_id: "group-1",
            name: "Planning",
            description: "",
            privacy,
        }
    }

    const MAILBOX: Mailbox<'static> = Mailbox {
        object_id: "me",
        tenant_id: "tenant",
    };

    #[tokio::test]
    async fn standard_channels_go_to_the_middle_tier() {
        let middle_tier = Recorder::default();
        let provisioning = Recorder::default();
        let admin = TeamAdmin::with_transports(&middle_tier, &provisioning, "emea");
        admin
            .create_channel(&channel(ChannelPrivacy::Standard), MAILBOX)
            .await
            .unwrap();
        let requests = middle_tier.requests.lock().unwrap();
        assert_eq!(
            requests[0].url,
            "https://teams.cloud.microsoft/api/mt/emea/beta/teams/19%3Ateam%40thread.skype/channels"
        );
        assert_eq!(
            requests[0].body.as_ref().unwrap()["channelType"],
            "Standard"
        );
        assert_eq!(requests[0].body.as_ref().unwrap()["groupId"], "group-1");
        assert!(provisioning.requests.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn private_channels_go_to_provisioning_with_the_mailbox_anchor() {
        let middle_tier = Recorder::default();
        let provisioning = Recorder::default();
        let admin = TeamAdmin::with_transports(&middle_tier, &provisioning, "emea");
        admin
            .create_channel(&channel(ChannelPrivacy::Private), MAILBOX)
            .await
            .unwrap();
        let requests = provisioning.requests.lock().unwrap();
        assert_eq!(
            requests[0].url,
            "https://teams.cloud.microsoft/fabric/emea/templates/api/teams/group-1/channels?forceSync=false"
        );
        assert!(
            requests[0]
                .headers
                .contains(&(ANCHOR_HEADER.to_owned(), "OID:me@tenant".to_owned()))
        );
        let body = requests[0].body.as_ref().unwrap();
        assert_eq!(body["spaceThreadId"], "19:team@thread.skype");
        assert_eq!(body["channelType"], "Private");
        assert!(middle_tier.requests.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn a_member_is_promoted_demoted_or_removed() {
        for (change, update_type) in [
            (TeamMemberChange::MakeOwner, "Promoted"),
            (TeamMemberChange::MakeMember, "Demoted"),
            (TeamMemberChange::Remove, "Left"),
        ] {
            let middle_tier = Recorder::default();
            let provisioning = Recorder::default();
            let admin = TeamAdmin::with_transports(&middle_tier, &provisioning, "emea");
            let outcome = admin
                .change_team_member("19:team@thread.skype", "group-1", "ana", change)
                .await;
            assert_eq!(outcome.unwrap(), TeamMemberOutcome::Changed);
            let requests = middle_tier.requests.lock().unwrap();
            assert_eq!(
                requests[0].body.as_ref().unwrap(),
                &json!({"userMri": "8:orgid:ana", "updateType": update_type, "groupId": "group-1"})
            );
        }
    }

    #[tokio::test]
    async fn added_people_become_members_not_owners() {
        let middle_tier = Recorder::default();
        let provisioning = Recorder::default();
        let admin = TeamAdmin::with_transports(&middle_tier, &provisioning, "emea");
        let people: Vec<String> = (0..26).map(|index| format!("user-{index}")).collect();
        let refused = admin
            .add_team_members("19:team@thread.skype", "group-1", &people)
            .await;
        assert_eq!(refused.unwrap(), 0);
        let requests = middle_tier.requests.lock().unwrap();
        assert_eq!(
            (requests[0].method, requests[0].url.as_str()),
            (
                Method::Put,
                "https://teams.cloud.microsoft/api/mt/emea/beta/teams/19%3Ateam%40thread.skype/bulkUpdateRoledMembers"
            )
        );
        assert_eq!(
            requests[1].body.as_ref().unwrap(),
            &json!({"users": [{"mri": "8:orgid:user-25", "role": 0}], "groupId": "group-1"})
        );
    }

    #[test]
    fn folders_linked_to_a_channel_get_their_address() {
        let answer = json!([
            {"id": "1", "type": "sharepoint", "object": {
                "type": "sharepoint", "title": "Class Materials", "libraryType": "classMaterials",
                "siteUrl": "https://contoso.sharepoint.com/sites/Biology",
                "serverRelativeUrl": "/sites/Biology/Class Materials"}},
            {"id": "2", "type": "box", "object": {"type": "box", "title": "Elsewhere"}},
            {"id": "3", "object": {"type": "sharepoint", "siteUrl": "http://contoso.example",
                "serverRelativeUrl": "/a"}},
        ]);
        assert_eq!(
            linked_folders(&answer),
            [LinkedFolder {
                title: "Class Materials".into(),
                web_url: "https://contoso.sharepoint.com/sites/Biology/Class%20Materials".into(),
            }]
        );
        assert!(linked_folders(&json!([])).is_empty());
        assert!(linked_folders(&Value::Null).is_empty());
    }

    #[test]
    fn only_public_teams_without_membership_rules_are_offered() {
        let answer = json!({"value": [
            {"groupId": "g1", "displayName": "Cycling", "description": "Rides", "accessType": "Public", "isDynamic": false},
            {"groupId": "g2", "displayName": "Board", "accessType": "Private"},
            {"groupId": "g3", "displayName": "Everyone", "accessType": "Public", "isDynamic": true},
            {"displayName": "No id", "accessType": "Public"},
        ]});
        assert_eq!(
            joinable_teams(&answer),
            [JoinableTeam {
                group_id: "g1".into(),
                name: "Cycling".into(),
                description: "Rides".into(),
            }]
        );
        assert!(joinable_teams(&Value::Null).is_empty());
    }

    #[tokio::test]
    async fn teams_are_found_and_joined_like_in_teams_web() {
        let middle_tier = Recorder::default();
        let provisioning = Recorder::default();
        let admin = TeamAdmin::with_transports(&middle_tier, &provisioning, "emea");
        admin.joinable_teams(None).await.unwrap();
        admin.joinable_teams(Some("a & b")).await.unwrap();
        admin.join_team("group-1").await.unwrap();
        assert_eq!(admin.join_team_by_code("abc123").await.unwrap(), None);
        let requests = middle_tier.requests.lock().unwrap();
        let base = "https://teams.cloud.microsoft/api/mt/emea/beta/teams";
        let sent: Vec<_> = requests
            .iter()
            .map(|request| (request.method, request.url.replace(base, "")))
            .collect();
        assert_eq!(sent[0].1, "/suggested?accessType=All&enableFallback=true");
        assert!(
            sent[1]
                .1
                .starts_with("/find?keywords=a%20%26%20b&accessType=All")
        );
        assert_eq!(sent[2], (Method::Post, "/joinRequest/group-1".to_owned()));
        assert_eq!(sent[3].0, Method::Post);
        assert_eq!(requests[3].body, Some(json!("abc123")));
    }

    #[test]
    fn teams_are_created_only_where_the_organization_allows_it() {
        let settings = |allowed: bool, names: bool| {
            json!([{
                "isUserAllowedToCreateTeam": allowed,
                "isNameValidationRequired": names,
            }])
        };
        let creation = |check_name| Some(TeamCreation { check_name });
        assert_eq!(team_creation(&settings(true, false)), creation(false));
        assert_eq!(team_creation(&settings(true, true)), creation(true));
        assert_eq!(team_creation(&settings(false, true)), None);
        assert_eq!(team_creation(&json!([])), None);
        assert_eq!(team_creation(&Value::Null), None);
    }

    #[tokio::test]
    async fn a_refused_team_says_why() {
        let team = NewTeam {
            name: "Planning",
            description: "",
            privacy: TeamPrivacy::Private,
            check_name: false,
        };
        for (refusal, expected) in [
            ("ContainsBlockedWord", Some(CreateTeamOutcome::NameRefused)),
            (
                "AadGroupCreationLimitExceeded",
                Some(CreateTeamOutcome::LimitReached),
            ),
            ("Request_ThrottledTemporarily", None),
        ] {
            let middle_tier = Recorder {
                refusal: Some(refusal),
                ..Recorder::default()
            };
            let provisioning = Recorder::default();
            let admin = TeamAdmin::with_transports(&middle_tier, &provisioning, "emea");
            assert_eq!(admin.create_team(&team).await.ok(), expected, "{refusal}");
        }
    }

    #[tokio::test]
    async fn a_team_is_only_created_when_the_answer_has_it() {
        let team = NewTeam {
            name: "Planning",
            description: "",
            privacy: TeamPrivacy::Public,
            check_name: true,
        };
        let created = CreateTeamOutcome::Created {
            team_thread_id: "19:team".into(),
            group_id: None,
        };
        let nested = json!({"errors": [{"errorCode": "ContainsBlockedWord"}]});
        for (status, body, expected) in [
            (
                200,
                json!({"errorCode": "", "value": {"skypeThreadId": "19:team"}}),
                Some(created),
            ),
            (200, Value::Null, None),
            (400, nested, Some(CreateTeamOutcome::NameRefused)),
            (403, Value::Null, Some(CreateTeamOutcome::NotAllowed)),
        ] {
            let middle_tier = Answer(status, body.clone());
            let admin = TeamAdmin::with_transports(&middle_tier, &middle_tier, "emea");
            assert_eq!(admin.create_team(&team).await.ok(), expected, "{body}");
        }
        assert_eq!(new_team_body(&team)["accessType"], 3);
    }

    #[tokio::test]
    async fn the_settings_of_the_own_user_are_asked_for() {
        let middle_tier = Recorder::default();
        let admin = TeamAdmin::with_transports(&middle_tier, &middle_tier, "emea");
        assert_eq!(admin.team_creation("me").await.unwrap(), None);
        let requests = middle_tier.requests.lock().unwrap();
        assert_eq!(
            requests[0].url,
            "https://teams.cloud.microsoft/api/mt/emea/beta/users/groupsSettings"
        );
        assert_eq!(requests[0].body, Some(json!(["me"])));
    }

    #[test]
    fn only_real_refusals_of_added_people_count() {
        let answer = json!({"value": {"updatedUsers": [
            {"resultCode": 0},
            {"resultCode": "Accepted"},
            {"resultCode": 2, "errorType": "MemberInviteeBlocked"},
            {"resultCode": "Error", "errorType": "UserAlreadyExists"},
            {"resultCode": "Error"},
        ]}});
        assert_eq!(refused_users(&answer), 2);
        assert_eq!(refused_users(&Value::Null), 0);
    }

    #[tokio::test]
    async fn leaving_a_team_takes_the_own_membership_off_it() {
        for (refusal, expected) in [
            (None, Some(LeaveTeamOutcome::Left)),
            (Some(LAST_OWNER_CODE), Some(LeaveTeamOutcome::LastOwner)),
            (Some("Forbidden"), None),
        ] {
            let middle_tier = Recorder {
                refusal,
                ..Recorder::default()
            };
            let provisioning = Recorder::default();
            let admin = TeamAdmin::with_transports(&middle_tier, &provisioning, "emea");
            let outcome = admin
                .leave_team("19:team@thread.skype", "group-1", "me")
                .await;
            assert_eq!(outcome.ok(), expected, "{refusal:?}");
            let requests = middle_tier.requests.lock().unwrap();
            assert_eq!(
                (requests[0].method, requests[0].url.as_str()),
                (
                    Method::Put,
                    "https://teams.cloud.microsoft/api/mt/emea/beta/teams/19%3Ateam%40thread.skype/members"
                )
            );
            assert_eq!(
                requests[0].body.as_ref().unwrap(),
                &json!({"userMri": "8:orgid:me", "updateType": "DemotedAndLeft", "groupId": "group-1"})
            );
        }
    }

    const STANDARD: ExistingChannel<'static> = ExistingChannel {
        team_thread_id: "19:team@thread.skype",
        group_id: "group-1",
        channel_id: "19:channel@thread.skype",
        substrate_group_id: None,
    };

    #[test]
    fn channel_edit_description_does_not_resend_the_old_name() {
        for description in ["New description", ""] {
            assert_eq!(
                channel_edit_body(ChannelEdit {
                    name: None,
                    description: Some(description)
                }),
                json!({"description": description})
            );
        }
    }

    #[tokio::test]
    async fn standard_channel_edits_and_deletes_go_to_the_middle_tier() {
        let middle_tier = Recorder::default();
        let provisioning = Recorder::default();
        let admin = TeamAdmin::with_transports(&middle_tier, &provisioning, "emea");
        let edit = ChannelEdit {
            name: Some("Renamed"),
            description: None,
        };
        admin.update_channel(STANDARD, edit, MAILBOX).await.unwrap();
        admin.delete_channel(STANDARD, MAILBOX).await.unwrap();
        let requests = middle_tier.requests.lock().unwrap();
        let url = "https://teams.cloud.microsoft/api/mt/emea/beta/teams/19%3Ateam%40thread.skype/channels/19%3Achannel%40thread.skype";
        assert_eq!(
            (requests[0].method, requests[0].url.as_str()),
            (Method::Patch, url)
        );
        assert_eq!(
            requests[0].body.as_ref().unwrap(),
            &json!({"displayName": "Renamed"})
        );
        assert_eq!(
            (requests[1].method, requests[1].url.as_str()),
            (Method::Delete, url)
        );
        assert!(provisioning.requests.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn private_channel_edits_and_deletes_go_to_provisioning_by_substrate_id() {
        let middle_tier = Recorder::default();
        let provisioning = Recorder::default();
        let admin = TeamAdmin::with_transports(&middle_tier, &provisioning, "emea");
        let private = ExistingChannel {
            substrate_group_id: Some("substrate-1"),
            ..STANDARD
        };
        let edit = ChannelEdit {
            name: Some("Renamed"),
            description: Some("About"),
        };
        admin.update_channel(private, edit, MAILBOX).await.unwrap();
        admin.delete_channel(private, MAILBOX).await.unwrap();
        let requests = provisioning.requests.lock().unwrap();
        let url = "https://teams.cloud.microsoft/fabric/emea/templates/api/teams/group-1/channels/OID%3Asubstrate-1%40tenant?forceSync=false";
        assert_eq!(
            (requests[0].method, requests[0].url.as_str()),
            (Method::Patch, url)
        );
        assert_eq!(
            requests[0].body.as_ref().unwrap(),
            &json!({"displayName": "Renamed", "description": "About"})
        );
        assert_eq!(
            (requests[1].method, requests[1].url.as_str()),
            (Method::Delete, url)
        );
        assert!(
            requests[1]
                .headers
                .contains(&(ANCHOR_HEADER.to_owned(), "OID:me@tenant".to_owned()))
        );
        assert!(middle_tier.requests.lock().unwrap().is_empty());
    }
}
