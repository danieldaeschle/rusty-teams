use percent_encoding::percent_decode_str;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use session::Request;

use super::Pins;
use super::chats::ensure_success;
use super::transport::CsaTransport;
use crate::channel_notifications::{ChannelNotifications, parse_property};
use crate::error::{Error, Result};

const TEAMS_QUERY: &str = "isPrefetch=false&enableMembershipSummary=true";
const WIKI_DEFINITION_ID: &str = "com.microsoft.teamspace.tab.wiki";
const TAB_URL_KEYS: [&str; 3] = ["websiteUrl", "componentUrl", "url"];
const OWNER_ROLE: i64 = 2;
const GUEST_ROLE: i64 = 3;
const PUBLIC_TEAM: i64 = 3;
const PRIVATE_CHANNEL: i64 = 1;
const ANYONE_WITH_WARNING: i64 = 1;
const OWNERS_POST: i64 = 2;
const MODERATORS_POST: i64 = 1;
const ALL_BUT_GUESTS_POST: i64 = 2;
const MODERATORS_REPLY: i64 = 1;
const THREADS_MODALITY: &str = "Conversational";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChannelTab {
    pub id: String,
    pub name: String,
    pub definition_id: String,
    pub open_url: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChannelLayout {
    pub channel_id: String,
    pub general: bool,
    pub hidden: bool,
    pub tabs: Vec<ChannelTab>,
    pub notifications: Option<ChannelNotifications>,
    pub followed: bool,
    pub substrate_group_id: Option<String>,
    /// From Teams' `modality`, not Graph's `layoutType`, which comes back empty.
    pub threaded: bool,
    /// People of another organization are members, as `membershipSummary` counts them.
    pub external_members: bool,
    pub access: ChannelAccess,
}

/// Why nobody, or not this user, can write in a channel.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ChannelLock {
    TeamArchived,
    ChannelArchived,
    Muted,
    Moderated,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct ChannelAccess {
    pub can_leave: bool,
    pub change_tabs: bool,
    pub post_lock: Option<ChannelLock>,
    pub reply_lock: Option<ChannelLock>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum TeamRole {
    #[default]
    Member,
    Owner,
    Guest,
}

/// What Teams' list of all teams shows about one.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct TeamAbout {
    pub description: String,
    /// None when the answer does not tell.
    pub private: Option<bool>,
    pub people: u32,
    pub role: TeamRole,
    pub archived: bool,
    /// The team has a mailbox, so its channels can have an email address.
    pub mailbox: bool,
    /// May say who can send email to the channels.
    pub change_email: bool,
    /// The shared channels under the team that the user owns.
    pub owned_shared_channels: Vec<String>,
    /// The channels where the user answers posts whose replies are limited.
    pub moderated_channels: Vec<String>,
    /// The General channel, when the team tells how many people a post there reaches.
    pub warning_channel: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct TeamRights {
    pub owner: bool,
    pub add_channel: bool,
    pub add_private_channel: bool,
    pub add_shared_channel: bool,
    pub edit_channel: bool,
    pub delete_channel: bool,
    pub leave: bool,
    pub add_workflow: bool,
}

/// A team with its channels as Teams lists them, for when Graph `/me/joinedTeams` is refused,
/// as it is for a guest of an org that does not let guests read its groups.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ListedTeam {
    /// The group id, as Graph names the team.
    pub id: String,
    pub name: String,
    /// The id of the General channel, by which the Teams service names the team.
    pub thread_id: Option<String>,
    /// The user is not in the team, only in shared channels of it. Graph does not list it then.
    pub channel_only: bool,
    pub channels: Vec<ListedChannel>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ListedChannel {
    pub id: String,
    pub name: String,
    /// As Graph's `membershipType`.
    pub membership_type: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(i64)]
pub enum ChannelPostPermission {
    Everyone = 0,
    Moderators = 1,
    EveryoneExceptGuests = 2,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(i64)]
pub enum ChannelModerationChoice {
    Everyone = 0,
    Moderators = 1,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChannelModerationSettings {
    pub post_permissions: ChannelPostPermission,
    pub allow_replies: ChannelModerationChoice,
    pub allow_pin_posts: ChannelModerationChoice,
    pub allow_bots_post: bool,
    pub allow_connectors_post: bool,
}

impl ChannelModerationSettings {
    pub fn to_json_text(&self) -> String {
        // BTreeMap keeps key order deterministic regardless of serde_json's preserve_order feature.
        let fields = std::collections::BTreeMap::from([
            ("postPermissions", self.post_permissions as i64),
            ("allowReplies", self.allow_replies as i64),
            ("allowPinPosts", self.allow_pin_posts as i64),
            ("allowBotsPost", i64::from(self.allow_bots_post)),
            ("allowConnectorsPost", i64::from(self.allow_connectors_post)),
        ]);
        serde_json::to_string(&fields).expect("a map of strings to numbers serializes")
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ChannelManageSettings {
    Standard(ChannelModerationSettings),
    General(crate::GeneralChannelPosting),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChannelSettingsSnapshot {
    pub settings: ChannelManageSettings,
    pub can_manage: bool,
    pub is_general: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TeamLayout {
    pub team_id: String,
    pub group_id: Option<String>,
    pub hidden: bool,
    pub copy_blocked: bool,
    pub rights: TeamRights,
    pub about: TeamAbout,
    pub channels: Vec<ChannelLayout>,
}

impl<T: CsaTransport> Pins<T> {
    async fn teams_body(&self) -> Result<Value> {
        let answer = self
            .transport
            .send(Request::get(format!("{}?{TEAMS_QUERY}", self.base_url)))
            .await?;
        ensure_success(&answer)?;
        Ok(answer.body)
    }

    pub async fn team_layout(&self) -> Result<Vec<TeamLayout>> {
        parse_team_layout(&self.teams_body().await?)
    }

    /// The teams, and of every chat in the same answer whether Teams forbids copying out of it, where it
    /// tells that.
    pub async fn teams_and_copy_blocks(&self) -> Result<(Vec<TeamLayout>, Vec<(String, bool)>)> {
        let body = self.teams_body().await?;
        Ok((parse_team_layout(&body)?, parse_copy_blocks(&body)))
    }

    pub async fn confirmed_channel_layout(
        &self,
        team: &str,
        channel: &str,
    ) -> Result<Option<bool>> {
        Ok(explicit_layout(&self.teams_body().await?, team, channel))
    }

    pub async fn team_listing(&self) -> Result<Vec<ListedTeam>> {
        let answer = self
            .transport
            .send(Request::get(format!("{}?{TEAMS_QUERY}", self.base_url)))
            .await?;
        ensure_success(&answer)?;
        parse_team_listing(&answer.body)
    }

    pub async fn channel_settings(&self, channel_id: &str) -> Result<ChannelSettingsSnapshot> {
        let body = self.teams_body().await?;
        parse_channel_settings_snapshot(&body, channel_id).ok_or_else(|| {
            Error::UnexpectedAnswer("channel settings are missing from the team list".into())
        })
    }
}

// The display fallback to Posts on missing modality is not a write acknowledgement.
fn explicit_layout(body: &Value, team: &str, channel: &str) -> Option<bool> {
    let found = body["teams"]
        .as_array()?
        .iter()
        .find(|t| t["id"] == team && t["isDeleted"] != true)?["channels"]
        .as_array()?
        .iter()
        .find(|c| c["id"] == channel && c["isDeleted"] != true)?;
    match found["modality"].as_str()? {
        THREADS_MODALITY => Some(true),
        "PostReply" => Some(false),
        _ => None,
    }
}

#[test]
fn channel_layout_requires_explicit_readback() {
    for (value, expected) in [
        ("PostReply", Some(false)),
        ("Conversational", Some(true)),
        ("unknown", None),
    ] {
        let body = serde_json::json!({"teams":[{"id":"team","channels":[{"id":"c","modality":value},{"id":"legacy"}]}]});
        assert_eq!(explicit_layout(&body, "team", "c"), expected);
        assert_eq!(explicit_layout(&body, "team", "legacy"), None);
        assert_eq!(explicit_layout(&body, "other", "c"), None);
    }
}

pub fn parse_team_listing(body: &Value) -> Result<Vec<ListedTeam>> {
    let teams = body
        .get("teams")
        .and_then(Value::as_array)
        .ok_or_else(|| Error::UnexpectedAnswer("teams missing".into()))?;
    Ok(teams.iter().filter_map(listed_team).collect())
}

fn text(value: &Value, key: &str) -> Option<String> {
    value.get(key).and_then(Value::as_str).map(str::to_owned)
}

fn listed_team(team: &Value) -> Option<ListedTeam> {
    if flag(team, "isDeleted") == Some(true) {
        return None;
    }
    // Graph and the rest of the app name a team by its group id; without one the team could not
    // be opened.
    let id = team
        .get("teamSiteInformation")
        .and_then(|site| text(site, "groupId"))?;
    let channel_only = flag(team, "channelOnlyMember") == Some(true);
    let general_id = text(team, "id");
    let channels = team
        .get("channels")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter(|channel| flag(channel, "isDeleted") != Some(true))
        // Teams leaves the General channel of such a team out: the user cannot open it.
        .filter(|channel| !channel_only || text(channel, "id") != general_id)
        .filter_map(|channel| {
            Some(ListedChannel {
                id: text(channel, "id")?,
                name: text(channel, "displayName")?,
                membership_type: membership_type(channel)?,
            })
        })
        .collect();
    Some(ListedTeam {
        id,
        name: text(team, "displayName")?,
        thread_id: general_id,
        channel_only,
        channels,
    })
}

/// Only the values seen in a Teams answer: `channelType` 0 on standard channels, `isShared` on
/// shared ones. A channel of any other kind is left out rather than guessed: the app treats an
/// unknown kind as standard, and hiding a private channel the standard way would change the
/// user's membership on the server.
fn membership_type(channel: &Value) -> Option<String> {
    if flag(channel, "isShared") == Some(true) {
        return Some("shared".to_owned());
    }
    (channel.get("channelType").and_then(Value::as_i64) == Some(0)).then(|| "standard".to_owned())
}

pub fn parse_team_layout(body: &Value) -> Result<Vec<TeamLayout>> {
    let teams = body
        .get("teams")
        .and_then(Value::as_array)
        .ok_or_else(|| Error::UnexpectedAnswer("teams missing".into()))?;
    Ok(teams.iter().filter_map(parse_team).collect())
}

fn parse_copy_blocks(body: &Value) -> Vec<(String, bool)> {
    body["chats"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|chat| {
            let id = text(chat, "id")?;
            Some((id, crate::copy_restriction::told_copy_block(chat)?))
        })
        .collect()
}

fn flag(value: &Value, key: &str) -> Option<bool> {
    value.get(key).and_then(Value::as_bool)
}

pub(super) fn tab_open_url(settings: &Value) -> Option<String> {
    TAB_URL_KEYS
        .iter()
        .filter_map(|key| settings.get(key).and_then(Value::as_str))
        .map(str::trim)
        .find(|url| url.starts_with("http") && !url.contains('{'))
        .map(str::to_owned)
}

pub(super) fn decode_tab_name(name: &str) -> String {
    percent_decode_str(name)
        .decode_utf8()
        .map_or_else(|_| name.to_owned(), |decoded| decoded.into_owned())
}

fn parse_tab(tab: &Value) -> Option<(i64, ChannelTab)> {
    let definition_id = tab.get("definitionId")?.as_str()?;
    if definition_id == WIKI_DEFINITION_ID {
        return None;
    }
    let order = tab
        .get("order")
        .and_then(|order| order.as_i64().or_else(|| order.as_str()?.parse().ok()))
        .unwrap_or(i64::MAX);
    let settings = tab.get("settings").unwrap_or(&Value::Null);
    Some((
        order,
        ChannelTab {
            id: tab.get("id")?.as_str()?.to_owned(),
            name: decode_tab_name(tab.get("name")?.as_str()?),
            definition_id: definition_id.to_owned(),
            open_url: tab_open_url(settings),
        },
    ))
}

pub fn parse_channel_tabs(channel: &Value) -> Vec<ChannelTab> {
    let mut tabs: Vec<(i64, ChannelTab)> = channel
        .get("tabs")
        .and_then(Value::as_array)
        .map(|tabs| tabs.iter().filter_map(parse_tab).collect())
        .unwrap_or_default();
    tabs.sort_by_key(|(order, _)| *order);
    tabs.into_iter().map(|(_, tab)| tab).collect()
}

pub fn parse_team_rights(team: &Value) -> TeamRights {
    if flag(team, "channelOnlyMember") == Some(true) {
        return TeamRights::default();
    }
    let role = team.get("memberRole").and_then(Value::as_i64);
    let (owner, guest) = (role == Some(OWNER_ROLE), role == Some(GUEST_ROLE));
    // A dynamic team takes its members from a rule, nobody can leave it.
    let dynamic = flag(team, "dynamicMembership") == Some(true);
    if flag(team, "isArchived") == Some(true) {
        return TeamRights {
            leave: owner && !dynamic,
            ..TeamRights::default()
        };
    }
    let settings = team.get("teamSettings").unwrap_or(&Value::Null);
    let allowed = |key: &str| owner || flag(settings, key) == Some(true);
    TeamRights {
        owner,
        add_channel: allowed("createTopic"),
        add_private_channel: allowed("isPrivateChannelCreationEnabled"),
        add_shared_channel: !guest
            && allowed("createTopic")
            && allowed("isSharedChannelCreationEnabled"),
        edit_channel: allowed("updateTopic"),
        delete_channel: allowed("deleteTopic"),
        leave: !dynamic,
        add_workflow: allowed("createIntegration"),
    }
}

/// Whether it is a shared channel, and whether it is a private one.
fn has_own_members(channel: &Value) -> (bool, bool) {
    let shared = flag(channel, "isShared") == Some(true);
    let private = channel["channelType"].as_i64() == Some(PRIVATE_CHANNEL);
    (shared, !shared && private)
}

fn owns(team: &Value, channel: &Value) -> bool {
    let (shared, private) = has_own_members(channel);
    let members = if shared || private { channel } else { team };
    members["memberRole"].as_i64() == Some(OWNER_ROLE)
}

fn moderates(team: &Value, channel: &Value) -> bool {
    owns(team, channel) || flag(channel, "isModerator") == Some(true)
}

/// As Teams web reads the same answer: `memberRole`, `isModerator`, `isUserMuted`, `isArchived`,
/// `channelSettings` and, for General, `teamSettings.generalChannelPosting`.
fn parse_access(team: &Value, channel: &Value, general: bool) -> ChannelAccess {
    let number = |value: &Value, key: &str| value.get(key).and_then(Value::as_i64);
    let (shared, private) = has_own_members(channel);
    let owns_channel = number(channel, "memberRole") == Some(OWNER_ROLE);
    let owns = owns(team, channel);
    let moderator = moderates(team, channel);
    let guest =
        number(channel, "memberRole").or_else(|| number(team, "memberRole")) == Some(GUEST_ROLE);
    let allows_tabs = if shared || private {
        channel.pointer("/memberSettings/createTab")
    } else {
        team.pointer("/teamSettings/createTab")
    };
    let archived =
        flag(team, "isArchived") == Some(true) || flag(channel, "isArchived") == Some(true);
    let settings = channel.get("channelSettings").unwrap_or(&Value::Null);
    let posts_moderated = if general {
        let posting = (team.get("teamSettings"))
            .and_then(|settings| number(settings, "generalChannelPosting"));
        posting == Some(OWNERS_POST) && !owns
    } else {
        !moderator
            && match number(settings, "channelPostPermissions") {
                Some(MODERATORS_POST) => true,
                Some(ALL_BUT_GUESTS_POST) => guest,
                _ => false,
            }
    };
    let replies_moderated = !general
        && !moderator
        && number(settings, "channelReplyPermissions") == Some(MODERATORS_REPLY);
    let lock = if flag(team, "isArchived") == Some(true) {
        Some(ChannelLock::TeamArchived)
    } else if flag(channel, "isArchived") == Some(true) {
        Some(ChannelLock::ChannelArchived)
    } else if flag(channel, "isUserMuted") == Some(true) {
        Some(ChannelLock::Muted)
    } else {
        None
    };
    ChannelAccess {
        can_leave: private
            || (shared && (owns_channel || flag(channel, "explicitlyAdded") == Some(true))),
        change_tabs: !archived
            && (owns || (!guest && allows_tabs.and_then(Value::as_bool) == Some(true))),
        post_lock: lock.or(posts_moderated.then_some(ChannelLock::Moderated)),
        reply_lock: lock.or(replies_moderated.then_some(ChannelLock::Moderated)),
    }
}

fn parse_about(team: &Value) -> TeamAbout {
    let count = |key: &str| {
        let count = team["membershipSummary"][key].as_u64().unwrap_or(0);
        u32::try_from(count).unwrap_or(u32::MAX)
    };
    let everybody = ["adminRoleCount", "userRoleCount", "guestRoleCount"]
        .into_iter()
        .fold(0, |sum: u32, key| sum.saturating_add(count(key)));
    let channel_only = flag(team, "channelOnlyMember") == Some(true);
    TeamAbout {
        description: text(team, "description").unwrap_or_default(),
        private: team["accessType"]
            .as_i64()
            .filter(|access| *access > 0)
            .map(|access| access != PUBLIC_TEAM),
        people: everybody.saturating_sub(count("botCount")),
        role: match team["memberRole"].as_i64() {
            Some(OWNER_ROLE) if !channel_only => TeamRole::Owner,
            Some(GUEST_ROLE) => TeamRole::Guest,
            _ => TeamRole::Member,
        },
        archived: flag(team, "isArchived") == Some(true),
        mailbox: text(team, "smtpAddress").is_some_and(|address| !address.is_empty()),
        change_email: team["memberRole"].as_i64() == Some(OWNER_ROLE)
            || team["teamSettings"]["updateConnectors"] == true,
        owned_shared_channels: (team["channels"].as_array().into_iter().flatten())
            .filter(|channel| flag(channel, "isShared") == Some(true))
            .filter(|channel| channel["memberRole"].as_i64() == Some(OWNER_ROLE))
            .filter_map(|channel| text(channel, "id"))
            .collect(),
        moderated_channels: (team["channels"].as_array().into_iter().flatten())
            .filter(|channel| moderates(team, channel))
            .filter_map(|channel| text(channel, "id"))
            .collect(),
        warning_channel: (team["teamSettings"]["generalChannelPosting"] == ANYONE_WITH_WARNING)
            .then(|| text(team, "id"))
            .flatten(),
    }
}

fn bool_or_int_flag(value: &Value) -> Option<bool> {
    value.as_bool().or_else(|| value.as_i64().map(|n| n != 0))
}

fn parse_channel_settings_snapshot(
    body: &Value,
    channel_id: &str,
) -> Option<ChannelSettingsSnapshot> {
    let teams = body.get("teams").and_then(Value::as_array)?;
    for team in teams {
        if flag(team, "isDeleted") == Some(true) {
            continue;
        }
        let Some(channels) = team.get("channels").and_then(Value::as_array) else {
            continue;
        };
        for channel in channels {
            if flag(channel, "isDeleted") == Some(true) {
                continue;
            }
            if channel.get("id").and_then(Value::as_str) != Some(channel_id) {
                continue;
            }
            let general = flag(channel, "isGeneral").unwrap_or_else(|| {
                team["id"]
                    .as_str()
                    .is_some_and(|id| !id.is_empty() && channel["id"] == id)
            });
            let archived =
                flag(team, "isArchived") == Some(true) || flag(channel, "isArchived") == Some(true);
            let owns_team = team.get("memberRole").and_then(Value::as_i64) == Some(OWNER_ROLE);

            if general {
                let raw_general = team
                    .get("teamSettings")
                    .and_then(|ts| ts.get("generalChannelPosting"));
                let posting = match raw_general {
                    None | Some(Value::Null) => crate::GeneralChannelPosting::AnyonePost,
                    Some(value) => match value.as_i64()? {
                        0 => crate::GeneralChannelPosting::AnyonePost,
                        ANYONE_WITH_WARNING => crate::GeneralChannelPosting::AnyoneWithWarning,
                        OWNERS_POST => crate::GeneralChannelPosting::OwnersPost,
                        _ => return None,
                    },
                };
                return Some(ChannelSettingsSnapshot {
                    settings: ChannelManageSettings::General(posting),
                    can_manage: !archived && owns_team,
                    is_general: true,
                });
            }

            let settings = match channel.get("channelSettings") {
                None | Some(Value::Null) => ChannelModerationSettings {
                    post_permissions: ChannelPostPermission::Everyone,
                    allow_replies: ChannelModerationChoice::Everyone,
                    allow_pin_posts: ChannelModerationChoice::Everyone,
                    allow_bots_post: true,
                    allow_connectors_post: true,
                },
                Some(raw) => {
                    let obj = raw.as_object()?;
                    let raw_post = obj
                        .get("channelPostPermissions")
                        .or_else(|| obj.get("postPermissions"));
                    let post_permissions = match raw_post {
                        None | Some(Value::Null) => ChannelPostPermission::Everyone,
                        Some(value) => match value.as_i64()? {
                            0 => ChannelPostPermission::Everyone,
                            MODERATORS_POST => ChannelPostPermission::Moderators,
                            ALL_BUT_GUESTS_POST => ChannelPostPermission::EveryoneExceptGuests,
                            _ => return None,
                        },
                    };
                    let allow_replies = match obj
                        .get("channelReplyPermissions")
                        .or_else(|| obj.get("allowReplies"))
                        .and_then(Value::as_i64)
                    {
                        Some(MODERATORS_REPLY) => ChannelModerationChoice::Moderators,
                        _ => ChannelModerationChoice::Everyone,
                    };
                    let allow_pin_posts = match obj
                        .get("channelPinPostPermissions")
                        .or_else(|| obj.get("allowPinPosts"))
                        .and_then(Value::as_i64)
                    {
                        Some(MODERATORS_REPLY) => ChannelModerationChoice::Moderators,
                        _ => ChannelModerationChoice::Everyone,
                    };
                    let allow_bots_post = obj
                        .get("channelBotsPostPermissions")
                        .and_then(bool_or_int_flag)
                        .unwrap_or(false);
                    let allow_connectors_post = obj
                        .get("channelConnectorsPostPermissions")
                        .and_then(bool_or_int_flag)
                        .unwrap_or(false);
                    ChannelModerationSettings {
                        post_permissions,
                        allow_replies,
                        allow_pin_posts,
                        allow_bots_post,
                        allow_connectors_post,
                    }
                }
            };

            let shared = flag(channel, "isShared") == Some(true);
            let private = !shared
                && channel.get("channelType").and_then(Value::as_i64) == Some(PRIVATE_CHANNEL);
            let owns_channel =
                channel.get("memberRole").and_then(Value::as_i64) == Some(OWNER_ROLE);
            let owns = if shared || private {
                owns_channel
            } else {
                owns_team
            };
            let moderator = flag(channel, "isModerator") == Some(true);
            let can_manage = !archived
                && (owns
                    || (moderator
                        && settings.post_permissions == ChannelPostPermission::Moderators));

            return Some(ChannelSettingsSnapshot {
                settings: ChannelManageSettings::Standard(settings),
                can_manage,
                is_general: false,
            });
        }
    }
    None
}

fn parse_team(team: &Value) -> Option<TeamLayout> {
    if flag(team, "isDeleted") == Some(true) {
        return None;
    }
    let general_shown = flag(team, "isGeneralChannelFavorite").unwrap_or(true);
    let channels = team
        .get("channels")
        .and_then(Value::as_array)
        .map(|channels| {
            channels
                .iter()
                .filter(|channel| flag(channel, "isDeleted") != Some(true))
                .filter_map(|channel| {
                    // Teams also identifies General by the team's own thread ID.
                    let general = flag(channel, "isGeneral").unwrap_or_else(|| {
                        team["id"]
                            .as_str()
                            .is_some_and(|id| !id.is_empty() && channel["id"] == id)
                    });
                    let shown = if general {
                        general_shown
                    } else {
                        flag(channel, "isFavorite").unwrap_or(true)
                    };
                    Some(ChannelLayout {
                        channel_id: channel.get("id")?.as_str()?.to_owned(),
                        general,
                        hidden: !shown,
                        tabs: parse_channel_tabs(channel),
                        notifications: channel
                            .get("channelNotificationSettings")
                            .and_then(Value::as_str)
                            .and_then(parse_property),
                        followed: flag(channel, "isFollowed").unwrap_or(false),
                        substrate_group_id: channel
                            .get("substrateGroupId")
                            .and_then(Value::as_str)
                            .filter(|id| !id.trim().is_empty())
                            .map(str::to_owned),
                        external_members: channel
                            .get("membershipSummary")
                            .and_then(|summary| summary.get("externalMemberCount"))
                            .and_then(Value::as_i64)
                            .is_some_and(|count| count > 0),
                        threaded: channel.get("modality").and_then(Value::as_str)
                            == Some(THREADS_MODALITY),
                        access: parse_access(team, channel, general),
                    })
                })
                .collect()
        })
        .unwrap_or_default();
    Some(TeamLayout {
        team_id: team.get("id")?.as_str()?.to_owned(),
        group_id: team
            .get("teamSiteInformation")
            .and_then(|site| site.get("groupId"))
            .and_then(Value::as_str)
            .map(str::to_owned),
        hidden: flag(team, "isFavorite") == Some(false),
        copy_blocked: crate::copy_restriction::copy_blocked(team),
        rights: parse_team_rights(team),
        about: parse_about(team),
        channels,
    })
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn a_channel_says_who_may_write_and_leave() {
        let access = |team: Value, channel: Value| parse_access(&team, &channel, false);
        let member = json!({"memberRole": 1});
        let owner = json!({"memberRole": 2});
        let moderated = json!({
            "channelType": 0,
            "channelSettings": {"channelPostPermissions": 1, "channelReplyPermissions": 1},
        });
        let locked = access(member.clone(), moderated.clone());
        assert_eq!(locked.post_lock, Some(ChannelLock::Moderated));
        assert_eq!(locked.reply_lock, Some(ChannelLock::Moderated));
        assert_eq!(
            access(owner, moderated),
            ChannelAccess {
                change_tabs: true,
                ..ChannelAccess::default()
            }
        );
        let no_guests = json!({
            "memberRole": 3,
            "channelSettings": {"channelPostPermissions": 2, "channelReplyPermissions": 0},
        });
        let guest = access(json!({"memberRole": 3}), no_guests);
        assert_eq!(guest.post_lock, Some(ChannelLock::Moderated));
        assert_eq!(guest.reply_lock, None);
        let archived = access(json!({"memberRole": 2, "isArchived": true}), json!({}));
        assert_eq!(archived.reply_lock, Some(ChannelLock::TeamArchived));
        let channel_archived = access(member.clone(), json!({"isArchived": true}));
        assert_eq!(
            channel_archived.post_lock,
            Some(ChannelLock::ChannelArchived)
        );
        for (channel, can_leave) in [
            (json!({"channelType": 0}), false),
            (json!({"channelType": 1}), true),
            (json!({"channelType": 2, "isShared": true}), false),
            (
                json!({"channelType": 2, "isShared": true, "explicitlyAdded": true}),
                true,
            ),
        ] {
            assert_eq!(access(member.clone(), channel).can_leave, can_leave);
        }
        let general = json!({"memberRole": 1, "teamSettings": {"generalChannelPosting": 2}});
        let general = parse_access(&general, &json!({}), true);
        assert_eq!(general.post_lock, Some(ChannelLock::Moderated));
        assert_eq!(general.reply_lock, None);
    }

    #[test]
    fn tabs_are_changed_by_owners_and_where_the_settings_allow_it() {
        let changes =
            |team: Value, channel: Value| parse_access(&team, &channel, false).change_tabs;
        let open = json!({"createTab": true});
        let standard = json!({"channelType": 0});
        let private = json!({"channelType": 1, "memberRole": 1});
        let open_private = json!({"channelType": 1, "memberRole": 1, "memberSettings": open});
        let member = json!({"memberRole": 1, "teamSettings": open});
        assert!(changes(member.clone(), standard.clone()));
        assert!(!changes(json!({"memberRole": 1}), standard.clone()));
        assert!(changes(json!({"memberRole": 2}), standard.clone()));
        assert!(!changes(
            json!({"memberRole": 3, "teamSettings": open}),
            standard
        ));
        assert!(!changes(member.clone(), private));
        assert!(changes(json!({"memberRole": 1}), open_private));
        assert!(!changes(
            member,
            json!({"channelType": 0, "isArchived": true})
        ));
    }

    #[test]
    fn the_listing_keeps_teams_with_a_group_id_and_channels_of_a_known_kind() {
        let body = json!({"teams": [
            {
                "id": "19:a@thread.tacv2",
                "displayName": "Design",
                "teamSiteInformation": {"groupId": "group-a"},
                "channels": [
                    {"id": "19:a@thread.tacv2", "displayName": "General", "channelType": 0, "isShared": false},
                    {"id": "19:b@thread.tacv2", "displayName": "Partners", "channelType": 2, "isShared": true},
                    {"id": "19:c@thread.tacv2", "displayName": "Board", "channelType": 1, "isShared": false},
                    {"id": "19:d@thread.tacv2", "displayName": "Gone", "channelType": 0, "isDeleted": true}
                ]
            },
            {"id": "19:e@thread.tacv2", "displayName": "No site", "channels": []},
            {
                "id": "19:f@thread.tacv2",
                "displayName": "Deleted",
                "isDeleted": true,
                "teamSiteInformation": {"groupId": "group-f"}
            }
        ]});
        let teams = parse_team_listing(&body).unwrap();
        assert_eq!(
            teams,
            [ListedTeam {
                id: "group-a".into(),
                name: "Design".into(),
                thread_id: Some("19:a@thread.tacv2".into()),
                channel_only: false,
                channels: vec![
                    ListedChannel {
                        id: "19:a@thread.tacv2".into(),
                        name: "General".into(),
                        membership_type: "standard".into(),
                    },
                    ListedChannel {
                        id: "19:b@thread.tacv2".into(),
                        name: "Partners".into(),
                        membership_type: "shared".into(),
                    },
                ],
            }]
        );
        assert!(parse_team_listing(&json!({})).is_err());
    }

    #[test]
    fn a_team_with_only_shared_channels_lists_them_without_general() {
        let body = json!({"teams": [{
            "id": "19:a@thread.tacv2",
            "displayName": "Host",
            "channelOnlyMember": true,
            "teamSiteInformation": {"groupId": "group-a"},
            "channels": [
                {"id": "19:a@thread.tacv2", "displayName": "General", "channelType": 0},
                {"id": "19:b@thread.tacv2", "displayName": "Partners", "channelType": 2, "isShared": true}
            ]
        }]});
        let teams = parse_team_listing(&body).unwrap();
        assert!(teams[0].channel_only);
        let names: Vec<&str> = (teams[0].channels.iter())
            .map(|channel| channel.name.as_str())
            .collect();
        assert_eq!(names, ["Partners"]);
    }

    #[test]
    fn a_channel_with_members_of_another_org_is_marked() {
        let body = json!({"teams": [{"id": "19:a@thread.tacv2", "channels": [
            {"id": "19:b@thread.tacv2", "membershipSummary": {"externalMemberCount": 1}},
            {"id": "19:c@thread.tacv2", "membershipSummary": {"externalMemberCount": 0}},
            {"id": "19:d@thread.tacv2"}
        ]}]});
        let layout = parse_team_layout(&body).unwrap();
        let marked: Vec<bool> = (layout[0].channels.iter())
            .map(|channel| channel.external_members)
            .collect();
        assert_eq!(marked, [true, false, false]);
    }

    #[test]
    fn channel_layout_uses_team_thread_when_general_flag_is_omitted() {
        let body = json!({"teams":[{"id":"thread", "channels":[
            {"id":"thread"}, {"id":"other","displayName":"General","substrateGroupId":""},
            {"id":"private","substrateGroupId":"group"}
        ]}]});
        let channels = &parse_team_layout(&body).unwrap()[0].channels;
        assert!(channels[0].general);
        assert!(!channels[1].general);
        assert!(channels[1].substrate_group_id.is_none());
        assert_eq!(channels[2].substrate_group_id.as_deref(), Some("group"));
    }

    #[test]
    fn general_visibility_follows_the_team_flag_only() {
        let body = json!({"teams": [
            {"id": "19:a@thread.tacv2", "isGeneralChannelFavorite": false, "channels": [
                {"id": "19:a@thread.tacv2", "isGeneral": true, "isFavorite": true}
            ]},
            {"id": "19:b@thread.tacv2", "isGeneralChannelFavorite": true, "channels": [
                {"id": "19:b@thread.tacv2", "isGeneral": true, "isFavorite": false}
            ]},
            {"id": "19:c@thread.tacv2", "channels": [
                {"id": "19:c@thread.tacv2", "isGeneral": true, "isFavorite": false}
            ]}
        ]});
        let layout = parse_team_layout(&body).unwrap();
        assert!(layout[0].channels[0].hidden);
        assert!(!layout[1].channels[0].hidden);
        assert!(!layout[2].channels[0].hidden);
    }

    #[test]
    fn members_get_the_rights_the_team_settings_grant() {
        let settings = json!({"createTopic": true, "isPrivateChannelCreationEnabled": false,
            "isSharedChannelCreationEnabled": true, "updateTopic": true, "deleteTopic": false,
            "createIntegration": true});
        let member = json!({"memberRole": 1, "teamSettings": settings});
        let guest = json!({"memberRole": 3, "teamSettings": settings});
        assert!(!parse_team_rights(&guest).add_shared_channel);
        assert_eq!(
            parse_team_rights(&member),
            TeamRights {
                owner: false,
                add_channel: true,
                add_private_channel: false,
                add_shared_channel: true,
                edit_channel: true,
                delete_channel: false,
                leave: true,
                add_workflow: true,
            }
        );
        let owner = json!({"memberRole": 2, "teamSettings": {}});
        let owner_rights = parse_team_rights(&owner);
        assert!(
            owner_rights.owner && owner_rights.add_private_channel && owner_rights.delete_channel
        );
        let only_leave = TeamRights {
            leave: true,
            ..TeamRights::default()
        };
        let archived = json!({"memberRole": 2, "isArchived": true});
        assert_eq!(parse_team_rights(&archived), only_leave);
        let archived_member = json!({"memberRole": 1, "isArchived": true});
        assert_eq!(parse_team_rights(&archived_member), TeamRights::default());
        let dynamic = json!({"memberRole": 1, "dynamicMembership": true});
        assert!(!parse_team_rights(&dynamic).leave);
        let channel_only =
            json!({"memberRole": 1, "channelOnlyMember": true, "teamSettings": settings});
        assert_eq!(parse_team_rights(&channel_only), TeamRights::default());
    }

    #[test]
    fn reads_the_group_id_the_graph_team_id_uses() {
        let body = json!({"teams": [
            {"id": "19:a@thread.skype", "teamSiteInformation": {"groupId": "group-a"}, "channels": []},
            {"id": "19:b@thread.tacv2", "channels": []}
        ]});
        let layout = parse_team_layout(&body).unwrap();
        assert_eq!(layout[0].group_id.as_deref(), Some("group-a"));
        assert_eq!(layout[1].group_id, None);
    }

    #[test]
    fn keeps_the_service_order_and_reads_hidden_flags() {
        let body = json!({"teams": [
            {"id": "19:b@thread.tacv2", "isFavorite": true, "channels": [
                {"id": "19:b2@thread.tacv2", "isFavorite": false},
                {"id": "19:b@thread.tacv2", "isGeneral": true, "isFavorite": true}
            ]},
            {"id": "19:gone@thread.tacv2", "isDeleted": true, "channels": []},
            {"id": "19:a@thread.tacv2", "isFavorite": false, "isGeneralChannelFavorite": false, "channels": [
                {"id": "19:a@thread.tacv2", "isGeneral": true},
                {"id": "19:a2@thread.tacv2"}
            ]}
        ]});
        let layout = parse_team_layout(&body).unwrap();
        let ids: Vec<&str> = layout.iter().map(|team| team.team_id.as_str()).collect();
        assert_eq!(ids, ["19:b@thread.tacv2", "19:a@thread.tacv2"]);
        assert!(!layout[0].hidden);
        assert!(layout[1].hidden);
        assert_eq!(
            layout[0].channels,
            [
                ChannelLayout {
                    channel_id: "19:b2@thread.tacv2".into(),
                    general: false,
                    hidden: true,
                    tabs: Vec::new(),
                    notifications: None,
                    followed: false,
                    substrate_group_id: None,
                    threaded: false,
                    external_members: false,
                    access: Default::default(),
                },
                ChannelLayout {
                    channel_id: "19:b@thread.tacv2".into(),
                    general: true,
                    hidden: false,
                    tabs: Vec::new(),
                    notifications: None,
                    followed: false,
                    substrate_group_id: None,
                    threaded: false,
                    external_members: false,
                    access: Default::default(),
                },
            ]
        );
        assert!(layout[1].channels[0].hidden);
        assert!(!layout[1].channels[1].hidden);
    }

    #[test]
    fn tabs_follow_the_order_field_and_hide_wiki() {
        let channel = json!({"id": "19:a@thread.tacv2", "tabs": [
            {"id": "t3", "name": "Notes", "definitionId": "0d820ecd-def2-4297-adad-78056cde7c78",
             "order": 30, "settings": {
                "url": "https://onenote.example/{tid}/content",
                "websiteUrl": "https://onenote.example/web"}},
            {"id": "t0", "name": "Wiki", "definitionId": "com.microsoft.teamspace.tab.wiki", "order": 5},
            {"id": "t1", "name": "Docs", "definitionId": "com.microsoft.teamspace.tab.web",
             "order": 10, "settings": {"url": "https://docs.example", "websiteUrl": "https://docs.example"}},
            {"id": "t2", "name": "Plan", "definitionId": "com.microsoft.teamspace.tab.planner",
             "order": "20", "settings": {"url": "https://tasks.example/{locale}"}}
        ]});
        let tabs = parse_channel_tabs(&channel);
        let names: Vec<&str> = tabs.iter().map(|tab| tab.name.as_str()).collect();
        assert_eq!(names, ["Docs", "Plan", "Notes"]);
        assert_eq!(tabs[0].open_url.as_deref(), Some("https://docs.example"));
        assert_eq!(tabs[1].open_url, None);
        assert_eq!(
            tabs[2].open_url.as_deref(),
            Some("https://onenote.example/web")
        );
    }

    #[test]
    fn reads_the_notification_string_and_the_followed_flag() {
        let body = json!({"teams": [
            {"id": "19:a@thread.tacv2", "channels": [
                {"id": "19:a1", "channelNotificationSettings": "{\"allNewPosts\":\"On\",\"dskNotif\":\"On\",\"includeReplies\":true}", "isFollowed": true},
                {"id": "19:a2", "channelNotificationSettings": null, "isFollowed": true},
                {"id": "19:a3"}
            ]}
        ]});
        let channels = &parse_team_layout(&body).unwrap()[0].channels;
        assert_eq!(
            channels[0].notifications,
            Some(ChannelNotifications {
                level: crate::ChannelNotificationLevel::BannerAndFeed,
                include_replies: true
            })
        );
        assert_eq!(
            (channels[1].notifications, channels[1].followed),
            (None, true)
        );
        assert_eq!(
            (channels[2].notifications, channels[2].followed),
            (None, false)
        );
    }

    #[test]
    fn percent_encoded_tab_names_are_decoded() {
        let channel = json!({"id": "19:a@thread.tacv2", "tabs": [
            {"id": "t1", "name": "Lunch%20Order%20Board%20%F0%9F%8D%BD%EF%B8%8F",
             "definitionId": "com.microsoft.teamspace.tab.web", "order": 1},
            {"id": "t2", "name": "100% done", "definitionId": "com.microsoft.teamspace.tab.web", "order": 2},
            {"id": "t3", "name": "Bad%FFbytes", "definitionId": "com.microsoft.teamspace.tab.web", "order": 3}
        ]});
        let names: Vec<String> = parse_channel_tabs(&channel)
            .into_iter()
            .map(|tab| tab.name)
            .collect();
        assert_eq!(
            names,
            [
                "Lunch Order Board \u{1F37D}\u{FE0F}",
                "100% done",
                "Bad%FFbytes"
            ]
        );
    }

    #[test]
    fn a_channel_without_tabs_has_none() {
        assert!(parse_channel_tabs(&json!({"id": "19:a@thread.tacv2"})).is_empty());
    }

    #[test]
    fn a_conversational_modality_marks_a_threads_channel() {
        let body = json!({"teams": [
            {"id": "19:a@thread.tacv2", "channels": [
                {"id": "19:a1", "modality": "Conversational"},
                {"id": "19:a2"},
                {"id": "19:a3", "modality": "Other"},
                {"id": "19:a4", "modality": null}
            ]}
        ]});
        let threaded: Vec<bool> = parse_team_layout(&body).unwrap()[0]
            .channels
            .iter()
            .map(|channel| channel.threaded)
            .collect();
        assert_eq!(threaded, [true, false, false, false]);
    }

    #[test]
    fn the_chats_of_the_answer_tell_whether_copying_is_forbidden() {
        let body = json!({"chats": [
            {"id": "19:a", "meetingInformation": {"isCopyRestrictionEnforced": true}},
            {"id": "19:b", "meetingInformation": {"isCopyRestrictionEnforced": false}},
            {"id": "19:unknown"},
        ]});
        assert_eq!(
            parse_copy_blocks(&body),
            [("19:a".to_owned(), true), ("19:b".to_owned(), false)]
        );
        assert!(parse_copy_blocks(&json!({"teams": []})).is_empty());
    }

    #[test]
    fn a_team_tells_who_is_in_it_and_who_can_join() {
        let about = parse_about(&json!({
            "id": "19:general",
            "teamSettings": {"generalChannelPosting": 1},
            "description": "Rides",
            "smtpAddress": "rides@contoso.com",
            "accessType": 3,
            "memberRole": 2,
            "membershipSummary": {
                "adminRoleCount": 2, "userRoleCount": 10, "guestRoleCount": 1, "botCount": 3
            },
            "channels": [
                {"id": "19:general", "memberRole": 2},
                {"id": "19:theirs", "isShared": true, "memberRole": 1},
                {"id": "19:mine", "isShared": true, "memberRole": 2},
            ],
        }));
        let expected = TeamAbout {
            description: "Rides".into(),
            private: Some(false),
            people: 10,
            role: TeamRole::Owner,
            archived: false,
            mailbox: true,
            change_email: true,
            owned_shared_channels: vec!["19:mine".into()],
            moderated_channels: vec!["19:general".into(), "19:mine".into()],
            warning_channel: Some("19:general".into()),
        };
        assert_eq!(about, expected);
        let private = parse_about(&json!({"accessType": 1, "memberRole": 3, "isArchived": true}));
        assert_eq!(private.private, Some(true));
        assert_eq!(private.role, TeamRole::Guest);
        assert!(private.archived);
        assert!(!private.mailbox && !private.change_email);
        let member = json!({"memberRole": 1, "teamSettings": {"updateConnectors": true}});
        assert!(parse_about(&member).change_email);
        assert_eq!(parse_about(&json!({})), TeamAbout::default());
        for posting in [0, 2] {
            let settings = json!({"generalChannelPosting": posting});
            let team = json!({"id": "19:general", "teamSettings": settings});
            assert_eq!(parse_about(&team).warning_channel, None);
        }
    }

    #[test]
    fn rejects_an_answer_without_teams() {
        assert!(parse_team_layout(&json!({"chats": []})).is_err());
    }

    #[test]
    fn channel_settings_reads_all_five_team_list_fields() {
        let body = json!({"teams": [
            {
                "id": "19:team@thread.tacv2",
                "memberRole": 1,
                "channels": [
                    {
                        "id": "19:chan@thread.tacv2",
                        "isModerator": true,
                        "channelSettings": {
                            "channelPostPermissions": 1,
                            "channelReplyPermissions": 1,
                            "channelPinPostPermissions": 1,
                            "channelBotsPostPermissions": false,
                            "channelConnectorsPostPermissions": false
                        }
                    }
                ]
            }
        ]});
        let snapshot = parse_channel_settings_snapshot(&body, "19:chan@thread.tacv2").unwrap();
        assert_eq!(
            snapshot.settings,
            super::ChannelManageSettings::Standard(ChannelModerationSettings {
                post_permissions: ChannelPostPermission::Moderators,
                allow_replies: ChannelModerationChoice::Moderators,
                allow_pin_posts: ChannelModerationChoice::Moderators,
                allow_bots_post: false,
                allow_connectors_post: false,
            })
        );
        assert!(snapshot.can_manage);
    }

    #[test]
    fn channel_settings_defaults_when_missing_and_rejects_unknown_post_permission() {
        let missing = json!({"teams": [
            {
                "id": "19:team@thread.tacv2",
                "memberRole": 2,
                "channels": [{"id": "19:chan@thread.tacv2"}]
            }
        ]});
        let snapshot = parse_channel_settings_snapshot(&missing, "19:chan@thread.tacv2").unwrap();
        assert_eq!(
            snapshot.settings,
            super::ChannelManageSettings::Standard(ChannelModerationSettings {
                post_permissions: ChannelPostPermission::Everyone,
                allow_replies: ChannelModerationChoice::Everyone,
                allow_pin_posts: ChannelModerationChoice::Everyone,
                allow_bots_post: true,
                allow_connectors_post: true,
            })
        );
        assert!(snapshot.can_manage);

        let omitted_bots = json!({"teams": [
            {
                "id": "19:team@thread.tacv2",
                "memberRole": 1,
                "channels": [{
                    "id": "19:chan@thread.tacv2",
                    "isShared": true,
                    "memberRole": 1,
                    "channelSettings": {"channelPostPermissions": 2}
                }]
            }
        ]});
        let shared =
            parse_channel_settings_snapshot(&omitted_bots, "19:chan@thread.tacv2").unwrap();
        let super::ChannelManageSettings::Standard(shared_settings) = shared.settings else {
            panic!("expected standard channel settings");
        };
        assert_eq!(
            shared_settings.post_permissions,
            ChannelPostPermission::EveryoneExceptGuests
        );
        assert!(!shared_settings.allow_bots_post);
        assert!(!shared_settings.allow_connectors_post);
        // Shared channel ownership requires channel owner role, not host team owner role.
        assert!(!shared.can_manage);

        let unknown = json!({"teams": [
            {
                "id": "19:team@thread.tacv2",
                "channels": [{
                    "id": "19:chan@thread.tacv2",
                    "channelSettings": {"channelPostPermissions": 99}
                }]
            }
        ]});
        assert!(parse_channel_settings_snapshot(&unknown, "19:chan@thread.tacv2").is_none());
    }

    #[test]
    fn general_channel_reads_posting_setting_and_owner_rights() {
        let body = json!({"teams": [
            {
                "id": "19:general@thread.tacv2",
                "memberRole": 2,
                "teamSettings": {"generalChannelPosting": 2},
                "channels": [{"id": "19:general@thread.tacv2", "isGeneral": true}]
            }
        ]});
        let owner = parse_channel_settings_snapshot(&body, "19:general@thread.tacv2").unwrap();
        assert_eq!(
            owner.settings,
            super::ChannelManageSettings::General(crate::GeneralChannelPosting::OwnersPost)
        );
        assert!(owner.is_general);
        assert!(owner.can_manage);

        let member_body = json!({"teams": [
            {
                "id": "19:general@thread.tacv2",
                "memberRole": 1,
                "channels": [{"id": "19:general@thread.tacv2", "isGeneral": true}]
            }
        ]});
        let member =
            parse_channel_settings_snapshot(&member_body, "19:general@thread.tacv2").unwrap();
        assert_eq!(
            member.settings,
            super::ChannelManageSettings::General(crate::GeneralChannelPosting::AnyonePost)
        );
        assert!(!member.can_manage);
    }
}
