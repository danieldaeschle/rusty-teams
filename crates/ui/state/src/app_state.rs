use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex, Weak, atomic::AtomicBool};
use std::time::Instant;

use chatsvc::custom_emojis::CustomEmojis;
use chatsvc::{
    Confirmed, PresenceUpdate, Realtime, RealtimeConfig, RealtimeEvent, StatusKind, TypingEvent,
};
use chrono::{DateTime, Utc};
use gpui_kit::*;
use store::account::Account;
use store::{ChatRecord, Sidebar, SidebarTeam, Store};
use teams_core::{
    Activity, Availability, ChatApp, ChatSection, ChatSectionSettings, CoreEvent, ImageRef,
    PinnedMessage, PresenceStatus, ScheduledDraft, is_notes_chat,
};

use crate::backend::{BackendEvent, ConnectionState, Engine, LiveState};
use crate::browser_control::BrowserControl;
use crate::browser_sign_in::BrowserSignInState;
use crate::call::{ActiveCall, CallLauncher, CallMedia, MissedCall, Rings};
use crate::card_state::{CardState, TaskDialogState};
use crate::data::{self, Directory};
use crate::forward_selection::ForwardSelection;
use crate::image_view_gallery::MediaViewerRequest;
use crate::local_previews::{LocalPreview, load_local_previews};
use crate::message_actions::{ForwardRequest, SavedSet};
use crate::notice::Notice;
use crate::notify::LateArrivals;
use crate::presence_link::LinkSignal;
use crate::profile_state::{ProfileCache, ProfileRequest};
use crate::sidebar_model::name_general_channels;
use crate::translation::TranslationState;
use crate::typing::TypingState;
use crate::work_sign_out::WorkSignOut;
use app_base::diagnostics::SessionDiagnostics;
use calling::meeting::LiveMeeting;

const COLLAPSED_META_KEY: &str = "ui.collapsed_sections";
const RECENT_MESSAGES_FOR_TYPING: usize = 5;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum QuickView {
    Mentions,
    Drafts,
    Saved,
    Reminders,
}

impl QuickView {
    pub fn title(self) -> String {
        match self {
            QuickView::Mentions => app_base::ui_locale::tr("sidebar.quick_view.mentions"),
            QuickView::Drafts => app_base::ui_locale::tr("sidebar.quick_view.drafts"),
            QuickView::Saved => app_base::ui_locale::tr("sidebar.quick_view.saved"),
            QuickView::Reminders => app_base::ui_locale::tr("sidebar.quick_view.reminders"),
        }
    }

    pub fn empty_text(self) -> String {
        match self {
            QuickView::Mentions => app_base::ui_locale::tr("sidebar.quick_view.mentions_empty"),
            QuickView::Drafts => app_base::ui_locale::tr("sidebar.quick_view.drafts_empty"),
            QuickView::Saved => app_base::ui_locale::tr("sidebar.quick_view.saved_empty"),
            QuickView::Reminders => app_base::ui_locale::tr("sidebar.quick_view.reminders_empty"),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Selection {
    Chat(String),
    Channel(String),
}

impl Selection {
    pub fn conversation_id(&self) -> &str {
        match self {
            Selection::Chat(id) | Selection::Channel(id) => id,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MessageJump {
    pub selection: Selection,
    pub message_id: String,
    pub root_message_id: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CaptionLine {
    /// The chat of the meeting.
    pub thread: String,
    pub call_id: u64,
    pub caption_id: String,
    pub speaker: String,
    pub text: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CalendarRequest {
    /// The connection came back.
    CameOnline,
    /// The agenda was polled, whether or not it changed.
    AgendaPolled,
    /// Something changed the calendar on the server.
    Refresh,
    /// The first day of the week may have moved.
    WeekStart,
    Open,
    Close,
    /// Another dialog opens over the calendar.
    DropPeekTarget,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct NewChatStart {
    pub people: Vec<store::MemberRecord>,
    pub group_name: Option<String>,
    /// For the compose box. Nothing is sent.
    pub text: Option<String>,
}

/// What notifications would say about messages that arrived together.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MessagesInFront {
    pub conversation_id: String,
    pub newest_id: String,
    /// One line for each message, the oldest first.
    pub words: String,
}

#[derive(Debug, Clone)]
pub enum AppEvent {
    Sidebar,
    SyncProgress,
    Activity,
    Selection,
    /// A document was opened inside the main window.
    Document,
    /// The channel already open was picked again in the sidebar: its posts show again.
    ChannelPicked(String),
    ChatRekeyed {
        old_id: String,
        new_id: String,
        kept_target_draft: bool,
    },
    Messages(String),
    /// New messages that have no notification, because their conversation is in front.
    MessagesInFront(MessagesInFront),
    Images(Vec<String>),
    CustomEmoji,
    Jump,
    /// The user asked for the selected conversation or a new chat: the main window comes to the front and a
    /// page that covers it closes.
    ShowConversation,
    Status,
    Directory,
    Cards(String),
    TaskDialog,
    /// An app made a card for the message box that asked for it.
    AppCard {
        run: Box<crate::app_commands::CommandRun>,
        card: teams_core::OutgoingCard,
    },
    Typing,
    LocalPreviews,
    /// Drafts from another Teams client replaced local ones.
    StoredDrafts,
    /// A failed notification reply was saved to a draft; an open composer with pending edits absorbs it.
    UnsentReplySaved {
        draft_key: String,
        text: String,
    },
    Outbox {
        conversation_id: String,
        posted: Option<crate::outbox::ResentMessage>,
    },
    Scheduled,
    Pins(String),
    /// Teams suggests other answers in this chat.
    SuggestedReplies(String),
    Saved,
    /// A local message reminder was set, removed or came due.
    Reminders,
    /// A local message reminder came due: the notification center shows it.
    ReminderDue(store::ReminderRecord),
    /// Download entries or their progress changed.
    Downloads,
    CallHistory,
    Translation,
    Spellcheck,
    Forward,
    ForwardSelection,
    MediaViewer {
        window: WindowId,
        video: bool,
    },
    StatusMessage,
    /// Live updates were missed since this time, and the chat list was read after it. `quiet`:
    /// nothing is known to be lost, the messages are only looked for.
    MissedUpdates {
        since: DateTime<Utc>,
        quiet: bool,
    },
    /// The session is there and `engine` is set.
    EngineReady,
    PersonalSessionChanged,
    /// A caption line of the running call was said or changed.
    Caption(CaptionLine),
    CaptionsEnded {
        thread: String,
        call_id: u64,
    },
    /// For the calendar of this org, which lives above this crate.
    Calendar(CalendarRequest),
    /// The `teams` command changed the notification settings of this device.
    DeviceSettings(Box<crate::notify::rules::Settings>),
    /// The `teams` command ticks or unticks one of the other Outlook calendars.
    ShowCalendar {
        calendar_id: String,
        shown: bool,
    },
    Settings(crate::settings_section::SettingsSection),
    Profile,
    /// The Organization page opened, changed its focus person or closed.
    Organization,
    /// The page with the saved contacts opened or closed, or its list changed.
    Contacts,
    /// Somebody clicked a source in the answer of a bot.
    Citation,
    Call,
    Ring,
    LiveMeeting,
    MissedCall(MissedCall),
    MeetingReminder,
    MeetingChime,
    CallTone(chatsvc::sounds::CallTone),
    SoundSettings,
    ChatSettings,
    StorylinePolicy,
    OpenStoryline {
        chat_id: String,
        sub_entity_id: Option<String>,
    },
    /// Activity asked for the recap of a meeting.
    OpenRecap(crate::app_page::RecapLink),
    RailOrder,
    FollowedStatus {
        user_id: String,
        text: String,
    },
    /// A new message in an org that is not open in this window.
    OrgMessage(crate::org_watch::OrgMessage),
    /// For the window: show another org, or leave a refused one.
    Org(crate::org_actions::OrgRequest),
    /// User-visible state changed and no more specific event applies.
    /// Prefer [`AppState::changed`]. Plain `notify` stays for presence, typing,
    /// and call timers/chrome (call windows still observe those).
    Refresh,
}

/// An email typed at the cold-start prompt that starts in the work window, while another work
/// account is signed in there.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ColdStartAccountChange {
    pub typed: String,
    pub signed_in: String,
}

#[derive(Debug, Clone, Copy, Default)]
pub struct Mode {
    pub demo: bool,
    pub read_only: bool,
    /// Nobody sits in front of this start: no window, no calls, no status of its own.
    pub no_window: bool,
    pub demo_sync: Option<std::time::Duration>,
    /// Active Teams product path (ADR 0031). Default is work.
    pub context: crate::account_context::TeamsContext,
    /// Cold start (ADR 0031): no persisted account context and no existing Work browser
    /// profile yet. No browser/backend has started; the splash shows an email prompt
    /// instead (`ColdStartEmailPrompt`).
    pub needs_email_prompt: bool,
    /// The demo downloads the public Teams emoticons; tests leave it off and never touch the network.
    pub demo_downloads: bool,
}

impl Mode {
    pub fn capabilities(self) -> crate::capabilities::Capabilities {
        crate::capabilities::Capabilities::for_context(self.context)
    }
}

/// The WebView2 data folder of an account's embedded pages, and whether they sign in with the
/// Windows account. Equal to the sign-in host's: WebView2 allows one set of options per folder.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WebViewProfile {
    pub user_data_folder: std::path::PathBuf,
    pub os_sso: bool,
}

pub struct AppState {
    /// The account whose session this state shows: its folders, browser and keyring entries.
    pub account: Account,
    /// The cache the `--database` flag names. Such a run is not held to one instance per account.
    pub database: Option<std::path::PathBuf>,
    /// The account's log, call reports, call dumps and support packages.
    pub diagnostics: SessionDiagnostics,
    /// The session's sign-in browser: managed Chrome or Firefox on Linux and macOS, WebView2
    /// on Windows. `--endpoint` and the demo have none.
    pub browser: Option<Arc<dyn BrowserControl>>,
    /// The session's WebView2 sign-in host, which also hosts task module dialogs.
    #[cfg(windows)]
    pub task_dialog_host: Option<Arc<webview::WebViewTransport>>,
    /// For pages inside the app, such as documents and the video player. Windows only.
    pub web_pages: Option<WebViewProfile>,
    /// One relaunch per session: the sync and realtime loops can both ask for one before
    /// `cx.quit()` runs, and two children would race for the same WebView2 profile.
    relaunching: bool,
    /// Set while the cold-start prompt has to ask: the typed email starts in the work window, and
    /// another account is signed in there. The prompt takes it.
    pub cold_start_account_change: Option<ColdStartAccountChange>,
    pub store: Arc<Store>,
    pub engine: Option<Arc<Engine>>,
    pub custom_emoji: Vec<String>,
    /// The pictures an earlier run saved, drawn while nobody can download. Nothing saved until the app
    /// names the account's folder.
    pub saved_pictures: crate::saved_pictures::SavedPictures,
    /// Pictures asked for while [`Self::saved_pictures`] is being read, by URL.
    pub(crate) waiting_for_saved_pictures: HashSet<String>,
    custom_emoji_next_request: Option<Instant>,
    custom_emoji_task: Option<Task<()>>,
    custom_emoji_deferred: bool,
    /// A picker opened while the saved pictures are read; their custom emoji are offered once it ends.
    offering_saved_custom_emoji: bool,
    /// False after the custom emoji list failed to save, so the next fetch saves it even unchanged.
    custom_emoji_saved: bool,
    /// Who added the emoji of the organization and when, by key.
    pub(crate) emoji_origins: std::collections::HashMap<String, crate::org_emoji::EmojiOrigin>,
    pub(crate) may_add_emoji: bool,
    pub(crate) may_delete_emoji: bool,
    presence_refresh_task: Option<Task<()>>,
    /// Personal Teams Free page-fetch session (ADR 0031); set once personal sync connects.
    pub personal_session: Option<session::Session>,
    pub(crate) personal_chat_settings_lock: std::sync::Arc<tokio::sync::Mutex<()>>,
    skin_tone_save_generation: u64,
    skin_tone_saves_in_flight: usize,
    confirmed_skin_tone: Option<u8>,
    pub(crate) personal_chat_setting_generations: std::collections::HashMap<&'static str, u64>,
    pub(crate) personal_chat_setting_completions: std::collections::HashMap<&'static str, u64>,
    pub(crate) personal_chat_setting_in_flight: std::collections::HashMap<&'static str, usize>,
    pub(crate) confirmed_personal_chat_settings:
        std::collections::HashMap<&'static str, Option<serde_json::Value>>,
    chat_section_generation: u64,
    pending_chat_sections: std::collections::HashMap<ChatSection, (u64, bool)>,
    /// The personal realtime client is started once, on the first successful PersonalSession event.
    personal_realtime_started: bool,
    /// Bumped when a personal session is withdrawn, so an old realtime receiver cannot apply later.
    pub(crate) personal_realtime_generation: u64,
    personal_activity: Option<crate::backend::PersonalActivity>,
    personal_sync_wake: Option<Arc<tokio::sync::Notify>>,
    pub(crate) personal_presence: crate::own_status::PersonalPresence,
    /// Receipts awaiting the personal transport; retried on the next open or session reconnect.
    pub(crate) pending_receipts: Arc<Mutex<HashMap<String, String>>>,
    /// Per-chat lock so personal read and mark-unread writes cannot interleave on the server.
    pub(crate) personal_mark_turns: Arc<Mutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>>,
    pub(crate) work_read_marks: crate::read_receipt::WorkReadMarks,
    pub(crate) account_settings_failed: bool,
    pub sidebar: Sidebar,
    /// Where the user is an owner or a moderator.
    pub moderated_channels: HashSet<String>,
    /// The General channels that say before a post how many people it reaches.
    pub warning_channels: HashMap<String, usize>,
    pub selection: Option<Selection>,
    pub late_arrivals: LateArrivals,
    pub acked_urgent: std::collections::HashSet<String>,
    pub new_chat: bool,
    /// A new chat that was left waits, so the list shows its row.
    pub new_chat_kept: bool,
    /// The open new chat closes without being kept.
    pub new_chat_discarded: bool,
    /// What the New chat page starts with, taken by the view that shows it.
    pub new_chat_start: NewChatStart,
    /// Group chats whose new picture is being sent: a second one waits, or the older could land last.
    pub(crate) pictures_in_flight: HashSet<String>,
    /// A resend of the outbox runs: a second Engine or PersonalSession event would send its rows again.
    pub(crate) outbox_resending: bool,
    /// Compose still owns these outbox rows. A resend must not post a copied row while that send
    /// can still succeed and delete it.
    pub(crate) outbox_compose: Arc<Mutex<HashSet<String>>>,
    /// A compose send left a row queued while a resend was running. Replay it when that pass ends.
    pub(crate) outbox_resend_again: bool,
    /// Rows compose released as still sending. The next resend takes them even when the cutoff
    /// falls in the same stored millisecond.
    pub(crate) outbox_replay_now: HashSet<String>,
    pub connection: ConnectionState,
    pub browser_sign_in: BrowserSignInState,
    pub sign_in_host: Option<String>,
    pub(crate) browser_restart: Option<crate::connection_banner::BrowserRestart>,
    pub(crate) browser_restart_countdown: Option<Task<()>>,
    pub(crate) login_ended: bool,
    pub live: LiveState,
    pub last_sync: Option<DateTime<Utc>>,
    /// Messages may have been missed, and no read of the chat list has made up for it yet. So at
    /// the start, until a read with live updates on: before that nobody tells of a new message.
    behind: bool,
    pub sync_progress: Option<crate::backend::SyncProgress>,
    pub mode: Mode,
    /// Copilot answered that this account may not write with it. Counts only while
    /// `copilot_licence` is unknown.
    pub copilot_refused: bool,
    /// Whether the licence includes Copilot: what Teams last said, `None` before it ever did.
    pub copilot_licence: Option<bool>,
    pub send_suggestions: crate::send_suggestion::SendSuggestions,
    pub directory: Directory,
    pub collapsed: HashSet<String>,
    pub expanded_lists: HashSet<String>,
    pub start_on_channels: bool,
    pub chat_list_width: crate::chat_list_width::ChatListWidth,
    /// The account's organizations and the one this window shows.
    pub orgs: app_base::orgs::Orgs,
    /// Chats with new messages per org that is not open, for the account menu badge.
    pub org_unread: HashMap<String, HashSet<String>>,
    /// Tenant ids of the other orgs that refuse to renew their session until the user signs in.
    pub org_sign_in: HashSet<String>,
    /// Other orgs whose live updates the proxy in front of the browser blocks.
    pub org_live_blocked: HashSet<String>,
    /// Tenant ids of guest orgs that removed the account; a later org list leaves them out.
    pub gone_orgs: HashSet<String>,
    /// Whether the window shows this state's org. The others stay loaded behind it.
    pub shown: bool,
    /// How often the user switched from this org to another one.
    pub(crate) times_left: usize,
    /// Cancel foreground library batches when the organization is left, even without a render.
    pub(crate) org_leave_cancellations: Vec<Weak<AtomicBool>>,
    /// Opens the account's guest orgs once the home org signed in; only the home org's state has it.
    pub org_opener: Option<crate::backend::OrgOpener>,
    /// Another loaded org holds the call: one call at a time across orgs, like Teams.
    pub call_elsewhere: bool,
    /// The call window comes to the front at its next check, also when it is open already.
    pub raise_call_window: bool,
    /// The keyboard should go to the bar of the own share.
    pub focus_share_bar: bool,
    /// A ringing call was accepted and is not there yet.
    pub answering: bool,
    /// When a call last stopped ringing or was answered.
    pub ring_ended: Option<std::time::Instant>,
    pub pending_jump: Option<MessageJump>,
    /// A message link waiting until a sync brings its conversation into the sidebar.
    pub pending_link: Option<crate::call::remote_command::PendingLink>,
    pub cards: CardState,
    pub task_dialog: Option<TaskDialogState>,
    /// Tells a dialog from the one before it: both can come from the same message.
    pub(crate) task_dialogs_opened: u64,
    /// An open URL dialog drawn in the main window (Windows, with WebView2).
    pub url_dialog: Option<crate::task_dialog::UrlDialogFrame>,
    /// The window whose shell draws `url_dialog`; its page is placed there.
    pub url_dialog_window: Option<AnyWindowHandle>,
    pub bot_apps: HashMap<String, Vec<ChatApp>>,
    pub bot_apps_pending: HashSet<String>,
    /// The apps with an action on a message by conversation, `None` while they are read.
    pub message_apps: HashMap<String, Option<Vec<ChatApp>>>,
    /// Empty while loading.
    pub user_apps: Option<Vec<ChatApp>>,
    pub notice: Option<Notice>,
    pub(crate) waiting_notices: Vec<Notice>,
    /// The last notice about a recording or transcript somebody started.
    pub(crate) capture_notice: Option<u64>,
    pub connection_banner: crate::connection_banner::BannerTiming,
    pub live_retry: Option<Arc<tokio::sync::Notify>>,
    pub notice_count: u64,
    pub followed_presence: Vec<crate::presence_follow::FollowedPerson>,
    pub dismissed_absence_notices: std::collections::HashSet<String>,
    pub followed_changes: Vec<(String, String)>,
    /// Chats marked as unread that stay so while they are open, here or in a window of their own.
    pub(crate) keep_unread: HashSet<String>,
    /// The chats with a request to mark them as unread on its way.
    pub(crate) unread_marks: HashMap<String, crate::chat_actions::UnreadMark>,
    /// The main window shows a page such as the calendar in place of the selected conversation.
    pub conversation_covered: bool,
    pub restorable_deletes: crate::restorable_deletes::RestorableDeletes,
    pub typing: TypingState,
    typing_timer_running: bool,
    pub(crate) saving_channel_layouts: HashSet<String>,
    pub(crate) sidebar_load: crate::sidebar_load::SidebarLoad,
    pub(crate) warm_chats: crate::warm_chats::WarmChats,
    pub(crate) warm_thread_states: crate::warm_thread_states::WarmThreadStates,
    pub local_previews: HashMap<String, LocalPreview>,
    pub quick_view: Option<QuickView>,
    /// The main window can show Office files and PDFs itself.
    pub shows_documents: bool,
    pub document: Option<crate::documents::OpenPage>,
    pub app_page: Option<crate::app_page::AppPage>,
    pub(crate) app_pages_opened: u64,
    pub manage_team: Option<crate::manage_team::ManageTeam>,
    pub manage_channel: Option<crate::manage_channel::ManageChannel>,
    pub manage_channel_saving: std::collections::BTreeSet<String>,
    pub(crate) channel_about: Option<crate::channel_about::ChannelAbout>,
    pub join_teams: Option<crate::join_teams::JoinTeams>,
    pub page_news: crate::page_news::RecentNews,
    pub all_teams: Option<crate::all_teams::AllTeams>,
    /// `None` when the organization does not let the user create teams, or did not tell yet.
    pub team_creation: Option<teams_core::TeamCreation>,
    pub(crate) team_creation_known: bool,
    /// What the organization allows with the tags of teams, once Teams told.
    pub(crate) tag_policy: Option<teams_core::TagPolicy>,
    pub(crate) tag_loads: crate::manage_team_tags::TagLoads,
    /// Teams was asked for a new team and has not answered. Closing the form does not take it back.
    pub creating_team: bool,
    pub search_page: Option<crate::search_page::SearchPage>,
    pub organization: Option<crate::organization::OrganizationView>,
    pub contacts: crate::contacts::Contacts,
    pub personal_apps: crate::personal_apps::PersonalApps,
    pub scheduled: Vec<ScheduledDraft>,
    pub failed_edits: crate::failed_edits::FailedEdits,
    pub scheduled_polling: bool,
    pub(crate) draft_sync: crate::draft_sync::DraftSyncLock,
    pub(crate) draft_sync_timer: Option<Task<()>>,
    pub(crate) draft_sync_retry: Option<Task<()>>,
    pub(crate) drafts_changed_in_teams: bool,
    pub saved: SavedSet,
    pub reminders: crate::reminders::ReminderSet,
    pub(crate) reminder_timer: Option<Task<()>>,
    /// When this client last changed a reminder; a list read around then may be stale.
    pub(crate) reminder_written_at: Option<std::time::Instant>,
    pub downloads: app_base::downloads::Downloads,
    pub downloads_open: bool,
    pub(crate) downloads_open_in_title: bool,
    /// Teams shows the title bar Downloads button while a download runs and for 10 s after the last one ends.
    pub downloads_in_title: bool,
    pub(crate) downloads_title_generation: u64,
    pub(crate) download_news: crate::download_news::DownloadNews,
    /// The list Teams shows for 3 s when a download starts, without taking focus.
    pub downloads_peek: bool,
    pub(crate) downloads_peek_generation: u64,
    /// Whether the saved history snapshot was read successfully and may be overwritten.
    pub(crate) downloads_history_loaded: bool,
    pub(crate) download_requests:
        HashMap<crate::downloads::DownloadKey, crate::download_actions::DownloadRequest>,
    pub(crate) folder_archive_cancellations:
        HashMap<crate::downloads::DownloadKey, crate::download_actions::FolderArchiveCancellation>,
    pub call_history: Vec<teams_core::CallLogEntry>,
    /// Calls deleted here, so an answer from before the deletion does not bring them back.
    pub(crate) deleted_calls: HashSet<String>,
    /// The agenda of the next days: the backend loop fills it for calls, reminders and the recap.
    pub calendar_events: Vec<chatsvc::CalendarEvent>,
    /// Counts the agenda loads, so a meeting reply under way knows the server's copies replaced
    /// the ones it answered.
    pub calendar_loads: u64,
    /// What the calendar grid shows, for reminders of events the agenda lacks.
    pub grid_events: crate::call::calendar::GridEvents,
    /// The calendar of this org: a `CalendarState` of the crate above, which looks it up here.
    pub calendar: Option<gpui_kit::AnyEntity>,
    /// The mailbox language, one source of the date format.
    pub(crate) mailbox_locale: Option<String>,
    pub calendar_nudge: Option<tokio::sync::mpsc::UnboundedSender<()>>,
    pub calls_list: crate::call::CallsList,
    pub speed_dial: Vec<crate::call::SpeedDialEntry>,
    pub pins: HashMap<String, Vec<PinnedMessage>>,
    /// The tabs people added to a chat, read together with its pins.
    pub chat_tabs: HashMap<String, Vec<store::ChannelTabRecord>>,
    pub post_follows: crate::post_follow::PostFollows,
    pub forward_request: Option<ForwardRequest>,
    pub forward_selection: Option<ForwardSelection>,
    // the window that asked, so the viewer opens there and not behind a call window
    pub media_viewer_request: Option<(WindowId, MediaViewerRequest)>,
    pub own_status: PresenceStatus,
    pub out_of_office: Option<crate::out_of_office::OutOfOfficeSettings>,
    pub out_of_office_saving: bool,
    pub mailbox_time_zone: Option<String>,
    pub(crate) out_of_office_generation: u64,
    pub(crate) out_of_office_read_seq: u64,
    pub(crate) out_of_office_applied_seq: u64,
    pub out_of_office_snapshot: Option<graph::AutomaticRepliesSetting>,
    pub(crate) server_out_of_office: Option<(bool, Option<String>)>,
    pub(crate) out_of_office_timer_target: Option<chrono::DateTime<chrono::Utc>>,
    pub(crate) out_of_office_timer: Option<gpui_kit::Task<()>>,
    pub notifications_paused_until: Option<chrono::DateTime<chrono::Utc>>,
    pub weekly_pause: crate::notify::pause::WeeklyPause,
    pub own_email: String,
    pub own_time_zone: Option<String>,
    pub own_time_zone_requested: bool,
    /// The mailbox's Outlook categories in their order. The calendar state reads them.
    pub outlook_categories: Vec<graph::OutlookCategory>,
    pub sensitivity_labels: crate::sensitivity_labels::SensitivityLabels,
    pub status_menu_open: bool,
    pub status_message_request: bool,
    pub profiles: ProfileCache,
    pub profile_request: Option<ProfileRequest>,
    pub citation_request: Option<(teams_core::Citation, Point<Pixels>)>,
    pub call: Option<ActiveCall>,
    pub held_call: Option<ActiveCall>,
    pub(crate) meeting_switch: Option<crate::call::meeting_switch::MeetingSwitch>,
    pub call_end: Option<crate::call::end_screen::CallEndScreen>,
    pub call_media: Option<Entity<CallMedia>>,
    /// Told only when the lit segments of the mic level row change; only that
    /// row observes it, so the call window does not redraw with the level.
    pub call_mic_level: Option<Entity<CallMedia>>,
    pub call_launcher: Option<Arc<CallLauncher>>,
    /// A meeting link opened from another app before calls were ready, and since when.
    pub link_waiting_for_calls: Option<(String, std::time::Instant)>,
    /// Teardown task for a withdrawn/replaced personal launcher so the next launch waits for it.
    personal_call_stop: Option<tokio::task::JoinHandle<()>>,
    #[cfg(test)]
    pub(crate) next_demo_call: Option<calling::CallHandle>,
    #[cfg(test)]
    pub(crate) next_meeting_lookup: Option<crate::call::join::MeetingLookup>,
    pub(crate) call_presence: Option<crate::call::actions::CallPresenceHandle>,
    pub system_mic: crate::call::system_mic::SystemMic,
    pub call_count: u64,
    pub call_share_sound: bool,
    /// The call has the sound choice of one share, not the saved one.
    pub(crate) call_share_sound_once: Option<bool>,
    pub recording_policy: teams_core::RecordingPolicy,
    pub workplace: crate::workplace_link::Workplace,
    pub allow_priority_messages: bool,
    pub allow_video_messages: bool,
    pub may_block_colleagues: bool,
    /// Without an engine, in the demo, everything can be reported.
    pub(crate) reports: chatsvc::message_report::ReportRights,
    pub allow_immersive_reader: bool,
    pub(crate) allow_channel_email: bool,
    pub(crate) suggests_replies: bool,
    /// By chat, what Teams last suggested there.
    pub(crate) suggested_replies: HashMap<String, teams_core::SuggestedReplies>,
    pub(crate) student: bool,
    pub(crate) safe_links: crate::safe_links::SafeLinks,
    /// The user ids of the people who come through "Do not disturb".
    pub priority_contacts: std::collections::HashSet<String>,
    pub(crate) priority_contacts_task: Option<Task<()>>,
    pub storyline_policy: teams_core::StorylinePolicy,
    pub account_sounds: Option<chatsvc::sound_settings::SoundSettings>,
    /// The sounds before a choice that waits for the connection to the account.
    pub(crate) unsent_sounds_from: Option<chatsvc::sound_settings::SoundSettings>,
    pub chat_settings: teams_core::ChatSettingsDocument,
    pub markdown_mode: bool,
    pub actions_on_right_click: bool,
    pub channel_post_order: crate::chat_settings_actions::ChannelPostOrder,
    marking_channels_read: bool,
    pub status_icons: crate::chat_settings_actions::StatusIcons,
    pub quick_view_displays: crate::quick_view_display::QuickViewDisplays,
    /// The app bar is folded into the menu button at every window width.
    pub app_bar_auto_collapse: bool,
    pub(crate) rail_order: Option<String>,
    app_bar_save_task: Option<Task<()>>,
    app_bar_save_in_flight: bool,
    app_bar_save_pending: Option<(String, Vec<String>)>,
    pub demo_chat_desktop: HashMap<String, teams_core::DesktopNotifications>,
    pub call_share_motion: bool,
    pub call_presenter_mode: calling::PresenterMode,
    pub call_report_enabled: bool,
    pub call_report_dir: std::path::PathBuf,
    /// Call reports a quit may still have to write.
    pub(crate) call_reports: Vec<crate::call::report::PendingReport>,
    pub call_view: crate::call::ViewSettings,
    pub caption_attribution: crate::call::CaptionAttribution,
    pub(crate) caption_attribution_generation: u64,
    pub second_call: crate::call::SecondCall,
    pub(crate) second_call_request: u64,
    /// A dragged side panel width that the store does not have yet.
    pub(crate) call_side_panel_unsaved: bool,
    pub call_background: crate::call::BackgroundPick,
    pub call_camera: calling::DeviceChoice,
    pub call_input: calling::DeviceChoice,
    pub call_output: calling::DeviceChoice,
    /// The volume of the last call, in percent. The next one starts with it, as in Teams.
    pub(crate) call_volume: u8,
    /// What the output plays at now, in percent. All calls share it.
    pub(crate) call_heard: u8,
    /// The device that also rings on incoming calls.
    pub second_ringer: Option<crate::call::second_ringer::SecondRinger>,
    /// Whether the mute button of a USB headset mutes the call. Windows only.
    pub headset_buttons: bool,
    pub incoming_noise: bool,
    pub call_mic: calling::MicSettings,
    pub call_video_quality: calling::VideoQuality,
    pub call_effects: calling::CameraEffects,
    pub meet_now_pending: bool,
    pub prejoin: Option<crate::call::PendingJoin>,
    /// Only the views that show a roster own its observation. Prejoin may take a receiver.
    pub(crate) live_rosters: Vec<std::rc::Weak<crate::call::prejoin::BannerRoster>>,
    pub(crate) preview_capture: std::cell::RefCell<crate::call::preview::PreviewCapture>,
    pub(crate) camera_starting: std::cell::Cell<Option<u64>>,
    pub prejoin_count: u64,
    pub join_options: crate::call::JoinOptions,
    pub meeting_toasts: crate::call::MeetingToasts,
    pub demo_meetings: Vec<chatsvc::CalendarEvent>,
    pub(crate) demo_edits: Vec<(String, crate::call::schedule::MeetingDraft)>,
    pub regional_prefs: crate::regional::RegionalPrefs,
    pub call_backgrounds: crate::call::BackgroundLibrary,
    pub(crate) preview_backgrounds_pending: bool,
    pub transfer_picker: Option<AnyView>,
    pub transcript_panel: Option<AnyView>,
    /// The breakout rooms of the organizer are open beside the call.
    pub breakout_panel: Option<AnyView>,
    pub meeting_apps: crate::call::meeting_apps::MeetingApps,
    pub rings: Rings,
    pub live_meetings: HashMap<String, LiveMeeting>,
    pub(crate) live_session: Option<Arc<session::Session>>,
    /// In-flight reads; true means an event requested one more read.
    pub(crate) live_refreshing: HashMap<String, bool>,
    /// The team whose row of a channel was clicked: a shared channel is listed under several.
    picked_channel_team: Option<String>,
    pub translation: TranslationState,
    pub spellcheck: crate::spellcheck::SpellcheckState,
    pub section_changes: crate::section_actions::SectionChanges,
}

pub struct AppHandle(pub Entity<AppState>);

impl Global for AppHandle {}

impl EventEmitter<AppEvent> for AppState {}

pub fn selection_for(sidebar: &Sidebar, conversation_id: &str) -> Option<Selection> {
    if sidebar.chats.iter().any(|chat| chat.id == conversation_id) {
        return Some(Selection::Chat(conversation_id.to_owned()));
    }
    sidebar
        .teams
        .iter()
        .flat_map(|team| team.channels.iter())
        .any(|channel| channel.id == conversation_id)
        .then(|| Selection::Channel(conversation_id.to_owned()))
}

/// Like [`selection_for`] but falls back to the store for conversations that
/// have not yet appeared in the sidebar (e.g. a background chat with a new
/// notification before the first sync).
pub fn selection_for_or_store(
    sidebar: &Sidebar,
    store: &store::Store,
    conversation_id: &str,
) -> Option<Selection> {
    if let Some(sel) = selection_for(sidebar, conversation_id) {
        return Some(sel);
    }
    if store.channel(conversation_id).ok().flatten().is_some() {
        return Some(Selection::Channel(conversation_id.to_owned()));
    }
    if store.chat(conversation_id).ok().flatten().is_some() {
        return Some(Selection::Chat(conversation_id.to_owned()));
    }
    None
}

pub fn chat_title(chat: &ChatRecord) -> String {
    if chat.title.trim().is_empty() && chat.member_summary.trim().is_empty() {
        return app_base::ui_locale::tr("common.chat");
    }
    let title = chat.display_title();
    if is_notes_chat(&chat.id) {
        return localized_notes_title(title);
    }
    localized_title(title)
}

/// The notes chat is stored as "Name (You)"; "You" is shown in the UI language.
fn localized_notes_title(title: String) -> String {
    match title.strip_suffix(" (You)") {
        Some(name) => format!("{name} ({})", app_base::ui_locale::tr("common.you")),
        None => title,
    }
}

/// Chat titles are stored with the English placeholders of the services ("(only you)",
/// "Unknown User"); they are shown in the UI language.
fn localized_title(title: String) -> String {
    if title == "(only you)" {
        app_base::ui_locale::tr("state.chat.only_you")
    } else if title.contains(graph::UNKNOWN_USER_NAME) {
        title.replace(
            graph::UNKNOWN_USER_NAME,
            &app_base::ui_locale::tr("state.chat.unknown_user"),
        )
    } else {
        title
    }
}

pub fn selection_title(sidebar: &Sidebar, selection: &Selection) -> String {
    match selection {
        Selection::Chat(id) => sidebar
            .chats
            .iter()
            .find(|chat| &chat.id == id)
            .map(chat_title)
            .unwrap_or_else(|| app_base::ui_locale::tr("common.chat")),
        Selection::Channel(id) => sidebar
            .teams
            .iter()
            .find_map(|team| {
                team.channels
                    .iter()
                    .find(|channel| &channel.id == id)
                    .map(|channel| format!("{} / {}", team.team.name, channel.name))
            })
            .unwrap_or_else(|| app_base::ui_locale::tr("state.channel.title_fallback")),
    }
}

/// `TEAMS_DEMO_SYNC=3/8` shows a sync that has read 3 of 8 chats.
fn demo_sync_progress(demo: bool) -> Option<crate::backend::SyncProgress> {
    let value = std::env::var("TEAMS_DEMO_SYNC").ok().filter(|_| demo)?;
    let (done, total) = value.split_once('/')?;
    Some(crate::backend::SyncProgress {
        done: done.parse().ok()?,
        total: total.parse().ok()?,
    })
}

impl AppState {
    /// Emit [`AppEvent::Refresh`] and notify observers.
    ///
    /// Use for state changes that filtered views (chat, list, shell, …) must see.
    /// Keep plain `cx.notify()` for presence, typing, and call timers/chrome.
    pub fn changed(&mut self, cx: &mut Context<Self>) {
        cx.emit(AppEvent::Refresh);
        cx.notify();
    }

    /// Whether the app knows which chats have newer messages: not before the first sync, nor from a
    /// break of the connection until a sync made up for it.
    pub fn knows_what_is_new(&self) -> bool {
        self.last_sync.is_some() && !self.behind
    }

    fn fall_behind(&mut self, cx: &mut Context<Self>) {
        if !std::mem::replace(&mut self.behind, true) {
            cx.emit(AppEvent::Status);
        }
    }

    /// Account settings read once at start; read again when the connection comes back after one failed.
    fn refresh_account_settings(&mut self, cx: &mut Context<Self>) {
        if self.skin_tone_saves_in_flight == 0 {
            self.confirmed_skin_tone = Some(teams_core::skin_tone(&self.store));
        }
        self.refresh_translation_settings(cx);
        self.refresh_recording_policy(cx);
        self.refresh_messaging_policy(cx);
        self.refresh_safe_links(cx);
        self.follow_priority_contacts(cx);
        self.refresh_storyline_policy(cx);
        self.refresh_sound_settings(cx);
        self.refresh_chat_settings(cx);
        self.refresh_app_bar_order(cx);
        self.refresh_personal_apps(cx);
        self.refresh_last_used_apps(cx);
    }

    pub fn refresh_app_bar_order(&mut self, cx: &mut Context<Self>) {
        let saving = self.app_bar_save_task.is_some() || self.app_bar_save_in_flight;
        if saving || self.orgs.active_guest().is_some() {
            return;
        }
        let Some(engine) = self.engine.clone() else {
            return;
        };
        let read = crate::runtime::spawn(async move { engine.refresh_app_bar_order().await });
        let log = self.diagnostics.clone();
        cx.spawn(async move |this, cx| {
            let updated = match read.await {
                Ok(Ok(Some(updated))) => updated,
                Ok(Ok(None)) => return,
                Ok(Err(error)) => {
                    log.record_debug(format!("app bar order not read: {error}"));
                    this.update(cx, |state, _| state.account_settings_failed = true)
                        .ok();
                    return;
                }
                Err(_) => return,
            };
            this.update(cx, |state, cx| {
                state.rail_order = Some(updated);
                cx.emit(AppEvent::RailOrder);
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    pub fn save_app_bar_order(
        &mut self,
        order: String,
        visible_teams_keys: Vec<String>,
        save_to_account: bool,
        cx: &mut Context<Self>,
    ) {
        self.rail_order = Some(order.clone());
        if let Err(error) = self.store.set_meta(teams_core::META_RAIL_ORDER, &order) {
            self.diagnostics
                .record_debug(format!("app bar order not saved locally: {error}"));
        }
        if !save_to_account
            || self.mode.read_only
            || self.orgs.active_guest().is_some()
            || self.engine.is_none()
        {
            return;
        }
        self.app_bar_save_task = Some(cx.spawn(async move |this, cx| {
            cx.background_executor()
                .timer(std::time::Duration::from_millis(400))
                .await;
            let _ = this.update(cx, |state, cx| {
                let done = state.app_bar_save_task.take();
                state.flush_app_bar_order(order, visible_teams_keys, cx);
                drop(done);
            });
        }));
    }

    fn flush_app_bar_order(
        &mut self,
        order: String,
        visible_teams_keys: Vec<String>,
        cx: &mut Context<Self>,
    ) {
        if self.mode.read_only || self.orgs.active_guest().is_some() {
            self.app_bar_save_pending = None;
            return;
        }
        let Some(engine) = self.engine.clone() else {
            return;
        };
        if self.app_bar_save_in_flight {
            self.app_bar_save_pending = Some((order, visible_teams_keys));
            return;
        }
        self.app_bar_save_in_flight = true;
        let write = crate::runtime::spawn(async move {
            engine.save_app_bar_order(&order, &visible_teams_keys).await
        });
        let log = self.diagnostics.clone();
        cx.spawn(async move |this, cx| {
            let saved = write.await;
            if let Ok(Err(error)) = &saved {
                log.record_debug(format!("app bar order not saved: {error}"));
            }
            let _ = this.update(cx, |state, cx| {
                state.app_bar_save_in_flight = false;
                if let Some((next_order, next_visible)) = state.app_bar_save_pending.take() {
                    state.flush_app_bar_order(next_order, next_visible, cx);
                } else {
                    if !matches!(saved, Ok(Ok(_))) {
                        // The order stays here, and the next change of it is sent whole.
                        let text = app_base::ui_locale::tr("calendar.view.people_not_saved");
                        state.raise_notice(text, None, cx);
                    }
                    // The apps between the parts of Teams have other neighbours now.
                    state.refresh_personal_apps(cx);
                }
            });
        })
        .detach();
    }

    pub(crate) fn reload_rail_order(&mut self, cx: &mut Context<Self>) {
        let current = self.store.meta(teams_core::META_RAIL_ORDER).ok().flatten();
        if current != self.rail_order {
            self.rail_order = current;
            cx.emit(AppEvent::RailOrder);
        }
    }

    pub fn new(store: Arc<Store>, mode: Mode) -> Self {
        let rail_order = store.meta(teams_core::META_RAIL_ORDER).ok().flatten();
        let mut sidebar = store.sidebar().unwrap_or_default();
        name_general_channels(&mut sidebar);
        let moderated_channels = crate::sidebar_load::moderated_channels(&store);
        let warning_channels = crate::sidebar_load::warning_channels(&store);
        let speed_dial = crate::call::speed_dial::load(&store);
        let restorable_deletes = crate::restorable_deletes::RestorableDeletes::load(&store);
        let chat_list_width = crate::chat_list_width::ChatListWidth::load(&store);
        let notifications_paused_until = crate::notify::pause::load(&store);
        let weekly_pause = crate::notify::pause::WeeklyPause::load(&store);
        let chat_settings = teams_core::stored_chat_settings(&store);
        let markdown_mode = crate::chat_settings_actions::stored_markdown_mode(&store);
        let actions_on_right_click =
            crate::chat_settings_actions::stored_actions_on_right_click(&store);
        let channel_post_order = crate::chat_settings_actions::stored_channel_post_order(&store);
        let status_icons = crate::chat_settings_actions::stored_status_icons(&store);
        let quick_view_displays = crate::quick_view_display::QuickViewDisplays::stored(&store);
        let app_bar_auto_collapse =
            crate::chat_settings_actions::stored_app_bar_auto_collapse(&store);
        // The cache of a guest org does not know the setting yet, so it must not unfold the bar.
        if app_bar_auto_collapse {
            app_ui_kit::layout::set_rail_auto_collapse(true);
        }
        let mailbox_locale =
            crate::call::calendar_prefs::load_calendar_prefs(&store).mailbox_locale;
        let regional_prefs = crate::regional_format::load_regional_prefs(&store);
        let copilot_licence = crate::copilot_licence::load(&store);
        let reminders = crate::reminders::ReminderSet::load(&store);
        let custom_emoji = if mode.demo {
            crate::demo::CUSTOM_REACTIONS.map(str::to_owned).to_vec()
        } else {
            // Offline and while sign-in runs, the pickers offer what the last fetch found.
            teams_core::saved_custom_emoji(&store)
        };
        let mut state = AppState {
            account: Account::default(),
            database: None,
            diagnostics: SessionDiagnostics::default(),
            browser: None,
            #[cfg(windows)]
            task_dialog_host: None,
            web_pages: None,
            relaunching: false,
            cold_start_account_change: None,
            store,
            engine: None,
            custom_emoji,
            saved_pictures: Default::default(),
            waiting_for_saved_pictures: HashSet::new(),
            custom_emoji_next_request: None,
            custom_emoji_task: None,
            custom_emoji_deferred: false,
            offering_saved_custom_emoji: false,
            custom_emoji_saved: true,
            emoji_origins: std::collections::HashMap::new(),
            may_add_emoji: false,
            may_delete_emoji: false,
            presence_refresh_task: None,
            personal_session: None,
            personal_chat_settings_lock: std::sync::Arc::new(tokio::sync::Mutex::new(())),
            skin_tone_save_generation: 0,
            skin_tone_saves_in_flight: 0,
            confirmed_skin_tone: None,
            personal_chat_setting_generations: std::collections::HashMap::new(),
            personal_chat_setting_completions: std::collections::HashMap::new(),
            personal_chat_setting_in_flight: std::collections::HashMap::new(),
            confirmed_personal_chat_settings: std::collections::HashMap::new(),
            chat_section_generation: 0,
            pending_chat_sections: std::collections::HashMap::new(),
            personal_realtime_started: false,
            personal_realtime_generation: 0,
            personal_activity: None,
            personal_sync_wake: None,
            personal_presence: Default::default(),
            pending_receipts: Arc::new(Mutex::new(HashMap::new())),
            personal_mark_turns: Arc::new(Mutex::new(HashMap::new())),
            work_read_marks: Default::default(),
            account_settings_failed: false,
            sidebar,
            moderated_channels,
            warning_channels,
            selection: None,
            late_arrivals: LateArrivals::default(),
            acked_urgent: Default::default(),
            new_chat: false,
            new_chat_kept: false,
            new_chat_discarded: false,
            new_chat_start: NewChatStart::default(),
            pictures_in_flight: HashSet::new(),
            outbox_resending: false,
            outbox_compose: Arc::new(Mutex::new(HashSet::new())),
            outbox_resend_again: false,
            outbox_replay_now: HashSet::new(),
            connection: if mode.demo {
                ConnectionState::Online
            } else {
                ConnectionState::Connecting
            },
            browser_sign_in: BrowserSignInState::Idle,
            sign_in_host: None,
            browser_restart: None,
            browser_restart_countdown: None,
            login_ended: false,
            live: LiveState::Off,
            last_sync: None,
            behind: true,
            sync_progress: demo_sync_progress(mode.demo),
            mode,
            copilot_refused: false,
            copilot_licence,
            send_suggestions: Default::default(),
            directory: Directory::default(),
            collapsed: HashSet::new(),
            expanded_lists: HashSet::new(),
            start_on_channels: false,
            chat_list_width,
            orgs: app_base::orgs::Orgs::default(),
            org_unread: HashMap::new(),
            org_sign_in: HashSet::new(),
            org_live_blocked: HashSet::new(),
            gone_orgs: HashSet::new(),
            shown: true,
            times_left: 0,
            org_leave_cancellations: Vec::new(),
            org_opener: None,
            call_elsewhere: false,
            raise_call_window: false,
            focus_share_bar: false,
            answering: false,
            ring_ended: None,
            pending_jump: None,
            pending_link: None,
            cards: CardState::default(),
            task_dialog: None,
            task_dialogs_opened: 0,
            url_dialog: None,
            url_dialog_window: None,
            bot_apps: HashMap::new(),
            bot_apps_pending: HashSet::new(),
            message_apps: HashMap::new(),
            user_apps: None,
            notice: None,
            waiting_notices: Vec::new(),
            capture_notice: None,
            connection_banner: Default::default(),
            live_retry: None,
            notice_count: 0,
            followed_presence: Vec::new(),
            dismissed_absence_notices: Default::default(),
            followed_changes: Vec::new(),
            keep_unread: HashSet::new(),
            unread_marks: HashMap::new(),
            conversation_covered: false,
            restorable_deletes,
            typing: TypingState::default(),
            typing_timer_running: false,
            saving_channel_layouts: HashSet::new(),
            sidebar_load: Default::default(),
            warm_chats: Default::default(),
            warm_thread_states: Default::default(),
            local_previews: HashMap::new(),
            quick_view: None,
            shows_documents: false,
            document: None,
            app_page: None,
            app_pages_opened: 0,
            manage_team: None,
            manage_channel: None,
            manage_channel_saving: std::collections::BTreeSet::new(),
            channel_about: None,
            join_teams: None,
            page_news: Default::default(),
            all_teams: None,
            team_creation: None,
            team_creation_known: false,
            tag_policy: None,
            tag_loads: Default::default(),
            creating_team: false,
            search_page: None,
            organization: None,
            contacts: crate::contacts::Contacts::default(),
            personal_apps: Default::default(),
            scheduled: Vec::new(),
            failed_edits: Default::default(),
            scheduled_polling: false,
            draft_sync: Default::default(),
            draft_sync_timer: None,
            draft_sync_retry: None,
            drafts_changed_in_teams: false,
            saved: SavedSet::default(),
            reminders,
            reminder_timer: None,
            reminder_written_at: None,
            downloads: Default::default(),
            downloads_history_loaded: false,
            downloads_open: false,
            downloads_open_in_title: false,
            downloads_in_title: false,
            downloads_title_generation: 0,
            download_news: Default::default(),
            downloads_peek: false,
            downloads_peek_generation: 0,
            download_requests: HashMap::new(),
            folder_archive_cancellations: HashMap::new(),
            call_history: Vec::new(),
            deleted_calls: HashSet::new(),
            calendar_events: Vec::new(),
            calendar_loads: 0,
            grid_events: Default::default(),
            calendar: None,
            mailbox_locale,
            calendar_nudge: None,
            calls_list: crate::call::CallsList::default(),
            speed_dial,
            pins: HashMap::new(),
            chat_tabs: HashMap::new(),
            post_follows: Default::default(),
            forward_request: None,
            forward_selection: None,
            media_viewer_request: None,
            own_status: PresenceStatus::default(),
            out_of_office: None,
            out_of_office_saving: false,
            mailbox_time_zone: None,
            out_of_office_generation: 0,
            out_of_office_read_seq: 0,
            out_of_office_applied_seq: 0,
            out_of_office_snapshot: None,
            server_out_of_office: None,
            out_of_office_timer_target: None,
            out_of_office_timer: None,
            rail_order,
            app_bar_save_task: None,
            app_bar_save_in_flight: false,
            app_bar_save_pending: None,
            notifications_paused_until,
            weekly_pause,
            own_email: String::new(),
            own_time_zone: None,
            own_time_zone_requested: false,
            outlook_categories: Vec::new(),
            sensitivity_labels: Default::default(),
            status_menu_open: false,
            status_message_request: false,
            profiles: ProfileCache::new(),
            profile_request: None,
            citation_request: None,
            call: None,
            call_end: None,
            held_call: None,
            meeting_switch: None,
            call_media: None,
            call_mic_level: None,
            call_launcher: None,
            link_waiting_for_calls: None,
            personal_call_stop: None,
            #[cfg(test)]
            next_demo_call: None,
            #[cfg(test)]
            next_meeting_lookup: None,
            call_presence: None,
            system_mic: Default::default(),
            call_count: 0,
            call_share_sound: false,
            call_share_sound_once: None,
            recording_policy: teams_core::RecordingPolicy::default(),
            workplace: Default::default(),
            allow_priority_messages: true,
            allow_video_messages: false,
            may_block_colleagues: false,
            reports: match mode.demo {
                true => chatsvc::message_report::ReportRights::all(),
                false => Default::default(),
            },
            allow_immersive_reader: true,
            allow_channel_email: false,
            suggests_replies: false,
            suggested_replies: HashMap::new(),
            student: false,
            safe_links: Default::default(),
            priority_contacts: Default::default(),
            priority_contacts_task: None,
            storyline_policy: teams_core::StorylinePolicy::default(),
            account_sounds: None,
            unsent_sounds_from: None,
            chat_settings,
            markdown_mode,
            actions_on_right_click,
            channel_post_order,
            marking_channels_read: false,
            status_icons,
            quick_view_displays,
            app_bar_auto_collapse,
            demo_chat_desktop: HashMap::new(),
            call_share_motion: false,
            call_presenter_mode: Default::default(),
            call_report_enabled: true,
            call_report_dir: crate::call::actions::default_report_directory(),
            call_reports: Vec::new(),
            call_view: crate::call::ViewSettings::default(),
            caption_attribution: if mode.demo && mode.capabilities().teams_and_channels {
                crate::call::CaptionAttribution::Known {
                    identify_me: true,
                    saving: false,
                }
            } else {
                crate::call::CaptionAttribution::Unknown
            },
            caption_attribution_generation: 0,
            second_call: if mode.demo && mode.capabilities().teams_and_channels {
                crate::call::SecondCall::settled(Default::default())
            } else {
                crate::call::SecondCall::Hidden
            },
            second_call_request: 0,
            call_side_panel_unsaved: false,
            call_background: crate::call::BackgroundPick::None,
            call_camera: calling::DeviceChoice::SystemDefault,
            call_input: calling::DeviceChoice::SystemDefault,
            call_output: calling::DeviceChoice::SystemDefault,
            call_volume: crate::call::SpeakerLevel::default().volume,
            call_heard: crate::call::SpeakerLevel::default().heard(),
            second_ringer: None,
            headset_buttons: true,
            incoming_noise: false,
            call_mic: calling::MicSettings::default(),
            call_video_quality: calling::VideoQuality::default(),
            call_effects: calling::CameraEffects::default(),
            meet_now_pending: false,
            prejoin: None,
            live_rosters: Vec::new(),
            preview_capture: Default::default(),
            camera_starting: Default::default(),
            prejoin_count: 0,
            join_options: crate::call::JoinOptions::default(),
            meeting_toasts: crate::call::MeetingToasts::default(),
            demo_meetings: Vec::new(),
            demo_edits: Vec::new(),
            regional_prefs,
            call_backgrounds: if mode.demo {
                crate::call::demo_library()
            } else {
                crate::call::BackgroundLibrary::new(crate::call::default_cache_directory())
            },
            preview_backgrounds_pending: false,
            transfer_picker: None,
            transcript_panel: None,
            breakout_panel: None,
            meeting_apps: Default::default(),
            rings: Rings::default(),
            live_meetings: HashMap::new(),
            live_session: None,
            live_refreshing: HashMap::new(),
            picked_channel_team: None,
            translation: TranslationState::default(),
            spellcheck: Default::default(),
            section_changes: crate::section_actions::SectionChanges::default(),
        };
        state.local_previews = load_local_previews(&state.store);
        let (downloads, downloads_history_loaded) =
            crate::download_actions::load_saved_downloads(&state.store);
        state.downloads = downloads;
        state.downloads_history_loaded = downloads_history_loaded;
        state.followed_presence = crate::presence_follow::load_followed(&state.store);
        state.collapsed = state.load_collapsed();
        state.call_share_sound = crate::call::load_share_sound(&state.store);
        state.call_share_motion =
            crate::call::load_flag(&state.store, crate::call::SHARE_MOTION_META_KEY);
        state.call_presenter_mode = crate::call::load_presenter_mode(&state.store);
        state.call_report_enabled = crate::call::load_report_enabled(&state.store);
        state.call_view = crate::call::ViewSettings::load(&state.store);
        state.call_background = crate::call::load_background(&state.store);
        state.call_camera = crate::call::load_camera(&state.store);
        state.call_input = crate::call::load_input(&state.store);
        state.call_output = crate::call::load_output(&state.store);
        crate::call::apply_sound_output(&state.call_output);
        state.second_ringer = crate::call::second_ringer::load_second_ringer(&state.store);
        state.headset_buttons = crate::call::headset_buttons::load_headset_buttons(&state.store);
        state.incoming_noise = crate::call::incoming_noise::load_incoming_noise(&state.store);
        calling::set_incoming_noise_suppression(state.incoming_noise);
        state.call_mic = crate::call::load_mic(&state.store);
        state.call_video_quality = crate::call::load_video_quality(&state.store);
        state.call_effects = crate::call::load_camera_effects(&state.store);
        state.join_options = crate::call::load_join_options(&state.store);
        state.call_backgrounds.customs = crate::call::load_custom_backgrounds(&state.store);
        state.load_cached_translation_settings();
        state.load_spellcheck_settings();
        if !mode.demo {
            state.directory.load_cached_presence(&state.store);
            state.reload_directory();
        }
        state
    }

    fn load_collapsed(&self) -> HashSet<String> {
        self.store
            .meta(COLLAPSED_META_KEY)
            .ok()
            .flatten()
            .map(|value| {
                value
                    .lines()
                    .map(str::to_owned)
                    .filter(|id| !id.is_empty())
                    .collect()
            })
            .unwrap_or_default()
    }

    pub fn toggle_collapsed(&mut self, section_id: &str, cx: &mut Context<Self>) {
        if data::is_pending_folder(section_id) {
            return;
        }
        let now_collapsed = self.collapsed.insert(section_id.to_owned());
        if !now_collapsed {
            self.collapsed.remove(section_id);
        }
        self.save_collapsed();
        self.sync_folder_expanded(section_id, !now_collapsed);
        cx.emit(AppEvent::Sidebar);
        cx.notify();
    }

    pub fn collapse_sections(&mut self, section_ids: &[String], cx: &mut Context<Self>) {
        let newly_collapsed: Vec<String> = section_ids
            .iter()
            .filter(|id| !data::is_pending_folder(id) && !self.collapsed.contains(*id))
            .cloned()
            .collect();
        if newly_collapsed.is_empty() {
            return;
        }
        for id in &newly_collapsed {
            self.collapsed.insert(id.clone());
            self.sync_folder_expanded(id, false);
        }
        self.save_collapsed();
        cx.emit(AppEvent::Sidebar);
        cx.notify();
    }

    pub fn expand_sections(&mut self, section_ids: &[String], cx: &mut Context<Self>) {
        let newly_expanded: Vec<String> = section_ids
            .iter()
            .filter(|id| !data::is_pending_folder(id) && self.collapsed.contains(*id))
            .cloned()
            .collect();
        if newly_expanded.is_empty() {
            return;
        }
        for id in &newly_expanded {
            self.collapsed.remove(id);
            self.sync_folder_expanded(id, true);
        }
        self.save_collapsed();
        cx.emit(AppEvent::Sidebar);
        cx.notify();
    }

    pub fn mark_all_chats_read(&mut self, cx: &mut Context<Self>) {
        let unread: Vec<String> = self
            .sidebar
            .chats
            .iter()
            .filter(|chat| chat.unread)
            .map(|chat| chat.id.clone())
            .collect();
        self.read_chats(&unread, cx);
    }

    pub fn older_chats(&self) -> (bool, bool) {
        self.engine.as_ref().map_or((false, false), |engine| {
            (engine.has_older_chats(), engine.is_loading_older_chats())
        })
    }

    pub fn request_older_chats(&self) {
        let Some(engine) = self.engine.clone() else {
            return;
        };
        if !engine.has_older_chats() || engine.is_loading_older_chats() {
            return;
        }
        let log = self.diagnostics.clone();
        drop(crate::runtime::spawn(async move {
            if let Err(error) = engine.load_older_chats().await {
                log.record(format!("sync: older chats not loaded: {error}"));
            }
        }));
    }

    pub fn toggle_list_expanded(&mut self, section_id: &str, cx: &mut Context<Self>) {
        if !self.expanded_lists.remove(section_id) {
            self.expanded_lists.insert(section_id.to_owned());
        }
        cx.emit(AppEvent::Sidebar);
        cx.notify();
    }

    fn save_collapsed(&self) {
        let mut ids: Vec<&str> = self.collapsed.iter().map(String::as_str).collect();
        ids.sort_unstable();
        let _ = self.store.set_meta(COLLAPSED_META_KEY, &ids.join("\n"));
    }

    fn sync_folder_expanded(&mut self, folder_id: &str, expanded: bool) {
        let Some(folder) = self
            .directory
            .folders
            .iter_mut()
            .find(|folder| folder.id == folder_id && folder.expanded.is_some())
        else {
            return;
        };
        folder.expanded = Some(expanded);
        let _ = self.store.set_folder_expanded(folder_id, expanded);
        if let Some(engine) = self.engine.clone().filter(|_| !self.mode.read_only) {
            let folder_id = folder_id.to_owned();
            drop(crate::runtime::spawn(async move {
                engine.set_folder_expanded(&folder_id, expanded).await
            }));
        }
    }

    fn adopt_folder_expanded(&mut self) {
        let snapshot = self.collapsed.clone();
        for folder in &self.directory.folders {
            match folder.expanded {
                Some(true) => {
                    self.collapsed.remove(&folder.id);
                }
                Some(false) => {
                    self.collapsed.insert(folder.id.clone());
                }
                None => {}
            }
        }
        if self.collapsed != snapshot {
            self.save_collapsed();
        }
    }

    pub fn combined_chat_view(&self) -> bool {
        self.mode.capabilities().teams_and_channels
            && self
                .directory
                .section_settings
                .enabled(ChatSection::CombinedView)
    }

    pub fn set_chat_section(
        &mut self,
        section: ChatSection,
        enabled: bool,
        cx: &mut Context<Self>,
    ) {
        if self.mode.read_only {
            self.raise_notice(app_base::ui_locale::tr("state.read_only.chat"), None, cx);
            return;
        }
        if self.engine.is_none()
            && !self.mode.demo
            && let Some(session) = self.personal_session.clone()
        {
            self.chat_section_generation = self.chat_section_generation.wrapping_add(1);
            let generation = self.chat_section_generation;
            self.pending_chat_sections
                .insert(section, (generation, enabled));
            let mut updated = self.directory.section_settings;
            updated.set(section, enabled);
            self.apply_section_settings(updated, cx);
            let settings_lock = self.personal_chat_settings_lock.clone();
            self.run_chat_action(
                app_base::ui_locale::tr("state.label.chat_list_setting"),
                async move {
                    let _guard = settings_lock.lock().await;
                    let transport = chatsvc::personal::PersonalCookieTransport::new(&session);
                    chatsvc::UserSettings::for_personal(transport)
                        .set_chat_section(section, enabled)
                        .await
                        .map_err(Into::into)
                },
                move |state, cx| {
                    if state
                        .pending_chat_sections
                        .get(&section)
                        .is_some_and(|(pending_gen, _)| *pending_gen == generation)
                    {
                        state.pending_chat_sections.remove(&section);
                    }
                    let mut visible = teams_core::stored_section_settings(&state.store)
                        .unwrap_or(state.directory.section_settings);
                    for (&pending_section, &(_, pending_enabled)) in &state.pending_chat_sections {
                        visible.set(pending_section, pending_enabled);
                    }
                    state.apply_section_settings(visible, cx);
                },
                move |state, cx| {
                    let mut committed =
                        teams_core::stored_section_settings(&state.store).unwrap_or_default();
                    committed.set(section, enabled);
                    let _ = teams_core::store_section_settings(&state.store, &committed);
                    if state
                        .pending_chat_sections
                        .get(&section)
                        .is_some_and(|(pending_gen, _)| *pending_gen == generation)
                    {
                        state.pending_chat_sections.remove(&section);
                    }
                    let mut visible = committed;
                    for (&pending_section, &(_, pending_enabled)) in &state.pending_chat_sections {
                        visible.set(pending_section, pending_enabled);
                    }
                    state.apply_section_settings(visible, cx);
                },
                cx,
            );
            return;
        }
        let Some(engine_or_demo) = self.chat_action_engine(cx) else {
            return;
        };
        let previous = self.directory.section_settings;
        let mut updated = previous;
        updated.set(section, enabled);
        self.apply_section_settings(updated, cx);
        let Some(engine) = engine_or_demo else {
            let _ = teams_core::store_section_settings(&self.store, &updated);
            return;
        };
        self.run_chat_action(
            app_base::ui_locale::tr("state.label.chat_list_setting"),
            async move { engine.set_section_enabled(section, enabled).await },
            move |state, cx| {
                if let Ok(stored) = teams_core::stored_section_settings(&state.store) {
                    state.apply_section_settings(stored, cx);
                } else if state.directory.section_settings == updated {
                    state.apply_section_settings(previous, cx);
                }
            },
            |_, _| {},
            cx,
        );
    }

    pub fn set_skin_tone(&mut self, tone: u8, cx: &mut Context<Self>) {
        if self.mode.read_only {
            self.raise_notice(app_base::ui_locale::tr("state.read_only.chat"), None, cx);
            return;
        }
        if self.engine.is_none()
            && !self.mode.demo
            && let Some(session) = self.personal_session.clone()
        {
            if self.skin_tone_saves_in_flight == 0 || self.confirmed_skin_tone.is_none() {
                self.confirmed_skin_tone = Some(teams_core::skin_tone(&self.store));
            }
            self.skin_tone_save_generation = self.skin_tone_save_generation.wrapping_add(1);
            self.skin_tone_saves_in_flight += 1;
            let generation = self.skin_tone_save_generation;
            let settings_lock = self.personal_chat_settings_lock.clone();
            let _ = teams_core::store_account_skin_tone(&self.store, tone);
            self.run_chat_action(
                app_base::ui_locale::tr("state.label.skin_tone"),
                async move {
                    let _guard = settings_lock.lock().await;
                    let transport = chatsvc::personal::PersonalCookieTransport::new(&session);
                    chatsvc::UserSettings::for_personal(transport)
                        .set_skin_tone(tone)
                        .await
                        .map_err(Into::into)
                },
                move |state, _| {
                    state.skin_tone_saves_in_flight =
                        state.skin_tone_saves_in_flight.saturating_sub(1);
                    if state.skin_tone_save_generation == generation
                        && let Some(confirmed) = state.confirmed_skin_tone
                    {
                        let _ = teams_core::store_account_skin_tone(&state.store, confirmed);
                    }
                },
                move |state, _| {
                    state.skin_tone_saves_in_flight =
                        state.skin_tone_saves_in_flight.saturating_sub(1);
                    state.confirmed_skin_tone = Some(tone);
                    if state.skin_tone_saves_in_flight == 0 {
                        let _ = teams_core::store_account_skin_tone(&state.store, tone);
                    }
                },
                cx,
            );
            return;
        }
        let Some(engine_or_demo) = self.chat_action_engine(cx) else {
            return;
        };
        if self.skin_tone_saves_in_flight == 0 || self.confirmed_skin_tone.is_none() {
            self.confirmed_skin_tone = Some(teams_core::skin_tone(&self.store));
        }
        self.skin_tone_save_generation = self.skin_tone_save_generation.wrapping_add(1);
        let generation = self.skin_tone_save_generation;
        let _ = teams_core::store_account_skin_tone(&self.store, tone);
        let Some(engine) = engine_or_demo else {
            self.confirmed_skin_tone = Some(tone);
            return;
        };
        self.skin_tone_saves_in_flight += 1;
        self.run_chat_action(
            app_base::ui_locale::tr("state.label.skin_tone"),
            async move { engine.set_skin_tone(tone).await },
            move |state, _| {
                state.skin_tone_saves_in_flight = state.skin_tone_saves_in_flight.saturating_sub(1);
                if state.skin_tone_save_generation == generation
                    && let Some(confirmed) = state.confirmed_skin_tone
                {
                    let _ = teams_core::store_account_skin_tone(&state.store, confirmed);
                }
            },
            move |state, _| {
                state.skin_tone_saves_in_flight = state.skin_tone_saves_in_flight.saturating_sub(1);
                state.confirmed_skin_tone = Some(tone);
                if state.skin_tone_saves_in_flight == 0 {
                    let _ = teams_core::store_account_skin_tone(&state.store, tone);
                }
            },
            cx,
        );
    }

    fn apply_section_settings(&mut self, settings: ChatSectionSettings, cx: &mut Context<Self>) {
        self.directory.section_settings = settings;
        cx.emit(AppEvent::Sidebar);
        cx.notify();
    }

    fn reload_directory_without_unread(&mut self) -> bool {
        self.directory.me = data::me(&self.store);
        self.own_email = self
            .store
            .meta("me_email")
            .ok()
            .flatten()
            .unwrap_or_default();
        self.directory.folders = data::folders(&self.store);
        self.directory.external = self
            .store
            .external_people()
            .unwrap_or_default()
            .into_iter()
            .collect();
        self.directory.guests = self
            .store
            .guests()
            .unwrap_or_default()
            .into_iter()
            .collect();
        self.directory.personal_account = self.personal_session.is_some();
        self.reapply_section_changes();
        if let Ok(settings) = teams_core::stored_section_settings(&self.store) {
            self.directory.section_settings = settings;
        }
        self.adopt_folder_expanded();
        self.directory.pinned_channels = data::pinned_channels(&self.store);
        self.resolve_pending_avatars(&[]);
        let changed = self.sync_presence();
        self.directory.save_presence(&self.store, &changed);
        !changed.is_empty()
    }

    pub fn reload_directory(&mut self) {
        self.reload_directory_without_unread();
        let unread = crate::sidebar_load::unread_of(self.engine.as_deref(), &self.sidebar.chats);
        self.directory.unread_counts = unread.counts;
        self.directory.unread_importance = unread.importance;
    }

    /// Photos for people known only by email address, such as a calendar event's organizer and
    /// attendees: looks each address up in the directory, then asks for the photos found. Large
    /// meetings are looked up a few addresses at a time, each group shown as soon as it is back.
    pub fn request_address_avatars(&mut self, addresses: Vec<String>, cx: &mut Context<Self>) {
        let wanted = self.directory.addresses_to_resolve(addresses);
        if wanted.is_empty() {
            return;
        }
        if self.mode.demo {
            let found = wanted
                .into_iter()
                .map(|address| {
                    let user_id = crate::demo::user_id_for_address(&address).map(str::to_owned);
                    (address, user_id)
                })
                .collect();
            self.apply_address_ids(found, cx);
            return;
        }
        let Some(engine) = self.engine.clone() else {
            // Not signed in yet: asked for again once the card is shown with an engine.
            for address in &wanted {
                self.directory.address_ids.remove(address);
            }
            return;
        };
        cx.spawn(async move |this, cx| {
            for group in wanted.chunks(ADDRESS_LOOKUP_GROUP) {
                let group = group.to_vec();
                let lookup =
                    app_base::runtime::spawn(lookup_addresses(engine.clone(), group.clone()));
                // A dropped task counts as a failed lookup of its whole group.
                let found = lookup
                    .await
                    .unwrap_or_else(|_| group.into_iter().map(|address| (address, None)).collect());
                let applied = this.update(cx, |state, cx| state.apply_address_ids(found, cx));
                if applied.is_err() {
                    return;
                }
            }
        })
        .detach();
    }

    /// Stores what the lookups found; an address with no user id is asked for again later.
    fn apply_address_ids(&mut self, found: Vec<(String, Option<String>)>, cx: &mut Context<Self>) {
        let mut user_ids = Vec::new();
        for (address, user_id) in found {
            let lookup = match user_id {
                Some(user_id) => {
                    user_ids.push(user_id.clone());
                    data::AddressLookup::Found(user_id)
                }
                None => data::AddressLookup::Missing(std::time::Instant::now()),
            };
            self.directory.address_ids.insert(address, lookup);
        }
        if !user_ids.is_empty() {
            self.request_avatars(user_ids, cx);
            cx.emit(AppEvent::Directory);
            cx.notify();
        }
    }

    pub fn request_avatars(&mut self, user_ids: Vec<String>, cx: &mut Context<Self>) {
        let wanted = self.directory.missing_avatars(user_ids);
        if wanted.is_empty() {
            return;
        }
        // Mark pending up front so scrolling does not queue duplicate loads, and run SQLite reads
        // plus any >480 px avatar shrink off the UI thread. A photo already on disk therefore
        // paints on the next frame instead of in this one.
        self.directory.mark_avatars_pending(&wanted);
        let store = self.store.clone();
        let personal = self.mode.context == crate::account_context::TeamsContext::Personal;
        let generation = self.directory.next_avatar_generation();
        cx.spawn(async move |this, cx| {
            let (cached, to_fetch) = cx
                .background_executor()
                .spawn(async move {
                    let now = chrono::Utc::now();
                    let mut cached = Vec::new();
                    let mut to_fetch = Vec::new();
                    for user_id in wanted {
                        let entry = load_cached_avatar(&store, personal, &user_id, now);
                        if let Some(avatar) = entry.state {
                            cached.push((user_id.clone(), avatar));
                        }
                        if entry.needs_fetch {
                            to_fetch.push(user_id);
                        }
                    }
                    (cached, to_fetch)
                })
                .await;
            let _ = this.update(cx, |state, cx| {
                let mut changed = false;
                for (user_id, avatar) in cached {
                    if state
                        .directory
                        .set_avatar_if_newer(&user_id, avatar, generation)
                    {
                        changed = true;
                    }
                }
                if state.fetch_avatars_from_backend(to_fetch, cx) {
                    changed = true;
                }
                state.release_retired_avatar_textures(cx);
                if changed {
                    cx.emit(AppEvent::Directory);
                    cx.notify();
                }
            });
        })
        .detach();
    }

    fn fetch_avatars_from_backend(&mut self, keys: Vec<String>, cx: &mut Context<Self>) -> bool {
        if keys.is_empty() {
            return false;
        }
        let log = self.diagnostics.clone();
        if let Some(engine) = self.engine.clone() {
            self.directory.mark_avatars_pending(&keys);
            let done = data::fetch_avatars(&engine, keys.clone());
            self.on_done(done, cx, move |state, cx| {
                state.resolve_pending_avatars(&keys);
                state.release_retired_avatar_textures(cx);
                cx.emit(AppEvent::Directory);
                cx.notify();
            });
            true
        } else if let Some(session) = self.personal_session.clone() {
            self.directory.mark_avatars_pending(&keys);
            let generation = self.directory.next_avatar_generation();
            let store = self.store.clone();
            let (tx, mut rx) =
                tokio::sync::mpsc::unbounded_channel::<(String, Option<data::AvatarState>, bool)>();
            app_base::runtime::handle().spawn(async move {
                for key in keys {
                    let previous = store.avatar(&key).ok().flatten();
                    let previous_bytes = previous.as_ref().and_then(|r| r.bytes.as_deref());
                    let had_bytes = previous_bytes.is_some_and(|b| !b.is_empty());
                    let result = if let Some(url) = key.strip_prefix("chat-picture:") {
                        chatsvc::personal::download_image(&session, url).await
                    } else {
                        chatsvc::personal::download_avatar(&session, &key).await
                    };
                    match result {
                        Ok(image) if !image.bytes.is_empty() => {
                            let changed = previous_bytes != Some(image.bytes.as_slice());
                            let _ = store.upsert_avatar(&store::AvatarRecord {
                                user_id: key.clone(),
                                bytes: Some(image.bytes.clone()),
                                content_type: image.content_type.clone(),
                                fetched_at: chrono::Utc::now(),
                            });
                            if changed || !had_bytes {
                                let state = data::avatar_state_from(
                                    &image.content_type,
                                    image.bytes,
                                    store::is_bot_id(&key),
                                );
                                let _ = tx.send((key, Some(state), false));
                            }
                        }
                        Err(chatsvc::Error::Session(session::Error::Api {
                            status: 404, ..
                        })) => {
                            let _ = store.upsert_avatar(&store::AvatarRecord {
                                user_id: key.clone(),
                                bytes: None,
                                content_type: NO_PERSONAL_PICTURE.to_owned(),
                                fetched_at: chrono::Utc::now(),
                            });
                            let _ = tx.send((key, Some(data::AvatarState::Missing), false));
                        }
                        Ok(_)
                        | Err(chatsvc::Error::Session(session::Error::Api {
                            status: 400, ..
                        })) => {
                            if had_bytes {
                                log.record_debug(format!("personal avatar refresh returned empty or 400; keeping cached photo"));
                                log.record(
                                    "personal avatar: kept cached photo after empty/400 response",
                                );
                            } else {
                                let _ = store.upsert_avatar(&store::AvatarRecord {
                                    user_id: key.clone(),
                                    bytes: None,
                                    content_type: NO_PERSONAL_PICTURE.to_owned(),
                                    fetched_at: chrono::Utc::now(),
                                });
                                let _ = tx.send((key, Some(data::AvatarState::Missing), false));
                            }
                        }
                        Err(error) => {
                            log.record_debug(format!("personal avatar failed: {error}"));
                            log.record(format!("personal avatar: {error}"));
                            if !had_bytes {
                                let _ = tx.send((key, None, true));
                            }
                        }
                    }
                }
            });
            cx.spawn(async move |this, cx| {
                while let Some((key, avatar, mark_failed)) = rx.recv().await {
                    let _ = this.update(cx, |state, cx| {
                        let changed = match avatar {
                            Some(avatar) => state
                                .directory
                                .set_avatar_if_newer(&key, avatar, generation),
                            None if mark_failed => {
                                state.directory.mark_avatar_failed(&key);
                                true
                            }
                            None => false,
                        };
                        state.release_retired_avatar_textures(cx);
                        if changed {
                            cx.emit(AppEvent::Directory);
                            cx.notify();
                        }
                    });
                }
            })
            .detach();
            true
        } else {
            if self.mode.demo {
                for user_id in &keys {
                    if matches!(
                        self.directory.avatars.get(user_id),
                        Some(data::AvatarState::Pending)
                    ) {
                        self.directory.avatars.remove(user_id);
                    }
                }
            } else {
                // They stay pending, so nothing asks for them a second time before the queue does.
                self.directory.queue_avatars_for_refresh(keys);
            }
            false
        }
    }

    fn prefetch_images(
        &mut self,
        mut images: std::vec::IntoIter<ImageRef>,
        cx: &mut Context<Self>,
    ) {
        let Some(engine) = &self.engine else { return };
        let Some(image) = self
            .directory
            .next_image_prefetch(&mut images, |image| engine.image_path(image).is_some())
        else {
            return;
        };
        let done = data::fetch_image(engine, image.clone());
        cx.spawn(async move |this, cx| {
            let succeeded = matches!(done.await, Ok(Ok(())));
            this.update(cx, |state, cx| {
                if state.directory.finish_image_prefetch(&image.url, succeeded) {
                    if succeeded {
                        state.request_images(vec![image], cx);
                    } else {
                        state.changed(cx);
                    }
                }
                state.prefetch_images(images, cx);
            })
            .ok();
        })
        .detach();
    }

    /// Whether [`Self::request_images`] has anyone to download with now: the engine, a personal
    /// session or the demo. Before sign-in finishes it drops what it is asked for.
    pub fn can_request_images(&self) -> bool {
        self.engine.is_some() || self.mode.demo || self.personal_session.is_some()
    }

    pub fn request_images(&mut self, images: Vec<ImageRef>, cx: &mut Context<Self>) {
        self.request_images_by(images, data::fetch_image, cx);
    }

    /// Like [`Self::request_images`] for pictures nobody looks at yet (a toast's org emoji). Its
    /// outcome never puts the chat's own request on cooldown, see [`Directory::start_quiet_image`].
    pub fn prefetch_images_quietly(&mut self, images: Vec<ImageRef>, cx: &mut Context<Self>) {
        let Some(engine) = self.engine.clone() else {
            // The demo draws its emoji from bundled files. Teams Free has no org emoji.
            if self.mode.demo {
                self.request_images(images, cx);
            }
            return;
        };
        for image in images {
            if !self.directory.start_quiet_image(&image.url) {
                continue;
            }
            let done = data::fetch_image(&engine, image.clone());
            cx.spawn(async move |this, cx| {
                // Another fetch of the same picture answers at once without it: look for the file.
                let _ = done.await;
                this.update(cx, |state, cx| {
                    let path = state
                        .engine
                        .as_ref()
                        .and_then(|engine| engine.image_path(&image));
                    if state
                        .directory
                        .finish_quiet_image(&image.url, path.as_deref())
                    {
                        cx.emit(AppEvent::Images(vec![image.url.clone()]));
                        state.changed(cx);
                    }
                })
                .ok();
            })
            .detach();
        }
    }

    pub fn custom_emoji_loading(&self) -> bool {
        self.custom_emoji_deferred || self.custom_emoji_task.is_some()
    }

    /// The custom emoji the pickers offer. Before the engine is up (offline at start, or during
    /// sign-in) only those whose picture is here: a picker of names would be no use.
    /// [`Self::load_custom_emoji`] draws the saved ones and tells the pickers once it has.
    pub fn offered_custom_emoji(&self) -> Vec<String> {
        self.custom_emoji
            .iter()
            .filter(|key| self.offers_custom_emoji_key(key))
            .cloned()
            .collect()
    }

    /// Whether [`Self::offered_custom_emoji`] has any, without building the list: pickers ask while
    /// they draw.
    pub fn has_offered_custom_emoji(&self) -> bool {
        if self.can_request_images() {
            return !self.custom_emoji.is_empty();
        }
        self.custom_emoji
            .iter()
            .any(|key| self.offers_custom_emoji_key(key))
    }

    /// The fun picker's custom emoji switch: something to offer, or a catalog on its way.
    pub fn has_custom_emoji_switch(&self) -> bool {
        let fetching = self.can_request_images() && self.custom_emoji_loading();
        fetching || self.has_offered_custom_emoji()
    }

    fn offers_custom_emoji_key(&self, key: &str) -> bool {
        self.can_request_images()
            || chatsvc::custom_emoji(key)
                .is_some_and(|emoji| self.directory.image(&emoji.image_url()).is_some())
    }

    /// Before the engine is up: draws the custom emoji saved by an earlier run, once their folder is
    /// read, and tells the pickers. A picker asking again during the read waits for the same answer.
    fn offer_saved_custom_emoji(&mut self, cx: &mut Context<Self>) {
        let Some(reading) = self.saved_pictures.reading(cx) else {
            let offered = self.offered_custom_emoji().len();
            self.draw_saved_custom_emoji(cx);
            if self.offered_custom_emoji().len() != offered {
                cx.emit(AppEvent::CustomEmoji);
            }
            return;
        };
        if std::mem::replace(&mut self.offering_saved_custom_emoji, true) {
            return;
        }
        cx.spawn(async move |this, cx| {
            reading.await;
            this.update(cx, |state, cx| {
                state.offering_saved_custom_emoji = false;
                state.draw_saved_custom_emoji(cx);
                // Always: a chat waiting for the same read may have drawn these pictures first,
                // so the offer can have grown since the picker built its rows.
                cx.emit(AppEvent::CustomEmoji);
            })
            .ok();
        })
        .detach();
    }

    fn draw_saved_custom_emoji(&mut self, cx: &mut Context<Self>) {
        let urls: Vec<String> = self
            .custom_emoji
            .iter()
            .filter_map(|key| chatsvc::custom_emoji(key))
            .map(|emoji| emoji.image_url())
            .collect();
        self.saved_images(urls, cx);
    }

    fn custom_emoji_engine(&mut self, now: Instant) -> Option<Arc<Engine>> {
        // A cached chat can accept input before we know the account type.
        // Teams Free never supplies a Graph engine or an organization catalog.
        if self.mode.demo
            || self.personal_session.is_some()
            || self.custom_emoji_task.is_some()
            || self
                .custom_emoji_next_request
                .is_some_and(|next| now < next)
        {
            return None;
        }
        self.custom_emoji_deferred = self.engine.is_none();
        self.engine.clone()
    }

    /// After an emoji was added or deleted. A list still on its way may be older, so it is read again.
    pub(crate) fn change_custom_emoji(
        &mut self,
        change: impl FnOnce(&mut Vec<String>),
        cx: &mut Context<Self>,
    ) {
        let mut keys = self.custom_emoji.clone();
        change(&mut keys);
        if self.mode.demo {
            self.custom_emoji = keys;
        } else {
            let was_loading = self.custom_emoji_task.is_some();
            self.finish_custom_emoji(Some(keys), Instant::now());
            if was_loading {
                self.custom_emoji_next_request = None;
                self.load_custom_emoji(cx);
            }
        }
        cx.emit(AppEvent::CustomEmoji);
    }

    fn finish_custom_emoji(&mut self, keys: Option<Vec<String>>, now: Instant) {
        use std::time::Duration;
        self.custom_emoji_task = None;
        let delay = if let Some(keys) = keys {
            // The saved list already matches what this run started with or last fetched, unless
            // saving it failed.
            if keys != self.custom_emoji || !self.custom_emoji_saved {
                self.custom_emoji_saved = match teams_core::store_custom_emoji(&self.store, &keys) {
                    Ok(()) => true,
                    Err(error) => {
                        self.diagnostics
                            .record_debug(format!("custom emoji catalog not saved: {error}"));
                        false
                    }
                };
            }
            self.custom_emoji = keys;
            Duration::from_secs(300)
        } else {
            // Keep a previous catalog and avoid retrying on every colon or picker open.
            Duration::from_secs(30)
        };
        self.custom_emoji_next_request = Some(now + delay);
    }

    /// All composers and reaction pickers in this account share one catalog and request.
    pub fn load_custom_emoji(&mut self, cx: &mut Context<Self>) {
        if !self.can_request_images() {
            self.offer_saved_custom_emoji(cx);
        }
        let Some(engine) = self.custom_emoji_engine(Instant::now()) else {
            return;
        };
        let receiver = crate::runtime::spawn(async move {
            CustomEmojis::new(engine.remote().session()).catalog().await
        });
        self.custom_emoji_task = Some(cx.spawn(async move |this, cx| {
            let emojis = receiver.await.ok().and_then(Result::ok);
            this.update(cx, |this, cx| {
                let keys = emojis.map(|emojis| this.keep_emoji_origins(emojis));
                this.finish_custom_emoji(keys, Instant::now());
                cx.emit(AppEvent::CustomEmoji);
            })
            .ok();
        }));
    }

    /// Whether public card pictures can be fetched: the view only draws cached files.
    pub fn loads_public_images(&self) -> bool {
        self.engine
            .as_ref()
            .is_some_and(|engine| engine.has_image_dir())
    }

    /// Fetches the pictures of a card outside a message row (a task dialog): the account's ones and,
    /// see [`Self::request_public_card_images`], the public ones.
    pub fn request_card_images(
        &mut self,
        cards: &[teams_core::AdaptiveCard],
        cx: &mut Context<Self>,
    ) {
        let account: Vec<ImageRef> = data::account_card_images(cards)
            .filter(|image| self.directory.image(&image.url).is_none())
            .collect();
        if !account.is_empty() {
            self.request_images(account, cx);
        }
        self.request_public_card_images(cards, cx);
    }

    /// Public pictures (a card's hero image) that are not in yet: fetched through the Teams proxy,
    /// so the row knows their size and is measured again once they are in.
    pub fn request_public_card_images(
        &mut self,
        cards: &[teams_core::AdaptiveCard],
        cx: &mut Context<Self>,
    ) {
        if !self.loads_public_images() {
            return;
        }
        let missing: Vec<ImageRef> = data::public_card_images(cards)
            .filter(|image| self.directory.image(&image.url).is_none())
            .collect();
        if !missing.is_empty() {
            self.request_images_by(missing, data::fetch_public_image, cx);
        }
    }

    /// Pictures of a calendar invite. Anyone can send one, so like a card's they come through the
    /// Teams proxy: the sender's server must not learn who opened the event, nor name a host here.
    pub fn request_invite_images(&mut self, images: Vec<ImageRef>, cx: &mut Context<Self>) {
        let (account, public): (Vec<_>, Vec<_>) = images
            .into_iter()
            .filter(|image| self.directory.image(&image.url).is_none())
            .partition(|image| teams_core::is_account_image_url(&image.url));
        if !account.is_empty() {
            self.request_images(account, cx);
        }
        let public: Vec<_> = public
            .into_iter()
            .filter(|image| teams_core::is_remote_image_url(&image.url))
            .collect();
        if !public.is_empty() && self.loads_public_images() {
            self.request_images_by(public, data::fetch_public_image, cx);
        }
    }

    fn request_images_by(
        &mut self,
        images: Vec<ImageRef>,
        fetch: fn(&Arc<Engine>, ImageRef) -> data::Done,
        cx: &mut Context<Self>,
    ) {
        let Some(engine) = self.engine.clone() else {
            if self.mode.demo {
                self.request_demo_emoticons(images, cx);
            } else if let Some(session) = self.personal_session.clone() {
                self.request_personal_images(session, images, cx);
            } else {
                self.saved_images(images.into_iter().map(|image| image.url), cx);
            }
            return;
        };
        let wanted = self
            .directory
            .images_to_request(images.iter().map(|image| image.url.clone()));
        let mut changed = false;
        for image in images
            .into_iter()
            .filter(|image| wanted.contains(&image.url))
        {
            match engine.image_path(&image) {
                Some(path) => {
                    self.directory.set_image(&image.url, &path);
                    changed = true;
                }
                None => {
                    let started = Instant::now();
                    let done = fetch(&engine, image.clone());
                    let log = self.diagnostics.clone();
                    cx.spawn(async move |this, cx| {
                        let failure = match done.await {
                            Ok(Ok(())) => None,
                            Ok(Err(error)) => Some(error),
                            Err(_) => Some("cancelled".to_owned()),
                        };
                        let elapsed = started.elapsed();
                        if elapsed.as_secs() >= 5 {
                            log.record(format!(
                                "images: preview fetch took {} ms, success={}",
                                elapsed.as_millis(),
                                failure.is_none()
                            ));
                        }
                        if let Some(failure) = failure {
                            let host = image
                                .url
                                .split("://")
                                .nth(1)
                                .and_then(|rest| rest.split('/').next())
                                .unwrap_or_default();
                            // The failure can carry the whole address of a shared file.
                            let reason = failure.split(" (http").next().unwrap_or_default();
                            log.record_debug(format!("image from {host} not loaded: {reason}"));
                            this.update(cx, |state, cx| {
                                state.directory.mark_image_failed(&image.url);
                                // Redraw the failed-image placeholder.
                                cx.emit(AppEvent::Images(vec![image.url.clone()]));
                                state.changed(cx);
                            })
                            .ok();
                        }
                    })
                    .detach();
                }
            }
        }
        if changed {
            cx.emit(AppEvent::Images(wanted));
            cx.notify();
        }
    }

    /// The demo has no account to fetch images with; Teams emoticon images are public, so the demo
    /// downloads those itself, as the jumbo emoji do, and shows emoji in text as Teams does.
    fn request_demo_emoticons(&mut self, images: Vec<ImageRef>, cx: &mut Context<Self>) {
        let wanted = self.directory.images_to_request(
            images
                .into_iter()
                .map(|image| image.url)
                .filter(|url| url.starts_with(chatsvc::teams_cdn::EMOTICON_BASE_URL)),
        );
        if !self.mode.demo_downloads {
            for url in &wanted {
                self.directory.mark_image_failed(url);
            }
            return;
        }
        for url in wanted {
            let download = app_base::runtime::spawn(data::download_demo_emoticon(url.clone()));
            cx.spawn(async move |this, cx| {
                let path = download.await.ok().flatten();
                this.update(cx, |state, cx| {
                    match path {
                        Some(path) => state.directory.set_image(&url, &path),
                        None => state.directory.mark_image_failed(&url),
                    }
                    cx.emit(AppEvent::Images(vec![url]));
                    cx.notify();
                })
                .ok();
            })
            .detach();
        }
    }

    /// Personal Teams Free has no Graph SyncEngine; inline AMS and public images download
    /// through the personal page-fetch session (or anonymous HTTP for public CDN/GIF URLs)
    /// and cache on disk so GPUI can render them instead of staying on "Loading image".
    fn request_personal_images(
        &mut self,
        session: session::Session,
        images: Vec<ImageRef>,
        cx: &mut Context<Self>,
    ) {
        let Some(cache) = self.saved_pictures.index() else {
            let failed: Vec<String> = images.iter().map(|image| image.url.clone()).collect();
            for url in &failed {
                self.directory.mark_image_failed(url);
            }
            if !failed.is_empty() {
                cx.emit(AppEvent::Images(failed));
                cx.notify();
            }
            return;
        };
        let wanted = self
            .directory
            .images_to_request(images.iter().map(|image| image.url.clone()));
        let mut seen = std::collections::HashSet::new();
        let mut changed = false;
        for image in images
            .into_iter()
            .filter(|image| wanted.contains(&image.url) && seen.insert(image.url.clone()))
        {
            if let Some(path) = cache.path(image.key()) {
                self.directory.set_image(&image.url, &path);
                changed = true;
                continue;
            }
            let session = session.clone();
            let cache = cache.clone();
            let key = image.key().to_owned();
            let url = image.url.clone();
            let log = self.diagnostics.clone();
            cx.spawn(async move |this, cx| {
                let downloaded = app_base::runtime::spawn(async move {
                    download_personal_image(&session, &cache, &key).await
                })
                .await;
                let path = match downloaded {
                    Ok(Ok(path)) => Some(path),
                    Ok(Err(error)) => {
                        log.record_debug(format!("personal image not loaded: {error}"));
                        None
                    }
                    Err(_) => None,
                };
                let _ = this.update(cx, |state, cx| {
                    match path {
                        Some(path) => state.directory.set_image(&url, &path),
                        None => state.directory.mark_image_failed(&url),
                    }
                    cx.emit(AppEvent::Images(vec![url]));
                    state.changed(cx);
                });
            })
            .detach();
        }
        if changed {
            cx.emit(AppEvent::Images(wanted));
            cx.notify();
        }
    }

    pub fn jump_to_message(
        &mut self,
        selection: Selection,
        message_id: String,
        cx: &mut Context<Self>,
    ) {
        self.jump_to(
            MessageJump {
                selection,
                message_id,
                root_message_id: None,
            },
            cx,
        );
    }

    pub fn jump_to(&mut self, jump: MessageJump, cx: &mut Context<Self>) {
        let selection = jump.selection.clone();
        self.pending_jump = Some(jump);
        if self.is_open(&selection) {
            if self.close_pages() {
                cx.emit(AppEvent::Sidebar);
                cx.notify();
            }
            cx.emit(AppEvent::Jump);
            self.read_kept_unread(selection.conversation_id(), cx);
        } else {
            self.select(selection, cx);
        }
        cx.emit(AppEvent::ShowConversation);
    }

    pub(crate) fn close_pages(&mut self) -> bool {
        let left_contacts = std::mem::take(&mut self.contacts.open);
        let left_quick_view = self.quick_view.take().is_some();
        let left_manage_team = self.manage_team.take().is_some();
        let left_manage_channel = self.manage_channel.take().is_some();
        let left_join_teams = self.join_teams.take().is_some();
        let left_all_teams = self.all_teams.take().is_some();
        let left_search_page = self.search_page.take().is_some();
        let left_organization = self.organization.take().is_some();
        let left_document = self.document.take().is_some();
        let left_app_page = self.app_page.take().is_some();
        left_quick_view
            || left_manage_team
            || left_manage_channel
            || left_join_teams
            || left_all_teams
            || left_search_page
            || left_organization
            || left_contacts
            || left_document
            || left_app_page
    }

    fn on_done(
        &self,
        done: data::Done,
        cx: &mut Context<Self>,
        then: impl FnOnce(&mut Self, &mut Context<Self>) + 'static,
    ) {
        cx.spawn(async move |this, cx| {
            let _ = done.await;
            this.update(cx, |state, cx| then(state, cx)).ok();
        })
        .detach();
    }

    fn cached_avatar_for_mode(&self, user_id: &str) -> CachedAvatar {
        load_cached_avatar(
            &self.store,
            self.mode.context == crate::account_context::TeamsContext::Personal,
            user_id,
            chrono::Utc::now(),
        )
    }

    pub(crate) fn release_retired_avatar_textures(&mut self, cx: &mut Context<Self>) {
        let retired = self.directory.drain_retired_avatar_textures();
        if retired.is_empty() {
            return;
        }
        // Invalidate cached scenes before freeing atlas tiles, matching emoticon picker eviction.
        cx.refresh_windows();
        cx.defer(move |cx| {
            for texture in retired {
                cx.drop_image(texture, None);
            }
        });
    }

    fn resolve_pending_avatars(&mut self, requested: &[String]) {
        for user_id in self.directory.pending_avatars() {
            match self.cached_avatar_for_mode(&user_id).state {
                Some(cached) => self.directory.set_avatar(&user_id, cached),
                None if requested.contains(&user_id) => self.directory.mark_avatar_failed(&user_id),
                None => {}
            }
        }
    }

    fn sync_presence(&mut self) -> Vec<String> {
        let mut user_ids = self.directory.requested_presence_ids();
        let mut seen: HashSet<String> = user_ids.iter().cloned().collect();
        for person in &self.followed_presence {
            if seen.insert(person.user_id.clone()) {
                user_ids.push(person.user_id.clone());
            }
        }
        self.sync_presence_for(&user_ids, true)
    }

    fn sync_presence_for(&mut self, user_ids: &[String], stamp_fresh: bool) -> Vec<String> {
        let Some(engine) = self.engine.clone() else {
            return Vec::new();
        };
        let own_user_id = self.directory.me.as_ref().map(|me| me.user_id.clone());
        let own_oof_known = self.out_of_office.is_some() || self.server_out_of_office.is_some();
        user_ids
            .iter()
            .cloned()
            .filter(|user_id| {
                let Some(raw_kind) = data::presence_kind(&engine, user_id) else {
                    return false;
                };
                let raw_activity = data::presence_activity(&engine, user_id);
                let (kind, activity) = crate::out_of_office::effective_presence(
                    user_id,
                    own_user_id.as_deref(),
                    &self.own_status,
                    own_oof_known,
                    raw_kind,
                    raw_activity,
                );
                let activity_changed = self.directory.set_activity(user_id, activity);
                let previous = self.directory.presence_of(user_id);
                // After a failed read, only a different value shows that the engine heard of them.
                let unheard = self.directory.presence_retry.contains(user_id)
                    && self
                        .directory
                        .presence
                        .get(user_id)
                        .map(|(known, _)| *known)
                        == Some(kind);
                let changed = if stamp_fresh && !unheard {
                    self.directory.set_presence(user_id, kind)
                } else {
                    self.directory.set_presence_keeping_time(user_id, kind)
                };
                if changed {
                    self.note_followed_change(user_id, previous, kind);
                }
                changed || activity_changed
            })
            .collect()
    }

    /// Personal Teams Free has no Graph engine, so Trouter presence writes straight to the
    /// directory with the same value mapping the work path uses.
    fn apply_personal_presence(
        &mut self,
        updates: Vec<PresenceUpdate>,
        generation: u64,
        cx: &mut Context<Self>,
    ) {
        if self.personal_session.is_none() || self.personal_realtime_generation != generation {
            return;
        }
        let received = updates.len();
        let concerns_me = self
            .directory
            .me
            .as_ref()
            .is_some_and(|me| updates.iter().any(|update| update.user_id == me.user_id));
        if concerns_me {
            self.refresh_own_status(cx);
        }
        let mut changed = Vec::new();
        for update in updates {
            let activity = update
                .activity
                .as_deref()
                .and_then(Activity::from_service)
                .filter(|activity| *activity != Activity::OutOfOffice);
            let kind = data::shown_presence(
                Availability::from_service(&update.availability),
                activity,
                update.out_of_office,
            );
            let activity_changed = self.directory.set_activity(&update.user_id, activity);
            let presence_changed = self.directory.set_presence(&update.user_id, kind);
            if activity_changed || presence_changed {
                changed.push(update.user_id);
            }
        }
        self.diagnostics.record_debug(format!(
            "personal presence: {received} updates, {} changed",
            changed.len()
        ));
        if changed.is_empty() {
            return;
        }
        self.directory.save_presence(&self.store, &changed);
        cx.emit(AppEvent::Directory);
        cx.notify();
    }

    fn finish_personal_presence_request(
        &mut self,
        ids: &[String],
        generation: u64,
        presences: Vec<chatsvc::presence::UserPresence>,
        cx: &mut Context<Self>,
    ) {
        let live =
            self.personal_session.is_some() && self.personal_realtime_generation == generation;
        let mut detail_changed = false;
        if live {
            let mut updates = Vec::with_capacity(presences.len());
            for presence in presences {
                let hide_offline_badge =
                    presence.availability == "Offline" && presence.device_type.is_none();
                detail_changed |= self.directory.set_presence_detail(
                    &presence.user_id,
                    presence.is_off_work(),
                    presence.last_active_at,
                );
                detail_changed |= self
                    .directory
                    .set_hide_offline_badge(&presence.user_id, hide_offline_badge);
                detail_changed |= self
                    .directory
                    .set_device_type(&presence.user_id, presence.device_type.clone());
                updates.push(PresenceUpdate {
                    user_id: presence.user_id,
                    availability: presence.availability,
                    activity: presence.activity,
                    out_of_office: presence.out_of_office,
                });
            }
            self.apply_personal_presence(updates, generation, cx);
        }
        let loading_cleared = self.directory.settle_presence(ids);
        if detail_changed || loading_cleared {
            cx.emit(AppEvent::Directory);
            cx.notify();
        }
    }

    fn should_replace_personal_call_launcher(&self, old_session_revoked: bool) -> bool {
        let call_active = self.call.is_some() || self.held_call.is_some();
        old_session_revoked && !call_active
    }

    fn refresh_personal_call_launcher(
        &mut self,
        old_session_revoked: bool,
        cx: &mut Context<Self>,
    ) {
        if self.should_replace_personal_call_launcher(old_session_revoked) {
            if let Some(launcher) = self.call_launcher.take() {
                self.personal_call_stop = launcher.shutdown();
            }
            let had_rings = !self.rings.is_empty();
            self.rings = Rings::default();
            if had_rings {
                cx.emit(AppEvent::Ring);
            }
        }
        self.ensure_personal_call_launcher(cx);
    }

    fn ensure_personal_call_launcher(&mut self, cx: &mut Context<Self>) {
        if self.call_launcher.is_some() || self.mode.read_only || self.mode.no_window {
            return;
        }
        let Some(session) = self.personal_session.clone() else {
            return;
        };
        let Some(me) = self.directory.me.as_ref() else {
            return;
        };
        if me.user_id.is_empty() {
            return;
        }
        let identity = calling::signaling::SelfIdentity {
            object_id: chatsvc::personal::mri_for_user_id(&me.user_id),
            display_name: me.display_name.clone(),
        };
        let (ring_tx, mut ring_rx) = tokio::sync::mpsc::unbounded_channel::<calling::EngineEvent>();
        let after = self.personal_call_stop.take();
        let launcher = crate::call::launcher::CallLauncher::start_personal_from_session_after(
            session,
            !self.mode.read_only,
            identity,
            after,
            self.diagnostics.clone(),
            move |event| {
                let _ = ring_tx.send(event);
            },
        );
        launcher.set_default_camera(self.call_camera.clone());
        launcher.set_default_mic(self.call_mic);
        let generation = self.personal_realtime_generation;
        let expected_launcher = launcher.clone();
        self.call_launcher = Some(launcher);
        cx.spawn(async move |this, cx| {
            while let Some(event) = ring_rx.recv().await {
                let updated = this.update(cx, |state, cx| {
                    if state.personal_session.is_none()
                        || state.personal_realtime_generation != generation
                        || !state
                            .call_launcher
                            .as_ref()
                            .is_some_and(|current| Arc::ptr_eq(current, &expected_launcher))
                    {
                        return false;
                    }
                    state.on_engine_event(event, cx);
                    cx.notify();
                    true
                });
                if !matches!(updated, Ok(true)) {
                    break;
                }
            }
        })
        .detach();
    }

    fn start_personal_realtime(&mut self, session: session::Session, cx: &mut Context<Self>) {
        if self.personal_realtime_started {
            return;
        }
        let generation = self.personal_realtime_generation;
        let activity = self.personal_activity.clone();
        let link_session = session.clone();
        let somebody_there = match &activity {
            Some(activity) => *activity.activity.borrow(),
            None => !self.mode.no_window,
        };
        let log = self.diagnostics.clone();
        cx.spawn(async move |this, cx| {
            let retry = Arc::new(tokio::sync::Notify::new());
            let start_retry = retry.clone();
            // The Trouter client is built with Tokio timers and sockets, so it has to start on
            // the network runtime. The GPUI executor only waits for the result.
            let started = app_base::runtime::spawn(async move {
                let config = RealtimeConfig {
                    retry: Some(start_retry),
                    initially_active: somebody_there,
                    ..RealtimeConfig::personal()
                };
                Realtime::start_with(&session, config).await
            });
            let mut realtime = match started.await {
                Ok(Ok(realtime)) => {
                    // Only a successful start disables retries; a transient failure must not
                    // leave personal presence disabled for the whole process.
                    let current = this.update(cx, |state, _| {
                        if state.personal_realtime_generation != generation
                            || state.personal_session.is_none()
                        {
                            return false;
                        }
                        state.personal_realtime_started = true;
                        true
                    });
                    if !matches!(current, Ok(true)) {
                        let _ = app_base::runtime::spawn(async move {
                            realtime.stop().await;
                        })
                        .await;
                        return;
                    }
                    realtime
                }
                Ok(Err(error)) => {
                    log.record(format!("personal realtime: start failed: {error}"));
                    return;
                }
                Err(_) => {
                    log.record("personal realtime: start task dropped".to_owned());
                    return;
                }
            };
            let (forward_tx, mut forward_rx) =
                tokio::sync::mpsc::unbounded_channel::<PersonalLoopEvent>();
            let mut wake_rx = crate::wake::subscribe();
            let bridge_log = log.clone();
            let bridge = app_base::runtime::spawn(async move {
                let log = bridge_log;
                let liveness = realtime.liveness();
                let resend = Arc::new(tokio::sync::Notify::new());
                let (mut activity, unregister) = match activity {
                    Some(activity) => (activity.activity, activity.presence),
                    None => (
                        tokio::sync::watch::channel(somebody_there).1,
                        Default::default(),
                    ),
                };
                let link = crate::presence_link::start_personal(
                    &link_session,
                    activity.clone(),
                    resend.clone(),
                    &unregister,
                    log.clone(),
                );
                let mut probe_task: Option<crate::wake::AbortOnDrop> = None;
                let mut wake_open = true;
                loop {
                    tokio::select! {
                        event = realtime.recv() => {
                            let Some(event) = event else { break };
                            let signal = match &event {
                                RealtimeEvent::Endpoint(endpoint) => Some(
                                    LinkSignal::Endpoint(endpoint.endpoint_id.clone()),
                                ),
                                RealtimeEvent::Status(status) => {
                                    crate::backend::link_signal_for(status.kind)
                                }
                                _ => None,
                            };
                            if let Some(signal) = signal {
                                let _ = link.send(signal);
                            }
                            if forward_tx.send(PersonalLoopEvent::Realtime(event)).is_err() {
                                break;
                            }
                        }
                        Ok(()) = activity.changed() => {
                            realtime.set_activity(*activity.borrow_and_update());
                        }
                        _ = resend.notified() => realtime.resend_activity(),
                        wake = crate::wake::next(&mut wake_rx), if wake_open => {
                            let Some(wake_event) = wake else {
                                wake_open = false;
                                continue;
                            };
                            if probe_task.as_ref().is_some_and(|task| !task.is_finished()) {
                                log.record("wake: personal realtime probe skipped (already in flight)");
                                continue;
                            }
                            let liveness = liveness.clone();
                            let retry = retry.clone();
                            let forward_tx = forward_tx.clone();
                            let log = log.clone();
                            probe_task = Some(crate::wake::AbortOnDrop(tokio::spawn(async move {
                                let started = Instant::now();
                                let outcome =
                                    liveness.confirm_after_wake(crate::wake::CONFIRM_WAIT).await;
                                log.record(format!(
                                    "wake: personal realtime probe {outcome:?} in {}ms (source={})",
                                    started.elapsed().as_millis(),
                                    wake_event.source
                                ));
                                if handle_personal_wake(&outcome, &retry) {
                                    let _ = forward_tx.send(PersonalLoopEvent::Wake);
                                }
                            })));
                        }
                        _ = forward_tx.closed() => break,
                    }
                }
                drop(probe_task);
                realtime.stop().await;
            });
            while let Some(item) = forward_rx.recv().await {
                let live = this
                    .update(cx, |state, _| {
                        state.personal_realtime_generation == generation
                            && state.personal_session.is_some()
                    })
                    .unwrap_or(false);
                if !live {
                    break;
                }
                match item {
                    PersonalLoopEvent::Realtime(RealtimeEvent::Presence(updates)) => {
                        let _ = this.update(cx, |state, cx| {
                            state.apply_personal_presence(updates, generation, cx);
                        });
                    }
                    PersonalLoopEvent::Realtime(RealtimeEvent::Endpoint(endpoint)) => {
                        let _ = this.update(cx, |state, cx| {
                            state.personal_presence.endpoint = Some(endpoint);
                            state.follow_personal_status(cx);
                        });
                    }
                    PersonalLoopEvent::Realtime(RealtimeEvent::Message(message))
                        if matches!(
                            message.kind,
                            chatsvc::EventKind::NewMessage
                                | chatsvc::EventKind::MessageUpdate
                                | chatsvc::EventKind::ThreadUpdate
                        ) =>
                    {
                        let _ = this.update(cx, |state, _| {
                            if let Some(wake) = &state.personal_sync_wake {
                                wake.notify_one();
                            }
                        });
                    }
                    PersonalLoopEvent::Realtime(RealtimeEvent::Status(status))
                        if status.kind != StatusKind::Connected =>
                    {
                        if status.kind == StatusKind::MessageLoss {
                            let _ = this.update(cx, |state, _| {
                                if let Some(wake) = &state.personal_sync_wake {
                                    wake.notify_one();
                                }
                            });
                        }
                        log.record(format!(
                            "personal realtime: {:?} {}",
                            status.kind, status.detail
                        ));
                    }
                    PersonalLoopEvent::Wake => {
                        let _ = this.update(cx, |state, cx| {
                            state.handle_personal_realtime_wake(generation, cx);
                        });
                    }
                    PersonalLoopEvent::Realtime(_) => {}
                }
            }
            drop(forward_rx);
            let _ = bridge.await;
            let _ = this.update(cx, |state, _| {
                state.finish_personal_realtime(generation);
            });
        })
        .detach();
    }

    fn handle_personal_realtime_wake(&mut self, generation: u64, cx: &mut Context<Self>) {
        if self.personal_realtime_generation != generation || self.personal_session.is_none() {
            return;
        }
        // Force a fresh read: monotonic time may pause during sleep, making cached presence
        // timestamps look newer than they are.
        self.refresh_requested_presence_inner(true, cx);
        self.refresh_own_status(cx);
    }

    fn finish_personal_realtime(&mut self, generation: u64) {
        if self.personal_realtime_generation == generation {
            self.personal_realtime_started = false;
        }
    }

    pub fn presence_pushed(&self) -> bool {
        self.live == LiveState::Live
    }

    pub fn needs_presence_request(&self, user_id: &str) -> bool {
        !self.directory.presence_pending(user_id)
            && self
                .directory
                .needs_presence(user_id, Instant::now(), self.presence_pushed())
    }

    pub fn request_presence(&mut self, user_ids: Vec<String>, cx: &mut Context<Self>) {
        self.request_presence_inner(user_ids, false, cx);
    }

    fn request_presence_inner(
        &mut self,
        user_ids: Vec<String>,
        force: bool,
        cx: &mut Context<Self>,
    ) {
        let now = Instant::now();
        let pushed = self.live == LiveState::Live;
        let wanted = if force {
            let mut seen = HashSet::new();
            user_ids
                .into_iter()
                .filter(|user_id| {
                    !self.directory.presence_pending(user_id) && seen.insert(user_id.clone())
                })
                .collect()
        } else {
            self.directory.stale_presence(user_ids, now, pushed)
        };
        if wanted.is_empty() {
            return;
        }
        if self.engine.is_none() && self.personal_session.is_none() {
            // Nothing can answer: only clear what an earlier session left loading. Marking these
            // pending again would notify on every frame that asks for them.
            if self.directory.settle_presence(&wanted) {
                cx.emit(AppEvent::Directory);
                cx.notify();
            }
            return;
        }
        self.directory.mark_presence_pending(&wanted);
        let log = self.diagnostics.clone();
        if let Some(engine) = self.engine.clone() {
            self.directory.mark_presence_requested(&wanted, now);
            drop(data::watch_presence(&engine, wanted.clone()));
            let done = data::refresh_presence(&engine, wanted.clone(), log.clone());
            let requested = wanted.clone();
            cx.spawn(async move |this, cx| {
                let failed = !matches!(done.await, Ok(Ok(())));
                let _ = this.update(cx, |state, cx| {
                    let changed = state.sync_presence_for(&requested, !failed);
                    if failed {
                        state.directory.presence_read_failed(&requested, now);
                    }
                    state.announce_followed_changes(cx);
                    state.directory.save_presence(&state.store, &changed);
                    let loading_cleared = state.directory.settle_presence(&requested);
                    if loading_cleared || !changed.is_empty() {
                        cx.emit(AppEvent::Directory);
                        cx.notify();
                    }
                });
            })
            .detach();
        } else if let Some(session) = self.personal_session.clone() {
            // Personal Teams Free has no Graph engine, so presence is read through the same
            // page-fetch session the personal chats use.
            self.directory.mark_presence_requested(&wanted, now);
            let ids = wanted.clone();
            let generation = self.personal_realtime_generation;
            cx.spawn(async move |this, cx| {
                if session.is_revoked() {
                    let _ = this.update(cx, |state, cx| {
                        if state.directory.settle_presence(&ids) {
                            cx.emit(AppEvent::Directory);
                            cx.notify();
                        }
                    });
                    return;
                }
                let transport = chatsvc::personal::PersonalCookieTransport::new(&session);
                let lookups = ids.clone();
                let found = app_base::runtime::spawn(async move {
                    chatsvc::personal::presences(&transport, &lookups).await
                })
                .await;
                let presences = match found {
                    Ok(Ok(presences)) => presences,
                    Ok(Err(error)) => {
                        log.record(format!("personal presence: {error}"));
                        Vec::new()
                    }
                    Err(_) => {
                        log.record("personal presence: task dropped".to_owned());
                        Vec::new()
                    }
                };
                let _ = this.update(cx, |state, cx| {
                    state.finish_personal_presence_request(&ids, generation, presences, cx);
                });
            })
            .detach();
        }
    }

    /// Starts the single 45s background presence timer owned by this `AppState` so polling
    /// continues while minimized or closed to the tray without accumulating timers on reopen.
    pub fn ensure_presence_refresh_timer(&mut self, cx: &mut Context<Self>) {
        if self.mode.demo || self.presence_refresh_task.is_some() {
            return;
        }
        self.presence_refresh_task = Some(cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor()
                    .timer(std::time::Duration::from_secs(45))
                    .await;
                let keep_going = this.update(cx, |state, cx| {
                    if !state.mode.demo {
                        state.refresh_requested_presence(cx);
                    }
                });
                if keep_going.is_err() {
                    break;
                }
            }
        }));
    }

    /// Refreshes presence for contacts already shown in the app (including while minimized
    /// or closed to tray, when GPUI stops rendering frames that would trigger `request_presence`).
    pub fn refresh_requested_presence(&mut self, cx: &mut Context<Self>) {
        self.refresh_requested_presence_inner(false, cx);
    }

    fn refresh_requested_presence_inner(&mut self, force: bool, cx: &mut Context<Self>) {
        if self.engine.is_none()
            && !self
                .personal_session
                .as_ref()
                .is_some_and(|session| !session.is_revoked())
        {
            return;
        }
        self.directory.trim_requested_presence();
        let mut seen = HashSet::new();
        let mut ids = Vec::new();
        for id in self.directory.requested_presence_ids() {
            if seen.insert(id.clone()) {
                ids.push(id);
            }
        }
        for person in &self.followed_presence {
            if seen.insert(person.user_id.clone()) {
                ids.push(person.user_id.clone());
            }
        }
        let stale: Vec<String> = if force {
            ids.into_iter()
                .filter(|user_id| !self.directory.presence_pending(user_id))
                .collect()
        } else {
            self.directory
                .stale_presence(ids, Instant::now(), self.live == LiveState::Live)
        };
        if stale.is_empty() {
            return;
        }
        if self.engine.is_none()
            && let Some(session) = self.personal_session.clone()
        {
            let expected = match self
                .store
                .meta(crate::personal_sync::PERSONAL_CACHE_ACCOUNT)
            {
                Ok(value) => value,
                Err(_) => return,
            };
            if let Some(expected) = expected {
                let generation = self.personal_realtime_generation;
                let log = self.diagnostics.clone();
                cx.spawn(async move |this, cx| {
                    let check = app_base::runtime::spawn(async move {
                        crate::personal_sync::check_personal_session(
                            &log,
                            &session,
                            Some(&expected),
                        )
                        .await
                    })
                    .await;
                    if !matches!(check, Ok(session::PersonalAccountCheck::Match)) {
                        return;
                    }
                    let _ = this.update(cx, |state, cx| {
                        if state.personal_realtime_generation != generation {
                            return;
                        }
                        for batch in stale.chunks(chatsvc::presence::MAX_PRESENCE_IDS / 3) {
                            state.request_presence_inner(batch.to_vec(), force, cx);
                        }
                    });
                })
                .detach();
                return;
            }
            for batch in stale.chunks(chatsvc::presence::MAX_PRESENCE_IDS / 3) {
                self.request_presence_inner(batch.to_vec(), force, cx);
            }
            return;
        }
        for batch in stale.chunks(chatsvc::presence::MAX_PRESENCE_IDS) {
            self.request_presence_inner(batch.to_vec(), force, cx);
        }
    }

    pub fn move_chat(
        &mut self,
        conversation_id: &str,
        folder_id: Option<&str>,
        cx: &mut Context<Self>,
    ) {
        self.place_chat(conversation_id, folder_id, None, cx);
    }

    pub fn drop_chat_on(
        &mut self,
        conversation_id: &str,
        target_conversation_id: &str,
        edge: data::DropEdge,
        folder_id: &str,
        cx: &mut Context<Self>,
    ) {
        if conversation_id == target_conversation_id {
            return;
        }
        let Some(slot) =
            self.directory
                .drop_slot(folder_id, conversation_id, target_conversation_id, edge)
        else {
            return;
        };
        self.place_chat(conversation_id, Some(folder_id), Some(slot), cx);
    }

    pub fn place_chat(
        &mut self,
        conversation_id: &str,
        folder_id: Option<&str>,
        index: Option<usize>,
        cx: &mut Context<Self>,
    ) {
        // Demo moves stay local; a real account waits for the sync engine.
        let Some(engine) = self.chat_action_engine(cx) else {
            return;
        };
        let previous_folder = self
            .directory
            .folder_of(conversation_id)
            .map(|folder| folder.id.clone());
        self.directory.place(conversation_id, folder_id, index);
        let saved = engine.and_then(|engine| {
            save_section_change(
                &engine,
                conversation_id,
                folder_id,
                previous_folder.as_deref(),
                index,
            )
        });
        if let Some(saved) = saved {
            self.reload_after_section_change(saved, cx);
        }
        cx.emit(AppEvent::Sidebar);
        cx.notify();
    }

    /// Reloads the sidebar; after a failure the store still has the old section.
    fn reload_after_section_change(&self, saved: data::Done, cx: &mut Context<Self>) {
        let log = self.diagnostics.clone();
        cx.spawn(async move |this, cx| {
            let failed = section_change_failed(&log, saved.await);
            this.update(cx, |state, cx| {
                state.reload_directory();
                state.release_retired_avatar_textures(cx);
                if failed {
                    state.raise_notice(app_base::ui_locale::tr("chat_menu.move_failed"), None, cx);
                }
                cx.emit(AppEvent::Sidebar);
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// A read receipt only needs sending for a chat the sidebar still shows as unread;
    /// opening a read chat must leave the server's `consumptionhorizon` alone.
    fn writes_read_horizon(chat: Option<&store::ChatRecord>) -> bool {
        chat.is_some_and(|chat| chat.unread)
    }

    pub fn mark_chat_read(&mut self, conversation_id: &str, cx: &mut Context<Self>) {
        self.read_chats(&[conversation_id.to_owned()], cx);
    }

    fn read_chats(&mut self, conversation_ids: &[String], cx: &mut Context<Self>) {
        let personal = self.personal_session.is_some()
            || self.mode.context == crate::account_context::TeamsContext::Personal;
        if !self.mode.demo && !self.mode.read_only && !personal {
            for conversation_id in conversation_ids {
                self.stop_keeping_unread(conversation_id);
            }
            self.send_work_read_marks(conversation_ids, cx);
            return;
        }
        let mut changed = false;
        for conversation_id in conversation_ids {
            changed |= self.read_chat(conversation_id, cx);
        }
        match conversation_ids {
            _ if !changed => {}
            [conversation_id] => self.show_changed_chat(conversation_id, cx),
            _ => self.reload_sidebar(cx),
        }
    }

    /// In demo mode and for a personal account: clears the badge in the store and sends the
    /// receipt. True when the sidebar must reload.
    fn read_chat(&mut self, conversation_id: &str, cx: &mut Context<Self>) -> bool {
        self.stop_keeping_unread(conversation_id);
        if self.mode.demo {
            let Some(chat) = self
                .sidebar
                .chats
                .iter()
                .find(|chat| chat.id == conversation_id)
            else {
                return false;
            };
            let mut read = chat.clone();
            read.unread = false;
            let _ = self.store.upsert_chats(&[read]);
            return true;
        }
        if self.mode.read_only {
            return false;
        }
        // Personal Teams Free lists no read state, so the local mark is all the badge has; the
        // consumer `consumptionhorizon` receipt follows and stays pending until it lands.
        let now = chrono::Utc::now();
        let chat = self.store.chat(conversation_id).ok().flatten();
        let was_unread = Self::writes_read_horizon(chat.as_ref());
        let last_message_at = chat.and_then(|chat| chat.last_message_at).unwrap_or(now);
        // Read up to what the receipt says, not now: a message the receipt misses stays unread.
        let _ = self.store.mark_chat_read(conversation_id, last_message_at);
        let log = self.diagnostics.clone();
        if self.engine.is_none() {
            let session = self
                .personal_session
                .clone()
                .filter(|session| !session.is_revoked());
            // A chat that already looked read has no new receipt, but a receipt that failed on
            // an earlier open is still pending. Keep the server value untouched otherwise.
            // A withdrawn session still records the horizon: the successor retries what is pending.
            let horizon = if was_unread {
                Some(chatsvc::read_horizon::read_up_to(last_message_at, now))
            } else if session.is_some() {
                let mut pending = self
                    .pending_receipts
                    .lock()
                    .unwrap_or_else(|error| error.into_inner());
                pending.remove(conversation_id)
            } else {
                None
            };
            let Some(horizon) = horizon else {
                return true;
            };
            let conversation_id = conversation_id.to_owned();
            let pending = self.pending_receipts.clone();
            pending
                .lock()
                .unwrap_or_else(|error| error.into_inner())
                .insert(conversation_id.clone(), horizon.clone());
            let Some(session) = session else {
                return true;
            };
            let turns = self.personal_mark_turns.clone();
            drop(crate::runtime::spawn(async move {
                if session.is_revoked() {
                    return;
                }
                match send_personal_read(
                    &session,
                    &turns,
                    &pending,
                    &conversation_id,
                    &horizon,
                    now,
                )
                .await
                {
                    Ok(()) => {}
                    Err(error) => {
                        // The badge already cleared locally; the receipt stays pending and is
                        // retried on the next open or when the personal session reconnects.
                        log.record(format!("personal read horizon: {error}"));
                    }
                }
            }));
            return true;
        }
        true
    }

    /// Clearing the badges walks the whole list, so it happens once for all marks.
    fn send_work_read_marks(&mut self, conversation_ids: &[String], cx: &mut Context<Self>) {
        let mut sent = false;
        for conversation_id in conversation_ids {
            sent |= self.send_work_read_mark(conversation_id, cx);
        }
        if sent {
            self.clear_badges_of_read_marks_on_their_way();
            cx.emit(AppEvent::Sidebar);
            cx.notify();
        }
    }

    /// The badge goes at once, as in Teams, but the store keeps the conversation unread until
    /// Teams has the read mark (`mark_read` stores it then), so a failed one brings the badge
    /// back. Without a connection nothing is sent; the open conversation is read again when it
    /// is back. True when the mark is on its way.
    fn send_work_read_mark(&mut self, conversation_id: &str, cx: &mut Context<Self>) -> bool {
        let Some(engine) = self.engine.clone() else {
            return false;
        };
        if matches!(
            self.connection,
            ConnectionState::Connecting | ConnectionState::NoBrowser
        ) || !self
            .work_read_marks
            .begin(conversation_id, std::time::Instant::now())
        {
            return false;
        }
        let conversation_id = conversation_id.to_owned();
        let request_id = conversation_id.clone();
        let reader = engine.clone();
        let done = crate::runtime::spawn(async move {
            tokio::time::timeout(
                crate::read_receipt::ANSWER_WITHIN,
                reader.mark_read(&request_id),
            )
            .await
        });
        cx.spawn(async move |this, cx| {
            let result = done.await;
            this.update(cx, |state, cx| {
                let sent = matches!(result, Ok(Ok(Ok(()))));
                state
                    .work_read_marks
                    .finish(&conversation_id, sent, std::time::Instant::now());
                if sent && engine.is_marked_unread(&conversation_id) {
                    // Another device has marked it after the read.
                    state.follow_unread_mark(conversation_id.clone(), true);
                }
                // Discard stale loads so they cannot restore the unread badge.
                state.sidebar_load.local_change();
                state.reload_sidebar_after_sync(cx);
                match result {
                    Ok(Ok(Ok(()))) => {}
                    Ok(Ok(Err(error))) => state.diagnostics.record_debug(format!(
                        "read mark not sent, the conversation stays unread: {}",
                        crate::read_receipt::failure_kind(&error)
                    )),
                    Ok(Err(_)) => state.diagnostics.record_debug(format!(
                        "read mark not answered, the conversation stays unread"
                    )),
                    Err(_) => state
                        .diagnostics
                        .record_debug(format!("read mark not sent, the conversation stays unread")),
                }
            })
            .ok();
        })
        .detach();
        true
    }

    fn clear_badges_of_read_marks_on_their_way(&mut self) {
        let marks = &self.work_read_marks;
        for chat in &mut self.sidebar.chats {
            chat.unread &= !marks.is_on_its_way(&chat.id);
        }
        for team in &mut self.sidebar.teams {
            for channel in &mut team.channels {
                channel.unread &= !marks.is_on_its_way(&channel.id);
            }
            team.mentions
                .retain(|channel_id, _| !marks.is_on_its_way(channel_id));
        }
    }

    /// Retry receipts that failed while the personal session was unavailable.
    fn resend_pending_receipts(&self, session: &session::Session) {
        if self.mode.read_only || session.is_revoked() {
            return;
        }
        let pending: Vec<(String, String)> = self
            .pending_receipts
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .iter()
            .map(|(conversation_id, horizon)| (conversation_id.clone(), horizon.clone()))
            .collect();
        for (conversation_id, horizon) in pending {
            let log = self.diagnostics.clone();
            let session = session.clone();
            let pending = self.pending_receipts.clone();
            let turns = self.personal_mark_turns.clone();
            drop(crate::runtime::spawn(async move {
                if session.is_revoked() {
                    return;
                }
                match send_personal_read(
                    &session,
                    &turns,
                    &pending,
                    &conversation_id,
                    &horizon,
                    chrono::Utc::now(),
                )
                .await
                {
                    Ok(()) => {}
                    Err(error) => {
                        log.record(format!("personal read horizon retry: {error}"));
                    }
                }
            }));
        }
    }

    pub fn mark_channel_read(&mut self, channel_id: &str, cx: &mut Context<Self>) {
        self.read_channels(&[channel_id.to_owned()], cx);
    }

    fn read_channels(&mut self, channel_ids: &[String], cx: &mut Context<Self>) {
        if self.mode.read_only || channel_ids.is_empty() {
            return;
        }
        if self.mode.demo {
            for channel_id in channel_ids {
                let _ = self.store.mark_channel_read(channel_id);
            }
            self.show_changed_teams(cx);
            return;
        }
        self.send_work_read_marks(channel_ids, cx);
    }

    /// Reads the channels that sit in a chat folder, such as the favorite ones.
    pub fn mark_folder_channels_read(&mut self, cx: &mut Context<Self>) {
        let folders = &self.directory.folders;
        let channels = self.sidebar.channels_once().map(|(_, channel)| channel);
        let unread: Vec<String> = channels
            .filter(|channel| channel.unread)
            .filter(|channel| {
                folders
                    .iter()
                    .any(|folder| folder.conversation_ids.contains(&channel.id))
            })
            .map(|channel| channel.id.clone())
            .collect();
        self.read_channels(&unread, cx);
    }

    pub fn mark_all_channels_read(&mut self, cx: &mut Context<Self>) {
        if self.marking_channels_read {
            return;
        }
        let Some(engine_or_demo) = self.chat_action_engine(cx) else {
            return;
        };
        let Some(engine) = engine_or_demo else {
            let _ = self.store.mark_all_channels_read();
            self.show_changed_teams(cx);
            return;
        };
        self.marking_channels_read = true;
        self.run_chat_action(
            app_base::ui_locale::tr("sidebar.mark_all_read"),
            async move { engine.mark_all_channels_read().await },
            |state, _| state.marking_channels_read = false,
            |state, cx| {
                state.marking_channels_read = false;
                state.show_changed_teams(cx);
            },
            cx,
        );
    }

    pub fn open_quick_view(&mut self, view: QuickView, cx: &mut Context<Self>) {
        if let Some(pending) = &self.prejoin {
            self.cancel_prejoin(pending.id, cx);
        }
        self.new_chat = false;
        self.search_page = None;
        self.organization = None;
        self.all_teams = None;
        self.contacts.open = false;
        self.document = None;
        self.app_page = None;
        self.quick_view = Some(view);
        match view {
            QuickView::Saved => self.refresh_saved(cx),
            QuickView::Reminders => self.refresh_reminders(cx),
            _ => {}
        }
        cx.emit(AppEvent::Sidebar);
        cx.notify();
    }

    pub fn close_quick_view(&mut self, cx: &mut Context<Self>) {
        if self.quick_view.take().is_some() {
            cx.emit(AppEvent::Sidebar);
            cx.notify();
        }
    }

    pub fn start_new_chat(&mut self, cx: &mut Context<Self>) {
        self.quick_view = None;
        self.search_page = None;
        self.organization = None;
        self.all_teams = None;
        self.contacts.open = false;
        self.document = None;
        self.app_page = None;
        self.new_chat = true;
        self.pending_jump = None;
        cx.emit(AppEvent::Selection);
        cx.notify();
        cx.emit(AppEvent::ShowConversation);
    }

    /// Throws one new chat away: the open one, or else the one that would open next.
    pub fn discard_new_chat(&mut self, cx: &mut Context<Self>) {
        self.new_chat_kept = false;
        if self.new_chat {
            self.new_chat_discarded = true;
            self.close_new_chat(cx);
        } else {
            cx.emit(AppEvent::Sidebar);
            cx.notify();
        }
    }

    pub fn close_new_chat(&mut self, cx: &mut Context<Self>) {
        if !self.new_chat {
            return;
        }
        self.new_chat = false;
        cx.emit(AppEvent::Selection);
        cx.notify();
    }

    pub fn select(&mut self, selection: Selection, cx: &mut Context<Self>) {
        if let Some(pending) = &self.prejoin {
            self.cancel_prejoin(pending.id, cx);
        }
        self.call_end = None;
        let was_drafting = std::mem::take(&mut self.new_chat);
        let left_page = self.close_pages();
        if !was_drafting && self.selection.as_ref() == Some(&selection) {
            if left_page {
                cx.emit(AppEvent::Sidebar);
                cx.notify();
            }
            self.read_kept_unread(selection.conversation_id(), cx);
            return;
        }
        // A jump whose conversation was left before its rows landed must not run on a later visit.
        self.pending_jump
            .take_if(|jump| jump.selection != selection);
        let conversation_id = selection.conversation_id().to_owned();
        self.selection = Some(selection);
        self.stop_keeping_unread(&conversation_id);
        self.forward_selection = None;
        cx.emit(AppEvent::Selection);
        cx.notify();
        self.refresh_live_meeting(&conversation_id, cx);
        self.refresh_language_stamps(&conversation_id, cx);
        self.refresh_partner_absence(&conversation_id, cx);
    }

    /// Also shows a conversation that is selected already, behind Calls or another window.
    pub fn show_conversation(&mut self, selection: Selection, cx: &mut Context<Self>) {
        self.select(selection, cx);
        cx.emit(AppEvent::ShowConversation);
    }

    /// Changes when the user goes somewhere else, so that a slow answer does not take them back.
    pub(crate) fn place(&self) -> (Option<Selection>, bool, usize) {
        (self.selection.clone(), self.new_chat, self.times_left)
    }

    /// An empty `message_id` opens the conversation as a whole.
    pub fn open_message(
        &mut self,
        selection: Selection,
        message_id: String,
        cx: &mut Context<Self>,
    ) {
        if !message_id.is_empty() {
            self.jump_to_message(selection, message_id, cx);
            return;
        }
        let already_open = self.is_open(&selection);
        self.show_conversation(selection, cx);
        if already_open {
            // Still emitted so that the view scrolls to the newest message.
            cx.emit(AppEvent::Selection);
            cx.notify();
        }
    }

    /// Whether the conversation is selected and no new chat covers it.
    fn is_open(&self, selection: &Selection) -> bool {
        !self.new_chat && self.selection.as_ref() == Some(selection)
    }

    /// A click on a channel in the sidebar. A click on the channel already open also leaves an
    /// open post, as in Teams, where picking the same channel shows its posts again.
    pub fn select_channel_from_sidebar(&mut self, channel_id: &str, cx: &mut Context<Self>) {
        let selection = Selection::Channel(channel_id.to_owned());
        let again = self.is_open(&selection);
        self.select(selection, cx);
        if again {
            // A post still opening from Activity or search must not open after this click.
            self.pending_jump = None;
            cx.emit(AppEvent::ChannelPicked(channel_id.to_owned()));
        }
    }

    /// A click on the channel's row under `team_id`.
    pub fn select_channel_in_team(
        &mut self,
        channel_id: &str,
        team_id: &str,
        cx: &mut Context<Self>,
    ) {
        if self.picked_channel_team.as_deref() != Some(team_id) {
            self.picked_channel_team = Some(team_id.to_owned());
            cx.emit(AppEvent::Sidebar);
            cx.notify();
        }
        self.select_channel_from_sidebar(channel_id, cx);
    }

    /// The team the channel counts as shown in: the one clicked, else the first that lists it.
    pub fn channel_team(&self, channel_id: &str) -> Option<&SidebarTeam> {
        let holds = |team: &&SidebarTeam| team.channels.iter().any(|c| c.id == channel_id);
        let picked = self.picked_channel_team.as_deref();
        (self.sidebar.teams.iter())
            .find(|team| picked == Some(team.team.id.as_str()) && holds(team))
            .or_else(|| self.sidebar.teams.iter().find(holds))
    }

    fn rekey_chat(
        &mut self,
        old_id: &str,
        new_id: String,
        kept_target_draft: bool,
        cx: &mut Context<Self>,
    ) {
        self.refresh_local_previews(cx);
        let mut call_rekeyed = false;
        for id in [
            self.call
                .as_mut()
                .and_then(|call| call.conversation_id.as_mut()),
            self.held_call
                .as_mut()
                .and_then(|call| call.conversation_id.as_mut()),
            self.call_end
                .as_mut()
                .and_then(|end| end.conversation_id.as_mut()),
            self.prejoin
                .as_mut()
                .and_then(|prejoin| prejoin.join.conversation_id.as_mut()),
        ]
        .into_iter()
        .flatten()
        {
            if id == old_id {
                id.clone_from(&new_id);
                call_rekeyed = true;
            }
        }
        if let Some(Selection::Chat(selected)) = &mut self.selection
            && selected == old_id
        {
            selected.clone_from(&new_id);
        }
        self.failed_edits.rekey(old_id, &new_id);
        cx.emit(AppEvent::ChatRekeyed {
            old_id: old_id.to_owned(),
            new_id,
            kept_target_draft,
        });
        if call_rekeyed {
            cx.emit(AppEvent::Call);
        }
        self.reload_sidebar(cx);
    }

    fn apply_typing(&mut self, event: TypingEvent, cx: &mut Context<Self>) {
        let is_me = self
            .directory
            .me
            .as_ref()
            .is_some_and(|me| me.user_id == event.user_id);
        if is_me {
            return;
        }
        if event.active {
            let display_name = match event.display_name.trim() {
                "" => crate::people::resolve_names(self, std::slice::from_ref(&event.user_id))
                    .remove(&event.user_id)
                    .unwrap_or_default(),
                _ => event.display_name.clone(),
            };
            self.typing.start(
                &event.conversation_id,
                &event.user_id,
                &display_name,
                Instant::now(),
                event.received_at,
            );
            self.request_avatars(vec![event.user_id.clone()], cx);
            self.schedule_typing_expiry(cx);
        } else {
            self.typing.clear(&event.conversation_id, &event.user_id);
        }
        // No notify: that would draw every view again, and those that show it follow the event.
        cx.emit(AppEvent::Typing);
    }

    fn clear_typists_who_sent(&mut self, conversation_id: &str, cx: &mut Context<Self>) {
        if !self.typing.is_active(conversation_id) {
            return;
        }
        let Ok(recent) = self
            .store
            .messages(conversation_id, None, RECENT_MESSAGES_FOR_TYPING)
        else {
            return;
        };
        let mut changed = false;
        for message in recent {
            if let Some(sender_id) = message.sender_id.as_deref() {
                changed |= self
                    .typing
                    .message_from(conversation_id, sender_id, message.created_at);
            }
        }
        if changed {
            cx.emit(AppEvent::Typing);
        }
    }

    fn schedule_typing_expiry(&mut self, cx: &mut Context<Self>) {
        if self.typing_timer_running {
            return;
        }
        self.typing_timer_running = true;
        cx.spawn(async move |this, cx| {
            loop {
                let next = this.update(cx, |state, _| {
                    let next = state.typing.next_expiry();
                    state.typing_timer_running = next.is_some();
                    next
                });
                let Ok(Some(next)) = next else { return };
                cx.background_executor()
                    .timer(next.saturating_duration_since(Instant::now()))
                    .await;
                let alive = this.update(cx, |state, cx| {
                    if state.typing.expire(Instant::now()) {
                        cx.emit(AppEvent::Typing);
                    }
                });
                if alive.is_err() {
                    return;
                }
            }
        })
        .detach();
    }

    pub fn reload_sidebar(&mut self, cx: &mut Context<Self>) {
        self.sidebar_load.local_change();
        if let Ok(sidebar) = self.store.sidebar() {
            self.sidebar = sidebar;
            self.refresh_all_teams();
            name_general_channels(&mut self.sidebar);
            self.clear_badges_of_read_marks_on_their_way();
            self.apply_bot_titles();
        }
        self.calls_list.invalidate();
        if !self.mode.demo {
            self.reload_directory();
            self.release_retired_avatar_textures(cx);
            self.load_own_time_zone(cx);
        }
        cx.emit(AppEvent::Sidebar);
        cx.notify();
    }

    /// Shows a change that an action here made to one chat in the store. The other chats did not
    /// change, so they are not read again.
    pub(crate) fn show_changed_chat(&mut self, chat_id: &str, cx: &mut Context<Self>) {
        self.sidebar_load.local_change();
        let Ok(stored) = self.store.chat(chat_id) else {
            self.reload_sidebar_after_sync(cx);
            return;
        };
        let chats = &mut self.sidebar.chats;
        chats.retain(|chat| chat.id != chat_id);
        if let Some(chat) = stored {
            // The order of `Store::recent_chats`.
            let index = chats.partition_point(|other| {
                (chat.last_message_at.cmp(&other.last_message_at))
                    .then_with(|| other.id.cmp(&chat.id))
                    .is_lt()
            });
            chats.insert(index, chat);
        }
        self.clear_badges_of_read_marks_on_their_way();
        self.apply_bot_titles();
        self.calls_list.invalidate();
        if !self.mode.demo {
            let changed = self.sidebar.chats.iter().find(|chat| chat.id == chat_id);
            let unread = crate::sidebar_load::unread_of(
                self.engine.as_deref(),
                changed.map_or(&[], std::slice::from_ref),
            );
            self.directory.unread_counts.remove(chat_id);
            self.directory.unread_importance.remove(chat_id);
            self.directory.unread_counts.extend(unread.counts);
            self.directory.unread_importance.extend(unread.importance);
        }
        cx.emit(AppEvent::Sidebar);
        cx.notify();
    }

    /// Shows a change that an action here made to a team or channel in the store. The chats did
    /// not change, so they are not read again.
    pub(crate) fn show_changed_teams(&mut self, cx: &mut Context<Self>) {
        self.sidebar_load.local_change();
        let Ok(teams) = self.store.sidebar_teams() else {
            self.reload_sidebar_after_sync(cx);
            return;
        };
        self.sidebar.teams = teams;
        self.refresh_all_teams();
        name_general_channels(&mut self.sidebar);
        self.clear_badges_of_read_marks_on_their_way();
        cx.emit(AppEvent::Sidebar);
        cx.notify();
    }

    pub(crate) fn adopt_loaded_sidebar(
        &mut self,
        loaded: crate::sidebar_load::LoadedSidebar,
        cx: &mut Context<Self>,
    ) {
        self.sidebar = loaded.sidebar;
        self.moderated_channels = loaded.moderated_channels;
        self.warning_channels = loaded.warning_channels;
        self.refresh_all_teams();
        name_general_channels(&mut self.sidebar);
        self.clear_badges_of_read_marks_on_their_way();
        self.apply_bot_titles();
        self.calls_list.invalidate();
        let mut presence_changed = false;
        if !self.mode.demo {
            presence_changed = self.reload_directory_without_unread();
            self.release_retired_avatar_textures(cx);
            self.ensure_personal_call_launcher(cx);
            self.directory.unread_counts = loaded.unread.counts;
            self.directory.unread_importance = loaded.unread.importance;
            self.load_own_time_zone(cx);
        }
        cx.emit(AppEvent::Sidebar);
        if presence_changed {
            cx.emit(AppEvent::Directory);
        }
        cx.notify();
    }

    pub fn apply(&mut self, event: BackendEvent, cx: &mut Context<Self>) {
        let log = self.diagnostics.clone();
        match event {
            BackendEvent::Connection(connection) => {
                if matches!(connection, ConnectionState::LoginRequired) {
                    chatsvc::forget_skype_tokens();
                    self.unsent_sounds_from = None;
                    // A stored Teams Free session would keep sending through a tab that no
                    // longer matches the expected account. Clones in the outbox and the
                    // realtime receiver share this revoke.
                    if let Some(session) = self.personal_session.take() {
                        session.revoke();
                        cx.emit(AppEvent::PersonalSessionChanged);
                        if let Some(launcher) = self.call_launcher.take() {
                            self.personal_call_stop = launcher.shutdown();
                        }
                        let had_rings = !self.rings.is_empty();
                        self.rings = Rings::default();
                        if had_rings {
                            cx.emit(AppEvent::Ring);
                        }
                    }
                    self.personal_realtime_started = false;
                    self.personal_presence = Default::default();
                    self.personal_realtime_generation =
                        self.personal_realtime_generation.wrapping_add(1);
                }
                // A later "sign in again" from another scope must not hide the personal-account stop.
                if matches!(
                    self.connection,
                    crate::backend::ConnectionState::UnsupportedAccount
                ) && matches!(connection, crate::backend::ConnectionState::LoginRequired)
                {
                    return;
                }
                if connection == self.connection {
                    return;
                }
                self.diagnostics
                    .record(format!("connection: {connection:?}"));
                let came_online = connection == ConnectionState::Online;
                self.behind |= !matches!(
                    connection,
                    ConnectionState::Online | ConnectionState::Connecting
                );
                self.connection = connection;
                if self.connection == ConnectionState::Online {
                    // The account that signed in works: the next refusal may retry SSO off again.
                    if self.mode.context == crate::account_context::TeamsContext::Work {
                        crate::account_context::clear_os_sso_refused(&self.account);
                    }
                    cx.emit(AppEvent::Calendar(CalendarRequest::CameOnline));
                }
                self.refresh_connection_banner(cx);
                cx.emit(AppEvent::Status);
                if came_online {
                    // A read mark is only sent while online; the conversation view reads the
                    // open conversation again on a sidebar event.
                    self.work_read_marks.connection_back();
                    if std::mem::take(&mut self.account_settings_failed) {
                        self.refresh_account_settings(cx);
                    }
                    cx.emit(AppEvent::Sidebar);
                }
            }
            BackendEvent::BrowserSignIn(sign_in) => {
                if sign_in != self.browser_sign_in {
                    self.diagnostics
                        .record(format!("browser_sign_in: {sign_in:?}"));
                }
                self.browser_sign_in = sign_in;
                self.refresh_connection_banner(cx);
                cx.emit(AppEvent::Status);
                cx.notify();
            }
            BackendEvent::Workplace(workplace) => {
                self.workplace = workplace;
                cx.notify();
            }
            BackendEvent::LoginEnded(ended) => {
                self.diagnostics.record(if ended {
                    "session: Microsoft refuses new tokens, offering to sign in again"
                } else {
                    "session: Microsoft gives new tokens again"
                });
                self.login_ended = ended;
                self.refresh_connection_banner(cx);
            }
            BackendEvent::SignInHost(host) => {
                if host != self.sign_in_host {
                    self.sign_in_host = host;
                    cx.emit(AppEvent::Status);
                    cx.notify();
                }
            }
            BackendEvent::BrowserRestart(restart) => self.set_browser_restart(restart, cx),
            BackendEvent::LiveRetry(retry) => {
                self.live_retry = Some(retry);
                cx.notify();
            }
            BackendEvent::Calls(launcher, session) => {
                self.live_session = Some(session);
                launcher.set_default_camera(self.call_camera.clone());
                launcher.set_default_mic(self.call_mic);
                self.call_launcher = Some(launcher);
                if self.preview_backgrounds_pending {
                    self.prepare_preview_backgrounds(cx);
                }
                self.load_own_time_zone(cx);
                self.refresh_caption_attribution(cx);
                // A conversation reopened at start asked before calls were ready.
                if let Some(selection) = self.selection.clone() {
                    self.refresh_live_meeting(selection.conversation_id(), cx);
                }
                self.open_link_waiting_for_calls(cx);
            }
            BackendEvent::CallPresence(handle) => {
                self.set_call_presence(handle);
            }
            BackendEvent::Calendar(load) => {
                self.apply_agenda_load(load, cx);
                cx.emit(AppEvent::Calendar(CalendarRequest::AgendaPolled));
            }
            BackendEvent::CalendarNudge(nudge) => self.calendar_nudge = Some(nudge),
            BackendEvent::Ring(event) => self.on_engine_event(event, cx),
            BackendEvent::ThreadChanged(conversation_id) => {
                self.on_thread_changed(&conversation_id, cx)
            }
            BackendEvent::IncomingImages(images) => self.prefetch_images(images.into_iter(), cx),
            BackendEvent::Engine(engine) => {
                if self
                    .engine
                    .as_ref()
                    .is_some_and(|previous| !Arc::ptr_eq(previous, &engine))
                {
                    self.cancel_org_foreground_operations();
                    self.team_creation = None;
                    self.team_creation_known = false;
                    self.tag_policy = None;
                    self.creating_team = false;
                }
                self.engine = Some(engine);
                if !self.custom_emoji.is_empty() {
                    // Every custom emoji is offered now, not only the saved ones.
                    cx.emit(AppEvent::CustomEmoji);
                }
                if self.custom_emoji_deferred {
                    self.load_custom_emoji(cx);
                }
                cx.emit(AppEvent::EngineReady);
                self.resend_outbox(cx);
                self.refresh_scheduled(cx);
                self.refresh_copilot_licence(cx);
                self.refresh_team_creation(cx);
                self.refresh_tag_policy(cx);
                self.refresh_account_settings(cx);
                let mut waiting = self.directory.waiting_presence_ids();
                // Its notifications follow it, also when the window never showed this org.
                waiting.extend(self.directory.me.as_ref().map(|me| me.user_id.clone()));
                self.request_presence(waiting, cx);
                let waiting_avatars = self.directory.take_avatars_waiting_refresh();
                self.fetch_avatars_from_backend(waiting_avatars, cx);
                self.watch_followed_presence(cx);
                self.sync_followed(cx);
                self.refresh_own_status(cx);
                cx.emit(AppEvent::Status);
            }
            BackendEvent::Core(CoreEvent::ChatUnreadMarkChanged {
                chat_id,
                marked_unread,
            }) => self.follow_unread_mark(chat_id, marked_unread),
            BackendEvent::Core(CoreEvent::SidebarChanged) => self.reload_sidebar_after_sync(cx),
            BackendEvent::Core(CoreEvent::ChannelLayoutChanged { channel_id }) => {
                self.apply_channel_layout(&channel_id, cx);
            }
            BackendEvent::Core(CoreEvent::ChatRekeyed {
                old_id,
                new_id,
                kept_target_draft,
            }) => {
                self.rekey_chat(&old_id, new_id, kept_target_draft, cx);
            }
            BackendEvent::Core(CoreEvent::ActivityChanged) => cx.emit(AppEvent::Activity),
            BackendEvent::Core(
                CoreEvent::MessagesChanged { conversation_id }
                | CoreEvent::ReceiptsChanged { conversation_id },
            ) => {
                self.clear_typists_who_sent(&conversation_id, cx);
                self.refresh_language_stamps(&conversation_id, cx);
                cx.emit(AppEvent::Messages(conversation_id));
            }
            BackendEvent::Core(CoreEvent::MessagesStoredLate {
                conversation_id,
                message_ids,
            }) => self.late_arrivals.insert(&conversation_id, message_ids),
            BackendEvent::Core(CoreEvent::SuggestedReplies {
                conversation_id,
                replies,
            }) => self.keep_suggested_replies(&conversation_id, replies, cx),
            BackendEvent::Core(CoreEvent::DraftsChanged) => self.sync_drafts_soon(true, cx),
            BackendEvent::Core(CoreEvent::PostFilesNotShared) => {
                self.raise_notice(
                    app_base::ui_locale::tr("cross_post.files_not_shared"),
                    None,
                    cx,
                );
            }
            BackendEvent::Core(CoreEvent::PinsChanged { conversation_id }) => {
                self.refresh_pins(&conversation_id, cx);
            }
            BackendEvent::Core(CoreEvent::ImagesChanged { mut keys }) => {
                keys.retain(|key| self.directory.images_requested.contains(key));
                if let Some(engine) = &self.engine {
                    for key in &keys {
                        let image = ImageRef {
                            id: String::new(),
                            url: key.clone(),
                            width: None,
                            height: None,
                            alt: None,
                        };
                        if let Some(path) = engine.image_path(&image) {
                            self.directory.set_image(key, &path);
                        }
                    }
                }
                if !keys.is_empty() {
                    cx.emit(AppEvent::Images(keys));
                    // The shell draws an open task or URL dialog and does not listen to image
                    // events.
                    if self.task_dialog.is_some() || self.url_dialog.is_some() {
                        cx.emit(AppEvent::TaskDialog);
                    }
                }
            }
            BackendEvent::Core(CoreEvent::AvatarsChanged { mut user_ids }) => {
                if !self.mode.demo {
                    user_ids.retain(|user_id| self.directory.avatars.contains_key(user_id));
                }
                if !self.mode.demo && !user_ids.is_empty() {
                    let store = self.store.clone();
                    let generation = self.directory.next_avatar_generation();
                    cx.spawn(async move |this, cx| {
                        let loaded = cx
                            .background_executor()
                            .spawn(async move {
                                user_ids
                                    .into_iter()
                                    .filter_map(|user_id| {
                                        let record = store.avatar(&user_id).ok().flatten()?;
                                        let state =
                                            data::avatar_state_from_record(record, &user_id);
                                        Some((user_id, state))
                                    })
                                    .collect::<Vec<_>>()
                            })
                            .await;
                        if loaded.is_empty() {
                            return;
                        }
                        let _ = this.update(cx, |state, cx| {
                            let mut changed = false;
                            for (user_id, avatar) in loaded {
                                if state
                                    .directory
                                    .set_avatar_if_newer(&user_id, avatar, generation)
                                {
                                    changed = true;
                                }
                            }
                            state.release_retired_avatar_textures(cx);
                            if changed {
                                cx.emit(AppEvent::Directory);
                                cx.notify();
                            }
                        });
                    })
                    .detach();
                }
            }
            BackendEvent::Core(CoreEvent::PresenceChanged) => {
                let changed = self.sync_presence();
                self.announce_followed_changes(cx);
                self.directory.save_presence(&self.store, &changed);
                cx.emit(AppEvent::Directory);
                cx.notify();
            }
            BackendEvent::Core(CoreEvent::PresenceStatusChanged(status)) => {
                self.apply_own_status(status, cx);
                self.reload_directory();
                self.release_retired_avatar_textures(cx);
            }
            BackendEvent::Core(_) => {
                if !self.mode.demo {
                    self.reload_directory();
                    self.release_retired_avatar_textures(cx);
                }
                cx.emit(AppEvent::Directory);
            }
            BackendEvent::Typing(event) => self.apply_typing(event, cx),
            BackendEvent::Live(live) => {
                // Before the comparison: a second message loss in a row is a new gap.
                if matches!(
                    live,
                    LiveState::Reconnecting | LiveState::Failed | LiveState::MessageLoss
                ) {
                    self.fall_behind(cx);
                }
                if self.live == live {
                    return;
                }
                self.live = live;
                if matches!(live, LiveState::Live | LiveState::MessageLoss) {
                    self.rediscover_meetings();
                    if let Some(Selection::Chat(chat_id)) = self.selection.clone() {
                        self.refresh_suggested_replies(&chat_id, cx);
                    }
                } else {
                    self.rediscover_sooner(Utc::now());
                }
                self.refresh_connection_banner(cx);
                cx.emit(AppEvent::Status);
            }
            BackendEvent::Orgs(list) => {
                if !self.take_org_list(list) {
                    return;
                }
                self.apply_recording_rights();
                self.changed(cx);
                cx.emit(AppEvent::Status);
            }
            BackendEvent::Opener(opener) => {
                self.org_opener = Some(opener);
                cx.emit(AppEvent::Status);
            }
            BackendEvent::GuestOrgRefused(tenant_id) => {
                self.leave_refused_guest_org(&tenant_id, cx)
            }
            BackendEvent::OrgGone(org_id) => self.org_gone(&org_id, cx),
            BackendEvent::OrgSignIn { org_id, needed } => {
                let changed = if needed {
                    self.org_sign_in.insert(org_id)
                } else {
                    self.org_sign_in.remove(&org_id)
                };
                if changed {
                    cx.emit(AppEvent::Status);
                    cx.notify();
                }
            }
            BackendEvent::OrgLiveBlocked { org_id, blocked } => {
                let changed = if blocked {
                    self.org_live_blocked.insert(org_id)
                } else {
                    self.org_live_blocked.remove(&org_id)
                };
                // Status shares it with the loaded guest orgs, like the sign-in marks
                if changed {
                    cx.emit(AppEvent::Status);
                    cx.notify();
                }
            }
            BackendEvent::OrgMessage(message) => {
                if !self.orgs.is_on(&message.org) {
                    return;
                }
                self.org_unread
                    .entry(message.org.id.clone())
                    .or_default()
                    .insert(message.conversation_id.clone());
                cx.emit(AppEvent::OrgMessage(message));
                cx.notify();
            }
            BackendEvent::MayHaveMissed => self.fall_behind(cx),
            BackendEvent::Synced {
                at,
                full,
                closes_gap,
            } => {
                if full
                    && !self.mode.demo
                    && !self.mode.read_only
                    && let Some(engine) = self.engine.clone()
                {
                    crate::runtime::handle().spawn(async move {
                        if engine.retry_discarded_attachments().await.is_err() {
                            log.record("attachments: discard retry interrupted");
                        }
                    });
                }
                if full {
                    // Teams may not have answered before the sign-in; an answer it gave is reused.
                    self.refresh_copilot_licence(cx);
                    self.refresh_team_creation(cx);
                    self.refresh_tag_policy(cx);
                }
                let first = self.last_sync.is_none();
                self.last_sync = Some(at);
                let down = matches!(self.live, LiveState::Reconnecting | LiveState::Failed);
                let caught_up = closes_gap && !down && std::mem::take(&mut self.behind);
                if !first {
                    if caught_up {
                        cx.emit(AppEvent::Status);
                    }
                    return;
                }
                self.refresh_saved(cx);
                self.refresh_reminders(cx);
                cx.emit(AppEvent::Status);
            }
            BackendEvent::MissedUpdates { since, quiet } => {
                cx.emit(AppEvent::MissedUpdates { since, quiet })
            }
            BackendEvent::SyncProgress(progress) => {
                if self.sync_progress != progress {
                    self.sync_progress = progress;
                    cx.emit(AppEvent::SyncProgress);
                }
            }
            BackendEvent::SwitchToPersonal { account } => {
                if self.relaunching {
                    return;
                }
                // Custom `--database` runs share the account-context file but skip the
                // per-account instance claim. An automatic successor would then read another
                // run's handoff, so leave the stop banner up instead of writing that file.
                if self.database.is_some() {
                    self.diagnostics.record(
                        "connection: personal account handoff skipped for a custom database",
                    );
                    return;
                }
                // A handoff without an account could activate a different personal profile;
                // leave the account stop up for the user instead of relaunching blindly.
                let Some(account) = account else {
                    self.diagnostics.record(
                        "connection: personal account refusal without an account name; staying on sign-in",
                    );
                    return;
                };
                self.diagnostics
                    .record("connection: switching to the personal Teams Free path");
                let previous = crate::account_context::AccountContext::path(&self.account)
                    .map(|path| crate::account_context::AccountContext::load(&path))
                    .as_ref()
                    .and_then(previous_personal_cache_owner);
                match crate::account_context::try_adopt_personal_handoff(
                    &self.account,
                    account.clone(),
                ) {
                    Ok(_) => {
                        if let Some(previous) = previous.as_deref()
                            && !session::personal_accounts_match(previous, &account)
                        {
                            remember_personal_cache_owner(&self.account, previous);
                        }
                        if std::mem::replace(&mut self.relaunching, true) {
                            return;
                        }
                        let browser = self.browser.clone();
                        cx.spawn(async move |this, cx| {
                            if let Some(browser) = browser {
                                let carried = browser.clone();
                                let _ = app_base::runtime::spawn(async move {
                                    carried.carry_personal_session().await;
                                })
                                .await;
                            }
                            this.update(cx, |state, cx| {
                                state.relaunch_process(cx, "personal path", true, true);
                            })
                            .ok();
                        })
                        .detach();
                    }
                    Err(error) => {
                        if let Some(browser) = &self.browser {
                            browser.personal_handoff_failed();
                        }
                        self.diagnostics.record(format!(
                            "connection: could not save the personal account context: {error}"
                        ));
                        let text = app_base::ui_locale::tr("notice.generic_detail")
                            .replace("%{detail}", &error.to_string());
                        self.raise_notice(text, None, cx);
                    }
                }
            }
            BackendEvent::RetryWithoutOsSso => {
                if self.relaunching {
                    return;
                }
                self.diagnostics.record(
                    "connection: consumer token refused, retrying without OS single sign-on",
                );
                self.relaunch_once(cx, "os sso refused", true, false);
            }
            BackendEvent::PersonalActivity(activity) => self.personal_activity = Some(activity),
            BackendEvent::PersonalSyncWake(wake) => self.personal_sync_wake = Some(wake),
            BackendEvent::PersonalSession(session) => {
                let old_session_revoked = self
                    .personal_session
                    .as_ref()
                    .is_some_and(session::Session::is_revoked);
                self.personal_session = Some(session.clone());
                cx.emit(AppEvent::PersonalSessionChanged);
                let waiting = self.directory.waiting_presence_ids();
                // One request per batch: a failed one must not discard what the others found. An id
                // is asked for under up to three addresses.
                for batch in waiting.chunks(chatsvc::presence::MAX_PRESENCE_IDS / 3) {
                    self.request_presence(batch.to_vec(), cx);
                }
                let waiting_avatars = self.directory.take_avatars_waiting_refresh();
                self.fetch_avatars_from_backend(waiting_avatars, cx);
                if std::mem::take(&mut self.custom_emoji_deferred) {
                    // Release any pending shortcode and the picker's loading indicator.
                    cx.emit(AppEvent::CustomEmoji);
                }
                self.resend_pending_receipts(&session);
                self.start_personal_realtime(session.clone(), cx);
                self.refresh_own_status(cx);
                self.follow_personal_status(cx);
                self.refresh_chat_settings(cx);
                self.refresh_sound_settings(cx);
                self.refresh_personal_call_launcher(old_session_revoked, cx);
                self.resend_outbox(cx);
                cx.emit(AppEvent::Directory);
            }
        }
        cx.notify();
    }

    /// Cold-start email prompt (ADR 0031): classifies `email` via
    /// `GetUserRealm.srf` and relaunches onto the right path. A lookup failure (offline, DNS)
    /// lands on Work, same as an `Unknown` answer — the web client falls back the same way.
    pub fn submit_cold_start_email(&mut self, email: String, cx: &mut Context<Self>) {
        let email = email.trim().to_owned();
        if email.is_empty() {
            return;
        }
        let account = self.account.clone();
        cx.spawn(async move |this, cx| {
            // reqwest needs a Tokio runtime; GPUI's executor only waits for the result.
            let lookup_email = email.clone();
            let realm = match app_base::runtime::spawn(async move {
                session::user_realm::lookup_realm(&lookup_email).await
            })
            .await
            {
                Ok(Ok(realm)) => Some(realm),
                Ok(Err(_)) | Err(_) => None,
            };
            // Opening the cache can migrate it or wait for its lock.
            let typed = email.clone();
            let kept = cx
                .background_spawn(async move { kept_personal_sign_in_is(&account, &typed) })
                .await;
            this.update(cx, |state, cx| {
                state.finish_cold_start_email(&email, realm, kept, cx)
            })
            .ok();
        })
        .detach();
    }

    /// `realm` is `None` when nobody answered the lookup, `kept` as for [`cold_start`].
    fn finish_cold_start_email(
        &mut self,
        email: &str,
        realm: Option<session::RealmKind>,
        kept: Option<bool>,
        cx: &mut Context<Self>,
    ) {
        if self.relaunching {
            return;
        }
        let unfinished = WorkSignOut::path(&self.account).is_some_and(|path| path.exists());
        let start = cold_start(realm, kept, unfinished);
        // The kept work profile would sign its own account in again, whatever was typed (#782), so
        // that account is signed out first, and only after a yes. A `--database` cache does not
        // say who is signed in there.
        if start == ColdStart::WorkAlone
            && self.database.is_none()
            && !crate::account_context::work_profile_is_shared(self.account.name())
            && let Some(signed_in) = other_work_account(
                &self.own_email,
                &self.store.meta("me_upn").ok().flatten().unwrap_or_default(),
                email,
            )
        {
            self.cold_start_account_change = Some(ColdStartAccountChange {
                typed: email.to_owned(),
                signed_in,
            });
            cx.notify();
            return;
        }
        self.relaunching = true;
        let adopted = if start == ColdStart::Personal {
            let signed_in = (kept == Some(true)).then(|| email.trim().to_owned());
            crate::account_context::try_adopt_personal(&self.account, email.to_owned(), signed_in)
        } else {
            crate::account_context::try_adopt_work(&self.account, email.to_owned())
        };
        match adopted {
            Ok(_) => self.relaunch_process(cx, "cold start email", true, true),
            Err(error) => {
                self.relaunch_failed(cx, "cold start email", &error.to_string());
            }
        }
    }
}

/// The email of the work account in the cache when `typed` names another one. The cache knows it by
/// its address and by its sign-in name, which can differ.
fn other_work_account(email: &str, sign_in_name: &str, typed: &str) -> Option<String> {
    let typed = typed.trim().to_lowercase();
    let is_typed = |known: &str| known.trim().to_lowercase() == typed;
    (!email.trim().is_empty() && !is_typed(email) && !is_typed(sign_in_name))
        .then(|| email.trim().to_owned())
}

/// Where the cold start goes with the typed email.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ColdStart {
    Personal,
    /// The work window, with whatever account is signed in there.
    Work,
    /// The work window, but another account that is signed in there has to go first.
    WorkAlone,
}

/// `kept` is [`crate::personal_sync::kept_sign_in_is`] for the typed email, and `unfinished` says
/// that a removal of the work account still has files to remove.
fn cold_start(
    realm: Option<session::RealmKind>,
    kept: Option<bool>,
    unfinished: bool,
) -> ColdStart {
    use session::RealmKind::{Personal, Unknown};
    match (realm, kept) {
        (Some(Personal), None) | (Some(Personal | Unknown), Some(true)) => ColdStart::Personal,
        // No answer names no account, so nobody is asked to sign out for it. What an unfinished
        // removal left would still sign the old account in.
        (None, _) if !unfinished => ColdStart::Work,
        // Another kept personal sign-in would open its own account, whatever was typed. The work
        // window signs in the typed one and hands it over (ADR 0057).
        _ => ColdStart::WorkAlone,
    }
}

fn kept_personal_sign_in_is(account: &store::account::Account, typed: &str) -> Option<bool> {
    let path = account
        .data_local_dir()?
        .join(crate::account_context::TeamsContext::Personal.database_file());
    if !path.is_file() {
        return None;
    }
    match Store::open(&path) {
        Ok(store) => crate::personal_sync::kept_sign_in_is(&store, typed),
        Err(_) => Some(false),
    }
}

/// The personal account a slot last used, from the handoff name or the typed personal email.
fn previous_personal_cache_owner(
    context: &crate::account_context::AccountContext,
) -> Option<String> {
    context
        .personal_account
        .as_deref()
        .map(str::trim)
        .filter(|account| !account.is_empty())
        .map(str::to_owned)
        .or_else(|| {
            (context.context == crate::account_context::TeamsContext::Personal)
                .then(|| context.typed_email().map(str::to_owned))
                .flatten()
        })
}

/// Records the personal cache owner before a handoff or account switch replaces the saved name.
fn remember_personal_cache_owner(account: &store::account::Account, owner: &str) {
    let Some(dir) = account.data_local_dir() else {
        return;
    };
    let path = dir.join(crate::account_context::TeamsContext::Personal.database_file());
    if !path.is_file() {
        return;
    }
    if let Ok(store) = Store::open(&path) {
        crate::personal_sync::remember_cache_account_if_missing(&store, owner);
    }
}

/// Reading a personal chat and marking it as unread wait for each other, so the last one stays.
pub(crate) async fn personal_turn_to_mark(
    turns: &Mutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>,
    chat_id: &str,
) -> tokio::sync::OwnedMutexGuard<()> {
    let turn = {
        let mut turns = turns.lock().unwrap_or_else(|error| error.into_inner());
        turns.entry(chat_id.to_owned()).or_default().clone()
    };
    turn.lock_owned().await
}

fn is_pending_receipt(
    pending: &Mutex<HashMap<String, String>>,
    conversation_id: &str,
    horizon: &str,
) -> bool {
    pending
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .get(conversation_id)
        .is_some_and(|current| current == horizon)
}

/// Sends both the consumer read horizon and the bookmark clear (verified live on `48:notes`,
/// 2027-01-02) so a chat marked unread stays cleared on the server. Re-checks `pending` under the
/// per-chat lock so a mark-as-unread made while PUT #1 was in flight is never cleared by PUT #2.
async fn send_personal_read(
    session: &session::Session,
    turns: &Mutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>,
    pending: &Mutex<HashMap<String, String>>,
    conversation_id: &str,
    horizon: &str,
    now: chrono::DateTime<chrono::Utc>,
) -> chatsvc::Result<()> {
    let _turn = personal_turn_to_mark(turns, conversation_id).await;
    if !is_pending_receipt(pending, conversation_id, horizon) {
        return Ok(());
    }
    chatsvc::personal::read_horizon::set_read_horizon(session, conversation_id, horizon).await?;
    if !is_pending_receipt(pending, conversation_id, horizon) {
        return Ok(());
    }
    chatsvc::personal::read_horizon::set_read_bookmark(
        session,
        conversation_id,
        &chatsvc::read_horizon::cleared_bookmark(now),
    )
    .await?;
    forget_pending_receipt(pending, conversation_id, horizon);
    Ok(())
}

/// Drops a pending receipt only when this success still matches the horizon that was sent.
/// A newer horizon written after the request left stays pending for its own retry.
fn forget_pending_receipt(
    pending: &Mutex<HashMap<String, String>>,
    conversation_id: &str,
    horizon: &str,
) {
    let mut pending = pending.lock().unwrap_or_else(|error| error.into_inner());
    if pending.get(conversation_id).map(String::as_str) == Some(horizon) {
        pending.remove(conversation_id);
    }
}

impl AppState {
    fn relaunch_once(
        &mut self,
        cx: &mut Context<Self>,
        reason: &'static str,
        keep_endpoint: bool,
        drop_database: bool,
    ) {
        if std::mem::replace(&mut self.relaunching, true) {
            return;
        }
        self.relaunch_process(cx, reason, keep_endpoint, drop_database);
    }

    /// «Switch account» (banner/settings action): clears the persisted context and relaunches
    /// onto the email prompt (ADR 0031), the same cold start a fresh install gets.
    pub fn switch_account(&mut self, cx: &mut Context<Self>) {
        if std::mem::replace(&mut self.relaunching, true) {
            return;
        }
        self.diagnostics
            .record("connection: switching account, back to the email prompt");
        // The saved context goes, and with it what keeps an older request from acting.
        if let Some(request) = WorkSignOut::path(&self.account)
            && let Err(error) = WorkSignOut::leave_for_prompt(&request, self.mode.context)
        {
            self.relaunch_failed(cx, "switch account", &error.to_string());
            return;
        }
        let previous = crate::account_context::AccountContext::path(&self.account)
            .map(|path| crate::account_context::AccountContext::load(&path))
            .as_ref()
            .and_then(previous_personal_cache_owner);
        if let Some(previous) = previous.as_deref() {
            remember_personal_cache_owner(&self.account, previous);
        }
        crate::account_context::clear_and_skip_profile_detection(&self.account);
        self.link_waiting_for_calls = None;
        self.relaunch_process(cx, "switch account", false, true);
    }

    /// Stops the managed browser, then re-execs this binary. The next process reads whatever
    /// [`crate::account_context::AccountContext`] is on disk now (already updated by the
    /// caller before this runs). Normal process flags (`--read-only`, and `--endpoint` on an
    /// automatic switch) are kept; `--personal` is not, because it would override the persisted
    /// context. `--database` is dropped only when the relaunch changes the cache context.
    fn relaunch_process(
        &mut self,
        cx: &mut Context<Self>,
        reason: &'static str,
        keep_endpoint: bool,
        drop_database: bool,
    ) {
        let executable = match std::env::current_exe() {
            Ok(executable) => executable,
            Err(error) => {
                self.relaunch_failed(cx, reason, &error.to_string());
                return;
            }
        };
        if let Some(browser) = &self.browser {
            browser.stop();
        }
        let mut command = std::process::Command::new(executable);
        command.args(self.context_switch_arguments(keep_endpoint, drop_database));
        command.env(
            app_base::updater::RELAUNCH_ENV,
            std::process::id().to_string(),
        );
        match command.spawn() {
            Ok(_) => cx.quit(),
            Err(error) => self.relaunch_failed(cx, reason, &error.to_string()),
        }
    }

    /// The arguments of a start that reads its context from the file, with a message link that is
    /// still waiting for its chat.
    pub fn context_switch_arguments(
        &self,
        keep_endpoint: bool,
        drop_database: bool,
    ) -> Vec<std::ffi::OsString> {
        let mut arguments =
            app_base::start_flags::current_context_switch_arguments(keep_endpoint, drop_database);
        if let Some(link) = self.pending_link_to_keep() {
            arguments.push(app_base::orgs::OPEN_LINK_FLAG.into());
            arguments.push(link.into());
        }
        arguments
    }

    fn relaunch_failed(&mut self, cx: &mut Context<Self>, reason: &'static str, error: &str) {
        self.relaunching = false;
        self.diagnostics
            .record(format!("could not relaunch for {reason}: {error}"));
        let text = app_base::ui_locale::tr("notice.generic_detail").replace("%{detail}", error);
        self.raise_notice(text, None, cx);
    }
}

/// Marks a person without a picture. Rows saved as `not-found` came from a lookup without the
/// profile's picture address, so they are asked again.
const NO_PERSONAL_PICTURE: &str = "no-picture";
const NO_PICTURE_LIFETIME: chrono::TimeDelta = chrono::TimeDelta::days(3);
const MAX_PERSONAL_IMAGE_BYTES: usize = 20 * 1024 * 1024;

/// A move into the new section, or a removal from the old one.
fn save_section_change(
    engine: &Arc<Engine>,
    conversation_id: &str,
    folder_id: Option<&str>,
    previous_folder: Option<&str>,
    index: Option<usize>,
) -> Option<data::Done> {
    match (folder_id, previous_folder) {
        (Some(folder_id), _) => Some(data::move_to_folder(
            engine,
            conversation_id,
            folder_id,
            index,
        )),
        (None, Some(previous)) => Some(data::remove_from_folder(engine, conversation_id, previous)),
        (None, None) => None,
    }
}

/// Whether the save failed; the error text can hold folder ids, so it isn't logged.
fn section_change_failed(
    log: &SessionDiagnostics,
    saved: Result<Result<(), String>, tokio::sync::oneshot::error::RecvError>,
) -> bool {
    match saved {
        Ok(Ok(())) => false,
        Ok(Err(_)) => {
            log::warn!("section change failed");
            log.record("section change: not saved");
            true
        }
        Err(_) => true,
    }
}

struct CachedAvatar {
    state: Option<data::AvatarState>,
    needs_fetch: bool,
}

fn load_cached_avatar(
    store: &Store,
    personal: bool,
    user_id: &str,
    now: chrono::DateTime<chrono::Utc>,
) -> CachedAvatar {
    let Some(record) = store.avatar(user_id).ok().flatten() else {
        return CachedAvatar {
            state: None,
            needs_fetch: true,
        };
    };
    if personal {
        match record.bytes {
            Some(bytes) if !bytes.is_empty() => CachedAvatar {
                state: Some(data::avatar_state_from(
                    &record.content_type,
                    bytes,
                    store::is_bot_id(user_id),
                )),
                needs_fetch: record.fetched_at < teams_core::avatar_cutoff(now),
            },
            None if record.content_type == NO_PERSONAL_PICTURE
                && now - record.fetched_at < NO_PICTURE_LIFETIME =>
            {
                CachedAvatar {
                    state: Some(data::AvatarState::Missing),
                    needs_fetch: false,
                }
            }
            _ => CachedAvatar {
                state: None,
                needs_fetch: true,
            },
        }
    } else {
        let needs_fetch = record.fetched_at < teams_core::avatar_cutoff(now);
        let state = data::avatar_state_from_record(record, user_id);
        CachedAvatar {
            state: Some(state),
            needs_fetch,
        }
    }
}

fn personal_public_http_client() -> Result<&'static reqwest::Client, String> {
    static CLIENT: std::sync::OnceLock<Result<reqwest::Client, String>> =
        std::sync::OnceLock::new();
    CLIENT
        .get_or_init(|| {
            reqwest::Client::builder()
                .timeout(std::time::Duration::from_secs(20))
                .redirect(reqwest::redirect::Policy::limited(5))
                .build()
                .map_err(|error| error.to_string())
        })
        .as_ref()
        .map_err(Clone::clone)
}

async fn download_personal_image(
    session: &session::Session,
    cache: &store::ImageFileCache,
    key: &str,
) -> Result<std::path::PathBuf, String> {
    let (bytes, content_type) = if chatsvc::personal::personal_image_url(key).is_some()
        || chatsvc::personal::personal_content_download_url(key).is_some()
    {
        let image = chatsvc::personal::download_image(session, key)
            .await
            .map_err(|error| error.to_string())?;
        (image.bytes, image.content_type)
    } else if let Some(external_url) = teams_core::external_image_url(key).or_else(|| {
        key.starts_with(chatsvc::teams_cdn::EMOTICON_BASE_URL)
            .then(|| key.to_owned())
    }) {
        let client = personal_public_http_client()?;
        let mut response = client
            .get(&external_url)
            .send()
            .await
            .map_err(|error| error.to_string())?
            .error_for_status()
            .map_err(|error| error.to_string())?;
        if response
            .content_length()
            .is_some_and(|length| length > MAX_PERSONAL_IMAGE_BYTES as u64)
        {
            return Err("personal image exceeds size limit".to_owned());
        }
        let content_type = response
            .headers()
            .get(reqwest::header::CONTENT_TYPE)
            .and_then(|value| value.to_str().ok())
            .unwrap_or_default()
            .to_owned();
        let mut bytes = Vec::new();
        while let Some(chunk) = response.chunk().await.map_err(|error| error.to_string())? {
            if bytes.len() + chunk.len() > MAX_PERSONAL_IMAGE_BYTES {
                return Err("personal image exceeds size limit".to_owned());
            }
            bytes.extend_from_slice(&chunk);
        }
        (bytes, content_type)
    } else {
        return Err("unsupported personal image url".to_owned());
    };
    if bytes.is_empty() {
        return Err("empty personal image response".to_owned());
    }
    let extension = personal_image_extension(&content_type, &bytes);
    if extension == "bin" && chatsvc::personal::personal_content_download_url(key).is_some() {
        return Err("personal image response was not an image".to_owned());
    }
    cache
        .put(key, &bytes, extension)
        .map_err(|error| error.to_string())
}

fn personal_image_extension(content_type: &str, bytes: &[u8]) -> &'static str {
    let media_type = content_type
        .split(';')
        .next()
        .unwrap_or_default()
        .trim()
        .to_ascii_lowercase();
    match media_type.as_str() {
        "image/png" => "png",
        "image/jpeg" | "image/jpg" => "jpg",
        "image/gif" => "gif",
        "image/webp" => "webp",
        _ if bytes.starts_with(b"\x89PNG\r\n\x1a\n") => "png",
        _ if bytes.starts_with(b"\xFF\xD8\xFF") => "jpg",
        _ if bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a") => "gif",
        _ if bytes.len() >= 12 && &bytes[..4] == b"RIFF" && &bytes[8..12] == b"WEBP" => "webp",
        _ => "bin",
    }
}

#[cfg(any(test, feature = "test-support"))]
pub fn test_engine(store: Arc<Store>) -> Arc<Engine> {
    test_engine_without_browser(session::SessionConfig::default(), store)
}

/// An engine whose requests fail at once. Those of [`test_engine`] wait a minute for a token.
#[cfg(any(test, feature = "test-support"))]
pub fn failing_test_engine(store: Arc<Store>) -> Arc<Engine> {
    let config = session::SessionConfig {
        token_wait: std::time::Duration::ZERO,
        token_poll: std::time::Duration::from_millis(1),
        ..Default::default()
    };
    test_engine_without_browser(config, store)
}

#[cfg(any(test, feature = "test-support"))]
fn test_engine_without_browser(config: session::SessionConfig, store: Arc<Store>) -> Arc<Engine> {
    struct NoBrowser;

    impl session::Transport for NoBrowser {
        fn check(&self) -> session::BoxFuture<'_, session::Result<()>> {
            Box::pin(async { Ok(()) })
        }

        fn open(
            &self,
            _: session::App,
            _: bool,
        ) -> session::BoxFuture<'_, session::Result<Option<session::OpenedTab>>> {
            Box::pin(async { Ok(None) })
        }

        fn wake(&self, _: session::App) -> session::BoxFuture<'_, session::Result<()>> {
            Box::pin(async { Ok(()) })
        }

        fn diagnose(
            &self,
            _: &'static [session::App],
        ) -> session::BoxFuture<'_, session::Result<session::Diagnosis>> {
            Box::pin(async { Ok(session::Diagnosis::default()) })
        }
    }

    test_engine_with(Arc::new(NoBrowser), config, store)
}

/// Whose AppState a test looks at.
#[cfg(any(test, feature = "test-support"))]
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum TestAccount {
    Work,
    MemberOrg,
    Guest,
    Personal,
}

#[cfg(any(test, feature = "test-support"))]
impl AppState {
    pub fn set_test_account(&mut self, account: TestAccount) {
        use app_base::orgs::{Org, Orgs};

        self.mode.context = match account {
            TestAccount::Personal => crate::account_context::TeamsContext::Personal,
            _ => crate::account_context::TeamsContext::Work,
        };
        self.orgs = match account {
            TestAccount::MemberOrg | TestAccount::Guest => {
                let org = Org {
                    id: "00000000-0000-0000-0000-000000000002".into(),
                    name: "Fabrikam".into(),
                    guest: true,
                    member: account == TestAccount::MemberOrg,
                };
                Orgs {
                    active: Some(org.id.clone()),
                    list: vec![org],
                    ..Default::default()
                }
            }
            _ => Orgs::default(),
        };
    }
}

/// An engine whose Teams page is `browser`.
#[cfg(test)]
pub(crate) fn test_engine_in(
    browser: Arc<dyn session::Transport>,
    store: Arc<Store>,
) -> Arc<Engine> {
    test_engine_with(browser, session::SessionConfig::default(), store)
}

#[cfg(any(test, feature = "test-support"))]
fn test_engine_with(
    browser: Arc<dyn session::Transport>,
    config: session::SessionConfig,
    store: Arc<Store>,
) -> Arc<Engine> {
    let session = tokio::runtime::Builder::new_current_thread()
        .build()
        .unwrap()
        .block_on(session::Session::with_transport(browser, config))
        .unwrap();
    Arc::new(Engine::new(graph::Graph::new(session), store))
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;
    use std::sync::{Arc, Mutex};

    use chatsvc::TypingEvent;
    use chrono::{DateTime, Duration, TimeZone as _, Utc};
    use gpui_kit::{AppContext as _, TestAppContext};
    use store::{
        ChannelRecord, ChatRecord, MemberRecord, MessageRecord, SidebarTeam, Store, TeamRecord,
    };
    use teams_core::CoreEvent;

    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::Instant;

    use super::{
        AppEvent, AppState, Mode, Selection, chat_title, forget_pending_receipt, selection_for,
        selection_title,
    };
    use crate::backend::{BackendEvent, ConnectionState, LiveState};
    use crate::data::Person;
    use store::Sidebar;

    #[tokio::test]
    async fn a_section_change_fails_when_teams_refuses_it_or_the_save_is_dropped() {
        let (accepted, refused, dropped) = (
            tokio::sync::oneshot::channel(),
            tokio::sync::oneshot::channel(),
            tokio::sync::oneshot::channel::<Result<(), String>>(),
        );
        accepted.0.send(Ok(())).unwrap();
        refused.0.send(Err("403".to_owned())).unwrap();
        drop(dropped.0);

        assert!(!super::section_change_failed(
            &Default::default(),
            accepted.1.await
        ));
        assert!(super::section_change_failed(
            &Default::default(),
            refused.1.await
        ));
        assert!(super::section_change_failed(
            &Default::default(),
            dropped.1.await
        ));
    }

    #[gpui_kit::test]
    fn files_that_the_other_teams_cannot_open_are_told(cx: &mut TestAppContext) {
        let store = Arc::new(Store::open_in_memory().unwrap());
        let app = cx.new(|_| AppState::new(store, Mode::default()));
        app.update(cx, |state, cx| {
            state.apply(BackendEvent::Core(CoreEvent::PostFilesNotShared), cx);
            assert_eq!(
                state.notice.as_ref().map(|notice| notice.text.as_str()),
                Some(app_base::ui_locale::tr("cross_post.files_not_shared").as_str())
            );
        });
    }

    /// Rows saved by a lookup that could not find pictures must not hide them for good.
    #[gpui_kit::test]
    fn only_a_recent_answer_says_a_person_has_no_picture(cx: &mut TestAppContext) {
        let store = Arc::new(Store::open_in_memory().unwrap());
        let save = |user_id: &str, marker: &str, days: i64| {
            let row = store::AvatarRecord {
                user_id: user_id.into(),
                bytes: None,
                content_type: marker.into(),
                fetched_at: Utc::now() - Duration::days(days),
            };
            store.upsert_avatar(&row).unwrap();
        };
        save("old-lookup", "not-found", 0);
        save("recent", super::NO_PERSONAL_PICTURE, 1);
        save("expired", super::NO_PERSONAL_PICTURE, 4);
        let mode = Mode {
            context: crate::account_context::TeamsContext::Personal,
            ..Mode::default()
        };
        let app = cx.new(|_| AppState::new(store.clone(), mode));
        app.read_with(cx, |state, _| {
            let old = state.cached_avatar_for_mode("old-lookup");
            assert!(old.state.is_none() && old.needs_fetch);
            let recent = state.cached_avatar_for_mode("recent");
            assert!(recent.state.is_some() && !recent.needs_fetch);
            let expired = state.cached_avatar_for_mode("expired");
            assert!(expired.state.is_none() && expired.needs_fetch);
        });
    }

    fn test_avatar_png(red: u8) -> Vec<u8> {
        let mut bytes = Vec::new();
        image::RgbImage::from_pixel(4, 4, image::Rgb([red, 20, 40]))
            .write_to(
                &mut std::io::Cursor::new(&mut bytes),
                image::ImageFormat::Png,
            )
            .unwrap();
        bytes
    }

    #[gpui_kit::test]
    fn stale_cached_avatars_render_and_queue_refresh_until_connected(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let store = Arc::new(Store::open_in_memory().unwrap());
        let old_png = test_avatar_png(10);
        let save = |user_id: &str, bytes: Option<Vec<u8>>, hours_ago: i64| {
            store
                .upsert_avatar(&store::AvatarRecord {
                    user_id: user_id.into(),
                    bytes,
                    content_type: "image/png".into(),
                    fetched_at: Utc::now() - Duration::hours(hours_ago),
                })
                .unwrap();
        };
        save("stale-work", Some(old_png.clone()), 25);
        save("fresh-work", Some(old_png.clone()), 1);

        let work_app = cx.new(|_| AppState::new(store.clone(), Mode::default()));
        work_app.read_with(cx, |state, _| {
            let stale = state.cached_avatar_for_mode("stale-work");
            assert!(matches!(
                stale.state,
                Some(crate::data::AvatarState::Ready(_))
            ));
            assert!(stale.needs_fetch);
            let fresh = state.cached_avatar_for_mode("fresh-work");
            assert!(matches!(
                fresh.state,
                Some(crate::data::AvatarState::Ready(_))
            ));
            assert!(!fresh.needs_fetch);
        });

        let personal_mode = Mode {
            context: crate::account_context::TeamsContext::Personal,
            ..Mode::default()
        };
        let personal_app = cx.new(|_| AppState::new(store.clone(), personal_mode));
        personal_app.read_with(cx, |state, _| {
            let stale = state.cached_avatar_for_mode("stale-work");
            assert!(matches!(
                stale.state,
                Some(crate::data::AvatarState::Ready(_))
            ));
            assert!(stale.needs_fetch);
        });

        // Request before engine connects: stale photo is painted and queued for refresh.
        cx.update(|cx| {
            work_app.update(cx, |state, cx| {
                state.request_avatars(vec!["stale-work".into(), "fresh-work".into()], cx);
            })
        });
        cx.run_until_parked();
        work_app.read_with(cx, |state, _| {
            assert!(matches!(
                state.directory.avatar("stale-work"),
                Some(crate::data::AvatarState::Ready(_))
            ));
            assert!(
                state
                    .directory
                    .avatars_waiting_refresh
                    .contains("stale-work")
            );
            assert!(
                !state
                    .directory
                    .avatars_waiting_refresh
                    .contains("fresh-work")
            );
        });

        // Draining the queue and marking pending must preserve Ready for stale entries while
        // still marking uncached entries Pending (without spawning teams-net tasks in tests).
        cx.update(|cx| {
            work_app.update(cx, |state, _| {
                let waiting = state.directory.take_avatars_waiting_refresh();
                assert_eq!(waiting, vec!["stale-work".to_owned()]);
                assert!(state.directory.avatars_waiting_refresh.is_empty());
                state.directory.mark_avatars_pending(&waiting);
                state.directory.mark_avatars_pending(&["uncached".into()]);
                assert!(matches!(
                    state.directory.avatar("stale-work"),
                    Some(crate::data::AvatarState::Ready(_))
                ));
                assert!(matches!(
                    state.directory.avatar("uncached"),
                    Some(crate::data::AvatarState::Pending)
                ));
            })
        });

        // Demo mode never queues disconnected refreshes.
        let demo_app = cx.new(|_| {
            AppState::new(
                store,
                Mode {
                    demo: true,
                    ..Mode::default()
                },
            )
        });
        cx.update(|cx| {
            demo_app.update(cx, |state, cx| {
                state.request_avatars(vec!["stale-work".into()], cx);
            })
        });
        cx.run_until_parked();
        demo_app.read_with(cx, |state, _| {
            assert!(state.directory.avatars_waiting_refresh.is_empty());
        });
    }

    #[gpui_kit::test]
    fn avatars_changed_event_replaces_existing_ready_avatar(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let store = Arc::new(Store::open_in_memory().unwrap());
        let first_png = test_avatar_png(10);
        let second_png = test_avatar_png(220);
        store
            .upsert_avatar(&store::AvatarRecord {
                user_id: "ada".into(),
                bytes: Some(first_png.clone()),
                content_type: "image/png".into(),
                fetched_at: Utc::now(),
            })
            .unwrap();
        let app = cx.new(|_| AppState::new(store.clone(), Mode::default()));
        cx.update(|cx| {
            app.update(cx, |state, cx| {
                state.request_avatars(vec!["ada".into()], cx);
            })
        });
        cx.run_until_parked();
        app.read_with(cx, |state, _| match state.directory.avatar("ada") {
            Some(crate::data::AvatarState::Ready(photo)) => {
                assert_eq!(photo.source_bytes(), first_png.as_slice());
            }
            _ => panic!("expected Ready avatar"),
        });

        // Updated photo in SQLite replaces the already-Ready entry on AvatarsChanged.
        store
            .upsert_avatar(&store::AvatarRecord {
                user_id: "ada".into(),
                bytes: Some(second_png.clone()),
                content_type: "image/png".into(),
                fetched_at: Utc::now(),
            })
            .unwrap();
        cx.update(|cx| {
            app.update(cx, |state, cx| {
                state.apply(
                    BackendEvent::Core(CoreEvent::AvatarsChanged {
                        user_ids: vec!["ada".into()],
                    }),
                    cx,
                );
            })
        });
        cx.run_until_parked();
        app.read_with(cx, |state, _| match state.directory.avatar("ada") {
            Some(crate::data::AvatarState::Ready(photo)) => {
                assert_eq!(photo.source_bytes(), second_png.as_slice());
            }
            _ => panic!("expected updated Ready avatar"),
        });

        // Removed photo in SQLite transitions Ready -> Missing.
        store
            .upsert_avatar(&store::AvatarRecord {
                user_id: "ada".into(),
                bytes: None,
                content_type: String::new(),
                fetched_at: Utc::now(),
            })
            .unwrap();
        cx.update(|cx| {
            app.update(cx, |state, cx| {
                state.apply(
                    BackendEvent::Core(CoreEvent::AvatarsChanged {
                        user_ids: vec!["ada".into()],
                    }),
                    cx,
                );
            })
        });
        cx.run_until_parked();
        app.read_with(cx, |state, _| {
            assert!(matches!(
                state.directory.avatar("ada"),
                Some(crate::data::AvatarState::Missing)
            ));
        });
    }

    #[test]
    fn out_of_order_avatar_update_does_not_overwrite_newer_avatar() {
        let mut directory = crate::data::Directory::default();
        let old_png = test_avatar_png(10);
        let new_png = test_avatar_png(220);
        let old_state = crate::data::avatar_state_from("image/png", old_png, false);
        let new_state = crate::data::avatar_state_from("image/png", new_png.clone(), false);
        let gen_old = directory.next_avatar_generation();
        let gen_new = directory.next_avatar_generation();

        assert!(directory.set_avatar_if_newer("ada", new_state, gen_new));
        assert!(!directory.set_avatar_if_newer("ada", old_state, gen_old));
        match directory.avatar("ada") {
            Some(crate::data::AvatarState::Ready(photo)) => {
                assert_eq!(photo.source_bytes(), new_png.as_slice());
            }
            _ => panic!("expected newer Ready avatar to remain"),
        }
    }

    #[gpui_kit::test]
    fn avatars_changed_ignores_untracked_user_ids(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let store = Arc::new(Store::open_in_memory().unwrap());
        store
            .upsert_avatar(&store::AvatarRecord {
                user_id: "untracked".into(),
                bytes: Some(test_avatar_png(99)),
                content_type: "image/png".into(),
                fetched_at: Utc::now(),
            })
            .unwrap();
        let app = cx.new(|_| AppState::new(store, Mode::default()));
        cx.update(|cx| {
            app.update(cx, |state, cx| {
                state.apply(
                    BackendEvent::Core(CoreEvent::AvatarsChanged {
                        user_ids: vec!["untracked".into()],
                    }),
                    cx,
                );
            })
        });
        cx.run_until_parked();
        app.read_with(cx, |state, _| {
            assert!(state.directory.avatar("untracked").is_none());
        });
    }

    #[gpui_kit::test]
    fn what_is_new_is_known_after_a_sync_with_a_working_connection(cx: &mut TestAppContext) {
        let store = Arc::new(Store::open_in_memory().unwrap());
        let app = cx.new(|_| AppState::new(store, Mode::default()));
        let synced = |closes_gap| BackendEvent::Synced {
            at: Utc::now(),
            full: false,
            closes_gap,
        };
        let known = |event: BackendEvent, cx: &mut TestAppContext| {
            cx.update(|cx| {
                app.update(cx, |state, cx| {
                    state.apply(event, cx);
                    state.knows_what_is_new()
                })
            })
        };
        assert!(!known(BackendEvent::Live(LiveState::Connecting), cx));
        assert!(!known(synced(false), cx), "a read before live updates work");
        assert!(!known(BackendEvent::Live(LiveState::Live), cx));
        assert!(known(synced(true), cx));
        for gap in [
            BackendEvent::Live(LiveState::Reconnecting),
            BackendEvent::Live(LiveState::Failed),
            BackendEvent::Live(LiveState::MessageLoss),
            BackendEvent::Live(LiveState::MessageLoss),
            BackendEvent::Connection(ConnectionState::Failed("no network".into())),
            BackendEvent::MayHaveMissed,
        ] {
            assert!(!known(gap, cx));
            assert!(!known(synced(false), cx), "a read from before the gap");
            assert!(!known(BackendEvent::Live(LiveState::Connecting), cx));
            assert!(!known(synced(false), cx), "a read while it connects");
            assert!(!known(BackendEvent::Live(LiveState::Live), cx));
            assert!(known(synced(true), cx));
        }
        assert!(!known(BackendEvent::Live(LiveState::Reconnecting), cx));
        assert!(
            !known(synced(true), cx),
            "it broke off right after the read"
        );
    }

    fn chat(id: &str, title: &str, unread: bool) -> ChatRecord {
        ChatRecord {
            id: id.into(),
            kind: "group".into(),
            title: title.into(),
            member_summary: "Member".into(),
            last_message_at: None,
            last_read_at: None,
            unread,
            ..Default::default()
        }
    }

    #[test]
    fn selection_kind_follows_sidebar() {
        assert_eq!(
            selection_for(&sidebar(), "c1"),
            Some(Selection::Chat("c1".into()))
        );
        assert_eq!(
            selection_for(&sidebar(), "ch"),
            Some(Selection::Channel("ch".into()))
        );
        assert_eq!(selection_for(&sidebar(), "x"), None);
    }

    fn sidebar() -> Sidebar {
        Sidebar {
            chats: vec![chat("c1", "First", true), chat("c2", "", false)],
            teams: vec![SidebarTeam {
                access: Default::default(),
                rights: Default::default(),
                team: TeamRecord {
                    id: "t".into(),
                    name: "Team".into(),
                },
                channels: vec![ChannelRecord {
                    id: "ch".into(),
                    team_id: "t".into(),
                    name: "General".into(),
                    membership_type: None,
                    last_message_at: None,
                    unread: false,
                }],
                hidden: false,
                hidden_channel_ids: Vec::new(),
                threaded_channel_ids: Vec::new(),
                notifications: Default::default(),
                mentions: Default::default(),
            }],
        }
    }

    #[test]
    fn empty_chat_title_falls_back_to_members() {
        assert_eq!(chat_title(&sidebar().chats[1]), "Member");
    }

    #[test]
    fn selection_titles() {
        assert_eq!(
            selection_title(&sidebar(), &Selection::Channel("ch".into())),
            "Team / General"
        );
        assert_eq!(
            selection_title(&sidebar(), &Selection::Chat("c1".into())),
            "First"
        );
    }

    fn typing_event(user_id: &str, active: bool) -> BackendEvent {
        BackendEvent::Typing(TypingEvent {
            conversation_id: "c1".into(),
            user_id: user_id.into(),
            display_name: format!("Name {user_id}"),
            active,
            received_at: Utc::now(),
        })
    }

    #[test]
    fn custom_emoji_request_resumes_when_the_engine_arrives() {
        let store = Arc::new(Store::open_in_memory().unwrap());
        let engine = super::test_engine(store.clone());
        let mut state = AppState::new(store, Mode::default());
        let now = Instant::now();
        assert!(!state.custom_emoji_loading());
        assert!(state.custom_emoji_engine(now).is_none());
        assert!(state.custom_emoji_loading());
        state.engine = Some(engine.clone());
        let handed_off = state.custom_emoji_engine(now).unwrap();
        assert!(Arc::ptr_eq(&handed_off, &engine));
        assert!(!state.custom_emoji_deferred);
    }

    #[test]
    fn custom_emoji_personal_session_never_waits_for_a_graph_engine() {
        let store = Arc::new(Store::open_in_memory().unwrap());
        let engine = super::test_engine(store.clone());
        let mut state = AppState::new(store, Mode::default());
        state.personal_session = Some(engine.remote().session().clone());
        assert!(state.custom_emoji_engine(Instant::now()).is_none());
        assert!(!state.custom_emoji_loading());
    }

    #[test]
    fn custom_emoji_failed_refresh_keeps_the_catalog_and_backs_off() {
        let store = Arc::new(Store::open_in_memory().unwrap());
        let mut state = AppState::new(store.clone(), Mode::default());
        state.engine = Some(super::test_engine(store));
        let now = Instant::now();
        let minute = std::time::Duration::from_secs(60);
        state.finish_custom_emoji(Some(vec!["party;0-demo".into()]), now);
        assert!(state.custom_emoji_engine(now + minute).is_none());
        let refresh = now + 5 * minute;
        assert!(state.custom_emoji_engine(refresh).is_some());
        state.finish_custom_emoji(None, refresh);
        assert_eq!(state.custom_emoji, ["party;0-demo"]);
        assert!(!state.custom_emoji_loading());
        assert!(state.custom_emoji_engine(refresh + minute / 4).is_none());
        assert!(state.custom_emoji_engine(refresh + minute / 2).is_some());
    }

    /// An account before its engine is up, whose earlier run saved `saved` in `folder`.
    fn before_the_engine_with_saved(
        folder: &std::path::Path,
        saved: &str,
        cx: &mut TestAppContext,
    ) -> gpui_kit::Entity<AppState> {
        cx.update(gpui_kit::init);
        store::ImageFileCache::open(folder, u64::MAX)
            .unwrap()
            .put(saved, b"png", "png")
            .unwrap();
        let store = Arc::new(Store::open_in_memory().unwrap());
        cx.new(|_| {
            let mut state = AppState::new(store, Mode::default());
            state.saved_pictures =
                crate::saved_pictures::SavedPictures::in_folder(folder.to_owned());
            state
        })
    }

    const SAVED_EMOJI: &str = "party;0-demo-saved";
    const UNSAVED_EMOJI: &str = "coffee;0-demo-unsaved";

    fn emoji_url(key: &str) -> String {
        chatsvc::custom_emoji(key).unwrap().image_url()
    }

    /// Offline, with the custom emoji list of an earlier run and the picture of [`SAVED_EMOJI`] saved.
    fn offline_with_custom_emoji(
        folder: &std::path::Path,
        cx: &mut TestAppContext,
    ) -> gpui_kit::Entity<AppState> {
        let app = before_the_engine_with_saved(folder, &emoji_url(SAVED_EMOJI), cx);
        app.update(cx, |state, _| {
            state.custom_emoji = vec![SAVED_EMOJI.to_owned(), UNSAVED_EMOJI.to_owned()];
        });
        app
    }

    #[gpui_kit::test]
    fn offline_the_pickers_offer_only_custom_emoji_whose_picture_is_saved(cx: &mut TestAppContext) {
        let folder = tempfile::tempdir().unwrap();
        let app = offline_with_custom_emoji(folder.path(), cx);
        let heard = custom_emoji_heard(&app, cx);
        app.update(cx, AppState::load_custom_emoji);
        cx.run_until_parked();
        app.read_with(cx, |state, _| {
            assert_eq!(state.offered_custom_emoji(), [SAVED_EMOJI]);
            assert!(state.has_offered_custom_emoji());
        });
        assert_eq!(heard.get(), 1, "the pickers hear the offer changed");
    }

    /// Counts the [`AppEvent::CustomEmoji`] the pickers hear.
    fn custom_emoji_heard(
        app: &gpui_kit::Entity<AppState>,
        cx: &mut TestAppContext,
    ) -> std::rc::Rc<std::cell::Cell<usize>> {
        let heard = std::rc::Rc::new(std::cell::Cell::new(0));
        let count = heard.clone();
        cx.update(|cx| {
            cx.subscribe(app, move |_, event: &AppEvent, _| {
                if matches!(event, AppEvent::CustomEmoji) {
                    count.set(count.get() + 1);
                }
            })
            .detach()
        });
        heard
    }

    #[gpui_kit::test]
    fn a_picker_opened_while_a_chat_waits_for_the_same_pictures_hears_the_offer(
        cx: &mut TestAppContext,
    ) {
        let folder = tempfile::tempdir().unwrap();
        let app = offline_with_custom_emoji(folder.path(), cx);
        let heard = custom_emoji_heard(&app, cx);
        // A chat on screen asks for the emoji first, so its wait ends first and draws it.
        app.update(cx, |state, cx| {
            state.saved_images([emoji_url(SAVED_EMOJI)], cx)
        });
        app.update(cx, AppState::load_custom_emoji);
        cx.run_until_parked();
        assert_eq!(heard.get(), 1);
    }

    #[gpui_kit::test]
    fn opening_pickers_during_the_read_offers_once(cx: &mut TestAppContext) {
        let folder = tempfile::tempdir().unwrap();
        let app = offline_with_custom_emoji(folder.path(), cx);
        let heard = custom_emoji_heard(&app, cx);
        app.update(cx, AppState::load_custom_emoji);
        app.update(cx, AppState::load_custom_emoji);
        cx.run_until_parked();
        assert_eq!(heard.get(), 1);
    }

    #[gpui_kit::test]
    fn the_pickers_hear_when_the_engine_offers_every_custom_emoji(cx: &mut TestAppContext) {
        // The engine answers from the network thread.
        cx.executor().allow_parking();
        let folder = tempfile::tempdir().unwrap();
        let app = offline_with_custom_emoji(folder.path(), cx);
        let heard = custom_emoji_heard(&app, cx);
        app.update(cx, |state, cx| {
            let engine = super::test_engine(state.store.clone());
            state.apply(BackendEvent::Engine(engine), cx);
        });
        assert!(heard.get() >= 1);
    }

    #[gpui_kit::test]
    fn the_own_presence_is_asked_for_without_a_window(cx: &mut TestAppContext) {
        // The engine answers from the network thread.
        cx.executor().allow_parking();
        let folder = tempfile::tempdir().unwrap();
        let app = offline_with_custom_emoji(folder.path(), cx);
        app.update(cx, |state, cx| {
            state.directory.me = Some(Person {
                user_id: "me".into(),
                display_name: "Me".into(),
            });
            let engine = super::test_engine(state.store.clone());
            state.apply(BackendEvent::Engine(engine), cx);
            assert!(state.directory.presence_requested.contains_key("me"));
        });
    }

    #[gpui_kit::test]
    fn offline_without_saved_pictures_no_custom_emoji_is_offered(cx: &mut TestAppContext) {
        let folder = tempfile::tempdir().unwrap();
        let app = offline_with_custom_emoji(folder.path(), cx);
        app.update(cx, |state, _| {
            state.saved_pictures = crate::saved_pictures::SavedPictures::default();
        });
        app.update(cx, AppState::load_custom_emoji);
        cx.run_until_parked();
        app.read_with(cx, |state, _| {
            assert!(state.offered_custom_emoji().is_empty());
            assert!(!state.has_offered_custom_emoji());
        });
    }

    #[gpui_kit::test]
    fn online_every_custom_emoji_is_offered(cx: &mut TestAppContext) {
        let folder = tempfile::tempdir().unwrap();
        let app = offline_with_custom_emoji(folder.path(), cx);
        app.update(cx, |state, _| {
            state.engine = Some(super::test_engine(state.store.clone()));
        });
        app.read_with(cx, |state, _| {
            assert_eq!(state.offered_custom_emoji(), [SAVED_EMOJI, UNSAVED_EMOJI]);
            assert!(state.has_offered_custom_emoji());
        });
    }

    fn picture(url: &str) -> teams_core::ImageRef {
        teams_core::ImageRef {
            id: url.to_owned(),
            url: url.to_owned(),
            width: None,
            height: None,
            alt: None,
        }
    }

    #[gpui_kit::test]
    fn before_the_engine_a_picture_saved_by_an_earlier_run_is_drawn(cx: &mut TestAppContext) {
        let folder = tempfile::tempdir().unwrap();
        let url = "https://example.test/emoji/party.png";
        let app = before_the_engine_with_saved(folder.path(), url, cx);
        let arrived = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
        let heard = arrived.clone();
        cx.update(|cx| {
            cx.subscribe(&app, move |_, event: &AppEvent, _| {
                if let AppEvent::Images(urls) = event {
                    heard.borrow_mut().extend(urls.iter().cloned());
                }
            })
            .detach()
        });
        app.update(cx, |state, cx| state.request_images(vec![picture(url)], cx));
        cx.run_until_parked();
        let path = app.read_with(cx, |state, _| {
            state.directory.image(url).map(|entry| entry.path.clone())
        });
        assert!(path.is_some_and(|path| path.starts_with(folder.path())));
        assert_eq!(*arrived.borrow(), [url], "the waiting views are told");
    }

    #[gpui_kit::test]
    fn orgs_asking_while_their_shared_folder_is_read_all_draw_from_it(cx: &mut TestAppContext) {
        let folder = tempfile::tempdir().unwrap();
        let url = "https://example.test/emoji/party.png";
        let home = before_the_engine_with_saved(folder.path(), url, cx);
        let guest = cx.new(|cx| {
            let mut state =
                AppState::new(Arc::new(Store::open_in_memory().unwrap()), Mode::default());
            state.saved_pictures = home.read(cx).saved_pictures.clone();
            state
        });
        // Both ask before the read started by the first one finishes.
        home.update(cx, |state, cx| state.request_images(vec![picture(url)], cx));
        guest.update(cx, |state, cx| state.request_images(vec![picture(url)], cx));
        cx.run_until_parked();
        for org in [&home, &guest] {
            let found = org.read_with(cx, |state, _| state.directory.image(url).is_some());
            assert!(found, "every org that asked draws the saved picture");
        }
    }

    #[gpui_kit::test]
    fn before_the_engine_a_picture_not_saved_is_left_for_the_engine(cx: &mut TestAppContext) {
        let folder = tempfile::tempdir().unwrap();
        let app = before_the_engine_with_saved(folder.path(), "https://example.test/a.png", cx);
        let missing = "https://example.test/b.png";
        app.update(cx, |state, cx| {
            state.request_images(vec![picture(missing)], cx)
        });
        cx.run_until_parked();
        app.read_with(cx, |state, _| {
            assert!(state.directory.image(missing).is_none());
            assert!(!state.directory.images_requested.contains(missing));
            assert!(!state.directory.image_in_cooldown(missing));
        });
    }

    #[test]
    fn the_custom_emoji_fetched_last_time_are_offered_at_start() {
        let store = Arc::new(Store::open_in_memory().unwrap());
        teams_core::store_custom_emoji(&store, &["party;0-demo".into()]).unwrap();
        let state = AppState::new(store, Mode::default());
        assert_eq!(state.custom_emoji, ["party;0-demo"]);
    }

    #[test]
    fn a_fetched_custom_emoji_catalog_is_kept_for_the_next_start() {
        let store = Arc::new(Store::open_in_memory().unwrap());
        let mut state = AppState::new(store.clone(), Mode::default());
        let now = Instant::now();
        state.finish_custom_emoji(Some(vec!["party;0-demo".into()]), now);
        assert_eq!(teams_core::saved_custom_emoji(&store), ["party;0-demo"]);
        state.finish_custom_emoji(None, now);
        assert_eq!(
            teams_core::saved_custom_emoji(&store),
            ["party;0-demo"],
            "a failed fetch keeps the saved catalog"
        );
    }

    #[test]
    fn an_unchanged_custom_emoji_catalog_is_not_written_again() {
        let store = Arc::new(Store::open_in_memory().unwrap());
        let mut state = AppState::new(store.clone(), Mode::default());
        let now = Instant::now();
        state.finish_custom_emoji(Some(vec!["party;0-demo".into()]), now);
        // Marks the saved list, so a second write would show.
        teams_core::store_custom_emoji(&store, &["marker".into()]).unwrap();
        state.finish_custom_emoji(Some(vec!["party;0-demo".into()]), now);
        assert_eq!(teams_core::saved_custom_emoji(&store), ["marker"]);
    }

    #[test]
    fn a_custom_emoji_catalog_whose_save_failed_is_saved_by_the_next_fetch() {
        let store = Arc::new(Store::open_in_memory().unwrap());
        let mut state = AppState::new(store.clone(), Mode::default());
        let now = Instant::now();
        // As after a fetch whose save failed: the list is known but not on disk.
        state.custom_emoji = vec!["party;0-demo".into()];
        state.custom_emoji_saved = false;
        state.finish_custom_emoji(Some(vec!["party;0-demo".into()]), now);
        assert_eq!(teams_core::saved_custom_emoji(&store), ["party;0-demo"]);
    }

    #[gpui_kit::test]
    fn a_jump_in_the_selected_chat_closes_the_page_over_it(cx: &mut TestAppContext) {
        let store = Arc::new(Store::open_in_memory().unwrap());
        let app = cx.new(|_| AppState::new(store, Mode::default()));
        app.update(cx, |state, cx| {
            state.selection = Some(Selection::Chat("chat".into()));
            state.quick_view = Some(super::QuickView::Saved);
            let link = "https://teams.microsoft.com/l/entity/app-1/home";
            state.app_page = Some(crate::app_page::AppPage {
                id: 1,
                link: crate::app_page::AppLink::parse(link).unwrap(),
                whole_window: false,
                page: None,
            });
            state.jump_to_message(Selection::Chat("chat".into()), "message".into(), cx);
        });
        app.read_with(cx, |state, _| {
            assert_eq!(state.quick_view, None);
            assert!(state.app_page.is_none());
            assert!(state.pending_jump.is_some());
        });
    }

    #[gpui_kit::test]
    async fn an_order_of_the_app_bar_that_teams_did_not_take_is_told(cx: &mut TestAppContext) {
        cx.executor().allow_parking();
        let store = Arc::new(Store::open_in_memory().unwrap());
        let app = cx.new(|_| AppState::new(store.clone(), Mode::default()));
        let (told, notice) = tokio::sync::oneshot::channel();
        let mut told = Some(told);
        let _watch = cx.update(|cx| {
            cx.observe(&app, move |app, cx| {
                if app.read(cx).notice.is_some()
                    && let Some(told) = told.take()
                {
                    told.send(()).ok();
                }
            })
        });
        app.update(cx, |state, cx| {
            state.engine = Some(super::failing_test_engine(store.clone()));
            state.save_app_bar_order("calendar,chat".into(), Vec::new(), true, cx);
        });
        cx.run_until_parked();
        // The save waits a moment for more changes.
        cx.executor()
            .advance_clock(std::time::Duration::from_secs(1));
        notice.await.expect("a notice");
        let order = app.read_with(cx, |state, _| state.rail_order.clone());
        assert_eq!(order.as_deref(), Some("calendar,chat"), "it stays here");
    }

    #[test]
    fn repeated_personal_session_events_keep_live_launcher() {
        let store = Arc::new(Store::open_in_memory().unwrap());
        let first_session = super::test_engine(store.clone()).remote().session().clone();
        let state = AppState::new(store, Mode::default());
        assert!(
            !state.should_replace_personal_call_launcher(first_session.is_revoked()),
            "reconnect PersonalSession with live session must keep the launcher"
        );
        first_session.revoke();
        assert!(
            state.should_replace_personal_call_launcher(first_session.is_revoked()),
            "revoked PersonalSession with no active call must replace the launcher"
        );
    }

    #[gpui_kit::test]
    fn a_personal_account_is_told_that_its_status_message_cannot_change(cx: &mut TestAppContext) {
        // The write itself runs on the network thread.
        cx.executor().allow_parking();
        cx.update(gpui_kit::init);
        let store = Arc::new(Store::open_in_memory().unwrap());
        let session = super::test_engine(store.clone()).remote().session().clone();
        let app = cx.new(|_| AppState::new(store, Mode::default()));
        app.update(cx, |state, cx| {
            state.personal_session = Some(session);
            let busy = teams_core::ForcedAvailability {
                kind: teams_core::ForcedKind::Busy,
                expires_at: None,
            };
            state.set_own_availability(Some(busy), cx);
            assert_eq!(state.own_status.forced, Some(busy));
            assert!(state.notice.is_none(), "the status itself can be set");
            state.set_own_status_note(None, cx);
            let notice = state.notice.as_ref().expect("a notice");
            assert!(notice.text.contains("Teams Free"), "{}", notice.text);
        });
    }

    #[gpui_kit::test]
    fn personal_presence_completion_clears_pending_when_details_change(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let store = Arc::new(Store::open_in_memory().unwrap());
        let session = super::test_engine(store.clone()).remote().session().clone();
        let app = cx.new(|_| AppState::new(store, Mode::default()));
        app.update(cx, |state, cx| {
            state.personal_session = Some(session);
            let ids = ["alice".to_owned()];
            state.directory.mark_presence_pending(&ids);
            state
                .directory
                .mark_presence_requested(&ids, Instant::now());
            let generation = state.personal_realtime_generation;
            state.finish_personal_presence_request(
                &ids,
                generation,
                vec![chatsvc::presence::UserPresence {
                    user_id: "alice".into(),
                    availability: "Offline".into(),
                    activity: Some("OffWork".into()),
                    out_of_office: false,
                    last_active_at: Some("2026-01-01T10:00:00Z".into()),
                    device_type: None,
                }],
                cx,
            );

            assert!(state.directory.off_work.contains("alice"));
            assert!(state.directory.last_active.contains_key("alice"));
            assert!(!state.directory.presence_pending("alice"));
            let expired = Instant::now() - std::time::Duration::from_secs(600);
            state.directory.presence.get_mut("alice").unwrap().1 = expired;
            state
                .directory
                .presence_requested
                .insert("alice".into(), expired);
            assert!(state.needs_presence_request("alice"));
        });
    }

    #[gpui_kit::test]
    fn news_about_one_contact_leaves_another_to_its_retry(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let store = Arc::new(Store::open_in_memory().unwrap());
        let engine = super::test_engine(store.clone());
        let hear = |availability: &str| {
            engine.apply_presence(&[chatsvc::PresenceUpdate {
                user_id: "alice".into(),
                availability: availability.into(),
                activity: None,
                out_of_office: false,
            }]);
        };
        hear("Available");
        let app = cx.new(|_| AppState::new(store, Mode::default()));
        app.update(cx, |state, _| {
            state.engine = Some(engine.clone());
            let ids = ["alice".to_owned()];
            let asked = Instant::now();
            state.directory.mark_presence_requested(&ids, asked);
            state.sync_presence_for(&ids, false);
            state.directory.presence_read_failed(&ids, asked);
            let next = asked + std::time::Duration::from_secs(45);

            state.sync_presence();
            assert!(state.directory.needs_presence("alice", next, false));

            hear("Busy");
            state.sync_presence();
            assert!(!state.directory.needs_presence("alice", next, false));
        });
    }

    #[gpui_kit::test]
    fn sidebar_reload_that_picks_up_presence_repaints_the_chat(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let store = Arc::new(Store::open_in_memory().unwrap());
        let engine = super::test_engine(store.clone());
        engine.apply_presence(&[chatsvc::PresenceUpdate {
            user_id: "alice".into(),
            availability: "Available".into(),
            activity: None,
            out_of_office: false,
        }]);
        let app = cx.update(|cx| {
            cx.new(|_| {
                let mut state = AppState::new(store.clone(), Mode::default());
                state.engine = Some(engine);
                state
                    .directory
                    .mark_presence_requested(&["alice".to_owned()], Instant::now());
                state
            })
        });
        let directory_events = Arc::new(AtomicUsize::new(0));
        let counter = directory_events.clone();
        cx.update(|cx| {
            cx.subscribe(&app, move |_, event: &AppEvent, _| {
                if matches!(event, AppEvent::Directory) {
                    counter.fetch_add(1, Ordering::SeqCst);
                }
            })
            .detach();
            app.update(cx, |state, cx| {
                state.adopt_loaded_sidebar(
                    crate::sidebar_load::LoadedSidebar {
                        sidebar: Sidebar::default(),
                        unread: Default::default(),
                        moderated_channels: Default::default(),
                        warning_channels: Default::default(),
                    },
                    cx,
                )
            });
        });
        cx.run_until_parked();
        assert_eq!(directory_events.load(Ordering::SeqCst), 1);
        assert_eq!(
            store.presences().unwrap(),
            vec![("alice".to_owned(), "Available".to_owned())]
        );
    }

    #[test]
    fn an_older_receipt_success_leaves_a_newer_horizon_pending() {
        let pending = Mutex::new(HashMap::from([("c1".to_owned(), "newer".to_owned())]));
        forget_pending_receipt(&pending, "c1", "older");
        assert_eq!(
            pending.lock().unwrap().get("c1").map(String::as_str),
            Some("newer")
        );
        forget_pending_receipt(&pending, "c1", "newer");
        assert!(pending.lock().unwrap().is_empty());
    }

    #[gpui_kit::test]
    fn a_read_during_a_withdrawn_personal_session_stays_pending(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let store = Arc::new(Store::open_in_memory().unwrap());
        let mut unread = chat("c1", "First", true);
        unread.last_message_at = Some(Utc::now());
        store.upsert_chats(&[unread]).unwrap();
        let app = cx.update(|cx| {
            cx.new(|_| {
                let mode = Mode {
                    context: crate::account_context::TeamsContext::Personal,
                    ..Mode::default()
                };
                AppState::new(store.clone(), mode)
            })
        });
        cx.update(|cx| {
            app.update(cx, |state, cx| {
                state.mark_chat_read("c1", cx);
                assert!(
                    state.pending_receipts.lock().unwrap().contains_key("c1"),
                    "the successor must still owe the server receipt"
                );
            });
        });
        assert!(!store.chat("c1").unwrap().unwrap().unread);
    }

    #[test]
    fn only_an_unread_chat_has_a_read_horizon_to_send() {
        assert!(AppState::writes_read_horizon(Some(&chat(
            "c1", "First", true
        ))));
        assert!(!AppState::writes_read_horizon(Some(&chat("c2", "", false))));
        assert!(!AppState::writes_read_horizon(None));
    }

    #[gpui_kit::test]
    fn a_work_chat_stays_unread_while_the_connection_is_not_up(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let store = Arc::new(Store::open_in_memory().unwrap());
        let mut unread = chat("c1", "First", true);
        unread.last_message_at = Some(Utc::now());
        store.upsert_chats(&[unread]).unwrap();
        let engine = super::test_engine(store.clone());
        let app = cx.update(|cx| {
            cx.new(|_| {
                let mut state = AppState::new(store.clone(), Mode::default());
                state.engine = Some(engine);
                state
            })
        });
        cx.update(|cx| {
            app.update(cx, |state, cx| {
                state.reload_sidebar(cx);
                state.mark_chat_read("c1", cx);
            })
        });
        cx.run_until_parked();

        assert!(store.chat("c1").unwrap().unwrap().unread);
        assert!(cx.update(|cx| app.read(cx).sidebar.chats[0].unread));
    }

    #[gpui_kit::test]
    fn an_open_chat_marked_unread_on_another_device_stays_unread_until_it_is_read(
        cx: &mut TestAppContext,
    ) {
        cx.update(gpui_kit::init);
        let store = Arc::new(Store::open_in_memory().unwrap());
        store
            .upsert_chats(&[chat("open", "First", true), chat("other", "Second", true)])
            .unwrap();
        let mode = Mode {
            demo: true,
            ..Mode::default()
        };
        let app = cx.update(|cx| cx.new(|_| AppState::new(store.clone(), mode)));
        let is_unread = |id: &str| store.chat(id).unwrap().unwrap().unread;
        cx.update(|cx| {
            app.update(cx, |state, cx| {
                state.reload_sidebar(cx);
                state.selection = Some(Selection::Chat("open".into()));
                let change_mark =
                    |state: &mut AppState, chat_id: &str, marked_unread, cx: &mut _| {
                        let change = CoreEvent::ChatUnreadMarkChanged {
                            chat_id: chat_id.to_owned(),
                            marked_unread,
                        };
                        state.apply(BackendEvent::Core(change), cx);
                    };
                change_mark(state, "open", true, cx);
                change_mark(state, "other", true, cx);
                assert!(state.keeps_unread("open"));
                // It can be open in a window of its own.
                assert!(state.keeps_unread("other"));

                // The list can show it as read before the mark is stored.
                state.sidebar.chats[0].unread = false;
                state.reload_sidebar(cx);
                change_mark(state, "other", false, cx);
                assert!(!state.keeps_unread("other"));
                assert!(state.keeps_unread("open"));
                change_mark(state, "open", false, cx);
                assert!(!state.keeps_unread("open"));

                change_mark(state, "open", true, cx);
                state.select(Selection::Chat("open".into()), cx);
                assert!(!state.keeps_unread("open"));
                assert!(!is_unread("open"));
                assert!(is_unread("other"));
            })
        });
    }

    #[gpui_kit::test]
    fn a_chat_request_marked_unread_is_not_read_before_it_is_accepted(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let store = Arc::new(Store::open_in_memory().unwrap());
        let mut asked = chat("asked", "First", true);
        asked.request = Some(true);
        store.upsert_chats(&[asked]).unwrap();
        let mode = Mode {
            demo: true,
            ..Mode::default()
        };
        let app = cx.update(|cx| cx.new(|_| AppState::new(store.clone(), mode)));
        cx.update(|cx| {
            app.update(cx, |state, cx| {
                state.reload_sidebar(cx);
                state.selection = Some(Selection::Chat("asked".into()));
                state.follow_unread_mark("asked".into(), true);
                state.select(Selection::Chat("asked".into()), cx);
            })
        });
        assert!(store.chat("asked").unwrap().unwrap().unread);

        cx.update(|cx| {
            app.update(cx, |state, cx| {
                state.follow_unread_mark("asked".into(), true);
                state.accept_chat("asked", Some("mara"), cx);
                assert!(!state.keeps_unread("asked"));
            })
        });
        assert!(!store.chat("asked").unwrap().unwrap().unread);
    }

    #[gpui_kit::test]
    fn a_request_keeps_its_mark_until_teams_has_accepted_it(cx: &mut TestAppContext) {
        // The request answers from the network thread.
        cx.executor().allow_parking();
        cx.update(gpui_kit::init);
        let store = Arc::new(Store::open_in_memory().unwrap());
        let mut asked = chat("asked", "First", true);
        asked.request = Some(true);
        store.upsert_chats(&[asked]).unwrap();
        let engine = super::test_engine(store.clone());
        let app = cx.update(|cx| cx.new(|_| AppState::new(store.clone(), Mode::default())));
        cx.update(|cx| {
            app.update(cx, |state, cx| {
                state.engine = Some(engine);
                state.reload_sidebar(cx);
                state.follow_unread_mark("asked".into(), true);
                state.accept_chat("asked", Some("mara"), cx);
                assert!(state.keeps_unread("asked"));
            })
        });
    }

    #[gpui_kit::test]
    fn the_badge_goes_while_the_read_mark_is_on_its_way_and_returns_when_it_fails(
        cx: &mut TestAppContext,
    ) {
        cx.update(gpui_kit::init);
        let store = Arc::new(Store::open_in_memory().unwrap());
        let mut unread = chat("c1", "First", true);
        unread.last_message_at = Some(Utc::now());
        store.upsert_chats(&[unread]).unwrap();
        store
            .upsert_teams(&[store::TeamRecord {
                id: "team".into(),
                name: "Team".into(),
            }])
            .unwrap();
        store
            .upsert_channels(&[store::ChannelRecord {
                id: "channel".into(),
                team_id: "team".into(),
                name: "General".into(),
                membership_type: None,
                last_message_at: Some(Utc::now()),
                unread: true,
            }])
            .unwrap();
        let app = cx.update(|cx| cx.new(|_| AppState::new(store.clone(), Mode::default())));
        let badges = |cx: &mut TestAppContext| {
            cx.update(|cx| {
                app.update(cx, |state, cx| {
                    state.reload_sidebar(cx);
                    (
                        state.sidebar.chats[0].unread,
                        state.sidebar.teams[0].channels[0].unread,
                    )
                })
            })
        };
        assert_eq!(badges(cx), (true, true));

        let now = std::time::Instant::now();
        cx.update(|cx| {
            app.update(cx, |state, _| {
                assert!(state.work_read_marks.begin("c1", now));
                assert!(state.work_read_marks.begin("channel", now));
            })
        });
        assert_eq!(badges(cx), (false, false));
        cx.update(|cx| {
            app.update(cx, |state, _| {
                state.follow_unread_mark("c1".into(), true);
                assert!(!state.keeps_unread("c1"), "the read removes the mark");
            })
        });
        assert!(store.chat("c1").unwrap().unwrap().unread);
        assert!(store.channel("channel").unwrap().unwrap().unread);

        cx.update(|cx| {
            app.update(cx, |state, _| {
                state.work_read_marks.finish("c1", false, now);
                state.work_read_marks.finish("channel", false, now);
            })
        });
        assert_eq!(badges(cx), (true, true));
    }

    #[gpui_kit::test]
    fn marking_all_chats_read_clears_every_badge_in_one_update(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let store = Arc::new(Store::open_in_memory().unwrap());
        store
            .upsert_chats(&[
                chat("c1", "First", true),
                chat("c2", "Second", true),
                chat("c3", "Third", false),
            ])
            .unwrap();
        let engine = super::test_engine(store.clone());
        let app = cx.update(|cx| cx.new(|_| AppState::new(store.clone(), Mode::default())));
        let sidebar_events = Arc::new(AtomicUsize::new(0));
        let counter = sidebar_events.clone();
        cx.update(|cx| {
            cx.subscribe(&app, move |_, event: &AppEvent, _| {
                if matches!(event, AppEvent::Sidebar) {
                    counter.fetch_add(1, Ordering::SeqCst);
                }
            })
            .detach();
            app.update(cx, |state, cx| {
                state.engine = Some(engine);
                state.connection = crate::backend::ConnectionState::Online;
                state.mark_all_chats_read(cx);
                assert!(state.sidebar.chats.iter().all(|chat| !chat.unread));
                for (id, sent) in [("c1", true), ("c2", true), ("c3", false)] {
                    assert_eq!(state.work_read_marks.is_on_its_way(id), sent, "{id}");
                }
            });
        });
        assert_eq!(sidebar_events.load(Ordering::SeqCst), 1);
    }

    #[gpui_kit::test]
    fn coming_online_asks_the_open_chat_to_be_read_again(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let store = Arc::new(Store::open_in_memory().unwrap());
        let app = cx.update(|cx| cx.new(|_| AppState::new(store.clone(), Mode::default())));
        let sidebar_events = Arc::new(AtomicUsize::new(0));
        let counter = sidebar_events.clone();
        cx.update(|cx| {
            cx.subscribe(&app, move |_, event: &AppEvent, _| {
                if matches!(event, AppEvent::Sidebar) {
                    counter.fetch_add(1, Ordering::SeqCst);
                }
            })
            .detach();
        });
        let online = |cx: &mut TestAppContext| {
            cx.update(|cx| {
                app.update(cx, |state, cx| {
                    state.apply(BackendEvent::Connection(ConnectionState::Online), cx)
                })
            })
        };

        online(cx);
        assert_eq!(sidebar_events.load(Ordering::SeqCst), 1);
        online(cx);
        assert_eq!(
            sidebar_events.load(Ordering::SeqCst),
            1,
            "only the change counts"
        );
    }

    /// A Teams page that is refused every token, so every read fails at once.
    struct NoTokens;

    impl session::Transport for NoTokens {
        fn check(&self) -> session::BoxFuture<'_, session::Result<()>> {
            Box::pin(async { Ok(()) })
        }

        fn open(
            &self,
            _: session::App,
            with_events: bool,
        ) -> session::BoxFuture<'_, session::Result<Option<session::OpenedTab>>> {
            Box::pin(async move {
                let mut tab = session::TabChannel::new(with_events);
                tokio::spawn(async move {
                    while let Some(call) = tab.commands.recv().await {
                        let value = serde_json::json!({
                            "noToken": true,
                            "refreshError": "the app is not granted the scope",
                        });
                        call.respond(Ok(serde_json::json!({ "result": { "value": value } })));
                    }
                });
                Ok(Some((tab.control, tab.events)))
            })
        }

        fn wake(&self, _: session::App) -> session::BoxFuture<'_, session::Result<()>> {
            Box::pin(async { Ok(()) })
        }

        fn diagnose(
            &self,
            _: &'static [session::App],
        ) -> session::BoxFuture<'_, session::Result<session::Diagnosis>> {
            Box::pin(async { Ok(session::Diagnosis::default()) })
        }
    }

    #[gpui_kit::test]
    fn account_settings_not_read_are_read_again_once_online(cx: &mut TestAppContext) {
        // The engine answers from the network thread.
        cx.executor().allow_parking();
        cx.update(gpui_kit::init);
        let store = Arc::new(Store::open_in_memory().unwrap());
        let app = cx.update(|cx| cx.new(|_| AppState::new(store.clone(), Mode::default())));
        app.update(cx, |state, _| {
            state.engine = Some(super::test_engine_in(Arc::new(NoTokens), store.clone()));
            state.account_settings_failed = true;
        });
        let connection = |connection, cx: &mut TestAppContext| {
            app.update(cx, |state, cx| {
                state.apply(BackendEvent::Connection(connection), cx)
            });
            app.read_with(cx, |state, _| state.account_settings_failed)
        };
        assert!(connection(ConnectionState::LoginRequired, cx));
        assert!(!connection(ConnectionState::Online, cx));

        let deadline = Instant::now() + std::time::Duration::from_secs(10);
        while !app.read_with(cx, |state, _| state.account_settings_failed) {
            assert!(
                Instant::now() < deadline,
                "the settings were not read again"
            );
            cx.run_until_parked();
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
    }

    #[gpui_kit::test]
    fn a_failed_mark_as_unread_puts_back_what_the_chat_was(cx: &mut TestAppContext) {
        // The engine answers from the network thread.
        cx.executor().allow_parking();
        cx.update(gpui_kit::init);
        let store = Arc::new(Store::open_in_memory().unwrap());
        let at = |minute| Utc.with_ymd_and_hms(2026, 3, 2, 9, minute, 0).unwrap();
        let listed = |id: &str, unread, read_at| ChatRecord {
            last_message_at: Some(at(30)),
            last_read_at: read_at,
            ..chat(id, id, unread)
        };
        store
            .upsert_chats(&[
                listed("read", false, Some(at(30))),
                listed("unread", true, Some(at(20))),
                listed("kept", true, Some(at(20))),
                listed("never-read", true, None),
                listed("read-meanwhile", true, Some(at(20))),
                listed("read-on-its-way", true, Some(at(20))),
                listed("new-message", false, Some(at(30))),
            ])
            .unwrap();
        let app = cx.update(|cx| cx.new(|_| AppState::new(store.clone(), Mode::default())));
        app.update(cx, |state, _| state.follow_unread_mark("kept".into(), true));
        let mut mark_unread = |id: &str, meanwhile: &dyn Fn()| {
            app.update(cx, |state, cx| {
                state.engine = Some(super::test_engine_in(Arc::new(NoTokens), store.clone()));
                state.reload_sidebar(cx);
                if id == "read-on-its-way" {
                    let chats = &mut state.sidebar.chats;
                    let shown = chats.iter_mut().find(|chat| chat.id == id).unwrap();
                    shown.unread = false;
                }
                state.notice = None;
                state.mark_chat_unread_from(id, Some(at(10)), cx);
                assert!(state.keeps_unread(id));
                meanwhile();
            });
            let deadline = Instant::now() + std::time::Duration::from_secs(10);
            while app.read_with(cx, |state, _| state.notice.is_none()) {
                assert!(Instant::now() < deadline, "no answer for {id}");
                cx.run_until_parked();
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
            let chat = store.chat(id).unwrap().unwrap();
            let kept = app.read_with(cx, |state, _| state.keeps_unread(id));
            (chat.unread, chat.last_read_at, kept)
        };

        let nothing = || {};
        let unread_as_before = (true, Some(at(20)), false);
        assert_eq!(mark_unread("read", &nothing), (false, Some(at(30)), false));
        assert_eq!(mark_unread("unread", &nothing), unread_as_before);
        assert!(mark_unread("never-read", &nothing).0);
        assert_eq!(mark_unread("kept", &nothing), (true, Some(at(20)), true));
        assert_eq!(mark_unread("read-on-its-way", &nothing), unread_as_before);
        // Read on another device.
        let read = || store.mark_chat_read("read-meanwhile", at(30)).unwrap();
        assert_eq!(
            mark_unread("read-meanwhile", &read),
            (false, Some(at(30)), false)
        );
        let arrives = || {
            let newer = ChatRecord {
                last_message_at: Some(at(40)),
                ..listed("new-message", true, Some(at(5)))
            };
            store.upsert_chats(&[newer]).unwrap();
        };
        assert_eq!(
            mark_unread("new-message", &arrives),
            (true, Some(at(30)), false)
        );

        // Two messages in a row. The requests fail, unless `sent` says that one arrived.
        let (first, second) = (at(10), at(5));
        let mut mark_two = |sent: Option<DateTime<Utc>>, read_meanwhile: bool| {
            app.update(cx, |state, cx| {
                state.keep_unread.remove("read");
                store.mark_chat_read("read", at(30)).unwrap();
                state.reload_sidebar(cx);
                state.mark_chat_unread_from("read", Some(first), cx);
                state.mark_chat_unread_from("read", Some(second), cx);
                if let Some(sent) = sent {
                    let marked_at = sent - Duration::milliseconds(1);
                    store.mark_chat_unread("read", marked_at).unwrap();
                    // A third request, so that the two failures are both waited for.
                    state.unread_marks.get_mut("read").unwrap().on_their_way += 1;
                    state.unread_mark_sent("read", marked_at);
                }
                if read_meanwhile {
                    store.mark_chat_read("read", at(30)).unwrap();
                }
            });
            let deadline = Instant::now() + std::time::Duration::from_secs(10);
            while app.read_with(cx, |state, _| !state.unread_marks.is_empty()) {
                assert!(Instant::now() < deadline, "no answer for the two marks");
                cx.run_until_parked();
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
            let chat = store.chat("read").unwrap().unwrap();
            let kept = app.read_with(cx, |state, _| state.keeps_unread("read"));
            (chat.unread, chat.last_read_at, kept)
        };
        let just_before = |message| Some(message - Duration::milliseconds(1));
        assert_eq!(mark_two(None, false), (false, Some(at(30)), false));
        assert_eq!(
            mark_two(Some(first), false),
            (true, just_before(first), true)
        );
        assert_eq!(
            mark_two(Some(second), false),
            (true, just_before(second), true)
        );
        assert_eq!(mark_two(Some(first), true), (false, Some(at(30)), false));
    }

    #[gpui_kit::test]
    fn a_message_link_waits_for_its_chat_then_jumps(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let store = Arc::new(Store::open_in_memory().unwrap());
        let app = cx.update(|cx| cx.new(|_| AppState::new(store.clone(), Mode::default())));
        cx.update(|cx| {
            app.update(cx, |state, cx| {
                state.open_message_link("msteams:/l/message/19%3Aa%40thread.v2/1791368000000", cx);
                assert!(state.pending_link.is_some());
                assert_eq!(state.pending_jump, None);
                state.sidebar.chats.push(chat("19:a@thread.v2", "A", false));
                state.open_pending_link(cx);
                assert!(state.pending_link.is_none());
                assert_eq!(
                    state
                        .pending_jump
                        .as_ref()
                        .map(|jump| (jump.selection.conversation_id(), jump.message_id.as_str())),
                    Some(("19:a@thread.v2", "1791368000000"))
                );
            })
        });
    }

    fn notice_text(state: &AppState) -> Option<&str> {
        state.notice.as_ref().map(|notice| notice.text.as_str())
    }

    #[gpui_kit::test]
    fn a_link_that_is_not_a_message_link_raises_a_notice(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let store = Arc::new(Store::open_in_memory().unwrap());
        let app = cx.update(|cx| cx.new(|_| AppState::new(store.clone(), Mode::default())));
        cx.update(|cx| {
            app.update(cx, |state, cx| {
                state.open_message_link("https://example.com/l/message/19:a@thread.v2/1", cx);
                assert!(state.pending_link.is_none());
                assert_eq!(
                    notice_text(state),
                    Some(app_base::ui_locale::tr("conversation.notice.link_unreadable").as_str())
                );
            })
        });
    }

    #[gpui_kit::test]
    fn a_link_whose_chat_never_syncs_expires_with_a_notice(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let store = Arc::new(Store::open_in_memory().unwrap());
        let app = cx.update(|cx| cx.new(|_| AppState::new(store.clone(), Mode::default())));
        let link = "msteams:/l/message/19%3Aa%40thread.v2/1791368000000";
        cx.update(|cx| {
            app.update(cx, |state, cx| {
                state.open_message_link(link, cx);
                assert_eq!(state.pending_link_to_keep(), Some(link));
                assert_eq!(notice_text(state), None);
                let pending = state.pending_link.as_mut().unwrap();
                pending.since = std::time::Instant::now() - std::time::Duration::from_secs(61);
                // An expired link is not carried into a restart either.
                assert_eq!(state.pending_link_to_keep(), None);
                state.sidebar.chats.push(chat("19:a@thread.v2", "A", false));
                state.open_pending_link(cx);
                assert!(state.pending_link.is_none());
                assert_eq!(state.pending_jump, None);
                assert_eq!(
                    notice_text(state),
                    Some(app_base::ui_locale::tr("conversation.notice.message_not_found").as_str())
                );
            })
        });
    }

    #[gpui_kit::test]
    fn a_pending_link_expires_without_a_sidebar_update(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let store = Arc::new(Store::open_in_memory().unwrap());
        let app = cx.update(|cx| cx.new(|_| AppState::new(store.clone(), Mode::default())));
        cx.update(|cx| {
            app.update(cx, |state, cx| {
                state.open_message_link("msteams:/l/message/19%3Aa%40thread.v2/1791368000000", cx)
            })
        });
        cx.executor()
            .advance_clock(std::time::Duration::from_secs(61));
        cx.run_until_parked();
        cx.update(|cx| {
            let state = app.read(cx);
            assert!(state.pending_link.is_none());
            assert_eq!(
                notice_text(state),
                Some(app_base::ui_locale::tr("conversation.notice.message_not_found").as_str())
            );
        });
    }

    #[gpui_kit::test]
    fn a_link_gives_up_after_the_first_sync_without_its_chat(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let store = Arc::new(Store::open_in_memory().unwrap());
        let app = cx.update(|cx| cx.new(|_| AppState::new(store.clone(), Mode::default())));
        cx.update(|cx| {
            app.update(cx, |state, cx| {
                state.open_message_link("msteams:/l/message/19%3Aa%40thread.v2/1791368000000", cx);
                assert!(state.pending_link.is_some());
                state.last_sync = Some(chrono::Utc::now());
                state.open_pending_link(cx);
                assert!(state.pending_link.is_none());
                assert_eq!(state.pending_jump, None);
                assert_eq!(
                    notice_text(state),
                    Some(app_base::ui_locale::tr("conversation.notice.message_not_found").as_str())
                );
            })
        });
    }

    #[gpui_kit::test]
    fn an_uncached_channel_reply_link_opens_at_its_root_post(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let store = Arc::new(Store::open_in_memory().unwrap());
        let app = cx.update(|cx| cx.new(|_| AppState::new(store.clone(), Mode::default())));
        cx.update(|cx| {
            app.update(cx, |state, cx| {
                let mut sidebar = sidebar();
                sidebar.teams[0].channels[0].id = "19:ch@thread.tacv2".into();
                state.sidebar = sidebar;
                state.open_message_link(
                    "https://teams.microsoft.com/l/message/19:ch@thread.tacv2/1791368000555?parentMessageId=1791368000000",
                    cx,
                );
                assert_eq!(
                    state
                        .pending_jump
                        .as_ref()
                        .map(|jump| (jump.selection.conversation_id(), jump.message_id.as_str())),
                    Some(("19:ch@thread.tacv2", "1791368000000"))
                );
            })
        });
    }

    #[gpui_kit::test]
    fn toggle_collapsed_ignores_pending_sections(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let store = Arc::new(Store::open_in_memory().unwrap());
        let app = cx.update(|cx| cx.new(|_| AppState::new(store.clone(), Mode::default())));
        cx.update(|cx| {
            app.update(cx, |state, cx| {
                state.toggle_collapsed("pending-section:1", cx);
                assert!(state.collapsed.is_empty());
            })
        });
    }

    #[test]
    fn only_another_email_than_the_cached_ones_names_another_account() {
        let ada = "Ada@Contoso.example";
        let bob = "bob@contoso.example";
        let other = |email, typed| super::other_work_account(email, "ada@corp.example", typed);
        assert_eq!(other("", bob), None);
        assert_eq!(other(ada, " ada@contoso.example "), None);
        assert_eq!(other(ada, "Ada@corp.example"), None);
        assert_eq!(other(ada, bob).as_deref(), Some(ada));
    }

    #[test]
    fn the_answer_and_the_kept_personal_sign_in_decide_where_the_typed_email_starts() {
        use super::{ColdStart, cold_start};
        use session::RealmKind::{Personal, Unknown, Work};
        let start = |realm, kept| cold_start(realm, kept, false);
        assert_eq!(start(Some(Personal), None), ColdStart::Personal);
        assert_eq!(start(Some(Personal), Some(true)), ColdStart::Personal);
        assert_eq!(start(Some(Personal), Some(false)), ColdStart::WorkAlone);
        assert_eq!(start(Some(Unknown), None), ColdStart::WorkAlone);
        assert_eq!(start(Some(Unknown), Some(true)), ColdStart::Personal);
        // The same email can be a work account too, and Microsoft knows its organization.
        assert_eq!(start(Some(Work), Some(true)), ColdStart::WorkAlone);
        for kept in [None, Some(true), Some(false)] {
            assert_eq!(start(None, kept), ColdStart::Work);
            assert_eq!(cold_start(None, kept, true), ColdStart::WorkAlone);
        }
    }

    #[gpui_kit::test]
    fn another_signed_in_work_account_is_asked_about_before_anything_is_saved(
        cx: &mut TestAppContext,
    ) {
        cx.update(gpui_kit::init);
        let store = Arc::new(Store::open_in_memory().unwrap());
        let app = cx.update(|cx| cx.new(|_| AppState::new(store.clone(), Mode::default())));
        let account = store::account::Account::named("cold-start-test-asks").unwrap();
        cx.update(|cx| {
            app.update(cx, |state, cx| {
                state.account = account.clone();
                state.own_email = "ada@contoso.example".to_owned();
                // `Unknown` is the answer for a personal account on a domain of its own, too.
                for realm in [session::RealmKind::Work, session::RealmKind::Unknown] {
                    state.finish_cold_start_email("bob@contoso.example", Some(realm), None, cx);
                    assert_eq!(
                        state.cold_start_account_change.take(),
                        Some(super::ColdStartAccountChange {
                            typed: "bob@contoso.example".to_owned(),
                            signed_in: "ada@contoso.example".to_owned(),
                        })
                    );
                    assert!(!state.relaunching, "the prompt takes another email");
                }
            })
        });
        assert!(!account.data_local_dir().unwrap().exists());
    }

    #[gpui_kit::test]
    fn an_unfinished_removal_is_asked_about_when_the_lookup_fails(cx: &mut TestAppContext) {
        use crate::work_sign_out::WorkSignOut;
        cx.update(gpui_kit::init);
        let store = Arc::new(Store::open_in_memory().unwrap());
        let app = cx.update(|cx| cx.new(|_| AppState::new(store.clone(), Mode::default())));
        let name = format!("cold-start-unfinished-{}", std::process::id());
        let account = store::account::Account::named(&name).unwrap();
        let request = WorkSignOut::path(&account).unwrap();
        WorkSignOut::new("").save(&request).unwrap();
        let asked = cx.update(|cx| {
            app.update(cx, |state, cx| {
                state.account = account.clone();
                state.own_email = "ada@contoso.example".to_owned();
                state.finish_cold_start_email("bob@contoso.example", None, None, cx);
                state.cold_start_account_change.is_some() && !state.relaunching
            })
        });
        std::fs::remove_dir_all(account.data_local_dir().unwrap()).unwrap();
        assert!(asked);
    }

    #[gpui_kit::test]
    fn typing_events_track_other_users_and_ignore_me(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let store = Arc::new(Store::open_in_memory().unwrap());
        let app = cx.update(|cx| {
            cx.new(|_| {
                let mut state = AppState::new(store.clone(), Mode::default());
                state.directory.me = Some(Person {
                    user_id: "me".into(),
                    display_name: "Me".into(),
                });
                state
            })
        });
        let names = |cx: &mut TestAppContext| cx.update(|cx| app.read(cx).typing.names("c1"));
        cx.update(|cx| {
            app.update(cx, |state, cx| {
                state.apply(typing_event("me", true), cx);
                state.apply(typing_event("ada", true), cx);
            })
        });
        assert_eq!(names(cx), vec!["Name ada".to_owned()]);

        let message = MessageRecord {
            conversation_id: "c1".into(),
            message_id: "m1".into(),
            sender_id: Some("ada".into()),
            created_at: Utc::now() + Duration::seconds(1),
            ..Default::default()
        };
        store.upsert_messages(&[message]).unwrap();
        cx.update(|cx| {
            app.update(cx, |state, cx| {
                state.apply(
                    BackendEvent::Core(CoreEvent::MessagesChanged {
                        conversation_id: "c1".into(),
                    }),
                    cx,
                )
            })
        });
        assert!(names(cx).is_empty());

        cx.update(|cx| {
            app.update(cx, |state, cx| {
                state.apply(typing_event("ada", true), cx);
                state.apply(typing_event("ada", false), cx);
            })
        });
        assert!(names(cx).is_empty());
    }

    #[gpui_kit::test]
    fn typing_without_a_display_name_uses_the_chat_member_name(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let store = Arc::new(Store::open_in_memory().unwrap());
        let app = cx.update(|cx| {
            cx.new(|_| {
                let mut state = AppState::new(store.clone(), Mode::default());
                let mut member_chat = chat("c1", "First", false);
                member_chat.members = vec![MemberRecord {
                    user_id: Some("ada".into()),
                    display_name: "Ada Lovelace".into(),
                }];
                state.sidebar.chats = vec![member_chat];
                state
            })
        });
        cx.update(|cx| {
            app.update(cx, |state, cx| {
                state.apply(
                    BackendEvent::Typing(TypingEvent {
                        conversation_id: "c1".into(),
                        user_id: "ada".into(),
                        display_name: String::new(),
                        active: true,
                        received_at: Utc::now(),
                    }),
                    cx,
                )
            })
        });
        assert_eq!(
            cx.update(|cx| app.read(cx).typing.names("c1")),
            vec!["Ada Lovelace".to_owned()]
        );
    }

    #[tokio::test]
    async fn personal_realtime_wake_handles_unsupported_without_panic() {
        use super::{Confirmed, handle_personal_wake};
        let retry = Arc::new(tokio::sync::Notify::new());
        assert!(handle_personal_wake(&Confirmed::Unsupported, &retry));
        tokio::time::timeout(std::time::Duration::from_millis(50), retry.notified())
            .await
            .expect("retry notified on Unsupported wake");

        assert!(handle_personal_wake(&Confirmed::Alive, &retry));
        assert!(!handle_personal_wake(&Confirmed::Reconnected, &retry));
    }

    #[gpui_kit::test]
    fn personal_realtime_wake_and_exit_ignore_stale_generations(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let store = Arc::new(Store::open_in_memory().unwrap());
        let session = super::test_engine(store.clone()).remote().session().clone();
        let app = cx.new(|_| AppState::new(store, Mode::default()));
        app.update(cx, |state, cx| {
            state.personal_session = Some(session);
            state.personal_realtime_started = true;
            state.personal_realtime_generation = 2;
            let alice = vec!["alice".to_owned()];
            // Record a brand-new timestamp (simulating paused monotonic clock on wake).
            state
                .directory
                .mark_presence_requested(&alice, Instant::now());
            state
                .directory
                .set_presence("alice", crate::data::PresenceKind::Available);
            state.directory.settle_presence(&alice);

            // Stale generation wake/exit must not disturb active generation or trigger refresh.
            state.handle_personal_realtime_wake(1, cx);
            state.finish_personal_realtime(1);
            assert!(state.personal_realtime_started);
            assert!(!state.directory.presence_pending("alice"));

            // Current generation wake forces refresh even when timestamp is fresh.
            state.handle_personal_realtime_wake(2, cx);
            assert!(state.directory.presence_pending("alice"));
            // Revoke before the spawned task runs so it settles on the test thread without
            // spawning onto `teams-net` (GPUI's test scheduler forbids cross-thread wakeups).
            state.personal_session.as_ref().unwrap().revoke();

            // Current generation exit clears started flag so recovery can restart.
            state.finish_personal_realtime(2);
            assert!(!state.personal_realtime_started);
        });
        cx.run_until_parked();
    }
}

enum PersonalLoopEvent {
    Realtime(RealtimeEvent),
    Wake,
}

/// Returns whether personal presence should be refreshed after probing the personal Trouter client.
/// Personal accounts use the in-page client, whose `liveness` always reports `Unsupported`;
/// notifying `retry` runs `ensure_and_report()` and `confirmAlive()` (4 s probe + zero-backoff reconnect).
fn handle_personal_wake(outcome: &Confirmed, retry: &tokio::sync::Notify) -> bool {
    match outcome {
        Confirmed::Unsupported => {
            retry.notify_one();
            true
        }
        Confirmed::Alive => true,
        Confirmed::Reconnected | Confirmed::Unconfirmed => false,
    }
}

/// How many addresses of one event are looked up at once.
const ADDRESS_LOOKUP_GROUP: usize = 8;

/// The user id of whoever has each address in the directory; `None` when nobody has it or the
/// lookup failed. Only a person whose mail or sign-in name is the address counts.
/// The people of `addresses` in the same order, `None` as soon as one is not in the directory.
pub(crate) async fn people_of_addresses(
    engine: Arc<Engine>,
    addresses: Vec<String>,
) -> Option<Vec<store::MemberRecord>> {
    let mut people = Vec::new();
    for group in addresses.chunks(ADDRESS_LOOKUP_GROUP) {
        let lookups = group.iter().map(|address| {
            let engine = engine.clone();
            async move { user_of_address(&engine, address).await }
        });
        for user in futures_util::future::join_all(lookups).await {
            let user = user?;
            people.push(store::MemberRecord {
                display_name: user.display_name.or(user.mail).unwrap_or_default(),
                user_id: Some(user.id),
            });
        }
    }
    Some(people)
}

async fn user_of_address(engine: &Engine, address: &str) -> Option<graph::User> {
    let users = engine.search_people(address).await.unwrap_or_default();
    users.into_iter().find(|user| {
        !user.id.is_empty()
            && teams_core::native::user_has_address(
                user.mail.as_deref(),
                user.user_principal_name.as_deref(),
                address,
            )
    })
}

async fn lookup_addresses(
    engine: Arc<Engine>,
    addresses: Vec<String>,
) -> Vec<(String, Option<String>)> {
    let mut lookups = tokio::task::JoinSet::new();
    for address in addresses.clone() {
        let engine = engine.clone();
        lookups.spawn(async move {
            let user = user_of_address(&engine, &address).await;
            (address, user.map(|user| user.id))
        });
    }
    let mut found = Vec::new();
    while let Some(result) = lookups.join_next().await {
        found.extend(result.ok());
    }
    // A lookup that panicked counts as failed, so it is not left pending.
    for address in addresses {
        if !found.iter().any(|(done, _)| *done == address) {
            found.push((address, None));
        }
    }
    found
}
