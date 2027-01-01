use std::collections::HashMap;
use std::time::Instant;

use chatsvc::{
    ChannelArchiving, ChannelEdit, ChannelEmailAnswer, ChannelEmailSenders, ChannelPrivacy,
    ChannelShare, CreateTeamOutcome, DeletedChannel, ExistingChannel, JoinCodeRequest,
    JoinableTeam, LeaveTeamOutcome, Mailbox, NewChannel, NewTeam, ShareRefusal, SharedChannel,
    TeamChange, TeamCreation, TeamMemberChange, TeamMemberOutcome, TeamPrivacy, TeamSettingChange,
    TeamSettings,
};
use chrono::{Duration, Utc};

use crate::avatars::{GroupPicture, team_avatar_key};
use crate::engine::SyncEngine;
use crate::error::{Error, Result};
use crate::events::CoreEvent;
use crate::remote::Remote;

pub const MAX_CHANNEL_NAME_LENGTH: usize = 50;
pub const MAX_CHANNEL_DESCRIPTION_LENGTH: usize = 1024;
pub const MAX_TEAM_NAME_LENGTH: usize = 256;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChannelModerator {
    pub user_id: String,
    pub name: String,
    pub owner: bool,
    pub moderator: bool,
    pub guest: bool,
}
const META_DELETED_CHANNELS: &str = "deleted_channels";
const SET_PRIVACY_GRACE: std::time::Duration = std::time::Duration::from_secs(15 * 60);
const DELETED_CHANNEL_GRACE_MINUTES: i64 = 60;
const META_LEFT_TEAMS: &str = "left_teams";
/// Shorter than for a channel: somebody can add the user again.
const LEFT_TEAM_GRACE_MINUTES: i64 = 10;

/// Channel ids deleted here with their deletion time in ms; Graph and CSA keep listing them for minutes.
pub(crate) fn parse_deleted_channels(text: &str) -> HashMap<String, i64> {
    serde_json::from_str(text).unwrap_or_default()
}

pub(crate) fn recent_deleted_channels(
    deleted: HashMap<String, i64>,
    now_ms: i64,
) -> HashMap<String, i64> {
    recent(deleted, DELETED_CHANNEL_GRACE_MINUTES, now_ms)
}

fn recent(gone: HashMap<String, i64>, grace_minutes: i64, now_ms: i64) -> HashMap<String, i64> {
    let grace_ms = Duration::minutes(grace_minutes).num_milliseconds();
    gone.into_iter()
        .filter(|(_, gone_at)| now_ms - gone_at < grace_ms)
        .collect()
}

impl<R: Remote> SyncEngine<R> {
    pub async fn create_channel(
        &self,
        team_id: &str,
        name: &str,
        description: &str,
        privacy: ChannelPrivacy,
    ) -> Result<()> {
        let name = name.trim();
        if name.is_empty() {
            return Err(Error::Unsupported("a channel needs a name"));
        }
        let team_thread_id = self
            .store
            .team_thread_id(team_id)?
            .ok_or_else(|| Error::UnknownConversation(team_id.to_owned()))?;
        let object_id = self.my_user_id().await?;
        let tenant_id = self.my_tenant_id().await?;
        let source = self.folder_source()?;
        let created = source
            .create_channel(
                NewChannel {
                    team_thread_id: &team_thread_id,
                    group_id: team_id,
                    name,
                    description: description.trim(),
                    privacy,
                },
                Mailbox {
                    object_id: &object_id,
                    tenant_id: &tenant_id,
                },
            )
            .await;
        self.refresh_teams(true).await;
        if let Err(error) = self.refresh_team_layout(source, true).await {
            self.report(format!("cannot refresh the team layout: {error}"));
        }
        let _ = self.events.send(CoreEvent::SidebarChanged);
        created
    }

    pub async fn channel_description(&self, channel_id: &str) -> Result<String> {
        let channel = self
            .store
            .channel(channel_id)?
            .ok_or_else(|| Error::UnknownConversation(channel_id.to_owned()))?;
        let host = self.store.channel_host(channel_id)?;
        self.remote
            .channel_description(host.as_deref().unwrap_or(&channel.team_id), channel_id)
            .await
    }

    pub async fn channel_settings(
        &self,
        channel_id: &str,
    ) -> Result<chatsvc::ChannelSettingsSnapshot> {
        self.remote.channel_settings(channel_id).await
    }

    pub async fn update_channel_settings(
        &self,
        channel_id: &str,
        settings: &chatsvc::ChannelModerationSettings,
    ) -> Result<()> {
        self.remote
            .update_channel_settings(channel_id, settings)
            .await?;
        let _ = self.refresh_team_layout(self.folder_source()?, true).await;
        let _ = self.events.send(CoreEvent::SidebarChanged);
        Ok(())
    }

    pub async fn channel_moderators(&self, channel_id: &str) -> Result<Vec<ChannelModerator>> {
        let address = self.existing_channel(channel_id)?;
        let channel = self
            .store
            .channel(channel_id)?
            .ok_or_else(|| Error::UnknownConversation(channel_id.to_owned()))?;
        let standard = channel
            .membership_type
            .as_deref()
            .is_none_or(|kind| kind.eq_ignore_ascii_case("standard"));
        let moderator_ids = self.remote.channel_moderator_ids(channel_id).await?;
        let roster_target = if standard {
            address.team_thread_id.as_str()
        } else {
            channel_id
        };
        let members = self.remote.channel_roster(roster_target).await?;
        let mut out: Vec<ChannelModerator> = members
            .into_iter()
            .filter_map(|member| {
                let owner = member.is_owner();
                let guest = member.is_guest();
                let name = member.name().to_owned();
                let user_id = member.user_id?;
                let moderator = moderator_ids.contains(&user_id);
                Some(ChannelModerator {
                    user_id,
                    name,
                    owner,
                    moderator,
                    guest,
                })
            })
            .collect();
        out.sort_by_cached_key(|person| store::name_sort_key(&person.name));
        Ok(out)
    }

    pub async fn update_channel_moderators(
        &self,
        channel_id: &str,
        updates: &[chatsvc::ModeratorUpdate],
    ) -> Result<()> {
        if updates.is_empty() {
            return Ok(());
        }
        let channel = self
            .store
            .channel(channel_id)?
            .ok_or_else(|| Error::UnknownConversation(channel_id.to_owned()))?;
        let standard = channel
            .membership_type
            .as_deref()
            .is_none_or(|kind| kind.eq_ignore_ascii_case("standard"));
        if standard {
            self.remote
                .set_standard_channel_moderators(channel_id, updates)
                .await?;
        } else {
            self.folder_source()?
                .set_channel_moderators(channel_id, updates)
                .await?;
        }
        let _ = self.refresh_team_layout(self.folder_source()?, true).await;
        let _ = self.events.send(CoreEvent::SidebarChanged);
        Ok(())
    }

    pub async fn update_general_channel_posting(
        &self,
        channel_id: &str,
        posting: chatsvc::GeneralChannelPosting,
    ) -> Result<()> {
        let address = self.existing_channel(channel_id)?;
        self.folder_source()?
            .change_team_setting(
                &address.team_thread_id,
                TeamSettingChange::GeneralChannelPosting(posting),
            )
            .await?;
        let _ = self.refresh_team_layout(self.folder_source()?, true).await;
        let _ = self.events.send(CoreEvent::SidebarChanged);
        Ok(())
    }

    /// Repair missing directory or layout data before opening the editor.
    /// No server writes until the user explicitly saves.
    pub async fn refresh_channel_layout(&self, id: &str) -> Result<()> {
        if self
            .store
            .channel(id)?
            .is_none_or(|c| c.membership_type.as_deref().is_none_or(|s| s.is_empty()))
        {
            self.refresh_teams(true).await;
            let _ = self.events.send(CoreEvent::SidebarChanged);
        }
        self.refresh_team_layout(self.folder_source()?, true).await
    }

    pub async fn set_channel_layout(&self, channel_id: &str, threaded: bool) -> Result<()> {
        // Serialize layout edits without blocking unrelated folder operations.
        let _guard = self.channel_layout_lock.lock().await;
        let folder_guard = self.folder_write_lock.lock().await;
        let _write = self.layout_writes.begin();
        drop(folder_guard);
        let (team, current) = self
            .store
            .editable_channel_layout(channel_id)?
            .ok_or(Error::Unsupported("channel layout cannot be edited"))?;
        if current == threaded {
            return Ok(());
        }
        let address = self.existing_channel(channel_id)?;
        if address.team_thread_id != team || address.substrate_group_id.is_some() {
            return Err(Error::Unsupported("channel identity changed"));
        }
        self.folder_source()?
            .set_channel_layout(address.existing(), threaded)
            .await?;
        if !self
            .store
            .save_confirmed_channel_layout(&team, channel_id, threaded)?
        {
            return Err(Error::Unsupported("channel changed during layout save"));
        }
        let _ = self.events.send(CoreEvent::ChannelLayoutChanged {
            channel_id: channel_id.to_owned(),
        });
        Ok(())
    }

    pub async fn edit_channel(
        &self,
        channel_id: &str,
        name: Option<&str>,
        description: Option<&str>,
    ) -> Result<()> {
        let name = name.map(str::trim);
        if name.is_none() && description.is_none() {
            return Err(Error::Unsupported("empty channel edit"));
        }
        if name == Some("") {
            return Err(Error::Unsupported("a channel needs a name"));
        }
        let address = self.existing_channel(channel_id)?;
        let (object_id, tenant_id) = self.mailbox_ids().await?;
        let source = self.folder_source()?;
        source
            .update_channel(
                address.existing(),
                ChannelEdit {
                    name,
                    description: description.map(str::trim),
                },
                Mailbox {
                    object_id: &object_id,
                    tenant_id: &tenant_id,
                },
            )
            .await?;
        if let Some(name) = name {
            self.store.rename_channel(channel_id, name)?;
        }
        let _ = self.events.send(CoreEvent::SidebarChanged);
        Ok(())
    }

    pub async fn delete_channel(&self, channel_id: &str) -> Result<()> {
        let address = self.existing_channel(channel_id)?;
        let (object_id, tenant_id) = self.mailbox_ids().await?;
        self.folder_source()?
            .delete_channel(
                address.existing(),
                Mailbox {
                    object_id: &object_id,
                    tenant_id: &tenant_id,
                },
            )
            .await?;
        self.remember_deleted_channel(channel_id)?;
        self.store.remove_channel(channel_id)?;
        let _ = self.events.send(CoreEvent::SidebarChanged);
        Ok(())
    }

    /// Only a private or shared channel has members of its own to leave.
    pub async fn leave_channel(&self, channel_id: &str) -> Result<LeaveTeamOutcome> {
        let address = self.existing_channel(channel_id)?;
        let my_user_id = self.my_user_id().await?;
        let outcome = self
            .folder_source()?
            .leave_channel(&address.team_thread_id, channel_id, &my_user_id)
            .await?;
        if outcome == LeaveTeamOutcome::Left {
            self.remember_deleted_channel(channel_id)?;
            self.store.remove_channel(channel_id)?;
            let _ = self.events.send(CoreEvent::SidebarChanged);
        }
        Ok(outcome)
    }

    /// Only for an owner.
    pub async fn change_team(&self, team_id: &str, mut change: TeamChange) -> Result<()> {
        if let TeamChange::Edit {
            name: Some(_),
            check_name,
            ..
        } = &mut change
        {
            let rules = self.team_creation().await.ok().flatten();
            *check_name = rules.is_some_and(|rules| rules.check_name);
        }
        let team_thread_id = self
            .store
            .team_thread_id(team_id)?
            .ok_or_else(|| Error::UnknownConversation(team_id.to_owned()))?;
        let source = self.folder_source()?;
        source
            .change_team(&team_thread_id, team_id, &change)
            .await?;
        if let TeamChange::Edit {
            privacy: Some(privacy),
            ..
        } = &change
            && let Ok(mut set) = self.set_privacy.lock()
        {
            set.insert(team_id.to_owned(), (*privacy, Instant::now()));
        }
        if change == TeamChange::Delete {
            self.forget_team(team_id)?;
            return Ok(());
        }
        self.refresh_teams(true).await;
        if let Err(error) = self.refresh_team_layout(source, true).await {
            self.report(format!("cannot refresh the team layout: {error}"));
        }
        // Graph still answers with the old name for some minutes.
        if let TeamChange::Edit {
            name: Some(name), ..
        } = &change
        {
            self.store.rename_team(team_id, name)?;
        }
        let _ = self.events.send(CoreEvent::SidebarChanged);
        Ok(())
    }

    /// Graph and CSA still list the team for some minutes.
    fn forget_team(&self, team_id: &str) -> Result<()> {
        let mut left = self.left_team_ids();
        left.insert(team_id.to_owned(), Utc::now().timestamp_millis());
        let text = serde_json::to_string(&left).unwrap_or_default();
        self.store.set_meta(META_LEFT_TEAMS, &text)?;
        self.store.remove_team(team_id)?;
        let _ = self.events.send(CoreEvent::SidebarChanged);
        Ok(())
    }

    pub async fn leave_team(&self, team_id: &str) -> Result<LeaveTeamOutcome> {
        let team_thread_id = self
            .store
            .team_thread_id(team_id)?
            .ok_or_else(|| Error::UnknownConversation(team_id.to_owned()))?;
        let my_user_id = self.my_user_id().await?;
        let outcome = self
            .folder_source()?
            .leave_team(&team_thread_id, team_id, &my_user_id)
            .await?;
        if outcome == LeaveTeamOutcome::Left {
            self.forget_team(team_id)?;
        }
        Ok(outcome)
    }

    pub async fn change_team_member(
        &self,
        team_id: &str,
        user_id: &str,
        change: TeamMemberChange,
    ) -> Result<TeamMemberOutcome> {
        let team_thread_id = self.team_thread(team_id)?;
        self.folder_source()?
            .change_team_member(&team_thread_id, team_id, user_id, change)
            .await
    }

    /// Returns how many of them Teams did not take.
    pub async fn add_team_members(&self, team_id: &str, user_ids: &[String]) -> Result<usize> {
        let team_thread_id = self.team_thread(team_id)?;
        self.folder_source()?
            .add_team_members(&team_thread_id, team_id, user_ids)
            .await
    }

    pub async fn joinable_teams(&self, query: Option<&str>) -> Result<Vec<JoinableTeam>> {
        self.folder_source()?.joinable_teams(query).await
    }

    pub async fn join_team(&self, group_id: &str) -> Result<()> {
        self.folder_source()?.join_team(group_id).await?;
        self.show_joined_team(Some(group_id)).await
    }

    /// `None` when the organization does not let the user create teams.
    pub async fn team_creation(&self) -> Result<Option<TeamCreation>> {
        let my_user_id = self.my_user_id().await?;
        self.folder_source()?.team_creation(&my_user_id).await
    }

    pub async fn create_team(
        &self,
        name: &str,
        description: &str,
        privacy: TeamPrivacy,
        check_name: bool,
    ) -> Result<CreateTeamOutcome> {
        let name = name.trim();
        if name.is_empty() {
            return Err(Error::Unsupported("a team needs a name"));
        }
        let outcome = self
            .folder_source()?
            .create_team(NewTeam {
                name,
                description: description.trim(),
                privacy,
                check_name,
            })
            .await?;
        // Without the group: a team that was left meanwhile stays off the list, and nothing that
        // fails here can hide that Teams created it.
        if let CreateTeamOutcome::Created { .. } = &outcome {
            self.show_joined_team(None).await?;
        }
        Ok(outcome)
    }

    /// The thread of the joined team, which is its General channel too. `None`: unknown code.
    pub async fn join_team_by_code(&self, code: &str) -> Result<Option<String>> {
        let Some(joined) = self.folder_source()?.join_team_by_code(code).await? else {
            return Ok(None);
        };
        self.show_joined_team(joined.group_id.as_deref()).await?;
        Ok(Some(joined.team_thread_id))
    }

    /// A team left a moment ago is hidden from the list, also after joining it again.
    async fn show_joined_team(&self, group_id: Option<&str>) -> Result<()> {
        let mut left = self.left_team_ids();
        if group_id.is_some_and(|group_id| left.remove(group_id).is_some()) {
            let text = serde_json::to_string(&left).unwrap_or_default();
            self.store.set_meta(META_LEFT_TEAMS, &text)?;
        }
        if let Err(error) = self.refresh_sidebar_full().await {
            log::warn!("join team: the list did not refresh: {error}");
        }
        Ok(())
    }

    /// Public or private; `None` for a team that is neither.
    pub async fn team_privacy(&self, team_id: &str) -> Result<Option<TeamPrivacy>> {
        if let Ok(mut set) = self.set_privacy.lock() {
            set.retain(|_, (_, at)| at.elapsed() < SET_PRIVACY_GRACE);
            if let Some((privacy, _)) = set.get(team_id) {
                return Ok(Some(*privacy));
            }
        }
        let visibility = self.remote.team_visibility(team_id).await?;
        let visibility = visibility.map(|visibility| visibility.to_ascii_lowercase());
        Ok(match visibility.as_deref() {
            Some("private") => Some(TeamPrivacy::Private),
            Some("public") => Some(TeamPrivacy::Public),
            _ => None,
        })
    }

    /// Only for an owner. The team shows the picture without fetching it back.
    pub async fn set_team_picture(&self, team_id: &str, picture: GroupPicture) -> Result<()> {
        let team_thread_id = self.team_thread(team_id)?;
        self.folder_source()?
            .set_team_picture(&team_thread_id, team_id, &picture.jpeg)
            .await?;
        self.cache_picture(team_avatar_key(team_id), picture.jpeg)
    }

    pub async fn deleted_channels(&self, team_id: &str) -> Result<Vec<DeletedChannel>> {
        let team_thread_id = self.team_thread(team_id)?;
        self.folder_source()?
            .deleted_channels(&team_thread_id)
            .await
    }

    pub async fn restore_channel(&self, team_id: &str, channel: &DeletedChannel) -> Result<()> {
        let team_thread_id = self.team_thread(team_id)?;
        let (object_id, tenant_id) = self.mailbox_ids().await?;
        let standard = channel.channel_type == "Standard";
        let source = self.folder_source()?;
        source
            .restore_channel(
                ExistingChannel {
                    team_thread_id: &team_thread_id,
                    group_id: team_id,
                    channel_id: &channel.id,
                    substrate_group_id: channel.substrate_group_id.as_deref().filter(|_| !standard),
                },
                Mailbox {
                    object_id: &object_id,
                    tenant_id: &tenant_id,
                },
            )
            .await?;
        let mut deleted = self.deleted_channel_ids();
        if deleted.remove(&channel.id).is_some() {
            let text = serde_json::to_string(&deleted).unwrap_or_default();
            self.store.set_meta(META_DELETED_CHANNELS, &text)?;
        }
        self.refresh_teams(true).await;
        if let Err(error) = self.refresh_team_layout(source, true).await {
            self.report(format!("cannot refresh the team layout: {error}"));
        }
        let _ = self.events.send(CoreEvent::SidebarChanged);
        Ok(())
    }

    /// Teams works on it after its answer and lists the old state meanwhile, so the store is
    /// changed here.
    pub async fn archive_channel(&self, channel_id: &str, change: ChannelArchiving) -> Result<()> {
        let address = self.existing_channel(channel_id)?;
        let _write = self.layout_writes.begin();
        self.folder_source()?
            .archive_channel(&address.group_id, channel_id, change)
            .await?;
        self.store
            .set_channel_archived(channel_id, change != ChannelArchiving::Restore)?;
        let _ = self.events.send(CoreEvent::SidebarChanged);
        Ok(())
    }

    /// Returns the people it did not work for.
    pub async fn share_channel(
        &self,
        channel_id: &str,
        with: &ChannelShare,
    ) -> Result<Vec<ShareRefusal>> {
        let address = self.existing_channel(channel_id)?;
        let host = self.store.channel_host(channel_id)?;
        let substrate_group_id = (address.substrate_group_id.as_deref())
            .ok_or(Error::Unsupported("only a shared channel can be shared"))?;
        let tenant_id = self.my_tenant_id().await?;
        let channel = SharedChannel {
            team_group_id: host.as_deref().unwrap_or(&address.group_id),
            substrate_group_id,
            tenant_id: &tenant_id,
        };
        let source = self.folder_source()?;
        let refused = source.share_channel(channel, with).await?;
        if matches!(with, ChannelShare::Team { .. }) {
            self.refresh_teams(true).await;
            if let Err(error) = self.refresh_team_layout(source, true).await {
                self.report(format!("cannot refresh the team layout: {error}"));
            }
            let _ = self.events.send(CoreEvent::SidebarChanged);
        }
        Ok(refused)
    }

    /// The thread ids of the teams that see the channel.
    pub async fn teams_sharing_channel(&self, channel_id: &str) -> Result<Vec<String>> {
        self.folder_source()?
            .teams_sharing_channel(channel_id)
            .await
    }

    pub async fn channel_email(
        &self,
        channel_id: &str,
        may_create: bool,
    ) -> Result<ChannelEmailAnswer> {
        self.folder_source()?
            .channel_email(channel_id, may_create)
            .await
    }

    pub async fn set_channel_email_senders(
        &self,
        channel_id: &str,
        senders: ChannelEmailSenders,
        domains: &[String],
    ) -> Result<()> {
        self.folder_source()?
            .set_channel_email_senders(channel_id, senders, domains)
            .await
    }

    pub async fn remove_channel_email(&self, channel_id: &str) -> Result<()> {
        self.folder_source()?.remove_channel_email(channel_id).await
    }

    pub async fn team_settings(&self, team_id: &str) -> Result<TeamSettings> {
        let team_thread_id = self.team_thread(team_id)?;
        self.folder_source()?.team_settings(&team_thread_id).await
    }

    pub async fn change_team_setting(
        &self,
        team_id: &str,
        change: TeamSettingChange,
    ) -> Result<()> {
        let team_thread_id = self.team_thread(team_id)?;
        self.folder_source()?
            .change_team_setting(&team_thread_id, change)
            .await
    }

    pub async fn team_join_code(
        &self,
        team_id: &str,
        request: JoinCodeRequest,
    ) -> Result<Option<String>> {
        let team_thread_id = self.team_thread(team_id)?;
        self.folder_source()?
            .team_join_code(&team_thread_id, request)
            .await
    }

    pub(crate) fn team_thread(&self, team_id: &str) -> Result<String> {
        self.store
            .team_thread_id(team_id)?
            .ok_or_else(|| Error::UnknownConversation(team_id.to_owned()))
    }

    /// Teams left here a moment ago, which the services still list.
    pub(crate) fn left_team_ids(&self) -> HashMap<String, i64> {
        let stored = self.store.meta(META_LEFT_TEAMS).ok().flatten();
        let left = stored.map(|text| parse_deleted_channels(&text));
        recent(
            left.unwrap_or_default(),
            LEFT_TEAM_GRACE_MINUTES,
            Utc::now().timestamp_millis(),
        )
    }

    pub(crate) fn deleted_channel_ids(&self) -> HashMap<String, i64> {
        let stored = self
            .store
            .meta(META_DELETED_CHANNELS)
            .ok()
            .flatten()
            .map(|text| parse_deleted_channels(&text))
            .unwrap_or_default();
        recent_deleted_channels(stored, Utc::now().timestamp_millis())
    }

    fn remember_deleted_channel(&self, channel_id: &str) -> Result<()> {
        let mut deleted = self.deleted_channel_ids();
        deleted.insert(channel_id.to_owned(), Utc::now().timestamp_millis());
        let text = serde_json::to_string(&deleted).unwrap_or_default();
        Ok(self.store.set_meta(META_DELETED_CHANNELS, &text)?)
    }

    fn existing_channel(&self, channel_id: &str) -> Result<ChannelAddress> {
        let channel = self
            .store
            .channel(channel_id)?
            .ok_or_else(|| Error::UnknownConversation(channel_id.to_owned()))?;
        let team_thread_id = self
            .store
            .team_thread_id(&channel.team_id)?
            .ok_or_else(|| Error::UnknownConversation(channel.team_id.clone()))?;
        Ok(ChannelAddress {
            team_thread_id,
            group_id: channel.team_id,
            channel_id: channel.id,
            substrate_group_id: self.store.channel_substrate_group_id(channel_id)?,
        })
    }

    async fn mailbox_ids(&self) -> Result<(String, String)> {
        Ok((self.my_user_id().await?, self.my_tenant_id().await?))
    }
}

struct ChannelAddress {
    team_thread_id: String,
    group_id: String,
    channel_id: String,
    substrate_group_id: Option<String>,
}

impl ChannelAddress {
    fn existing(&self) -> ExistingChannel<'_> {
        ExistingChannel {
            team_thread_id: &self.team_thread_id,
            group_id: &self.group_id,
            channel_id: &self.channel_id,
            substrate_group_id: self.substrate_group_id.as_deref(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn deleted_channels_are_kept_for_an_hour() {
        let now_ms = 10 * 60 * 60 * 1000;
        let deleted = parse_deleted_channels(&format!(
            r#"{{"19:fresh":{},"19:old":{}}}"#,
            now_ms - 1000,
            now_ms - 61 * 60 * 1000
        ));
        let recent = recent_deleted_channels(deleted, now_ms);
        assert!(recent.contains_key("19:fresh"));
        assert!(!recent.contains_key("19:old"));
        assert!(parse_deleted_channels("garbage").is_empty());
    }
}
