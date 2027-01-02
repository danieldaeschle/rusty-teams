use std::collections::HashMap;
use std::sync::atomic::AtomicBool;

use chatsvc::ams::ClipUpload;
use chatsvc::cards::{PanelApp, TabApp};
use chatsvc::compose_copilot::{ComposeCopilot, ComposeRewrite};
use chatsvc::copilot::{Copilot, CopilotAsk};
use chatsvc::cross_posts::{CrossPost, CrossPosts, FailedChannels, NewCrossPost};
use chatsvc::live_share::{LiveShare, LiveSharePlace, LiveShareRequest};
use chatsvc::message_extensions::ExtensionAnswer;
use chatsvc::message_report::ReportReason;
use chatsvc::pins::{
    AppTabPage, TagChange, TagMember, TagOutcome, TagPolicy, TeamTagSettings, TeamTags,
};
use chatsvc::policy_case::{PolicyCase, PolicyDecision};
use chatsvc::sound_settings::{SoundSettings, SoundSettingsClient};
use chatsvc::substrate_search::{
    QueryRequest, QueryResults, SearchIdentity, SearchSession, SubstrateSearch, Suggestions,
};
use chatsvc::workplace::WorkplacePolicy;
use chatsvc::{
    ActivityFeed, ActivitySnapshot, AppBarClient, AppConsumptionHorizon, ChatNotificationMode,
    ChatNotificationWrite, ChatSettingChange, ChatSettingsClient, ChatSettingsDocument,
    DesktopNotifications, PersonalApp, PinnedApp, UserSettings, parse_app_consumption_horizon,
};
use chatsvc::{
    BotProfile, BotProfiles, CallLogEntry, CardActions, ChannelModerationSettings,
    ChannelSettingsSnapshot, ChatApp, ChatPinbar, ChatRequests, ConversationRef, ConversationState,
    Conversations, DraftList, EditChanges, ForcedAvailability, ForwardResult, Gif, Gifs,
    HistoryShare, InvokeRequest, InvokeResponse, Language, LanguageSettings,
    LanguageSettingsClient, LinkInfo, MemberHorizon, MessageEmotions, MessageLanguage,
    MessageLinks, MessageReminder, MessageWindow, Messages, MessagingPolicy, NewTab, PinnedMessage,
    Pins, PresenceLookup, PresenceService, PresenceStatus, Receipts, RecordingPolicy,
    ReminderChange, SafeLinksClient, SafeLinksPolicy, SavedMessage, ScheduledDraft,
    ScheduledDrafts, StatusNote, StorylinePolicy, ThreadActivity, ThreadMembers, TranslateRequest,
    Translation, TranslationTrigger, Translator, WindowDirection, WorkLocationKind, WorkflowPlace,
    WorkflowTemplates,
};
use chrono::{DateTime, Utc};
use graph::{
    Channel, Chat, CloudFile, DriveEntry, DriveFolder, DriveItemVersion, FolderDownloadOperation,
    Graph, IncomingChannel, LibraryFolderManifest, LinkAccess, Member, Message, MessageExtras,
    MessageTarget, OutgoingMention, Photo, Presence, QuickSite, Recipient, ShareLinkScope,
    ShareLinkType, ShareRole, SharedFile, Tag, Team, UploadDestination, UploadedFile, User,
};

use crate::error::{Error, Result};
use crate::library::FolderDownloadApiError;
use crate::native::{NativeCache, NativeChats};
use crate::profile::PersonProfile;
use crate::send_suggestion::SendSuggestionAnswer;
use chatsvc::NameAnswers;

pub const CHATSVC_CHAT_WRITES: bool = true;
const URGENT_ACK_EMOTION: &str = "acks";

#[derive(Debug, Clone)]
pub struct RemotePage {
    pub items: Vec<Message>,
    pub next_link: Option<String>,
    /// Older items exist behind a link this client does not follow (chat pages): the history
    /// goes on although `next_link` is `None`.
    pub older_unfollowed: bool,
    /// Every message that arrived at or after this is in this page or a newer one. Chat pages
    /// set it because the chat service lists by last change; `None` means the oldest item.
    pub oldest_at: Option<DateTime<Utc>>,
}

#[derive(Debug, Clone)]
pub struct DeltaPage {
    pub items: Vec<Message>,
    pub next_link: Option<String>,
    pub delta_link: Option<String>,
}

#[derive(Debug, Clone)]
pub struct ChatsPage {
    pub items: Vec<Chat>,
    pub next_link: Option<String>,
    /// What the first row is sorted by: nothing in the list changed later.
    pub sorted_from: Option<DateTime<Utc>>,
    /// Nothing on the pages after this one changed later. Only the chat service says so.
    pub sorted_down_to: Option<DateTime<Utc>>,
}

#[allow(async_fn_in_trait)]
pub trait Remote {
    async fn me(&self) -> Result<User>;
    async fn chats_page(&self, top: usize) -> Result<ChatsPage>;
    async fn chats_at(&self, next_link: &str) -> Result<ChatsPage>;
    async fn chat(&self, chat_id: &str) -> Result<Chat>;
    async fn chat_copy_blocked(&self, _chat_id: &str) -> Result<bool> {
        Ok(false)
    }
    async fn chat_members(&self, chat_id: &str) -> Result<Vec<Member>>;
    async fn channel_roster(&self, _channel_id: &str) -> Result<Vec<Member>> {
        Err(Error::Unsupported("channel roster"))
    }
    /// The names the directory knows, by user id.
    async fn user_names(&self, _user_ids: &[String]) -> HashMap<String, String> {
        HashMap::new()
    }
    async fn joined_teams(&self) -> Result<Vec<Team>>;
    async fn channels_for_teams(&self, team_ids: &[String]) -> Result<Vec<Result<Vec<Channel>>>>;
    /// As [`Self::joined_teams`], with the teams the user only has shared channels of.
    async fn associated_teams(&self) -> Result<Vec<Team>> {
        Ok(Vec::new())
    }
    /// Channels of other teams that are shared with each of the teams.
    async fn incoming_channels_for_teams(
        &self,
        team_ids: &[String],
    ) -> Result<Vec<Result<Vec<IncomingChannel>>>> {
        Ok(team_ids.iter().map(|_| Ok(Vec::new())).collect())
    }
    /// The newest page of a chat, or with `older_link` the page behind a `next_link` of it.
    async fn chat_messages(
        &self,
        chat_id: &str,
        older_link: Option<&str>,
        top: usize,
    ) -> Result<RemotePage>;
    async fn chat_message(&self, chat_id: &str, message_id: &str) -> Result<Message>;
    async fn channel_messages(
        &self,
        team_id: &str,
        channel_id: &str,
        top: usize,
    ) -> Result<RemotePage>;
    async fn channel_messages_at(&self, next_link: &str) -> Result<RemotePage>;
    async fn channel_message(
        &self,
        team_id: &str,
        channel_id: &str,
        message_id: &str,
    ) -> Result<Message>;
    async fn channel_reply(
        &self,
        team_id: &str,
        channel_id: &str,
        message_id: &str,
        reply_id: &str,
    ) -> Result<Message>;
    async fn channel_delta(
        &self,
        team_id: &str,
        channel_id: &str,
        modified_after: Option<DateTime<Utc>>,
    ) -> Result<DeltaPage>;
    async fn channel_delta_at(&self, link: &str) -> Result<DeltaPage>;
    async fn channel_replies(
        &self,
        team_id: &str,
        channel_id: &str,
        root_ids: &[String],
    ) -> Result<Vec<Result<Vec<Message>>>>;
    async fn send_channel_message(
        &self,
        team_id: &str,
        channel_id: &str,
        html: &str,
        subject: Option<&str>,
        mentions: &[OutgoingMention],
        extras: &MessageExtras,
    ) -> Result<Message>;
    async fn reply_to_channel_message(
        &self,
        team_id: &str,
        channel_id: &str,
        message_id: &str,
        html: &str,
        mentions: &[OutgoingMention],
        extras: &MessageExtras,
    ) -> Result<Message>;
    async fn post_chatsvc_message(
        &self,
        client_message_id: Option<&str>,
        conversation: &ConversationRef,
        html: &str,
        display_name: &str,
        properties: &serde_json::Value,
    ) -> Result<String>;
    async fn create_cross_post(&self, _post: &NewCrossPost<'_>) -> Result<CrossPost> {
        Err(Error::Unsupported("posting in several channels"))
    }
    async fn cross_post_channels(&self, _id: &str) -> Result<Vec<String>> {
        Err(Error::Unsupported("posting in several channels"))
    }
    async fn retry_cross_post(&self, _id: &str) -> Result<FailedChannels> {
        Err(Error::Unsupported("posting in several channels"))
    }
    /// Writes the post as it is now into all of its channels once more.
    async fn repeat_cross_post_edit(
        &self,
        _id: &str,
        _channel_id: &str,
        _message_id: &str,
    ) -> Result<FailedChannels> {
        Err(Error::Unsupported("posting in several channels"))
    }
    async fn delete_cross_post(&self, _id: &str) -> Result<FailedChannels> {
        Err(Error::Unsupported("posting in several channels"))
    }
    async fn delete_cross_post_in(
        &self,
        _id: &str,
        _channel_id: &str,
        _user_id: &str,
    ) -> Result<()> {
        Err(Error::Unsupported("posting in several channels"))
    }
    /// The id of the chat message that was posted with `client_message_id`.
    async fn find_posted(
        &self,
        conversation_id: &str,
        client_message_id: &str,
    ) -> Result<Option<String>>;
    /// Readable by the members of `conversation_id`; returns the object id and its full size url.
    async fn upload_ams_image(
        &self,
        conversation_id: &str,
        bytes: &[u8],
        filename: &str,
    ) -> Result<chatsvc::ams::AmsImage>;
    /// The recording of a voice message, for the members of `conversation_id`.
    async fn upload_ams_voice(
        &self,
        _conversation_id: &str,
        _bytes: &[u8],
        _filename: &str,
    ) -> Result<chatsvc::ams::AmsImage> {
        Err(Error::Unsupported("a voice message"))
    }
    /// A recorded video clip, for the members of `conversation_id`. Answers its `video` view.
    async fn upload_ams_clip(
        &self,
        _conversation_id: &str,
        _clip: &ClipUpload,
    ) -> Result<chatsvc::ams::AmsImage> {
        Err(Error::Unsupported("a video clip"))
    }
    async fn set_message_cards(
        &self,
        conversation: &ConversationRef,
        message_id: &str,
        cards: &str,
    ) -> Result<()>;
    async fn remove_chat_member(&self, chat_id: &str, user_id: &str) -> Result<()>;
    async fn add_chat_members(
        &self,
        chat_id: &str,
        user_ids: &[String],
        share: HistoryShare,
    ) -> Result<()>;
    async fn chat_states(&self) -> Result<Vec<ConversationState>>;

    /// The states of the conversations with the latest activity only.
    async fn recent_chat_states(&self) -> Result<Vec<ConversationState>> {
        self.chat_states().await
    }
    async fn clear_chat_history(&self, _chat_id: &str, _cleared_until_ms: i64) -> Result<()> {
        Err(Error::Unsupported("removing chat history"))
    }
    async fn set_chat_topic(&self, _chat_id: &str, _topic: &str) -> Result<()> {
        Err(Error::Unsupported("renaming a chat"))
    }
    /// Uploads a group chat's picture (a square JPEG) and sets it; answers the picture url.
    async fn set_chat_picture(&self, _chat_id: &str, _jpeg: &[u8]) -> Result<String> {
        Err(Error::Unsupported("changing a chat picture"))
    }
    /// Removes a group chat's picture, back to the default avatar.
    async fn remove_chat_picture(&self, _chat_id: &str) -> Result<()> {
        Err(Error::Unsupported("removing a chat picture"))
    }
    async fn set_chat_muted(&self, chat_id: &str, muted: bool) -> Result<()>;
    async fn set_read_horizon(&self, conversation_id: &str, horizon: &str) -> Result<()>;
    async fn set_read_bookmark(&self, _conversation_id: &str, _bookmark: &str) -> Result<()> {
        Err(Error::Unsupported("marking the notes chat as unread"))
    }
    async fn set_chat_hidden_at(&self, _chat_id: &str, _hidden_at_ms: Option<i64>) -> Result<()> {
        Err(Error::Unsupported("hiding the notes chat"))
    }
    async fn set_channel_notifications(
        &self,
        channel_id: &str,
        notifications: store::ChannelNotifications,
    ) -> Result<()>;
    async fn send_typing(&self, conversation: &ConversationRef) -> Result<()>;
    async fn set_reaction(&self, target: &MessageTarget, reaction_type: &str) -> Result<()>;
    async fn unset_reaction(&self, target: &MessageTarget, reaction_type: &str) -> Result<()>;
    /// `subject` replaces the post subject, an empty one removes it; `None` sends none.
    async fn edit_message(
        &self,
        target: &MessageTarget,
        html: &str,
        mentions: &[OutgoingMention],
        extras: &MessageExtras,
        subject: Option<&str>,
    ) -> Result<FailedChannels>;
    /// What the sender may do about a message that a rule stopped; `None` is nothing.
    async fn policy_case(&self, _target: &MessageTarget) -> Result<Option<PolicyCase>> {
        Err(Error::Unsupported("the rule of a message"))
    }
    async fn decide_policy(
        &self,
        _target: &MessageTarget,
        _case: &PolicyCase,
        _decision: &PolicyDecision,
    ) -> Result<()> {
        Err(Error::Unsupported("the rule of a message"))
    }
    /// Goes to the administrators of the organization, and to Microsoft.
    async fn report_message(
        &self,
        _target: &MessageTarget,
        _reason: ReportReason,
        _explanation: &str,
    ) -> Result<()> {
        Err(Error::Unsupported("reporting a message"))
    }
    async fn soft_delete_message(&self, user_id: &str, target: &MessageTarget) -> Result<()>;
    async fn undo_soft_delete_message(&self, user_id: &str, target: &MessageTarget) -> Result<()>;
    /// Open an existing chat or a local draft without creating a server thread.
    async fn create_one_on_one(&self, my_user_id: &str, user_id: &str) -> Result<Chat>;
    /// Provision a missing thread only when sending or resending a message.
    async fn ensure_one_on_one(&self, my_user_id: &str, user_id: &str) -> Result<Chat>;
    async fn create_group(
        &self,
        my_user_id: &str,
        user_ids: &[String],
        topic: Option<&str>,
    ) -> Result<Chat>;
    async fn search_people(&self, query: &str) -> Result<Vec<User>>;

    async fn team_tags(&self, _team_id: &str) -> Result<Vec<Tag>> {
        Err(Error::Unsupported("team tags"))
    }

    async fn team_tag_cards(&self, _thread: &str) -> Result<Vec<chatsvc::pins::TagCard>> {
        Err(Error::Unsupported("team tag cards"))
    }

    async fn tag_policy(&self) -> Result<TagPolicy> {
        Err(Error::Unsupported("managing tags"))
    }

    async fn tags_to_manage(&self, _thread: &str) -> Result<TeamTags> {
        Err(Error::Unsupported("managing tags"))
    }

    async fn change_tag_settings(
        &self,
        _thread: &str,
        _settings: &TeamTagSettings,
    ) -> Result<TeamTagSettings> {
        Err(Error::Unsupported("managing tags"))
    }

    async fn tag_members(&self, _thread: &str, _tag_id: &str) -> Result<Vec<TagMember>> {
        Err(Error::Unsupported("managing tags"))
    }

    async fn change_tag(&self, _thread: &str, _change: &TagChange) -> Result<TagOutcome> {
        Err(Error::Unsupported("managing tags"))
    }

    async fn channel_description(&self, _team_id: &str, _channel_id: &str) -> Result<String> {
        Err(Error::Unsupported("channel description"))
    }

    async fn channel_settings(&self, _channel_id: &str) -> Result<ChannelSettingsSnapshot> {
        Err(Error::Unsupported("channel settings"))
    }

    async fn update_channel_settings(
        &self,
        _channel_id: &str,
        _settings: &ChannelModerationSettings,
    ) -> Result<()> {
        Err(Error::Unsupported("updating channel settings"))
    }

    async fn channel_moderator_ids(
        &self,
        _channel_id: &str,
    ) -> Result<std::collections::HashSet<String>> {
        Err(Error::Unsupported("channel moderators"))
    }

    async fn set_standard_channel_moderators(
        &self,
        _channel_id: &str,
        _updates: &[chatsvc::ModeratorUpdate],
    ) -> Result<()> {
        Err(Error::Unsupported("updating channel moderators"))
    }

    async fn channel_files_folder(&self, _team_id: &str, _channel_id: &str) -> Result<DriveFolder> {
        Err(Error::Unsupported("a channel files folder"))
    }

    async fn channel_files_root(&self, _team_id: &str, _channel_id: &str) -> Result<DriveEntry> {
        Err(Error::Unsupported("a channel library"))
    }

    async fn channel_tab_web_url(
        &self,
        _team_id: &str,
        _channel_id: &str,
        _tab_id: &str,
    ) -> Result<Option<String>> {
        Err(Error::Unsupported("a channel tab link"))
    }

    async fn channel_member_count(&self, _team_id: &str, _channel_id: &str) -> Result<usize> {
        Err(Error::Unsupported("a channel member count"))
    }

    async fn team_visibility(&self, _team_id: &str) -> Result<Option<String>> {
        Err(Error::Unsupported("the visibility of a team"))
    }

    async fn people_profiles(&self, _user_ids: &[String]) -> Result<Vec<chatsvc::UserProfile>> {
        Err(Error::Unsupported("profiles of people"))
    }

    async fn channel_members(
        &self,
        _team_id: &str,
        _channel_id: &str,
    ) -> Result<Vec<graph::Member>> {
        Err(Error::Unsupported("a channel member list"))
    }

    async fn list_children(&self, _folder: &DriveFolder) -> Result<Vec<DriveEntry>> {
        Err(Error::Unsupported("a folder listing"))
    }

    async fn list_library_children(&self, folder: &DriveFolder) -> Result<Vec<DriveEntry>> {
        self.list_children(folder).await
    }

    async fn drive_entry_by_url(&self, _web_url: &str) -> Result<DriveEntry> {
        Err(Error::Unsupported("a folder by its address"))
    }

    async fn change_library_item(
        &self,
        _parent: &DriveFolder,
        _entry: &DriveEntry,
        _name: Option<&str>,
    ) -> Result<()> {
        Err(Error::Unsupported("changing a library item"))
    }

    async fn set_library_folder_color(
        &self,
        _parent: &DriveFolder,
        _entry: &DriveEntry,
        _color: u8,
    ) -> Result<()> {
        Err(Error::Unsupported("changing the color of a folder"))
    }

    async fn move_library_item(
        &self,
        _parent: &DriveFolder,
        _entry: &DriveEntry,
        _destination: &DriveFolder,
    ) -> Result<()> {
        Err(Error::Unsupported("moving a library item"))
    }

    async fn copy_library_item(
        &self,
        _entry: &DriveEntry,
        _destination: &DriveFolder,
    ) -> Result<()> {
        Err(Error::Unsupported("copying a library item"))
    }

    async fn delete_library_file_guarded(
        &self,
        _parent: &DriveFolder,
        _entry: &DriveEntry,
        _cancelled: &AtomicBool,
    ) -> Result<bool> {
        Err(Error::Unsupported("deleting library files"))
    }

    fn can_attempt_access_overview(&self) -> bool {
        false
    }
    fn access_overview_guard(&self) -> Option<session::SessionEpochGuard> {
        None
    }

    async fn library_access_overview(
        &self,
        _parent: &DriveFolder,
        _listed: &DriveEntry,
        _expected_key: (u64, u64),
        _cancelled: &AtomicBool,
    ) -> std::result::Result<session::LibraryAccessOverview, session::AccessOverviewError> {
        Err(session::AccessOverviewError::Unsupported)
    }

    #[allow(clippy::too_many_arguments)]
    async fn mutate_library_permission(
        &self,
        _parent: &DriveFolder,
        _listed: &DriveEntry,
        _expected_key: (u64, u64),
        _proof: session::PermissionMutationProof,
        _change: session::PermissionChange,
        _confirm_self: bool,
        _cancelled: &AtomicBool,
    ) -> session::PermissionMutationResult {
        session::PermissionMutationResult::Refused(session::PermissionMutationRefusal::Unsupported)
    }

    fn can_attempt_folder_download(&self) -> bool {
        false
    }

    async fn prepare_folder_download(
        &self,
        _parent: &DriveFolder,
        _listed: &DriveEntry,
        _cancelled: &AtomicBool,
    ) -> std::result::Result<Option<LibraryFolderManifest>, FolderDownloadApiError> {
        Err(FolderDownloadApiError::Unsupported)
    }

    fn folder_download_operation<'a>(
        &'a self,
        _manifest: &'a LibraryFolderManifest,
        _cancelled: &'a AtomicBool,
    ) -> std::result::Result<FolderDownloadOperation<'a>, FolderDownloadApiError> {
        Err(FolderDownloadApiError::Unsupported)
    }

    async fn create_folder(
        &self,
        _parent: &DriveFolder,
        _name: &str,
        _rename_on_conflict: bool,
    ) -> Result<DriveEntry> {
        Err(Error::Unsupported("creating a folder"))
    }

    async fn library_item_versions(&self, _entry: &DriveEntry) -> Result<Vec<DriveItemVersion>> {
        Err(Error::Unsupported("listing item versions"))
    }

    async fn library_item_version(
        &self,
        _drive_id: &str,
        _item_id: &str,
        _version_id: &str,
    ) -> Result<DriveItemVersion> {
        Err(Error::Unsupported("reading an item version"))
    }

    async fn restore_library_item_version(
        &self,
        _folder: &DriveFolder,
        _entry: &DriveEntry,
        _version_id: &str,
    ) -> Result<()> {
        Err(Error::Unsupported("restoring an item version"))
    }

    async fn create_library_sharing_link(
        &self,
        _entry: &DriveEntry,
        _link_type: ShareLinkType,
        _scope: ShareLinkScope,
    ) -> Result<String> {
        Err(Error::Unsupported("creating a sharing link"))
    }

    async fn find_folder_item(
        &self,
        _folder: &DriveFolder,
        _file_name: &str,
    ) -> Result<Option<DriveEntry>> {
        Err(Error::Unsupported("checking a library item"))
    }

    async fn upload_file(
        &self,
        _destination: &UploadDestination,
        _file_name: &str,
        _bytes: &[u8],
        _progress: &(dyn Fn(u8) + Send + Sync),
    ) -> Result<UploadedFile> {
        Err(Error::Unsupported("a file upload"))
    }

    async fn upload_library_file(
        &self,
        _folder: &DriveFolder,
        _file_name: &str,
        _bytes: &[u8],
        _rename_on_conflict: bool,
        _progress: &(dyn Fn(u8) + Send + Sync),
    ) -> Result<UploadedFile> {
        Err(Error::Unsupported("a library file upload"))
    }

    async fn replace_library_file(
        &self,
        _folder: &DriveFolder,
        _entry: &DriveEntry,
        _bytes: &[u8],
        _progress: &(dyn Fn(u8) + Send + Sync),
    ) -> Result<UploadedFile> {
        Err(Error::Unsupported("replacing a library file"))
    }

    async fn share_file(
        &self,
        _file: &UploadedFile,
        _recipients: &[Recipient],
        _role: ShareRole,
    ) -> Result<Option<String>> {
        Err(Error::Unsupported("sharing a file"))
    }

    async fn link_access(
        &self,
        _url: &str,
        _recipients: &[Recipient],
    ) -> Result<Option<LinkAccess>> {
        Ok(None)
    }

    async fn grant_link(
        &self,
        _url: &str,
        _recipients: &[Recipient],
        _role: ShareRole,
    ) -> Result<()> {
        Err(Error::Unsupported("sharing a link"))
    }

    async fn recent_files(&self, _top: usize) -> Result<Vec<CloudFile>> {
        Err(Error::Unsupported("recent files"))
    }

    async fn recent_files_with_owners(
        &self,
        _top: usize,
    ) -> Result<(Vec<CloudFile>, Vec<(String, String)>)> {
        Err(Error::Unsupported("recent files"))
    }

    async fn shared_with_me(&self) -> Result<Vec<DriveEntry>> {
        Err(Error::Unsupported("shared files"))
    }

    async fn quick_access_sites(&self) -> Result<Vec<QuickSite>> {
        Err(Error::Unsupported("sites"))
    }

    async fn drive_root(&self, _site_id: Option<&str>) -> Result<DriveFolder> {
        Err(Error::Unsupported("drive root"))
    }

    async fn my_site_host(&self) -> Result<String> {
        Err(Error::Unsupported("the address of the drive"))
    }

    async fn cloud_file_reference(&self, _file: &CloudFile) -> Result<UploadedFile> {
        Err(Error::Unsupported("cloud files"))
    }

    async fn delete_file(&self, _file: &store::DiscardedUpload) -> Result<()> {
        Err(Error::Unsupported("deleting a file"))
    }

    async fn resolve_share(&self, _open_url: &str) -> Result<SharedFile> {
        Err(Error::Unsupported("resolving a shared file"))
    }

    async fn shared_file_as_html(&self, _open_url: &str) -> Result<String> {
        Err(Error::Unsupported("reading a file as HTML"))
    }

    async fn resolve_drive_item(&self, _drive_id: &str, _item_id: &str) -> Result<SharedFile> {
        Err(Error::Unsupported("resolving a drive item"))
    }

    async fn download_range(
        &self,
        _download_url: &str,
        _start: u64,
        _end: Option<u64>,
    ) -> Result<Vec<u8>> {
        Err(Error::Unsupported("a file download"))
    }

    async fn hosted_content(&self, _url: &str) -> Result<Photo> {
        Err(Error::Unsupported("hosted content"))
    }

    async fn external_image(&self, _url: &str) -> Result<Photo> {
        Err(Error::Unsupported("external images"))
    }

    async fn user_photos(&self, _user_ids: &[String]) -> Result<Vec<Result<Option<Photo>>>> {
        Err(Error::Unsupported("profile photos"))
    }

    async fn team_photos(&self, _team_ids: &[String]) -> Result<Vec<Result<Option<Photo>>>> {
        Err(Error::Unsupported("team pictures"))
    }

    async fn presences(&self, _user_ids: &[String]) -> Result<Vec<Presence>> {
        Err(Error::Unsupported("presence"))
    }

    async fn person_profile(&self, _user_id: &str) -> Result<PersonProfile> {
        Err(Error::Unsupported("profile cards"))
    }

    async fn name_details(&self, _user_id: &str) -> Result<NameAnswers> {
        Err(Error::Unsupported("pronouns"))
    }

    async fn save_pronouns(&self, _my_id: &str, _pronouns: &str) -> Result<()> {
        Err(Error::Unsupported("pronouns"))
    }

    async fn save_recorded_name(&self, _recording: Option<&[u8]>) -> Result<()> {
        Err(Error::Unsupported("recorded names"))
    }

    async fn send_suggestion(
        &self,
        _chat_id: &str,
        _user_id: &str,
    ) -> Result<SendSuggestionAnswer> {
        Err(Error::Unsupported("suggested send times"))
    }

    async fn quiet_send_suggestion(&self, _chat_id: &str, _until: DateTime<Utc>) -> Result<()> {
        Err(Error::Unsupported("suggested send times"))
    }

    /// The text of the chat's `quickReplyAugmentation`.
    async fn suggested_replies(&self, _chat_id: &str) -> Result<Option<String>> {
        Err(Error::Unsupported("suggested replies"))
    }

    async fn bot_profiles(&self, _bot_ids: &[String]) -> Result<Vec<BotProfile>> {
        Err(Error::Unsupported("bot profiles"))
    }

    async fn subscribe_presence(
        &self,
        _endpoint_id: &str,
        _trouter_uri: &str,
        _user_ids: &[String],
        _purge: bool,
    ) -> Result<()> {
        Err(Error::Unsupported("presence subscriptions"))
    }

    async fn own_status(&self, _user_id: &str) -> Result<PresenceStatus> {
        Err(Error::Unsupported("own status"))
    }

    async fn set_availability(&self, _forced: Option<&ForcedAvailability>) -> Result<()> {
        Err(Error::Unsupported("setting availability"))
    }

    async fn set_status_note(&self, _note: Option<&StatusNote>) -> Result<()> {
        Err(Error::Unsupported("setting the status message"))
    }

    async fn set_work_location(
        &self,
        _location: Option<(WorkLocationKind, DateTime<Utc>)>,
    ) -> Result<()> {
        Err(Error::Unsupported("setting the work location"))
    }

    async fn consumption_horizons(&self, _conversation_id: &str) -> Result<Vec<MemberHorizon>> {
        Err(Error::Unsupported("read receipts"))
    }

    async fn forward_messages(
        &self,
        _source_conversation_id: &str,
        _target_conversation_id: &str,
        _message_ids: &[String],
        _comment_html: &str,
    ) -> Result<ForwardResult> {
        Err(Error::Unsupported("forwarding messages"))
    }

    async fn set_saved(
        &self,
        _conversation_id: &str,
        _root_id: &str,
        _message_id: &str,
        _saved: bool,
    ) -> Result<()> {
        Err(Error::Unsupported("saving messages"))
    }

    async fn list_saved(&self) -> Result<Vec<SavedMessage>> {
        Err(Error::Unsupported("saved messages"))
    }

    async fn write_message_reminder(
        &self,
        _conversation_id: &str,
        _root_id: &str,
        _message_id: &str,
        _change: ReminderChange,
    ) -> Result<()> {
        Err(Error::Unsupported("message reminders"))
    }

    async fn list_message_reminders(&self) -> Result<Vec<MessageReminder>> {
        Err(Error::Unsupported("message reminders"))
    }

    async fn set_post_followed(
        &self,
        _user_id: &str,
        _channel_id: &str,
        _root_id: &str,
        _followed: bool,
    ) -> Result<Option<String>> {
        Err(Error::Unsupported("following posts"))
    }

    /// The read marker of one thread of a channel (`rcmetadata` of its root).
    async fn set_thread_read(
        &self,
        _channel_id: &str,
        _root_id: &str,
        _mark: chatsvc::ThreadReadMark,
    ) -> Result<()> {
        Err(Error::Unsupported("marking a thread as read"))
    }

    /// `rclch`, the channel property that Teams web writes after a reply is sent.
    async fn set_reply_chain_horizon(&self, _channel_id: &str, _horizon: &str) -> Result<()> {
        Err(Error::Unsupported("the reply chain horizon of a channel"))
    }

    async fn list_call_logs(&self) -> Result<Vec<CallLogEntry>> {
        Err(Error::Unsupported("call history"))
    }

    async fn delete_call_log(&self, _message_ids: &[String]) -> Result<()> {
        Err(Error::Unsupported("deleting calls"))
    }

    async fn chat_message_window(
        &self,
        _chat_id: &str,
        _anchor_id: &str,
        _direction: WindowDirection,
        _page_size: usize,
    ) -> Result<MessageWindow> {
        Err(Error::Unsupported("message windows"))
    }

    async fn chat_thread_activities(&self, _chat_id: &str) -> Result<Vec<ThreadActivity>> {
        Ok(Vec::new())
    }

    async fn chat_messages_by_id(
        &self,
        _chat_id: &str,
        _message_ids: &[String],
    ) -> Result<Vec<Result<Message>>> {
        Err(Error::Unsupported("batched message reads"))
    }

    async fn chat_pinbar(&self, _chat_id: &str) -> Result<ChatPinbar> {
        Err(Error::Unsupported("pinned messages"))
    }

    async fn pin_message(&self, _chat_id: &str, _message_id: &str) -> Result<()> {
        Err(Error::Unsupported("pinning messages"))
    }

    async fn unpin_message(
        &self,
        _chat_id: &str,
        _message_id: &str,
        _parent_id: Option<&str>,
    ) -> Result<()> {
        Err(Error::Unsupported("pinning messages"))
    }

    async fn add_chat_tab(&self, _chat_id: &str, _tab: &NewTab) -> Result<()> {
        Err(Error::Unsupported("tabs"))
    }

    /// Gives back the ID of the new tab.
    async fn add_channel_tab(
        &self,
        _team_id: &str,
        _channel_id: &str,
        _tab: &NewTab,
    ) -> Result<Option<String>> {
        Err(Error::Unsupported("tabs"))
    }

    async fn rename_channel_tab(
        &self,
        _team_id: &str,
        _channel_id: &str,
        _tab_id: &str,
        _name: &str,
    ) -> Result<()> {
        Err(Error::Unsupported("tabs"))
    }

    async fn remove_channel_tab(
        &self,
        _team_id: &str,
        _channel_id: &str,
        _tab_id: &str,
    ) -> Result<()> {
        Err(Error::Unsupported("tabs"))
    }

    async fn rename_chat_tab(&self, _chat_id: &str, _tab_id: &str, _name: &str) -> Result<()> {
        Err(Error::Unsupported("tabs"))
    }

    async fn remove_chat_tab(&self, _chat_id: &str, _tab_id: &str) -> Result<()> {
        Err(Error::Unsupported("tabs"))
    }

    async fn channel_pinned_posts(
        &self,
        _team_thread_id: &str,
        _channel_id: &str,
    ) -> Result<Vec<PinnedMessage>> {
        Err(Error::Unsupported("pinned channel posts"))
    }

    async fn set_post_pinned(
        &self,
        _team_thread_id: &str,
        _channel_id: &str,
        _post_id: &str,
        _pinned: bool,
    ) -> Result<()> {
        Err(Error::Unsupported("pinning channel posts"))
    }

    async fn activity_feed(&self) -> Result<ActivitySnapshot> {
        Err(Error::Unsupported("the activity feed"))
    }

    async fn mark_activity_read(&self, _message_id: &str) -> Result<()> {
        Err(Error::Unsupported("marking activity as read"))
    }

    async fn mark_activity_unread(&self, _message_id: &str) -> Result<()> {
        Err(Error::Unsupported("marking activity as unread"))
    }

    async fn remove_activity(&self, _message_id: &str) -> Result<()> {
        Err(Error::Unsupported("removing activity"))
    }

    async fn mark_all_activity_read(&self, _now_ms: i64) -> Result<()> {
        Err(Error::Unsupported("marking all activity as read"))
    }

    async fn app_consumption_horizon(&self) -> Result<AppConsumptionHorizon> {
        Ok(AppConsumptionHorizon::default())
    }

    async fn mark_all_channels_read(&self, _now_ms: i64) -> Result<AppConsumptionHorizon> {
        Err(Error::Unsupported("marking all channels as read"))
    }

    async fn chat_apps(&self, _chat_id: &str) -> Result<Vec<ChatApp>> {
        Err(Error::Unsupported("chat apps"))
    }

    /// The chat's apps with a page for the side panel of its meeting.
    async fn panel_apps(&self, _chat_id: &str) -> Result<Vec<PanelApp>> {
        Err(Error::Unsupported("meeting apps"))
    }

    /// Every app of the organization that can be added for the side panel of a meeting.
    async fn meeting_catalog(&self) -> Result<Vec<TabApp>> {
        Err(Error::Unsupported("the apps for meetings"))
    }

    async fn tab_apps(&self, _chat_id: &str) -> Result<Vec<TabApp>> {
        Err(Error::Unsupported("apps for a tab"))
    }

    async fn add_app(&self, _chat_id: &str, _definition: &serde_json::Value) -> Result<()> {
        Err(Error::Unsupported("adding an app"))
    }

    async fn installed_apps(&self, _chat_id: &str) -> Result<Vec<ChatApp>> {
        Err(Error::Unsupported("apps of a chat"))
    }

    /// Whether the chat gave the app this permission.
    async fn app_has_permission(&self, _chat_id: &str, _app_id: &str, _name: &str) -> Result<bool> {
        Err(Error::Unsupported("permissions of an app"))
    }

    async fn live_share(
        &self,
        _place: &LiveSharePlace,
        _request: &LiveShareRequest,
    ) -> Result<serde_json::Value> {
        Err(Error::Unsupported("Live Share"))
    }

    async fn remove_app(&self, _chat_id: &str, _app_id: &str) -> Result<()> {
        Err(Error::Unsupported("removing an app"))
    }

    async fn app_tabs(&self, _chat_id: &str) -> Result<Vec<AppTabPage>> {
        Err(Error::Unsupported("tabs of apps"))
    }

    async fn remove_chat_agent(&self, _chat_id: &str, _bot_id: &str) -> Result<()> {
        Err(Error::Unsupported("removing an agent"))
    }

    async fn team_apps(&self, _team_thread_id: &str) -> Result<Vec<ChatApp>> {
        Err(Error::Unsupported("team apps"))
    }

    async fn user_apps(&self) -> Result<Vec<ChatApp>> {
        Err(Error::Unsupported("user apps"))
    }

    async fn workflow_templates(&self, _place: &WorkflowPlace) -> Result<WorkflowTemplates> {
        Err(Error::Unsupported("workflow templates"))
    }

    async fn invoke_card(&self, _invoke: InvokeRequest) -> Result<InvokeResponse> {
        Err(Error::Unsupported("card actions"))
    }

    async fn ask_extension(&self, _invoke: InvokeRequest) -> Result<ExtensionAnswer> {
        Err(Error::Unsupported("app commands"))
    }

    async fn message_links(
        &self,
        _conversation: &ConversationRef,
        _page_size: usize,
    ) -> Result<Vec<MessageLinks>> {
        Err(Error::Unsupported("link previews"))
    }

    async fn message_emotions(
        &self,
        _conversation: &ConversationRef,
        _newest_message_id: &str,
        _page_size: usize,
    ) -> Result<Vec<MessageEmotions>> {
        Err(Error::Unsupported("chat service reactions"))
    }

    /// The feed of a Threads channel as the Teams web client reads it: the ids of the replies that
    /// were also sent to the channel (Graph does not tell) and the follow and read state of each
    /// thread on the page.
    async fn channel_feed(
        &self,
        _team_thread_id: &str,
        _channel_id: &str,
    ) -> Result<chatsvc::ChannelFeed> {
        Err(Error::Unsupported("the channel feed"))
    }

    /// The follow and read state of the threads or posts of a channel that changed at or after
    /// `since_ms` (`0`: all of them), as the Teams web client reads it.
    async fn rc_list(&self, _channel_id: &str, _since_ms: i64) -> Result<chatsvc::RcList> {
        Err(Error::Unsupported("the reply chain metadata list"))
    }

    async fn set_message_links(&self, _target: &MessageTarget, _links_json: &str) -> Result<()> {
        Err(Error::Unsupported("link previews"))
    }

    async fn link_info(&self, _url: &str) -> Result<LinkInfo> {
        Err(Error::Unsupported("link previews"))
    }

    async fn message_languages(
        &self,
        _conversation: &ConversationRef,
        _page_size: usize,
    ) -> Result<Vec<MessageLanguage>> {
        Err(Error::Unsupported("message languages"))
    }

    /// Whether the licence includes Copilot; `None` when Teams did not say.
    async fn copilot_licence(&self) -> Result<Option<bool>> {
        Err(Error::Unsupported("Copilot"))
    }

    async fn ask_copilot(&self, _ask: &CopilotAsk) -> Result<String> {
        Err(Error::Unsupported("Copilot"))
    }

    async fn rewrite_draft(&self, _rewrite: &ComposeRewrite) -> Result<String> {
        Err(Error::Unsupported("Copilot"))
    }

    async fn translate_chat_messages(
        &self,
        _chat_id: &str,
        _to_language: &str,
        _messages: &[TranslateRequest],
        _trigger: &TranslationTrigger,
    ) -> Result<Vec<Translation>> {
        Err(Error::Unsupported("translation"))
    }

    async fn translate_channel_messages(
        &self,
        _team_id: &str,
        _channel_id: &str,
        _root_id: &str,
        _to_language: &str,
        _messages: &[TranslateRequest],
        _trigger: &TranslationTrigger,
    ) -> Result<Vec<Translation>> {
        Err(Error::Unsupported("translation"))
    }

    async fn translation_languages(&self, _locale: &str) -> Result<Vec<Language>> {
        Err(Error::Unsupported("translation"))
    }

    async fn language_settings(&self) -> Result<LanguageSettings> {
        Err(Error::Unsupported("translation settings"))
    }

    async fn patch_language_settings(&self, _patch: serde_json::Value) -> Result<()> {
        Err(Error::Unsupported("translation settings"))
    }

    async fn workplace_policy(&self) -> Result<WorkplacePolicy> {
        Err(Error::Unsupported("workplace policy"))
    }

    async fn recording_policy(&self) -> Result<RecordingPolicy> {
        Err(Error::Unsupported("recording policy"))
    }

    async fn set_priority_contact(&self, _user_id: &str, _priority: bool) -> Result<()> {
        Err(Error::Unsupported("priority contacts"))
    }

    async fn priority_contacts(&self) -> Result<Vec<String>> {
        Err(Error::Unsupported("priority contacts"))
    }

    async fn accept_chat_person(&self, _user_id: &str) -> Result<()> {
        Err(Error::Unsupported("accepting a chat"))
    }

    async fn accept_group_chat(&self, _chat_id: &str, _own_user_id: &str) -> Result<()> {
        Err(Error::Unsupported("accepting a chat"))
    }

    async fn set_person_blocked(&self, _user_id: &str, _blocked: bool) -> Result<()> {
        Err(Error::Unsupported("blocking a person"))
    }

    /// The MRIs of the blocked people.
    async fn blocked_people(&self) -> Result<Vec<String>> {
        Err(Error::Unsupported("blocked contacts"))
    }

    async fn safe_links_policy(&self) -> Result<SafeLinksPolicy> {
        Err(Error::Unsupported("safe links policy"))
    }

    async fn messaging_policy(&self) -> Result<MessagingPolicy> {
        Err(Error::Unsupported("messaging policy"))
    }

    async fn storyline_policy(&self) -> Result<StorylinePolicy> {
        Err(Error::Unsupported("storyline policy"))
    }

    async fn allow_paste_internet_image(&self) -> Result<bool> {
        Err(Error::Unsupported("messaging policy"))
    }

    async fn ack_urgent_message(&self, _chat_id: &str, _message_id: &str) -> Result<()> {
        Err(Error::Unsupported("urgent message acknowledgement"))
    }

    async fn sound_settings(&self) -> Result<SoundSettings> {
        Err(Error::Unsupported("sound settings"))
    }

    /// The people whose status the user follows, on the account.
    async fn followed_people(&self) -> Result<Vec<chatsvc::followed_people::FollowedContact>> {
        Err(Error::Unsupported("followed people"))
    }

    async fn set_followed(&self, _user_id: &str, _tenant_id: &str, _follow: bool) -> Result<()> {
        Err(Error::Unsupported("followed people"))
    }

    async fn chat_settings(&self) -> Result<ChatSettingsDocument> {
        Err(Error::Unsupported("chat settings"))
    }

    async fn app_bar_pinned(&self) -> Result<Vec<PinnedApp>> {
        Err(Error::Unsupported("app bar pinned apps"))
    }

    async fn app_bar_pinned_strict(&self) -> Result<Vec<PinnedApp>> {
        self.app_bar_pinned().await
    }

    /// Ids, the last used one first.
    async fn last_used_apps(&self) -> Result<Vec<String>> {
        Err(Error::Unsupported("last used apps"))
    }

    async fn note_app_use(&self, _app_id: &str) -> Result<()> {
        Err(Error::Unsupported("last used apps"))
    }

    async fn personal_apps(&self) -> Result<(Vec<PersonalApp>, Vec<PinnedApp>)> {
        Err(Error::Unsupported("personal apps"))
    }

    async fn can_pin_apps(&self) -> Result<bool> {
        Ok(false)
    }

    async fn save_app_bar_pinned(&self, _apps: &[PinnedApp]) -> Result<()> {
        Err(Error::Unsupported("app bar pinned apps"))
    }

    async fn save_chat_setting(&self, _change: ChatSettingChange) -> Result<ChatSettingsDocument> {
        Err(Error::Unsupported("chat settings"))
    }

    async fn set_chat_notifications(
        &self,
        _chat_id: &str,
        _current_settings: Option<&str>,
        _mode: ChatNotificationMode,
        _desktop: DesktopNotifications,
    ) -> Result<ChatNotificationWrite> {
        Err(Error::Unsupported("chat notifications"))
    }

    async fn save_sound_settings(
        &self,
        _user_mri: &str,
        _previous: &SoundSettings,
        _updated: &SoundSettings,
    ) -> Result<()> {
        Err(Error::Unsupported("sound settings"))
    }

    async fn search_gifs(&self, _query: &str, _language: &str) -> Result<Vec<Gif>> {
        Err(Error::Unsupported("GIF search"))
    }

    /// The tenant this session signs in to: a guest tenant when set, else the home tenant.
    async fn my_tenant_id(&self) -> Result<String> {
        Err(Error::Unsupported("tenant lookup"))
    }

    async fn server_search_init(
        &self,
        _identity: &SearchIdentity,
        _search_session: &SearchSession,
    ) -> Result<()> {
        Err(Error::Unsupported("server search"))
    }

    async fn server_suggestions(
        &self,
        _identity: &SearchIdentity,
        _search_session: &SearchSession,
        _text: &str,
    ) -> Result<Suggestions> {
        Err(Error::Unsupported("server search"))
    }

    async fn server_query(
        &self,
        _identity: &SearchIdentity,
        _search_session: &SearchSession,
        _request: &QueryRequest,
    ) -> Result<QueryResults> {
        Err(Error::Unsupported("server search"))
    }

    async fn create_scheduled(
        &self,
        _inner_thread_id: &str,
        _html: &str,
        _properties: &serde_json::Value,
        _send_at: DateTime<Utc>,
        _display_name: &str,
    ) -> Result<ScheduledDraft> {
        Err(Error::Unsupported("schedule send"))
    }

    async fn scheduled_drafts(&self) -> Result<Vec<ScheduledDraft>> {
        Err(Error::Unsupported("schedule send"))
    }

    async fn draft_list(&self) -> Result<DraftList> {
        Err(Error::Unsupported("drafts"))
    }

    async fn save_compose_draft(
        &self,
        _inner_thread_id: &str,
        _content: &str,
        _properties: &serde_json::Value,
        _display_name: &str,
        _client_message_id: &str,
        _draft_id: Option<&str>,
    ) -> Result<()> {
        Err(Error::Unsupported("drafts"))
    }

    async fn update_scheduled(
        &self,
        _draft: &ScheduledDraft,
        _html: &str,
        _properties: &serde_json::Value,
        _display_name: &str,
    ) -> Result<ScheduledDraft> {
        Err(Error::Unsupported("schedule send"))
    }

    async fn cancel_scheduled(&self, _draft_id: &str) -> Result<()> {
        Err(Error::Unsupported("schedule send"))
    }

    /// The roster and profile caches of the chat service lookups, when chats come from there.
    fn native_cache(&self) -> Option<NativeCache> {
        None
    }
}

impl Remote for Graph {
    fn native_cache(&self) -> Option<NativeCache> {
        Some(NativeCache::of(self.session()))
    }

    async fn me(&self) -> Result<User> {
        Ok(Graph::me(self).await?)
    }

    async fn chats_page(&self, top: usize) -> Result<ChatsPage> {
        NativeChats::new(self.session()).first_page(top).await
    }

    async fn chats_at(&self, next_link: &str) -> Result<ChatsPage> {
        NativeChats::new(self.session()).page(next_link).await
    }

    async fn chat(&self, chat_id: &str) -> Result<Chat> {
        NativeChats::new(self.session()).chat(chat_id).await
    }

    async fn chat_copy_blocked(&self, chat_id: &str) -> Result<bool> {
        let chat = chatsvc::aggregator_chat(self.session(), chat_id).await?;
        Ok(chatsvc::copy_blocked(&chat))
    }

    async fn chat_members(&self, chat_id: &str) -> Result<Vec<Member>> {
        NativeChats::new(self.session()).members(chat_id).await
    }

    async fn user_names(&self, user_ids: &[String]) -> HashMap<String, String> {
        NativeChats::new(self.session()).user_names(user_ids).await
    }

    async fn channel_roster(&self, channel_id: &str) -> Result<Vec<Member>> {
        NativeChats::new(self.session())
            .channel_members(channel_id)
            .await
    }

    async fn joined_teams(&self) -> Result<Vec<Team>> {
        Ok(Graph::joined_teams(self).await?)
    }

    async fn channels_for_teams(&self, team_ids: &[String]) -> Result<Vec<Result<Vec<Channel>>>> {
        let listings = Graph::channels_for_teams(self, team_ids).await?;
        Ok(listings
            .into_iter()
            .map(|listing| listing.map_err(Into::into))
            .collect())
    }

    async fn associated_teams(&self) -> Result<Vec<Team>> {
        Ok(Graph::associated_teams(self).await?)
    }

    async fn incoming_channels_for_teams(
        &self,
        team_ids: &[String],
    ) -> Result<Vec<Result<Vec<IncomingChannel>>>> {
        let listings = Graph::incoming_channels_for_teams(self, team_ids).await?;
        Ok(listings
            .into_iter()
            .map(|listing| listing.map_err(Into::into))
            .collect())
    }

    async fn chat_messages(
        &self,
        chat_id: &str,
        older_link: Option<&str>,
        top: usize,
    ) -> Result<RemotePage> {
        NativeChats::new(self.session())
            .messages(chat_id, older_link, top)
            .await
    }

    async fn chat_message(&self, chat_id: &str, message_id: &str) -> Result<Message> {
        NativeChats::new(self.session())
            .message(chat_id, message_id)
            .await
    }

    async fn channel_messages(
        &self,
        team_id: &str,
        channel_id: &str,
        top: usize,
    ) -> Result<RemotePage> {
        Ok(Graph::channel_messages(self, team_id, channel_id, top)
            .await?
            .into())
    }

    async fn channel_messages_at(&self, next_link: &str) -> Result<RemotePage> {
        Ok(Graph::channel_messages_at(self, next_link).await?.into())
    }

    async fn channel_message(
        &self,
        team_id: &str,
        channel_id: &str,
        message_id: &str,
    ) -> Result<Message> {
        Ok(Graph::channel_message(self, team_id, channel_id, message_id).await?)
    }

    async fn channel_reply(
        &self,
        team_id: &str,
        channel_id: &str,
        message_id: &str,
        reply_id: &str,
    ) -> Result<Message> {
        Ok(Graph::channel_reply(self, team_id, channel_id, message_id, reply_id).await?)
    }

    async fn channel_delta(
        &self,
        team_id: &str,
        channel_id: &str,
        modified_after: Option<DateTime<Utc>>,
    ) -> Result<DeltaPage> {
        Ok(
            Graph::channel_delta(self, team_id, channel_id, modified_after)
                .await?
                .into(),
        )
    }

    async fn channel_delta_at(&self, link: &str) -> Result<DeltaPage> {
        Ok(Graph::channel_delta_at(self, link).await?.into())
    }

    async fn channel_replies(
        &self,
        team_id: &str,
        channel_id: &str,
        root_ids: &[String],
    ) -> Result<Vec<Result<Vec<Message>>>> {
        let listings = Graph::channel_replies(self, team_id, channel_id, root_ids).await?;
        Ok(listings
            .into_iter()
            .map(|listing| listing.map_err(Into::into))
            .collect())
    }

    async fn send_channel_message(
        &self,
        team_id: &str,
        channel_id: &str,
        html: &str,
        subject: Option<&str>,
        mentions: &[OutgoingMention],
        extras: &MessageExtras,
    ) -> Result<Message> {
        Ok(
            Graph::send_channel_message(self, team_id, channel_id, html, subject, mentions, extras)
                .await?,
        )
    }

    async fn reply_to_channel_message(
        &self,
        team_id: &str,
        channel_id: &str,
        message_id: &str,
        html: &str,
        mentions: &[OutgoingMention],
        extras: &MessageExtras,
    ) -> Result<Message> {
        Ok(Graph::reply_to_channel_message(
            self, team_id, channel_id, message_id, html, mentions, extras,
        )
        .await?)
    }

    async fn post_chatsvc_message(
        &self,
        client_message_id: Option<&str>,
        conversation: &ConversationRef,
        html: &str,
        display_name: &str,
        properties: &serde_json::Value,
    ) -> Result<String> {
        let id = client_message_id.map_or_else(chatsvc::new_client_message_id, str::to_owned);
        Ok(Messages::new(self.session())
            .post_message_as(&id, conversation, html, display_name, properties)
            .await?)
    }

    async fn create_cross_post(&self, post: &NewCrossPost<'_>) -> Result<CrossPost> {
        Ok(CrossPosts::new(self.session()).create(post).await?)
    }

    async fn cross_post_channels(&self, id: &str) -> Result<Vec<String>> {
        Ok(CrossPosts::new(self.session()).channels(id).await?)
    }

    async fn retry_cross_post(&self, id: &str) -> Result<FailedChannels> {
        Ok(CrossPosts::new(self.session()).retry(id).await?)
    }

    async fn repeat_cross_post_edit(
        &self,
        id: &str,
        channel_id: &str,
        message_id: &str,
    ) -> Result<FailedChannels> {
        let post = ConversationRef::channel_root(channel_id);
        let messages = Messages::new(self.session());
        let edited = messages.unchanged(&post, message_id).await?;
        let posts = CrossPosts::new(self.session());
        let channels = posts.channels(id).await?;
        Ok(posts.edit(id, channel_id, &channels, &edited).await?)
    }

    async fn delete_cross_post(&self, id: &str) -> Result<FailedChannels> {
        Ok(CrossPosts::new(self.session())
            .delete_everywhere(id)
            .await?)
    }

    async fn delete_cross_post_in(&self, id: &str, channel_id: &str, user_id: &str) -> Result<()> {
        Ok(CrossPosts::new(self.session())
            .delete_in(id, channel_id, user_id)
            .await?)
    }

    async fn find_posted(
        &self,
        conversation_id: &str,
        client_message_id: &str,
    ) -> Result<Option<String>> {
        Ok(chatsvc::ChatListing::new(self.session())
            .find_posted(conversation_id, client_message_id)
            .await?)
    }

    async fn upload_ams_image(
        &self,
        conversation_id: &str,
        bytes: &[u8],
        filename: &str,
    ) -> Result<chatsvc::ams::AmsImage> {
        Ok(chatsvc::ams::Ams::new(self.session())
            .upload_image(conversation_id, bytes, filename)
            .await?)
    }

    async fn upload_ams_voice(
        &self,
        conversation_id: &str,
        bytes: &[u8],
        filename: &str,
    ) -> Result<chatsvc::ams::AmsImage> {
        Ok(chatsvc::ams::Ams::new(self.session())
            .upload_voice(conversation_id, bytes, filename)
            .await?)
    }

    async fn upload_ams_clip(
        &self,
        conversation_id: &str,
        clip: &ClipUpload,
    ) -> Result<chatsvc::ams::AmsImage> {
        Ok(chatsvc::ams::Ams::new(self.session())
            .upload_clip(conversation_id, clip)
            .await?)
    }

    async fn set_message_cards(
        &self,
        conversation: &ConversationRef,
        message_id: &str,
        cards: &str,
    ) -> Result<()> {
        Ok(Messages::new(self.session())
            .set_cards(conversation, message_id, cards)
            .await?)
    }

    async fn remove_chat_member(&self, chat_id: &str, user_id: &str) -> Result<()> {
        Ok(ThreadMembers::new(self.session())
            .remove(chat_id, user_id)
            .await?)
    }

    async fn add_chat_members(
        &self,
        chat_id: &str,
        user_ids: &[String],
        share: HistoryShare,
    ) -> Result<()> {
        Ok(ThreadMembers::new(self.session())
            .add(chat_id, user_ids, share, Utc::now().timestamp_millis())
            .await?)
    }

    async fn chat_states(&self) -> Result<Vec<ConversationState>> {
        Ok(Conversations::new(self.session())
            .conversation_states()
            .await?)
    }

    async fn recent_chat_states(&self) -> Result<Vec<ConversationState>> {
        Ok(Conversations::new(self.session())
            .recent_conversation_states()
            .await?)
    }

    async fn clear_chat_history(&self, chat_id: &str, cleared_until_ms: i64) -> Result<()> {
        Ok(Conversations::new(self.session())
            .clear_history(chat_id, cleared_until_ms)
            .await?)
    }

    async fn set_chat_topic(&self, chat_id: &str, topic: &str) -> Result<()> {
        Ok(ThreadMembers::new(self.session())
            .set_topic(chat_id, topic)
            .await?)
    }

    async fn set_chat_picture(&self, chat_id: &str, jpeg: &[u8]) -> Result<String> {
        let picture = chatsvc::ams::Ams::new(self.session())
            .upload_group_picture(chat_id, jpeg)
            .await?;
        ThreadMembers::new(self.session())
            .set_picture(chat_id, &picture.url)
            .await?;
        Ok(picture.url)
    }

    async fn remove_chat_picture(&self, chat_id: &str) -> Result<()> {
        Ok(CardActions::new(self.session())
            .remove_chat_picture(chat_id)
            .await?)
    }

    async fn set_chat_muted(&self, chat_id: &str, muted: bool) -> Result<()> {
        Ok(Conversations::new(self.session())
            .set_alerts(chat_id, !muted)
            .await?)
    }

    async fn set_read_horizon(&self, conversation_id: &str, horizon: &str) -> Result<()> {
        Ok(Conversations::new(self.session())
            .set_read_horizon(conversation_id, horizon)
            .await?)
    }

    async fn set_read_bookmark(&self, conversation_id: &str, bookmark: &str) -> Result<()> {
        Ok(Conversations::new(self.session())
            .set_read_bookmark(conversation_id, bookmark)
            .await?)
    }

    async fn set_chat_hidden_at(&self, chat_id: &str, hidden_at_ms: Option<i64>) -> Result<()> {
        Ok(Conversations::new(self.session())
            .set_hidden_at(chat_id, hidden_at_ms)
            .await?)
    }

    async fn set_channel_notifications(
        &self,
        channel_id: &str,
        notifications: store::ChannelNotifications,
    ) -> Result<()> {
        Ok(Conversations::new(self.session())
            .set_channel_notifications(
                channel_id,
                crate::folders::chatsvc_notifications(notifications),
            )
            .await?)
    }

    async fn send_typing(&self, conversation: &ConversationRef) -> Result<()> {
        Ok(Messages::new(self.session())
            .send_typing(conversation)
            .await?)
    }

    /// Teams `ackUrgentMessage`: the emotion `acks` on the message stops the urgent repeat notifications.
    async fn ack_urgent_message(&self, chat_id: &str, message_id: &str) -> Result<()> {
        Ok(Messages::new(self.session())
            .set_emotion(
                &ConversationRef::chat(chat_id),
                message_id,
                URGENT_ACK_EMOTION,
            )
            .await?)
    }

    async fn set_reaction(&self, target: &MessageTarget, reaction_type: &str) -> Result<()> {
        let keys = chatsvc::reaction_keys_to_send(reaction_type);
        if !keys.is_empty() {
            return Ok(Messages::new(self.session())
                .set_first_accepted_emotion(&conversation_ref(target), target.message_id(), &keys)
                .await?);
        }
        if matches!(target, MessageTarget::Chat { .. }) {
            return Err(Error::Unsupported("this reaction in a chat"));
        }
        Ok(Graph::set_reaction(self, target, reaction_type).await?)
    }

    async fn unset_reaction(&self, target: &MessageTarget, reaction_type: &str) -> Result<()> {
        let keys = chatsvc::reaction_keys(reaction_type);
        if !keys.is_empty() {
            let keys: Vec<&str> = keys.iter().map(String::as_str).collect();
            return Ok(Messages::new(self.session())
                .unset_emotions(&conversation_ref(target), target.message_id(), &keys)
                .await?);
        }
        if matches!(target, MessageTarget::Chat { .. }) {
            return Err(Error::Unsupported("this reaction in a chat"));
        }
        Ok(Graph::unset_reaction(self, target, reaction_type).await?)
    }

    async fn edit_message(
        &self,
        target: &MessageTarget,
        html: &str,
        mentions: &[OutgoingMention],
        extras: &MessageExtras,
        subject: Option<&str>,
    ) -> Result<FailedChannels> {
        match chatsvc_conversation(target) {
            Some(conversation) => {
                let Some(entries) = crate::teams_quote::mention_entries(mentions) else {
                    if matches!(conversation, ConversationRef::Chat { .. }) {
                        return Err(Error::Unsupported("editing in a team or tag mention"));
                    }
                    Graph::edit_message(self, target, html, mentions, extras, subject).await?;
                    return Ok(FailedChannels::default());
                };
                let converted;
                let html = if entries.is_empty() {
                    html
                } else {
                    converted = crate::teams_quote::chatsvc_mention_html(html, mentions);
                    &converted
                };
                let mentions_json =
                    (!entries.is_empty()).then(|| serde_json::Value::Array(entries).to_string());
                let (mut content, qtd_msgs) = crate::teams_quote::chatsvc_kept_html(
                    &extras.kept,
                    html,
                    crate::teams_quote::ORGID_PREFIX,
                );
                content.push_str(&extras.files_html());
                let new_files = crate::chat_send::files_property(extras.new_files());
                let messages = Messages::new(self.session());
                let edited = messages
                    .edited(
                        &conversation,
                        target.message_id(),
                        &content,
                        &EditChanges {
                            mentions: mentions_json.as_deref(),
                            subject,
                            qtd_msgs: qtd_msgs.as_deref(),
                            importance: extras.importance.map(|importance| match importance {
                                "normal" => "",
                                marked => marked,
                            }),
                            new_files: new_files.as_array().map_or(&[], |files| files.as_slice()),
                            removed_files: &extras.removed_files,
                        },
                    )
                    .await?;
                if let Some(id) = edited.cross_post_id() {
                    let posts = CrossPosts::new(self.session());
                    let channels = posts.channels(&id).await?;
                    return Ok(posts
                        .edit(&id, &conversation.conversation_id(), &channels, &edited)
                        .await?);
                }
                messages
                    .write_edited(&conversation, target.message_id(), &edited)
                    .await?;
                Ok(FailedChannels::default())
            }
            None => {
                Graph::edit_message(self, target, html, mentions, extras, subject).await?;
                Ok(FailedChannels::default())
            }
        }
    }

    async fn policy_case(&self, target: &MessageTarget) -> Result<Option<PolicyCase>> {
        let Some(conversation) = chatsvc_conversation(target) else {
            return Ok(None);
        };
        Ok(Messages::new(self.session())
            .policy_case(&conversation, target.message_id())
            .await?)
    }

    async fn decide_policy(
        &self,
        target: &MessageTarget,
        case: &PolicyCase,
        decision: &PolicyDecision,
    ) -> Result<()> {
        let conversation =
            chatsvc_conversation(target).ok_or(Error::Unsupported("the rule of a message here"))?;
        Ok(Messages::new(self.session())
            .decide_policy(&conversation, target.message_id(), case, decision)
            .await?)
    }

    async fn report_message(
        &self,
        target: &MessageTarget,
        reason: ReportReason,
        explanation: &str,
    ) -> Result<()> {
        let conversation =
            chatsvc_conversation(target).ok_or(Error::Unsupported("reporting a message here"))?;
        Ok(Messages::new(self.session())
            .report_message(&conversation, target.message_id(), reason, explanation)
            .await?)
    }

    async fn soft_delete_message(&self, user_id: &str, target: &MessageTarget) -> Result<()> {
        match chatsvc_conversation(target) {
            Some(conversation) => Ok(Messages::new(self.session())
                .soft_delete_message(&conversation, target.message_id())
                .await?),
            None => Ok(Graph::soft_delete_message(self, user_id, target).await?),
        }
    }

    async fn undo_soft_delete_message(&self, user_id: &str, target: &MessageTarget) -> Result<()> {
        match chatsvc_conversation(target) {
            Some(conversation) => Ok(Messages::new(self.session())
                .undelete_message(&conversation, target.message_id())
                .await?),
            None => Ok(Graph::undo_soft_delete_message(self, user_id, target).await?),
        }
    }

    async fn create_one_on_one(&self, my_user_id: &str, user_id: &str) -> Result<Chat> {
        let chat_id = ThreadMembers::new(self.session())
            .one_to_one_id(my_user_id, user_id)
            .await?;
        one_on_one_chat(self, &chat_id, my_user_id, user_id).await
    }

    async fn ensure_one_on_one(&self, my_user_id: &str, user_id: &str) -> Result<Chat> {
        let chat_id = ThreadMembers::new(self.session())
            .ensure_one_to_one(my_user_id, user_id)
            .await?;
        one_on_one_chat(self, &chat_id, my_user_id, user_id).await
    }

    async fn create_group(
        &self,
        my_user_id: &str,
        user_ids: &[String],
        topic: Option<&str>,
    ) -> Result<Chat> {
        let mut members = vec![my_user_id.to_owned()];
        members.extend(
            user_ids
                .iter()
                .filter(|user_id| *user_id != my_user_id)
                .cloned(),
        );
        let chat_id = ThreadMembers::new(self.session())
            .create_group(&members, topic)
            .await?;
        NativeChats::new(self.session())
            .created_chat(&chat_id, "group", topic, &members)
            .await
    }

    async fn search_people(&self, query: &str) -> Result<Vec<User>> {
        let email = crate::native::is_email_address(query);
        let directory = Graph::search_people(self, query).await;
        let (mut users, directory_error) = match directory {
            Ok(users) => (users, None),
            Err(error) if email && directory_address_unknown(&error) => (Vec::new(), None),
            Err(error) if email => (Vec::new(), Some(error)),
            Err(error) => return Err(error.into()),
        };
        let known = users.iter().any(|user| {
            crate::native::user_has_address(
                user.mail.as_deref(),
                user.user_principal_name.as_deref(),
                query,
            )
        });
        if email && !known {
            match chatsvc::UserProfiles::new(self.session())
                .search_external(query)
                .await
            {
                Ok(external) => {
                    let found = NativeCache::of(self.session()).remember_external(external);
                    if let Some(error) = directory_error {
                        let matched: Vec<User> = found
                            .into_iter()
                            .filter(|user| {
                                crate::native::user_has_address(
                                    user.mail.as_deref(),
                                    user.user_principal_name.as_deref(),
                                    query,
                                )
                            })
                            .collect();
                        if matched.is_empty() {
                            return Err(error.into());
                        }
                        users.extend(matched);
                    } else {
                        users.extend(found);
                    }
                }
                Err(error) => {
                    if let Some(directory_error) = directory_error {
                        return Err(directory_error.into());
                    }
                    return Err(error.into());
                }
            }
        }
        Ok(users)
    }

    async fn team_tags(&self, team_id: &str) -> Result<Vec<Tag>> {
        Ok(Graph::team_tags(self, team_id).await?)
    }

    async fn team_tag_cards(&self, thread: &str) -> Result<Vec<chatsvc::pins::TagCard>> {
        Ok(Pins::new(self.session()).tag_cards(thread).await?)
    }

    async fn tag_policy(&self) -> Result<TagPolicy> {
        Ok(Pins::new(self.session()).tag_policy().await?)
    }

    async fn tags_to_manage(&self, thread: &str) -> Result<TeamTags> {
        Ok(Pins::new(self.session()).team_tags(thread).await?)
    }

    async fn change_tag_settings(
        &self,
        thread: &str,
        settings: &TeamTagSettings,
    ) -> Result<TeamTagSettings> {
        Ok(Pins::new(self.session())
            .change_tag_settings(thread, settings)
            .await?)
    }

    async fn tag_members(&self, thread: &str, tag_id: &str) -> Result<Vec<TagMember>> {
        Ok(Pins::new(self.session())
            .tag_members(thread, tag_id)
            .await?)
    }

    async fn change_tag(&self, thread: &str, change: &TagChange) -> Result<TagOutcome> {
        Ok(Pins::new(self.session()).change_tag(thread, change).await?)
    }

    async fn channel_description(&self, team_id: &str, channel_id: &str) -> Result<String> {
        Ok(Graph::channel_description(self, team_id, channel_id).await?)
    }

    async fn channel_settings(&self, channel_id: &str) -> Result<ChannelSettingsSnapshot> {
        Ok(Pins::new(self.session())
            .channel_settings(channel_id)
            .await?)
    }

    async fn update_channel_settings(
        &self,
        channel_id: &str,
        settings: &ChannelModerationSettings,
    ) -> Result<()> {
        Ok(ThreadMembers::new(self.session())
            .set_channel_settings(channel_id, settings)
            .await?)
    }

    async fn channel_moderator_ids(
        &self,
        channel_id: &str,
    ) -> Result<std::collections::HashSet<String>> {
        Ok(chatsvc::ChatListing::new(self.session())
            .channel_moderator_ids(channel_id)
            .await?)
    }

    async fn set_standard_channel_moderators(
        &self,
        channel_id: &str,
        updates: &[chatsvc::ModeratorUpdate],
    ) -> Result<()> {
        Ok(ThreadMembers::new(self.session())
            .set_channel_moderators(channel_id, updates)
            .await?)
    }

    async fn channel_files_folder(&self, team_id: &str, channel_id: &str) -> Result<DriveFolder> {
        Ok(Graph::channel_files_folder(self, team_id, channel_id).await?)
    }

    async fn channel_files_root(&self, team_id: &str, channel_id: &str) -> Result<DriveEntry> {
        Ok(Graph::channel_files_root(self, team_id, channel_id).await?)
    }

    async fn channel_tab_web_url(
        &self,
        team_id: &str,
        channel_id: &str,
        tab_id: &str,
    ) -> Result<Option<String>> {
        Ok(Graph::channel_tab_web_url(self, team_id, channel_id, tab_id).await?)
    }

    async fn channel_member_count(&self, team_id: &str, channel_id: &str) -> Result<usize> {
        Ok(Graph::channel_member_count(self, team_id, channel_id).await?)
    }

    async fn team_visibility(&self, team_id: &str) -> Result<Option<String>> {
        Ok(Graph::team_visibility(self, team_id).await?)
    }

    async fn people_profiles(&self, user_ids: &[String]) -> Result<Vec<chatsvc::UserProfile>> {
        Ok(chatsvc::UserProfiles::new(self.session())
            .fetch_with_external(user_ids)
            .await?)
    }

    async fn channel_members(&self, team_id: &str, channel_id: &str) -> Result<Vec<graph::Member>> {
        Ok(Graph::channel_member_list(self, team_id, channel_id).await?)
    }

    async fn list_children(&self, folder: &DriveFolder) -> Result<Vec<DriveEntry>> {
        Ok(Graph::list_children(self, folder).await?)
    }

    async fn list_library_children(&self, folder: &DriveFolder) -> Result<Vec<DriveEntry>> {
        Ok(Graph::list_library_children(self, folder).await?)
    }

    async fn drive_entry_by_url(&self, web_url: &str) -> Result<DriveEntry> {
        Ok(Graph::drive_entry_by_url(self, web_url).await?)
    }

    async fn change_library_item(
        &self,
        parent: &DriveFolder,
        entry: &DriveEntry,
        name: Option<&str>,
    ) -> Result<()> {
        Ok(Graph::change_library_item(self, parent, entry, name).await?)
    }

    async fn set_library_folder_color(
        &self,
        parent: &DriveFolder,
        entry: &DriveEntry,
        color: u8,
    ) -> Result<()> {
        Ok(Graph::set_library_folder_color(self, parent, entry, color).await?)
    }

    async fn move_library_item(
        &self,
        parent: &DriveFolder,
        entry: &DriveEntry,
        destination: &DriveFolder,
    ) -> Result<()> {
        Ok(Graph::move_library_item(self, parent, entry, destination).await?)
    }

    async fn copy_library_item(&self, entry: &DriveEntry, destination: &DriveFolder) -> Result<()> {
        Ok(Graph::copy_library_item(self, entry, destination).await?)
    }

    async fn delete_library_file_guarded(
        &self,
        parent: &DriveFolder,
        entry: &DriveEntry,
        cancelled: &AtomicBool,
    ) -> Result<bool> {
        Ok(Graph::delete_library_file_guarded(self, parent, entry, cancelled).await?)
    }

    fn can_attempt_access_overview(&self) -> bool {
        self.session().is_native() && !self.session().is_revoked()
    }

    fn access_overview_guard(&self) -> Option<session::SessionEpochGuard> {
        self.session().epoch_guard(self.session().cache_key())
    }

    async fn library_access_overview(
        &self,
        parent: &DriveFolder,
        listed: &DriveEntry,
        expected_key: (u64, u64),
        cancelled: &AtomicBool,
    ) -> std::result::Result<session::LibraryAccessOverview, session::AccessOverviewError> {
        if !self.can_attempt_access_overview() {
            return Err(session::AccessOverviewError::Unsupported);
        }
        Graph::library_access_overview(self, parent, listed, expected_key, cancelled).await
    }

    async fn mutate_library_permission(
        &self,
        parent: &DriveFolder,
        listed: &DriveEntry,
        expected_key: (u64, u64),
        proof: session::PermissionMutationProof,
        change: session::PermissionChange,
        confirm_self: bool,
        cancelled: &AtomicBool,
    ) -> session::PermissionMutationResult {
        if !self.can_attempt_access_overview() {
            return session::PermissionMutationResult::Refused(
                session::PermissionMutationRefusal::Unsupported,
            );
        }
        Graph::mutate_library_permission(
            self,
            parent,
            listed,
            expected_key,
            proof,
            change,
            confirm_self,
            cancelled,
        )
        .await
    }

    fn can_attempt_folder_download(&self) -> bool {
        self.session().is_native() && !self.session().is_revoked()
    }

    async fn prepare_folder_download(
        &self,
        parent: &DriveFolder,
        listed: &DriveEntry,
        cancelled: &AtomicBool,
    ) -> std::result::Result<Option<LibraryFolderManifest>, FolderDownloadApiError> {
        if !self.can_attempt_folder_download() {
            return Err(FolderDownloadApiError::Unsupported);
        }
        Graph::prepare_folder_download(self, parent, listed, cancelled)
            .await
            .map_err(FolderDownloadApiError::Manifest)
    }

    fn folder_download_operation<'a>(
        &'a self,
        manifest: &'a LibraryFolderManifest,
        cancelled: &'a AtomicBool,
    ) -> std::result::Result<FolderDownloadOperation<'a>, FolderDownloadApiError> {
        Graph::folder_download_operation(self, manifest, cancelled)
            .map_err(FolderDownloadApiError::Operation)
    }

    async fn create_folder(
        &self,
        parent: &DriveFolder,
        name: &str,
        rename_on_conflict: bool,
    ) -> Result<DriveEntry> {
        Ok(Graph::create_folder(self, parent, name, rename_on_conflict).await?)
    }

    async fn library_item_versions(&self, entry: &DriveEntry) -> Result<Vec<DriveItemVersion>> {
        Ok(Graph::list_library_item_versions(self, entry).await?)
    }

    async fn library_item_version(
        &self,
        drive_id: &str,
        item_id: &str,
        version_id: &str,
    ) -> Result<DriveItemVersion> {
        Ok(Graph::library_item_version(self, drive_id, item_id, version_id).await?)
    }

    async fn restore_library_item_version(
        &self,
        folder: &DriveFolder,
        entry: &DriveEntry,
        version_id: &str,
    ) -> Result<()> {
        Ok(Graph::restore_library_item_version(self, folder, entry, version_id).await?)
    }

    async fn create_library_sharing_link(
        &self,
        entry: &DriveEntry,
        link_type: ShareLinkType,
        scope: ShareLinkScope,
    ) -> Result<String> {
        Ok(Graph::create_library_sharing_link(self, entry, link_type, scope).await?)
    }

    async fn find_folder_item(
        &self,
        folder: &DriveFolder,
        file_name: &str,
    ) -> Result<Option<DriveEntry>> {
        Ok(Graph::find_folder_item(self, folder, file_name).await?)
    }

    async fn upload_file(
        &self,
        destination: &UploadDestination,
        file_name: &str,
        bytes: &[u8],
        progress: &(dyn Fn(u8) + Send + Sync),
    ) -> Result<UploadedFile> {
        Ok(Graph::upload_file(self, destination, file_name, bytes, progress).await?)
    }

    async fn upload_library_file(
        &self,
        folder: &DriveFolder,
        file_name: &str,
        bytes: &[u8],
        rename_on_conflict: bool,
        progress: &(dyn Fn(u8) + Send + Sync),
    ) -> Result<UploadedFile> {
        Ok(
            Graph::upload_library_file(
                self,
                folder,
                file_name,
                bytes,
                rename_on_conflict,
                progress,
            )
            .await?,
        )
    }

    async fn replace_library_file(
        &self,
        folder: &DriveFolder,
        entry: &DriveEntry,
        bytes: &[u8],
        progress: &(dyn Fn(u8) + Send + Sync),
    ) -> Result<UploadedFile> {
        Ok(Graph::replace_library_file(self, folder, entry, bytes, progress).await?)
    }

    async fn share_file(
        &self,
        file: &UploadedFile,
        recipients: &[Recipient],
        role: ShareRole,
    ) -> Result<Option<String>> {
        Ok(Graph::share_item(self, file, recipients, role).await?)
    }

    async fn link_access(&self, url: &str, recipients: &[Recipient]) -> Result<Option<LinkAccess>> {
        Ok(Graph::link_access(self, url, recipients).await?)
    }

    async fn grant_link(&self, url: &str, recipients: &[Recipient], role: ShareRole) -> Result<()> {
        Ok(Graph::grant_link(self, url, recipients, role).await?)
    }

    async fn recent_files(&self, top: usize) -> Result<Vec<CloudFile>> {
        Ok(Graph::recent_files(self, top).await?)
    }

    async fn recent_files_with_owners(
        &self,
        top: usize,
    ) -> Result<(Vec<CloudFile>, Vec<(String, String)>)> {
        Ok(Graph::recent_files_with_owners(self, top).await?)
    }

    async fn shared_with_me(&self) -> Result<Vec<DriveEntry>> {
        Ok(Graph::shared_with_me(self).await?)
    }

    async fn quick_access_sites(&self) -> Result<Vec<QuickSite>> {
        Ok(Graph::quick_access_sites(self).await?)
    }

    async fn drive_root(&self, site_id: Option<&str>) -> Result<DriveFolder> {
        Ok(Graph::drive_root(self, site_id).await?)
    }

    async fn my_site_host(&self) -> Result<String> {
        Ok(Graph::my_site_host(self).await?)
    }

    async fn cloud_file_reference(&self, file: &CloudFile) -> Result<UploadedFile> {
        Ok(Graph::cloud_file_reference(self, file).await?)
    }

    async fn delete_file(&self, file: &store::DiscardedUpload) -> Result<()> {
        Ok(self
            .delete_uploaded(&file.drive_id, &file.item_id, &file.etag)
            .await?)
    }

    async fn resolve_share(&self, open_url: &str) -> Result<SharedFile> {
        Ok(Graph::resolve_share(self, open_url).await?)
    }

    async fn shared_file_as_html(&self, open_url: &str) -> Result<String> {
        Ok(Graph::shared_file_as_html(self, open_url).await?)
    }

    async fn resolve_drive_item(&self, drive_id: &str, item_id: &str) -> Result<SharedFile> {
        Ok(Graph::resolve_drive_item(self, drive_id, item_id).await?)
    }

    async fn download_range(
        &self,
        download_url: &str,
        start: u64,
        end: Option<u64>,
    ) -> Result<Vec<u8>> {
        Ok(Graph::download_range(self, download_url, start, end).await?)
    }

    async fn hosted_content(&self, url: &str) -> Result<Photo> {
        let ams_url = chatsvc::hosted_content_image_url(url);
        let url = ams_url.as_deref().unwrap_or(url);
        let image = if chatsvc::is_ams_image_url(url) {
            chatsvc::ams::Ams::new(self.media_session())
                .download_image(url)
                .await?
        } else if chatsvc::is_link_image_url(url) {
            Messages::new(self.media_session()).link_image(url).await?
        } else {
            return Ok(Graph::download_hosted_content(self, url).await?);
        };
        Ok(Photo {
            bytes: image.bytes,
            content_type: image.content_type,
        })
    }

    async fn external_image(&self, url: &str) -> Result<Photo> {
        Ok(Graph::download_external_image(self, url).await?)
    }

    async fn user_photos(&self, user_ids: &[String]) -> Result<Vec<Result<Option<Photo>>>> {
        let photos = Graph::user_photos(self, user_ids).await?;
        Ok(photos
            .into_iter()
            .map(|photo| photo.map_err(Into::into))
            .collect())
    }

    async fn team_photos(&self, team_ids: &[String]) -> Result<Vec<Result<Option<Photo>>>> {
        let photos = Graph::team_photos(self, team_ids).await?;
        Ok(photos
            .into_iter()
            .map(|photo| photo.map_err(Into::into))
            .collect())
    }

    async fn presences(&self, user_ids: &[String]) -> Result<Vec<Presence>> {
        let found = PresenceLookup::new(self.session())
            .presences(user_ids)
            .await?;
        Ok(found
            .into_iter()
            .map(|presence| Presence {
                user_id: presence.user_id,
                availability: presence.availability,
                activity: presence.activity,
                out_of_office: presence.out_of_office,
            })
            .collect())
    }

    async fn person_profile(&self, user_id: &str) -> Result<PersonProfile> {
        crate::profile::load_profile(self, user_id).await
    }

    async fn name_details(&self, user_id: &str) -> Result<NameAnswers> {
        Ok(chatsvc::name_details::name_details(self.session(), user_id).await?)
    }

    async fn save_pronouns(&self, my_id: &str, pronouns: &str) -> Result<()> {
        Ok(chatsvc::name_details::save_pronouns(self.session(), my_id, pronouns).await?)
    }

    async fn save_recorded_name(&self, recording: Option<&[u8]>) -> Result<()> {
        Ok(chatsvc::name_details::save_recording(self.session(), recording).await?)
    }

    async fn send_suggestion(&self, chat_id: &str, user_id: &str) -> Result<SendSuggestionAnswer> {
        crate::send_suggestion::load(self, chat_id, user_id).await
    }

    async fn quiet_send_suggestion(&self, chat_id: &str, until: DateTime<Utc>) -> Result<()> {
        Ok(Conversations::new(self.session())
            .quiet_send_suggestion(chat_id, until)
            .await?)
    }

    async fn suggested_replies(&self, chat_id: &str) -> Result<Option<String>> {
        let listing = chatsvc::ChatListing::new(self.session());
        let chat = listing.conversation(chat_id).await?;
        Ok(chatsvc::suggested_replies_of(&chat).map(str::to_owned))
    }

    async fn bot_profiles(&self, bot_ids: &[String]) -> Result<Vec<BotProfile>> {
        Ok(BotProfiles::new(self.session()).fetch(bot_ids).await?)
    }

    async fn subscribe_presence(
        &self,
        endpoint_id: &str,
        trouter_uri: &str,
        user_ids: &[String],
        purge: bool,
    ) -> Result<()> {
        Ok(PresenceLookup::new(self.session())
            .subscribe(endpoint_id, trouter_uri, user_ids, purge)
            .await?)
    }

    async fn own_status(&self, user_id: &str) -> Result<PresenceStatus> {
        Ok(PresenceService::new(self.session()).status(user_id).await?)
    }

    async fn set_availability(&self, forced: Option<&ForcedAvailability>) -> Result<()> {
        Ok(PresenceService::new(self.session())
            .set_availability(forced)
            .await?)
    }

    async fn set_status_note(&self, note: Option<&StatusNote>) -> Result<()> {
        Ok(PresenceService::new(self.session()).set_note(note).await?)
    }

    async fn set_work_location(
        &self,
        location: Option<(WorkLocationKind, DateTime<Utc>)>,
    ) -> Result<()> {
        Ok(PresenceService::new(self.session())
            .set_work_location(location)
            .await?)
    }

    async fn consumption_horizons(&self, conversation_id: &str) -> Result<Vec<MemberHorizon>> {
        Ok(Receipts::new(self.session())
            .consumption_horizons(conversation_id)
            .await?)
    }

    async fn forward_messages(
        &self,
        source_conversation_id: &str,
        target_conversation_id: &str,
        message_ids: &[String],
        comment_html: &str,
    ) -> Result<ForwardResult> {
        Ok(Messages::new(self.session())
            .forward_messages(
                source_conversation_id,
                target_conversation_id,
                message_ids,
                comment_html,
            )
            .await?)
    }

    async fn set_saved(
        &self,
        conversation_id: &str,
        root_id: &str,
        message_id: &str,
        saved: bool,
    ) -> Result<()> {
        Ok(Messages::new(self.session())
            .set_saved(conversation_id, root_id, message_id, saved)
            .await?)
    }

    async fn list_saved(&self) -> Result<Vec<SavedMessage>> {
        Ok(Messages::new(self.session()).list_saved().await?)
    }

    async fn write_message_reminder(
        &self,
        conversation_id: &str,
        root_id: &str,
        message_id: &str,
        change: ReminderChange,
    ) -> Result<()> {
        Ok(Messages::new(self.session())
            .write_message_reminder(conversation_id, root_id, message_id, change)
            .await?)
    }

    async fn list_message_reminders(&self) -> Result<Vec<MessageReminder>> {
        Ok(Messages::new(self.session())
            .list_message_reminders()
            .await?)
    }

    async fn set_post_followed(
        &self,
        user_id: &str,
        channel_id: &str,
        root_id: &str,
        followed: bool,
    ) -> Result<Option<String>> {
        Ok(Messages::new(self.session())
            .set_post_followed(user_id, channel_id, root_id, followed)
            .await?)
    }

    async fn set_thread_read(
        &self,
        channel_id: &str,
        root_id: &str,
        mark: chatsvc::ThreadReadMark,
    ) -> Result<()> {
        Ok(Messages::new(self.session())
            .set_thread_read(channel_id, root_id, mark)
            .await?)
    }

    async fn set_reply_chain_horizon(&self, channel_id: &str, horizon: &str) -> Result<()> {
        Ok(Conversations::new(self.session())
            .set_reply_chain_horizon(channel_id, horizon)
            .await?)
    }

    async fn list_call_logs(&self) -> Result<Vec<CallLogEntry>> {
        Ok(Messages::new(self.session()).list_call_logs().await?)
    }

    async fn delete_call_log(&self, message_ids: &[String]) -> Result<()> {
        Ok(Messages::new(self.session())
            .delete_call_log(message_ids)
            .await?)
    }

    async fn chat_message_window(
        &self,
        chat_id: &str,
        anchor_id: &str,
        direction: WindowDirection,
        page_size: usize,
    ) -> Result<MessageWindow> {
        Ok(Messages::new(self.session())
            .message_window(chat_id, anchor_id, direction, page_size)
            .await?)
    }

    async fn chat_thread_activities(&self, chat_id: &str) -> Result<Vec<ThreadActivity>> {
        Ok(Messages::new(self.session())
            .thread_activities(chat_id)
            .await?)
    }

    async fn chat_messages_by_id(
        &self,
        chat_id: &str,
        message_ids: &[String],
    ) -> Result<Vec<Result<Message>>> {
        let native = NativeChats::new(self.session());
        Ok(futures_util::future::join_all(
            message_ids
                .iter()
                .map(|message_id| native.message(chat_id, message_id)),
        )
        .await)
    }

    async fn chat_pinbar(&self, chat_id: &str) -> Result<ChatPinbar> {
        Ok(Pins::new(self.session()).chat_pinbar(chat_id).await?)
    }

    async fn pin_message(&self, chat_id: &str, message_id: &str) -> Result<()> {
        Ok(Pins::new(self.session())
            .pin_message(chat_id, message_id)
            .await?)
    }

    async fn unpin_message(
        &self,
        chat_id: &str,
        message_id: &str,
        parent_id: Option<&str>,
    ) -> Result<()> {
        Ok(Pins::new(self.session())
            .unpin_message(chat_id, message_id, parent_id)
            .await?)
    }

    async fn add_chat_tab(&self, chat_id: &str, tab: &NewTab) -> Result<()> {
        Ok(Pins::new(self.session()).add_tab(chat_id, tab).await?)
    }

    async fn add_channel_tab(
        &self,
        team_id: &str,
        channel_id: &str,
        tab: &NewTab,
    ) -> Result<Option<String>> {
        let content = tab.target.content();
        Ok(Graph::add_channel_tab(
            self,
            team_id,
            channel_id,
            &tab.name,
            &content.app_id,
            content.entity_id,
            content.url,
        )
        .await?)
    }

    async fn rename_channel_tab(
        &self,
        team_id: &str,
        channel_id: &str,
        tab_id: &str,
        name: &str,
    ) -> Result<()> {
        Ok(Graph::rename_channel_tab(self, team_id, channel_id, tab_id, name).await?)
    }

    async fn remove_channel_tab(
        &self,
        team_id: &str,
        channel_id: &str,
        tab_id: &str,
    ) -> Result<()> {
        Ok(Graph::remove_channel_tab(self, team_id, channel_id, tab_id).await?)
    }

    async fn rename_chat_tab(&self, chat_id: &str, tab_id: &str, name: &str) -> Result<()> {
        let pins = Pins::new(self.session());
        Ok(pins.rename_tab(chat_id, tab_id, name).await?)
    }

    async fn remove_chat_tab(&self, chat_id: &str, tab_id: &str) -> Result<()> {
        let pins = Pins::new(self.session());
        Ok(pins.remove_tab(chat_id, tab_id).await?)
    }

    async fn channel_pinned_posts(
        &self,
        team_thread_id: &str,
        channel_id: &str,
    ) -> Result<Vec<PinnedMessage>> {
        Ok(Pins::with_skype_token(self.session())
            .channel_pinned_posts(team_thread_id, channel_id)
            .await?)
    }

    async fn set_post_pinned(
        &self,
        team_thread_id: &str,
        channel_id: &str,
        post_id: &str,
        pinned: bool,
    ) -> Result<()> {
        Ok(Pins::with_skype_token(self.session())
            .set_post_pinned(team_thread_id, channel_id, post_id, pinned)
            .await?)
    }

    async fn activity_feed(&self) -> Result<ActivitySnapshot> {
        Ok(ActivityFeed::new(self.session()).snapshot().await?)
    }

    async fn mark_activity_read(&self, message_id: &str) -> Result<()> {
        Ok(ActivityFeed::new(self.session())
            .mark_read(message_id)
            .await?)
    }

    async fn mark_activity_unread(&self, message_id: &str) -> Result<()> {
        Ok(ActivityFeed::new(self.session())
            .mark_unread(message_id)
            .await?)
    }

    async fn remove_activity(&self, message_id: &str) -> Result<()> {
        Ok(ActivityFeed::new(self.session()).remove(message_id).await?)
    }

    async fn mark_all_activity_read(&self, now_ms: i64) -> Result<()> {
        Ok(ActivityFeed::new(self.session())
            .mark_all_read(now_ms)
            .await?)
    }

    async fn app_consumption_horizon(&self) -> Result<AppConsumptionHorizon> {
        let properties = UserSettings::new(self.session()).properties().await?;
        Ok(parse_app_consumption_horizon(&properties))
    }

    async fn mark_all_channels_read(&self, now_ms: i64) -> Result<AppConsumptionHorizon> {
        Ok(UserSettings::new(self.session())
            .mark_all_channels_read(now_ms)
            .await?)
    }

    async fn chat_apps(&self, chat_id: &str) -> Result<Vec<ChatApp>> {
        Ok(CardActions::new(self.session()).chat_apps(chat_id).await?)
    }

    async fn panel_apps(&self, chat_id: &str) -> Result<Vec<PanelApp>> {
        Ok(CardActions::new(self.session()).panel_apps(chat_id).await?)
    }

    async fn meeting_catalog(&self) -> Result<Vec<TabApp>> {
        Ok(CardActions::new(self.session()).meeting_catalog().await?)
    }

    async fn tab_apps(&self, chat_id: &str) -> Result<Vec<TabApp>> {
        Ok(CardActions::new(self.session()).tab_apps(chat_id).await?)
    }

    async fn add_app(&self, chat_id: &str, definition: &serde_json::Value) -> Result<()> {
        Ok(CardActions::new(self.session())
            .add_app(chat_id, definition)
            .await?)
    }

    async fn installed_apps(&self, chat_id: &str) -> Result<Vec<ChatApp>> {
        Ok(CardActions::new(self.session())
            .installed_apps(chat_id)
            .await?)
    }

    async fn app_has_permission(&self, chat_id: &str, app_id: &str, name: &str) -> Result<bool> {
        Ok(CardActions::new(self.session())
            .has_permission(chat_id, app_id, name)
            .await?)
    }

    async fn live_share(
        &self,
        place: &LiveSharePlace,
        request: &LiveShareRequest,
    ) -> Result<serde_json::Value> {
        Ok(LiveShare::new(self.session()).ask(place, request).await?)
    }

    async fn remove_app(&self, chat_id: &str, app_id: &str) -> Result<()> {
        Ok(CardActions::new(self.session())
            .remove_app(chat_id, app_id)
            .await?)
    }

    async fn app_tabs(&self, chat_id: &str) -> Result<Vec<AppTabPage>> {
        Ok(Pins::new(self.session()).app_tabs(chat_id).await?)
    }

    async fn remove_chat_agent(&self, chat_id: &str, bot_id: &str) -> Result<()> {
        Ok(CardActions::new(self.session())
            .remove_bot_app(chat_id, bot_id)
            .await?)
    }

    async fn team_apps(&self, team_thread_id: &str) -> Result<Vec<ChatApp>> {
        Ok(CardActions::new(self.session())
            .team_apps(team_thread_id)
            .await?)
    }

    async fn user_apps(&self) -> Result<Vec<ChatApp>> {
        Ok(CardActions::new(self.session()).user_apps().await?)
    }

    async fn workflow_templates(&self, place: &WorkflowPlace) -> Result<WorkflowTemplates> {
        Ok(chatsvc::Workflows::new(self.session())
            .templates(place)
            .await?)
    }

    async fn invoke_card(&self, invoke: InvokeRequest) -> Result<InvokeResponse> {
        Ok(CardActions::new(self.session()).invoke(invoke).await?)
    }

    async fn ask_extension(&self, invoke: InvokeRequest) -> Result<ExtensionAnswer> {
        Ok(CardActions::new(self.session())
            .ask_extension(invoke)
            .await?)
    }

    async fn message_links(
        &self,
        conversation: &ConversationRef,
        page_size: usize,
    ) -> Result<Vec<MessageLinks>> {
        Ok(Messages::new(self.session())
            .list_message_links(conversation, page_size)
            .await?)
    }

    async fn message_emotions(
        &self,
        conversation: &ConversationRef,
        newest_message_id: &str,
        page_size: usize,
    ) -> Result<Vec<MessageEmotions>> {
        Ok(Messages::new(self.session())
            .message_emotions(
                &conversation.conversation_id(),
                newest_message_id,
                page_size,
            )
            .await?)
    }

    async fn channel_feed(
        &self,
        team_thread_id: &str,
        channel_id: &str,
    ) -> Result<chatsvc::ChannelFeed> {
        Ok(Pins::new(self.session())
            .channel_feed(team_thread_id, channel_id)
            .await?)
    }

    async fn rc_list(&self, channel_id: &str, since_ms: i64) -> Result<chatsvc::RcList> {
        Ok(Messages::new(self.session())
            .rc_list(channel_id, since_ms)
            .await?)
    }

    async fn set_message_links(&self, target: &MessageTarget, links_json: &str) -> Result<()> {
        Ok(Messages::new(self.session())
            .set_links(&conversation_ref(target), target.message_id(), links_json)
            .await?)
    }

    async fn link_info(&self, url: &str) -> Result<LinkInfo> {
        Ok(Messages::new(self.session()).link_info(url).await?)
    }

    async fn message_languages(
        &self,
        conversation: &ConversationRef,
        page_size: usize,
    ) -> Result<Vec<MessageLanguage>> {
        Ok(Messages::new(self.session())
            .list_language_stamps(conversation, page_size)
            .await?)
    }

    async fn copilot_licence(&self) -> Result<Option<bool>> {
        Ok(chatsvc::endpoints::copilot_licence(self.session()).await)
    }

    async fn ask_copilot(&self, ask: &CopilotAsk) -> Result<String> {
        Ok(Copilot::new(self.session()).ask(ask).await?)
    }

    async fn rewrite_draft(&self, rewrite: &ComposeRewrite) -> Result<String> {
        Ok(ComposeCopilot::new(self.session()).rewrite(rewrite).await?)
    }

    async fn translate_chat_messages(
        &self,
        chat_id: &str,
        to_language: &str,
        messages: &[TranslateRequest],
        trigger: &TranslationTrigger,
    ) -> Result<Vec<Translation>> {
        Ok(Translator::new(self.session())
            .translate_chat(chat_id, to_language, messages, trigger)
            .await?)
    }

    async fn translate_channel_messages(
        &self,
        team_id: &str,
        channel_id: &str,
        root_id: &str,
        to_language: &str,
        messages: &[TranslateRequest],
        trigger: &TranslationTrigger,
    ) -> Result<Vec<Translation>> {
        Ok(Translator::new(self.session())
            .translate_channel(team_id, channel_id, root_id, to_language, messages, trigger)
            .await?)
    }

    async fn translation_languages(&self, locale: &str) -> Result<Vec<Language>> {
        Ok(Translator::new(self.session()).languages(locale).await?)
    }

    async fn language_settings(&self) -> Result<LanguageSettings> {
        Ok(LanguageSettingsClient::new(self.session()).read().await?)
    }

    async fn workplace_policy(&self) -> Result<WorkplacePolicy> {
        Ok(LanguageSettingsClient::new(self.session())
            .read_workplace_policy()
            .await?)
    }

    async fn recording_policy(&self) -> Result<RecordingPolicy> {
        Ok(LanguageSettingsClient::new(self.session())
            .read_recording_policy()
            .await?)
    }

    async fn priority_contacts(&self) -> Result<Vec<String>> {
        Ok(chatsvc::list_priority_contacts(self.session()).await?)
    }

    async fn accept_chat_person(&self, user_id: &str) -> Result<()> {
        Ok(ChatRequests::new(self.session())
            .accept_person(user_id)
            .await?)
    }

    async fn accept_group_chat(&self, chat_id: &str, own_user_id: &str) -> Result<()> {
        Ok(ChatRequests::new(self.session())
            .accept_group(chat_id, own_user_id)
            .await?)
    }

    async fn set_person_blocked(&self, user_id: &str, blocked: bool) -> Result<()> {
        let requests = ChatRequests::new(self.session());
        if blocked {
            Ok(requests.block(user_id).await?)
        } else {
            Ok(requests.unblock(user_id).await?)
        }
    }

    async fn set_priority_contact(&self, user_id: &str, priority: bool) -> Result<()> {
        Ok(ChatRequests::new(self.session())
            .set_priority_contact(user_id, priority)
            .await?)
    }

    async fn blocked_people(&self) -> Result<Vec<String>> {
        Ok(ChatRequests::new(self.session()).blocked().await?)
    }

    async fn safe_links_policy(&self) -> Result<SafeLinksPolicy> {
        Ok(SafeLinksClient::new(self.session())
            .await
            .read_policy()
            .await?)
    }

    async fn messaging_policy(&self) -> Result<MessagingPolicy> {
        Ok(LanguageSettingsClient::new(self.session())
            .messaging_policy()
            .await?)
    }

    async fn storyline_policy(&self) -> Result<StorylinePolicy> {
        Ok(LanguageSettingsClient::new(self.session())
            .read_storyline_policy()
            .await?)
    }

    async fn allow_paste_internet_image(&self) -> Result<bool> {
        Ok(LanguageSettingsClient::new(self.session())
            .read_allow_paste_internet_image()
            .await?)
    }

    async fn patch_language_settings(&self, patch: serde_json::Value) -> Result<()> {
        Ok(LanguageSettingsClient::new(self.session())
            .patch(patch)
            .await?)
    }

    async fn followed_people(&self) -> Result<Vec<chatsvc::followed_people::FollowedContact>> {
        Ok(
            chatsvc::followed_people::FollowedPeople::new(self.session())
                .list()
                .await?,
        )
    }

    async fn set_followed(&self, user_id: &str, tenant_id: &str, follow: bool) -> Result<()> {
        let people = chatsvc::followed_people::FollowedPeople::new(self.session());
        Ok(match follow {
            true => people.follow(user_id, tenant_id).await?,
            false => people.unfollow(user_id).await?,
        })
    }

    async fn sound_settings(&self) -> Result<SoundSettings> {
        Ok(SoundSettingsClient::new(self.session()).read().await?)
    }

    async fn chat_settings(&self) -> Result<ChatSettingsDocument> {
        Ok(ChatSettingsClient::new(self.session()).read().await?)
    }

    async fn app_bar_pinned(&self) -> Result<Vec<PinnedApp>> {
        Ok(AppBarClient::new(self.session()).pinned_apps().await?)
    }

    async fn app_bar_pinned_strict(&self) -> Result<Vec<PinnedApp>> {
        Ok(AppBarClient::new(self.session())
            .pinned_apps_strict()
            .await?)
    }

    async fn last_used_apps(&self) -> Result<Vec<String>> {
        let usage = AppBarClient::new(self.session()).app_usage().await?;
        Ok(usage.last_used())
    }

    async fn note_app_use(&self, app_id: &str) -> Result<()> {
        AppBarClient::new(self.session())
            .note_app_use(app_id, Utc::now())
            .await?;
        Ok(())
    }

    async fn personal_apps(&self) -> Result<(Vec<PersonalApp>, Vec<PinnedApp>)> {
        Ok(AppBarClient::new(self.session()).personal_apps().await?)
    }

    async fn can_pin_apps(&self) -> Result<bool> {
        Ok(AppBarClient::new(self.session()).can_pin_apps().await?)
    }

    async fn save_app_bar_pinned(&self, apps: &[PinnedApp]) -> Result<()> {
        Ok(AppBarClient::new(self.session())
            .save_pinned_apps(apps)
            .await?)
    }

    async fn save_chat_setting(&self, change: ChatSettingChange) -> Result<ChatSettingsDocument> {
        Ok(ChatSettingsClient::new(self.session())
            .write(change)
            .await?)
    }

    async fn set_chat_notifications(
        &self,
        chat_id: &str,
        current_settings: Option<&str>,
        mode: ChatNotificationMode,
        desktop: DesktopNotifications,
    ) -> Result<ChatNotificationWrite> {
        Ok(Conversations::new(self.session())
            .set_chat_notifications(chat_id, current_settings, mode, desktop)
            .await?)
    }

    async fn save_sound_settings(
        &self,
        user_mri: &str,
        previous: &SoundSettings,
        updated: &SoundSettings,
    ) -> Result<()> {
        Ok(SoundSettingsClient::new(self.session())
            .write(user_mri, previous, updated)
            .await?)
    }

    async fn search_gifs(&self, query: &str, language: &str) -> Result<Vec<Gif>> {
        Ok(Gifs::new(self.session()).search(query, language).await?)
    }

    async fn my_tenant_id(&self) -> Result<String> {
        if let Some(tenant) = self.session().tenant() {
            return Ok(tenant.to_owned());
        }
        let tenants = chatsvc::list_tenants(self.session()).await?;
        // A member of several tenants: the home one knows the account under its home id. A
        // failed read is an error, not a guess: the engine keeps the answer for good.
        let home_user_id = if chatsvc::home_is_ambiguous(&tenants) {
            Some(Graph::me(self).await?.id)
        } else {
            None
        };
        chatsvc::settle_home(tenants, home_user_id.as_deref())
            .into_iter()
            .find(|tenant| tenant.home)
            .map(|tenant| tenant.id)
            .ok_or(Error::Unsupported("an account without a home tenant"))
    }

    async fn server_search_init(
        &self,
        identity: &SearchIdentity,
        search_session: &SearchSession,
    ) -> Result<()> {
        Ok(SubstrateSearch::new(self.session(), identity.clone())
            .init(search_session)
            .await?)
    }

    async fn server_suggestions(
        &self,
        identity: &SearchIdentity,
        search_session: &SearchSession,
        text: &str,
    ) -> Result<Suggestions> {
        Ok(SubstrateSearch::new(self.session(), identity.clone())
            .suggestions(search_session, text)
            .await?)
    }

    async fn server_query(
        &self,
        identity: &SearchIdentity,
        search_session: &SearchSession,
        request: &QueryRequest,
    ) -> Result<QueryResults> {
        Ok(SubstrateSearch::new(self.session(), identity.clone())
            .query(search_session, request)
            .await?)
    }

    async fn create_scheduled(
        &self,
        inner_thread_id: &str,
        html: &str,
        properties: &serde_json::Value,
        send_at: DateTime<Utc>,
        display_name: &str,
    ) -> Result<ScheduledDraft> {
        Ok(ScheduledDrafts::new(self.session())
            .create(inner_thread_id, html, properties, send_at, display_name)
            .await?)
    }

    async fn scheduled_drafts(&self) -> Result<Vec<ScheduledDraft>> {
        Ok(ScheduledDrafts::new(self.session()).list().await?)
    }

    async fn draft_list(&self) -> Result<DraftList> {
        Ok(ScheduledDrafts::new(self.session())
            .list_all_at(Utc::now())
            .await?)
    }

    async fn save_compose_draft(
        &self,
        inner_thread_id: &str,
        content: &str,
        properties: &serde_json::Value,
        display_name: &str,
        client_message_id: &str,
        draft_id: Option<&str>,
    ) -> Result<()> {
        Ok(ScheduledDrafts::new(self.session())
            .save_compose(
                inner_thread_id,
                content,
                properties,
                display_name,
                client_message_id,
                draft_id,
            )
            .await?)
    }

    async fn update_scheduled(
        &self,
        draft: &ScheduledDraft,
        html: &str,
        properties: &serde_json::Value,
        display_name: &str,
    ) -> Result<ScheduledDraft> {
        Ok(ScheduledDrafts::new(self.session())
            .update(draft, html, properties, display_name)
            .await?)
    }

    async fn cancel_scheduled(&self, draft_id: &str) -> Result<()> {
        Ok(ScheduledDrafts::new(self.session())
            .cancel(draft_id)
            .await?)
    }
}

async fn one_on_one_chat(
    graph: &Graph,
    chat_id: &str,
    my_user_id: &str,
    user_id: &str,
) -> Result<Chat> {
    let mut pair = [my_user_id.to_owned(), user_id.to_owned()];
    pair.sort();
    NativeChats::new(graph.session())
        .created_chat(chat_id, "oneOnOne", None, &pair)
        .await
}

fn chatsvc_conversation(target: &MessageTarget) -> Option<ConversationRef> {
    match target {
        MessageTarget::Chat { .. } => CHATSVC_CHAT_WRITES.then(|| conversation_ref(target)),
        MessageTarget::Channel { .. } => Some(conversation_ref(target)),
    }
}

fn conversation_ref(target: &MessageTarget) -> ConversationRef {
    match target {
        MessageTarget::Chat { chat_id, .. } => ConversationRef::chat(chat_id),
        MessageTarget::Channel {
            channel_id,
            root_id: None,
            ..
        } => ConversationRef::channel_root(channel_id),
        MessageTarget::Channel {
            channel_id,
            root_id: Some(root_id),
            ..
        } => ConversationRef::channel_reply(channel_id, root_id),
    }
}

impl From<graph::Page<Message>> for RemotePage {
    fn from(page: graph::Page<Message>) -> Self {
        RemotePage {
            items: page.items,
            next_link: page.next_link,
            older_unfollowed: false,
            oldest_at: None,
        }
    }
}

impl From<graph::Page<Message>> for DeltaPage {
    fn from(page: graph::Page<Message>) -> Self {
        DeltaPage {
            items: page.items,
            next_link: page.next_link,
            delta_link: page.delta_link,
        }
    }
}

impl From<graph::Page<Chat>> for ChatsPage {
    fn from(page: graph::Page<Chat>) -> Self {
        ChatsPage {
            items: page.items,
            next_link: page.next_link,
            sorted_from: None,
            sorted_down_to: None,
        }
    }
}

/// HTTP 400 and 404 on a mail lookup mean the address is not in the directory.
/// A 401, a 5xx, or a transport failure is a real search error.
fn directory_address_unknown(error: &graph::Error) -> bool {
    matches!(
        error,
        graph::Error::Session(session::Error::Api {
            status: 400 | 404,
            ..
        })
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn folder_remote_page_transport_refuses_before_reading() {
        struct NoReads;
        impl session::Transport for NoReads {
            fn check(&self) -> session::BoxFuture<'_, session::Result<()>> {
                Box::pin(async { Ok(()) })
            }
            fn open(
                &self,
                _: session::App,
                _: bool,
            ) -> session::BoxFuture<'_, session::Result<Option<session::OpenedTab>>> {
                panic!("no remote read")
            }
            fn wake(&self, _: session::App) -> session::BoxFuture<'_, session::Result<()>> {
                panic!("no wake")
            }
            fn diagnose(
                &self,
                _: &'static [session::App],
            ) -> session::BoxFuture<'_, session::Result<session::Diagnosis>> {
                panic!("no diagnosis")
            }
        }
        let session = session::Session::with_transport(
            std::sync::Arc::new(NoReads),
            session::SessionConfig {
                native_http: false,
                ..session::SessionConfig::default()
            },
        )
        .await
        .unwrap();
        let graph = Graph::new(session);
        assert!(!Remote::can_attempt_folder_download(&graph));
        assert!(!Remote::can_attempt_access_overview(&graph));
        let parent = DriveFolder {
            drive_id: "b!drive".into(),
            item_id: "parent".into(),
        };
        let entry: DriveEntry = serde_json::from_value(serde_json::json!({
            "id": "folder", "name": "Archive", "folder": {}, "eTag": "v1",
            "parentReference": { "driveId": "b!drive", "id": "parent" }
        }))
        .unwrap();
        assert!(matches!(
            Remote::prepare_folder_download(&graph, &parent, &entry, &AtomicBool::new(false)).await,
            Err(FolderDownloadApiError::Unsupported)
        ));
        assert!(matches!(
            Remote::library_access_overview(
                &graph,
                &parent,
                &entry,
                (0, 0),
                &AtomicBool::new(false)
            )
            .await,
            Err(session::AccessOverviewError::Unsupported)
        ));
    }

    #[test]
    fn only_a_missing_address_is_an_unknown_directory() {
        let missing = graph::Error::Session(session::Error::api(
            404,
            "https://graph.test/users",
            serde_json::json!({}),
        ));
        let invalid = graph::Error::Session(session::Error::api(
            400,
            "https://graph.test/users",
            serde_json::json!({}),
        ));
        let denied = graph::Error::Session(session::Error::api(
            401,
            "https://graph.test/users",
            serde_json::json!({}),
        ));
        assert!(directory_address_unknown(&missing));
        assert!(directory_address_unknown(&invalid));
        assert!(!directory_address_unknown(&denied));
        assert!(!directory_address_unknown(&graph::Error::NotAMember));
    }

    #[test]
    fn channel_targets_route_to_chatsvc() {
        let root = MessageTarget::channel("t", "19:c@thread.tacv2", "m1", None);
        let reply = MessageTarget::channel("t", "19:c@thread.tacv2", "r1", Some("m1"));
        assert_eq!(
            chatsvc_conversation(&root),
            Some(ConversationRef::channel_root("19:c@thread.tacv2"))
        );
        assert_eq!(
            chatsvc_conversation(&reply),
            Some(ConversationRef::channel_reply("19:c@thread.tacv2", "m1"))
        );
    }

    #[test]
    fn reactions_reach_chats_regardless_of_the_feature_switch() {
        let chat = MessageTarget::chat("19:a@thread.v2", "m1");
        assert_eq!(
            conversation_ref(&chat),
            ConversationRef::chat("19:a@thread.v2")
        );
    }

    #[test]
    fn chats_follow_the_feature_switch() {
        let chat = MessageTarget::chat("19:a@thread.v2", "m1");
        assert_eq!(chatsvc_conversation(&chat).is_some(), CHATSVC_CHAT_WRITES);
    }
}
