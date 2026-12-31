use std::collections::{HashMap, HashSet};

use app_base::format::Zone;
use app_ui_kit::widgets::Unread;
use chrono::{DateTime, Utc};
use store::{
    ChannelNotificationLevel, ChannelRecord, ChatRecord, MessageImportance, Sidebar, SidebarTeam,
    is_bot_id,
};
use teams_core::{ChatSection, FolderSort, chat_picture_key, is_event_preview, is_notes_chat};

use crate::app_state::chat_title;
use crate::data::{
    Directory, FolderKind, Person, face_members, first_other_user_id, is_one_on_one,
    one_on_one_bot, unread_count, unread_importance_of,
};
use crate::format;
use crate::typing::{TypingState, preview_label};
use app_base::ui_locale::tr;

pub const OTHERS_ID: &str = "others";
pub const MEETINGS_ID: &str = "meeting_chats";
pub const MUTED_ID: &str = "muted_chats";
pub const SECTION_PAGE_SIZE: usize = 5;

pub fn favorites_fallback_name() -> String {
    tr("sidebar.favorites")
}

/// Teams sends its default English name; keep any other name as it is.
pub fn favorites_name(server_name: &str) -> String {
    match server_name.trim() {
        "" | "Favorites" => favorites_fallback_name(),
        name => name.to_owned(),
    }
}

pub fn empty_folder_hint() -> String {
    tr("sidebar.empty_folder")
}

pub fn deleted_preview() -> String {
    tr("sidebar.message_deleted")
}

pub fn deleted_chat_preview() -> String {
    tr("sidebar.chat_message_deleted")
}
const GROUP_KIND: &str = "group";

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Preview {
    Empty,
    Deleted,
    Event(String),
    Typing(String),
    Text {
        prefix: Option<String>,
        text: String,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Face {
    pub user_id: Option<String>,
    pub name: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AvatarSpec {
    Single(Face),
    Pair(Face, Face),
    Bot(Face),
    Meeting,
    Muted,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChatItem {
    pub id: String,
    pub title: String,
    pub time_label: String,
    pub preview: Preview,
    pub unread: Unread,
    pub importance: MessageImportance,
    pub muted: bool,
    pub is_group: bool,
    pub member_count: usize,
    pub avatar: AvatarSpec,
    pub presence_user: Option<String>,
    pub folder_id: Option<String>,
    /// A channel the user put in a chat folder, as Teams does for favorite channels: its team.
    /// Such a row opens the channel and is drawn as a channel, not as a chat.
    pub team_id: Option<String>,
    /// A chat dropped on this row takes its place: only in a section sorted by Custom, like Teams.
    pub reorderable: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SectionKind {
    Favorites,
    Folder,
    Others,
    Meetings,
    Muted,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Section {
    pub id: String,
    pub name: String,
    pub kind: SectionKind,
    /// Teams emoji metadata id set on a user-created section.
    pub emoji: Option<String>,
    pub collapsed: bool,
    pub count: usize,
    pub unread_chats: u32,
    pub items: Vec<ChatItem>,
    pub hidden_count: usize,
    pub list_expanded: bool,
    /// Section menu > View > Unread only. The hidden rows are the read chats, below the unread.
    pub unread_only: bool,
    pub show_empty_hint: bool,
}

pub struct SectionInput<'a> {
    pub chats: &'a [ChatRecord],
    /// Teams whose channels a chat folder may hold.
    pub teams: &'a [SidebarTeam],
    pub directory: &'a Directory,
    pub collapsed: &'a HashSet<String>,
    pub expanded_lists: &'a HashSet<String>,
    /// Chats that stay in a section with only unread chats although they are read.
    pub kept_when_read: &'a HashSet<String>,
    pub typing: &'a TypingState,
    pub now: DateTime<Utc>,
    pub offset: Zone,
}

/// The stored chat-list line is English for the bodies without text ("Sent a file"); shown in the UI language.
pub(crate) fn localized_preview(text: &str) -> String {
    use teams_core as core;
    let key = match text {
        core::IMAGE_PREVIEW => "sidebar.preview.image",
        core::GIF_PREVIEW => "sidebar.preview.gif",
        core::VIDEO_PREVIEW => "sidebar.preview.video",
        core::FILE_PREVIEW => "sidebar.preview.file",
        core::CARD_PREVIEW => "sidebar.preview.card",
        core::FORWARD_PREVIEW => "sidebar.preview.forward",
        core::AUDIO_PREVIEW => "sidebar.preview.audio",
        core::LOOP_PREVIEW => "sidebar.preview.loop",
        core::RECORDING_STARTED_PREVIEW => "sidebar.preview.recording_started",
        core::RECORDING_STOPPED_PREVIEW => "sidebar.preview.recording_stopped",
        core::RECORDING_READY_PREVIEW => "sidebar.preview.recording_ready",
        core::TRANSCRIPT_PREVIEW => "sidebar.preview.transcript",
        core::USER_ADDED_PREVIEW => "sidebar.preview.user_added",
        core::USER_JOINED_PREVIEW => "sidebar.preview.user_joined",
        core::BOT_ADDED_PREVIEW => "sidebar.preview.bot_added",
        core::MEETING_STARTED_PREVIEW => "state.call.title_meeting_started",
        core::MEETING_ENDED_PREVIEW => "state.call.title_meeting_ended",
        _ => return text.to_owned(),
    };
    tr(key)
}

pub fn preview_for(chat: &ChatRecord, me: Option<&Person>) -> Preview {
    if chat.request == Some(true) {
        return Preview::Event(tr("conversation.request.line"));
    }
    if chat.last_message_deleted {
        return Preview::Deleted;
    }
    let Some(text) = chat
        .last_message_preview
        .as_deref()
        .map(str::trim)
        .filter(|text| !text.is_empty())
    else {
        return Preview::Empty;
    };
    let sender_id = chat
        .last_message_sender_id
        .as_deref()
        .filter(|sender_id| !sender_id.is_empty());
    if sender_id.is_none() && is_event_preview(text) {
        return Preview::Event(localized_preview(text));
    }
    let from_me = match (sender_id, me) {
        (Some(sender), Some(me)) => sender == me.user_id,
        _ => false,
    };
    let prefix = if from_me {
        Some(tr("common.you"))
    } else if is_one_on_one(chat) {
        None
    } else {
        chat.last_message_sender_name
            .as_deref()
            .map(|name| format::first_name(name).to_owned())
            .filter(|name| !name.is_empty())
    };
    Preview::Text {
        prefix,
        text: localized_preview(text),
    }
}

pub fn avatar_for(chat: &ChatRecord, me: Option<&Person>) -> AvatarSpec {
    if is_meeting(chat) {
        return AvatarSpec::Meeting;
    }
    let face = |(user_id, name): (Option<String>, String)| Face { user_id, name };
    if let Some(bot) = one_on_one_bot(chat, me) {
        return AvatarSpec::Bot(face(bot));
    }
    if let Some(picture) = group_picture(chat) {
        return AvatarSpec::Single(picture);
    }
    let faces = face_members(chat, me);
    if faces.is_empty()
        && is_one_on_one(chat)
        && let Some(app_id) = unlisted_app(chat)
    {
        return AvatarSpec::Bot(Face {
            user_id: Some(app_id.to_owned()),
            name: chat_title(chat),
        });
    }
    if is_one_on_one(chat) || faces.len() < 2 {
        return AvatarSpec::Single(match faces.into_iter().next() {
            Some(first) => face(first),
            None => match me.filter(|_| is_notes_chat(&chat.id)) {
                Some(me) => Face {
                    user_id: Some(me.user_id.clone()),
                    name: me.display_name.clone(),
                },
                None => Face {
                    user_id: None,
                    name: chat_title(chat),
                },
            },
        });
    }
    let mut iterator = faces.into_iter();
    let (first, second) = (iterator.next(), iterator.next());
    match (first, second) {
        (Some(first), Some(second)) => AvatarSpec::Pair(face(first), face(second)),
        _ => AvatarSpec::Single(Face {
            user_id: None,
            name: chat_title(chat),
        }),
    }
}

/// The app of a chat whose member list names only the user.
fn unlisted_app(chat: &ChatRecord) -> Option<&str> {
    let listed = chat.bots.iter().find_map(|bot| bot.user_id.as_deref());
    listed.or_else(|| {
        (chat.last_message_sender_id.as_deref()).filter(|sender| store::is_bot_id(sender))
    })
}

/// A group chat with its own picture shows it, as Teams does; the chat's initials stand in until it loads.
pub fn group_picture(chat: &ChatRecord) -> Option<Face> {
    let url = chat
        .picture_url
        .as_deref()
        .filter(|_| chat.kind == GROUP_KIND)?;
    Some(Face {
        user_id: Some(chat_picture_key(url)),
        name: chat_title(chat),
    })
}

/// Returns the user ID whose presence should be shown on a 1:1 chat row.
pub fn chat_presence_user(chat: &ChatRecord, me: Option<&Person>) -> Option<String> {
    is_one_on_one(chat)
        .then(|| first_other_user_id(chat, me))
        .flatten()
        .filter(|user_id| !is_bot_id(user_id))
        .map(str::to_owned)
}

/// Returns whether a chat should be displayed as a group chat (not 1:1).
pub fn chat_is_group(chat: &ChatRecord) -> bool {
    !is_one_on_one(chat)
}

pub fn chat_item(chat: &ChatRecord, input: &SectionInput<'_>, folder_id: Option<&str>) -> ChatItem {
    let me = input.directory.me.as_ref();
    let unread = if chat.unread {
        unread_count(input.directory, chat)
            .filter(|count| *count > 0)
            .map_or(Unread::Dot, Unread::Count)
    } else {
        Unread::None
    };
    let presence_user = if chat.muted {
        None
    } else {
        chat_presence_user(chat, me)
    };
    let typing_names = input.typing.names(&chat.id);
    let preview = if typing_names.is_empty() {
        preview_for(chat, me)
    } else {
        Preview::Typing(preview_label(&typing_names, is_one_on_one(chat)))
    };
    ChatItem {
        id: chat.id.clone(),
        title: chat_title(chat),
        time_label: chat
            .preview_at
            .or(chat.last_message_at)
            .map(|time| {
                format::list_time_label(time, input.offset.at(input.now).date_naive(), input.offset)
            })
            .unwrap_or_default(),
        preview,
        unread,
        importance: if chat.unread {
            unread_importance_of(input.directory, chat)
        } else {
            MessageImportance::Normal
        },
        muted: chat.muted,
        is_group: chat.kind == GROUP_KIND,
        member_count: chat.members.len(),
        avatar: if chat.muted {
            AvatarSpec::Muted
        } else {
            avatar_for(chat, me)
        },
        presence_user,
        folder_id: folder_id.map(str::to_owned),
        team_id: None,
        reorderable: false,
    }
}

/// A channel kept in a chat folder: named like its row in the Teams list, with the team on the
/// second line, and unread under the same rules.
pub fn channel_item(team: &SidebarTeam, channel: &ChannelRecord, folder_id: &str) -> ChatItem {
    ChatItem {
        id: channel.id.clone(),
        title: channel.name.clone(),
        time_label: String::new(),
        preview: Preview::Text {
            prefix: None,
            text: team.team.name.clone(),
        },
        unread: if channel_shows_unread(team, channel) {
            Unread::Dot
        } else {
            Unread::None
        },
        importance: MessageImportance::Normal,
        // A personal mention still counts in a channel with notifications off, as in the Teams list.
        muted: team.channel_notifications(&channel.id).level == ChannelNotificationLevel::Off
            && team.channel_mentions(&channel.id).personal == 0,
        is_group: false,
        member_count: 0,
        avatar: AvatarSpec::Meeting,
        presence_user: None,
        folder_id: Some(folder_id.to_owned()),
        team_id: Some(team.team.id.clone()),
        reorderable: false,
    }
}

pub fn unread_chat_count(chats: &[ChatRecord]) -> u32 {
    chats
        .iter()
        .filter(|chat| chat.unread && !chat.muted)
        .count() as u32
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NameWeight {
    Regular,
    Semibold,
    Bold,
}

/// Teams channel list: `highlighted` is colorNeutralForeground1, otherwise colorNeutralForeground3.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct NameStyle {
    pub weight: NameWeight,
    pub highlighted: bool,
}

impl NameStyle {
    const PLAIN: NameStyle = NameStyle {
        weight: NameWeight::Regular,
        highlighted: false,
    };
}

pub fn channel_name_style(unread: bool, shown: bool, selected: bool) -> NameStyle {
    if !unread || !shown {
        return NameStyle::PLAIN;
    }
    NameStyle {
        weight: if selected {
            NameWeight::Regular
        } else {
            NameWeight::Bold
        },
        highlighted: true,
    }
}

/// Teams web chat list: an unread chat is bold in the main text color, a read one
/// regular and muted (#377). The open chat keeps the main color. Unlike a
/// channel, an unread chat stays bold while open; opening it marks it read.
pub fn chat_name_style(unread: bool, selected: bool) -> NameStyle {
    NameStyle {
        weight: if unread {
            NameWeight::Bold
        } else {
            NameWeight::Regular
        },
        highlighted: unread || selected,
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MentionBadge {
    Count(u32),
    Channel,
    Team,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ChannelKind {
    Threads,
    Posts,
}

pub fn channel_kind(team: &SidebarTeam, channel_id: &str) -> ChannelKind {
    if team.threaded_channel_ids.iter().any(|id| id == channel_id) {
        ChannelKind::Threads
    } else {
        ChannelKind::Posts
    }
}

/// Teams pulls a hidden channel into the list while it holds personal @mentions.
pub fn channel_shown(team: &SidebarTeam, channel_id: &str) -> bool {
    !team.hidden_channel_ids.iter().any(|id| id == channel_id)
        || team.channel_mentions(channel_id).personal > 0
}

/// Whether the channel has a row outside "Hidden teams" and the hidden channels of its team.
pub fn channel_listed(team: &SidebarTeam, channel_id: &str) -> bool {
    channel_hoisted(team, channel_id) || (!team.hidden && channel_shown(team, channel_id))
}

pub fn channel_hoisted(team: &SidebarTeam, channel_id: &str) -> bool {
    team.hidden_channel_ids.iter().any(|id| id == channel_id)
        && team.channel_mentions(channel_id).personal > 0
}

pub fn team_hoisted(team: &SidebarTeam) -> bool {
    team.hidden
        && team
            .channels
            .iter()
            .any(|channel| channel_hoisted(team, &channel.id))
}

pub fn channel_badge(team: &SidebarTeam, channel_id: &str) -> Option<MentionBadge> {
    let mentions = team.channel_mentions(channel_id);
    if mentions.personal > 0 {
        Some(MentionBadge::Count(mentions.personal))
    } else if mentions.channel > 0 {
        Some(MentionBadge::Channel)
    } else if mentions.team > 0 {
        Some(MentionBadge::Team)
    } else {
        None
    }
}

/// The collapsed team row sums personal mentions of every channel, the icons only of shown channels.
pub fn team_badge(team: &SidebarTeam, expanded: bool) -> Option<MentionBadge> {
    badge_without(team, expanded, &HashSet::new())
}

/// The badge of the team, without the personal mentions of the channels in `counted`.
fn badge_without(
    team: &SidebarTeam,
    expanded: bool,
    counted: &HashSet<&str>,
) -> Option<MentionBadge> {
    if expanded || team.mentions.is_empty() || !team_has_unread(team) {
        return None;
    }
    let mut personal = 0u32;
    let mut has_channel = false;
    let mut has_team = false;
    for channel in &team.channels {
        let Some(mentions) = team.mentions.get(&channel.id) else {
            continue;
        };
        if !counted.contains(channel.id.as_str()) {
            personal += mentions.personal;
        }
        if (!has_channel || !has_team) && channel_shown(team, &channel.id) {
            has_channel |= mentions.channel > 0;
            has_team |= mentions.team > 0;
        }
    }
    if personal > 0 {
        Some(MentionBadge::Count(personal))
    } else if has_channel {
        Some(MentionBadge::Channel)
    } else if has_team {
        Some(MentionBadge::Team)
    } else {
        None
    }
}

/// The teams whose rows stand in the open section. The others are behind "Hidden teams".
fn listed_teams(teams: &[SidebarTeam]) -> impl Iterator<Item = &SidebarTeam> {
    teams
        .iter()
        .filter(|team| !team.hidden || team_hoisted(team))
}

pub fn teams_have_unread(teams: &[SidebarTeam]) -> bool {
    listed_teams(teams).any(team_has_unread)
}

/// All listed teams together, for their closed section.
pub fn teams_badge(teams: &[SidebarTeam]) -> Option<MentionBadge> {
    let rank = |badge: &MentionBadge| match badge {
        MentionBadge::Team => 0,
        MentionBadge::Channel => 1,
        MentionBadge::Count(_) => 2,
    };
    // A shared channel is listed under several teams and counts once.
    let mut counted = HashSet::new();
    listed_teams(teams)
        .filter_map(|team| {
            let badge = badge_without(team, false, &counted);
            if matches!(badge, Some(MentionBadge::Count(_))) {
                counted.extend(team.channels.iter().map(|channel| channel.id.as_str()));
            }
            badge
        })
        .reduce(|sum, badge| match (sum, badge) {
            (MentionBadge::Count(sum), MentionBadge::Count(count)) => {
                MentionBadge::Count(sum + count)
            }
            (sum, badge) if rank(&badge) > rank(&sum) => badge,
            (sum, _) => sum,
        })
}

pub fn channel_shows_unread(team: &SidebarTeam, channel: &ChannelRecord) -> bool {
    channel.unread
        && (team.channel_notifications(&channel.id).level != ChannelNotificationLevel::Off
            || team.channel_mentions(&channel.id).personal > 0)
}

pub fn team_has_unread(team: &SidebarTeam) -> bool {
    team.channels
        .iter()
        .any(|channel| channel_shows_unread(team, channel) && channel_shown(team, &channel.id))
}

pub fn team_name_style(team: &SidebarTeam, expanded: bool) -> NameStyle {
    if expanded || !team_has_unread(team) {
        return NameStyle::PLAIN;
    }
    NameStyle {
        weight: NameWeight::Semibold,
        highlighted: true,
    }
}

pub fn channel_unread(sidebar: &Sidebar, channel_id: &str) -> bool {
    sidebar
        .teams
        .iter()
        .flat_map(|team| team.channels.iter())
        .any(|channel| channel.id == channel_id && channel.unread)
}

pub fn channel_kind_of(sidebar: &Sidebar, channel_id: &str) -> ChannelKind {
    sidebar
        .teams
        .iter()
        .find(|team| team.channels.iter().any(|channel| channel.id == channel_id))
        .map_or(ChannelKind::Posts, |team| channel_kind(team, channel_id))
}

pub fn any_unread_channel(sidebar: &Sidebar) -> bool {
    sidebar
        .teams
        .iter()
        .filter(|team| !team.hidden)
        .any(team_has_unread)
}

pub fn unread_channel_count(sidebar: &Sidebar) -> usize {
    let teams = sidebar.teams.iter().filter(|team| !team.hidden);
    let shown = |team: &SidebarTeam| {
        let unread = |channel: &&ChannelRecord| {
            channel_shows_unread(team, channel) && channel_shown(team, &channel.id)
        };
        team.channels.iter().filter(unread).count()
    };
    teams.map(shown).sum()
}

fn is_meeting(chat: &ChatRecord) -> bool {
    chat.kind.eq_ignore_ascii_case("meeting")
}

pub fn build_sections(input: &SectionInput<'_>) -> Vec<Section> {
    let by_id: HashMap<&str, &ChatRecord> = input
        .chats
        .iter()
        .map(|chat| (chat.id.as_str(), chat))
        .collect();
    let channels: HashMap<&str, (&SidebarTeam, &ChannelRecord)> = input
        .teams
        .iter()
        .flat_map(|team| {
            team.channels
                .iter()
                .map(move |channel| (channel.id.as_str(), (team, channel)))
        })
        .collect();
    let mut placed: HashSet<&str> = HashSet::new();
    let mut built: Vec<Option<Section>> = input
        .directory
        .folders
        .iter()
        .map(|folder| {
            let (kind, name) = match folder.kind {
                FolderKind::Favorites => (SectionKind::Favorites, favorites_name(&folder.name)),
                FolderKind::UserCreated => (SectionKind::Folder, folder.name.clone()),
                FolderKind::Recent | FolderKind::Meeting | FolderKind::Muted => return None,
            };
            // Teams keeps favorite channels in the same folders as chats.
            let mut items: Vec<(Option<DateTime<Utc>>, ChatItem)> = folder
                .conversation_ids
                .iter()
                .filter_map(|id| {
                    if let Some(chat) = by_id.get(id.as_str()).copied() {
                        return placed.insert(chat.id.as_str()).then(|| {
                            (
                                chat.last_message_at,
                                chat_item(chat, input, Some(&folder.id)),
                            )
                        });
                    }
                    let (team, channel) = channels.get(id.as_str()).copied()?;
                    placed.insert(channel.id.as_str()).then(|| {
                        (
                            channel.last_message_at,
                            channel_item(team, channel, &folder.id),
                        )
                    })
                })
                .collect();
            let custom = folder.sort == FolderSort::Custom;
            if !custom {
                // Newest first, as the store lists chats: no activity last, then by id.
                items.sort_by(|(a_at, a), (b_at, b)| b_at.cmp(a_at).then_with(|| a.id.cmp(&b.id)));
            }
            let items: Vec<ChatItem> = items
                .into_iter()
                .map(|(_, item)| ChatItem {
                    // Teams does not reorder a list of unread chats either.
                    reorderable: custom && !folder.unread_only,
                    ..item
                })
                .collect();
            Some(section(
                folder.id.clone(),
                name,
                (folder.kind == FolderKind::UserCreated)
                    .then(|| folder.emoji.clone())
                    .flatten(),
                kind,
                items,
                input,
            ))
        })
        .collect();
    let settings = &input.directory.section_settings;
    let mut muted = Vec::new();
    let mut meetings = Vec::new();
    let mut rest = Vec::new();
    for chat in input
        .chats
        .iter()
        .filter(|chat| !placed.contains(chat.id.as_str()))
    {
        let item = chat_item(chat, input, None);
        if chat.muted && settings.enabled(ChatSection::Muted) {
            muted.push(item);
        } else if is_meeting(chat) && settings.enabled(ChatSection::Meeting) {
            meetings.push(item);
        } else {
            rest.push(item);
        }
    }
    let folder_id = |kind: FolderKind, fallback: &str| {
        input
            .directory
            .folders
            .iter()
            .find(|folder| folder.kind == kind)
            .map_or_else(|| fallback.to_owned(), |folder| folder.id.clone())
    };
    let mut others = Some(section(
        folder_id(FolderKind::Recent, OTHERS_ID),
        tr("sidebar.other_chats"),
        None,
        SectionKind::Others,
        rest,
        input,
    ));
    let own_section = |folder, fallback, name, kind, items: Vec<ChatItem>| {
        (!items.is_empty()).then(|| {
            section(
                folder_id(folder, fallback),
                tr(name),
                None,
                kind,
                items,
                input,
            )
        })
    };
    let mut meetings = own_section(
        FolderKind::Meeting,
        MEETINGS_ID,
        "sidebar.pill.meetings",
        SectionKind::Meetings,
        meetings,
    );
    let mut muted = own_section(
        FolderKind::Muted,
        MUTED_ID,
        "sidebar.pill.muted",
        SectionKind::Muted,
        muted,
    );
    let mut sections = Vec::new();
    for (folder, section) in input.directory.folders.iter().zip(&mut built) {
        match folder.kind {
            FolderKind::Favorites | FolderKind::UserCreated => sections.extend(section.take()),
            FolderKind::Recent => sections.extend(others.take()),
            FolderKind::Meeting => sections.extend(meetings.take()),
            FolderKind::Muted => sections.extend(muted.take()),
        }
    }
    sections.extend(others);
    sections.extend(meetings);
    sections.extend(muted);
    sections
}

pub fn wants_older_chats(
    others_end: Option<f32>,
    viewport_bottom: f32,
    scroll_top: f32,
    last_trigger_top: Option<f32>,
    loading: bool,
) -> bool {
    !loading
        && others_end.is_some_and(|end| end <= viewport_bottom)
        && last_trigger_top != Some(scroll_top)
}

pub fn older_chats_trigger_resets(previous: (bool, bool), current: (bool, bool)) -> bool {
    let ((had_more, was_loading), (has_more, is_loading)) = (previous, current);
    (was_loading && !is_loading) || (!had_more && has_more)
}

pub fn visible_chat_ids(sections: &[Section]) -> Vec<&str> {
    sections
        .iter()
        .filter(|section| !section.collapsed)
        .flat_map(|section| section.items.iter().map(|item| item.id.as_str()))
        .collect()
}

pub fn next_chat_id(sections: &[Section], removed_id: &str) -> Option<String> {
    let visible = visible_chat_ids(sections);
    let position = visible.iter().position(|id| *id == removed_id)?;
    visible
        .get(position + 1)
        .or_else(|| {
            position
                .checked_sub(1)
                .and_then(|previous| visible.get(previous))
        })
        .map(|id| (*id).to_owned())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Step {
    Previous,
    Next,
}

pub fn step_id(ids: &[&str], current: Option<&str>, step: Step) -> Option<String> {
    let position = current.and_then(|current| ids.iter().position(|id| *id == current));
    let target = match (position, step) {
        (Some(position), Step::Next) => position + 1,
        (Some(position), Step::Previous) => position.checked_sub(1)?,
        (None, Step::Next) => 0,
        (None, Step::Previous) => ids.len().checked_sub(1)?,
    };
    ids.get(target).map(|id| (*id).to_owned())
}

/// Steps in `shown` from a row the filter just removed, by its place in the `unfiltered` order.
pub fn step_id_from_removed(
    shown: &[&str],
    unfiltered: &[&str],
    current: &str,
    step: Step,
) -> Option<String> {
    let position = unfiltered.iter().position(|id| *id == current)?;
    let is_shown = |id: &&&str| shown.contains(*id);
    let found = match step {
        Step::Next => unfiltered[position + 1..].iter().find(is_shown),
        Step::Previous => unfiltered[..position].iter().rev().find(is_shown),
    };
    found.map(|id| (*id).to_owned())
}

pub fn step_unread_id(sections: &[Section], current: Option<&str>, step: Step) -> Option<String> {
    let items: Vec<&ChatItem> = sections
        .iter()
        .filter(|section| !section.collapsed)
        .flat_map(|section| section.items.iter())
        .collect();
    let position = current.and_then(|current| items.iter().position(|item| item.id == current));
    let unread = |item: &&&ChatItem| item.unread.is_unread();
    let found = match (position, step) {
        (Some(position), Step::Next) => items[position + 1..].iter().find(unread),
        (Some(position), Step::Previous) => items[..position].iter().rev().find(unread),
        (None, Step::Next) => items.iter().find(unread),
        (None, Step::Previous) => items.iter().rev().find(unread),
    };
    found.map(|item| item.id.clone())
}

pub struct ChannelOrderInput<'a> {
    pub teams: &'a [SidebarTeam],
    pub pinned_ids: &'a [String],
    pub collapsed_teams: &'a HashSet<String>,
    pub revealed_channel_teams: &'a HashSet<String>,
    pub hidden_teams_open: bool,
    pub selected_channel: Option<&'a str>,
}

pub fn visible_channel_ids<'a>(input: &ChannelOrderInput<'a>) -> Vec<&'a str> {
    let mut ids: Vec<&str> = Vec::new();
    let mut push = |id: &'a str| {
        if !ids.contains(&id) {
            ids.push(id);
        }
    };
    for pinned_id in input.pinned_ids {
        let known = input
            .teams
            .iter()
            .flat_map(|entry| entry.channels.iter())
            .find(|channel| &channel.id == pinned_id);
        if let Some(channel) = known {
            push(&channel.id);
        }
    }
    let holds_selection = |entry: &SidebarTeam| {
        entry
            .channels
            .iter()
            .any(|channel| Some(channel.id.as_str()) == input.selected_channel)
    };
    let hidden_teams_shown = input.hidden_teams_open
        || input
            .teams
            .iter()
            .any(|entry| entry.hidden && holds_selection(entry));
    let main_teams = input
        .teams
        .iter()
        .filter(|entry| !entry.hidden || team_hoisted(entry))
        .map(|entry| (entry, entry.hidden));
    let hidden_teams = input
        .teams
        .iter()
        .filter(|entry| entry.hidden && hidden_teams_shown)
        .map(|entry| (entry, false));
    for (entry, hoisted_only) in main_teams.chain(hidden_teams) {
        if input.collapsed_teams.contains(&entry.team.id) {
            continue;
        }
        for channel_id in team_channel_ids(entry, hoisted_only, input) {
            push(channel_id);
        }
    }
    ids
}

fn team_channel_ids<'a>(
    entry: &'a SidebarTeam,
    hoisted_only: bool,
    input: &ChannelOrderInput<'_>,
) -> Vec<&'a str> {
    let is_selected = |channel: &ChannelRecord| Some(channel.id.as_str()) == input.selected_channel;
    let rows = team_channel_rows(
        entry,
        hoisted_only,
        input.revealed_channel_teams.contains(&entry.team.id),
        is_selected,
    );
    rows.shown
        .into_iter()
        .chain(rows.revealed)
        .map(|channel| channel.id.as_str())
        .collect()
}

pub struct TeamChannelRows<'a> {
    pub shown: Vec<&'a ChannelRecord>,
    pub hidden_count: usize,
    pub revealed: Vec<&'a ChannelRecord>,
}

/// `hoisted_only` is a hidden team pulled into the main list: it shows only its hoisted channels.
pub fn team_channel_rows<'a>(
    entry: &'a SidebarTeam,
    hoisted_only: bool,
    revealed: bool,
    is_selected: impl Fn(&ChannelRecord) -> bool,
) -> TeamChannelRows<'a> {
    if hoisted_only {
        let shown = entry
            .channels
            .iter()
            .filter(|channel| channel_hoisted(entry, &channel.id))
            .collect();
        return TeamChannelRows {
            shown,
            hidden_count: 0,
            revealed: Vec::new(),
        };
    }
    let mut shown = Vec::with_capacity(entry.channels.len());
    let mut hidden_count = 0usize;
    let mut revealed_rows = Vec::new();
    for channel in &entry.channels {
        if is_selected(channel) || channel_shown(entry, &channel.id) {
            shown.push(channel);
        } else {
            hidden_count += 1;
            if revealed {
                revealed_rows.push(channel);
            }
        }
    }
    TeamChannelRows {
        shown,
        hidden_count,
        revealed: revealed_rows,
    }
}

fn section(
    id: String,
    name: String,
    emoji: Option<String>,
    kind: SectionKind,
    mut items: Vec<ChatItem>,
    input: &SectionInput<'_>,
) -> Section {
    let collapsed = input.collapsed.contains(&id);
    let count = items.len();
    let unread_chats = items
        .iter()
        .filter(|item| item.unread.is_unread() && !item.muted)
        .count() as u32;
    let unread_only = kind != SectionKind::Muted
        && input
            .directory
            .folders
            .iter()
            .any(|folder| folder.id == id && folder.unread_only);
    let shown = if unread_only {
        let listed =
            |item: &ChatItem| item.unread.is_unread() || input.kept_when_read.contains(&item.id);
        items.sort_by_key(|item| !listed(item));
        items.iter().filter(|item| listed(item)).count()
    } else if matches!(kind, SectionKind::Meetings | SectionKind::Muted) {
        SECTION_PAGE_SIZE
    } else {
        count
    };
    let list_expanded = count > shown && input.expanded_lists.contains(&id);
    let hidden_count = if list_expanded {
        0
    } else {
        count.saturating_sub(shown)
    };
    items.truncate(count - hidden_count);
    for item in items.iter_mut().filter(|item| item.muted) {
        if item.unread.is_unread() {
            item.unread = Unread::Silent;
        }
    }
    Section {
        collapsed,
        count,
        unread_chats,
        hidden_count,
        list_expanded,
        unread_only,
        show_empty_hint: count == 0
            && !collapsed
            && matches!(kind, SectionKind::Favorites | SectionKind::Folder),
        id,
        name,
        emoji,
        kind,
        items,
    }
}

const GENERAL_CHANNEL: &str = "General";

/// Teams shows the standard channel in the language of the account until somebody renames it.
/// No other channel can have this name.
pub fn shown_channel_name(name: &str) -> String {
    match name {
        GENERAL_CHANNEL | "" => tr("sidebar.general_channel"),
        name => name.to_owned(),
    }
}

pub(crate) fn name_general_channels(sidebar: &mut store::Sidebar) {
    for channel in sidebar.teams.iter_mut().flat_map(|team| &mut team.channels) {
        channel.name = shown_channel_name(&channel.name);
    }
}

pub fn unread_conversation_ids(sidebar: &store::Sidebar) -> HashSet<&str> {
    let chats = sidebar.chats.iter().filter(|chat| chat.unread);
    let channels = sidebar
        .teams
        .iter()
        .flat_map(|team| team.channels.iter())
        .filter(|channel| channel.unread);
    chats
        .map(|chat| chat.id.as_str())
        .chain(channels.map(|channel| channel.id.as_str()))
        .collect()
}

#[cfg(test)]
mod tests {
    use chrono::TimeZone;
    use store::MemberRecord;

    use super::*;
    use crate::data::FolderInfo;

    fn me() -> Person {
        Person {
            user_id: "me".into(),
            display_name: "Me Myself".into(),
        }
    }

    fn chat(id: &str, kind: &str, unread: bool) -> ChatRecord {
        ChatRecord {
            id: id.into(),
            kind: kind.into(),
            title: id.to_uppercase(),
            unread,
            last_message_at: Some(Utc.with_ymd_and_hms(2026, 10, 7, 9, 30, 0).unwrap()),
            members: vec![
                MemberRecord {
                    user_id: Some("me".into()),
                    display_name: "Me Myself".into(),
                },
                MemberRecord {
                    user_id: Some("ada".into()),
                    display_name: "Ada Example".into(),
                },
                MemberRecord {
                    user_id: Some("bob".into()),
                    display_name: "Bob Sample".into(),
                },
            ],
            ..Default::default()
        }
    }

    fn folder(id: &str, kind: FolderKind, ids: &[&str]) -> FolderInfo {
        FolderInfo {
            id: id.into(),
            name: format!("name-{id}"),
            kind,
            expanded: None,
            sort: FolderSort::Custom,
            unread_only: false,
            conversation_ids: ids.iter().map(|id| (*id).to_owned()).collect(),
            emoji: None,
        }
    }

    fn muted_chat(id: &str) -> ChatRecord {
        ChatRecord {
            muted: true,
            ..chat(id, "group", false)
        }
    }

    fn meeting_chat(id: &str) -> ChatRecord {
        chat(id, "meeting", false)
    }

    fn sectioned_directory(muted: bool, folders: Vec<FolderInfo>) -> Directory {
        let mut directory = Directory {
            folders,
            ..Default::default()
        };
        directory.section_settings.set(ChatSection::Muted, muted);
        directory
    }

    fn section_ids(sections: &[Section]) -> Vec<&str> {
        sections.iter().map(|section| section.id.as_str()).collect()
    }

    fn item_ids(section: &Section) -> Vec<&str> {
        section.items.iter().map(|item| item.id.as_str()).collect()
    }

    fn input<'a>(
        chats: &'a [ChatRecord],
        directory: &'a Directory,
        collapsed: &'a HashSet<String>,
    ) -> SectionInput<'a> {
        typing_input(chats, directory, collapsed, &NO_TYPING)
    }

    static NO_EXPANDED: std::sync::LazyLock<HashSet<String>> =
        std::sync::LazyLock::new(HashSet::new);

    static NO_TYPING: std::sync::LazyLock<TypingState> =
        std::sync::LazyLock::new(TypingState::default);

    fn typing_input<'a>(
        chats: &'a [ChatRecord],
        directory: &'a Directory,
        collapsed: &'a HashSet<String>,
        typing: &'a TypingState,
    ) -> SectionInput<'a> {
        SectionInput {
            chats,
            teams: &[],
            directory,
            collapsed,
            expanded_lists: &NO_EXPANDED,
            kept_when_read: &NO_EXPANDED,
            typing,
            now: Utc.with_ymd_and_hms(2026, 10, 7, 12, 0, 0).unwrap(),
            offset: chrono::FixedOffset::east_opt(0).unwrap().into(),
        }
    }

    #[test]
    fn only_the_standard_channel_is_named_in_the_language_of_the_app() {
        let _guard = app_base::ui_locale::locale_test_lock();
        app_base::ui_locale::apply_locale("de");
        assert_eq!(shown_channel_name("General"), "Allgemein");
        assert_eq!(shown_channel_name("Incidents"), "Incidents");
        app_base::ui_locale::apply_locale("en");
        assert_eq!(shown_channel_name("General"), "General");
    }

    #[test]
    fn user_created_sections_keep_their_icon_and_system_folders_ignore_one() {
        let directory = sectioned_directory(
            false,
            vec![
                FolderInfo {
                    id: "fav".into(),
                    name: "Favorites".into(),
                    kind: FolderKind::Favorites,
                    expanded: None,
                    sort: FolderSort::Custom,
                    unread_only: false,
                    conversation_ids: Vec::new(),
                    emoji: Some("star".into()),
                },
                FolderInfo {
                    id: "work".into(),
                    name: "Work".into(),
                    kind: FolderKind::UserCreated,
                    expanded: None,
                    sort: FolderSort::Custom,
                    unread_only: false,
                    conversation_ids: Vec::new(),
                    emoji: Some("launch".into()),
                },
            ],
        );
        let collapsed = HashSet::new();
        let sections = build_sections(&input(&[], &directory, &collapsed));
        let fav = sections.iter().find(|section| section.id == "fav").unwrap();
        let work = sections
            .iter()
            .find(|section| section.id == "work")
            .unwrap();
        assert_eq!(fav.emoji, None);
        assert_eq!(work.emoji.as_deref(), Some("launch"));
    }

    #[test]
    fn next_chat_is_the_following_row_then_the_previous_one() {
        let chats = [
            chat("a", "group", false),
            chat("b", "group", false),
            chat("c", "group", false),
        ];
        let directory = Directory::default();
        let collapsed = HashSet::new();
        let sections = build_sections(&input(&chats, &directory, &collapsed));
        assert_eq!(next_chat_id(&sections, "a"), Some("b".to_owned()));
        assert_eq!(next_chat_id(&sections, "c"), Some("b".to_owned()));
        assert_eq!(next_chat_id(&sections, "zzz"), None);
        let single = [chat("a", "group", false)];
        let sections = build_sections(&input(&single, &directory, &collapsed));
        assert_eq!(next_chat_id(&sections, "a"), None);
    }

    #[test]
    fn a_row_the_filter_removed_still_gives_the_place_to_step_from() {
        let (shown, unfiltered) = (["a", "d"], ["a", "b", "c", "d"]);
        let step = |current, step| step_id_from_removed(&shown, &unfiltered, current, step);
        assert_eq!(step("b", Step::Next), Some("d".to_owned()));
        assert_eq!(step("c", Step::Previous), Some("a".to_owned()));
        assert_eq!(step("elsewhere", Step::Next), None);
    }

    #[test]
    fn stepping_follows_the_visible_order_without_wrapping() {
        let ids = ["a", "b", "c"];
        assert_eq!(step_id(&ids, Some("a"), Step::Next), Some("b".to_owned()));
        assert_eq!(
            step_id(&ids, Some("b"), Step::Previous),
            Some("a".to_owned())
        );
        assert_eq!(step_id(&ids, Some("c"), Step::Next), None);
        assert_eq!(step_id(&ids, Some("a"), Step::Previous), None);
        assert_eq!(step_id(&ids, None, Step::Next), Some("a".to_owned()));
        assert_eq!(
            step_id(&ids, Some("gone"), Step::Previous),
            Some("c".to_owned())
        );
        assert_eq!(step_id(&[], None, Step::Next), None);
    }

    #[test]
    fn unread_stepping_skips_read_chats_in_both_directions() {
        let directory = Directory::default();
        let collapsed = HashSet::new();
        let chats = [
            chat("a", "group", true),
            chat("b", "group", false),
            chat("c", "group", true),
            chat("d", "group", false),
        ];
        let sections = build_sections(&input(&chats, &directory, &collapsed));
        let unread: Vec<&str> = visible_chat_ids(&sections)
            .into_iter()
            .filter(|id| *id == "a" || *id == "c")
            .collect();
        let (first_unread, last_unread) = (unread[0], unread[1]);
        assert_eq!(
            step_unread_id(&sections, None, Step::Next).as_deref(),
            Some(first_unread)
        );
        assert_eq!(
            step_unread_id(&sections, Some(last_unread), Step::Next),
            None
        );
        assert_eq!(
            step_unread_id(&sections, Some(last_unread), Step::Previous).as_deref(),
            Some(first_unread)
        );
        assert_eq!(
            step_unread_id(&sections, None, Step::Previous).as_deref(),
            Some(last_unread)
        );
    }

    #[test]
    fn visible_chats_skip_collapsed_sections_and_see_more_rows() {
        let mut chats = vec![chat("fav", "group", false), chat("hid", "group", false)];
        chats.extend((0..7).map(|index| muted_chat(&format!("m{index}"))));
        chats.push(chat("other", "group", false));
        let directory = sectioned_directory(
            true,
            vec![
                folder("fav-folder", FolderKind::Favorites, &["fav"]),
                folder("work", FolderKind::UserCreated, &["hid"]),
                folder("recent", FolderKind::Recent, &[]),
                folder("muted-folder", FolderKind::Muted, &[]),
            ],
        );
        let mut collapsed = HashSet::new();
        let sections = build_sections(&input(&chats, &directory, &collapsed));
        assert_eq!(
            visible_chat_ids(&sections),
            vec!["fav", "hid", "other", "m0", "m1", "m2", "m3", "m4"]
        );
        collapsed.insert("work".to_owned());
        collapsed.insert("muted-folder".to_owned());
        let sections = build_sections(&input(&chats, &directory, &collapsed));
        assert_eq!(visible_chat_ids(&sections), vec!["fav", "other"]);
    }

    #[test]
    fn a_channel_is_threads_only_when_the_team_lists_it() {
        let mut entry = team("t", false, &["a", "b"], &[]);
        entry.threaded_channel_ids = vec!["a".to_owned()];
        assert_eq!(channel_kind(&entry, "a"), ChannelKind::Threads);
        assert_eq!(channel_kind(&entry, "b"), ChannelKind::Posts);
        assert_eq!(channel_kind(&entry, "unknown"), ChannelKind::Posts);
    }

    #[test]
    fn a_channel_is_found_in_whichever_team_holds_it() {
        let mut threads = team("t1", false, &["a"], &[]);
        threads.threaded_channel_ids = vec!["a".to_owned()];
        let sidebar = Sidebar {
            teams: vec![team("t2", false, &["b"], &[]), threads],
            ..Default::default()
        };
        assert_eq!(channel_kind_of(&sidebar, "a"), ChannelKind::Threads);
        assert_eq!(channel_kind_of(&sidebar, "b"), ChannelKind::Posts);
        assert_eq!(channel_kind_of(&sidebar, "unknown"), ChannelKind::Posts);
    }

    fn team(
        id: &str,
        hidden: bool,
        channel_ids: &[&str],
        hidden_channel_ids: &[&str],
    ) -> SidebarTeam {
        SidebarTeam {
            access: Default::default(),
            rights: Default::default(),
            team: store::TeamRecord {
                id: id.into(),
                name: id.into(),
            },
            channels: channel_ids
                .iter()
                .map(|channel_id| ChannelRecord {
                    id: (*channel_id).into(),
                    team_id: id.into(),
                    name: (*channel_id).into(),
                    membership_type: None,
                    last_message_at: None,
                    unread: false,
                })
                .collect(),
            hidden,
            hidden_channel_ids: hidden_channel_ids
                .iter()
                .map(|id| (*id).to_owned())
                .collect(),
            threaded_channel_ids: Vec::new(),
            notifications: HashMap::new(),
            mentions: Default::default(),
        }
    }

    /// Teams keeps a favorite channel in the Favorites folder next to the chats; the folder
    /// keeps its order, and a channel of a team the user left is dropped like a gone chat.
    #[test]
    fn a_channel_in_a_chat_folder_is_listed_in_its_place() {
        let chats = vec![chat("a", "oneOnOne", false), chat("b", "oneOnOne", false)];
        let teams = vec![with_unread(
            team("it", false, &["wordle", "general"], &[]),
            &["wordle"],
        )];
        let directory = sectioned_directory(
            false,
            vec![folder(
                "fav",
                FolderKind::Favorites,
                &["a", "wordle", "gone", "b"],
            )],
        );
        let collapsed = HashSet::new();
        let sections = build_sections(&SectionInput {
            teams: &teams,
            ..input(&chats, &directory, &collapsed)
        });
        assert_eq!(item_ids(&sections[0]), ["a", "wordle", "b"]);
        let channel = &sections[0].items[1];
        assert_eq!(channel.team_id.as_deref(), Some("it"));
        assert_eq!(channel.title, "wordle");
        assert_eq!(
            channel.preview,
            Preview::Text {
                prefix: None,
                text: "it".into()
            }
        );
        assert_eq!(channel.unread, Unread::Dot);
        assert_eq!(sections[0].unread_chats, 1);
        assert!(sections[0].items[0].team_id.is_none());
        assert!(
            sections
                .iter()
                .all(|section| section.kind == SectionKind::Favorites
                    || !item_ids(section).contains(&"wordle")),
            "the channel is not repeated under other chats"
        );
    }

    /// A favorite channel with notifications off stays quiet, unless it holds a personal mention.
    #[test]
    fn a_muted_favorite_channel_counts_only_with_a_personal_mention() {
        let muted = |personal: u32| {
            let mut entry = with_mentions(
                with_unread(team("it", false, &["wordle"], &[]), &["wordle"]),
                &[("wordle", personal, 0, 0)],
            );
            entry.notifications.insert(
                "wordle".to_owned(),
                store::ChannelNotifications {
                    level: ChannelNotificationLevel::Off,
                    include_replies: false,
                },
            );
            vec![entry]
        };
        let directory = sectioned_directory(
            false,
            vec![folder("fav", FolderKind::Favorites, &["wordle"])],
        );
        let collapsed = HashSet::new();
        for (personal, counted) in [(0, 0), (1, 1)] {
            let teams = muted(personal);
            let sections = build_sections(&SectionInput {
                teams: &teams,
                ..input(&[], &directory, &collapsed)
            });
            assert_eq!(
                sections[0].unread_chats, counted,
                "{personal} personal mentions"
            );
        }
    }

    fn with_unread(mut entry: SidebarTeam, unread_ids: &[&str]) -> SidebarTeam {
        for channel in &mut entry.channels {
            channel.unread = unread_ids.contains(&channel.id.as_str());
        }
        entry
    }

    #[test]
    fn unread_shown_channel_is_bold_and_highlighted() {
        let bold = NameStyle {
            weight: NameWeight::Bold,
            highlighted: true,
        };
        let plain = NameStyle {
            weight: NameWeight::Regular,
            highlighted: false,
        };
        assert_eq!(channel_name_style(true, true, false), bold);
        assert_eq!(channel_name_style(false, true, false), plain);
        assert_eq!(channel_name_style(true, false, false), plain);
        assert_eq!(
            channel_name_style(true, true, true),
            NameStyle {
                weight: NameWeight::Regular,
                highlighted: true,
            }
        );
    }

    #[test]
    fn read_chats_are_muted_and_unread_ones_bold() {
        let style = |weight, highlighted| NameStyle {
            weight,
            highlighted,
        };
        assert_eq!(chat_name_style(true, false), style(NameWeight::Bold, true));
        assert_eq!(
            chat_name_style(false, false),
            style(NameWeight::Regular, false)
        );
        assert_eq!(
            chat_name_style(false, true),
            style(NameWeight::Regular, true)
        );
        assert_eq!(chat_name_style(true, true), style(NameWeight::Bold, true));
    }

    #[test]
    fn collapsed_team_with_an_unread_shown_channel_is_semibold() {
        let entry = with_unread(team("t1", false, &["a", "b"], &["b"]), &["a"]);
        let semibold = NameStyle {
            weight: NameWeight::Semibold,
            highlighted: true,
        };
        assert_eq!(team_name_style(&entry, false), semibold);
        assert_eq!(team_name_style(&entry, true), NameStyle::PLAIN);
        let only_hidden = with_unread(team("t1", false, &["a", "b"], &["b"]), &["b"]);
        assert_eq!(team_name_style(&only_hidden, false), NameStyle::PLAIN);
    }

    #[test]
    fn muted_channel_shows_no_unread_unless_personally_mentioned() {
        let mut entry = with_unread(team("t1", false, &["a"], &[]), &["a"]);
        entry.notifications.insert(
            "a".into(),
            store::ChannelNotifications {
                level: ChannelNotificationLevel::Off,
                include_replies: false,
            },
        );
        assert!(!channel_shows_unread(&entry, &entry.channels[0]));
        assert_eq!(team_name_style(&entry, false), NameStyle::PLAIN);
        entry.mentions.insert(
            "a".into(),
            store::ChannelMentions {
                personal: 1,
                ..Default::default()
            },
        );
        assert!(channel_shows_unread(&entry, &entry.channels[0]));
    }

    #[test]
    fn rail_dot_counts_shown_channels_of_shown_teams_only() {
        let sidebar = |teams: Vec<SidebarTeam>| Sidebar {
            teams,
            ..Sidebar::default()
        };
        let hidden_channel = with_unread(team("t1", false, &["a", "b"], &["b"]), &["b"]);
        let hidden_team = with_unread(team("t2", true, &["c"], &[]), &["c"]);
        assert!(!any_unread_channel(&sidebar(vec![
            hidden_channel,
            hidden_team
        ])));
        let shown = with_unread(team("t1", false, &["a"], &[]), &["a"]);
        let both = sidebar(vec![shown]);
        assert!(any_unread_channel(&both));
        assert!(channel_unread(&both, "a"));
        assert!(!channel_unread(&both, "missing"));
    }

    #[test]
    fn visible_channels_list_pinned_first_then_open_teams() {
        let teams = [
            team("t1", false, &["a", "b", "c"], &["b"]),
            team("t2", false, &["d", "e"], &[]),
            team("t3", true, &["f"], &[]),
        ];
        let pinned = ["e".to_owned(), "missing".to_owned()];
        let order = |selected: Option<&str>,
                     hidden_teams_open: bool,
                     collapsed: &[&str],
                     revealed: &[&str]| {
            let to_set = |ids: &[&str]| {
                ids.iter()
                    .map(|id| (*id).to_owned())
                    .collect::<HashSet<_>>()
            };
            let (collapsed, revealed) = (to_set(collapsed), to_set(revealed));
            let input = ChannelOrderInput {
                teams: &teams,
                pinned_ids: &pinned,
                collapsed_teams: &collapsed,
                revealed_channel_teams: &revealed,
                hidden_teams_open,
                selected_channel: selected,
            };
            visible_channel_ids(&input)
                .into_iter()
                .map(str::to_owned)
                .collect::<Vec<_>>()
        };
        assert_eq!(order(None, false, &[], &[]), vec!["e", "a", "c", "d"]);
        assert_eq!(
            order(Some("b"), false, &[], &[]),
            vec!["e", "a", "b", "c", "d"]
        );
        assert_eq!(
            order(Some("f"), false, &[], &[]),
            vec!["e", "a", "c", "d", "f"]
        );
        assert_eq!(order(None, true, &[], &[]), vec!["e", "a", "c", "d", "f"]);
        assert_eq!(
            order(None, true, &["t2"], &["t1"]),
            vec!["e", "a", "c", "b", "f"]
        );
    }

    fn with_mentions(mut entry: SidebarTeam, mentions: &[(&str, u32, u32, u32)]) -> SidebarTeam {
        for (channel_id, personal, channel, team) in mentions {
            entry.mentions.insert(
                (*channel_id).to_owned(),
                store::ChannelMentions {
                    personal: *personal,
                    channel: *channel,
                    team: *team,
                },
            );
        }
        entry
    }

    #[test]
    fn channel_badges_prefer_the_count_then_channel_then_team() {
        let entry = with_mentions(
            team("t", false, &["a", "b", "c", "d"], &[]),
            &[("a", 2, 1, 1), ("b", 0, 3, 1), ("c", 0, 0, 1)],
        );
        assert_eq!(channel_badge(&entry, "a"), Some(MentionBadge::Count(2)));
        assert_eq!(channel_badge(&entry, "b"), Some(MentionBadge::Channel));
        assert_eq!(channel_badge(&entry, "c"), Some(MentionBadge::Team));
        assert_eq!(channel_badge(&entry, "d"), None);
    }

    #[test]
    fn the_collapsed_team_sums_counts_of_all_channels_and_icons_of_shown_ones() {
        let entry = with_unread(
            with_mentions(
                team("t", false, &["a", "b", "c"], &["b", "c"]),
                &[("a", 1, 0, 0), ("b", 2, 0, 0), ("c", 0, 1, 0)],
            ),
            &["a", "b", "c"],
        );
        assert_eq!(team_badge(&entry, false), Some(MentionBadge::Count(3)));
        assert_eq!(team_badge(&entry, true), None);
        let icons_only = with_unread(
            with_mentions(
                team("t", false, &["a", "c"], &["c"]),
                &[("a", 0, 0, 1), ("c", 0, 1, 0)],
            ),
            &["a", "c"],
        );
        assert_eq!(team_badge(&icons_only, false), Some(MentionBadge::Team));
        let read = with_mentions(team("t", false, &["a"], &[]), &[("a", 1, 0, 0)]);
        assert_eq!(team_badge(&read, false), None);
    }

    #[test]
    fn the_closed_section_sums_the_counts_of_the_listed_teams_and_prefers_them_to_icons() {
        let unread = |hidden: bool, personal: u32, channel: u32, whole_team: u32| {
            let entry = team("t", hidden, &["a"], &[]);
            let mentions = [("a", personal, channel, whole_team)];
            with_unread(with_mentions(entry, &mentions), &["a"])
        };
        assert_eq!(teams_badge(&[]), None);
        let plain = [unread(false, 0, 0, 0)];
        assert_eq!(teams_badge(&plain), None);
        assert!(teams_have_unread(&plain));
        let (count, channel, whole) = (
            unread(false, 2, 0, 0),
            unread(false, 0, 1, 0),
            unread(false, 0, 0, 1),
        );
        let icons = [whole.clone(), channel.clone(), whole.clone()];
        assert_eq!(teams_badge(&icons), Some(MentionBadge::Channel));
        let other = with_unread(
            with_mentions(team("u", false, &["b"], &[]), &[("b", 2, 0, 0)]),
            &["b"],
        );
        let all = [channel, count.clone(), whole, other];
        assert_eq!(teams_badge(&all), Some(MentionBadge::Count(4)));
        let shared = [count.clone(), count];
        assert_eq!(teams_badge(&shared), Some(MentionBadge::Count(2)));
        // The open section would not show where it comes from.
        let hidden = [unread(true, 0, 1, 0)];
        assert_eq!(teams_badge(&hidden), None);
        assert!(!teams_have_unread(&hidden));
    }

    #[test]
    fn a_hidden_channel_with_a_personal_mention_is_pulled_into_the_list() {
        let entry = with_unread(
            with_mentions(
                team("t", false, &["a", "b", "c"], &["b", "c"]),
                &[("b", 1, 0, 0), ("c", 0, 1, 0)],
            ),
            &["b", "c"],
        );
        assert!(channel_shown(&entry, "b"));
        assert!(!channel_shown(&entry, "c"));
        assert!(team_has_unread(&entry));
        let rows = team_channel_rows(&entry, false, false, |_| false);
        let shown: Vec<&str> = rows
            .shown
            .iter()
            .map(|channel| channel.id.as_str())
            .collect();
        assert_eq!(shown, ["a", "b"]);
        assert_eq!(rows.hidden_count, 1);
        assert!(rows.revealed.is_empty());
    }

    #[test]
    fn a_hidden_team_with_a_hoisted_channel_shows_only_that_channel_in_the_main_list() {
        let teams = [
            team("t1", false, &["a"], &[]),
            with_mentions(team("t2", true, &["b", "c"], &["c"]), &[("c", 1, 0, 0)]),
        ];
        assert!(team_hoisted(&teams[1]));
        assert!(!team_hoisted(&teams[0]));
        let rows = team_channel_rows(&teams[1], true, true, |_| true);
        let shown: Vec<&str> = rows
            .shown
            .iter()
            .map(|channel| channel.id.as_str())
            .collect();
        assert_eq!(shown, ["c"]);
        assert_eq!(rows.hidden_count, 0);
        let empty = HashSet::new();
        let input = ChannelOrderInput {
            teams: &teams,
            pinned_ids: &[],
            collapsed_teams: &empty,
            revealed_channel_teams: &empty,
            hidden_teams_open: false,
            selected_channel: None,
        };
        assert_eq!(visible_channel_ids(&input), ["a", "c"]);
        let open = ChannelOrderInput {
            hidden_teams_open: true,
            ..input
        };
        assert_eq!(visible_channel_ids(&open), ["a", "c", "b"]);
    }

    #[test]
    fn muted_chats_stay_out_of_unread_counts() {
        let mut quiet = chat("a", "group", true);
        quiet.muted = true;
        let chats = [quiet, chat("b", "group", true)];
        assert_eq!(unread_chat_count(&chats), 1);
        let directory = sectioned_directory(true, Vec::new());
        let collapsed = HashSet::new();
        let sections = build_sections(&input(&chats, &directory, &collapsed));
        assert_eq!(sections[0].unread_chats, 1);
        assert_eq!(sections[1].kind, SectionKind::Muted);
        assert!(sections[1].items[0].muted);
        assert!(sections[1].items[0].unread.is_unread());
    }

    #[test]
    fn preview_prefix_is_you_for_own_and_first_name_for_groups() {
        let mut group = chat("g", "group", false);
        group.last_message_preview = Some("Hello".into());
        group.last_message_sender_id = Some("ada".into());
        group.last_message_sender_name = Some("Ada Example".into());
        assert_eq!(
            preview_for(&group, Some(&me())),
            Preview::Text {
                prefix: Some("Ada".into()),
                text: "Hello".into()
            }
        );
        group.last_message_sender_id = Some("me".into());
        assert_eq!(
            preview_for(&group, Some(&me())),
            Preview::Text {
                prefix: Some("You".into()),
                text: "Hello".into()
            }
        );
        let mut direct = chat("d", "oneOnOne", false);
        direct.last_message_preview = Some("Hi".into());
        direct.last_message_sender_id = Some("ada".into());
        direct.last_message_sender_name = Some("Ada Example".into());
        assert_eq!(
            preview_for(&direct, Some(&me())),
            Preview::Text {
                prefix: None,
                text: "Hi".into()
            }
        );
    }

    #[test]
    fn deleted_and_blank_previews() {
        let mut deleted = chat("d", "group", false);
        deleted.last_message_deleted = true;
        deleted.last_message_preview = Some("secret".into());
        assert_eq!(preview_for(&deleted, None), Preview::Deleted);
        assert_eq!(
            preview_for(&chat("e", "group", false), None),
            Preview::Empty
        );
    }

    #[test]
    fn most_recent_sorts_a_section_by_activity_and_only_custom_takes_reorder_drops() {
        let chats = vec![
            chat("a", "group", false),
            chat("b", "group", true),
            chat("c", "group", false),
        ];
        let recent = FolderInfo {
            sort: FolderSort::MostRecent,
            ..folder("work", FolderKind::UserCreated, &["c", "a", "b"])
        };
        let directory = Directory {
            me: Some(me()),
            folders: vec![folder("fav", FolderKind::Favorites, &["c", "a"]), recent],
            ..Default::default()
        };
        let collapsed = HashSet::new();
        let sections = build_sections(&input(&chats, &directory, &collapsed));
        assert_eq!(item_ids(&sections[0]), vec!["c", "a"]);
        assert!(sections[0].items.iter().all(|item| item.reorderable));
        assert_eq!(item_ids(&sections[1]), vec!["b"]);
        assert!(!sections[1].items[0].reorderable);
        assert_eq!(sections[1].items[0].folder_id.as_deref(), Some("work"));

        // Newest first across chats and favorite channels, a chat without activity last.
        let at = |hour| Some(Utc.with_ymd_and_hms(2026, 10, 7, hour, 0, 0).unwrap());
        let chats = vec![
            ChatRecord {
                last_message_at: at(10),
                ..chat("a", "group", false)
            },
            ChatRecord {
                last_message_at: at(12),
                ..chat("b", "group", true)
            },
            ChatRecord {
                last_message_at: None,
                ..chat("c", "group", false)
            },
        ];
        let mut teams = vec![team("it", false, &["wordle"], &[])];
        teams[0].channels[0].last_message_at = at(11);
        let directory = Directory {
            folders: vec![FolderInfo {
                sort: FolderSort::MostRecent,
                ..folder("work", FolderKind::UserCreated, &["c", "a", "wordle", "b"])
            }],
            ..directory
        };
        let sections = build_sections(&SectionInput {
            teams: &teams,
            ..input(&chats, &directory, &collapsed)
        });
        assert_eq!(item_ids(&sections[0]), vec!["b", "wordle", "a", "c"]);
    }

    #[test]
    fn a_section_with_only_unread_chats_keeps_the_read_ones_behind_see_read() {
        let chats: Vec<ChatRecord> = ["read", "news", "open", "mail"]
            .into_iter()
            .map(|id| ChatRecord {
                unread: matches!(id, "news" | "mail"),
                ..chat(id, "group", false)
            })
            .collect();
        let work = folder(
            "work",
            FolderKind::UserCreated,
            &["read", "news", "open", "mail"],
        );
        let directory = Directory {
            me: Some(me()),
            folders: vec![FolderInfo {
                unread_only: true,
                ..work
            }],
            ..Default::default()
        };
        let collapsed = HashSet::new();
        let kept_when_read = HashSet::from(["open".to_owned()]);
        let expanded = HashSet::from(["work".to_owned()]);
        let input = SectionInput {
            kept_when_read: &kept_when_read,
            ..input(&chats, &directory, &collapsed)
        };
        let section = &build_sections(&input)[0];
        assert_eq!(item_ids(section), ["news", "open", "mail"]);
        assert_eq!((section.hidden_count, section.list_expanded), (1, false));
        assert!(section.items.iter().all(|item| !item.reorderable));

        let section = &build_sections(&SectionInput {
            expanded_lists: &expanded,
            ..input
        })[0];
        assert_eq!(item_ids(section), ["news", "open", "mail", "read"]);
        assert_eq!((section.hidden_count, section.list_expanded), (0, true));
    }

    #[test]
    fn a_section_whose_chats_are_all_read_is_not_an_empty_section() {
        let chats = [chat("read", "group", false)];
        let mut favorites = folder("fav", FolderKind::Favorites, &["read"]);
        favorites.unread_only = true;
        let directory = Directory {
            me: Some(me()),
            folders: vec![favorites],
            ..Default::default()
        };
        let collapsed = HashSet::new();
        let section = &build_sections(&input(&chats, &directory, &collapsed))[0];
        assert!(section.items.is_empty() && !section.show_empty_hint);
        assert_eq!(section.hidden_count, 1);
    }

    #[test]
    fn sections_follow_folder_order_and_leave_the_rest_for_others() {
        let chats = vec![
            chat("a", "group", false),
            chat("b", "oneOnOne", true),
            chat("c", "group", false),
            chat("d", "group", false),
        ];
        let directory = Directory {
            me: Some(me()),
            folders: vec![
                folder("fav", FolderKind::Favorites, &["c"]),
                folder("work", FolderKind::UserCreated, &["b", "gone", "a"]),
                folder("todo", FolderKind::UserCreated, &[]),
            ],
            ..Default::default()
        };
        let collapsed = HashSet::new();
        let sections = build_sections(&input(&chats, &directory, &collapsed));
        let ids: Vec<&str> = sections.iter().map(|section| section.id.as_str()).collect();
        assert_eq!(ids, vec!["fav", "work", "todo", OTHERS_ID]);
        let work: Vec<&str> = sections[1]
            .items
            .iter()
            .map(|item| item.id.as_str())
            .collect();
        assert_eq!(work, vec!["b", "a"]);
        assert_eq!(sections[1].count, 2);
        assert_eq!(sections[2].count, 0);
        assert!(sections[2].show_empty_hint);
        let others: Vec<&str> = sections[3]
            .items
            .iter()
            .map(|item| item.id.as_str())
            .collect();
        assert_eq!(others, vec!["d"]);
        assert!(!sections[3].show_empty_hint);
    }

    #[test]
    fn collapsed_sections_keep_the_aggregated_unread() {
        let chats = vec![
            chat("a", "group", true),
            chat("b", "group", true),
            chat("c", "group", false),
        ];
        let directory = Directory {
            folders: vec![folder("work", FolderKind::UserCreated, &["a", "b", "c"])],
            ..Default::default()
        };
        let collapsed: HashSet<String> = ["work".to_owned()].into();
        let sections = build_sections(&input(&chats, &directory, &collapsed));
        assert!(sections[0].collapsed);
        assert_eq!(sections[0].unread_chats, 2);
        assert_eq!(sections[0].count, 3);
        assert!(!sections[0].show_empty_hint);
    }

    #[test]
    fn collapsed_empty_folder_hides_the_hint() {
        let directory = Directory {
            folders: vec![folder("todo", FolderKind::UserCreated, &[])],
            ..Default::default()
        };
        let collapsed: HashSet<String> = ["todo".to_owned()].into();
        let sections = build_sections(&input(&[], &directory, &collapsed));
        assert!(!sections[0].show_empty_hint);
    }

    #[test]
    fn favorites_without_a_server_name_say_angeheftet() {
        let mut favorites = folder("fav", FolderKind::Favorites, &[]);
        favorites.name = String::new();
        let directory = Directory {
            folders: vec![favorites],
            ..Default::default()
        };
        let sections = build_sections(&input(&[], &directory, &HashSet::new()));
        assert_eq!(sections[0].name, favorites_fallback_name());
    }

    #[test]
    fn the_importance_marker_shows_only_while_the_chat_is_unread() {
        let chats = vec![chat("a", "group", true), chat("b", "group", false)];
        let mut directory = Directory::default();
        directory
            .unread_importance
            .insert("a".into(), MessageImportance::Urgent);
        directory
            .unread_importance
            .insert("b".into(), MessageImportance::High);
        let collapsed = HashSet::new();
        let context = input(&chats, &directory, &collapsed);
        assert_eq!(
            chat_item(&chats[0], &context, None).importance,
            MessageImportance::Urgent
        );
        assert_eq!(
            chat_item(&chats[1], &context, None).importance,
            MessageImportance::Normal
        );
    }

    #[test]
    fn unread_is_a_count_when_known_else_a_dot() {
        let chats = vec![
            chat("a", "group", true),
            chat("b", "group", true),
            chat("c", "group", false),
        ];
        let mut directory = Directory::default();
        directory.unread_counts.insert("a".into(), 5);
        let collapsed = HashSet::new();
        let context = input(&chats, &directory, &collapsed);
        assert_eq!(
            chat_item(&chats[0], &context, None).unread,
            Unread::Count(5)
        );
        assert_eq!(chat_item(&chats[1], &context, None).unread, Unread::Dot);
        assert_eq!(chat_item(&chats[2], &context, None).unread, Unread::None);
        assert_eq!(unread_chat_count(&chats), 2);
    }

    #[test]
    fn one_on_one_has_presence_and_a_single_face_groups_have_a_pair() {
        let directory = Directory {
            me: Some(me()),
            ..Default::default()
        };
        let collapsed = HashSet::new();
        let chats = vec![chat("d", "oneOnOne", false), chat("g", "group", false)];
        let context = input(&chats, &directory, &collapsed);
        let direct = chat_item(&chats[0], &context, None);
        assert_eq!(direct.presence_user.as_deref(), Some("ada"));
        assert!(
            matches!(direct.avatar, AvatarSpec::Single(ref face) if face.name == "Ada Example")
        );
        let group = chat_item(&chats[1], &context, None);
        assert_eq!(group.presence_user, None);
        assert!(matches!(group.avatar, AvatarSpec::Pair(..)));
        assert_eq!(
            avatar_for(&meeting_chat("meeting-1"), None),
            AvatarSpec::Meeting
        );
    }

    #[test]
    fn a_group_with_its_own_picture_shows_it_instead_of_its_members() {
        let picture =
            "https://eu-prod.asyncgw.teams.microsoft.com/v1/objects/0-a/views/avatar_fullsize";
        let mut group = chat("g", "group", false);
        group.picture_url = Some(picture.into());
        assert_eq!(
            avatar_for(&group, Some(&me())),
            AvatarSpec::Single(Face {
                user_id: Some(chat_picture_key(picture)),
                name: "G".into(),
            })
        );
        let mut direct = chat("d", "oneOnOne", false);
        direct.picture_url = Some(picture.into());
        assert!(
            matches!(avatar_for(&direct, Some(&me())), AvatarSpec::Single(face) if face.name == "Ada Example")
        );
    }

    #[test]
    fn a_chat_without_a_known_other_side_does_not_show_my_face() {
        let mut alone = chat("a", "oneOnOne", false);
        alone.title = "Polly".into();
        alone.members.truncate(1);
        let named = |user_id: Option<&str>| Face {
            user_id: user_id.map(str::to_owned),
            name: "Polly".into(),
        };
        assert_eq!(
            avatar_for(&alone, Some(&me())),
            AvatarSpec::Single(named(None))
        );
        alone.last_message_sender_id = Some("28:polly".into());
        assert_eq!(
            avatar_for(&alone, Some(&me())),
            AvatarSpec::Bot(named(Some("28:polly")))
        );
    }

    #[test]
    fn the_notes_chat_shows_my_face_and_my_presence() {
        let directory = Directory {
            me: Some(me()),
            ..Default::default()
        };
        let collapsed = HashSet::new();
        let mut notes = chat(teams_core::NOTES_CHAT_ID, "oneOnOne", false);
        notes.title = "Me Myself (You)".into();
        notes
            .members
            .retain(|member| member.user_id.as_deref() == Some("me"));
        let chats = vec![notes];
        let context = input(&chats, &directory, &collapsed);
        let item = chat_item(&chats[0], &context, None);
        assert_eq!(item.title, "Me Myself (You)");
        assert_eq!(item.presence_user.as_deref(), Some("me"));
        assert!(
            matches!(item.avatar, AvatarSpec::Single(ref face) if face.user_id.as_deref() == Some("me"))
        );
    }

    #[test]
    fn a_one_on_one_with_a_bot_shows_the_bot_tile_and_no_presence() {
        let directory = Directory {
            me: Some(me()),
            ..Default::default()
        };
        let collapsed = HashSet::new();
        let mut echo = chat("echo", "oneOnOne", false);
        echo.title = "Echo".into();
        echo.members.truncate(1);
        echo.members.push(MemberRecord {
            user_id: Some("28:bot-echo".into()),
            display_name: "Echo".into(),
        });
        echo.last_message_preview = Some("Recording is ready".into());
        let chats = vec![echo];
        let context = input(&chats, &directory, &collapsed);
        let item = chat_item(&chats[0], &context, None);
        assert_eq!(item.title, "Echo");
        assert_eq!(item.presence_user, None);
        assert!(
            matches!(item.avatar, AvatarSpec::Bot(ref face) if face.user_id.as_deref() == Some("28:bot-echo"))
        );
        assert_eq!(item.preview, Preview::Event("Recording is ready".into()));
    }

    #[test]
    fn an_event_label_from_a_person_stays_plain_text() {
        let mut direct = chat("d", "oneOnOne", false);
        direct.last_message_preview = Some("Recording is ready".into());
        direct.last_message_sender_id = Some("ada".into());
        assert_eq!(
            preview_for(&direct, Some(&me())),
            Preview::Text {
                prefix: None,
                text: "Recording is ready".into()
            }
        );
    }

    #[test]
    fn typing_replaces_the_preview_even_in_muted_chats() {
        let mut direct = chat("d", "oneOnOne", false);
        direct.last_message_preview = Some("Earlier".into());
        direct.muted = true;
        let group = chat("g", "group", false);
        let chats = vec![direct, group];
        let directory = Directory::default();
        let collapsed = HashSet::new();
        let now = std::time::Instant::now();
        let mut typing = TypingState::default();
        typing.start("d", "ada", "Ada Example", now, Utc::now());
        typing.start("g", "ada", "Ada Example", now, Utc::now());
        let context = typing_input(&chats, &directory, &collapsed, &typing);
        assert_eq!(
            chat_item(&chats[0], &context, None).preview,
            Preview::Typing("typing...".into())
        );
        assert_eq!(
            chat_item(&chats[1], &context, None).preview,
            Preview::Typing("Ada is typing...".into())
        );
        typing.clear("d", "ada");
        let context = typing_input(&chats, &directory, &collapsed, &typing);
        assert_eq!(
            chat_item(&chats[0], &context, None).preview,
            Preview::Text {
                prefix: None,
                text: "Earlier".into()
            }
        );
    }

    #[test]
    fn time_label_uses_the_list_rules() {
        let chats = vec![chat("a", "group", false)];
        let directory = Directory::default();
        let collapsed = HashSet::new();
        let item = chat_item(&chats[0], &input(&chats, &directory, &collapsed), None);
        assert_eq!(item.time_label, "09:30");
    }

    #[test]
    fn muted_chats_leave_others_unless_pinned_or_in_a_custom_section_and_meeting_chats_stay() {
        let chats = vec![
            chat("plain", "group", false),
            muted_chat("quiet"),
            muted_chat("pinned-quiet"),
            meeting_chat("sync"),
            meeting_chat("custom-sync"),
            ChatRecord {
                muted: true,
                ..meeting_chat("quiet-sync")
            },
        ];
        let directory = sectioned_directory(
            true,
            vec![
                folder("fav", FolderKind::Favorites, &["pinned-quiet"]),
                folder("work", FolderKind::UserCreated, &["custom-sync"]),
            ],
        );
        let sections = build_sections(&input(&chats, &directory, &HashSet::new()));
        assert_eq!(
            section_ids(&sections),
            vec!["fav", "work", OTHERS_ID, MUTED_ID]
        );
        assert_eq!(item_ids(&sections[0]), vec!["pinned-quiet"]);
        assert_eq!(item_ids(&sections[1]), vec!["custom-sync"]);
        assert_eq!(item_ids(&sections[2]), vec!["plain", "sync"]);
        assert_eq!(item_ids(&sections[3]), vec!["quiet", "quiet-sync"]);
        assert_eq!(sections[3].kind, SectionKind::Muted);
        assert_eq!(sections[3].count, 2);
    }

    #[test]
    fn meeting_chats_have_a_section_when_the_user_turns_it_on() {
        let mut chats: Vec<ChatRecord> = (0..7)
            .map(|index| meeting_chat(&format!("m{index}")))
            .collect();
        chats[0].unread = true;
        chats.push(chat("plain", "group", false));
        chats.push(ChatRecord {
            muted: true,
            ..meeting_chat("quiet-sync")
        });
        chats.push(meeting_chat("custom-sync"));
        let folders = vec![folder("work", FolderKind::UserCreated, &["custom-sync"])];
        let mut directory = sectioned_directory(true, folders);
        let collapsed = HashSet::new();
        let ids = |directory: &Directory| {
            let sections = build_sections(&input(&chats, directory, &collapsed));
            let ids = sections.iter().map(|section| section.id.clone());
            (ids.collect::<Vec<_>>(), sections)
        };
        assert_eq!(ids(&directory).0, ["work", OTHERS_ID, MUTED_ID]);

        directory.section_settings.set(ChatSection::Meeting, true);
        let (found, sections) = ids(&directory);
        assert_eq!(found, ["work", OTHERS_ID, MEETINGS_ID, MUTED_ID]);
        assert_eq!(item_ids(&sections[1]), ["plain"]);
        let meetings = &sections[2];
        assert_eq!(meetings.name, tr("sidebar.pill.meetings"));
        assert_eq!(item_ids(meetings), ["m0", "m1", "m2", "m3", "m4"]);
        assert_eq!((meetings.count, meetings.hidden_count), (7, 2));
        assert_eq!(meetings.unread_chats, 1, "they count, unlike muted chats");
        assert_eq!(item_ids(&sections[3]), ["quiet-sync"]);

        // Teams tells where the section is.
        directory
            .folders
            .insert(0, folder("meeting-id", FolderKind::Meeting, &[]));
        assert_eq!(
            ids(&directory).0,
            ["meeting-id", "work", OTHERS_ID, MUTED_ID]
        );
    }

    #[test]
    fn turning_the_muted_section_off_puts_its_chats_back_in_others() {
        let chats = vec![muted_chat("quiet"), meeting_chat("sync")];
        let directory = sectioned_directory(false, Vec::new());
        let sections = build_sections(&input(&chats, &directory, &HashSet::new()));
        assert_eq!(section_ids(&sections), vec![OTHERS_ID]);
        assert_eq!(item_ids(&sections[0]), vec!["quiet", "sync"]);
    }

    #[test]
    fn muted_chats_stay_in_others_until_the_user_turns_the_section_on() {
        let chats = vec![muted_chat("quiet"), meeting_chat("sync")];
        let directory = Directory::default();
        let sections = build_sections(&input(&chats, &directory, &HashSet::new()));
        assert_eq!(section_ids(&sections), vec![OTHERS_ID]);
        assert_eq!(item_ids(&sections[0]), vec!["quiet", "sync"]);
        assert!(sections[0].items[0].muted);
        assert_eq!(sections[0].items[0].avatar, AvatarSpec::Muted);
        assert_eq!(sections[0].items[1].avatar, AvatarSpec::Meeting);
    }

    #[test]
    fn a_muted_chat_in_others_stays_bold_without_a_count() {
        let mut quiet = muted_chat("quiet");
        quiet.unread = true;
        let chats = vec![quiet];
        let mut directory = Directory::default();
        directory.unread_counts.insert("quiet".into(), 4);
        let sections = build_sections(&input(&chats, &directory, &HashSet::new()));
        assert_eq!(sections[0].kind, SectionKind::Others);
        assert_eq!(sections[0].items[0].unread, Unread::Silent);
        assert_eq!(sections[0].unread_chats, 0);
    }

    #[test]
    fn older_chats_load_only_when_the_end_of_other_chats_is_on_screen_once_per_scroll_position() {
        assert!(wants_older_chats(Some(900.), 1000., 0., None, false));
        assert!(!wants_older_chats(Some(1500.), 1000., 0., None, false));
        assert!(!wants_older_chats(None, 1000., 0., None, false));
        assert!(!wants_older_chats(Some(900.), 1000., 0., Some(0.), false));
        assert!(wants_older_chats(Some(900.), 1000., 120., Some(0.), false));
    }

    #[test]
    fn a_running_load_never_consumes_the_trigger() {
        assert!(!wants_older_chats(Some(900.), 1000., 0., None, true));
    }

    #[test]
    fn the_trigger_resets_when_a_load_ends_or_more_chats_appear_but_not_while_idle() {
        assert!(older_chats_trigger_resets((true, true), (true, false)));
        assert!(older_chats_trigger_resets((true, true), (false, false)));
        assert!(older_chats_trigger_resets((false, false), (true, false)));
        assert!(!older_chats_trigger_resets((true, false), (true, false)));
        assert!(!older_chats_trigger_resets((true, false), (true, true)));
        assert!(!older_chats_trigger_resets((false, false), (false, false)));
    }

    #[test]
    fn empty_system_sections_are_hidden() {
        let chats = vec![chat("a", "group", false)];
        let directory = sectioned_directory(true, Vec::new());
        let sections = build_sections(&input(&chats, &directory, &HashSet::new()));
        assert_eq!(section_ids(&sections), vec![OTHERS_ID]);
    }

    #[test]
    fn sections_follow_the_server_folder_order_with_system_folders() {
        let chats = vec![
            chat("a", "group", false),
            muted_chat("quiet"),
            meeting_chat("sync"),
        ];
        let directory = sectioned_directory(
            true,
            vec![
                folder("muted-id", FolderKind::Muted, &[]),
                folder("fav", FolderKind::Favorites, &[]),
                folder("recent-id", FolderKind::Recent, &[]),
                folder("meeting-id", FolderKind::Meeting, &[]),
            ],
        );
        let collapsed: HashSet<String> = ["muted-id".to_owned()].into();
        let sections = build_sections(&input(&chats, &directory, &collapsed));
        assert_eq!(section_ids(&sections), vec!["muted-id", "fav", "recent-id"]);
        assert!(sections[0].collapsed);
        assert_eq!(sections[0].name, tr("sidebar.pill.muted"));
        assert_eq!(item_ids(&sections[2]), vec!["a", "sync"]);
    }

    #[test]
    fn newest_five_show_then_see_more_expands_and_see_less_collapses() {
        let chats: Vec<ChatRecord> = (0..8)
            .map(|index| muted_chat(&format!("m{index}")))
            .collect();
        let directory = sectioned_directory(true, Vec::new());
        let collapsed = HashSet::new();
        let sections = build_sections(&input(&chats, &directory, &collapsed));
        let muted = &sections[1];
        assert_eq!(item_ids(muted), vec!["m0", "m1", "m2", "m3", "m4"]);
        assert_eq!(muted.count, 8);
        assert_eq!(muted.hidden_count, 3);
        assert!(!muted.list_expanded);

        let expanded: HashSet<String> = [MUTED_ID.to_owned()].into();
        let mut context = input(&chats, &directory, &collapsed);
        context.expanded_lists = &expanded;
        let sections = build_sections(&context);
        let muted = &sections[1];
        assert_eq!(muted.items.len(), 8);
        assert_eq!(muted.hidden_count, 0);
        assert!(muted.list_expanded);
    }

    #[test]
    fn five_chats_need_no_see_more_even_when_marked_expanded() {
        let chats: Vec<ChatRecord> = (0..5)
            .map(|index| muted_chat(&format!("m{index}")))
            .collect();
        let directory = sectioned_directory(true, Vec::new());
        let collapsed = HashSet::new();
        let expanded: HashSet<String> = [MUTED_ID.to_owned()].into();
        let mut context = input(&chats, &directory, &collapsed);
        context.expanded_lists = &expanded;
        let muted = &build_sections(&context)[1];
        assert_eq!(muted.hidden_count, 0);
        assert!(!muted.list_expanded);
    }

    #[test]
    fn muted_section_keeps_unread_bold_without_a_badge_or_a_count() {
        let mut quiet = muted_chat("quiet");
        quiet.unread = true;
        let chats = vec![
            quiet,
            ChatRecord {
                muted: true,
                ..meeting_chat("x")
            },
        ];
        let mut directory = sectioned_directory(true, Vec::new());
        directory.unread_counts.insert("quiet".into(), 4);
        let sections = build_sections(&input(&chats, &directory, &HashSet::new()));
        let muted = &sections[1];
        assert_eq!(muted.items[0].unread, Unread::Silent);
        assert!(muted.items[0].unread.is_unread());
        assert_eq!(muted.unread_chats, 0);
        assert_eq!(unread_chat_count(&chats), 0);
    }

    #[test]
    fn meeting_chats_keep_their_unread_count_in_others() {
        let mut sync = meeting_chat("sync");
        sync.unread = true;
        let chats = vec![sync];
        let mut directory = sectioned_directory(true, Vec::new());
        directory.unread_counts.insert("sync".into(), 3);
        let sections = build_sections(&input(&chats, &directory, &HashSet::new()));
        assert_eq!(sections[0].id, OTHERS_ID);
        assert_eq!(sections[0].items[0].unread, Unread::Count(3));
        assert_eq!(sections[0].unread_chats, 1);
    }
}
