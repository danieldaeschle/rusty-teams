use std::collections::HashMap;
use std::future::Future;
use std::pin::Pin;
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use chatsvc::settings::{
    parse_chat_sections, parse_default_reactions, parse_skin_tone, parse_teams_order,
};
use chatsvc::{
    ActivityRange, ChannelArchiving, ChannelEdit, ChannelEmailAnswer, ChannelEmailSenders,
    ChannelInvitation, ChannelNotificationLevel, ChannelNotifications, ChannelSettings,
    ChannelShare, ChannelTarget, ChannelVisibility, ChatListing, ChatSection, ChatSectionSettings,
    CreateTeamOutcome, DeletedChannel, ExistingChannel, JoinCodeRequest, JoinRefusal, JoinRequest,
    JoinableTeam, JoinedByCode, LeaveTeamOutcome, LinkedFolder, Mailbox, NewChannel, NewTeam, Pins,
    ShareRefusal, SharedChannel, TeamAdmin, TeamChange, TeamCreation, TeamMemberChange,
    TeamMemberOutcome, TeamSettingChange, TeamSettings, TeamsActivity, UserSettings,
    pins::SessionTransport,
};
use chrono::{DateTime, Utc};
use serde_json::Value;
use session::Session;
use store::{ChannelLayoutRecord, ChannelTabRecord, FolderRecord, Store, TeamLayoutRecord};

use crate::engine::SyncEngine;
use crate::error::{Error, Result};
use crate::events::CoreEvent;
use crate::remote::Remote;
use crate::teams_about::{TeamsAbout, about_teams, knows_teams_about, save_teams_about};

pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FolderKind {
    Favorites,
    UserCreated,
    Recent,
    Meeting,
    Muted,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChatFolder {
    pub id: String,
    pub name: String,
    pub kind: FolderKind,
    pub expanded: bool,
    /// Raw `sortType` from the server; [`FolderSort::of`] reads it.
    pub sort_type: Option<String>,
    pub unread_only: bool,
    pub conversation_ids: Vec<String>,
    pub emoji: Option<String>,
}

/// The sorts Teams offers for Favorites and custom sections (section menu > Sort).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FolderSort {
    Custom,
    MostRecent,
}

impl FolderSort {
    pub fn server_value(self) -> &'static str {
        match self {
            FolderSort::Custom => "UserDefinedCustomOrder",
            FolderSort::MostRecent => "MostRecent",
        }
    }

    /// Teams remaps `UnreadThenMostRecent` to `MostRecent`; a missing or unknown value falls back
    /// to Teams' default for the folder: custom order for Favorites and custom sections.
    pub fn of(sort_type: Option<&str>) -> FolderSort {
        match sort_type {
            Some("MostRecent" | "UnreadThenMostRecent") => FolderSort::MostRecent,
            _ => FolderSort::Custom,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FolderChange {
    Create {
        name: String,
        emoji: Option<String>,
    },
    Rename {
        folder_id: String,
        /// `None` keeps the current name.
        name: Option<String>,
        /// `None` keeps the current icon; `Some(None)` clears it.
        emoji: Option<Option<String>>,
    },
    Delete {
        folder_id: String,
    },
    Move {
        folder_id: String,
        target_folder_id: String,
    },
    Sort {
        folder_id: String,
        sort: FolderSort,
    },
    /// Section menu > View.
    View {
        folder_id: String,
        unread_only: bool,
    },
}

#[derive(Debug, Clone, Default)]
pub struct TeamLayoutAnswer {
    pub teams: Vec<TeamLayoutRecord>,
    /// Of the chats in the same answer, whether Teams forbids copying out of them.
    pub copy_blocks: Vec<(String, bool)>,
    pub about: TeamsAbout,
}

pub trait FolderSource: Send + Sync {
    fn folders(&self) -> BoxFuture<'_, Result<Vec<ChatFolder>>>;
    fn pinned_channels(&self) -> BoxFuture<'_, Result<Vec<String>>>;
    fn team_layout(&self) -> BoxFuture<'_, Result<TeamLayoutAnswer>>;
    /// Teams and channels as Teams lists them, for when Graph refuses `/me/joinedTeams`.
    fn team_listing(&self) -> BoxFuture<'_, Result<Vec<chatsvc::ListedTeam>>> {
        Box::pin(async { Err(Error::Unsupported("team listing")) })
    }
    fn section_settings(&self) -> BoxFuture<'_, Result<ChatSectionSettings>>;
    fn teams_order(&self) -> BoxFuture<'_, Result<Vec<(String, i64)>>> {
        Box::pin(async { Ok(Vec::new()) })
    }
    fn preferred_skin_tone(&self) -> Option<u8> {
        None
    }
    fn set_skin_tone(&self, _tone: u8) -> BoxFuture<'_, Result<()>> {
        Box::pin(async { Ok(()) })
    }
    fn default_reactions(&self) -> Option<Vec<String>> {
        None
    }
    fn set_default_reactions<'a>(
        &'a self,
        _reaction_ids: &'a [String],
    ) -> BoxFuture<'a, Result<()>> {
        Box::pin(async { Ok(()) })
    }
    fn set_section_enabled(&self, section: ChatSection, enabled: bool)
    -> BoxFuture<'_, Result<()>>;
    fn set_folder_expanded<'a>(
        &'a self,
        folder_id: &'a str,
        expanded: bool,
    ) -> BoxFuture<'a, Result<()>>;
    fn move_to_folder<'a>(
        &'a self,
        conversation_id: &'a str,
        target_folder_id: &'a str,
        index: Option<usize>,
    ) -> BoxFuture<'a, Result<Vec<ChatFolder>>>;
    fn remove_from_folder<'a>(
        &'a self,
        conversation_id: &'a str,
        folder_id: &'a str,
    ) -> BoxFuture<'a, Result<Vec<ChatFolder>>>;
    fn change_folders(&self, change: FolderChange) -> BoxFuture<'_, Result<Vec<ChatFolder>>>;
    fn set_channel_pinned<'a>(
        &'a self,
        _channel_id: &'a str,
        _pinned: bool,
    ) -> BoxFuture<'a, Result<Vec<String>>> {
        Box::pin(async { Err(Error::Unsupported("channel pins without chatsvc")) })
    }
    fn set_channel_shown<'a>(
        &'a self,
        _target: ChannelTarget<'a>,
        _own_user_id: &'a str,
        _shown: bool,
        _now_ms: i64,
    ) -> BoxFuture<'a, Result<()>> {
        Box::pin(async { Err(Error::Unsupported("channel visibility without chatsvc")) })
    }
    fn set_team_shown<'a>(
        &'a self,
        _team_thread_id: &'a str,
        _shown: bool,
    ) -> BoxFuture<'a, Result<()>> {
        Box::pin(async { Err(Error::Unsupported("team visibility without chatsvc")) })
    }
    fn create_channel<'a>(
        &'a self,
        _channel: NewChannel<'a>,
        _mailbox: Mailbox<'a>,
    ) -> BoxFuture<'a, Result<()>> {
        Box::pin(async { Err(Error::Unsupported("channel creation without chatsvc")) })
    }
    fn set_channel_layout<'a>(
        &'a self,
        _channel: ExistingChannel<'a>,
        _threaded: bool,
    ) -> BoxFuture<'a, Result<()>> {
        Box::pin(async { Err(Error::Unsupported("channel layout without chatsvc")) })
    }
    fn update_channel<'a>(
        &'a self,
        _channel: ExistingChannel<'a>,
        _edit: ChannelEdit<'a>,
        _mailbox: Mailbox<'a>,
    ) -> BoxFuture<'a, Result<()>> {
        Box::pin(async { Err(Error::Unsupported("channel edits without chatsvc")) })
    }
    fn delete_channel<'a>(
        &'a self,
        _channel: ExistingChannel<'a>,
        _mailbox: Mailbox<'a>,
    ) -> BoxFuture<'a, Result<()>> {
        Box::pin(async { Err(Error::Unsupported("channel deletion without chatsvc")) })
    }
    fn leave_channel<'a>(
        &'a self,
        _team_thread_id: &'a str,
        _channel_id: &'a str,
        _my_user_id: &'a str,
    ) -> BoxFuture<'a, Result<LeaveTeamOutcome>> {
        Box::pin(async { Err(Error::Unsupported("leaving a channel without chatsvc")) })
    }
    fn leave_team<'a>(
        &'a self,
        _team_thread_id: &'a str,
        _group_id: &'a str,
        _my_user_id: &'a str,
    ) -> BoxFuture<'a, Result<LeaveTeamOutcome>> {
        Box::pin(async { Err(Error::Unsupported("leaving a team without chatsvc")) })
    }
    fn change_team<'a>(
        &'a self,
        _team_thread_id: &'a str,
        _group_id: &'a str,
        _change: &'a TeamChange,
    ) -> BoxFuture<'a, Result<()>> {
        Box::pin(async { Err(Error::Unsupported("team changes without chatsvc")) })
    }
    fn change_team_member<'a>(
        &'a self,
        _team_thread_id: &'a str,
        _group_id: &'a str,
        _user_id: &'a str,
        _change: TeamMemberChange,
    ) -> BoxFuture<'a, Result<TeamMemberOutcome>> {
        Box::pin(async { Err(Error::Unsupported("team members without chatsvc")) })
    }
    fn set_channel_moderators<'a>(
        &'a self,
        _channel_id: &'a str,
        _updates: &'a [chatsvc::ModeratorUpdate],
    ) -> BoxFuture<'a, Result<()>> {
        Box::pin(async { Err(Error::Unsupported("channel moderators without chatsvc")) })
    }
    fn linked_folders<'a>(
        &'a self,
        _channel_id: &'a str,
    ) -> BoxFuture<'a, Result<Vec<LinkedFolder>>> {
        Box::pin(async { Ok(Vec::new()) })
    }
    fn joinable_teams<'a>(
        &'a self,
        _query: Option<&'a str>,
    ) -> BoxFuture<'a, Result<Vec<JoinableTeam>>> {
        Box::pin(async { Err(Error::Unsupported("joining teams without chatsvc")) })
    }
    fn team_creation<'a>(
        &'a self,
        _my_user_id: &'a str,
    ) -> BoxFuture<'a, Result<Option<TeamCreation>>> {
        Box::pin(async { Ok(None) })
    }
    fn create_team<'a>(&'a self, _team: NewTeam<'a>) -> BoxFuture<'a, Result<CreateTeamOutcome>> {
        Box::pin(async { Err(Error::Unsupported("creating teams without chatsvc")) })
    }
    fn join_requests<'a>(&'a self, _group_id: &'a str) -> BoxFuture<'a, Result<Vec<JoinRequest>>> {
        Box::pin(async { Err(Error::Unsupported("join requests without chatsvc")) })
    }
    fn answer_join_request<'a>(
        &'a self,
        _group_id: &'a str,
        _user_mri: &'a str,
        _accept: bool,
    ) -> BoxFuture<'a, Result<Option<JoinRefusal>>> {
        Box::pin(async { Err(Error::Unsupported("join requests without chatsvc")) })
    }
    fn answer_join_requests<'a>(
        &'a self,
        _group_id: &'a str,
        _user_mris: &'a [String],
        _accept: bool,
    ) -> BoxFuture<'a, Result<HashMap<String, JoinRefusal>>> {
        Box::pin(async { Err(Error::Unsupported("join requests without chatsvc")) })
    }
    fn join_team<'a>(&'a self, _group_id: &'a str) -> BoxFuture<'a, Result<()>> {
        Box::pin(async { Err(Error::Unsupported("joining teams without chatsvc")) })
    }
    fn join_team_by_code<'a>(
        &'a self,
        _code: &'a str,
    ) -> BoxFuture<'a, Result<Option<JoinedByCode>>> {
        Box::pin(async { Err(Error::Unsupported("joining teams without chatsvc")) })
    }
    fn add_team_members<'a>(
        &'a self,
        _team_thread_id: &'a str,
        _group_id: &'a str,
        _user_ids: &'a [String],
    ) -> BoxFuture<'a, Result<usize>> {
        Box::pin(async { Err(Error::Unsupported("team members without chatsvc")) })
    }
    fn set_team_picture<'a>(
        &'a self,
        _team_thread_id: &'a str,
        _group_id: &'a str,
        _jpeg: &'a [u8],
    ) -> BoxFuture<'a, Result<()>> {
        Box::pin(async { Err(Error::Unsupported("team pictures without chatsvc")) })
    }
    fn deleted_channels<'a>(
        &'a self,
        _team_thread_id: &'a str,
    ) -> BoxFuture<'a, Result<Vec<DeletedChannel>>> {
        Box::pin(async { Err(Error::Unsupported("deleted channels without chatsvc")) })
    }
    fn restore_channel<'a>(
        &'a self,
        _channel: ExistingChannel<'a>,
        _mailbox: Mailbox<'a>,
    ) -> BoxFuture<'a, Result<()>> {
        Box::pin(async { Err(Error::Unsupported("deleted channels without chatsvc")) })
    }
    fn archive_channel<'a>(
        &'a self,
        _group_id: &'a str,
        _channel_id: &'a str,
        _change: ChannelArchiving,
    ) -> BoxFuture<'a, Result<()>> {
        Box::pin(async { Err(Error::Unsupported("channel archiving without chatsvc")) })
    }
    fn share_channel<'a>(
        &'a self,
        _channel: SharedChannel<'a>,
        _with: &'a ChannelShare,
    ) -> BoxFuture<'a, Result<Vec<ShareRefusal>>> {
        Box::pin(async { Err(Error::Unsupported("channel sharing without chatsvc")) })
    }
    fn teams_sharing_channel<'a>(
        &'a self,
        _channel_id: &'a str,
    ) -> BoxFuture<'a, Result<Vec<String>>> {
        Box::pin(async { Err(Error::Unsupported("channel sharing without chatsvc")) })
    }
    fn channel_invitations<'a>(&'a self) -> BoxFuture<'a, Result<Vec<ChannelInvitation>>> {
        Box::pin(async { Err(Error::Unsupported("channel invitations without chatsvc")) })
    }
    fn accept_channel_invitation<'a>(
        &'a self,
        _id: &'a str,
        _team_thread_id: &'a str,
    ) -> BoxFuture<'a, Result<()>> {
        Box::pin(async { Err(Error::Unsupported("channel invitations without chatsvc")) })
    }
    fn decline_channel_invitation<'a>(&'a self, _id: &'a str) -> BoxFuture<'a, Result<()>> {
        Box::pin(async { Err(Error::Unsupported("channel invitations without chatsvc")) })
    }
    fn remove_channel_invitation<'a>(&'a self, _id: &'a str) -> BoxFuture<'a, Result<()>> {
        Box::pin(async { Err(Error::Unsupported("channel invitations without chatsvc")) })
    }
    fn teams_activity<'a>(&'a self, _range: ActivityRange) -> BoxFuture<'a, Result<TeamsActivity>> {
        Box::pin(async { Err(Error::Unsupported("team activity without chatsvc")) })
    }
    fn channel_email<'a>(
        &'a self,
        _channel_id: &'a str,
        _may_create: bool,
    ) -> BoxFuture<'a, Result<ChannelEmailAnswer>> {
        Box::pin(async { Err(Error::Unsupported("channel email without chatsvc")) })
    }
    fn set_channel_email_senders<'a>(
        &'a self,
        _channel_id: &'a str,
        _senders: ChannelEmailSenders,
        _domains: &'a [String],
    ) -> BoxFuture<'a, Result<()>> {
        Box::pin(async { Err(Error::Unsupported("channel email without chatsvc")) })
    }
    fn remove_channel_email<'a>(&'a self, _channel_id: &'a str) -> BoxFuture<'a, Result<()>> {
        Box::pin(async { Err(Error::Unsupported("channel email without chatsvc")) })
    }
    fn team_settings<'a>(
        &'a self,
        _team_thread_id: &'a str,
    ) -> BoxFuture<'a, Result<TeamSettings>> {
        Box::pin(async { Err(Error::Unsupported("team settings without chatsvc")) })
    }
    fn change_team_setting<'a>(
        &'a self,
        _team_thread_id: &'a str,
        _change: TeamSettingChange,
    ) -> BoxFuture<'a, Result<()>> {
        Box::pin(async { Err(Error::Unsupported("team settings without chatsvc")) })
    }
    fn team_join_code<'a>(
        &'a self,
        _team_thread_id: &'a str,
        _request: JoinCodeRequest,
    ) -> BoxFuture<'a, Result<Option<String>>> {
        Box::pin(async { Err(Error::Unsupported("team codes without chatsvc")) })
    }
}

pub struct ChatsvcFolderSource {
    pins: Pins<SessionTransport>,
    team_admin: TeamAdmin,
    threads: ChatListing,
    visibility: ChannelVisibility,
    settings: UserSettings,
    channel_settings: ChannelSettings,
    properties: Mutex<Option<Value>>,
    skin_tone: Mutex<Option<u8>>,
    default_reactions: Mutex<Option<Vec<String>>>,
    group_ids: Mutex<HashMap<String, String>>,
}

impl ChatsvcFolderSource {
    pub fn new(session: &Session) -> Self {
        ChatsvcFolderSource {
            pins: Pins::new(session),
            team_admin: TeamAdmin::new(session),
            threads: ChatListing::new(session),
            visibility: ChannelVisibility::new(session),
            settings: UserSettings::new(session),
            channel_settings: ChannelSettings::new(session),
            properties: Mutex::new(None),
            skin_tone: Mutex::new(None),
            default_reactions: Mutex::new(None),
            group_ids: Mutex::new(HashMap::new()),
        }
    }
}

impl FolderSource for ChatsvcFolderSource {
    fn folders(&self) -> BoxFuture<'_, Result<Vec<ChatFolder>>> {
        Box::pin(async { Ok(convert(self.pins.folders().await?)) })
    }

    fn pinned_channels(&self) -> BoxFuture<'_, Result<Vec<String>>> {
        Box::pin(async { Ok(self.pins.pinned_channels().await?.channel_ids) })
    }

    fn set_channel_pinned<'a>(
        &'a self,
        channel_id: &'a str,
        pinned: bool,
    ) -> BoxFuture<'a, Result<Vec<String>>> {
        Box::pin(async move {
            let answer = if pinned {
                self.pins.pin_channel(channel_id).await?
            } else {
                self.pins.unpin_channel(channel_id).await?
            };
            Ok(answer.channel_ids)
        })
    }

    fn set_channel_shown<'a>(
        &'a self,
        target: ChannelTarget<'a>,
        own_user_id: &'a str,
        shown: bool,
        now_ms: i64,
    ) -> BoxFuture<'a, Result<()>> {
        Box::pin(async move {
            Ok(self
                .visibility
                .set_channel_shown(&target, own_user_id, shown, now_ms)
                .await?)
        })
    }

    fn set_team_shown<'a>(
        &'a self,
        team_thread_id: &'a str,
        shown: bool,
    ) -> BoxFuture<'a, Result<()>> {
        Box::pin(async move {
            Ok(self
                .visibility
                .set_team_shown(team_thread_id, shown)
                .await?)
        })
    }

    fn create_channel<'a>(
        &'a self,
        channel: NewChannel<'a>,
        mailbox: Mailbox<'a>,
    ) -> BoxFuture<'a, Result<()>> {
        Box::pin(async move { Ok(self.team_admin.create_channel(&channel, mailbox).await?) })
    }

    fn set_channel_layout<'a>(
        &'a self,
        channel: ExistingChannel<'a>,
        threaded: bool,
    ) -> BoxFuture<'a, Result<()>> {
        Box::pin(async move {
            let start = std::time::Instant::now();
            self.team_admin
                .set_channel_layout(channel, threaded)
                .await?;
            let written = std::time::Instant::now();
            let saved = self
                .pins
                .confirmed_channel_layout(channel.team_thread_id, channel.channel_id)
                .await?;
            log::debug!(
                "channel layout: write {:?}, confirmation {:?}",
                written.duration_since(start),
                written.elapsed()
            );
            if saved != Some(threaded) {
                return Err(Error::Unsupported(
                    "Teams did not confirm the requested layout",
                ));
            }
            Ok(())
        })
    }

    fn update_channel<'a>(
        &'a self,
        channel: ExistingChannel<'a>,
        edit: ChannelEdit<'a>,
        mailbox: Mailbox<'a>,
    ) -> BoxFuture<'a, Result<()>> {
        Box::pin(async move {
            Ok(self
                .team_admin
                .update_channel(channel, edit, mailbox)
                .await?)
        })
    }

    fn delete_channel<'a>(
        &'a self,
        channel: ExistingChannel<'a>,
        mailbox: Mailbox<'a>,
    ) -> BoxFuture<'a, Result<()>> {
        Box::pin(async move { Ok(self.team_admin.delete_channel(channel, mailbox).await?) })
    }

    fn leave_channel<'a>(
        &'a self,
        team_thread_id: &'a str,
        channel_id: &'a str,
        my_user_id: &'a str,
    ) -> BoxFuture<'a, Result<LeaveTeamOutcome>> {
        Box::pin(async move {
            Ok(self
                .team_admin
                .leave_channel(team_thread_id, channel_id, my_user_id)
                .await?)
        })
    }

    fn leave_team<'a>(
        &'a self,
        team_thread_id: &'a str,
        group_id: &'a str,
        my_user_id: &'a str,
    ) -> BoxFuture<'a, Result<LeaveTeamOutcome>> {
        Box::pin(async move {
            Ok(self
                .team_admin
                .leave_team(team_thread_id, group_id, my_user_id)
                .await?)
        })
    }

    fn change_team<'a>(
        &'a self,
        team_thread_id: &'a str,
        group_id: &'a str,
        change: &'a TeamChange,
    ) -> BoxFuture<'a, Result<()>> {
        Box::pin(async move {
            Ok(self
                .team_admin
                .change_team(team_thread_id, group_id, change)
                .await?)
        })
    }

    fn change_team_member<'a>(
        &'a self,
        team_thread_id: &'a str,
        group_id: &'a str,
        user_id: &'a str,
        change: TeamMemberChange,
    ) -> BoxFuture<'a, Result<TeamMemberOutcome>> {
        Box::pin(async move {
            Ok(self
                .team_admin
                .change_team_member(team_thread_id, group_id, user_id, change)
                .await?)
        })
    }

    fn set_channel_moderators<'a>(
        &'a self,
        channel_id: &'a str,
        updates: &'a [chatsvc::ModeratorUpdate],
    ) -> BoxFuture<'a, Result<()>> {
        Box::pin(async move {
            Ok(self
                .team_admin
                .set_channel_moderators(channel_id, updates)
                .await?)
        })
    }

    fn linked_folders<'a>(
        &'a self,
        channel_id: &'a str,
    ) -> BoxFuture<'a, Result<Vec<LinkedFolder>>> {
        Box::pin(async move { Ok(self.team_admin.linked_folders(channel_id).await?) })
    }

    fn joinable_teams<'a>(
        &'a self,
        query: Option<&'a str>,
    ) -> BoxFuture<'a, Result<Vec<JoinableTeam>>> {
        Box::pin(async move { Ok(self.team_admin.joinable_teams(query).await?) })
    }

    fn team_creation<'a>(
        &'a self,
        my_user_id: &'a str,
    ) -> BoxFuture<'a, Result<Option<TeamCreation>>> {
        Box::pin(async move { Ok(self.team_admin.team_creation(my_user_id).await?) })
    }

    fn create_team<'a>(&'a self, team: NewTeam<'a>) -> BoxFuture<'a, Result<CreateTeamOutcome>> {
        Box::pin(async move { Ok(self.team_admin.create_team(&team).await?) })
    }

    fn join_requests<'a>(&'a self, group_id: &'a str) -> BoxFuture<'a, Result<Vec<JoinRequest>>> {
        Box::pin(async move { Ok(self.team_admin.join_requests(group_id).await?) })
    }

    fn answer_join_request<'a>(
        &'a self,
        group_id: &'a str,
        user_mri: &'a str,
        accept: bool,
    ) -> BoxFuture<'a, Result<Option<JoinRefusal>>> {
        Box::pin(async move {
            Ok(self
                .team_admin
                .answer_join_request(group_id, user_mri, accept)
                .await?)
        })
    }

    fn answer_join_requests<'a>(
        &'a self,
        group_id: &'a str,
        user_mris: &'a [String],
        accept: bool,
    ) -> BoxFuture<'a, Result<HashMap<String, JoinRefusal>>> {
        Box::pin(async move {
            Ok(self
                .team_admin
                .answer_join_requests(group_id, user_mris, accept)
                .await?)
        })
    }

    fn set_team_picture<'a>(
        &'a self,
        team_thread_id: &'a str,
        group_id: &'a str,
        jpeg: &'a [u8],
    ) -> BoxFuture<'a, Result<()>> {
        Box::pin(async move {
            let picture = STANDARD.encode(jpeg);
            Ok(self
                .team_admin
                .set_team_picture(team_thread_id, group_id, &picture)
                .await?)
        })
    }

    fn deleted_channels<'a>(
        &'a self,
        team_thread_id: &'a str,
    ) -> BoxFuture<'a, Result<Vec<DeletedChannel>>> {
        Box::pin(async move { Ok(self.team_admin.deleted_channels(team_thread_id).await?) })
    }

    fn restore_channel<'a>(
        &'a self,
        channel: ExistingChannel<'a>,
        mailbox: Mailbox<'a>,
    ) -> BoxFuture<'a, Result<()>> {
        Box::pin(async move { Ok(self.team_admin.restore_channel(channel, mailbox).await?) })
    }

    fn archive_channel<'a>(
        &'a self,
        group_id: &'a str,
        channel_id: &'a str,
        change: ChannelArchiving,
    ) -> BoxFuture<'a, Result<()>> {
        let write = (self.team_admin).archive_channel(group_id, channel_id, change);
        Box::pin(async move { Ok(write.await?) })
    }

    fn share_channel<'a>(
        &'a self,
        channel: SharedChannel<'a>,
        with: &'a ChannelShare,
    ) -> BoxFuture<'a, Result<Vec<ShareRefusal>>> {
        Box::pin(async move { Ok(self.team_admin.share_channel(channel, with).await?) })
    }

    fn teams_sharing_channel<'a>(
        &'a self,
        channel_id: &'a str,
    ) -> BoxFuture<'a, Result<Vec<String>>> {
        Box::pin(async move { Ok(self.team_admin.teams_sharing_channel(channel_id).await?) })
    }

    fn channel_invitations<'a>(&'a self) -> BoxFuture<'a, Result<Vec<ChannelInvitation>>> {
        Box::pin(async move { Ok(self.team_admin.channel_invitations().await?) })
    }

    fn accept_channel_invitation<'a>(
        &'a self,
        id: &'a str,
        team_thread_id: &'a str,
    ) -> BoxFuture<'a, Result<()>> {
        let write = self
            .team_admin
            .accept_channel_invitation(id, team_thread_id);
        Box::pin(async move { Ok(write.await?) })
    }

    fn decline_channel_invitation<'a>(&'a self, id: &'a str) -> BoxFuture<'a, Result<()>> {
        Box::pin(async move { Ok(self.team_admin.decline_channel_invitation(id).await?) })
    }

    fn remove_channel_invitation<'a>(&'a self, id: &'a str) -> BoxFuture<'a, Result<()>> {
        Box::pin(async move { Ok(self.team_admin.remove_channel_invitation(id).await?) })
    }

    fn teams_activity<'a>(&'a self, range: ActivityRange) -> BoxFuture<'a, Result<TeamsActivity>> {
        Box::pin(async move { Ok(self.team_admin.teams_activity(range).await?) })
    }

    fn channel_email<'a>(
        &'a self,
        channel_id: &'a str,
        may_create: bool,
    ) -> BoxFuture<'a, Result<ChannelEmailAnswer>> {
        let read = self.team_admin.channel_email(channel_id, may_create);
        Box::pin(async move { Ok(read.await?) })
    }

    fn set_channel_email_senders<'a>(
        &'a self,
        channel_id: &'a str,
        senders: ChannelEmailSenders,
        domains: &'a [String],
    ) -> BoxFuture<'a, Result<()>> {
        let write = (self.team_admin).set_channel_email_senders(channel_id, senders, domains);
        Box::pin(async move { Ok(write.await?) })
    }

    fn remove_channel_email<'a>(&'a self, channel_id: &'a str) -> BoxFuture<'a, Result<()>> {
        Box::pin(async move { Ok(self.team_admin.remove_channel_email(channel_id).await?) })
    }

    fn team_settings<'a>(&'a self, team_thread_id: &'a str) -> BoxFuture<'a, Result<TeamSettings>> {
        Box::pin(async move {
            let thread = self.threads.thread(team_thread_id).await?;
            TeamSettings::of_thread(&thread).ok_or(Error::Unsupported("a team without settings"))
        })
    }

    fn change_team_setting<'a>(
        &'a self,
        team_thread_id: &'a str,
        change: TeamSettingChange,
    ) -> BoxFuture<'a, Result<()>> {
        Box::pin(async move {
            Ok(self
                .team_admin
                .change_team_setting(team_thread_id, change)
                .await?)
        })
    }

    fn team_join_code<'a>(
        &'a self,
        team_thread_id: &'a str,
        request: JoinCodeRequest,
    ) -> BoxFuture<'a, Result<Option<String>>> {
        Box::pin(async move {
            Ok(self
                .team_admin
                .team_join_code(team_thread_id, request)
                .await?)
        })
    }

    fn join_team<'a>(&'a self, group_id: &'a str) -> BoxFuture<'a, Result<()>> {
        Box::pin(async move { Ok(self.team_admin.join_team(group_id).await?) })
    }

    fn join_team_by_code<'a>(
        &'a self,
        code: &'a str,
    ) -> BoxFuture<'a, Result<Option<JoinedByCode>>> {
        Box::pin(async move { Ok(self.team_admin.join_team_by_code(code).await?) })
    }

    fn add_team_members<'a>(
        &'a self,
        team_thread_id: &'a str,
        group_id: &'a str,
        user_ids: &'a [String],
    ) -> BoxFuture<'a, Result<usize>> {
        Box::pin(async move {
            Ok(self
                .team_admin
                .add_team_members(team_thread_id, group_id, user_ids)
                .await?)
        })
    }

    fn team_listing(&self) -> BoxFuture<'_, Result<Vec<chatsvc::ListedTeam>>> {
        Box::pin(async { Ok(self.pins.team_listing().await?) })
    }

    fn team_layout(&self) -> BoxFuture<'_, Result<TeamLayoutAnswer>> {
        Box::pin(async {
            let (layout, copy_blocks) = self.pins.teams_and_copy_blocks().await?;
            *self.group_ids.lock().unwrap() = group_ids_by_thread(&layout);
            let unknown: Vec<String> = layout
                .iter()
                .flat_map(|team| &team.channels)
                .filter(|channel| channel.notifications.is_none())
                .map(|channel| channel.channel_id.clone())
                .collect();
            let fallback = if unknown.is_empty() {
                HashMap::new()
            } else {
                self.channel_settings
                    .fetch(&unknown)
                    .await
                    .unwrap_or_default()
            };
            let about = about_teams(&layout);
            let teams = layout
                .into_iter()
                .map(|team| layout_record(team, &fallback))
                .collect();
            Ok(TeamLayoutAnswer {
                teams,
                copy_blocks,
                about,
            })
        })
    }

    fn section_settings(&self) -> BoxFuture<'_, Result<ChatSectionSettings>> {
        Box::pin(async {
            let properties = self.settings.properties().await?;
            let sections = parse_chat_sections(&properties);
            *self.skin_tone.lock().unwrap() = parse_skin_tone(&properties);
            *self.default_reactions.lock().unwrap() = parse_default_reactions(&properties);
            *self.properties.lock().unwrap() = Some(properties);
            Ok(sections)
        })
    }

    fn preferred_skin_tone(&self) -> Option<u8> {
        *self.skin_tone.lock().unwrap()
    }

    fn set_skin_tone(&self, tone: u8) -> BoxFuture<'_, Result<()>> {
        Box::pin(async move { Ok(self.settings.set_skin_tone(tone).await?) })
    }

    fn default_reactions(&self) -> Option<Vec<String>> {
        self.default_reactions.lock().unwrap().clone()
    }

    fn set_default_reactions<'a>(
        &'a self,
        reaction_ids: &'a [String],
    ) -> BoxFuture<'a, Result<()>> {
        Box::pin(async move { Ok(self.settings.set_default_reactions(reaction_ids).await?) })
    }

    fn teams_order(&self) -> BoxFuture<'_, Result<Vec<(String, i64)>>> {
        Box::pin(async {
            let cached = self.properties.lock().unwrap().take();
            let properties = match cached {
                Some(properties) => properties,
                None => self.settings.properties().await?,
            };
            let known = self.group_ids.lock().unwrap().clone();
            let group_ids = if known.is_empty() {
                group_ids_by_thread(&self.pins.team_layout().await?)
            } else {
                known
            };
            Ok(order_by_group_id(
                parse_teams_order(&properties),
                &group_ids,
            ))
        })
    }

    fn set_section_enabled(
        &self,
        section: ChatSection,
        enabled: bool,
    ) -> BoxFuture<'_, Result<()>> {
        Box::pin(async move { Ok(self.settings.set_chat_section(section, enabled).await?) })
    }

    fn set_folder_expanded<'a>(
        &'a self,
        folder_id: &'a str,
        expanded: bool,
    ) -> BoxFuture<'a, Result<()>> {
        Box::pin(async move { Ok(self.pins.set_folder_expanded(folder_id, expanded).await?) })
    }

    fn move_to_folder<'a>(
        &'a self,
        conversation_id: &'a str,
        target_folder_id: &'a str,
        index: Option<usize>,
    ) -> BoxFuture<'a, Result<Vec<ChatFolder>>> {
        Box::pin(async move {
            Ok(convert(
                self.pins
                    .move_to_folder(conversation_id, target_folder_id, index)
                    .await?,
            ))
        })
    }

    fn remove_from_folder<'a>(
        &'a self,
        conversation_id: &'a str,
        folder_id: &'a str,
    ) -> BoxFuture<'a, Result<Vec<ChatFolder>>> {
        Box::pin(async move {
            Ok(convert(
                self.pins
                    .remove_from_folder(conversation_id, folder_id)
                    .await?,
            ))
        })
    }

    fn change_folders(&self, change: FolderChange) -> BoxFuture<'_, Result<Vec<ChatFolder>>> {
        Box::pin(async move {
            let folders = match &change {
                FolderChange::Create { name, emoji } => {
                    self.pins.create_folder(name, emoji.as_deref()).await?
                }
                FolderChange::Rename {
                    folder_id,
                    name,
                    emoji,
                } => {
                    self.pins
                        .rename_folder(
                            folder_id,
                            name.as_deref(),
                            emoji.as_ref().map(|emoji| emoji.as_deref()),
                        )
                        .await?
                }
                FolderChange::Delete { folder_id } => self.pins.delete_folder(folder_id).await?,
                FolderChange::Move {
                    folder_id,
                    target_folder_id,
                } => self.pins.move_folder(folder_id, target_folder_id).await?,
                FolderChange::Sort { folder_id, sort } => {
                    self.pins
                        .set_folder_sort(folder_id, sort.server_value())
                        .await?
                }
                FolderChange::View {
                    folder_id,
                    unread_only,
                } => {
                    self.pins
                        .set_folder_unread_only(folder_id, *unread_only)
                        .await?
                }
            };
            Ok(convert(folders))
        })
    }
}

fn convert(folders: chatsvc::Folders) -> Vec<ChatFolder> {
    folders
        .folders
        .into_iter()
        .map(|folder| ChatFolder {
            id: folder.id,
            name: folder.name,
            kind: match folder.kind {
                chatsvc::FolderKind::Favorites => FolderKind::Favorites,
                chatsvc::FolderKind::UserCreated => FolderKind::UserCreated,
                chatsvc::FolderKind::Recent => FolderKind::Recent,
                chatsvc::FolderKind::Meeting => FolderKind::Meeting,
                chatsvc::FolderKind::Muted => FolderKind::Muted,
            },
            expanded: folder.expanded,
            sort_type: folder.sort_type,
            unread_only: folder.unread_only,
            conversation_ids: folder.conversation_ids,
            emoji: folder.emoji,
        })
        .collect()
}

fn stored_team_order(teams: &[store::SidebarTeam]) -> Vec<(String, i64)> {
    teams
        .iter()
        .enumerate()
        .map(|(position, team)| (team.team.id.clone(), position as i64))
        .collect()
}

fn group_ids_by_thread(layout: &[chatsvc::TeamLayout]) -> HashMap<String, String> {
    layout
        .iter()
        .filter_map(|team| Some((team.team_id.clone(), team.group_id.clone()?)))
        .collect()
}

fn order_by_group_id(
    order: Vec<(String, i64)>,
    group_ids: &HashMap<String, String>,
) -> Vec<(String, i64)> {
    order
        .into_iter()
        .map(|(team_id, position)| match group_ids.get(&team_id) {
            Some(group_id) => (group_id.clone(), position),
            None => (team_id, position),
        })
        .collect()
}

fn sort_teams_by_order(teams: &mut [TeamLayoutRecord], order: &[(String, i64)]) {
    let positions: HashMap<&str, i64> = order
        .iter()
        .map(|(team_id, position)| (team_id.as_str(), *position))
        .collect();
    teams.sort_by_key(|team| {
        positions
            .get(team.team_id.as_str())
            .copied()
            .unwrap_or(i64::MAX)
    });
}

fn resolve_notifications(
    channel: &chatsvc::ChannelLayout,
    fallback: &HashMap<String, ChannelNotifications>,
) -> ChannelNotifications {
    channel
        .notifications
        .or_else(|| fallback.get(&channel.channel_id).copied())
        .unwrap_or_else(|| ChannelNotifications::from_followed(channel.followed))
}

fn notification_record(notifications: ChannelNotifications) -> store::ChannelNotifications {
    store::ChannelNotifications {
        level: match notifications.level {
            ChannelNotificationLevel::BannerAndFeed => {
                store::ChannelNotificationLevel::BannerAndFeed
            }
            ChannelNotificationLevel::Feed => store::ChannelNotificationLevel::Feed,
            ChannelNotificationLevel::Off => store::ChannelNotificationLevel::Off,
        },
        include_replies: notifications.include_replies,
    }
}

pub(crate) fn chatsvc_notifications(
    notifications: store::ChannelNotifications,
) -> ChannelNotifications {
    ChannelNotifications {
        level: match notifications.level {
            store::ChannelNotificationLevel::BannerAndFeed => {
                ChannelNotificationLevel::BannerAndFeed
            }
            store::ChannelNotificationLevel::Feed => ChannelNotificationLevel::Feed,
            store::ChannelNotificationLevel::Off => ChannelNotificationLevel::Off,
        },
        include_replies: notifications.include_replies,
    }
}

fn layout_record(
    team: chatsvc::TeamLayout,
    fallback: &HashMap<String, ChannelNotifications>,
) -> TeamLayoutRecord {
    TeamLayoutRecord {
        copy_blocked: team.copy_blocked,
        team_id: team.group_id.unwrap_or(team.team_id),
        hidden: team.hidden,
        rights: store::TeamRights {
            owner: team.rights.owner,
            add_channel: team.rights.add_channel,
            add_private_channel: team.rights.add_private_channel,
            add_shared_channel: team.rights.add_shared_channel,
            edit_channel: team.rights.edit_channel,
            delete_channel: team.rights.delete_channel,
            leave: team.rights.leave,
            add_workflow: team.rights.add_workflow,
        },
        channels: team
            .channels
            .into_iter()
            .map(|channel| ChannelLayoutRecord {
                notifications: notification_record(resolve_notifications(&channel, fallback)),
                channel_id: channel.channel_id,
                general: channel.general,
                hidden: channel.hidden,
                substrate_group_id: channel.substrate_group_id,
                threaded: channel.threaded,
                external_members: channel.external_members,
                access: access_record(channel.access),
                tabs: channel.tabs.into_iter().map(tab_record).collect(),
            })
            .collect(),
    }
}

fn access_record(access: chatsvc::ChannelAccess) -> store::ChannelAccess {
    let lock = |lock| match lock {
        chatsvc::ChannelLock::TeamArchived => store::ChannelLock::TeamArchived,
        chatsvc::ChannelLock::ChannelArchived => store::ChannelLock::ChannelArchived,
        chatsvc::ChannelLock::Muted => store::ChannelLock::Muted,
        chatsvc::ChannelLock::Moderated => store::ChannelLock::Moderated,
    };
    store::ChannelAccess {
        can_leave: access.can_leave,
        change_tabs: access.change_tabs,
        post_lock: access.post_lock.map(lock),
        reply_lock: access.reply_lock.map(lock),
    }
}

pub(crate) fn tab_record(tab: chatsvc::ChannelTab) -> ChannelTabRecord {
    ChannelTabRecord {
        tab_id: tab.id,
        name: tab.name,
        definition_id: tab.definition_id,
        open_url: tab.open_url,
    }
}

const META_TEAM_LAYOUT_AT: &str = "team_layout_refreshed_at";
/// How long a forced team layout refresh waits for a hide or notification change it overlapped.
const LAYOUT_WRITE_WAIT: std::time::Duration = std::time::Duration::from_secs(5);
const KIND_FAVORITES: &str = "Favorites";
const KIND_USER_CREATED: &str = "UserCreated";
const KIND_RECENT: &str = "RecentChats";
const KIND_MEETING: &str = "MeetingChats";
const KIND_MUTED: &str = "MutedChats";
const META_MUTED_SECTION: &str = "chat_section_muted";
const META_MEETING_SECTION: &str = "chat_section_meeting";
const META_MESSAGE_PREVIEWS: &str = "chat_list_message_previews";
const META_COMBINED_VIEW: &str = "combined_chat_view";
const META_ADAPTIVE_RAIL: &str = "adaptive_rail";

fn to_record(folder: &ChatFolder) -> FolderRecord {
    FolderRecord {
        id: folder.id.clone(),
        name: folder.name.clone(),
        kind: match folder.kind {
            FolderKind::Favorites => KIND_FAVORITES,
            FolderKind::UserCreated => KIND_USER_CREATED,
            FolderKind::Recent => KIND_RECENT,
            FolderKind::Meeting => KIND_MEETING,
            FolderKind::Muted => KIND_MUTED,
        }
        .to_owned(),
        expanded: folder.expanded,
        sort_type: folder.sort_type.clone(),
        unread_only: folder.unread_only,
        conversation_ids: folder.conversation_ids.clone(),
        emoji: folder.emoji.clone(),
    }
}

fn from_record(record: FolderRecord) -> ChatFolder {
    ChatFolder {
        id: record.id,
        name: record.name,
        kind: match record.kind.as_str() {
            KIND_FAVORITES => FolderKind::Favorites,
            KIND_RECENT => FolderKind::Recent,
            KIND_MEETING => FolderKind::Meeting,
            KIND_MUTED => FolderKind::Muted,
            _ => FolderKind::UserCreated,
        },
        expanded: record.expanded,
        sort_type: record.sort_type,
        unread_only: record.unread_only,
        conversation_ids: record.conversation_ids,
        emoji: record.emoji,
    }
}

pub fn stored_section_settings(store: &Store) -> Result<ChatSectionSettings> {
    let [
        muted,
        meeting,
        message_previews,
        adaptive_rail,
        combined_view,
    ] = store
        .org_meta_snapshot([
            META_MUTED_SECTION,
            META_MEETING_SECTION,
            META_MESSAGE_PREVIEWS,
            META_ADAPTIVE_RAIL,
            META_COMBINED_VIEW,
        ])?
        .map(|value| value.and_then(|value| value.parse().ok()));
    Ok(ChatSectionSettings {
        muted,
        meeting,
        message_previews,
        adaptive_rail,
        combined_view,
    })
}

pub fn store_section_settings(store: &Store, settings: &ChatSectionSettings) -> Result<()> {
    let values = [
        (META_MUTED_SECTION, settings.muted),
        (META_MEETING_SECTION, settings.meeting),
        (META_ADAPTIVE_RAIL, settings.adaptive_rail),
        (META_COMBINED_VIEW, settings.combined_view),
        (META_MESSAGE_PREVIEWS, settings.message_previews),
    ]
    .map(|(key, value)| {
        (
            key,
            value.map(|enabled| enabled.to_string()).unwrap_or_default(),
        )
    });
    Ok(store.set_org_meta_batch(&values)?)
}

impl<R: Remote> SyncEngine<R> {
    pub fn with_folder_source(mut self, source: Arc<dyn FolderSource>) -> Self {
        self.folder_source = Some(source);
        self
    }

    pub fn chat_folders(&self) -> Result<Vec<ChatFolder>> {
        Ok(self.store.folders()?.into_iter().map(from_record).collect())
    }

    pub fn pinned_channels(&self) -> Result<Vec<String>> {
        Ok(self.store.pinned_channel_ids()?)
    }

    pub async fn refresh_folders(&self) -> Result<()> {
        let list = self.refresh_folder_list().await;
        self.finish_folder_refresh(list).await
    }

    /// The first part of [`Self::refresh_folders`]: its answer says whether the login works now,
    /// before the slower reads.
    pub async fn refresh_folder_list(&self) -> Result<()> {
        let source = self.folder_source()?;
        // The reads below can wait a long time for a token. A section created while they are in
        // flight is newer than their answer, which would drop it from the list (issue #290).
        let mark = self.folder_writes.mark();
        match tokio::try_join!(source.folders(), source.pinned_channels()) {
            Ok((folders, channels)) => {
                let _guard = self.folder_write_lock.lock().await;
                if self.folder_writes.none_since(mark) {
                    self.store_folders(&folders, &channels)
                } else {
                    Ok(())
                }
            }
            Err(error) => Err(error),
        }
    }

    /// The rest of [`Self::refresh_folders`], also after a failed `list`.
    pub async fn finish_folder_refresh(&self, list: Result<()>) -> Result<()> {
        let source = match self.folder_source() {
            Ok(source) => source,
            Err(error) => return list.and(Err(error)),
        };
        self.refresh_section_settings(source).await;
        let layout = self.refresh_team_layout(source, false).await;
        match (list, layout) {
            (Err(folders_error), Err(layout_error)) => {
                Err(Error::Folders(format!("{folders_error}; {layout_error}")))
            }
            (Err(error), Ok(())) | (Ok(()), Err(error)) => Err(error),
            (Ok(()), Ok(())) => Ok(()),
        }
    }

    async fn refresh_section_settings(&self, source: &Arc<dyn FolderSource>) {
        let _guard = self.chat_list_settings_lock.lock().await;
        let mark = self.settings_writes.mark();
        let outcome = match source.section_settings().await {
            // A skin tone or reaction set changed while the read waited is newer than its answer.
            Ok(settings) if !self.settings_writes.none_since(mark) => {
                self.apply_section_settings(&settings)
            }
            Ok(settings) => self
                .apply_section_settings(&settings)
                .and_then(|()| match source.preferred_skin_tone() {
                    Some(tone) => crate::skin_tone::store_account_skin_tone(&self.store, tone),
                    None => Ok(()),
                })
                .and_then(|()| {
                    crate::default_reactions::store_account_default_reactions(
                        &self.store,
                        source.default_reactions().as_deref(),
                    )
                }),
            Err(error) => Err(error),
        };
        if let Err(error) = outcome {
            self.report(format!("cannot refresh chat list settings: {error}"));
        }
    }

    fn apply_section_settings(&self, settings: &ChatSectionSettings) -> Result<()> {
        if stored_section_settings(&self.store).as_ref().ok() != Some(settings) {
            store_section_settings(&self.store, settings)?;
            let _ = self.events.send(CoreEvent::FoldersChanged);
        }
        Ok(())
    }

    pub async fn set_section_enabled(&self, section: ChatSection, enabled: bool) -> Result<()> {
        let _guard = self.chat_list_settings_lock.lock().await;
        self.folder_source()?
            .set_section_enabled(section, enabled)
            .await?;
        let key = match section {
            ChatSection::Muted => META_MUTED_SECTION,
            ChatSection::Meeting => META_MEETING_SECTION,
            ChatSection::MessagePreviews => META_MESSAGE_PREVIEWS,
            ChatSection::CombinedView => META_COMBINED_VIEW,
        };
        let mut values = vec![(key, enabled.to_string())];
        if section == ChatSection::CombinedView {
            values.push((META_ADAPTIVE_RAIL, true.to_string()));
        }
        if let Err(error) = self.store.set_org_meta_batch(&values) {
            self.report(format!("cannot cache chat list setting: {error}"));
        } else {
            let _ = self.events.send(CoreEvent::FoldersChanged);
        }
        Ok(())
    }

    pub async fn set_skin_tone(&self, tone: u8) -> Result<()> {
        let _write = self.settings_writes.begin();
        self.folder_source()?.set_skin_tone(tone).await?;
        // After a settings read that stored its answer before this write began.
        let _guard = self.chat_list_settings_lock.lock().await;
        crate::skin_tone::store_account_skin_tone(&self.store, tone)
    }

    pub async fn set_default_reactions(&self, reaction_ids: &[String]) -> Result<()> {
        let _write = self.settings_writes.begin();
        self.folder_source()?
            .set_default_reactions(reaction_ids)
            .await?;
        let _guard = self.chat_list_settings_lock.lock().await;
        crate::default_reactions::store_account_default_reactions(&self.store, Some(reaction_ids))
    }

    /// The app has already stored the change. It is stored again once Teams has it, in case a
    /// folder read stored its older answer before this write began, unless the user changed a
    /// section since.
    pub async fn set_folder_expanded(&self, folder_id: &str, expanded: bool) -> Result<()> {
        let _write = self.folder_writes.begin();
        let toggle = {
            // One step, so two quick clicks store their numbers in the order they took them.
            let mut toggles = self
                .folder_toggles
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            let toggle = self.touch_folder_toggle(folder_id);
            toggles.insert(folder_id.to_owned(), toggle);
            toggle
        };
        let sent = self
            .folder_source()?
            .set_folder_expanded(folder_id, expanded)
            .await;
        // A write that began before this point may answer with the section's earlier state.
        self.touch_folder_toggle(folder_id);
        sent?;
        let _guard = self.folder_write_lock.lock().await;
        // Another write (a move, a pin) may have stored a folder list from before this one; only
        // a later expand or collapse of this section decides over it.
        let newest = self
            .folder_toggles
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(folder_id)
            == Some(&toggle);
        if !newest {
            return Ok(());
        }
        let stored = self.store.folders()?;
        if stored
            .iter()
            .any(|folder| folder.id == folder_id && folder.expanded != expanded)
        {
            self.store.set_folder_expanded(folder_id, expanded)?;
            let _ = self.events.send(CoreEvent::FoldersChanged);
        }
        Ok(())
    }

    pub(crate) async fn refresh_team_layout(
        &self,
        source: &Arc<dyn FolderSource>,
        force: bool,
    ) -> Result<()> {
        let last = self.store.meta_time(META_TEAM_LAYOUT_AT)?;
        let fresh = knows_teams_about(&self.store)
            && last
                .is_some_and(|last| Utc::now() - last < self.config.team_layout_refresh_interval);
        if !force && fresh {
            return Ok(());
        }
        // A forced refresh (after a new channel) reads again when its answer was dropped, once
        // the write that overlapped it ended, but waits only so long: creating a channel waits for
        // this refresh.
        for attempt in 0..if force { 3 } else { 1 } {
            if attempt > 0 {
                let _ = tokio::time::timeout(LAYOUT_WRITE_WAIT, self.layout_writes.idle()).await;
            }
            if self.store_team_layout(source).await? {
                return Ok(());
            }
        }
        // Dropped every time: the next refresh reads again, however recent the stored layout is.
        self.store
            .set_meta_time(META_TEAM_LAYOUT_AT, DateTime::<Utc>::UNIX_EPOCH)?;
        Ok(())
    }

    /// False when a hide or a notification change overlapped the read: its answer is older than
    /// that change, so it is dropped, and the next refresh reads again.
    async fn store_team_layout(&self, source: &Arc<dyn FolderSource>) -> Result<bool> {
        let mark = self.layout_writes.mark();
        let answer = source.team_layout().await?;
        let mut layout = answer.teams;
        let before = self.store.sidebar()?.teams;
        let order = match source.teams_order().await {
            Ok(order) => order,
            Err(error) => {
                self.report(format!("cannot read the team order: {error}"));
                stored_team_order(&before)
            }
        };
        sort_teams_by_order(&mut layout, &order);
        let _guard = self.folder_write_lock.lock().await;
        if !self.layout_writes.none_since(mark) {
            return Ok(false);
        }
        self.store.replace_team_layout(&layout)?;
        crate::copy_restriction::save_blocked_channels(&self.store, &layout)?;
        crate::copy_restriction::save_blocked_chats(&self.store, &answer.copy_blocks)?;
        let about_changed = save_teams_about(&self.store, &answer.about)?;
        self.store.set_meta_time(META_TEAM_LAYOUT_AT, Utc::now())?;
        if about_changed || self.store.sidebar()?.teams != before {
            let _ = self.events.send(CoreEvent::SidebarChanged);
        }
        Ok(true)
    }

    pub async fn move_to_folder(
        &self,
        conversation_id: &str,
        target_folder_id: &str,
        index: Option<usize>,
    ) -> Result<()> {
        let _write = self.folder_writes.begin();
        let toggles = self.folder_toggle_seq.load(Ordering::SeqCst);
        let folders = self
            .folder_source()?
            .move_to_folder(conversation_id, target_folder_id, index)
            .await?;
        let _guard = self.folder_write_lock.lock().await;
        self.store_folder_answer(folders, toggles)
    }

    pub async fn remove_from_folder(&self, conversation_id: &str, folder_id: &str) -> Result<()> {
        let _write = self.folder_writes.begin();
        let toggles = self.folder_toggle_seq.load(Ordering::SeqCst);
        let folders = self
            .folder_source()?
            .remove_from_folder(conversation_id, folder_id)
            .await?;
        let _guard = self.folder_write_lock.lock().await;
        self.store_folder_answer(folders, toggles)
    }

    pub async fn change_folders(&self, change: FolderChange) -> Result<()> {
        let write = self.folder_writes.begin();
        let toggles = self.folder_toggle_seq.load(Ordering::SeqCst);
        let folders = match self.folder_source()?.change_folders(change).await {
            Ok(folders) => folders,
            Err(error) => {
                // End this write before the recovery read, so a refresh that started earlier
                // cannot store its older answer over the reconciliation.
                drop(write);
                // A write can fail after Teams applied part of the change (for example a renamed
                // section whose icon was rejected). Reconcile the store with what Teams actually
                // has before telling the UI the write failed.
                let _ = self.refresh_folders().await;
                return Err(error);
            }
        };
        let _guard = self.folder_write_lock.lock().await;
        let stored = self.store_folder_answer(folders, toggles);
        drop(write);
        stored
    }

    /// Marks an expand or collapse of `folder_id` starting or finishing; returns its number. The
    /// section keeps its newest number: a touch that took its number before another but stores it
    /// after does not move it back.
    fn touch_folder_toggle(&self, folder_id: &str) -> u64 {
        let seq = self.folder_toggle_seq.fetch_add(1, Ordering::SeqCst) + 1;
        let mut touched = self
            .folder_toggles_touched
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let newest = touched.entry(folder_id.to_owned()).or_insert(seq);
        *newest = (*newest).max(seq);
        seq
    }

    /// Stores the folder list a write answered with. A section expanded or collapsed while the
    /// write was on its way keeps its stored state: the answer can be older than that change.
    fn store_folder_answer(&self, mut folders: Vec<ChatFolder>, toggles: u64) -> Result<()> {
        let touched: Vec<String> = self
            .folder_toggles_touched
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
            .filter(|(_, seq)| **seq > toggles)
            .map(|(id, _)| id.clone())
            .collect();
        if !touched.is_empty() {
            let stored = self.store.folders()?;
            for folder in folders
                .iter_mut()
                .filter(|folder| touched.contains(&folder.id))
            {
                if let Some(record) = stored.iter().find(|record| record.id == folder.id) {
                    folder.expanded = record.expanded;
                }
            }
        }
        self.store_folders(&folders, &self.store.pinned_channel_ids()?)
    }

    pub(crate) fn folder_source(&self) -> Result<&Arc<dyn FolderSource>> {
        self.folder_source
            .as_ref()
            .ok_or(Error::Unsupported("chat folders without a folder source"))
    }

    pub(crate) fn store_folders(
        &self,
        folders: &[ChatFolder],
        channel_ids: &[String],
    ) -> Result<()> {
        let previous = (self.chat_folders()?, self.store.pinned_channel_ids()?);
        let records: Vec<FolderRecord> = folders.iter().map(to_record).collect();
        self.store.replace_folders(&records, channel_ids)?;
        if previous != (folders.to_vec(), channel_ids.to_vec()) {
            let _ = self.events.send(CoreEvent::FoldersChanged);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn channel(
        notifications: Option<ChannelNotifications>,
        followed: bool,
    ) -> chatsvc::ChannelLayout {
        chatsvc::ChannelLayout {
            substrate_group_id: None,
            channel_id: "19:a".into(),
            general: false,
            hidden: false,
            tabs: Vec::new(),
            notifications,
            followed,
            threaded: false,
            external_members: false,
            access: Default::default(),
        }
    }

    #[test]
    fn a_threads_channel_stays_one_on_its_way_to_the_store() {
        let mut threads = channel(None, false);
        threads.threaded = true;
        let team = chatsvc::TeamLayout {
            copy_blocked: false,
            team_id: "t".into(),
            group_id: None,
            hidden: false,
            rights: Default::default(),
            about: Default::default(),
            channels: vec![threads, channel(None, false)],
        };
        let record = layout_record(team, &HashMap::new());
        let flags: Vec<bool> = record.channels.iter().map(|c| c.threaded).collect();
        assert_eq!(flags, [true, false]);
    }

    fn level(level: ChannelNotificationLevel, include_replies: bool) -> ChannelNotifications {
        ChannelNotifications {
            level,
            include_replies,
        }
    }

    fn team(team_id: &str) -> TeamLayoutRecord {
        TeamLayoutRecord {
            copy_blocked: false,
            rights: Default::default(),
            team_id: team_id.into(),
            hidden: false,
            channels: Vec::new(),
        }
    }

    fn team_ids(teams: &[TeamLayoutRecord]) -> Vec<&str> {
        teams.iter().map(|team| team.team_id.as_str()).collect()
    }

    #[test]
    fn listed_teams_come_first_by_order_and_unlisted_follow_in_server_order() {
        let mut teams = vec![team("x"), team("b"), team("y"), team("a"), team("z")];
        let order = vec![
            ("a".to_owned(), 0),
            ("b".to_owned(), 1),
            ("gone".to_owned(), 2),
        ];
        sort_teams_by_order(&mut teams, &order);
        assert_eq!(team_ids(&teams), ["a", "b", "x", "y", "z"]);
    }

    #[test]
    fn real_payloads_give_the_team_order_teams_web_shows() {
        let fixture: Value =
            serde_json::from_str(include_str!("../tests/fixtures/team_order.json")).unwrap();
        let layout = chatsvc::pins::parse_team_layout(&fixture["csaTeams"]).unwrap();
        let group_ids = group_ids_by_thread(&layout);
        let order = order_by_group_id(parse_teams_order(&fixture["userProperties"]), &group_ids);
        let mut records: Vec<TeamLayoutRecord> = layout
            .into_iter()
            .map(|team| layout_record(team, &HashMap::new()))
            .collect();
        sort_teams_by_order(&mut records, &order);
        let store = Store::open_in_memory().unwrap();
        let names: HashMap<String, String> = fixture["csaTeams"]["teams"]
            .as_array()
            .unwrap()
            .iter()
            .map(|team| {
                let group_id = team["teamSiteInformation"]["groupId"].as_str().unwrap();
                let name = team["displayName"].as_str().unwrap();
                (group_id.to_owned(), name.to_owned())
            })
            .collect();
        let graph_teams: Vec<store::TeamRecord> = names
            .iter()
            .map(|(group_id, name)| store::TeamRecord {
                id: group_id.clone(),
                name: name.clone(),
            })
            .collect();
        store.upsert_teams(&graph_teams).unwrap();
        store.replace_team_layout(&records).unwrap();

        let shown: Vec<String> = store
            .sidebar()
            .unwrap()
            .teams
            .into_iter()
            .filter(|team| !team.hidden)
            .map(|team| team.team.id)
            .collect();
        let expected: Vec<String> = fixture["teamsWebShownTeams"]
            .as_array()
            .unwrap()
            .iter()
            .map(|team| team["groupId"].as_str().unwrap().to_owned())
            .collect();
        assert_eq!(shown, expected);
    }

    #[test]
    fn an_empty_order_keeps_the_server_order() {
        let mut teams = vec![team("c"), team("a"), team("b")];
        sort_teams_by_order(&mut teams, &[]);
        assert_eq!(team_ids(&teams), ["c", "a", "b"]);
    }

    #[test]
    fn channel_value_beats_the_notification_service_beats_the_followed_flag() {
        let off = level(ChannelNotificationLevel::Off, false);
        let banner = level(ChannelNotificationLevel::BannerAndFeed, true);
        let fallback = HashMap::from([("19:a".to_owned(), banner)]);
        assert_eq!(
            resolve_notifications(&channel(Some(off), true), &fallback),
            off
        );
        assert_eq!(
            resolve_notifications(&channel(None, false), &fallback),
            banner
        );
        assert_eq!(
            resolve_notifications(&channel(None, true), &HashMap::new()),
            banner
        );
        assert_eq!(
            resolve_notifications(&channel(None, false), &HashMap::new()),
            ChannelNotifications::default()
        );
    }
}
