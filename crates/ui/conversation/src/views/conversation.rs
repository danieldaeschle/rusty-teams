use app_ui_kit::key_stops::with_key_stops;
use app_ui_kit::list_cursor::ListCursor;
use app_ui_kit::spoken::{SpokenControl as _, read_text};
use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet, VecDeque};
use std::path::PathBuf;
use std::rc::Rc;
use std::time::{Duration, Instant};

use chrono::{DateTime, Local, Utc};
use gpui_kit::assets::IconName;
use gpui_kit::base::{SelectableText, TextSelection};
use gpui_kit::component::input::Copy;
use gpui_kit::component::{
    button::{Button, ButtonVariants as _},
    h_flex,
    input::{Escape, InputState},
    message_scroller::{MessageScroller, MessageScrollerState},
    tooltip::Tooltip,
    v_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use app_ui_kit::copied::CopyButton;
use app_ui_kit::copy_guard::is_blocked;
use store::{ChannelTabRecord, MessageRecord, OutboxTarget, is_bot_id};
use teams_core::{
    ExecuteAction, FileCard, FileKind, ImageRef, MessageDensity, WindowDirection, without_islands,
};

mod channel_about;
#[cfg(any(test, feature = "test-support"))]
pub use channel_about::{
    CHANNEL_DETAILS_DESCRIPTION_TAG, CHANNEL_DETAILS_OPTIONS_TAG, CHANNEL_DETAILS_UPDATES_TAG,
};
mod channel_details;
#[cfg(any(test, feature = "test-support"))]
pub use channel_details::{
    CHANNEL_DETAILS_BUTTON, CHANNEL_DETAILS_PEOPLE_TAG, CHANNEL_DETAILS_PINNED_TAG,
    CHANNEL_DETAILS_SHARED_TAG, CHANNEL_DETAILS_TAG,
};
pub mod chat_header_actions;
mod copilot;
mod cross_post_delete;
mod deletes;
mod detached;
mod feed;
mod forward_select;
#[cfg(any(test, feature = "test-support"))]
pub use forward_select::{
    FORWARD_FOOTER_BAR_TAG, FORWARD_FOOTER_COUNT_TAG, FORWARD_FOOTER_NEXT_TAG, FORWARD_FOOTER_TAG,
};
mod absence;
mod activity_read;
#[cfg(test)]
mod agent_menu_tests;
mod agent_news;
mod appear_tracker;
#[cfg(test)]
mod chat_call_tests;
#[cfg(test)]
mod chat_header_external_tests;
#[cfg(test)]
mod copilot_tests;
#[cfg(test)]
mod covering_pane_tests;
mod header;
mod header_fit;
mod inside_message;
#[cfg(any(test, feature = "test-support"))]
pub use header::BACK_TO_CHANNEL_TAG;
#[cfg(any(test, feature = "test-support"))]
pub use header_fit::TITLE_MIN_WIDTH as HEADER_TITLE_MIN_WIDTH;
pub(in crate::views) use recap::RecapStart;
mod channel_lock;
mod chat_request;
mod jump;
mod message_cursor;
mod new_messages;
mod notes_space;
mod open;
pub(crate) use open::user_active;
mod paging;
mod pins;
mod proposal;
mod reactions;
mod recap;
mod recap_access;
mod recap_files;
mod receipt_fade;
mod render_env;
mod scheduled;
mod send;
mod shared;
mod shared_upload;
mod storyline;
mod suggested_replies;
mod thread_pane;
mod transcript;
mod transfer_picker;
mod whiteboard;
#[cfg(any(test, feature = "test-support"))]
pub use thread_pane::{
    THREAD_PANE_FOLLOW_TAG, THREAD_PANE_HANDLE_TAG, THREAD_PANE_SEND_TO_TAG, THREAD_PANE_TAG,
};
mod unsent;

pub use unsent::any_unsent_message;

use super::add_people_dialog::open_add_people;
use super::app_hooks::{PopOutTarget, pop_out};
use super::attachments::FileActions;
use super::avatar::{bot_tile, member_stack, person_avatar, spec_avatar};
use super::channel_tabs::ChannelPane;
use super::composer::{Composer, ComposerEvent, Outgoing};
use super::find_panel::{FIND_PANEL_WIDTH, FindPanel};
use super::group_name::GroupNameSlot;
use super::jump_highlight::JumpHighlight;
use super::message_actions::{Action, AppActionEntry, DelegateEntry, MessageMenu, RemindAction};
use super::message_context_menu::OpenContextMenu;
use super::message_row::{
    AVATAR_GAP, AVATAR_SIZE, RightPress, render_message_row, render_skeleton_row,
};
use super::new_chat::NewChatDraft;
use super::pin_banner::{pin_banner_inset, pin_banner_overlay};
use super::post_card::render_post;
use super::post_fold::PostFolds;
use super::profile_card::opens_profile_on_avatar;
use super::proposal_card;
use super::reaction_picker::{PickHandler, ReactionPicker};
use super::scroll_edge::edge_divider;
use super::shortcuts::{
    ScrollMessagesPageDown, ScrollMessagesPageUp, ScrollMessagesToBottom, ScrollMessagesToTop,
};
use super::text_viewer::open_text_viewer;
use super::thread_post::{render_thread_post, replied_in, with_thread_footer};
use super::toolbar_placement::{PostMessageBounds, TimelineBounds, record_bounds};
use super::widgets::{icon, symbol};
use crate::active_locale::ActiveLocale;
use crate::agents::{AgentRun, StartRequest};
use crate::app_state::{
    AppEvent, AppState, CalendarRequest, Selection, WebViewProfile, selection_title,
};
use crate::call::ChatCallRoster;
use crate::card_state::CardScope;
use crate::channel_files::DownloadSource;
use crate::chat_settings_actions::ChannelPostOrder;
use crate::demo_library::DemoLibrary;
use crate::downloads::{self, ClickAction, DownloadKey, Downloads, RevealTarget};
use crate::emoji;
use crate::i18n::{tr, tr_with};
use crate::image_view_gallery::{
    GalleryItem, PictureFile, ViewerRequest, collect_gallery, position_of, video_clip_request,
    viewer_time_label,
};
use crate::notice::{error_details, short_error};
use crate::read_state::ReadTrigger;
use crate::render::hooks::{QuoteJump, with_quote_jump};
use crate::rows::{
    Delivery, LocalImage, MessageRow, PendingReactions, Row, RowContext, StartInfo, chat_rows,
    message_copy, placeholder_rows, shows_in_channel, thread_channel_rows, thread_list_rows,
    thread_rows, without_gone,
};
use crate::runtime;
use crate::scheduled_rows::SCHEDULED_KEY_PREFIX;
use crate::sidebar_model::{ChannelKind, Face};
use crate::theme;
use crate::translation::TranslationLine;
use crate::typing::typing_tooltip;
use crate::video_player;
use app_ui_kit::layout::{COMFY_RUNWAY_WIDTH, ISLAND_GAP};
use detached::DetachedWindow;
use feed::{FeedStash, subject_input};
use mcp::ReactionProposal;
use paging::MessageScroll;
use render_env::RenderEnv;
use shared::SharedState;

pub const MEMBERS_BUTTON: &str = "shell/islands/main/members-button";
pub const HEADER_DIVIDER: &str = "shell/islands/main/divider-header";
pub const TIMELINE_TAG: &str = "shell/islands/main/timeline";
pub const FEED_EDGE_TAG: &str = "shell/islands/main/timeline/divider-feed";
const SENT_PREVIEWS_KEPT: usize = 16;
const HOVER_LEAVE_GRACE: Duration = Duration::from_millis(250);
const QUIET_RETRY_DELAYS: [Duration; 3] = [
    Duration::from_secs(2),
    Duration::from_secs(5),
    Duration::from_secs(15),
];
const HEADER_HEIGHT: f32 = 60.;
const HEADER_PADDING: f32 = 20.;
const HEADER_GAP: f32 = 12.;
const HEADER_COMPACT_GAP: f32 = 4.;
const POP_IN_BUTTON_SIZE: f32 = 32.;
const HEADER_LEAD_SIZE: f32 = 36.;
const TABS_INLINE_MIN_WIDTH: f32 = 560.;
const FIND_MIN_TIMELINE_WIDTH: f32 = 360.;
const TABS_ROW_HEIGHT: f32 = 36.;
const CHAT_OPEN_LIMIT: usize = 60;
const CHANNEL_OPEN_LIMIT: usize = 300;
const GROWTH_HEADROOM: usize = 20;
/// Of a thread whose post is not loaded. Every update builds these again.
const BROUGHT_BACK_REPLIES: usize = 100;
const OLDER_CACHED_ROWS: usize = 50;
const OLDER_EMPTY_PAGE_GAP: Duration = Duration::from_secs(1);
/// Empty older pages in a row (each up to 5 pages) before paging waits for a scroll.
const MAX_EMPTY_OLDER_ROUNDS: usize = 3;
const META_USER_ID: &str = "me_user_id";
const PENDING_KEY_PREFIX: &str = "pending-";
const JUMP_SCAN_LIMIT: usize = 5000;
const JUMP_CONTEXT_MESSAGES: usize = 12;
const PROGRESS_DELAY: Duration = Duration::from_millis(400);
const SLOW_AFTER: Duration = Duration::from_secs(8);
const PROGRESS_MIN_VISIBLE: Duration = Duration::from_millis(500);
const PROGRESS_BAR_PERIOD: Duration = Duration::from_millis(1400);
const PROGRESS_BAR_WIDTH: f32 = 0.35;
const PROGRESS_BAR_FPS: f32 = 20.;
const TYPING_BUBBLE_HEIGHT: f32 = 28.;
const TYPING_BUBBLE_PADDING: f32 = 12.;
const TYPING_SIDE_INSET: f32 = 20.;
const COMPOSER_TOP_GAP: f32 = 16.;
const TYPING_TOP_GAP: f32 = 16.;
const TYPING_BOTTOM_GAP: f32 = 8.;
const TYPING_ROOM: f32 = TYPING_TOP_GAP + TYPING_BUBBLE_HEIGHT + TYPING_BOTTOM_GAP;
pub const TYPING_TAG: &str = "shell/islands/main/typing";
const TYPING_DOT_SIZE: f32 = 5.;
const TYPING_DOT_COUNT: usize = 3;
const TYPING_DOT_GAP: f32 = 3.;
const TYPING_PULSE_PERIOD: Duration = Duration::from_millis(1200);
/// The pulse is a slow wave. 12 steps per second is enough to read it, and a
/// focused window would otherwise repaint the dots on every display refresh.
const TYPING_DOT_FPS: f32 = 12.;

#[derive(Clone, Copy)]
enum HoverSlot {
    Row,
    Toolbar,
}

/// Where the pointer is right now. A move from a row onto its toolbar reports the toolbar
/// enter before the row leave, so a leave only starts the grace when neither part holds it.
#[derive(Default)]
struct PointerOn {
    row: Option<String>,
    toolbar: Option<String>,
}

impl PointerOn {
    fn slot(&mut self, slot: HoverSlot) -> &mut Option<String> {
        match slot {
            HoverSlot::Row => &mut self.row,
            HoverSlot::Toolbar => &mut self.toolbar,
        }
    }

    fn holds(&self, key: &str) -> bool {
        self.row.as_deref() == Some(key) || self.toolbar.as_deref() == Some(key)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum ViewMode {
    Flat,
    ThreadList,
    Thread(String),
}

#[derive(Default)]
struct SyncProgress {
    messages: bool,
    receipts: bool,
    empty_cache: bool,
    newest_cached: Option<DateTime<Utc>>,
    started_at: DateTime<Utc>,
    shown_at: Option<Instant>,
    slow: bool,
    failed: bool,
}

impl SyncProgress {
    fn running(&self) -> bool {
        self.messages || self.receipts
    }
}

struct Current {
    selection: Selection,
    title: String,
    mode: ViewMode,
    pending_reply_jump: Option<String>,
    loaded_limit: usize,
    loaded_count: usize,
    /// When the oldest message loaded so far was written, without [`bring_back_threads`].
    oldest_shown: Option<DateTime<Utc>>,
    has_older: bool,
    missing_thread: bool,
    more_cached: bool,
    loading_older: bool,
    older_request_id: u64,
    older_failures: usize,
    older_retry_at: Option<Instant>,
    older_empty_rounds: usize,
    quiet_retries: usize,
    fetched: bool,
    opened_at: DateTime<Utc>,
    first_unread: Option<String>,
    new_after: Option<DateTime<Utc>>,
    /// The last reply of each thread of the chat that was open in the pane, by its first message.
    threads_seen: HashMap<String, DateTime<Utc>>,
    sync: SyncProgress,
    detached: Option<DetachedWindow>,
    window_request: Option<String>,
    /// Rows for this conversation are still being built off the UI thread, and the timeline is
    /// empty until then. The first rebuild that lands resets the feed and finishes the open.
    opening: bool,
    /// Read while opening: the "New" divider only places the scroll position, then goes.
    divider_read: bool,
    /// Messages arrived while opening. The running build lands first, so a steady stream of
    /// them cannot hold the open back, and one more build follows.
    changed_while_opening: bool,
}

impl Current {
    fn missing_one_on_one(&self, error: &teams_core::Error) -> bool {
        self.loaded_count == 0
            && error.is_missing_thread()
            && matches!(&self.selection, Selection::Chat(id)
                if teams_core::native::one_on_one_ids(id).is_some())
    }
}

struct ReactionDetails {
    message_key: String,
    anchor_glyph: String,
    tab: Option<String>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ReactionChange {
    Toggle,
    Add,
    Remove,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ReactionAttempt {
    Acted,
    Started,
    AlreadyThere,
    MissingMessage,
    Blocked,
}

#[derive(PartialEq, Eq)]
pub struct CallChat {
    selection: Selection,
    thread_root: Option<String>,
}

impl CallChat {
    pub fn from_state(state: &AppState) -> Option<Self> {
        state.call.as_ref().filter(|call| call.chat_open)?;
        let target = state.call_chat_target()?;
        let id = target.conversation_id.to_owned();
        let thread_root = target.thread_root.map(str::to_owned);
        let selection = if thread_root.is_some() {
            Selection::Channel(id)
        } else {
            Selection::Chat(id)
        };
        Some(Self {
            selection,
            thread_root,
        })
    }

    pub fn matches_view(&self, view: &ConversationView) -> bool {
        self.thread_root == view.pinned_thread
            && view
                .current
                .as_ref()
                .is_some_and(|current| current.selection == self.selection)
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Shows {
    Conversation,
    Recap,
    NewChat,
}

/// How a window of its own was asked to go.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Leaving {
    Return,
    Close,
}

pub struct ConversationView {
    app: Entity<AppState>,
    pinned: bool,
    pinned_thread: Option<String>,
    /// This view is the thread pane of a channel view, which hosts it.
    in_pane: bool,
    thread_pane: Option<thread_pane::ThreadPane>,
    /// Panes that were left with something a stored draft leaves out, such as a file.
    kept_panes: HashMap<feed::PostKey, thread_pane::ThreadPane>,
    /// What the user dragged the pane to, kept across threads and runs.
    thread_pane_width: f32,
    pane_dragging: bool,
    popped_out: bool,
    /// Shows the recap of one meeting and nothing of its chat.
    recap_only: bool,
    // call window and pop-out each show the image viewer in there own window
    window_handle: AnyWindowHandle,
    scroller: Entity<MessageScrollerState>,
    composer: Entity<Composer>,
    subject: Entity<InputState>,
    new_post_open: bool,
    reply_editor: Option<(feed::PostKey, feed::ReplyEditor)>,
    kept_replies: HashMap<feed::PostKey, feed::ReplyEditor>,
    /// The post whose reply was open when the user left, for each conversation.
    left_replies: HashMap<String, String>,
    feed_stash: Option<FeedStash>,
    feed_rows_seen: Rc<Cell<usize>>,
    feed_at_top: bool,
    /// The layout and order the rows were last built for.
    last_feed_shape: (ChannelKind, ChannelPostOrder),
    last_message_density: MessageDensity,
    older_anchor: Option<String>,
    draft: Entity<NewChatDraft>,
    /// The text a link put into the compose box. Unchanged, the next link may replace it.
    link_text: Option<String>,
    draft_active: bool,
    /// The message whose suggested answers are gone: one of them went into the box.
    suggestions_put_away: Option<String>,
    /// Whether the drawn suggestions are hidden, because the user reads older messages.
    suggestions_hidden: std::cell::Cell<Option<bool>>,
    feedback: Option<proposal::Feedback>,
    draft_created: Option<(Vec<String>, String)>,
    /// In the order they were left.
    kept_new_chats: Vec<send::KeptNewChat>,
    /// What Teams is creating a chat for, by the key of its first message. Also after New chat was
    /// left or discarded.
    chats_being_created: HashMap<String, send::NewChatFor>,
    /// The people and the group name the failed first messages on screen were written for.
    failed_for: send::KeptNewChat,
    draft_error: Option<String>,
    saved_jump: Option<(Selection, String, Option<String>)>,
    /// The message the user opened: its thread gets the keyboard once it shows.
    opened_by_user: Option<String>,
    rows: Rc<RefCell<Vec<Row>>>,
    current: Option<Current>,
    pending: Vec<MessageRow>,
    saving_edits: HashMap<String, Rc<RefCell<send::SavingEdits>>>,
    deleting_messages: HashSet<String>,
    pending_counter: usize,
    pending_outgoing: HashMap<String, Outgoing>,
    sent_previews: VecDeque<(String, Vec<LocalImage>)>,
    pending_reactions: PendingReactions,
    hovered_message: Option<String>,
    hover_leave_serial: u64,
    pointer_on: PointerOn,
    toolbar_hovered: Option<String>,
    context_menu: Option<OpenContextMenu>,
    context_serial: u64,
    timeline_bounds: TimelineBounds,
    post_message_bounds: PostMessageBounds,
    post_folds: PostFolds,
    transcript: Entity<transcript::Transcript>,
    /// Whether the cached rows need to be redrawn.
    transcript_changed: bool,
    transcript_look: Option<transcript::TranscriptLook>,
    /// Names shown in the typing indicator on the previous frame.
    typing_shown: Vec<Face>,
    typing_offset: Rc<Cell<f32>>,
    typing_measure: Rc<TypingMeasure>,
    typing_pulse: Entity<TypingPulse>,
    /// Files picked in the Shared tab are on their way into the chat.
    chat_upload_running: bool,
    header_width: Rc<Cell<f32>>,
    header_title_width: Cell<f32>,
    /// How wide the buttons of each conversation's header were drawn.
    header_buttons_width: RefCell<HashMap<String, Rc<Cell<f32>>>>,
    header_fit: header_fit::HeaderFit,
    /// The header offers "Back to meeting" instead of Join.
    header_in_meeting: Cell<bool>,
    /// The faces beside Join and how many digits count the others: both change its width.
    header_call_faces: Cell<(usize, usize)>,
    /// Who is in the call that runs in this group chat, followed while the header shows it.
    chat_call: Option<ChatCallRoster>,
    header_has_copilot: Cell<bool>,
    toolbar_pinned: Option<String>,
    /// The message whose reaction picker was opened by a key, and where the focus was before.
    keyed_picker: Option<(String, Option<FocusHandle>)>,
    toolbar_suppressed: Option<String>,
    recent: Entity<emoji::Recent>,
    picker: Entity<ReactionPicker>,
    reaction_details: Option<ReactionDetails>,
    highlight: Option<JumpHighlight>,
    highlight_end: Option<Task<()>>,
    fetched_jump: Option<String>,
    loading_post: Option<String>,
    pin_index: usize,
    channel_details_open: bool,
    copilot: copilot::CopilotPane,
    pinned_posts_expanded: bool,
    details_people_expanded: bool,
    details_updates_expanded: bool,
    channel_details_scroll: ScrollHandle,
    scroller_watch: Option<(EntityId, Subscription)>,
    pin_previews: HashMap<String, pins::PinPreview>,
    pin_fetches: HashSet<String>,
    notice: Option<String>,
    /// The user wanted this window away while it held something unstored.
    stays_for: Cell<Option<Leaving>>,
    /// The notice raised by a failed older-messages load, to clear it once a load works.
    older_failed_notice: Option<String>,
    scheduled_failure: Option<scheduled::ScheduledFailure>,
    scheduled_in_flight: HashSet<String>,
    drag_file_count: usize,
    sync_generation: u64,
    rebuild_generation: u64,
    window_active: bool,
    covered: bool,
    /// What agents ask here that a screen reader already said.
    heard_from_agents: Vec<String>,
    reads_agent_cards: bool,
    /// The chat request whose messages are shown before an answer.
    previewed_request: Option<String>,
    /// The conversation opened without an engine, like the one reopened at start. Personal
    /// accounts never get an engine, so there it stays set and nothing waits for it.
    opened_offline: bool,
    pane: ChannelPane,
    recap: recap::RecapState,
    storyline: storyline::StorylinePane,
    board: whiteboard::BoardPane,
    recap_search: Entity<InputState>,
    channel_tabs: Vec<ChannelTabRecord>,
    tab_links: HashMap<String, String>,
    focus_handle: FocusHandle,
    shared_cursor: shared::SharedCursor,
    recap_cursor: ListCursor,
    message_cursor: message_cursor::MessageCursor,
    shared: SharedState,
    demo_library: DemoLibrary,
    new_folder_input: Option<Entity<InputState>>,
    agent_layouts: HashMap<String, (usize, bool)>,
    agent_runs: Rc<RefCell<HashMap<String, AgentRun>>>,
    reaction_proposals: Rc<RefCell<HashMap<String, ReactionProposal>>>,
    right_press: RightPress,
    receipt_fade: receipt_fade::ReceiptFade,
    appear_tracker: appear_tracker::AppearTracker,
    new_messages: new_messages::NewMessages,
    find_panel: Option<Entity<FindPanel>>,
    find_subscription: Option<Subscription>,
    group_name: GroupNameSlot,
    members_open: Rc<Cell<bool>>,
    clip_task: Option<Task<()>>,
    _subscriptions: Vec<Subscription>,
}

struct RebuildPlan {
    conversation_id: String,
    is_chat: bool,
    mode: ViewMode,
    limit: usize,
    /// Only messages that arrived may bring the count above this; `limit` leaves room for them.
    loaded_limit: usize,
    /// Older messages load only when somebody asks for them, not with an update.
    oldest_shown: Option<DateTime<Utc>>,
    loading_post: bool,
    thread_root: Option<String>,
    window: Option<(DateTime<Utc>, DateTime<Utc>, bool, bool)>,
    syncing_messages: bool,
    can_load_older: bool,
    missing_thread: bool,
    start: Option<StartInfo>,
    channel_post_order: ChannelPostOrder,
    channel_kind: ChannelKind,
    /// The posts that my own replies belong to which are not sent yet.
    unsent_reply_roots: HashSet<String>,
}

struct LoadedRecords {
    records: Vec<MessageRecord>,
    sync_has_more: bool,
    /// The store may hold older messages than the limit let through.
    more_cached: bool,
    /// Replies of a Threads channel that were also sent to the channel.
    shared_replies: HashSet<String>,
    /// Deleted messages with replies.
    answered_deletes: HashSet<String>,
    /// How many of `records` the limit let through.
    paged: usize,
    /// When the oldest of those was written.
    oldest_paged: Option<DateTime<Utc>>,
    /// How many older replies of a long thread are not in `records`, by its post.
    left_out_replies: HashMap<String, usize>,
}

struct BuiltRows {
    rows: Vec<Row>,
    has_older: bool,
    placeholders: bool,
}

fn load_records(store: &store::Store, plan: &RebuildPlan) -> LoadedRecords {
    let sync_state = store.sync_state(&plan.conversation_id).ok().flatten();
    let mut records = match (&plan.thread_root, plan.window) {
        (Some(root_id), _) => store
            .thread_messages(&plan.conversation_id, root_id)
            .unwrap_or_default(),
        (None, Some((oldest, newest, _, _))) => store
            .messages_between(&plan.conversation_id, oldest, newest)
            .unwrap_or_default(),
        (None, None) if plan.is_chat => without_islands(
            store
                .messages(&plan.conversation_id, None, plan.limit)
                .unwrap_or_default(),
            sync_state.as_ref().and_then(|state| state.oldest_loaded),
        ),
        (None, None) => store
            .messages(&plan.conversation_id, None, plan.limit)
            .unwrap_or_default(),
    };
    let mut more_cached =
        plan.thread_root.is_none() && plan.window.is_none() && records.len() >= plan.limit;
    if let Some(oldest_shown) = plan.oldest_shown {
        let beyond = records.len().saturating_sub(plan.loaded_limit);
        let unasked = records[..beyond]
            .iter()
            .take_while(|record| record.created_at < oldest_shown)
            .count();
        records.drain(..unasked);
        more_cached |= unasked > 0;
    }
    let paged = records.len();
    let oldest_paged = records.first().map(|record| record.created_at);
    let shows_shared = plan.is_chat || plan.channel_kind == ChannelKind::Threads;
    let shared_replies = if shows_shared && plan.thread_root.is_none() {
        store
            .shared_reply_ids(&plan.conversation_id)
            .unwrap_or_default()
    } else {
        HashSet::new()
    };
    let mut left_out_replies = HashMap::new();
    if plan.mode == ViewMode::ThreadList && plan.window.is_none() {
        match plan.channel_kind {
            ChannelKind::Threads => add_quoted_posts(store, plan, &shared_replies, &mut records),
            ChannelKind::Posts => left_out_replies = bring_back_threads(store, plan, &mut records),
        }
    }
    LoadedRecords {
        shared_replies,
        answered_deletes: store
            .answered_deletes(&plan.conversation_id, &records)
            .unwrap_or_default(),
        more_cached,
        paged,
        oldest_paged,
        left_out_replies,
        // A missing 1:1 has no history, but only a real sync may confirm it in the store.
        sync_has_more: match sync_state {
            Some(state) => state.has_more,
            None => !plan.missing_thread || !records.is_empty(),
        },
        records,
    }
}

/// Adds the posts older than `records` that a reply among them quotes: one that was sent to the
/// Threads channel as well. [`drop_older_posts`] takes out their own rows.
fn add_quoted_posts(
    store: &store::Store,
    plan: &RebuildPlan,
    shared_replies: &HashSet<String>,
    records: &mut Vec<MessageRecord>,
) {
    let loaded: HashSet<&str> = records
        .iter()
        .map(|record| record.message_id.as_str())
        .collect();
    let quoted: Vec<String> = records
        .iter()
        .filter(|record| shared_replies.contains(&record.message_id))
        .filter_map(|record| record.reply_to_id.as_deref())
        .filter(|root_id| !loaded.contains(root_id))
        .map(str::to_owned)
        .collect();
    if quoted.is_empty() {
        return;
    }
    let posts = store
        .messages_by_id(&plan.conversation_id, &quoted)
        .unwrap_or_default();
    records.extend(posts.into_values());
    sort_by_time(records);
}

fn sort_by_time(records: &mut [MessageRecord]) {
    records.sort_by(|a, b| (a.created_at, &a.message_id).cmp(&(b.created_at, &b.message_id)));
}

/// Adds the post and its newest replies for each reply whose post is older than `records`: a Posts
/// channel shows a reply only with its post. [`drop_older_posts`] takes out the posts that do not
/// belong there. Returns how many replies of each long thread it left out.
fn bring_back_threads(
    store: &store::Store,
    plan: &RebuildPlan,
    records: &mut Vec<MessageRecord>,
) -> HashMap<String, usize> {
    let loaded: HashSet<String> = records
        .iter()
        .map(|record| record.message_id.clone())
        .collect();
    let missing: HashSet<String> = records
        .iter()
        .filter_map(|record| record.reply_to_id.as_deref())
        .chain(plan.unsent_reply_roots.iter().map(String::as_str))
        .filter(|root_id| !loaded.contains(*root_id))
        .map(str::to_owned)
        .collect();
    let mut added = Vec::new();
    let mut long_threads = Vec::new();
    for root_id in missing {
        let mut thread = store
            .latest_thread_messages(&plan.conversation_id, &root_id, BROUGHT_BACK_REPLIES)
            .unwrap_or_default();
        // The cache may hold replies without their post.
        if thread.iter().any(|record| record.message_id == root_id) {
            let unloaded = |record: &MessageRecord| !loaded.contains(&record.message_id);
            if thread.len() > BROUGHT_BACK_REPLIES {
                // The card of a meeting needs the notice that it ended.
                let mut notices = store
                    .thread_call_notices(&plan.conversation_id, &root_id)
                    .unwrap_or_default();
                let known: HashSet<&str> = thread
                    .iter()
                    .map(|record| record.message_id.as_str())
                    .collect();
                notices.retain(|notice| !known.contains(notice.message_id.as_str()));
                thread.extend(notices);
                long_threads.push(root_id);
            }
            added.extend(thread.into_iter().filter(unloaded));
        }
    }
    if !added.is_empty() {
        records.extend(added);
        sort_by_time(records);
    }
    let left_out = |root_id: String| {
        let all = store.reply_count(&plan.conversation_id, &root_id).ok()?;
        let here = records
            .iter()
            .filter(|record| record.reply_to_id.as_ref() == Some(&root_id))
            .filter(|record| !record.deleted && record.call_event_json.is_none())
            .count();
        Some((root_id, all.saturating_sub(here)))
    };
    long_threads.into_iter().filter_map(left_out).collect()
}

/// Without the posts from before the loaded messages that come with the older ones. A Threads
/// channel keeps each post where it was written. A Posts channel sorts by activity, so there a
/// reply that shows among the loaded messages, or one of mine not sent yet, keeps its post.
fn drop_older_posts(
    rows: &mut Vec<Row>,
    records: &[MessageRecord],
    oldest_paged: DateTime<Utc>,
    plan: &RebuildPlan,
) {
    let replied: HashSet<&str> = match plan.channel_kind {
        ChannelKind::Threads => HashSet::new(),
        ChannelKind::Posts => records
            .iter()
            .filter(|record| record.created_at >= oldest_paged && shows_in_channel(record))
            .filter_map(|record| record.reply_to_id.as_deref())
            .chain(plan.unsent_reply_roots.iter().map(String::as_str))
            .collect(),
    };
    rows.retain(|row| match row {
        Row::Post(post) => {
            post.root.created_at >= oldest_paged || replied.contains(post.root.key.as_str())
        }
        _ => true,
    });
}

fn build_rows(plan: &RebuildPlan, loaded: &LoadedRecords, context: &RowContext) -> BuiltRows {
    let records = &loaded.records;
    let has_older = loaded.more_cached || loaded.sync_has_more && plan.can_load_older;
    let placeholders = records.is_empty()
        && (plan.loading_post || plan.syncing_messages && plan.thread_root.is_none());
    if placeholders {
        return BuiltRows {
            rows: placeholder_rows(),
            has_older: false,
            placeholders,
        };
    }
    let records = &without_gone(
        records,
        &loaded.answered_deletes,
        plan.thread_root.as_deref(),
        context,
    );
    let (rows, has_older) = match &plan.mode {
        ViewMode::Flat => match plan.window {
            Some((_, _, has_older_window, has_newer_window)) => {
                let mut rows =
                    chat_rows(records, &loaded.shared_replies, context, has_older_window);
                if has_newer_window {
                    rows.push(Row::LoadNewer);
                }
                (rows, has_older_window)
            }
            None => {
                let mut rows = chat_rows(records, &loaded.shared_replies, context, has_older);
                if !has_older && let Some(start) = plan.start.clone() {
                    rows.insert(0, Row::Start(start));
                }
                (rows, has_older)
            }
        },
        ViewMode::ThreadList => {
            let mut rows = match plan.channel_kind {
                ChannelKind::Threads => {
                    thread_channel_rows(records, &loaded.shared_replies, context, has_older)
                }
                ChannelKind::Posts => {
                    thread_list_rows(records, context, has_older, plan.channel_post_order)
                }
            };
            if let Some(oldest_paged) = loaded.oldest_paged {
                drop_older_posts(&mut rows, records, oldest_paged, plan);
            }
            for row in &mut rows {
                if let Row::Post(post) = row
                    && let Some(count) = loaded.left_out_replies.get(&post.root.key)
                {
                    post.hidden_reply_count += count;
                }
            }
            (rows, has_older)
        }
        ViewMode::Thread(root_id) => (thread_rows(records, root_id, context), false),
    };
    BuiltRows {
        rows,
        has_older,
        placeholders,
    }
}

/// Waits longer after each failed older page, up to the longest quiet retry delay.
fn older_retry_delay(failures: usize) -> Duration {
    QUIET_RETRY_DELAYS[failures.min(QUIET_RETRY_DELAYS.len() - 1)]
}

fn open_limit(selection: &Selection) -> usize {
    match selection {
        Selection::Chat(_) => CHAT_OPEN_LIMIT,
        Selection::Channel(_) => CHANNEL_OPEN_LIMIT,
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DropTarget {
    Chat,
    Channel,
    Library,
    NewChat,
}

fn drop_overlay_text(title: &str, target: DropTarget, count: usize) -> (String, String) {
    let files = if count == 1 {
        tr("conversation.drop.one_file")
    } else {
        tr_with("conversation.drop.files", &[("count", &count.to_string())])
    };
    match target {
        DropTarget::Chat => (
            tr_with("conversation.drop.attach_to", &[("title", title)]),
            tr_with("conversation.drop.chat_detail", &[("files", &files)]),
        ),
        DropTarget::Channel => (
            tr_with("conversation.drop.attach_to", &[("title", title)]),
            tr_with("conversation.drop.channel_detail", &[("files", &files)]),
        ),
        DropTarget::Library => (
            tr_with("conversation.drop.upload_to", &[("title", title)]),
            tr_with("conversation.drop.library_detail", &[("files", &files)]),
        ),
        DropTarget::NewChat => (
            tr("conversation.drop.new_chat"),
            tr_with("conversation.drop.new_chat_detail", &[("files", &files)]),
        ),
    }
}

fn shown_in_view(mode: &ViewMode, record: &store::OutboxRecord) -> bool {
    match mode {
        ViewMode::Flat => record.target == OutboxTarget::Flat,
        ViewMode::ThreadList => matches!(record.target, OutboxTarget::Post | OutboxTarget::Thread),
        ViewMode::Thread(root_id) => {
            record.target == OutboxTarget::Thread
                && record.thread_root_id.as_deref() == Some(root_id.as_str())
        }
    }
}

impl ConversationView {
    fn file_actions(
        &self,
        downloads: &Downloads,
        message_key: &str,
        files: &[FileCard],
        view: WeakEntity<Self>,
        video: Option<WebViewProfile>,
        cx: &App,
    ) -> FileActions {
        let conversation_id = self.conversation_id().unwrap_or_default();
        let (key, cards) = (message_key.to_owned(), files.to_vec());
        let (preview_cards, preview_view, preview_key) = (cards.clone(), view.clone(), key.clone());
        let open_urls: Vec<&str> = files.iter().map(|card| card.open_url.as_str()).collect();
        let add_tab = self.tabs_to_change(cx).map(|conversation_id| {
            let (app, key, cards) = (self.app.clone(), key.clone(), cards.clone());
            Rc::new(move |index: usize, cx: &mut App| {
                if let Some(card) = cards.get(index) {
                    app.update(cx, |state, cx| {
                        state.add_file_tab(&conversation_id, &key, card, cx)
                    });
                }
            }) as crate::views::attachments::FileActivate
        });
        FileActions {
            add_tab,
            states: downloads.states_for(&conversation_id, message_key, &open_urls),
            activate: Rc::new(move |index, cx| {
                let Some(card) = cards.get(index).cloned() else {
                    return;
                };
                let key = key.clone();
                let conversation_id = conversation_id.clone();
                view.update(cx, |this, cx| {
                    this.activate_file(&conversation_id, &key, card, DownloadSource::Share, cx)
                })
                .ok();
            }),
            preview: Rc::new(move |index, window, cx| {
                let Some(card) = preview_cards.get(index).cloned() else {
                    return false;
                };
                preview_view
                    .update(cx, |this, cx| {
                        this.preview_file(card, DownloadSource::Share, &preview_key, window, cx)
                    })
                    .unwrap_or(false)
            }),
            video,
            external: false,
        }
    }

    /// Opens a picture in the image viewer (in the browser before the app is connected) and a file of
    /// kind `Other` in the text viewer; false for any other file. `message_key` is the key its download is tracked under, for the viewer's
    /// Download button.
    pub(super) fn preview_file(
        &mut self,
        card: FileCard,
        source: DownloadSource,
        message_key: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if card.open_url.is_empty() || !matches!(card.kind, FileKind::Image | FileKind::Other) {
            return false;
        }
        let state = self.app.read(cx);
        if card.kind == FileKind::Image && state.engine.is_none() && !state.mode.demo {
            // Nothing to download it with yet, but the browser can still show it.
            app_base::open_link::open_url(cx, &card.open_url);
            return true;
        }
        let (view, conversation_id, key) = (
            cx.weak_entity(),
            self.conversation_id().unwrap_or_default(),
            message_key.to_owned(),
        );
        let (download_card, download_source) = (card.clone(), source.clone());
        let download: Rc<dyn Fn(&mut Window, &mut App)> = Rc::new(move |_, cx| {
            let (card, source) = (download_card.clone(), download_source.clone());
            view.update(cx, |this, cx| {
                this.activate_file(&conversation_id, &key, card, source, cx)
            })
            .ok();
        });
        if card.kind == FileKind::Image {
            let file = PictureFile {
                card,
                source,
                download,
            };
            self.open_picture_file(file, message_key, cx)
        } else {
            open_text_viewer(self.app.clone(), card, source, download, window, cx);
            true
        }
    }

    /// Like Teams, the viewer shows this one file, not the pictures around it. False when no
    /// conversation is open.
    fn open_picture_file(
        &mut self,
        file: PictureFile,
        message_key: &str,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(current) = self.current.as_ref() else {
            return false;
        };
        let conversation_id = current.selection.conversation_id().to_owned();
        let app = self.app.read(cx);
        let (message_key, sender_id, author, time) =
            match app.message_record(&conversation_id, message_key) {
                Some(record) => (
                    record.message_id,
                    record.sender_id,
                    record.sender_name,
                    Some(record.created_at),
                ),
                // A library file has no message, so the header names who changed it last.
                None => {
                    let entry = self.shared.entry_at(&file.card.open_url);
                    (
                        String::new(),
                        None,
                        entry.and_then(|entry| entry.modified_by.clone()),
                        entry.and_then(|entry| entry.modified_at),
                    )
                }
            };
        let today = Local::now().date_naive();
        let item = GalleryItem {
            message_key,
            image: file.card.preview().unwrap_or_else(|| ImageRef {
                id: String::new(),
                url: String::new(),
                width: None,
                height: None,
                alt: None,
            }),
            sender_id,
            author: author.unwrap_or_else(|| tr("state.message.unknown_author")),
            time: time.map_or_else(String::new, |time| {
                viewer_time_label(time, today, app_base::format::Zone::Local)
            }),
            caption: file.card.name.clone(),
        };
        let request = ViewerRequest {
            conversation_title: selection_title(&app.sidebar, &current.selection),
            conversation_id,
            items: vec![item],
            index: 0,
            file: Some(file),
        };
        let window = self.window_handle.window_id();
        self.app.update(cx, |state, cx| {
            state.request_image_viewer(window, request, cx)
        });
        true
    }

    fn open_image_viewer(&mut self, message_key: &str, url: &str, cx: &mut Context<Self>) {
        let Some(current) = self.current.as_ref() else {
            return;
        };
        let now = Local::now();
        let items = collect_gallery(
            &self.rows.borrow(),
            now.date_naive(),
            app_base::format::Zone::Local,
        );
        let Some(index) = position_of(&items, message_key, url) else {
            return;
        };
        let request = ViewerRequest {
            conversation_id: current.selection.conversation_id().to_owned(),
            conversation_title: selection_title(&self.app.read(cx).sidebar, &current.selection),
            items,
            index,
            file: None,
        };
        let window = self.window_handle.window_id();
        self.app.update(cx, |state, cx| {
            state.request_image_viewer(window, request, cx)
        });
    }

    fn play_clip(
        &mut self,
        message_key: &str,
        image: &ImageRef,
        clip_url: String,
        cx: &mut Context<Self>,
    ) {
        let cached = self
            .app
            .read(cx)
            .directory
            .image(&clip_url)
            .map(|entry| entry.path.clone());
        let download = if cached.is_some() {
            None
        } else {
            let Some(engine) = self.app.read(cx).engine.clone() else {
                return;
            };
            let clip = ImageRef {
                id: clip_url.clone(),
                url: clip_url,
                width: None,
                height: None,
                alt: None,
            };
            Some(runtime::spawn(
                async move { engine.fetch_image(&clip).await },
            ))
        };
        let mut request = self.current.as_ref().and_then(|current| {
            video_clip_request(
                &self.rows.borrow(),
                message_key,
                image,
                PathBuf::new(),
                selection_title(&self.app.read(cx).sidebar, &current.selection),
                Local::now().date_naive(),
                app_base::format::Zone::Local,
            )
        });
        let window = self.window_handle.window_id();
        self.clip_task = Some(cx.spawn(async move |this, cx| {
            let path = match (cached, download) {
                (Some(path), _) => path,
                (None, Some(download)) => match download.await {
                    Ok(Ok(Some(path))) => path,
                    Ok(Err(error)) => {
                        this.update(cx, |this, cx| {
                            let detail = short_error(&error);
                            this.show_notice(
                                &tr_with("video_viewer.failed", &[("detail", detail.as_str())]),
                                cx,
                            )
                        })
                        .ok();
                        return;
                    }
                    _ => return,
                },
                (None, None) => return,
            };
            let in_app = cx
                .background_executor()
                .spawn(async { video_player::available() })
                .await;
            this.update(cx, |this, cx| {
                this.clip_task = None;
                if in_app && let Some(request) = request.as_mut() {
                    request.path = path;
                    let request = request.clone();
                    this.app.update(cx, |state, cx| {
                        state.request_video_viewer(window, request, cx)
                    });
                } else {
                    cx.open_with_system(&path);
                }
            })
            .ok();
        }));
    }

    fn activate_file(
        &mut self,
        conversation_id: &str,
        message_key: &str,
        card: FileCard,
        source: DownloadSource,
        cx: &mut Context<Self>,
    ) {
        let key = DownloadKey::new(conversation_id, message_key, &card.open_url);
        if self
            .app
            .update(cx, |state, cx| {
                state.retry_bulk_download(&key, Some(&source), cx)
            })
            .is_some()
        {
            return;
        }
        let current = self.app.read(cx).downloads.state(&key).cloned();
        match downloads::click_action(current.as_ref()) {
            ClickAction::Ignore => {}
            ClickAction::Reveal(path) if path.exists() => {
                let folder = downloads::saved_folder(&path);
                match downloads::reveal_target(&path, true, folder) {
                    RevealTarget::File(path) => downloads::reveal_in_file_manager(&path),
                    RevealTarget::Folder(folder) => cx.open_with_system(&folder),
                }
            }
            ClickAction::Start | ClickAction::Reveal(_) => {
                let (demo, ask) = {
                    let state = self.app.read(cx);
                    (state.mode.demo, downloads::load_ask_where(&state.store))
                };
                let directory = if demo {
                    downloads::demo_directory()
                } else {
                    downloads::downloads_directory()
                };
                let name = downloads::free_name(&directory, &card.name);
                if !ask {
                    self.start_download(key, card, source, directory.join(name), false, cx);
                    return;
                }
                let receiver = cx.prompt_for_new_path(&directory, Some(&name));
                cx.spawn(async move |this, cx| {
                    if let Ok(Ok(Some(target))) = receiver.await {
                        this.update(cx, |this, cx| {
                            let replace = target.exists();
                            this.start_download(key, card, source, target, replace, cx)
                        })
                        .ok();
                    }
                })
                .detach();
            }
        }
    }

    fn start_download(
        &mut self,
        key: DownloadKey,
        card: FileCard,
        source: DownloadSource,
        target: PathBuf,
        replace: bool,
        cx: &mut Context<Self>,
    ) {
        self.app.update(cx, |state, cx| {
            state.start_download(key, card, source, target, replace, cx);
        });
    }

    pub fn new(app: Entity<AppState>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        Self::build(app, None, None, window, cx)
    }

    pub fn for_call(
        app: Entity<AppState>,
        chat: &CallChat,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        Self::build(
            app,
            Some(chat.selection.clone()),
            chat.thread_root.clone(),
            window,
            cx,
        )
    }

    fn pop_out_thread(&self, post_id: &str, cx: &mut Context<Self>) {
        let Some(conversation_id) = self.conversation_id() else {
            return;
        };
        let target = PopOutTarget {
            conversation_id,
            thread_root: Some(post_id.to_owned()),
        };
        pop_out(&self.app, &target, cx);
    }

    /// Whether a short list of posts rests against the composer: the thread pane, the feed of a
    /// Threads channel and a thread of a Threads channel in a window of its own.
    fn posts_rest_at_bottom(&self, in_feed: bool, cx: &App) -> bool {
        self.in_pane
            || ((in_feed || self.pinned_thread.is_some())
                && self.channel_kind(cx) == ChannelKind::Threads)
    }

    pub fn popped_out(
        app: Entity<AppState>,
        selection: Selection,
        thread_root: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let mut view = Self::build(app, Some(selection), thread_root, window, cx);
        view.popped_out = true;
        view
    }

    /// Creates a pinned conversation view for the Saved quick-view detail pane.
    pub fn for_saved(
        app: Entity<AppState>,
        selection: Selection,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        Self::build(app, Some(selection), None, window, cx)
    }

    fn jump_to_quoted(&mut self, message_id: &str, cx: &mut Context<Self>) {
        if let Some(conversation_id) = self.conversation_id() {
            self.jump_to_message(&conversation_id, message_id, cx);
        }
    }

    /// Flushes any pending composer draft immediately before this view is dropped.
    pub(crate) fn save_draft_now(&mut self, cx: &mut Context<Self>) {
        self.composer
            .update(cx, |composer, cx| composer.save_draft_now(cx));
    }

    /// Saves what was typed here and in the thread beside it, before the window closes.
    pub(crate) fn save_typed_drafts(&mut self, cx: &mut Context<Self>) {
        self.composer
            .update(cx, |composer, cx| composer.save_typed_draft(cx));
        if let Some(pane) = &self.thread_pane {
            pane.view.update(cx, |view, cx| view.save_typed_drafts(cx));
        }
    }

    /// The recap of one meeting in a window of its own.
    pub(super) fn recap_window(
        app: Entity<AppState>,
        start: recap::RecapStart,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let chat = Selection::Chat(start.chat_id.clone());
        let mut view = Self::build_for(app, Some(chat), None, Shows::Recap, window, cx);
        view.popped_out = true;
        view.start_recap(start, cx);
        // It has no message box.
        view.focus_page(window, cx);
        view
    }

    /// A new chat in a window of its own, which goes on with the chat once it is sent.
    pub(super) fn new_chat_window(
        app: Entity<AppState>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let mut view = Self::build_for(app, None, None, Shows::NewChat, window, cx);
        view.popped_out = true;
        view
    }

    fn build(
        app: Entity<AppState>,
        pinned: Option<Selection>,
        pinned_thread: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        Self::build_for(app, pinned, pinned_thread, Shows::Conversation, window, cx)
    }

    fn build_for(
        app: Entity<AppState>,
        pinned: Option<Selection>,
        pinned_thread: Option<String>,
        shows: Shows,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let scroller = cx.new(|cx| MessageScrollerState::new(0, cx));
        let composer = cx.new(|cx| {
            let mut composer = Composer::new(app.clone(), window, cx);
            composer.set_message_look(super::message_row::preview_row);
            composer
        });
        let subject = subject_input(window, cx);
        let recap_search = recap::search_input(window, cx);
        let recent = cx.new(|cx| emoji::Recent::load(&app.read(cx).store));
        let picker = cx.new(|cx| ReactionPicker::new(app.clone(), recent.clone(), window, cx));
        let draft = cx.new(|cx| NewChatDraft::new(app.clone(), window, cx));
        let mut subscriptions = vec![
            cx.subscribe_in(&app, window, Self::on_app_event),
            cx.subscribe_in(&composer, window, Self::on_composer_event),
            cx.observe(&composer, |this, composer, cx| {
                composer.update(cx, |composer, cx| composer.keep_failed_edit(cx));
                if this.notice.is_some()
                    && !composer.read(cx).is_editing()
                    && this.notice == Some(tr("conversation.notice.edit_failed_restored"))
                {
                    this.notice = None;
                    cx.notify();
                }
                if this.stays_for.get().is_some() {
                    cx.notify();
                }
            }),
            cx.subscribe_in(&draft, window, Self::on_draft_event),
            cx.subscribe_in(&subject, window, Self::on_subject_event),
            cx.subscribe_in(&recap_search, window, Self::on_recap_search_event),
            cx.observe_window_activation(window, Self::on_window_activation),
            cx.on_focus_lost(window, Self::follow_lost_keyboard),
            cx.observe_global_in::<ActiveLocale>(window, Self::on_language_changed),
            cx.on_app_quit(|this, cx| {
                if !this.covered || this.composer.read(cx).has_unsaved_draft() {
                    this.composer
                        .update(cx, |composer, cx| composer.save_draft_now(cx));
                }
                async {}
            }),
            cx.observe_keystrokes(|this, event, window, cx| {
                if event.keystroke.key == "escape" {
                    this.close_reaction_details(cx);
                    this.close_context_menu(false, window, cx);
                }
            }),
        ];
        let voice = super::voice_note::voice_player(cx);
        subscriptions.push(cx.observe(&voice, |_, _, cx| cx.notify()));
        if let Some(runs) = crate::agents::runs_handle(cx) {
            subscriptions.push(cx.observe(&runs, |this, _, cx| {
                this.sync_agent_chips(cx);
                this.refresh_copilot_button(cx);
            }));
        }
        if let Some(api) = crate::agent_api::of_account(app.read(cx), cx) {
            subscriptions.push(cx.observe(&api, |this, _, cx| {
                this.sync_reaction_pills(cx);
                this.say_what_agents_ask(cx);
                cx.notify();
            }));
        }
        if let Some(super::app_hooks::UserActive(active)) = cx.try_global() {
            let mut active = active.clone();
            cx.spawn(async move |this, cx| {
                while active.changed().await.is_ok() {
                    let back = *active.borrow_and_update();
                    if back
                        && this
                            .update(cx, |this, cx| {
                                this.mark_read(ReadTrigger::Activation, cx);
                                cx.notify();
                            })
                            .is_err()
                    {
                        break;
                    }
                }
            })
            .detach();
        }
        let typing_measure = Rc::new(TypingMeasure::default());
        let typing_pulse = cx.new({
            let typing_measure = typing_measure.clone();
            |cx| TypingPulse::new(typing_measure, composer.clone(), cx)
        });
        let last_feed_shape = (ChannelKind::Posts, app.read(cx).channel_post_order);
        let thread_pane_width = thread_pane::stored_pane_width(&app.read(cx).store);
        let last_message_density = app.read(cx).account_chat_settings().message_density;
        subscriptions.extend(Self::watch_transcript(&app, &recent, cx));
        let post_message_bounds = PostMessageBounds::default();
        let transcript = cx.new(|_| transcript::Transcript::new(post_message_bounds.clone()));
        let mut view = ConversationView {
            app,
            pinned: pinned.is_some() || shows == Shows::NewChat,
            pinned_thread,
            in_pane: false,
            thread_pane: None,
            kept_panes: HashMap::new(),
            thread_pane_width,
            pane_dragging: false,
            popped_out: false,
            recap_only: shows == Shows::Recap,
            window_handle: window.window_handle(),
            scroller,
            composer,
            subject,
            new_post_open: false,
            reply_editor: None,
            kept_replies: HashMap::new(),
            left_replies: HashMap::new(),
            feed_stash: None,
            feed_rows_seen: Rc::new(Cell::new(usize::MAX)),
            feed_at_top: true,
            last_feed_shape,
            last_message_density,
            older_anchor: None,
            draft,
            link_text: None,
            draft_active: false,
            suggestions_put_away: None,
            suggestions_hidden: Default::default(),
            feedback: None,
            draft_created: None,
            kept_new_chats: Vec::new(),
            chats_being_created: HashMap::new(),
            failed_for: Default::default(),
            draft_error: None,
            saved_jump: None,
            opened_by_user: None,
            rows: Rc::new(RefCell::new(Vec::new())),
            current: None,
            pending: Vec::new(),
            saving_edits: HashMap::new(),
            deleting_messages: HashSet::new(),
            pending_counter: 0,
            pending_outgoing: HashMap::new(),
            sent_previews: VecDeque::new(),
            pending_reactions: HashMap::new(),
            hovered_message: None,
            hover_leave_serial: 0,
            pointer_on: PointerOn::default(),
            toolbar_hovered: None,
            context_menu: None,
            context_serial: 0,
            timeline_bounds: TimelineBounds::default(),
            post_message_bounds,
            post_folds: PostFolds::default(),
            transcript,
            transcript_changed: true,
            transcript_look: None,
            typing_shown: Vec::new(),
            typing_offset: Rc::new(Cell::new(TYPING_BOTTOM_GAP)),
            typing_measure,
            typing_pulse,
            chat_upload_running: false,
            header_width: Rc::default(),
            header_title_width: Cell::default(),
            header_buttons_width: RefCell::default(),
            header_fit: header_fit::HeaderFit::default(),
            header_in_meeting: Cell::default(),
            header_call_faces: Cell::default(),
            chat_call: None,
            header_has_copilot: Cell::default(),
            toolbar_pinned: None,
            keyed_picker: None,
            toolbar_suppressed: None,
            recent,
            picker,
            reaction_details: None,
            highlight: None,
            highlight_end: None,
            fetched_jump: None,
            loading_post: None,
            pin_index: 0,
            channel_details_open: false,
            copilot: copilot::CopilotPane::default(),
            pinned_posts_expanded: false,
            details_people_expanded: false,
            details_updates_expanded: false,
            channel_details_scroll: ScrollHandle::new(),
            scroller_watch: None,
            pin_previews: HashMap::new(),
            pin_fetches: HashSet::new(),
            notice: None,
            stays_for: Cell::new(None),
            older_failed_notice: None,
            scheduled_failure: None,
            scheduled_in_flight: HashSet::new(),
            drag_file_count: 0,
            sync_generation: 0,
            rebuild_generation: 0,
            window_active: window.is_window_active(),
            covered: false,
            heard_from_agents: Vec::new(),
            reads_agent_cards: false,
            previewed_request: None,
            opened_offline: false,
            pane: ChannelPane::Posts,
            recap: recap::RecapState::default(),
            storyline: storyline::StorylinePane::default(),
            board: whiteboard::BoardPane::default(),
            recap_search,
            channel_tabs: Vec::new(),
            tab_links: HashMap::new(),
            focus_handle: cx.focus_handle(),
            shared_cursor: shared::SharedCursor::new(cx),
            recap_cursor: ListCursor::new(crate::views::recap_tab::RECAP_FILES_TAG, cx),
            message_cursor: message_cursor::MessageCursor::new(cx),
            shared: SharedState::default(),
            demo_library: DemoLibrary::default(),
            new_folder_input: None,
            agent_layouts: HashMap::new(),
            agent_runs: Rc::new(RefCell::new(HashMap::new())),
            reaction_proposals: Rc::new(RefCell::new(HashMap::new())),
            right_press: RightPress::default(),
            receipt_fade: receipt_fade::ReceiptFade::default(),
            appear_tracker: appear_tracker::AppearTracker::default(),
            new_messages: Default::default(),
            find_panel: None,
            find_subscription: None,
            group_name: GroupNameSlot::default(),
            members_open: Rc::default(),
            clip_task: None,
            _subscriptions: subscriptions,
        };
        // The main window comes back from the tray with the chat that was being started.
        if shows == Shows::NewChat || pinned.is_none() && view.app.read(cx).new_chat {
            view.enter_draft(window, cx);
        } else if let Some(selection) = pinned.or_else(|| view.app.read(cx).selection.clone()) {
            view.open(selection, window, cx);
        }
        unsent::remember_conversation(cx.weak_entity(), cx);
        view
    }

    /// The people of the new chat that the view shows.
    #[cfg(any(test, feature = "test-support"))]
    pub fn drafted_people(&self, cx: &App) -> Option<Vec<String>> {
        let chips = self.draft_active.then(|| self.draft.read(cx).chips())?;
        Some(chips.iter().map(|pick| pick.name.clone()).collect())
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn shown_conversation(&self) -> Option<String> {
        self.conversation_id()
    }

    #[cfg_attr(not(windows), allow(dead_code))]
    pub fn opening_title(&self) -> Option<String> {
        let loading = self
            .rows
            .borrow()
            .iter()
            .any(|row| matches!(row, Row::Skeleton(_)));
        self.current
            .as_ref()
            .filter(|current| loading || current.opening)
            .map(|current| current.title.clone())
    }

    fn send_in_flight(&self) -> bool {
        self.pending
            .iter()
            .any(|row| matches!(row.delivery, Delivery::Sending))
    }

    fn on_window_activation(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.window_active = window.is_window_active();
        self.say_what_agents_ask(cx);
        self.mark_read(ReadTrigger::Activation, cx);
        // The same chat can be open in another window, with the same draft.
        if self.window_active {
            self.composer
                .update(cx, |composer, cx| composer.take_newer_draft(window, cx));
        } else if !self
            .composer
            .update(cx, |composer, cx| composer.is_composing(window, cx))
        {
            self.composer
                .update(cx, |composer, cx| composer.save_typed_draft(cx));
        }
    }

    pub fn set_covered(&mut self, covered: bool, cx: &mut Context<Self>) {
        if self.covered == covered {
            return;
        }
        self.covered = covered;
        self.new_messages.forget_all();
        if covered {
            self.remember_heard_texts();
        }
        if let Some(pane) = &self.thread_pane {
            pane.view
                .update(cx, |view, cx| view.set_covered(covered, cx));
        }
        if covered {
            self.chat_call = None;
            self.storyline.clear_shown();
            self.board.clear_shown();
            self.shared.cover_bulk_delete_context();
            self.save_draft_now(cx);
        } else {
            // Called from AppShell::render: marking read updates the app state, so not inside it.
            let this = cx.weak_entity();
            cx.defer(move |cx| {
                this.update(cx, |this, cx| {
                    if this.shared_active() || this.shows_recap() || this.channel_details_open {
                        this.refresh_shared_items(cx);
                    }
                    this.mark_read(ReadTrigger::Open, cx);
                    this.say_what_agents_ask(cx);
                    cx.notify();
                })
                .ok();
                // Later than the render, which covers the other view and so saves its draft.
                cx.with_window(this.entity_id(), |window, cx| {
                    this.update(cx, |this, cx| {
                        this.take_over_draft(window, cx);
                        this.show_failed_edit(None, window, cx);
                    })
                    .ok();
                });
            });
        }
    }

    /// Another view of the same chat may have changed the draft while this one was covered.
    fn take_over_draft(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.composer
            .update(cx, |composer, cx| composer.reload_stored_draft(window, cx));
    }

    fn on_app_event(
        &mut self,
        _: &Entity<AppState>,
        event: &AppEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // Some state changes emit an event without notifying the view.
        self.transcript_changed |= !matches!(event, AppEvent::Typing);
        match event {
            AppEvent::Selection if self.pinned => {}
            AppEvent::ChannelPicked(channel_id) => {
                let in_post = self.current.as_ref().is_some_and(|current| {
                    matches!(current.mode, ViewMode::Thread(_))
                        && current.selection.conversation_id() == channel_id
                });
                if in_post && !self.pinned && self.pinned_thread.is_none() {
                    self.back_to_threads(cx);
                }
            }
            AppEvent::ChatRekeyed {
                old_id,
                new_id,
                kept_target_draft,
            } => {
                self.composer.update(cx, |composer, cx| {
                    composer.rekey_conversation(old_id, new_id, *kept_target_draft, cx);
                });
                if !self.draft_active && self.conversation_id().as_deref() == Some(old_id.as_str())
                {
                    if self.pinned {
                        super::chat_pop_out::rekey_window(&self.app, old_id, new_id, cx);
                    }
                    self.open(Selection::Chat(new_id.clone()), window, cx);
                }
            }
            AppEvent::Selection => {
                self.reaction_details = None;
                let (new_chat, selection) = {
                    let state = self.app.read(cx);
                    (state.new_chat, state.selection.clone())
                };
                if new_chat {
                    self.enter_draft(window, cx);
                    return;
                }
                if self.draft_active {
                    if let Some((_, chat_id)) = self.draft_created.clone() {
                        self.carry_typed_into(chat_id, cx);
                    }
                    self.leave_draft(window, cx);
                }
                match selection {
                    Some(selection) => self.open(selection, window, cx),
                    None => {
                        self.shared.cancel_bulk_delete();
                        self.leave_thread_pane(cx);
                        self.board.clear();
                        self.close_storyline();
                        self.current = None;
                        self.rebuild(true, cx);
                    }
                }
            }
            AppEvent::Messages(conversation_id) => {
                let is_current = self
                    .current
                    .as_ref()
                    .is_some_and(|current| current.selection.conversation_id() == conversation_id);
                if is_current {
                    if self.shared_active() || self.shows_recap() || self.channel_details_open {
                        self.refresh_shared_items(cx);
                    }
                    self.refresh_rows(cx);
                    self.mark_read(ReadTrigger::Incoming, cx);
                    self.on_pins_changed(conversation_id, cx);
                }
            }
            AppEvent::MessagesInFront(messages) => self.say_new_messages(messages, cx),
            AppEvent::Images(keys) => self.remeasure_images(keys, cx),
            AppEvent::Cards(conversation_id) => self.refresh_cards(conversation_id, cx),
            AppEvent::Jump if self.pinned || self.pinned_thread.is_some() => {}
            AppEvent::Jump => self.apply_pending_jump(cx),
            AppEvent::Status => {
                self.cancel_bulk_delete_if_session_changed(cx);
                self.refresh_shared_after_visibility_change(cx);
                self.load_after_connect(cx);
                if let Some(current) = self.current.as_mut()
                    && current.sync.failed
                {
                    current.fetched = false;
                }
                self.start_fetch(cx);
            }
            AppEvent::EngineReady => {
                self.cancel_bulk_delete_if_session_changed(cx);
                self.refresh_shared_after_visibility_change(cx);
            }
            AppEvent::Directory => {
                self.reload_channel_tabs(cx);
                self.refresh_reactor_names(cx);
                cx.notify();
            }
            AppEvent::ForwardSelection => self.on_forward_selection_changed(window, cx),
            AppEvent::Calendar(CalendarRequest::WeekStart) => self.rebuild_in_background(cx),
            AppEvent::StoredDrafts => self.take_over_draft(window, cx),
            AppEvent::UnsentReplySaved { draft_key, text } => {
                let draft_key = draft_key.clone();
                let text = text.clone();
                self.composer.update(cx, |composer, cx| {
                    composer.absorb_unsent_reply(&draft_key, &text, window, cx);
                });
            }
            AppEvent::LocalPreviews if self.covered => self.take_over_draft(window, cx),
            // The paint that follows marks the entries on screen (`mark_activity_after_paint`).
            AppEvent::Activity | AppEvent::Calendar(CalendarRequest::CameOnline) => cx.notify(),
            AppEvent::AppCard { .. }
            | AppEvent::TaskDialog
            | AppEvent::PersonalSessionChanged
            | AppEvent::ShowConversation
            | AppEvent::Document
            | AppEvent::Organization
            | AppEvent::Contacts
            | AppEvent::LocalPreviews
            | AppEvent::Forward
            | AppEvent::MediaViewer { .. }
            | AppEvent::StatusMessage
            | AppEvent::SyncProgress
            | AppEvent::MissedUpdates { .. }
            | AppEvent::Calendar(_)
            | AppEvent::ShowCalendar { .. }
            | AppEvent::DeviceSettings(_)
            | AppEvent::Caption(_)
            | AppEvent::CaptionsEnded { .. }
            | AppEvent::Settings(_)
            | AppEvent::Profile
            | AppEvent::Citation
            | AppEvent::CallHistory
            | AppEvent::CustomEmoji
            | AppEvent::Ring
            | AppEvent::MissedCall(_)
            | AppEvent::MeetingReminder
            | AppEvent::MeetingChime
            | AppEvent::CallTone(_)
            | AppEvent::SoundSettings
            | AppEvent::RailOrder
            | AppEvent::FollowedStatus { .. }
            | AppEvent::ReminderDue(_)
            | AppEvent::OrgMessage(_)
            | AppEvent::Spellcheck
            | AppEvent::Org(_) => {}
            AppEvent::Call => self.refresh_join_button(cx),
            AppEvent::LiveMeeting => {
                self.follow_chat_call(cx);
                cx.notify();
            }
            AppEvent::Saved | AppEvent::Reminders | AppEvent::Refresh => cx.notify(),
            AppEvent::StorylinePolicy => {
                self.reload_channel_tabs(cx);
                cx.notify();
            }
            AppEvent::OpenRecap(link) => {
                if !self.pinned && self.conversation_id().as_deref() == Some(link.chat_id.as_str())
                {
                    self.open_recap_of(link.clone(), cx);
                }
            }
            AppEvent::OpenStoryline {
                chat_id,
                sub_entity_id,
            } => {
                if !self.pinned && self.conversation_id().as_deref() == Some(chat_id.as_str()) {
                    self.open_storyline_with_sub_entity(sub_entity_id.clone(), cx);
                }
            }
            AppEvent::Downloads => cx.notify(),
            AppEvent::Translation => self.refresh_rows(cx),
            AppEvent::ChatSettings => {
                self.rebuild_for_feed_shape(cx);
                let density = self.app.read(cx).account_chat_settings().message_density;
                if density != self.last_message_density {
                    self.last_message_density = density;
                    let len = self.rows.borrow().len();
                    self.scroller
                        .update(cx, |scroller, cx| scroller.remeasure_items(0..len, cx));
                }
            }
            AppEvent::Pins(conversation_id) => self.on_pins_changed(conversation_id, cx),
            AppEvent::SuggestedReplies(chat_id) => self.follow_suggested_replies(chat_id, cx),
            // Ignore repeated typing events and activity in other chats.
            AppEvent::Typing => {
                if self.typing_faces(cx) != self.typing_shown {
                    cx.notify();
                }
            }
            // The opening build reads the scheduled messages when it lands.
            AppEvent::Scheduled if self.is_opening() => {}
            AppEvent::Scheduled => self.rebuild_in_background(cx),
            AppEvent::Outbox {
                conversation_id, ..
            } => {
                if self.shows_outbox_of(conversation_id) {
                    let failed_before = self.failed_sends();
                    self.reload_pending(cx);
                    self.say_failed_sends(&failed_before, cx);
                    self.rebuild_unless_opening(cx);
                }
            }
            AppEvent::Sidebar => {
                self.drop_discarded_new_chat(cx);
                self.reload_channel_tabs(cx);
                if self.current.is_some() && self.feed_shape(cx) != self.last_feed_shape {
                    self.rebuild_for_feed_shape(cx);
                }
                self.mark_read(ReadTrigger::Incoming, cx);
                self.refresh_reactor_names(cx);
                if self.draft_active {
                    if !self.has_draft_pending() {
                        self.on_draft_changed(window, cx);
                    }
                } else {
                    self.refresh_title(cx);
                }
            }
        }
    }

    fn refresh_title(&mut self, cx: &mut Context<Self>) {
        let Some(current) = self.current.as_mut() else {
            return;
        };
        let title = selection_title(&self.app.read(cx).sidebar, &current.selection);
        if current.title != title {
            current.title = title;
            cx.notify();
        }
    }

    /// Day lines, receipts and names are stored in the rows. The scroll position stays.
    fn on_language_changed(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let subject = self.composer.read(cx).subject_placeholder();
        self.subject
            .update(cx, |input, cx| input.set_placeholder(subject, window, cx));
        self.refresh_title(cx);
        if let Some(conversation_id) = self.pin_conversation_id() {
            self.update_pin_previews(&conversation_id, cx);
        }
        for row in &mut self.pending {
            row.author = tr("common.you");
        }
        self.refresh_rows(cx);
    }

    fn on_composer_event(
        &mut self,
        _: &Entity<Composer>,
        event: &ComposerEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.report_composer_activity(event, cx);
        match event {
            ComposerEvent::Submit(outgoing) => self.submit_main((**outgoing).clone(), window, cx),
            ComposerEvent::Schedule { outgoing, send_at } => {
                self.schedule((**outgoing).clone(), *send_at, window, cx)
            }
            ComposerEvent::EditLast => self.edit_last_own(window, cx),
            ComposerEvent::FocusMessages => self.focus_messages(window, cx),
            ComposerEvent::Typing => self.send_typing(cx),
            ComposerEvent::Edited => {}
            ComposerEvent::ShowParticipants => {
                self.members_open.set(true);
                cx.notify();
            }
            ComposerEvent::ClosePost => self.cancel_new_post(window, cx),
            ComposerEvent::RestorePost(subject) => {
                self.composer
                    .update(cx, |composer, _| composer.take_restored_subject());
                self.restore_new_post(subject.clone(), window, cx)
            }
        }
    }

    fn typing_faces(&self, cx: &App) -> Vec<Face> {
        self.current
            .as_ref()
            .filter(|_| !self.draft_active && !self.in_feed())
            .map(|current| {
                let typing = &self.app.read(cx).typing;
                typing.faces(current.selection.conversation_id())
            })
            .unwrap_or_default()
    }

    fn render_typing_line(&mut self, cx: &App) -> Option<AnyElement> {
        let request = self.chat_request(cx);
        let hidden = self.shared_active()
            || self.recap_active()
            || request.is_some_and(|request| self.shows_request_page(&request));
        self.typing_shown = if hidden {
            Vec::new()
        } else {
            self.typing_faces(cx)
        };
        let faces = &self.typing_shown;
        if faces.is_empty() {
            return None;
        }
        let app = self.app.read(cx);
        let tooltip_text = typing_tooltip(
            &faces
                .iter()
                .map(|face| face.name.clone())
                .collect::<Vec<_>>(),
        );
        let faces_element = match faces.as_slice() {
            [face] => person_avatar(
                &app.directory,
                face.user_id.as_deref(),
                &face.name,
                AVATAR_SIZE,
            ),
            _ => member_stack(&app.directory, faces, faces.len(), |face, user_id| {
                opens_profile_on_avatar(face, &self.app, user_id)
            })
            .into_any_element(),
        };
        Some(
            h_flex()
                .debug_selector(|| TYPING_TAG.into())
                .h(px(TYPING_BUBBLE_HEIGHT))
                .px(px(TYPING_SIDE_INSET))
                .gap(px(AVATAR_GAP))
                .items_center()
                .child(
                    div()
                        .id("typing-faces")
                        .flex_none()
                        .tooltip(move |window, cx| {
                            Tooltip::new(tooltip_text.clone()).build(window, cx)
                        })
                        .child(faces_element),
                )
                .child(
                    h_flex()
                        .h_full()
                        .px(px(TYPING_BUBBLE_PADDING))
                        .items_center()
                        .rounded_full()
                        .bg(theme::surface_raised())
                        .child(typing_dot_slot(
                            &self.typing_measure,
                            self.typing_pulse.clone(),
                        )),
                )
                .into_any_element(),
        )
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn composer(&self) -> &Entity<Composer> {
        &self.composer
    }

    pub fn set_composer_text(&mut self, text: &str, window: &mut Window, cx: &mut Context<Self>) {
        self.composer
            .update(cx, |composer, cx| composer.set_text(text, window, cx));
        self.composer
            .update(cx, |composer, cx| composer.focus(window, cx));
    }

    pub fn focus_composer(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.composer
            .update(cx, |composer, cx| composer.focus(window, cx));
    }

    /// Where the focus goes when the conversation opens.
    pub fn take_focus(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.in_feed() {
            self.focus_page(window, cx);
        } else {
            self.focus_composer(window, cx);
        }
    }

    /// For a message the user just opened. Its chat can be open already, with the files on screen.
    pub fn take_focus_for_message(
        &mut self,
        conversation_id: &str,
        message_id: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.conversation_id().as_deref() == Some(conversation_id) {
            self.select_pane(ChannelPane::Posts, cx);
        }
        self.opened_by_user = Some(message_id.to_owned());
        self.take_focus(window, cx);
    }

    pub fn show_commands(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.composer
            .update(cx, |composer, cx| composer.show_commands(window, cx));
    }

    pub fn reply_to_latest_from_others(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.land_opening_rows(cx);
        self.move_composer(window, cx);
        let key = self
            .rows
            .borrow()
            .iter()
            .rev()
            .flat_map(Row::messages)
            .find(|message| !message.own)
            .map(|message| message.key.clone());
        if let Some(key) = key {
            self.begin_reply(&key, window, cx);
        }
    }

    /// The keys work on the page, and no message has the keyboard yet.
    pub(super) fn focus_page(&self, window: &mut Window, cx: &mut Context<Self>) {
        window.focus(&self.focus_handle, cx);
    }

    /// Opens the reaction picker of the newest message. Not in a list of posts, where the newest
    /// one may be out of view.
    pub fn react_to_latest(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.draft_active || self.in_feed() {
            return;
        }
        self.land_opening_rows(cx);
        let key = self
            .rows
            .borrow()
            .iter()
            .rev()
            .flat_map(Row::messages)
            .find(|message| !message.deleted)
            .map(|message| message.key.clone());
        let Some(key) = key else {
            return;
        };
        self.scroller
            .update(cx, |scroller, cx| scroller.scroll_to_end(cx));
        self.toolbar_suppressed = None;
        self.keyed_picker = Some((key.clone(), window.focused(cx)));
        self.set_pinned(&key, true, cx);
        self.picker
            .update(cx, |picker, cx| picker.reset(window, cx));
    }

    fn close_keyed_picker(&mut self, key: &str, window: &mut Window, cx: &mut Context<Self>) {
        if self
            .keyed_picker
            .as_ref()
            .is_none_or(|(open, _)| open != key)
        {
            return;
        }
        if let Some((_, Some(before))) = self.keyed_picker.take() {
            window.focus(&before, cx);
        }
    }

    pub fn reply_to_hovered(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(message_id) = self.hovered_message.clone() {
            self.begin_reply(&message_id, window, cx);
        }
    }

    pub(super) fn conversation_id(&self) -> Option<String> {
        self.current
            .as_ref()
            .map(|current| current.selection.conversation_id().to_owned())
    }

    fn own_record(&self, message_id: &str, cx: &App) -> Option<MessageRecord> {
        let conversation_id = self.conversation_id()?;
        let my_user_id = self.my_user_id(cx)?;
        self.app
            .read(cx)
            .store
            .messages_by_id(&conversation_id, &[message_id.to_owned()])
            .ok()?
            .remove(message_id)
            .filter(|record| !record.deleted && record.sender_id.as_deref() == Some(&my_user_id))
    }

    fn set_hover(&mut self, slot: HoverSlot, key: &str, hovered: bool, cx: &mut Context<Self>) {
        let pointer = self.pointer_on.slot(slot);
        if !hovered {
            if pointer.as_deref() == Some(key) {
                *pointer = None;
            }
            if !self.pointer_on.holds(key)
                && (self.hovered_message.as_deref() == Some(key)
                    || self.toolbar_hovered.as_deref() == Some(key))
            {
                self.leave_hover_later(key.to_owned(), cx);
            }
            return;
        }
        *pointer = Some(key.to_owned());
        self.hover_leave_serial += 1;
        if let Some(conversation_id) = self.conversation_id() {
            self.app.update(cx, |state, cx| {
                state.request_message_apps(&conversation_id, cx)
            });
        }
        match slot {
            HoverSlot::Row => self.hovered_message = Some(key.to_owned()),
            HoverSlot::Toolbar => self.toolbar_hovered = Some(key.to_owned()),
        }
        if matches!(slot, HoverSlot::Row)
            && self
                .toolbar_hovered
                .as_deref()
                .is_some_and(|toolbar| toolbar != key)
        {
            self.toolbar_hovered = None;
        }
        if let Some(suppressed) = self.toolbar_suppressed.as_deref()
            && self.hovered_message.as_deref() != Some(suppressed)
            && self.toolbar_hovered.as_deref() != Some(suppressed)
        {
            self.toolbar_suppressed = None;
        }
        cx.notify();
    }

    fn leave_hover_later(&mut self, key: String, cx: &mut Context<Self>) {
        self.hover_leave_serial += 1;
        let serial = self.hover_leave_serial;
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(HOVER_LEAVE_GRACE).await;
            this.update(cx, |this, cx| {
                if this.hover_leave_serial != serial || this.pointer_on.holds(&key) {
                    return;
                }
                if this.hovered_message.as_deref() == Some(key.as_str()) {
                    this.hovered_message = None;
                }
                if this.toolbar_hovered.as_deref() == Some(key.as_str()) {
                    this.toolbar_hovered = None;
                }
                if this.toolbar_suppressed.as_deref() == Some(key.as_str()) {
                    this.toolbar_suppressed = None;
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    fn suppress_toolbar(&mut self, key: &str, cx: &mut Context<Self>) {
        self.pointer_on.toolbar = None;
        if self.toolbar_hovered.as_deref() == Some(key) {
            self.toolbar_hovered = None;
        }
        self.toolbar_suppressed = Some(key.to_owned());
        cx.notify();
    }

    fn set_pinned(&mut self, key: &str, open: bool, cx: &mut Context<Self>) {
        if open {
            self.toolbar_pinned = Some(key.to_owned());
        } else if self.toolbar_pinned.as_deref() == Some(key) {
            self.toolbar_pinned = None;
        }
        cx.notify();
    }

    fn toolbar_visible(&self, key: &str, cx: &App) -> bool {
        let row_trigger = (!self.app.read(cx).actions_on_right_click)
            .then_some(self.hovered_message.as_deref())
            .flatten();
        self.toolbar_suppressed.as_deref() != Some(key)
            && self
                .toolbar_pinned
                .as_deref()
                .or(self.toolbar_hovered.as_deref())
                .or(row_trigger)
                == Some(key)
    }

    pub(crate) fn context_menu_for(&self, key: &str) -> Option<OpenContextMenu> {
        self.context_menu.clone().filter(|open| open.key == key)
    }

    fn open_context_menu(
        &mut self,
        key: &str,
        position: Point<Pixels>,
        selection: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.close_context_menu(false, window, cx);
        self.context_serial += 1;
        self.context_menu = Some(OpenContextMenu::new(
            key,
            position,
            self.context_serial,
            selection,
            cx,
        ));
        cx.notify();
    }

    fn close_context_menu(
        &mut self,
        from_outside: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(open) = &self.context_menu else {
            return;
        };
        if from_outside && self.toolbar_pinned.as_deref() == Some(open.key.as_str()) {
            return;
        }
        open.give_keyboard_back(window, cx);
        self.context_menu = None;
        cx.notify();
    }

    fn copy_text(&self, message_id: &str, cx: &mut Context<Self>) {
        if is_blocked(cx.entity_id(), cx) {
            self.app.update(cx, |state, cx| {
                state.raise_notice(tr("message_menu.copy_blocked"), None, cx)
            });
            return;
        }
        let Some(conversation_id) = self.conversation_id() else {
            return;
        };
        let record = self
            .app
            .read(cx)
            .store
            .messages_by_id(&conversation_id, &[message_id.to_owned()])
            .ok()
            .and_then(|mut found| found.remove(message_id));
        if let Some(record) = record {
            let me = self.my_user_id(cx);
            let record = teams_core::without_blocked_content(&record, me.as_deref());
            let (text, html) = message_copy(&record);
            app_base::rich_clipboard::write(text, html, cx);
        }
    }

    fn refresh_card(
        &mut self,
        key: &str,
        card_index: usize,
        action: ExecuteAction,
        cx: &mut Context<Self>,
    ) {
        let Some(conversation_id) = self.conversation_id() else {
            return;
        };
        let scope = CardScope::message(&conversation_id, key, card_index);
        self.app.update(cx, |state, cx| {
            state.refresh_card_manually(scope, action, cx)
        });
    }

    pub(super) fn translate_message(&mut self, key: &str, cx: &mut Context<Self>) {
        let Some(conversation_id) = self.conversation_id() else {
            return;
        };
        self.app.update(cx, |state, cx| {
            state.translate_message(&conversation_id, key, cx)
        });
    }

    fn open_immersive_reader(&mut self, key: &str, cx: &mut Context<Self>) {
        let Some(conversation_id) = self.conversation_id() else {
            return;
        };
        self.app.update(cx, |state, cx| {
            state.open_immersive_reader(&conversation_id, key, cx)
        });
    }

    fn show_notice(&mut self, message: &str, cx: &mut Context<Self>) {
        self.app.update(cx, |state, cx| {
            state.raise_notice(message.to_owned(), None, cx)
        });
    }

    fn delegate_entries(&self, key: &str, cx: &App) -> (Vec<DelegateEntry>, Option<Action>) {
        let (Some(conversation_id), Some(runs)) =
            (self.conversation_id(), crate::agents::runs_handle(cx))
        else {
            return (Vec::new(), None);
        };
        if key.starts_with(PENDING_KEY_PREFIX) || key.starts_with(SCHEDULED_KEY_PREFIX) {
            return (Vec::new(), None);
        }
        // Agents read and write the home org's chats only.
        if self.app.read(cx).orgs.active_guest().is_some() {
            return (Vec::new(), None);
        }
        let settings = runs.read(cx).settings();
        let entries = settings
            .actions_with_agent()
            .map(|(action, agent)| {
                let request = StartRequest {
                    action_id: action.id.clone(),
                    conversation_id: conversation_id.clone(),
                    message_id: key.to_owned(),
                };
                DelegateEntry {
                    label: crate::agents::display_action_label(&action.label),
                    agent_name: agent.name.clone(),
                    action: Rc::new(move |_, cx| crate::agents::delegate(request.clone(), cx)),
                }
            })
            .collect();
        // Stays when no action can run, so the user can pick another agent.
        let manage_agents = (!settings.actions.is_empty()).then(|| {
            Rc::new(|_: &mut Window, cx: &mut App| crate::agents::open_settings(cx)) as Action
        });
        (entries, manage_agents)
    }

    fn refresh_agent_runs(&mut self, cx: &App) -> (bool, HashSet<String>) {
        let Some(conversation_id) = self.conversation_id() else {
            return (false, HashSet::new());
        };
        let Some(runs) = crate::agents::runs_handle(cx) else {
            return (false, HashSet::new());
        };
        let mut snapshot: HashMap<String, AgentRun> = HashMap::new();
        let runs = runs.read(cx);
        for run in runs.for_conversation(&conversation_id) {
            let mut run = run.clone();
            // The chip shows "Open session" only for a session id; hide it when the agent cannot open one.
            if run.session_folder_inbox().is_some()
                || !runs.settings().can_open_session(&run.agent_id)
            {
                run.session_id.clear();
            }
            snapshot.insert(run.message_id.clone(), run);
        }
        let layouts: HashMap<String, (usize, bool)> = snapshot
            .iter()
            .map(|(key, run)| (key.clone(), run.layout_key()))
            .collect();
        let layout_changed: HashSet<String> = layouts
            .iter()
            .filter(|(key, layout)| self.agent_layouts.get(*key) != Some(layout))
            .map(|(key, _)| key.clone())
            .chain(
                self.agent_layouts
                    .keys()
                    .filter(|key| !layouts.contains_key(*key))
                    .cloned(),
            )
            .collect();
        self.agent_layouts = layouts;
        let snapshot_changed = *self.agent_runs.borrow() != snapshot;
        *self.agent_runs.borrow_mut() = snapshot;
        (snapshot_changed, layout_changed)
    }

    fn sync_agent_chips(&mut self, cx: &mut Context<Self>) {
        let (snapshot_changed, changed) = self.refresh_agent_runs(cx);
        let any_running = self.agent_runs.borrow().values().any(AgentRun::is_running);
        self.remeasure_rows_of(&changed, cx);
        if snapshot_changed || any_running {
            cx.notify();
        }
    }

    fn remeasure_rows_of(&mut self, keys: &HashSet<String>, cx: &mut Context<Self>) {
        if keys.is_empty() {
            return;
        }
        let indices: Vec<usize> = self
            .rows
            .borrow()
            .iter()
            .enumerate()
            .filter(|(_, row)| row.messages().any(|message| keys.contains(&message.key)))
            .map(|(index, _)| index)
            .collect();
        self.scroller.update(cx, |scroller, cx| {
            for index in indices {
                scroller.remeasure_items(index..index + 1, cx);
            }
        });
    }

    fn message_menu(
        &self,
        message: &MessageRow,
        mine: HashSet<String>,
        refresh: Option<(usize, ExecuteAction)>,
        view: WeakEntity<Self>,
        cx: &App,
    ) -> MessageMenu {
        let (key, own) = (message.key.as_str(), message.own);
        let translate_label = match message.translation {
            Some(TranslationLine::Translated {
                showing_original: false,
                ..
            }) => tr("translation.see_original"),
            Some(TranslationLine::Translated { .. }) => tr("translation.see_translation"),
            _ => tr("translation.translate"),
        }
        .into();
        let action = |run: fn(&mut Self, &str, &mut Window, &mut Context<Self>)| -> Action {
            let (view, key) = (view.clone(), key.to_owned());
            Rc::new(move |window, cx| {
                view.update(cx, |this, cx| {
                    this.set_pinned(&key, false, cx);
                    run(this, &key, window, cx)
                })
                .ok();
            })
        };
        let react: PickHandler = {
            let (view, key) = (view.clone(), key.to_owned());
            Rc::new(move |glyph, _, cx| {
                view.update(cx, |this, cx| this.toggle_reaction(&key, glyph, cx))
                    .ok();
            })
        };
        let hover = {
            let (view, key) = (view.clone(), key.to_owned());
            Rc::new(move |hovered: bool, cx: &mut App| {
                view.update(cx, |this, cx| {
                    this.set_hover(HoverSlot::Toolbar, &key, hovered, cx)
                })
                .ok();
            })
        };
        let pin = {
            let (view, key) = (view.clone(), key.to_owned());
            Rc::new(move |open: bool, window: &mut Window, cx: &mut App| {
                view.update(cx, |this, cx| {
                    if !open {
                        this.close_keyed_picker(&key, window, cx);
                    }
                    this.set_pinned(&key, open, cx)
                })
                .ok();
            })
        };
        let refresh_card = refresh.map(|(card_index, refresh_action)| {
            let (view, key) = (view.clone(), key.to_owned());
            Rc::new(move |_: &mut Window, cx: &mut App| {
                view.update(cx, |this, cx| {
                    this.refresh_card(&key, card_index, refresh_action.clone(), cx)
                })
                .ok();
            }) as Action
        });
        let remind: RemindAction = {
            let (view, key) = (view.clone(), key.to_owned());
            Rc::new(move |remind_at, _, cx| {
                view.update(cx, |this, cx| {
                    this.set_pinned(&key, false, cx);
                    this.set_reminder(&key, remind_at, cx)
                })
                .ok();
            })
        };
        let chat_id = self.chat_id();
        let state = self.app.read(cx);
        let saved = self
            .conversation_id()
            .is_some_and(|conversation_id| state.is_saved(&conversation_id, key));
        let reminder_at = self
            .conversation_id()
            .and_then(|conversation_id| state.reminder(&conversation_id, key))
            .map(|reminder| reminder.remind_at);
        let quick = state.quick_reactions();
        let in_chat = chat_id.is_some();
        let pin_conversation_id = self.pin_conversation_id();
        let pinned = pin_conversation_id
            .as_deref()
            .is_some_and(|conversation_id| state.is_pinned(conversation_id, key));
        let has_threads = !self.in_pane && self.chat_has_threads(cx);
        // A reply that stands in the chat, because its message is not loaded, starts none.
        let starts_thread = has_threads
            && message.reply_root.is_none()
            && (state.mode.demo || key.parse::<u64>().is_ok());
        let pinnable = in_chat
            || pin_conversation_id.as_deref().is_some_and(|channel_id| {
                state
                    .message_record(channel_id, key)
                    .is_some_and(|record| record.reply_to_id.is_none())
            });
        let pop_out = (!in_chat && pinnable && self.pinned_thread.is_none())
            .then(|| action(|this, key, _, cx| this.pop_out_thread(key, cx)));
        let read_by = own
            .then(|| {
                self.app
                    .read(cx)
                    .message_read_by(self.chat_id()?.as_str(), key)
            })
            .flatten();
        let (delegate, manage_agents) = self.delegate_entries(key, cx);
        let post_followed = self.post_follow(key, cx);
        let readable = !message.hides_content();
        let app_actions = if readable {
            self.app_actions(key, view.clone(), cx)
        } else {
            Vec::new()
        };
        MessageMenu {
            app: self.app.clone(),
            key: key.to_owned(),
            react,
            reply: Some(action(|this, key, window, cx| {
                this.begin_reply(key, window, cx)
            })),
            open_thread: starts_thread.then(|| {
                action(|this, key, window, cx| this.open_thread(key.to_owned(), window, cx))
            }),
            forward: readable.then(|| action(|this, key, _, cx| this.forward_message(key, cx))),
            forward_multiple: (in_chat && readable)
                .then(|| action(|this, key, _, cx| this.start_forward_selection(key, cx))),
            copy_link: Some(action(|this, key, _, cx| this.copy_link(key, cx))),
            copy: action(|this, key, _, cx| this.copy_text(key, cx)),
            immersive_reader: (readable && state.reads_immersively(message))
                .then(|| action(|this, key, _, cx| this.open_immersive_reader(key, cx))),
            translate: readable.then(|| action(|this, key, _, cx| this.translate_message(key, cx))),
            translate_label,
            share_to_outlook: readable
                .then(|| action(|this, key, _, cx| this.share_to_outlook(key, cx))),
            save: Some(action(|this, key, _, cx| this.toggle_saved(key, cx))),
            saved,
            // A message still sending has no server id yet, so Teams cannot keep a reminder.
            remind: (state.mode.demo || key.parse::<u64>().is_ok()).then_some(remind),
            reminder_at,
            remove_reminder: reminder_at
                .is_some()
                .then(|| action(|this, key, _, cx| this.remove_reminder(key, cx))),
            toggle_pinned: pinnable
                .then(|| action(|this, key, window, cx| this.toggle_pinned(key, window, cx))),
            pinned,
            toggle_follow: post_followed
                .map(|_| action(|this, key, _, cx| this.toggle_post_follow(key, cx))),
            followed: post_followed.unwrap_or_default(),
            // A voice message has no text to edit.
            edit: (own && message.voice_notes.is_empty())
                .then(|| action(|this, key, window, cx| this.begin_edit(key, window, cx))),
            delete: own.then(|| {
                action(|this, key, window, cx| {
                    this.ask_to_delete(key, window, cx);
                })
            }),
            report: (!state.report_reasons(message, in_chat).is_empty())
                .then(|| action(|this, key, window, cx| this.report_message(key, window, cx))),
            mark_unread: (in_chat && !own)
                .then(|| action(|this, key, _, cx| this.mark_unread_from(key, cx))),
            refresh_card,
            read_by,
            pop_out,
            app_actions,
            delegate,
            manage_agents,
            pin,
            hover,
            picker: self.picker.clone(),
            picker_open: self
                .keyed_picker
                .as_ref()
                .is_some_and(|(open, _)| open == key),
            quick,
            mine,
            done: action(|this, key, _, cx| this.suppress_toolbar(key, cx)),
            offer: self.reaction_offer(),
        }
    }

    fn app_actions(&self, key: &str, view: WeakEntity<Self>, cx: &App) -> Vec<AppActionEntry> {
        let state = self.app.read(cx);
        let conversation = self.conversation_id();
        let apps = conversation.and_then(|id| state.message_apps.get(&id)?.as_ref());
        let sent = state.mode.demo || key.parse::<u64>().is_ok();
        (apps.into_iter().flatten().filter(|_| sent))
            .flat_map(|app| app.commands.iter().map(move |command| (app, command)))
            .map(|(app, command)| {
                let (view, key) = (view.clone(), key.to_owned());
                let (run_app, run_command) = (app.clone(), command.clone());
                AppActionEntry {
                    title: command.title.clone(),
                    app_name: app.name.clone(),
                    icon_url: app.icon_url.clone(),
                    start: Rc::new(move |_, cx| {
                        view.update(cx, |this, cx| {
                            this.set_pinned(&key, false, cx);
                            this.composer.update(cx, |composer, cx| {
                                composer.start_message_action(&run_app, &run_command, &key, cx)
                            });
                        })
                        .ok();
                    }),
                }
            })
            .collect()
    }

    /// Not while a notice or a chat request stands in place of the composer.
    fn takes_dropped_files(&self, cx: &App) -> bool {
        self.shared_active() || (self.write_lock(cx).is_none() && self.chat_request(cx).is_none())
    }

    fn render_drop_overlay(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let target = match self.current.as_ref().map(|current| &current.selection) {
            Some(Selection::Chat(_)) => DropTarget::Chat,
            Some(Selection::Channel(_)) if self.shared_active() => DropTarget::Library,
            Some(Selection::Channel(_)) => DropTarget::Channel,
            None => DropTarget::NewChat,
        };
        let title = self
            .current
            .as_ref()
            .map(|current| current.title.as_str())
            .unwrap_or_default();
        let (heading, detail) = drop_overlay_text(title, target, self.drag_file_count.max(1));
        let composer = self.composer.clone();
        let access_overview_active = self.access_overview_active(cx);
        let refused = !self.takes_dropped_files(cx);
        div()
            .id("drop-overlay")
            .absolute()
            .top_0()
            .left_0()
            .size_full()
            .opacity(0.)
            .bg(theme::drop_background())
            .drag_over::<ExternalPaths>(move |style, _, _, cx| {
                if refused || access_overview_active || composer.read(cx).is_editing() {
                    style
                } else {
                    style.opacity(1.)
                }
            })
            .on_drag_move(
                cx.listener(|this, event: &DragMoveEvent<ExternalPaths>, _, cx| {
                    let count = event.drag(cx).paths().len();
                    if this.drag_file_count != count {
                        this.drag_file_count = count;
                        cx.notify();
                    }
                }),
            )
            .on_drop(cx.listener(|this, dropped: &ExternalPaths, window, cx| {
                let paths = dropped.paths().to_vec();
                if this.shared_active() {
                    this.upload_paths(paths, window, cx);
                    return;
                }
                if !this.takes_dropped_files(cx) {
                    return;
                }
                this.composer
                    .update(cx, |composer, cx| composer.add_paths(paths, window, cx));
            }))
            .child(
                div()
                    .absolute()
                    .inset(px(12.))
                    .rounded(px(12.))
                    .border_2()
                    .border_color(theme::accent())
                    .flex()
                    .items_center()
                    .justify_center()
                    .child(
                        v_flex()
                            .items_center()
                            .gap(px(6.))
                            .px(px(24.))
                            .py(px(16.))
                            .rounded(px(12.))
                            .bg(black().opacity(0.55))
                            .child(symbol("upload", 28., theme::accent_text()))
                            .child(
                                div()
                                    .text_size(px(15.))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(theme::text_strong())
                                    .child(heading),
                            )
                            .child(
                                div()
                                    .text_size(theme::text_small())
                                    .text_color(theme::text_muted())
                                    .child(detail),
                            ),
                    ),
            )
    }

    fn render_draft_error(&self, cx: &mut Context<Self>) -> Option<Div> {
        let message = self.draft_error.clone()?;
        let failed_key = self
            .pending
            .iter()
            .find(|row| matches!(row.delivery, Delivery::Failed(_)))
            .map(|row| row.key.clone())?;
        Some(
            h_flex()
                .w_full()
                .flex_none()
                .px(px(20.))
                .py(px(4.))
                .gap(px(8.))
                .items_center()
                .text_size(theme::text_small())
                .text_color(theme::red_soft())
                .child(
                    read_text("new-chat-problem", message.clone())
                        .when(self.is_news(&message), |text| text.aria_live_polite()),
                )
                .child(
                    Button::new("retry-new-chat")
                        .ghost()
                        .compact()
                        .label(tr("common.retry"))
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.retry(&failed_key, window, cx)
                        })),
                ),
        )
    }
}

const GROUP_KIND: &str = "group";
const HEADER_DIVIDER_HEIGHT: f32 = 20.;

impl ConversationView {
    fn render_notice(&self, cx: &mut Context<Self>) -> Option<Div> {
        let notice = self.notice.as_ref()?;
        let copy = error_details(notice)
            .map(|details| CopyButton::new(format!("copy-notice-{}", cx.entity_id()), details));
        let news = copy.as_ref().and_then(CopyButton::news);
        let sync_failed = self
            .current
            .as_ref()
            .is_some_and(|current| current.sync.failed);
        Some(
            h_flex()
                .px(px(20.))
                .py_1()
                .gap(px(8.))
                .items_center()
                .text_xs()
                .bg(theme::amber().opacity(0.15))
                .text_color(theme::amber())
                .child(
                    div()
                        .id("conversation-news")
                        .text_reading(notice.clone())
                        .when(self.is_news(notice), |text| text.aria_live_polite())
                        .flex_1()
                        .min_w_0()
                        .child(SelectableText::new("conversation-notice", notice.clone())),
                )
                .children(copy.map(|copy| {
                    Button::new("copy-notice")
                        .ghost()
                        .compact()
                        .label(copy.label(tr("common.copy")))
                        .accessibility_label(tr("common.copy"))
                        .on_click(move |_, _, cx| {
                            copy.copy(cx);
                        })
                }))
                .children(news)
                .when(sync_failed, |bar| {
                    bar.child(
                        Button::new("retry-fetch")
                            .ghost()
                            .compact()
                            .label(tr("common.retry"))
                            .on_click(cx.listener(|this, _, _, cx| this.retry_fetch(cx))),
                    )
                }),
        )
    }
}

impl Render for ConversationView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let background = theme::surface();
        let mut root = v_flex()
            .when(!self.pinned, |root| {
                root.debug_selector(|| "shell/islands/main".into())
            })
            .flex_1()
            .w_full()
            .min_w_0()
            .h_full()
            .when(!self.in_pane, |root| root.rounded(px(10.)))
            .bg(background)
            .overflow_hidden()
            .track_focus(&self.focus_handle)
            .on_key_down(cx.listener(Self::on_message_key))
            .on_action(cx.listener(|this, _: &Copy, window, cx| {
                let selected = TextSelection::has_selection(window, cx);
                if selected && is_blocked(cx.entity_id(), cx) {
                    this.show_notice(&tr("message_menu.copy_blocked"), cx);
                } else {
                    cx.propagate();
                }
            }))
            .on_action(cx.listener(|this, _: &ScrollMessagesPageUp, window, cx| {
                this.on_scroll_key(MessageScroll::PageUp, window, cx)
            }))
            .on_action(cx.listener(|this, _: &ScrollMessagesPageDown, window, cx| {
                this.on_scroll_key(MessageScroll::PageDown, window, cx)
            }))
            .on_action(cx.listener(|this, _: &ScrollMessagesToTop, window, cx| {
                this.on_scroll_key(MessageScroll::Top, window, cx)
            }))
            .on_action(cx.listener(|this, _: &ScrollMessagesToBottom, window, cx| {
                this.on_scroll_key(MessageScroll::Bottom, window, cx)
            }));
        if self.recap_only {
            self.start_reading_aloud(window, cx);
            self.hide_transcript(cx);
            return root
                .child(self.render_recap_title(cx))
                .children(self.render_notice(cx))
                .child(
                    div()
                        .flex_1()
                        .min_h_0()
                        .child(self.render_recap(window, cx)),
                )
                .children(self.new_messages.elements())
                .into_any_element();
        }
        self.follow_chat_call(cx);
        let drafting = self.draft_active;
        if self.current.is_none() && !drafting {
            self.hide_transcript(cx);
            clear_typing_place(&self.typing_measure, &self.typing_pulse, window);
            return root
                .items_center()
                .justify_center()
                .text_color(theme::text_muted())
                .child(tr("conversation.select_chat"))
                .into_any_element();
        }
        let in_feed = self.in_feed();
        let newest_on_top = self.feed_newest_first(cx);
        let detached = self.is_detached();
        let rows_seen = self.feed_rows_seen.replace(usize::MAX);
        if newest_on_top && rows_seen != usize::MAX {
            self.feed_at_top = rows_seen == 0;
        }
        let forward_selection = self.active_forward_selection(cx);
        let floating_free_writing = (!in_feed
            && !self.recap_active()
            && !self.shared_active()
            && forward_selection.is_none())
        .then(|| self.render_floating_free_writing_bar(cx))
        .flatten();
        let floating_bar_space = if floating_free_writing.is_some() {
            proposal_card::SLIM_BAR_HEIGHT + proposal_card::CARD_MARGIN_BOTTOM
        } else {
            0.
        };
        let free_writing_floats = floating_free_writing.is_some();
        let typing_line = self.render_typing_line(cx);
        if typing_line.is_none()
            && clear_typing_place(&self.typing_measure, &self.typing_pulse, window)
        {
            self.appear_tracker
                .take_over_room(TYPING_ROOM - COMPOSER_TOP_GAP, Instant::now());
        }
        self.start_reading_aloud(window, cx);
        self.forget_texts_that_left();
        let keys = self.message_marks(window, cx);
        let rows = self.rows.clone();
        let rows_seen = self.feed_rows_seen.clone();
        let env = RenderEnv {
            view: cx.weak_entity(),
            app: self.app.clone(),
            highlight: self.highlight.clone(),
            drafting,
            reply_editor: self
                .reply_root()
                .cloned()
                .zip(self.reply_composer().cloned()),
            timeline: self.timeline_bounds.clone(),
            post_message_bounds: self.post_message_bounds.clone(),
            post_folds: self.post_folds.clone(),
            agent_runs: self.agent_runs.clone(),
            reaction_proposals: self.reaction_proposals.clone(),
            forward_selection: forward_selection.clone(),
            right_press: self.right_press.clone(),
            keys,
            appearing: self.appear_tracker.entering(Instant::now()),
        };
        let pin_banner = self
            .render_pin_banner(cx)
            .filter(|_| !drafting && !self.shared_active() && !self.recap_active());
        let timeline_top_inset = pin_banner_inset(pin_banner.is_some());
        let comfy = self.app.read(cx).account_chat_settings().message_density
            != teams_core::MessageDensity::Compact;
        // The main window opens the place of a quote itself, with its history.
        let quote_jump = self.pinned.then(|| {
            let view = cx.weak_entity();
            Rc::new(move |message_id: String, cx: &mut App| {
                view.update(cx, |this, cx| this.jump_to_quoted(&message_id, cx))
                    .ok();
            }) as QuoteJump
        });
        let room_below = floating_bar_space
            + if typing_line.is_some() {
                TYPING_ROOM
            } else if in_feed {
                0.
            } else {
                COMPOSER_TOP_GAP
            };
        let look = transcript::TranscriptLook {
            scroller: self.scroller.entity_id(),
            room_below,
            top_inset: timeline_top_inset,
            comfy,
            drafting,
            detached,
            newest_on_top,
            playing: crate::inline_video::is_playing(cx),
            today: chrono::Local::now().date_naive(),
        };
        let scroller = MessageScroller::new(
            "messages",
            self.scroller.clone(),
            move |index, window, cx| {
                with_quote_jump(quote_jump.clone(), || {
                    rows_seen.set(rows_seen.get().min(index));
                    let rows = rows.borrow();
                    let row = match rows.get(index) {
                        Some(Row::Message(message)) => {
                            let mut actions = env.message_actions(message, window, cx);
                            actions.under_author = message.replied_in.as_deref().map(|replied| {
                                let open = env
                                    .open_thread_at(replied.root_id.clone(), message.key.clone());
                                with_key_stops(actions.keys.is_inside(), || {
                                    replied_in(replied, Some(open)).into_any_element()
                                })
                            });
                            if !message.series.has_prev
                                && message.call.is_none()
                                && actions.bot.is_none()
                            {
                                env.request_author_presence(message, cx);
                            }
                            let compact = actions.compact;
                            let inside = actions.keys.inside.clone();
                            let row = render_message_row(message, index, actions, &env.app, cx);
                            match &message.thread {
                                Some(thread) => with_thread_footer(
                                    row,
                                    message,
                                    inside,
                                    thread,
                                    env.open_thread_of(message),
                                    compact,
                                    &env.app.read(cx).directory,
                                ),
                                None => row,
                            }
                        }
                        Some(Row::Post(post)) => {
                            let actions = env.post_actions(post, window, cx);
                            match &post.summary {
                                Some(summary) => {
                                    render_thread_post(post, summary, index, actions, &env.app, cx)
                                }
                                None => {
                                    let state = env.app.read(cx);
                                    render_post(post, index, actions, &state.directory, cx)
                                }
                            }
                        }
                        Some(Row::Skeleton(skeleton)) => {
                            render_skeleton_row(skeleton, index, !comfy)
                        }
                        Some(Row::LoadOlder) => {
                            let view = env.view.clone();
                            cx.defer(move |cx| {
                                view.update(cx, |this, cx| this.request_older(cx)).ok();
                            });
                            h_flex()
                                .w_full()
                                .py_2()
                                .gap(px(6.))
                                .justify_center()
                                .text_size(theme::text_small())
                                .text_color(theme::text_muted())
                                .child(icon(IconName::Loader, 12., theme::text_muted()))
                                .child(tr("conversation.loading_older"))
                                .into_any_element()
                        }
                        Some(Row::LoadNewer) => {
                            let view = env.view.clone();
                            cx.defer(move |cx| {
                                view.update(cx, |this, cx| {
                                    this.request_window_page(WindowDirection::Forward, cx)
                                })
                                .ok();
                            });
                            h_flex()
                                .w_full()
                                .py_2()
                                .gap(px(6.))
                                .justify_center()
                                .text_size(theme::text_small())
                                .text_color(theme::text_muted())
                                .child(icon(IconName::Loader, 12., theme::text_muted()))
                                .child(tr("conversation.loading_newer"))
                                .into_any_element()
                        }
                        Some(Row::Start(start)) => {
                            let state = env.app.read(cx);
                            v_flex()
                                .w_full()
                                .items_center()
                                .gap(px(8.))
                                .pt(px(32.))
                                .pb(px(16.))
                                .child(match (&start.group_avatar, start.user_id.as_deref()) {
                                    (Some(avatar), _) => {
                                        spec_avatar(&state.directory, avatar, 56., theme::surface())
                                    }
                                    (None, Some(user_id)) if is_bot_id(user_id) => bot_tile(
                                        &state.directory,
                                        &Face {
                                            user_id: Some(user_id.to_owned()),
                                            name: start.title.clone(),
                                        },
                                        56.,
                                    ),
                                    (None, user_id) => person_avatar(
                                        &state.directory,
                                        user_id,
                                        &start.avatar_name,
                                        56.,
                                    ),
                                })
                                .child(
                                    div()
                                        .text_size(theme::text_heading())
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(theme::text())
                                        .child(start.title.clone()),
                                )
                                .child(
                                    div()
                                        .text_size(theme::text_small())
                                        .text_color(theme::text_muted())
                                        .child(tr("conversation.beginning")),
                                )
                                .into_any_element()
                        }
                        None => div().into_any_element(),
                    };
                    runway(row, comfy)
                })
            },
        )
        .with_row_style(StyleRefinement::default().px(px(0.)).pb(px(0.)))
        .wheel_mask(false)
        .list_label(tr("search_page.messages"))
        .keyboard_focus(&self.message_focus(cx), &self.focus_handle)
        // A short thread or Threads channel rests against the composer, like a chat.
        .bottom_aligned(self.posts_rest_at_bottom(in_feed, cx))
        .jump_button(!newest_on_top)
        .force_jump_button(detached)
        .with_jump_button_label(jump::jump_to_newest_label())
        .with_jump_button_renderer(|button| {
            button
                .label(jump::jump_to_newest_label())
                .tooltip(jump::jump_to_newest_tooltip())
                .border_0()
                .bg(theme::accent())
                .text_color(theme::on_accent())
        })
        .when(detached, |scroller| {
            let view = cx.weak_entity();
            scroller.on_jump(move |_, cx| {
                view.update(cx, |this, cx| this.leave_detached(cx)).ok();
            })
        })
        .with_list_style(StyleRefinement::default().pb(px(room_below)))
        .with_top_inset(timeline_top_inset);

        root = match self.current.as_ref().filter(|_| !drafting) {
            // The meeting panel has its own header and stays on the meeting's post.
            Some(_) if self.in_pane => root
                .child(self.render_pane_header(cx))
                .child(edge_divider(thread_pane::PANE_HEADER_DIVIDER)),
            Some(_) if self.pinned_thread.is_some() => root,
            Some(current) => {
                self.note_header(window, cx);
                let tab_bar = self
                    .render_tab_bar(window, cx)
                    .or_else(|| self.render_chat_tab_bar(window, cx));
                let (inline_tabs, tabs_row) = match tab_bar {
                    Some(tabs) if self.tabs_below_title(window, cx) => (None, Some(tabs)),
                    tabs => (tabs, None),
                };
                root.child(self.render_header(current, inline_tabs, window, cx))
                    .children(tabs_row.map(|tabs| {
                        h_flex()
                            .w_full()
                            .h(px(TABS_ROW_HEIGHT))
                            .flex_none()
                            .px(px(HEADER_PADDING))
                            .child(tabs)
                    }))
                    .child(edge_divider(HEADER_DIVIDER))
            }
            None => root
                .when(self.popped_out && cfg!(target_os = "linux"), |root| {
                    root.child(Self::title_strip(tr("sidebar.new_chat")))
                })
                .child(self.draft.clone()),
        };
        root = root.children(self.not_sent_bar(cx));
        root = root.children(self.render_notice(cx));
        let recap_active = self.recap_active();
        let storyline_active = self.storyline_active();
        let board_active = self.board_active();
        // Rows still building or a fetch in flight: placeholders follow, not the empty state.
        let loading = self
            .current
            .as_ref()
            .is_some_and(|current| current.opening || current.sync.messages);
        let empty_channel = in_feed && self.rows.borrow().is_empty() && !loading;
        self.sync_chat_subject(cx);
        let new_post = self.render_new_post(window, cx);
        let (top_new_post, bottom_new_post) = if newest_on_top {
            (new_post, None)
        } else {
            (None, new_post)
        };
        self.watch_feed_scroll(cx);
        let feed_scrolled = top_new_post.is_some() && self.scroller.read(cx).is_scrolled_from_top();
        let request = self.chat_request(cx);
        let request_page = request
            .as_ref()
            .filter(|request| self.shows_request_page(request))
            .map(|request| self.render_request_page(request, cx));
        let hides_request = request_page.is_some();
        let alternate = if request_page.is_some() {
            request_page
        } else if drafting && self.current.is_none() && self.rows.borrow().is_empty() {
            let draft = self.draft.read(cx);
            let group_name = draft.group_name(cx);
            Some(draft.render_empty(&self.app.read(cx).directory, &group_name))
        } else if self.shared_active() {
            Some(self.render_shared(window, cx))
        } else if self.recap_active() {
            Some(self.render_recap(window, cx))
        } else if storyline_active {
            Some(self.render_storyline(window, cx))
        } else if board_active {
            Some(self.render_board(window, cx))
        } else if let Some(start) = self.notes_space() {
            Some(notes_space::render_notes_space(
                &self.app.read(cx).directory,
                &start,
            ))
        } else if empty_channel {
            Some(
                div()
                    .size_full()
                    .flex()
                    .items_center()
                    .justify_center()
                    .text_size(theme::text_label())
                    .text_color(theme::text_muted())
                    .child(tr("conversation.no_posts"))
                    .into_any_element(),
            )
        } else {
            None
        };
        let body = if let Some(body) = alternate {
            self.hide_transcript(cx);
            body
        } else {
            self.mark_activity_after_paint(cx);
            self.place_transcript(scroller, look, cx)
        };
        let channel_details = self.render_channel_details(window, cx);
        let thread_pane = self.render_thread_pane(window, cx);
        let copilot_island = self.render_copilot(cx);
        let find_panel = self.find_panel.clone().filter(|_| !drafting);
        let find_overlays =
            self.header_width(window, cx) < FIND_PANEL_WIDTH + FIND_MIN_TIMELINE_WIDTH;
        let timeline = self.right_press.clear_on_any_press(div());
        let content = v_flex()
            .relative()
            .flex_1()
            .min_w_0()
            .min_h_0()
            .children(top_new_post.map(|post| runway(post, comfy)))
            .child(
                timeline
                    .debug_selector(|| TIMELINE_TAG.into())
                    .relative()
                    .flex_1()
                    .min_h_0()
                    .child(record_bounds(&self.timeline_bounds, timeline_top_inset))
                    .on_scroll_wheel(cx.listener(|this, _, _, cx| {
                        this.close_reaction_details(cx);
                        this.resume_older(cx);
                    }))
                    .child(body)
                    .children(floating_free_writing.map(|bar| {
                        div()
                            .absolute()
                            .left_0()
                            .right_0()
                            .bottom_0()
                            .child(runway(bar, comfy))
                    }))
                    .children(typing_line.map(|line| {
                        under_last_row(
                            runway(line, comfy).into_any_element(),
                            self.timeline_bounds.clone(),
                            self.scroller.clone(),
                            self.typing_offset.clone(),
                        )
                    }))
                    .when(feed_scrolled, |timeline| {
                        timeline.child(
                            edge_divider(FEED_EDGE_TAG)
                                .absolute()
                                .top_0()
                                .left_0()
                                .right_0(),
                        )
                    })
                    .children(pin_banner.map(|banner| pin_banner_overlay(runway(banner, comfy)))),
            )
            .children(
                self.render_draft_error(cx)
                    .map(|error| runway(error, comfy)),
            )
            .children(bottom_new_post.map(|post| runway(post, comfy)))
            .when(
                !in_feed && !recap_active && !self.shared_active() && !self.web_tab_active(),
                |column| match (&request, &forward_selection) {
                    _ if hides_request => column,
                    (Some(request), _) => {
                        column.child(runway(self.render_request_bar(request, cx), comfy))
                    }
                    (None, Some(snapshot)) => {
                        column.child(runway(self.render_forward_footer(snapshot, cx), comfy))
                    }
                    (None, None) => column.child(runway(
                        v_flex()
                            .w_full()
                            // The channel beside it shows them, and the pane has no say over them.
                            .children(
                                (!self.in_pane)
                                    .then(|| self.render_absence_notice(cx))
                                    .flatten(),
                            )
                            .children(
                                self.conversation_id()
                                    .filter(|_| !self.in_pane && !self.draft_active)
                                    .map(|id| {
                                        super::change_card::change_cards(
                                            &self.store(cx),
                                            &id,
                                            (
                                                super::proposal_card::CARD_MARGIN_X,
                                                super::proposal_card::CARD_MARGIN_BOTTOM,
                                            ),
                                            cx,
                                        )
                                    })
                                    .unwrap_or_default(),
                            )
                            .children(
                                (!self.in_pane)
                                    .then(|| {
                                        self.render_proposal_card(free_writing_floats, window, cx)
                                    })
                                    .flatten(),
                            )
                            .children(self.render_pane_send_to(cx))
                            .children(self.render_suggested_replies(cx))
                            .child(self.composer_or_lock(cx)),
                        comfy,
                    )),
                },
            )
            .child(self.render_drop_overlay(cx))
            .children(self.new_messages.elements());
        let root = root
            .child(
                h_flex()
                    .relative()
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .items_stretch()
                    .on_drag_move(cx.listener(
                        |this, event: &DragMoveEvent<thread_pane::PaneResize>, window, cx| {
                            this.drag_thread_pane(event, window, cx)
                        },
                    ))
                    // The drag ends wherever the button comes up, also over a child that stops it.
                    .capture_any_mouse_up(cx.listener(|this, event: &MouseUpEvent, _, cx| {
                        if event.button == MouseButton::Left {
                            this.end_pane_drag(cx);
                        }
                    }))
                    .on_mouse_up_out(
                        MouseButton::Left,
                        cx.listener(|this, _, _, cx| this.end_pane_drag(cx)),
                    )
                    .child(content)
                    .children(channel_details)
                    .children(thread_pane)
                    .children(find_panel.map(|panel| {
                        div()
                            .h_full()
                            .w(px(FIND_PANEL_WIDTH))
                            .min_w_0()
                            .flex_shrink(1.)
                            .when(find_overlays, laid_over_the_chat)
                            .child(panel)
                    })),
            )
            .capture_action(cx.listener(|this, _: &Escape, window, cx| {
                if this.access_overview_active(cx) {
                    if this.escape_access_panel(window, cx) {
                        cx.stop_propagation();
                    }
                } else if this.escape_selected_archive(window, cx) {
                    cx.stop_propagation();
                } else if this.reaction_details.is_some() {
                    this.close_reaction_details(cx);
                    cx.stop_propagation();
                } else if this.close_shared_search_on_escape(window, cx) {
                    cx.stop_propagation();
                }
            }))
            .on_action(cx.listener(|this, _: &Escape, window, cx| {
                // A marked filter can finish its IME cancellation and bubble
                // Escape. Do not let it cancel an unrelated library edit.
                if this.shared_search_has_focus(window, cx) {
                    cx.stop_propagation();
                } else if this.draft_active {
                    if this.draft.read(cx).has_focus(window, cx) {
                        this.draft.update(cx, |draft, cx| draft.escape(cx));
                    }
                } else if this.cancel_forward_selection(cx) {
                } else if !this.on_escape(window, cx) && !this.drop_reply_on_escape(window, cx) {
                    cx.propagate();
                }
            }));
        let root = root.child(crate::inline_video::sentinel());
        let body = match copilot_island {
            Some(island) => h_flex()
                .size_full()
                .min_w_0()
                .gap(px(ISLAND_GAP))
                .child(root)
                .child(island)
                .into_any_element(),
            None => root.into_any_element(),
        };
        // The slot canvas measures against this box, which fills the view. The
        // pulsing dots are painted by a sibling of the view, not inside it.
        div()
            .relative()
            .size_full()
            .child(typing_view_origin(&self.typing_measure))
            .child(body)
            .into_any_element()
    }
}

/// Hosts a conversation beside its typing pulse. The pulse is a sibling view:
/// its animation notifies itself, not the conversation, so a cached transcript
/// stays on screen while only the dots repaint.
pub fn hosted_conversation(conversation: Entity<ConversationView>, cx: &App) -> impl IntoElement {
    let pulse = conversation.read(cx).typing_pulse.clone();
    div()
        .relative()
        .flex_1()
        .min_w_0()
        .h_full()
        .child(conversation.cached(StyleRefinement::default().flex_1().min_w_0().h_full()))
        .child(pulse)
}

/// Places the typing bubble after the rows were laid out, so it moves in the same frame as they do.
fn under_last_row(
    mut line: AnyElement,
    timeline: Rc<Cell<Option<Bounds<Pixels>>>>,
    scroller: Entity<MessageScrollerState>,
    offset: Rc<Cell<f32>>,
) -> impl IntoElement {
    canvas(
        move |bounds, window, cx| {
            let last_row = {
                let scroller = scroller.read(cx);
                let last = scroller.item_count().checked_sub(1);
                last.and_then(|index| scroller.item_bounds(index))
            };
            offset.set(typing_bottom_offset(timeline.get(), last_row, offset.get()));
            let space = size(
                AvailableSpace::Definite(bounds.size.width),
                AvailableSpace::MinContent,
            );
            let height = line.layout_as_root(space, window, cx).height;
            let top = bounds.bottom() - px(offset.get()) - height;
            line.prepaint_at(point(bounds.left(), top), window, cx);
            line
        },
        |_, mut line, window, cx| line.paint(window, cx),
    )
    .absolute()
    .inset_0()
}

/// Right under the last row like one more message; once that row scrolls below the view it sticks above the composer.
/// A row added or replaced since the last frame has no bounds yet, so the bubble keeps its previous place.
fn typing_bottom_offset(
    timeline: Option<Bounds<Pixels>>,
    last_row: Option<Bounds<Pixels>>,
    previous: f32,
) -> f32 {
    let (Some(timeline), Some(last_row)) = (timeline, last_row) else {
        return previous;
    };
    let under_last_row =
        f32::from(timeline.bottom() - last_row.bottom()) - TYPING_TOP_GAP - TYPING_BUBBLE_HEIGHT;
    under_last_row.max(TYPING_BOTTOM_GAP)
}

#[derive(Clone, Copy)]
struct TypingSlot {
    x: f32,
    y: f32,
    w: f32,
    h: f32,
}

#[derive(Default)]
struct TypingMeasure {
    /// Window origin of the conversation view, sampled while it actually renders.
    origin: Cell<Option<Point<Pixels>>>,
    /// Dot-slot rectangle relative to that origin. `None` hides the pulse.
    place: Cell<Option<TypingSlot>>,
}

/// The three dots. Kept outside [`ConversationView`] so the repeating animation
/// dirties this view and the shell, not the transcript.
struct TypingPulse {
    measure: Rc<TypingMeasure>,
    composer: Entity<Composer>,
    _composer_change: Subscription,
}

impl TypingPulse {
    fn new(measure: Rc<TypingMeasure>, composer: Entity<Composer>, cx: &mut Context<Self>) -> Self {
        TypingPulse {
            measure,
            _composer_change: cx.observe(&composer, |_, _, cx| cx.notify()),
            composer,
        }
    }
}

impl Render for TypingPulse {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        // The dots are painted last, so they would lie on top of a list above the message box.
        let covered = self.composer.read(cx).shows_list();
        // The conversation is laid out before this view, so the place read here is the one of
        // the same frame.
        let measure = self.measure.clone();
        canvas(
            move |_, window, cx| {
                let place = measure.place.get().filter(|_| !covered);
                let (origin, slot) = measure.origin.get().zip(place)?;
                let mut dots = typing_dots().into_any_element();
                dots.prepaint_as_root(
                    origin + point(px(slot.x), px(slot.y)),
                    size(px(slot.w), px(slot.h)).into(),
                    window,
                    cx,
                );
                Some(dots)
            },
            |_, dots, window, cx| {
                if let Some(mut dots) = dots {
                    dots.paint(window, cx);
                }
            },
        )
        .absolute()
        .size_0()
    }
}

fn typing_view_origin(measure: &Rc<TypingMeasure>) -> impl IntoElement {
    let measure = measure.clone();
    canvas(
        move |bounds, _, _| measure.origin.set(Some(bounds.origin)),
        |_, _, _, _| {},
    )
    .absolute()
    .top_0()
    .left_0()
    .right_0()
    .bottom_0()
}

fn typing_dot_span() -> (f32, f32) {
    let gaps = TYPING_DOT_COUNT.saturating_sub(1) as f32 * TYPING_DOT_GAP;
    (
        TYPING_DOT_COUNT as f32 * TYPING_DOT_SIZE + gaps,
        TYPING_DOT_SIZE,
    )
}

fn slot_changed(prev: Option<TypingSlot>, next: TypingSlot) -> bool {
    let Some(prev) = prev else {
        return true;
    };
    (prev.x - next.x).abs() > 0.5
        || (prev.y - next.y).abs() > 0.5
        || (prev.w - next.w).abs() > 0.5
        || (prev.h - next.h).abs() > 0.5
}

/// Drops the dots. The pulse is a sibling, so clearing the slot during this
/// render does not repaint it unless something notifies that view.
/// Says whether there were any.
fn clear_typing_place(
    measure: &TypingMeasure,
    pulse: &Entity<TypingPulse>,
    window: &mut Window,
) -> bool {
    if measure.place.take().is_none() {
        return false;
    }
    let pulse = pulse.clone();
    window.on_next_frame(move |_, cx| {
        pulse.update(cx, |_, cx| cx.notify());
    });
    true
}

/// Invisible stand-in for the dots. Records where they sit so [`TypingPulse`]
/// can paint them without the conversation rendering again.
fn typing_dot_slot(measure: &Rc<TypingMeasure>, pulse: Entity<TypingPulse>) -> impl IntoElement {
    let (width, height) = typing_dot_span();
    let measure = measure.clone();
    div()
        .relative()
        .w(px(width))
        .h(px(height))
        .flex_none()
        .child(
            canvas(
                move |bounds, window, _| {
                    let Some(origin) = measure.origin.get() else {
                        return;
                    };
                    let next = TypingSlot {
                        x: f32::from(bounds.origin.x - origin.x),
                        y: f32::from(bounds.origin.y - origin.y),
                        w: f32::from(bounds.size.width),
                        h: f32::from(bounds.size.height),
                    };
                    let prev = measure.place.replace(Some(next));
                    if slot_changed(prev, next) {
                        let pulse = pulse.clone();
                        window.on_next_frame(move |_, cx| {
                            pulse.update(cx, |_, cx| cx.notify());
                        });
                    }
                },
                |_, _, _, _| {},
            )
            .absolute()
            .top_0()
            .left_0()
            .size_full(),
        )
}

fn typing_dots() -> impl IntoElement {
    h_flex()
        .gap(px(TYPING_DOT_GAP))
        .flex_none()
        .children((0..TYPING_DOT_COUNT).map(|index| {
            let phase_offset = index as f32 / TYPING_DOT_COUNT as f32;
            div()
                .size(px(TYPING_DOT_SIZE))
                .rounded_full()
                .bg(theme::text_muted())
                .with_animation(
                    ElementId::NamedInteger("typing-dot".into(), index as u64),
                    Animation::new(TYPING_PULSE_PERIOD)
                        .repeat()
                        .with_max_fps(TYPING_DOT_FPS),
                    move |dot, delta| {
                        let wave = 1. - ((delta - phase_offset).rem_euclid(1.) * 2. - 1.).abs();
                        dot.opacity(0.3 + 0.7 * wave)
                    },
                )
        }))
}

fn record_width(width: &Rc<Cell<f32>>) -> impl IntoElement {
    let width = width.clone();
    canvas(
        move |bounds, window, _| {
            let measured = f32::from(bounds.size.width);
            if (measured - width.replace(measured)).abs() > 0.5 {
                window.request_animation_frame();
            }
        },
        |_, _, _, _| {},
    )
    .absolute()
    .top_0()
    .left_0()
    .size_full()
}

fn progress_bar() -> impl IntoElement {
    div()
        .absolute()
        .left_0()
        .right_0()
        .bottom(px(-1.))
        .h(px(2.))
        .overflow_hidden()
        .bg(theme::border())
        .child(
            div()
                .absolute()
                .top_0()
                .h_full()
                .w(relative(PROGRESS_BAR_WIDTH))
                .bg(theme::own_read())
                .with_animation(
                    "sync-progress",
                    Animation::new(PROGRESS_BAR_PERIOD)
                        .repeat()
                        .with_max_fps(PROGRESS_BAR_FPS),
                    |bar, delta| {
                        let travel = 1. + PROGRESS_BAR_WIDTH;
                        // The 0.3 phase keeps the bar on screen in the static reduce-motion frame (delta 0).
                        bar.left(relative(
                            (delta + 0.3).fract() * travel - PROGRESS_BAR_WIDTH,
                        ))
                    },
                ),
        )
}

fn add_people_button(app: &Entity<AppState>, chat_id: &str) -> AnyElement {
    let (app, chat_id) = (app.clone(), chat_id.to_owned());
    Button::new("chat-add-people")
        .ghost()
        .compact()
        .icon(IconName::UserPlus)
        .tooltip(tr("members.add_people"))
        .on_click(move |_, window, cx| open_add_people(&app, &chat_id, true, window, cx))
        .into_any_element()
}

/// A side pane with no room beside the chat. No click goes through it to the chat below.
fn laid_over_the_chat<E: Styled + InteractiveElement>(pane: E) -> E {
    pane.absolute()
        .top_0()
        .right_0()
        .bottom_0()
        .max_w_full()
        .occlude()
}

fn runway(content: impl IntoElement, comfy: bool) -> AnyElement {
    if comfy {
        h_flex()
            .w_full()
            .justify_center()
            .child(div().w_full().max_w(px(COMFY_RUNWAY_WIDTH)).child(content))
            .into_any_element()
    } else {
        content.into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use super::{
        DropTarget, HOVER_LEAVE_GRACE, HoverSlot, ViewMode, drop_overlay_text, typing_bottom_offset,
    };

    use gpui_kit::test::TestWindowExt as _;
    use gpui_kit::{AppContext as _, Modifiers, Point, TestAppContext, WindowOptions, px};
    use store::Store;
    use teams_core::{FileCard, FileKind};

    use super::{CallChat, ConversationView};
    use crate::app_state::{AppEvent, AppState, Mode, Selection};
    use crate::channel_files::DownloadSource;
    use crate::image_view_gallery::MediaViewerRequest;
    use crate::rows::{Delivery, Row};

    #[test]
    fn chat_overlay_names_the_chat_and_the_onedrive() {
        assert_eq!(
            drop_overlay_text("Mara Lin", DropTarget::Chat, 3),
            (
                "Drop to attach to Mara Lin".to_owned(),
                "3 files. Images go into the message, other files to your OneDrive.".to_owned()
            )
        );
    }

    #[test]
    fn channel_overlay_points_to_the_channel_files() {
        let (_, detail) = drop_overlay_text("Squad / General", DropTarget::Channel, 1);
        assert_eq!(
            detail,
            "1 file. Images go into the message, other files to the channel's Files."
        );
    }

    #[test]
    fn new_chat_overlay_says_files_wait_for_the_chat() {
        let (heading, detail) = drop_overlay_text("", DropTarget::NewChat, 2);
        assert_eq!(heading, "Drop to attach to the new chat");
        assert_eq!(
            detail,
            "2 files. Images go into the message. Files can be added once the chat exists."
        );
    }

    #[test]
    fn drop_overlay_is_localized_in_french() {
        let _guard = crate::i18n::locale_test_lock();
        app_base::ui_locale::apply_locale("fr");
        let (heading, detail) = drop_overlay_text("Demo", DropTarget::Chat, 1);
        assert_eq!(heading, "Déposez les fichiers pour les joindre à Demo");
        assert_eq!(
            detail,
            "1 fichier. Les images sont insérées dans le message et les autres fichiers sont chargés dans votre OneDrive."
        );
        let (_, detail) = drop_overlay_text("Demo", DropTarget::Channel, 2);
        assert!(detail.starts_with("2 fichiers."));
        assert!(detail.ends_with("fichiers du canal."));
        let (heading, detail) = drop_overlay_text("Demo", DropTarget::Library, 3);
        assert_eq!(heading, "Déposez les fichiers pour les charger dans Demo");
        assert_eq!(
            detail,
            "3 fichiers. Les fichiers sont chargés dans le dossier ouvert."
        );
        let (heading, detail) = drop_overlay_text("", DropTarget::NewChat, 2);
        assert_eq!(
            heading,
            "Déposez les fichiers pour les joindre à la nouvelle conversation"
        );
        assert!(detail.ends_with("une fois la conversation créée."));
    }

    #[test]
    fn older_page_retries_wait_longer_up_to_a_cap() {
        let delays: Vec<_> = (0..6).map(super::older_retry_delay).collect();
        assert!(delays.windows(2).all(|pair| pair[0] <= pair[1]));
        assert_eq!(delays[5], *super::QUIET_RETRY_DELAYS.last().unwrap());
    }

    /// The first demo chat with 150 more cached messages than it opens with.
    fn long_cached_chat(
        cx: &mut TestAppContext,
    ) -> (gpui_kit::Entity<ConversationView>, String, usize) {
        cx.update(gpui_kit::init);
        let store = Arc::new(Store::open_in_memory().unwrap());
        crate::demo::seed(&store);
        let Selection::Chat(chat_id) = crate::demo::first_selection() else {
            unreachable!("the demo opens a chat");
        };
        let oldest_seeded = store.messages(&chat_id, None, 1000).unwrap()[0].created_at;
        let older: Vec<_> = (1..=150)
            .map(|minute| store::MessageRecord {
                conversation_id: chat_id.clone(),
                message_id: format!("older-{minute:03}"),
                sender_id: Some("user-older".into()),
                sender_name: Some("Older Example".into()),
                created_at: oldest_seeded - chrono::Duration::minutes(minute),
                body_html: "<p>older</p>".into(),
                links_json: "[]".into(),
                attachments_json: "[]".into(),
                reactions_json: "[]".into(),
                mentions_json: "[]".into(),
                ..Default::default()
            })
            .collect();
        store.upsert_messages(&older).unwrap();
        let total = store.messages(&chat_id, None, 1000).unwrap().len();
        let view = cx.update(|cx| {
            let app = cx.new(|_| {
                let mut state = AppState::new(store, Mode::default());
                state.selection = Some(crate::demo::first_selection());
                state
            });
            gpui_kit::open_window(WindowOptions::default(), cx, |window, cx| {
                cx.new(|cx| ConversationView::new(app, window, cx))
            })
            .unwrap()
            .1
        });
        cx.run_until_parked();
        (view, chat_id, total)
    }

    #[gpui_kit::test]
    fn a_sent_message_builds_the_rows_once(cx: &mut TestAppContext) {
        let (view, chat_id, _) = long_cached_chat(cx);
        let store = cx.update(|cx| view.read(cx).app.read(cx).store.clone());
        let outgoing = crate::views::composer::Outgoing::from_markdown("hi");
        let record = crate::outbox::outbox_record(
            "o1",
            &chat_id,
            store::OutboxTarget::Flat,
            None,
            &outgoing,
            chrono::Utc::now(),
        )
        .unwrap();
        store.put_outbox(&record).unwrap();
        let before = cx.update(|cx| {
            view.update(cx, |view, cx| {
                view.reload_pending(cx);
                view.rebuild(false, cx);
                assert_eq!(view.pending.len(), 1);
                view.rebuild_generation
            })
        });
        cx.update(|cx| {
            view.update(cx, |view, cx| {
                let sent = crate::outbox::Delivered::Complete { message_id: None };
                view.finish_send("o1", Ok(Ok(sent)), cx);
            });
        });
        cx.update(|cx| {
            let view = view.read(cx);
            assert!(view.pending.is_empty());
            assert!(view.rows.borrow().iter().all(|row| row.key() != "o1"));
            assert_eq!(view.rebuild_generation, before + 1);
        });
    }

    #[gpui_kit::test]
    fn people_that_only_the_chat_list_knows_have_a_name(cx: &mut TestAppContext) {
        let (view, chat_id, _) = long_cached_chat(cx);
        cx.update(|cx| {
            let app = view.read(cx).app.clone();
            app.update(cx, |state, _| {
                let member = |id: &str, name: &str| store::MemberRecord {
                    user_id: Some(id.into()),
                    display_name: name.into(),
                };
                state.sidebar.chats.push(store::ChatRecord {
                    id: "other".into(),
                    members: vec![
                        member("u-starter", "Priya Nair"),
                        member("u-added", "Cem Kaya"),
                        member("u-owner", "Ines Roth"),
                        member("u-caller", "Ben Ortiz"),
                        member("u-called", "Dana Wolf"),
                        member("u-nobody", "Not Named"),
                    ],
                    ..Default::default()
                });
            });
            let event = |json: &str| store::MessageRecord {
                conversation_id: chat_id.clone(),
                call_event_json: Some(json.into()),
                ..Default::default()
            };
            let records = [
                event(r#"{"roster":{"change":"Added","initiator_id":"u-starter","initiator_name":null,"member_ids":["u-added"],"member_names":[null],"history":"All","topic":null}}"#),
                event(r#"{"phase":"RecordingSaved","call_type":"Meeting","call_id":"c","duration_seconds":null,"initiator_id":"u-caller","initiator_name":null,"participant_ids":["u-called"],"recording":{"name":null,"url":null,"organizer_id":"u-owner"}}"#),
            ];
            let names = view.read(cx).complete_context(&records, cx).names;
            let mut names: Vec<&str> = names.values().map(String::as_str).collect();
            names.sort();
            let expected = ["Ben Ortiz", "Cem Kaya", "Dana Wolf", "Ines Roth", "Priya Nair"];
            assert_eq!(names, expected);
        });
    }

    #[gpui_kit::test]
    fn a_reaction_does_not_build_rows_on_the_ui_thread(cx: &mut TestAppContext) {
        let (view, chat_id, _) = long_cached_chat(cx);
        let key = cx.update(|cx| {
            let rows = view.read(cx).rows.borrow();
            rows.last().unwrap().key().to_owned()
        });
        let shows = |cx: &mut TestAppContext| {
            cx.update(|cx| {
                let rows = view.read(cx).rows.borrow();
                let mut messages = rows.iter().flat_map(Row::messages);
                let message = messages.find(|message| message.key == key).unwrap();
                message.reactions.iter().any(|chip| chip.glyph() == "🎉")
            })
        };
        let finish = |added: bool, cx: &mut TestAppContext| {
            view.update(cx, |view, cx| {
                view.finish_reaction(&chat_id, &key, "🎉", added, Ok(()), cx)
            });
        };
        finish(true, cx);
        assert!(!shows(cx));
        cx.run_until_parked();
        assert!(shows(cx));
        // The build for the first one is still on its way when the next one ends.
        finish(false, cx);
        finish(true, cx);
        finish(false, cx);
        cx.run_until_parked();
        assert!(!shows(cx));
    }

    #[gpui_kit::test]
    fn older_rows_that_arrive_on_their_own_keep_the_first_message_in_place(
        cx: &mut TestAppContext,
    ) {
        let (view, _, _) = long_cached_chat(cx);
        cx.update(|cx| {
            view.update(cx, |view, cx| {
                view.scroller.update(cx, |scroller, cx| {
                    scroller.stop_following();
                    assert!(scroller.scroll_to_item(0, cx));
                });
                let first_message = |view: &ConversationView| {
                    let rows = view.rows.borrow();
                    let index = rows.iter().position(|row| matches!(row, Row::Message(_)));
                    index.map(|index| rows[index].key().to_owned()).unwrap()
                };
                assert!(matches!(view.rows.borrow().first(), Some(Row::LoadOlder)));
                let before = first_message(view);

                view.current.as_mut().unwrap().loaded_limit += 40;
                view.rebuild(false, cx);

                assert_ne!(first_message(view), before);
                let top = view.scroller.read(cx).top_item();
                assert_eq!(view.rows.borrow()[top].key(), before);
            });
        });
    }

    #[gpui_kit::test]
    fn a_jump_to_an_older_message_waits_for_the_opened_rows(cx: &mut TestAppContext) {
        let (view, chat_id, _) = long_cached_chat(cx);
        let app = cx.update(|cx| view.read(cx).app.clone());
        let selection = Selection::Chat(chat_id);
        app.update(cx, |state, cx| {
            state.select(Selection::Channel("demo-channel-1-1".into()), cx)
        });
        cx.run_until_parked();
        app.update(cx, |state, cx| {
            state.jump_to_message(selection.clone(), "older-100".into(), cx)
        });
        cx.update(|cx| {
            assert!(view.read(cx).is_opening());
            assert!(app.read(cx).pending_jump.is_some());
        });

        cx.run_until_parked();
        cx.update(|cx| {
            let this = view.read(cx);
            assert!(app.read(cx).pending_jump.is_none());
            assert_eq!(this.highlighted_key(), Some("older-100"));
            assert!(
                this.rows
                    .borrow()
                    .iter()
                    .any(|row| row.key() == "older-100")
            );
        });
    }

    #[gpui_kit::test]
    fn a_jump_to_an_older_reply_that_stands_in_the_chat_lands_on_the_reply(
        cx: &mut TestAppContext,
    ) {
        let (view, chat_id, _) = long_cached_chat(cx);
        cx.update(|cx| {
            let store = view.read(cx).app.read(cx).store.clone();
            let records = store.messages(&chat_id, None, 1000).unwrap();
            let mut reply = records
                .into_iter()
                .find(|record| record.message_id == "older-100")
                .unwrap();
            reply.message_id = "shared-reply".into();
            reply.reply_to_id = Some("older-120".into());
            reply.created_at += chrono::Duration::seconds(5);
            reply.shared_in_main = true;
            store.upsert_messages(&[reply]).unwrap();
            view.update(cx, |view, cx| {
                let shows = |view: &ConversationView, key: &str| {
                    view.rows.borrow().iter().any(|row| row.key() == key)
                };
                assert!(
                    !shows(view, "shared-reply"),
                    "further up than what is loaded"
                );
                view.jump_to_message(&chat_id, "shared-reply", cx);
                assert!(shows(view, "shared-reply"));
                assert_eq!(view.highlighted_key(), Some("shared-reply"));
                let top = view.scroller.read(cx).top_item();
                let rows = view.rows.borrow();
                let row = rows.iter().position(|row| row.key() == "shared-reply");
                assert!(row.unwrap().abs_diff(top) < 12, "scrolled to it");
            });
        });
    }

    #[gpui_kit::test]
    fn an_open_chat_follows_the_language_and_keeps_its_place(cx: &mut TestAppContext) {
        use app_base::ui_locale::LocalePreference;

        let _guard = crate::i18n::locale_test_lock();
        let (view, ..) = long_cached_chat(cx);
        view.update(cx, |view, cx| {
            // A chat without a name shows a translated one.
            view.app.update(cx, |state, _| state.sidebar.chats.clear());
            view.scroller.update(cx, |scroller, cx| {
                assert!(scroller.scroll_to_item(5, cx));
            });
        });
        cx.run_until_parked();
        let shown_in = |language| {
            cx.update(|cx| {
                let store = view.read(cx).app.read(cx).store.clone();
                crate::active_locale::set_preference(LocalePreference::Fixed(language), &store, cx);
            });
            cx.run_until_parked();
            view.read_with(cx, |view, cx| {
                let rows = view.rows.borrow();
                let last_day = rows
                    .iter()
                    .flat_map(|row| row.messages())
                    .filter_map(|message| message.day_header.clone())
                    .last();
                let subject = view.subject.read(cx).presentation();
                let texts = [
                    last_day.unwrap(),
                    subject.placeholder().to_string(),
                    view.current.as_ref().unwrap().title.clone(),
                ];
                let top_row = rows[view.scroller.read(cx).top_item()].key().to_owned();
                (texts, top_row)
            })
        };
        let (english, english_top) = shown_in("en");
        let (french, french_top) = shown_in("fr");
        for (french, english) in french.iter().zip(&english) {
            assert_ne!(french, english);
        }
        assert_eq!(french_top, english_top);
        assert_eq!(shown_in("en"), (english, english_top));
    }

    #[gpui_kit::test]
    fn a_second_jump_to_a_message_is_not_ended_by_the_first(cx: &mut TestAppContext) {
        let (view, ..) = long_cached_chat(cx);
        let jump = |cx: &mut TestAppContext| {
            view.update(cx, |view, cx| view.highlight("older-100".into(), cx));
        };
        let wait = |cx: &mut TestAppContext, millis: u64| {
            cx.executor()
                .advance_clock(std::time::Duration::from_millis(millis));
            cx.run_until_parked();
            view.read_with(cx, |view, _| view.highlighted_key().is_some())
        };
        jump(cx);
        assert!(wait(cx, 1500));
        jump(cx);
        assert!(wait(cx, 1500), "the end of the first jump");
        assert!(!wait(cx, 1000));
    }

    #[gpui_kit::test]
    fn older_messages_above_a_tinted_one_do_not_start_its_tint_again(cx: &mut TestAppContext) {
        let (view, _, total) = long_cached_chat(cx);
        let jumped_to = |view: &ConversationView| {
            let rows = view.rows.borrow();
            let index = rows.iter().position(|row| row.key() == "older-010");
            (index.unwrap(), view.highlight.clone().unwrap())
        };
        let before = view.update(cx, |view, cx| {
            view.highlight("older-010".into(), cx);
            jumped_to(view)
        });
        view.update(cx, |view, cx| {
            view.current.as_mut().unwrap().loaded_limit = total;
            view.rebuild(false, cx);
        });
        cx.run_until_parked();
        let after = view.read_with(cx, |view, _| jumped_to(view));
        assert!(after.0 > before.0, "older messages came in above");
        assert_eq!(after.1, before.1);
    }

    #[gpui_kit::test]
    fn a_jump_left_before_its_rows_land_does_not_run_later(cx: &mut TestAppContext) {
        let (view, chat_id, _) = long_cached_chat(cx);
        let app = cx.update(|cx| view.read(cx).app.clone());
        let selection = Selection::Chat(chat_id);
        let channel = Selection::Channel("demo-channel-1-1".into());
        app.update(cx, |state, cx| state.select(channel.clone(), cx));
        cx.run_until_parked();
        app.update(cx, |state, cx| {
            state.jump_to_message(selection.clone(), "older-100".into(), cx)
        });
        app.update(cx, |state, cx| state.select(channel, cx));
        cx.run_until_parked();
        app.update(cx, |state, cx| state.select(selection, cx));
        cx.run_until_parked();
        cx.update(|cx| {
            assert!(app.read(cx).pending_jump.is_none());
            assert!(view.read(cx).highlight.is_none());
        });
        assert_eq!(loaded_and_loader(&view, cx), (super::CHAT_OPEN_LIMIT, true));
    }

    #[gpui_kit::test]
    fn messages_that_arrive_while_opening_land_after_the_first_rows(cx: &mut TestAppContext) {
        let (view, chat_id, _) = long_cached_chat(cx);
        let app = cx.update(|cx| view.read(cx).app.clone());
        app.update(cx, |state, cx| {
            state.select(Selection::Channel("demo-channel-1-1".into()), cx)
        });
        cx.run_until_parked();
        app.update(cx, |state, cx| {
            state.select(Selection::Chat(chat_id.clone()), cx)
        });
        let generation = cx.update(|cx| view.read(cx).rebuild_generation);
        app.update(cx, |state, cx| {
            let mut arrived = state.store.messages(&chat_id, None, 1).unwrap().remove(0);
            arrived.message_id = "arrived".into();
            arrived.created_at += chrono::Duration::minutes(1);
            state.store.upsert_messages(&[arrived]).unwrap();
            cx.emit(crate::app_state::AppEvent::Messages(chat_id.clone()));
            cx.emit(crate::app_state::AppEvent::Scheduled);
        });
        cx.update(|cx| {
            let this = view.read(cx);
            assert!(this.is_opening());
            assert_eq!(this.rebuild_generation, generation, "the build goes on");
        });
        cx.run_until_parked();
        cx.update(|cx| {
            let this = view.read(cx);
            assert!(!this.is_opening());
            assert!(this.rows.borrow().iter().any(|row| row.key() == "arrived"));
        });
    }

    /// The line used to come with the copy from the server and pushed the chat up a second time.
    #[gpui_kit::test]
    fn the_first_message_of_a_day_has_its_line_while_it_is_sent(cx: &mut TestAppContext) {
        opens_its_day_while_it_is_sent(false, cx);
    }

    #[gpui_kit::test]
    fn the_first_reply_of_a_day_in_a_thread_has_its_line_while_it_is_sent(cx: &mut TestAppContext) {
        opens_its_day_while_it_is_sent(true, cx);
    }

    fn opens_its_day_while_it_is_sent(in_thread: bool, cx: &mut TestAppContext) {
        let (view, chat_id, _) = long_cached_chat(cx);
        let store = cx.update(|cx| view.read(cx).app.read(cx).store.clone());
        let mut sent = store.messages(&chat_id, None, 1).unwrap().remove(0);
        if in_thread {
            let root = std::mem::take(&mut sent.message_id);
            sent.reply_to_id = Some(root.clone());
            view.update(cx, |view, cx| {
                view.current.as_mut().unwrap().mode = ViewMode::Thread(root);
                view.rebuild(false, cx);
            });
        }
        sent.message_id = "sent".into();
        sent.created_at += chrono::Duration::days(1);
        let last_line = |cx: &mut TestAppContext| {
            cx.update(|cx| match view.read(cx).rows.borrow().last() {
                Some(Row::Message(row)) => (row.key.clone(), row.day_header.clone()),
                other => panic!("{other:?}"),
            })
        };
        view.update(cx, |view, cx| {
            let last = view.rows.borrow().last().cloned();
            let Some(Row::Message(mut sending)) = last else {
                panic!("{last:?}");
            };
            sending.key = "pending-1".into();
            sending.created_at = sent.created_at;
            sending.day_header = None;
            sending.delivery = crate::rows::Delivery::Sending;
            view.pending.push(*sending);
            view.rebuild(false, cx);
        });
        let (key, line) = last_line(cx);
        assert_eq!(key, "pending-1");
        assert!(line.is_some());

        store.upsert_messages(&[sent]).unwrap();
        view.update(cx, |view, cx| {
            view.pending.clear();
            view.rebuild(false, cx);
        });
        assert_eq!(last_line(cx), ("sent".into(), line));
    }

    #[gpui_kit::test]
    fn a_finished_fetch_shows_its_messages_without_building_on_the_ui_thread(
        cx: &mut TestAppContext,
    ) {
        let (view, chat_id, _) = long_cached_chat(cx);
        cx.run_until_parked();
        let shows = |cx: &mut TestAppContext| {
            cx.update(|cx| {
                let rows = view.read(cx).rows.borrow();
                rows.iter().any(|row| row.key() == "fetched")
            })
        };
        view.update(cx, |view, cx| {
            let store = view.app.read(cx).store.clone();
            let mut fetched = store.messages(&chat_id, None, 1).unwrap().remove(0);
            fetched.message_id = "fetched".into();
            fetched.created_at += chrono::Duration::minutes(1);
            store.upsert_messages(&[fetched]).unwrap();
            view.finish_fetch(view.sync_generation, Ok(Ok(())), cx);
        });
        assert!(!shows(cx));
        cx.run_until_parked();
        assert!(shows(cx));
    }

    #[gpui_kit::test]
    fn events_while_connecting_do_not_build_rows_on_the_ui_thread(cx: &mut TestAppContext) {
        use crate::app_state::AppEvent;

        let (view, chat_id, _) = long_cached_chat(cx);
        for event in [
            AppEvent::Translation,
            AppEvent::Scheduled,
            AppEvent::ChatSettings,
        ] {
            let message_id = format!("arrived-{event:?}");
            let shows = |cx: &mut TestAppContext| {
                cx.update(|cx| {
                    let rows = view.read(cx).rows.borrow();
                    rows.iter().any(|row| row.key() == message_id)
                })
            };
            let app = cx.update(|cx| view.read(cx).app.clone());
            app.update(cx, |state, cx| {
                let mut arrived = state.store.messages(&chat_id, None, 1).unwrap().remove(0);
                arrived.message_id = message_id.clone();
                arrived.created_at += chrono::Duration::minutes(1);
                state.store.upsert_messages(&[arrived]).unwrap();
                cx.emit(event);
            });
            assert!(!shows(cx), "{message_id}");
            cx.run_until_parked();
            assert!(shows(cx), "{message_id}");
        }
    }

    /// Opens the unread demo chat in an active window and returns whether the divider shows.
    fn divider_after_opening_unread(
        demo_sync: Option<std::time::Duration>,
        cx: &mut TestAppContext,
    ) -> bool {
        cx.update(gpui_kit::init);
        let store = Arc::new(Store::open_in_memory().unwrap());
        crate::demo::seed(&store);
        let mode = Mode {
            demo: true,
            demo_sync,
            ..Default::default()
        };
        let chat_id = "demo-chat-atlas";
        let (app, view) = cx.update(|cx| {
            let app = cx.new(|_| AppState::new(store, mode));
            let shared = app.clone();
            let (_, view) = gpui_kit::open_window(WindowOptions::default(), cx, |window, cx| {
                cx.new(|cx| ConversationView::new(shared, window, cx))
            })
            .unwrap();
            (app, view)
        });
        let unread = |cx: &mut TestAppContext| {
            cx.update(|cx| {
                let chats = &app.read(cx).sidebar.chats;
                chats.iter().find(|chat| chat.id == chat_id).unwrap().unread
            })
        };
        assert!(unread(cx));
        view.update(cx, |view, _| view.window_active = true);
        app.update(cx, |state, cx| {
            state.select(Selection::Chat(chat_id.into()), cx)
        });
        assert!(!unread(cx), "the badge clears before the rows land");
        cx.run_until_parked();
        cx.update(|cx| {
            let this = view.read(cx);
            let marked = this
                .rows
                .borrow()
                .iter()
                .any(|row| matches!(row, Row::Message(message) if message.new_marker));
            let current = this.current.as_ref().unwrap();
            assert!(!current.opening);
            assert_eq!(current.first_unread.is_some(), marked);
            marked
        })
    }

    #[gpui_kit::test]
    fn opening_an_unread_chat_drops_the_divider_when_a_fetch_follows(cx: &mut TestAppContext) {
        let never = std::time::Duration::from_secs(3600);
        assert!(!divider_after_opening_unread(Some(never), cx));
    }

    #[gpui_kit::test]
    fn opening_an_unread_chat_without_a_fetch_keeps_the_divider(cx: &mut TestAppContext) {
        assert!(divider_after_opening_unread(None, cx));
    }

    fn loaded_and_loader(
        view: &gpui_kit::Entity<ConversationView>,
        cx: &mut TestAppContext,
    ) -> (usize, bool) {
        cx.update(|cx| {
            let this = view.read(cx);
            let loaded = this.current.as_ref().unwrap().loaded_count;
            let loader = matches!(this.rows.borrow().first(), Some(Row::LoadOlder));
            (loaded, loader)
        })
    }

    #[gpui_kit::test]
    fn cached_history_pages_in_on_scroll_up_until_the_start(cx: &mut TestAppContext) {
        let (view, _, total) = long_cached_chat(cx);
        assert_eq!(loaded_and_loader(&view, cx), (super::CHAT_OPEN_LIMIT, true));
        let mut pages = 0;
        while loaded_and_loader(&view, cx).1 {
            cx.update(|cx| view.update(cx, |this, cx| this.request_older(cx)));
            pages += 1;
            assert!(pages < 10, "the loader row never went away");
        }
        assert_eq!(loaded_and_loader(&view, cx).0, total);
    }

    #[gpui_kit::test]
    fn an_update_of_an_open_chat_loads_no_older_messages(cx: &mut TestAppContext) {
        let (view, chat_id, _) = long_cached_chat(cx);
        let store = cx.update(|cx| view.read(cx).app.read(cx).store.clone());
        let rebuild = |cx: &mut TestAppContext| {
            cx.update(|cx| view.update(cx, |view, cx| view.rebuild(false, cx)))
        };
        let first_message = |cx: &mut TestAppContext| {
            cx.update(|cx| view.read(cx).rows.borrow()[1].key().to_owned())
        };
        let first = first_message(cx);

        for _ in 0..5 {
            rebuild(cx);
        }
        assert_eq!(loaded_and_loader(&view, cx), (super::CHAT_OPEN_LIMIT, true));

        // More than an update leaves room for: the first message comes back with the next ones.
        let newest = store.messages(&chat_id, None, 1).unwrap().remove(0);
        let arrived = super::GROWTH_HEADROOM + 5;
        let messages: Vec<_> = (1..=arrived)
            .map(|minute| store::MessageRecord {
                message_id: format!("new-{minute:03}"),
                created_at: newest.created_at + chrono::Duration::minutes(minute as i64),
                ..newest.clone()
            })
            .collect();
        store.upsert_messages(&messages).unwrap();
        for _ in 0..3 {
            rebuild(cx);
        }
        let loaded = super::CHAT_OPEN_LIMIT + arrived;
        assert_eq!(loaded_and_loader(&view, cx), (loaded, true));
        assert_eq!(first_message(cx), first);

        cx.update(|cx| view.update(cx, |view, cx| view.request_older(cx)));
        rebuild(cx);
        assert_eq!(
            loaded_and_loader(&view, cx).0,
            loaded + super::OLDER_CACHED_ROWS
        );
    }

    #[gpui_kit::test]
    fn the_jump_to_the_last_read_message_loads_it(cx: &mut TestAppContext) {
        let (view, _, _) = long_cached_chat(cx);
        let unread = "older-100";
        cx.update(|cx| {
            view.update(cx, |view, cx| {
                view.current.as_mut().unwrap().first_unread = Some(unread.into());
                view.rebuild(false, cx);
                let place = |view: &ConversationView| {
                    let rows = view.rows.borrow();
                    rows.iter().position(|row| row.key() == unread)
                };
                assert_eq!(place(view), None);

                view.jump_to_last_read_or_newest(cx);

                let index = place(view).unwrap();
                assert!(matches!(&view.rows.borrow()[index], Row::Message(row) if row.new_marker));
                assert_eq!(view.scroller.read(cx).top_item(), index);
            });
        });
    }

    /// Posts `m-0`, `m-5` and so on, each with four replies after it, some to posts far up.
    fn busy_channel(
        cx: &mut TestAppContext,
    ) -> (
        gpui_kit::Entity<ConversationView>,
        Arc<Store>,
        Vec<store::MessageRecord>,
    ) {
        cx.update(gpui_kit::init);
        let store = Arc::new(Store::open_in_memory().unwrap());
        crate::demo::seed(&store);
        let channel = "demo-channel-1-1";
        let start = store.messages(channel, None, 1).unwrap().remove(0);
        let records: Vec<_> = (0..1500i64)
            .map(|index| {
                let post = index / 5;
                let back = [0, 0, 3, 90][(index % 4) as usize];
                store::MessageRecord {
                    message_id: format!("m-{index}"),
                    reply_to_id: (index % 5 != 0)
                        .then(|| format!("m-{}", (post - back).max(0) * 5)),
                    created_at: start.created_at + chrono::Duration::seconds(index + 1),
                    body_html: format!("<p>Message {index}</p>"),
                    ..start.clone()
                }
            })
            .collect();
        store.upsert_messages(&records).unwrap();
        let view = cx.update(|cx| {
            let app = cx.new(|_| {
                let mut state = AppState::new(store.clone(), Mode::default());
                state.selection = Some(Selection::Channel(channel.into()));
                state
            });
            gpui_kit::open_window(WindowOptions::default(), cx, |window, cx| {
                cx.new(|cx| ConversationView::new(app, window, cx))
            })
            .unwrap()
            .1
        });
        cx.run_until_parked();
        (view, store, records)
    }

    fn feed_keys(view: &ConversationView) -> Vec<String> {
        let rows = view.rows.borrow();
        rows.iter().map(|row| row.key().to_owned()).collect()
    }

    /// Every post on screen has all replies the cache has, and every reply loaded has its post.
    fn assert_like_full_build(view: &ConversationView, store: &Store, cx: &gpui_kit::App) {
        let current = view.current.as_ref().unwrap();
        let mut plan = view.rebuild_plan(false, cx).unwrap();
        plan.limit = 100_000;
        plan.oldest_shown = None;
        let full = super::load_records(store, &plan);
        let context = view.complete_context(&full.records, cx);
        let mut full_rows = super::build_rows(&plan, &full, &context).rows;
        crate::rows::assign_series(&mut full_rows);
        let first = full.records.len() - current.loaded_count;
        let active: std::collections::HashSet<&str> = full.records[first..]
            .iter()
            .map(|record| {
                record
                    .reply_to_id
                    .as_ref()
                    .unwrap_or(&record.message_id)
                    .as_str()
            })
            .collect();
        full_rows.retain(|row| active.contains(row.key()));
        let rows = view.rows.borrow();
        let shown: Vec<&Row> = rows
            .iter()
            .filter(|row| matches!(row, Row::Post(_)))
            .collect();
        assert_eq!(shown.len(), full_rows.len());
        for (shown, full) in shown.into_iter().zip(&full_rows) {
            assert_eq!(shown.key(), full.key());
            assert!(shown == full, "{} differs", full.key());
        }
    }

    #[gpui_kit::test]
    fn updates_of_an_open_channel_match_a_full_build_and_load_nothing_older(
        cx: &mut TestAppContext,
    ) {
        let (view, store, records) = busy_channel(cx);
        cx.update(|cx| {
            view.update(cx, |view, cx| {
                let count = |view: &ConversationView| view.current.as_ref().unwrap().loaded_count;
                let limit = super::CHANNEL_OPEN_LIMIT;
                assert_eq!(count(view), limit);
                assert_like_full_build(view, &store, cx);
                let opened = feed_keys(view);
                for _ in 0..5 {
                    view.rebuild(false, cx);
                }
                assert_eq!(count(view), limit);
                assert_eq!(feed_keys(view), opened);

                let at = |seconds| records[0].created_at + chrono::Duration::seconds(seconds);
                let step =
                    |change: store::MessageRecord, view: &mut ConversationView, cx: &mut _| {
                        store.upsert_messages(&[change]).unwrap();
                        view.rebuild(false, cx);
                        assert_like_full_build(view, &store, cx);
                    };
                // `m-7` belongs to a thread that nothing loaded belongs to.
                let edited = |index: usize, body: &str| store::MessageRecord {
                    body_html: body.into(),
                    edited_at: Some(at(5000)),
                    ..records[index].clone()
                };
                step(edited(1495, "<p>Edited</p>"), view, cx);
                step(edited(7, "<p>Edited too</p>"), view, cx);
                assert_eq!(count(view), limit);
                // A post that is there only because of a newer reply.
                let brought = {
                    let oldest = records.len() - limit;
                    records[oldest..]
                        .iter()
                        .filter_map(|record| record.reply_to_id.as_deref())
                        .map(|id| id[2..].parse::<usize>().unwrap())
                        .find(|index| *index < oldest)
                        .unwrap()
                };
                step(edited(brought, "<p>Edited old post</p>"), view, cx);
                step(
                    store::MessageRecord {
                        reactions_json: r#"[{"type":"like","user_id":"u","user_name":"Ann"}]"#
                            .into(),
                        ..records[brought].clone()
                    },
                    view,
                    cx,
                );
                for index in [1490, 1496, brought] {
                    step(
                        store::MessageRecord {
                            deleted: true,
                            ..records[index].clone()
                        },
                        view,
                        cx,
                    );
                }
                let reply = store::MessageRecord {
                    message_id: "reply".into(),
                    reply_to_id: Some("m-5".into()),
                    created_at: at(3000),
                    ..records[1].clone()
                };
                assert!(!feed_keys(view).contains(&"m-5".to_owned()));
                step(reply, view, cx);
                assert!(feed_keys(view).contains(&"m-5".to_owned()));
                step(
                    store::MessageRecord {
                        message_id: "post".into(),
                        created_at: at(3001),
                        ..records[0].clone()
                    },
                    view,
                    cx,
                );
                assert_eq!(count(view), limit + 2);

                for page in 1..=3 {
                    view.request_older(cx);
                    assert_eq!(count(view), limit + 2 + page * super::OLDER_CACHED_ROWS);
                    assert_like_full_build(view, &store, cx);
                    view.rebuild(false, cx);
                    assert_eq!(count(view), limit + 2 + page * super::OLDER_CACHED_ROWS);
                }
                let updated = feed_keys(view);
                view.rebuild(true, cx);
                assert_eq!(feed_keys(view), updated);
            });
        });
    }

    #[gpui_kit::test]
    fn a_deleted_reply_does_not_bring_back_its_post(cx: &mut TestAppContext) {
        let (view, store, records) = busy_channel(cx);
        cx.update(|cx| {
            view.update(cx, |view, cx| {
                for deleted in [false, true] {
                    let reply = store::MessageRecord {
                        message_id: "reply".into(),
                        reply_to_id: Some("m-5".into()),
                        created_at: records[0].created_at + chrono::Duration::seconds(3000),
                        deleted,
                        ..records[1].clone()
                    };
                    store.upsert_messages(&[reply]).unwrap();
                    view.rebuild(false, cx);
                    assert_eq!(feed_keys(view).contains(&"m-5".to_owned()), !deleted);
                }
            });
        });
    }

    #[gpui_kit::test]
    fn a_long_thread_of_an_old_post_counts_all_replies(cx: &mut TestAppContext) {
        let (view, store, records) = busy_channel(cx);
        cx.update(|cx| {
            view.update(cx, |view, cx| {
                let replies: Vec<_> = (0..super::BROUGHT_BACK_REPLIES as i64 * 2)
                    .map(|index| store::MessageRecord {
                        message_id: format!("long-{index}"),
                        reply_to_id: Some("m-1000".into()),
                        created_at: records[1000].created_at
                            + chrono::Duration::milliseconds(index + 1),
                        ..records[1].clone()
                    })
                    .collect();
                store.upsert_messages(&replies).unwrap();
                let ended = teams_core::CallEvent {
                    phase: teams_core::CallPhase::Ended,
                    call_type: teams_core::CallType::Meeting,
                    call_id: "call".into(),
                    duration_seconds: Some(60),
                    initiator_id: None,
                    initiator_name: None,
                    participant_ids: Vec::new(),
                    participant_names: Vec::new(),
                    recording: None,
                    huddle: false,
                };
                let notice = store::MessageRecord {
                    message_id: "notice".into(),
                    call_event_json: Some(ended.to_json()),
                    ..replies[0].clone()
                };
                store.upsert_messages(&[notice]).unwrap();
                let before = store.reply_count("demo-channel-1-1", "m-1000").unwrap();
                let count = |view: &ConversationView| {
                    let rows = view.rows.borrow();
                    let shown = rows.iter().find_map(|row| match row {
                        Row::Post(row) if row.root.key == "m-1000" => Some(row),
                        _ => None,
                    });
                    let post = shown.unwrap();
                    post.hidden_reply_count + post.replies.len()
                };
                for added in 1..=2 {
                    let reply = store::MessageRecord {
                        message_id: format!("new-{added}"),
                        reply_to_id: Some("m-1000".into()),
                        created_at: records[0].created_at + chrono::Duration::seconds(3000),
                        ..records[1].clone()
                    };
                    store.upsert_messages(&[reply]).unwrap();
                    view.rebuild(false, cx);
                    assert_eq!(count(view), before + added);
                    let plan = view.rebuild_plan(false, cx).unwrap();
                    let loaded = super::load_records(&store, &plan).records;
                    let notices = loaded.iter().filter(|each| each.message_id == "notice");
                    assert_eq!(notices.count(), 1);
                }
            });
        });
    }

    #[gpui_kit::test]
    fn a_reply_not_sent_yet_shows_under_its_old_post(cx: &mut TestAppContext) {
        let (view, _, records) = busy_channel(cx);
        cx.update(|cx| {
            view.update(cx, |view, cx| {
                let post = "m-5";
                assert!(!feed_keys(view).contains(&post.to_owned()));
                let mut reply = crate::rows::message_row(&records[1], &view.row_context(cx));
                reply.key = "pending".into();
                reply.reply_root = Some(post.into());
                view.pending.push(reply);
                view.rebuild(false, cx);

                let rows = view.rows.borrow();
                let shown = rows.iter().find_map(|row| match row {
                    Row::Post(row) if row.root.key == post => Some(row),
                    _ => None,
                });
                assert_eq!(shown.unwrap().replies.last().unwrap().key, "pending");
            });
        });
    }

    #[gpui_kit::test]
    fn a_threads_channel_keeps_an_old_post_with_the_older_ones(cx: &mut TestAppContext) {
        let (view, store, records) = busy_channel(cx);
        cx.update(|cx| {
            view.update(cx, |view, cx| {
                let post = "m-5";
                let reply = store::MessageRecord {
                    message_id: "reply".into(),
                    reply_to_id: Some(post.into()),
                    created_at: records[0].created_at + chrono::Duration::seconds(3000),
                    ..records[1].clone()
                };
                store.upsert_messages(&[reply]).unwrap();
                // `m-9` is an old reply to the same post.
                assert_eq!(records[9].reply_to_id.as_deref(), Some(post));
                store
                    .mark_shared_replies("demo-channel-1-1", &["reply".into(), "m-9".into()])
                    .unwrap();
                let mut plan = view.rebuild_plan(false, cx).unwrap();
                plan.channel_kind = super::ChannelKind::Threads;
                let loaded = super::load_records(&store, &plan);
                let context = view.complete_context(&loaded.records, cx);
                let rows = super::build_rows(&plan, &loaded, &context).rows;

                assert!(rows.iter().all(|row| ![post, "m-9"].contains(&row.key())));
                let Row::Post(shared) = rows.last().unwrap() else {
                    panic!("the reply is a post of its own")
                };
                assert_eq!(shared.root.key, "reply");
                assert!(!shared.replied_in.as_ref().unwrap().preview.is_empty());
            });
        });
    }

    #[gpui_kit::test]
    fn a_reply_brings_back_a_post_that_is_not_loaded(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let store = Arc::new(Store::open_in_memory().unwrap());
        crate::demo::seed(&store);
        let channel = "demo-channel-1-1";
        let start = store.messages(channel, None, 1).unwrap().remove(0);
        let record = |id: String, seconds: i64, reply_to: Option<&str>| store::MessageRecord {
            message_id: id,
            reply_to_id: reply_to.map(str::to_owned),
            created_at: start.created_at + chrono::Duration::seconds(seconds),
            ..start.clone()
        };
        let posts: Vec<_> = (1..=super::CHANNEL_OPEN_LIMIT as i64 + 100)
            .map(|index| record(format!("post-{index}"), index, None))
            .collect();
        store.upsert_messages(&posts).unwrap();
        let view = cx.update(|cx| {
            let app = cx.new(|_| {
                let mut state = AppState::new(store.clone(), Mode::default());
                state.selection = Some(Selection::Channel(channel.into()));
                state
            });
            gpui_kit::open_window(WindowOptions::default(), cx, |window, cx| {
                cx.new(|cx| ConversationView::new(app, window, cx))
            })
            .unwrap()
            .1
        });
        cx.run_until_parked();
        cx.update(|cx| {
            view.update(cx, |view, cx| {
                let shown = |view: &ConversationView, key: &str| {
                    view.rows.borrow().iter().any(|row| row.key() == key)
                };
                let post = "post-70";
                assert!(!shown(view, post));
                store
                    .upsert_messages(&[record("reply".into(), 1000, Some(post))])
                    .unwrap();
                view.rebuild(false, cx);
                assert!(shown(view, post));

                let limit = view.current.as_ref().unwrap().loaded_limit;
                view.enter_thread_mode(post.into(), cx);
                view.rebuild(true, cx);
                view.rebuild(false, cx);
                assert!(shown(view, "reply"));
                assert_eq!(view.current.as_ref().unwrap().loaded_limit, limit);
            });
        });
    }

    #[gpui_kit::test]
    fn a_failed_older_page_retries_by_itself_and_success_clears_the_notice(
        cx: &mut TestAppContext,
    ) {
        let (view, chat_id, _) = long_cached_chat(cx);
        let finish = |cx: &mut TestAppContext, result: teams_core::Result<Vec<_>>| {
            cx.update(|cx| {
                view.update(cx, |this, cx| {
                    let request_id = this
                        .current
                        .as_ref()
                        .map_or(0, |current| current.older_request_id);
                    this.finish_older(&chat_id, request_id, Ok(result), cx)
                })
            });
        };
        let notice = |cx: &mut TestAppContext| cx.update(|cx| view.read(cx).notice.clone());
        finish(cx, Err(teams_core::Error::Unsupported("offline")));
        assert!(
            notice(cx)
                .unwrap()
                .starts_with(&crate::i18n::tr("conversation.older_failed"))
        );
        let retry_due = |cx: &mut TestAppContext| {
            cx.update(|cx| {
                view.read(cx)
                    .current
                    .as_ref()
                    .unwrap()
                    .older_retry_at
                    .is_some()
            })
        };
        assert!(retry_due(cx));
        let before = loaded_and_loader(&view, cx).0;

        cx.executor()
            .advance_clock(super::older_retry_delay(0) + std::time::Duration::from_millis(10));
        cx.run_until_parked();
        assert!(!retry_due(cx));
        assert!(loaded_and_loader(&view, cx).0 > before);

        finish(cx, Ok(Vec::new()));
        assert_eq!(notice(cx), None);
    }

    #[gpui_kit::test]
    fn text_typed_while_a_new_chat_starts_is_saved_in_that_chat(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let store = Arc::new(Store::open_in_memory().unwrap());
        crate::demo::seed(&store);
        let mode = Mode {
            demo: true,
            ..Default::default()
        };
        let (window, view) = cx.update(|cx| {
            let app = cx.new(|_| AppState::new(store.clone(), mode));
            gpui_kit::open_window(WindowOptions::default(), cx, |window, cx| {
                cx.new(|cx| ConversationView::new_chat_window(app, window, cx))
            })
            .unwrap()
        });
        let chat = "demo-chat-jonas";
        assert!(store.draft(chat).unwrap().is_none());
        window
            .update(cx, |_, window, cx| {
                view.update(cx, |view, cx| {
                    view.set_composer_text("One more thing", window, cx);
                    view.show_started_chat(chat.to_owned(), window, cx);
                })
            })
            .unwrap();
        let draft = store.draft(chat).unwrap().expect("a draft");
        assert_eq!(draft.preview, "One more thing");
    }

    #[gpui_kit::test]
    fn the_toolbar_outlives_a_short_leave_and_moves_at_once(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let store = Arc::new(Store::open_in_memory().unwrap());
        crate::demo::seed(&store);
        let view = cx.update(|cx| {
            let app = cx.new(|_| AppState::new(store, Mode::default()));
            gpui_kit::open_window(WindowOptions::default(), cx, |window, cx| {
                cx.new(|cx| ConversationView::new(app, window, cx))
            })
            .unwrap()
            .1
        });
        let hover = |cx: &mut TestAppContext, slot: HoverSlot, key: &str, hovered: bool| {
            cx.update(|cx| view.update(cx, |this, cx| this.set_hover(slot, key, hovered, cx)));
        };
        let shown = |cx: &mut TestAppContext| {
            cx.update(|cx| {
                let this = view.read(cx);
                (this.hovered_message.clone(), this.toolbar_hovered.clone())
            })
        };
        hover(cx, HoverSlot::Row, "a", true);
        hover(cx, HoverSlot::Row, "a", false);
        assert_eq!(shown(cx).0.as_deref(), Some("a"));
        hover(cx, HoverSlot::Toolbar, "a", true);
        cx.executor().advance_clock(HOVER_LEAVE_GRACE * 2);
        assert_eq!(shown(cx), (Some("a".into()), Some("a".into())));
        hover(cx, HoverSlot::Toolbar, "a", false);
        cx.executor().advance_clock(HOVER_LEAVE_GRACE * 2);
        assert_eq!(shown(cx), (None, None));
        hover(cx, HoverSlot::Row, "a", true);
        hover(cx, HoverSlot::Row, "a", false);
        hover(cx, HoverSlot::Row, "b", true);
        assert_eq!(shown(cx).0.as_deref(), Some("b"));
        cx.executor().advance_clock(HOVER_LEAVE_GRACE * 2);
        assert_eq!(shown(cx).0.as_deref(), Some("b"));
        hover(cx, HoverSlot::Row, "c", true);
        hover(cx, HoverSlot::Toolbar, "c", true);
        hover(cx, HoverSlot::Row, "c", false);
        cx.executor().advance_clock(HOVER_LEAVE_GRACE * 2);
        assert_eq!(shown(cx).1.as_deref(), Some("c"));
    }

    #[gpui_kit::test]
    fn the_demo_clip_opens_in_the_in_app_player(cx: &mut TestAppContext) {
        if crate::video_player::libmpv_missing() {
            return;
        }
        cx.update(gpui_kit::init);
        let store = Arc::new(Store::open_in_memory().unwrap());
        crate::demo::seed(&store);
        let (app, view) = cx.update(|cx| {
            let app = cx.new(|_| {
                let mut state = AppState::new(store, Mode::default());
                crate::demo::seed_directory(&mut state);
                state.selection = Some(crate::demo::first_selection());
                state
            });
            let shared = app.clone();
            let (_, view) = gpui_kit::open_window(WindowOptions::default(), cx, |window, cx| {
                cx.new(|cx| ConversationView::new(shared, window, cx))
            })
            .unwrap();
            (app, view)
        });
        cx.run_until_parked();
        let (key, clip) = cx.update(|cx| {
            view.read(cx)
                .rows
                .borrow()
                .iter()
                .find_map(|row| match row {
                    Row::Message(message) => message
                        .images
                        .iter()
                        .find(|image| image.video_url().is_some())
                        .map(|image| (message.key.clone(), image.clone())),
                    _ => None,
                })
                .expect("the demo chat has a video clip")
        });
        let clip_url = clip.video_url().unwrap();
        let file = cx.update(|cx| {
            app.read(cx)
                .directory
                .image(&clip_url)
                .unwrap()
                .path
                .clone()
        });

        view.update(cx, |this, cx| this.play_clip(&key, &clip, clip_url, cx));
        cx.run_until_parked();

        let window = cx.update(|cx| view.read(cx).window_handle.window_id());
        let request = app.update(cx, |state, _| state.take_media_viewer_request(window));
        let Some(MediaViewerRequest::Video(request)) = request else {
            panic!("expected the in-app player");
        };
        assert_eq!(request.path, file);
        assert_eq!(request.declared_size, Some((720, 1280)));
        assert!(
            request.thumbnail_url.is_some(),
            "the poster shows while it loads"
        );
    }

    #[gpui_kit::test]
    fn picture_files_open_in_the_image_viewer_and_documents_do_not(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let store = Arc::new(Store::open_in_memory().unwrap());
        crate::demo::seed(&store);
        let chat = crate::demo::first_selection();
        let record = store
            .messages(chat.conversation_id(), None, 1)
            .unwrap()
            .remove(0);
        let (handle, app, view) = cx.update(|cx| {
            let app = cx.new(|_| {
                let mut state = AppState::new(
                    store,
                    Mode {
                        demo: true,
                        ..Default::default()
                    },
                );
                state.selection = Some(chat);
                state
            });
            let shared = app.clone();
            let (handle, view) =
                gpui_kit::open_window(WindowOptions::default(), cx, |window, cx| {
                    cx.new(|cx| ConversationView::new(shared, window, cx))
                })
                .unwrap();
            (handle, app, view)
        });
        cx.run_until_parked();
        view.update(cx, |this, _| {
            this.shared = super::SharedState::listing(vec![teams_core::DriveEntry {
                drive_id: "drive".into(),
                id: "file".into(),
                name: "library.jpg".into(),
                web_url: "https://contoso.sharepoint.com/sites/demo/library.jpg".into(),
                size: 1,
                modified_at: Some(chrono::Utc::now()),
                modified_by: Some("Mara Lindqvist".into()),
                child_count: None,
                download_url: None,
                parent_item_id: None,
                e_tag: None,
                folder_color: None,
            }]);
        });
        let open = |cx: &mut TestAppContext, name: &str, message_key: &str| {
            let card = FileCard {
                name: name.to_owned(),
                kind: FileKind::from_name(name),
                content_type: None,
                size: None,
                open_url: format!("https://contoso.sharepoint.com/sites/demo/{name}"),
            };
            cx.update_window(handle, |_, window, cx| {
                let opened = view.update(cx, |this, cx| {
                    this.preview_file(card, DownloadSource::Share, message_key, window, cx)
                });
                let here = window.window_handle().window_id();
                let request = app.update(cx, |state, _| state.take_media_viewer_request(here));
                (opened, request)
            })
            .unwrap()
        };

        let (opened, request) = open(cx, "beach.jpg", &record.message_id);
        assert!(opened);
        let Some(MediaViewerRequest::Image(request)) = request else {
            panic!("expected the image viewer");
        };
        let [item] = request.items.as_slice() else {
            panic!("expected only the clicked file");
        };
        assert_eq!(item.message_key, record.message_id);
        assert_eq!(Some(&item.author), record.sender_name.as_ref());
        assert_eq!(item.caption, "beach.jpg");
        assert!(item.image.url.ends_with("/thumbnails/0/large/content"));
        assert_eq!(request.file.unwrap().card.name, "beach.jpg");

        let (opened, request) = open(cx, "library.jpg", "library");
        assert!(opened);
        let Some(MediaViewerRequest::Image(request)) = request else {
            panic!("expected the image viewer");
        };
        let item = &request.items[0];
        assert_eq!(item.message_key, "", "there is nothing to forward");
        assert_eq!(item.author, "Mara Lindqvist");
        assert!(!item.time.is_empty());

        for name in ["plan.docx", "plan.pdf", "clip.mp4"] {
            let (opened, request) = open(cx, name, &record.message_id);
            assert!(!opened && request.is_none(), "{name}");
        }

        app.update(cx, |state, _| state.mode.demo = false);
        let (opened, request) = open(cx, "beach.jpg", &record.message_id);
        assert!(opened && request.is_none());
        assert_eq!(
            cx.opened_url().as_deref(),
            Some("https://contoso.sharepoint.com/sites/demo/beach.jpg"),
            "without a connection it goes to the browser"
        );
    }

    #[gpui_kit::test]
    fn an_ai_answer_says_so_and_opens_its_source(cx: &mut TestAppContext) {
        const CHAT: &str = "demo-chat-wiki-bot";
        cx.update(gpui_kit::init);
        let store = Arc::new(Store::open_in_memory().unwrap());
        crate::demo::seed(&store);
        let mode = Mode {
            demo: true,
            ..Default::default()
        };
        let (handle, app, view) = cx.update(|cx| {
            let app = cx.new(|_| {
                let mut state = AppState::new(store, mode);
                crate::demo::seed_directory(&mut state);
                state.sidebar = state.store.sidebar().unwrap();
                state.selection = Some(Selection::Chat(CHAT.into()));
                state
            });
            cx.set_global(crate::app_state::AppHandle(app.clone()));
            let shared = app.clone();
            let (handle, view) =
                gpui_kit::open_window(WindowOptions::default(), cx, |window, cx| {
                    cx.new(|cx| ConversationView::new(shared, window, cx))
                })
                .unwrap();
            (handle, app, view)
        });
        let mut visual = gpui_kit::VisualTestContext::from_window(handle, cx);
        visual.run_until_parked();
        assert!(
            visual
                .debug_bounds(crate::views::message_row::BOT_NOTES_TAG)
                .is_some()
        );
        let thumbs = visual
            .debug_bounds(crate::views::bot_feedback::FEEDBACK_TAG)
            .unwrap();
        let notes = visual
            .debug_bounds(crate::views::message_row::BOT_NOTES_TAG)
            .unwrap();
        assert!(
            (thumbs.left() - notes.left() + px(5.)).abs() < px(1.),
            "the thumbs start where the text starts: {thumbs:?} {notes:?}"
        );
        let first = visual.debug_bounds("suggested-replies/0").unwrap().center();
        visual.simulate_click(first, Modifiers::default());
        visual.run_until_parked();
        // The demo sends nothing and puts the text back.
        let text = view.read_with(&visual, |view, cx| {
            view.composer
                .read(cx)
                .unsent(cx)
                .map(|unsent| unsent.text())
        });
        assert_eq!(text.as_deref(), Some("Remind me on Wednesday"));
        app.update(&mut visual, |state, cx| {
            let mut ask = |number: u32| {
                let link = format!("teams-citation:{CHAT}|answer|{number}");
                state.open_citation(&link, Point::default(), cx);
                state
                    .citation_request
                    .take()
                    .map(|(citation, _)| citation.title)
            };
            assert_eq!(ask(1).as_deref(), Some("Release handbook"));
            assert_eq!(ask(3), None);
        });
    }

    #[gpui_kit::test]
    fn teams_suggests_answers_to_the_newest_message(cx: &mut TestAppContext) {
        const CHAT: &str = "demo-chat-mara";
        cx.update(gpui_kit::init);
        let store = Arc::new(Store::open_in_memory().unwrap());
        crate::demo::seed(&store);
        let newest = |store: &Store| store.messages(CHAT, None, 1).unwrap().pop().unwrap();
        let mut asked = newest(&store);
        asked.message_id = "asked".into();
        asked.sender_id = Some("demo-mara".into());
        asked.created_at += chrono::Duration::seconds(5);
        asked.edited_at = None;
        let mut messages = vec![asked.clone()];
        messages.extend((0..40).map(|index| {
            let mut older = asked.clone();
            older.message_id = format!("before-{index}");
            older.created_at -= chrono::Duration::seconds(60 + index);
            older
        }));
        store.upsert_messages(&messages).unwrap();
        let mode = Mode {
            demo: true,
            ..Default::default()
        };
        let (handle, app, view) = cx.update(|cx| {
            let app = cx.new(|_| {
                let mut state = AppState::new(store.clone(), mode);
                crate::demo::seed_directory(&mut state);
                state.sidebar = state.store.sidebar().unwrap();
                state.selection = Some(Selection::Chat(CHAT.into()));
                state
            });
            cx.set_global(crate::app_state::AppHandle(app.clone()));
            let shared = app.clone();
            let (handle, view) =
                gpui_kit::open_window(WindowOptions::default(), cx, |window, cx| {
                    cx.new(|cx| ConversationView::new(shared, window, cx))
                })
                .unwrap();
            (handle, app, view)
        });
        let mut visual = gpui_kit::VisualTestContext::from_window(handle, cx);
        visual.run_until_parked();
        assert!(visual.debug_bounds("suggested-replies").is_none());
        let suggest = |visual: &mut gpui_kit::VisualTestContext, message_id: &str| {
            let replies = crate::demo::suggested_answers(message_id);
            app.update(visual, |state, cx| {
                state.keep_suggested_replies(CHAT, replies, cx)
            });
            visual.run_until_parked();
        };
        suggest(&mut visual, "older");
        assert!(visual.debug_bounds("suggested-replies").is_none());
        suggest(&mut visual, "asked");
        assert!(visual.debug_bounds("suggested-replies/2").is_some());
        assert!(visual.debug_bounds("suggested-replies/3").is_none());

        let hidden = |visual: &gpui_kit::VisualTestContext| {
            view.read_with(visual, |view, _| view.suggestions_hidden.get())
        };
        assert_eq!(hidden(&visual), Some(false));
        let scroller = view.read_with(&visual, |view, _| view.scroller.clone());
        scroller.update(&mut visual, |scroller, cx| scroller.scroll_to_item(0, cx));
        visual.run_until_parked();
        assert_eq!(hidden(&visual), Some(true), "not beside older messages");
        scroller.update(&mut visual, |scroller, cx| scroller.scroll_to_end(cx));
        visual.run_until_parked();
        assert_eq!(hidden(&visual), Some(false));

        // The first one shares a file, the second one sends its text; the demo puts it back.
        let answer = visual.debug_bounds("suggested-replies/1").unwrap().center();
        visual.simulate_click(answer, Modifiers::default());
        visual.run_until_parked();
        let text = |visual: &gpui_kit::VisualTestContext| {
            view.read_with(visual, |view, cx| {
                let unsent = view.composer.read(cx).unsent(cx);
                unsent.map(|unsent| unsent.text()).unwrap_or_default()
            })
        };
        assert_eq!(text(&visual), "Yes, that works for me");

        handle
            .update(&mut visual, |_, window, cx| {
                view.update(cx, |view, cx| {
                    view.edit_suggested("asked", "Thanks!", window, cx)
                })
            })
            .unwrap();
        visual.run_until_parked();
        assert_eq!(text(&visual), "Yes, that works for me Thanks!");
        assert!(visual.debug_bounds("suggested-replies").is_none());
    }

    #[gpui_kit::test]
    fn a_chat_of_a_meeting_is_locked_outside_it(cx: &mut TestAppContext) {
        use store::ChatWriting;

        const CHAT: &str = "demo-chat-meeting-standup";
        cx.update(gpui_kit::init);
        let store = Arc::new(Store::open_in_memory().unwrap());
        crate::demo::seed(&store);
        let mode = Mode {
            demo: true,
            ..Default::default()
        };
        let (handle, app) = cx.update(|cx| {
            let app = cx.new(|_| {
                let mut state = AppState::new(store, mode);
                state.sidebar = state.store.sidebar().unwrap();
                state.selection = Some(Selection::Chat(CHAT.into()));
                state
            });
            let shared = app.clone();
            let (handle, _) = gpui_kit::open_window(WindowOptions::default(), cx, |window, cx| {
                cx.new(|cx| ConversationView::new(shared, window, cx))
            })
            .unwrap();
            (handle, app)
        });
        let mut visual = gpui_kit::VisualTestContext::from_window(handle, cx);
        let mut locked = |writing: ChatWriting, running: bool| {
            app.update(&mut visual, |state, cx| {
                for chat in &mut state.sidebar.chats {
                    chat.writing = Some(writing);
                }
                state.live_meetings.clear();
                if running {
                    state.demo_live_meetings();
                }
                cx.emit(AppEvent::LiveMeeting);
            });
            visual.run_until_parked();
            visual
                .debug_bounds(super::channel_lock::CHANNEL_LOCK_TAG)
                .is_some()
        };
        assert!(!locked(ChatWriting::Open, false));
        assert!(locked(ChatWriting::Off, true));
        assert!(locked(ChatWriting::NotMember, false));
        assert!(locked(ChatWriting::DuringMeeting, false));
        assert!(!locked(ChatWriting::DuringMeeting, true));
    }

    #[gpui_kit::test]
    fn a_locked_channel_says_why_nobody_can_write(cx: &mut TestAppContext) {
        use store::{ChannelAccess, ChannelLock};

        const CHANNEL: &str = "demo-channel-1-1";
        cx.update(gpui_kit::init);
        let store = Arc::new(Store::open_in_memory().unwrap());
        crate::demo::seed(&store);
        let mode = Mode {
            demo: true,
            ..Default::default()
        };
        let (handle, app, view) = cx.update(|cx| {
            let app = cx.new(|_| {
                let mut state = AppState::new(store, mode);
                crate::demo::seed_directory(&mut state);
                state.sidebar = state.store.sidebar().unwrap();
                state.selection = Some(Selection::Channel(CHANNEL.into()));
                state
            });
            let shared = app.clone();
            let (handle, view) =
                gpui_kit::open_window(WindowOptions::default(), cx, |window, cx| {
                    cx.new(|cx| ConversationView::new(shared, window, cx))
                })
                .unwrap();
            (handle, app, view)
        });
        let mut visual = gpui_kit::VisualTestContext::from_window(handle, cx);
        let shown = |visual: &mut gpui_kit::VisualTestContext| {
            visual.run_until_parked();
            [
                visual.debug_bounds(super::channel_lock::CHANNEL_LOCK_TAG),
                visual.debug_bounds(crate::views::post_card::POST_LOCK_TAG),
            ]
            .map(|bounds| bounds.is_some())
        };
        assert_eq!(shown(&mut visual), [false, false]);
        app.update(&mut visual, |state, cx| {
            for team in &mut state.sidebar.teams {
                team.access.insert(
                    CHANNEL.into(),
                    ChannelAccess {
                        can_leave: false,
                        change_tabs: false,
                        post_lock: Some(ChannelLock::Moderated),
                        reply_lock: Some(ChannelLock::Moderated),
                    },
                );
            }
            cx.notify();
        });
        view.update(&mut visual, |_, cx| cx.notify());
        assert_eq!(shown(&mut visual), [true, true]);
        assert!(!view.read_with(&visual, |view, cx| view.takes_dropped_files(cx)));
    }

    #[gpui_kit::test]
    fn a_chat_request_is_a_page_until_it_is_accepted(cx: &mut TestAppContext) {
        const CHAT: &str = "demo-chat-mara";
        cx.update(gpui_kit::init);
        let store = Arc::new(Store::open_in_memory().unwrap());
        crate::demo::seed(&store);
        let mut chat = store.chat(CHAT).unwrap().unwrap();
        chat.request = Some(true);
        store.upsert_chats(&[chat]).unwrap();
        let mode = Mode {
            demo: true,
            ..Default::default()
        };
        let (handle, app, view) = cx.update(|cx| {
            let app = cx.new(|_| {
                let mut state = AppState::new(store.clone(), mode);
                crate::demo::seed_directory(&mut state);
                state.selection = Some(Selection::Chat(CHAT.into()));
                state
            });
            let shared = app.clone();
            let (handle, view) =
                gpui_kit::open_window(WindowOptions::default(), cx, |window, cx| {
                    cx.new(|cx| ConversationView::new(shared, window, cx))
                })
                .unwrap();
            (handle, app, view)
        });
        let draw = |cx: &mut TestAppContext| {
            cx.run_until_parked();
            cx.update_window(handle, |_, window, cx| window.render_frame(cx))
                .unwrap();
        };
        draw(cx);
        let request = view
            .read_with(cx, |view, cx| view.chat_request(cx))
            .unwrap();
        assert!(view.read_with(cx, |view, _| view.shows_request_page(&request)));
        assert!(!view.read_with(cx, |view, cx| view.can_upload_to_chat(cx)));
        view.update(cx, |view, cx| {
            view.mark_read(crate::read_state::ReadTrigger::Open, cx)
        });
        assert!(store.chat(CHAT).unwrap().unwrap().request == Some(true));

        view.update(cx, |view, _| view.previewed_request = Some(CHAT.into()));
        draw(cx);
        assert!(!view.read_with(cx, |view, _| view.shows_request_page(&request)));

        app.update(cx, |state, cx| state.accept_chat(CHAT, Some("mara"), cx));
        draw(cx);
        assert!(
            view.read_with(cx, |view, cx| view.chat_request(cx))
                .is_none()
        );
        assert!(view.read_with(cx, |view, cx| view.can_upload_to_chat(cx)));
    }

    #[gpui_kit::test]
    fn demo_draft_creates_a_chat_and_selects_it(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let store = Arc::new(Store::open_in_memory().unwrap());
        crate::demo::seed(&store);
        let mode = Mode {
            demo: true,
            read_only: false,
            demo_sync: None,
            ..Default::default()
        };
        let (handle, app, _view) = cx.update(|cx| {
            let app = cx.new(|_| {
                let mut state = AppState::new(store, mode);
                crate::demo::seed_directory(&mut state);
                state.selection = Some(crate::demo::first_selection());
                state
            });
            let shared = app.clone();
            let (handle, view) =
                gpui_kit::open_window(WindowOptions::default(), cx, |window, cx| {
                    cx.new(|cx| ConversationView::new(shared, window, cx))
                })
                .unwrap();
            (handle, app, view)
        });
        cx.update(|cx| app.update(cx, |state, cx| state.start_new_chat(cx)));
        let step = |cx: &mut TestAppContext, run: fn(&mut gpui_kit::Window, &mut gpui_kit::App)| {
            cx.update_window(handle, move |_, window, cx| {
                run(window, cx);
                window.render_frame(cx);
            })
            .unwrap();
        };
        step(cx, |window, cx| window.render_frame(cx));
        step(cx, |window, cx| window.input("lea", cx));
        step(cx, |window, cx| window.press("enter", cx));
        step(cx, |window, cx| window.press("enter", cx));
        step(cx, |window, cx| window.input("Hello Lea", cx));
        step(cx, |window, cx| window.press("enter", cx));
        cx.update(|cx| {
            let state = app.read(cx);
            assert!(!state.new_chat);
            assert_eq!(
                state.selection,
                Some(Selection::Chat("demo-chat-new-1".to_owned()))
            );
            let chat = state
                .sidebar
                .chats
                .iter()
                .find(|chat| chat.id == "demo-chat-new-1")
                .expect("new chat in the sidebar");
            assert_eq!(chat.last_message_preview.as_deref(), Some("Hello Lea"));
        });
    }

    #[gpui_kit::test]
    fn a_link_with_people_a_name_and_a_text_prepares_a_new_chat(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let store = Arc::new(Store::open_in_memory().unwrap());
        crate::demo::seed(&store);
        let mode = Mode {
            demo: true,
            ..Default::default()
        };
        let (app, view) = cx.update(|cx| {
            let app = cx.new(|_| {
                let mut state = AppState::new(store, mode);
                crate::demo::seed_directory(&mut state);
                state.selection = Some(crate::demo::first_selection());
                state
            });
            let shared = app.clone();
            let (_, view) = gpui_kit::open_window(WindowOptions::default(), cx, |window, cx| {
                cx.new(|cx| ConversationView::new(shared, window, cx))
            })
            .unwrap();
            (app, view)
        });
        let open = |cx: &mut TestAppContext, query: &str| {
            let link = format!("https://teams.microsoft.com/l/chat/0/0?users={query}");
            cx.update(|cx| {
                assert!(app.update(cx, |state, cx| state.open_clicked_link(&link, cx)));
            });
            cx.run_until_parked();
            view.read_with(cx, |view, cx| {
                let draft = view.draft.read(cx);
                let names: Vec<_> = draft.chips().iter().map(|pick| pick.name.clone()).collect();
                let unsent = view.composer.read(cx).unsent(cx);
                let text = unsent.map(|unsent| unsent.text().to_owned());
                (names, draft.group_name(cx), text, view.conversation_id())
            })
        };
        let pair = "mara.lindqvist@example.com,jonas.ortega@example.com";
        let (names, name, text, chat) = open(cx, &format!("{pair}&topicName=Plan&message=Hi"));
        assert_eq!(names, ["Mara Lindqvist", "Jonas Ortega"]);
        assert_eq!((name.as_str(), text.as_deref()), ("Plan", Some("Hi")));
        assert_eq!(chat, None);

        let (names, _, text, chat) = open(cx, "mara.lindqvist@example.com&message=Lunch");
        assert_eq!(names, ["Mara Lindqvist"]);
        assert_eq!(text.as_deref(), Some("Lunch"));
        assert!(chat.is_some(), "the chat with that person");

        app.update(cx, |state, cx| {
            state.select(crate::demo::first_selection(), cx)
        });
        cx.run_until_parked();
        let (.., text, _) = open(cx, "mara.lindqvist@example.com&message=Dinner");
        assert_eq!(
            text.as_deref(),
            Some("Dinner"),
            "not the unsent earlier link"
        );

        let (.., text, _) = open(cx, &format!("{pair}&message=Hello"));
        assert_eq!(text.as_deref(), Some("Hello"));
        view.update(cx, |view, _| view.link_text = None);
        let (.., text, _) = open(cx, &format!("{pair}&message=Bye"));
        assert_eq!(text.as_deref(), Some("Hello"), "a text of the user stays");

        let (names, ..) = open(cx, "mara.lindqvist@example.com");
        assert!(names.is_empty());
        assert!(app.read_with(cx, |state, _| !state.new_chat && state.selection.is_some()));
    }

    #[gpui_kit::test]
    fn a_window_built_during_a_new_chat_shows_it(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let store = Arc::new(Store::open_in_memory().unwrap());
        crate::demo::seed(&store);
        let selection = crate::demo::first_selection();
        let person = |id: &str, name: &str| store::MemberRecord {
            user_id: Some(id.to_owned()),
            display_name: name.to_owned(),
        };
        let people = vec![person("a", "Ada"), person("b", "Ben")];
        let mode = Mode {
            demo: true,
            ..Default::default()
        };
        cx.update(|cx| {
            let app = cx.new(|_| {
                let mut state = AppState::new(store, mode);
                state.selection = Some(selection.clone());
                state.new_chat = true;
                state.new_chat_start.people = people;
                state
            });
            let (_, view) = gpui_kit::open_window(WindowOptions::default(), cx, |window, cx| {
                cx.new(|cx| ConversationView::new(app, window, cx))
            })
            .unwrap();
            let view = view.read(cx);
            assert!(view.conversation_id().is_none());
            assert_eq!(view.drafted_people(cx).unwrap(), ["Ada", "Ben"]);
        });
    }

    #[gpui_kit::test]
    fn escape_closes_the_draft_and_keeps_the_selection(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let store = Arc::new(Store::open_in_memory().unwrap());
        crate::demo::seed(&store);
        let mode = Mode {
            demo: true,
            read_only: false,
            demo_sync: None,
            ..Default::default()
        };
        let (handle, app) = cx.update(|cx| {
            let app = cx.new(|_| {
                let mut state = AppState::new(store, mode);
                crate::demo::seed_directory(&mut state);
                state.selection = Some(crate::demo::first_selection());
                state
            });
            let shared = app.clone();
            let (handle, _) = gpui_kit::open_window(WindowOptions::default(), cx, |window, cx| {
                cx.new(|cx| ConversationView::new(shared, window, cx))
            })
            .unwrap();
            (handle, app)
        });
        cx.update(|cx| app.update(cx, |state, cx| state.start_new_chat(cx)));
        cx.update_window(handle, |_, window, cx| {
            window.render_frame(cx);
            window.press("escape", cx);
            window.render_frame(cx);
            window.press("escape", cx);
            window.render_frame(cx);
        })
        .unwrap();
        cx.update(|cx| {
            let state = app.read(cx);
            assert!(!state.new_chat);
            assert_eq!(state.selection, Some(crate::demo::first_selection()));
        });
    }

    #[test]
    fn the_typing_bubble_follows_the_last_row_and_sticks_above_the_composer() {
        use gpui_kit::{Bounds, point, px, size};
        let timeline = Bounds::new(point(px(0.), px(100.)), size(px(800.), px(600.)));
        let row_ending_at = |bottom: f32| {
            Some(Bounds::new(
                point(px(0.), px(bottom - 50.)),
                size(px(800.), px(50.)),
            ))
        };
        assert_eq!(
            typing_bottom_offset(Some(timeline), row_ending_at(400.), 8.),
            256.
        );
        assert_eq!(
            typing_bottom_offset(Some(timeline), row_ending_at(900.), 8.),
            8.
        );
        assert_eq!(typing_bottom_offset(Some(timeline), None, 13.), 13.);
    }

    #[test]
    fn no_access_is_a_roster_denial_and_other_errors_still_refresh() {
        assert!(ConversationView::denies_access(&teams_core::Error::Graph(
            graph::Error::NotAMember
        )));
        assert!(!ConversationView::denies_access(
            &teams_core::Error::Unsupported("refresh")
        ));
    }

    const PAIR: &str = "19:ann_bob@unq.gbl.spaces";

    fn missing_thread() -> teams_core::Error {
        let body = serde_json::json!({"message":r#"{"subCode":"LocationLookupFailed"}"#});
        chatsvc::Error::Session(session::Error::api(404, "chatsvc", body)).into()
    }

    fn with_empty_one_on_one(
        cx: &mut TestAppContext,
        test: impl FnOnce(&mut ConversationView, &mut gpui_kit::Context<ConversationView>),
    ) {
        cx.update(gpui_kit::init);
        let store = Arc::new(Store::open_in_memory().unwrap());
        let app = cx.new(|_| AppState::new(store, Mode::default()));
        let view = cx.update(|cx| {
            gpui_kit::open_window(WindowOptions::default(), cx, |window, cx| {
                cx.new(|cx| {
                    ConversationView::popped_out(
                        app.clone(),
                        Selection::Chat(PAIR.into()),
                        None,
                        window,
                        cx,
                    )
                })
            })
            .unwrap()
            .1
        });
        cx.run_until_parked();
        // Enable paging only during the assertions, not during open or deferred rendering.
        view.update(cx, |view, cx| {
            app.update(cx, |state, _| {
                state.engine = Some(crate::app_state::test_engine(state.store.clone()));
            });
            test(view, cx);
            app.update(cx, |state, _| state.engine = None);
        });
    }

    #[gpui_kit::test]
    fn missing_one_on_one_settles_only_with_an_empty_cache(cx: &mut TestAppContext) {
        with_empty_one_on_one(cx, |view, cx| {
            let sync = &mut view.current.as_mut().unwrap().sync;
            sync.messages = true;
            sync.receipts = true;
            sync.empty_cache = true;
            view.finish_fetch(view.sync_generation, Ok(Err(missing_thread())), cx);
            view.rebuild(false, cx);
            let current = view.current.as_ref().unwrap();
            assert_eq!(current.quiet_retries, 0);
            assert!(!current.sync.running());
            assert!(!current.sync.failed);
            assert!(view.notice.is_none());
            assert!(matches!(view.rows.borrow().as_slice(), [Row::Start(_)]));
            view.request_older(cx);
            assert!(!view.current.as_ref().unwrap().loading_older);
            assert!(view.app.read(cx).store.sync_state(PAIR).unwrap().is_none());

            view.finish_fetch(view.sync_generation, Ok(Ok(())), cx);
            view.rebuild(false, cx);
            assert!(matches!(view.rows.borrow().as_slice(), [Row::LoadOlder]));

            view.current.as_mut().unwrap().sync.empty_cache = false;
            view.finish_fetch(view.sync_generation, Ok(Err(missing_thread())), cx);
            assert_eq!(view.current.as_ref().unwrap().quiet_retries, 1);
        });
    }

    #[gpui_kit::test]
    fn missing_one_on_one_ends_older_paging_without_a_retry(cx: &mut TestAppContext) {
        with_empty_one_on_one(cx, |view, cx| {
            let request_id = view
                .current
                .as_ref()
                .map_or(0, |current| current.older_request_id);
            view.finish_older(
                PAIR,
                request_id,
                Ok(Err(teams_core::Error::Unsupported("offline"))),
                cx,
            );
            assert!(view.notice.is_some());
            assert!(matches!(view.rows.borrow().as_slice(), [Row::LoadOlder]));

            view.finish_older(PAIR, request_id, Ok(Err(missing_thread())), cx);
            let current = view.current.as_ref().unwrap();
            assert!(!current.has_older);
            assert!(current.older_retry_at.is_none());
            assert!(view.notice.is_none());
            assert!(matches!(view.rows.borrow().as_slice(), [Row::Start(_)]));
            assert!(view.app.read(cx).store.sync_state(PAIR).unwrap().is_none());

            view.finish_older(
                PAIR,
                request_id,
                Ok(Err(teams_core::Error::Unsupported("offline"))),
                cx,
            );
            assert!(view.notice.is_none());
            assert!(view.current.as_ref().unwrap().older_retry_at.is_none());

            view.app
                .read(cx)
                .store
                .upsert_messages(&[store::MessageRecord {
                    conversation_id: PAIR.into(),
                    message_id: "first".into(),
                    body_html: "<p>hello</p>".into(),
                    ..Default::default()
                }])
                .unwrap();
            view.rebuild(false, cx);
            assert!(matches!(view.rows.borrow().first(), Some(Row::LoadOlder)));
            view.finish_older(PAIR, request_id, Ok(Err(missing_thread())), cx);
            assert!(view.notice.is_some());
            assert!(view.current.as_ref().unwrap().older_retry_at.is_some());
        });
    }

    #[gpui_kit::test]
    fn channel_meeting_chat_reads_and_sends_in_the_anchored_thread(cx: &mut TestAppContext) {
        use crate::call::{ActiveCall, CallModel};
        use store::OutboxTarget;

        cx.update(gpui_kit::init);
        let store = Arc::new(Store::open_in_memory().unwrap());
        crate::demo::seed(&store);
        let channel = "demo-channel-1-1";
        let (handle, _control) = calling::call_channel();
        let mut call = ActiveCall::new(
            1,
            CallModel::meeting("Design review", false),
            handle.commands,
            Some(channel.into()),
            handle.video,
        );
        call.chat_open = true;
        call.meeting_target = Some(calling::MeetingTarget {
            thread_id: channel.into(),
            message_id: Some("meet-1".into()),
            tenant_id: "tenant".into(),
            organizer_id: "organizer".into(),
            meeting_data: None,
        });
        let open = |app: &gpui_kit::Entity<AppState>, cx: &mut gpui_kit::App| {
            let chat = CallChat::from_state(app.read(cx)).unwrap();
            gpui_kit::open_window(WindowOptions::default(), cx, |window, cx| {
                cx.new(|cx| ConversationView::for_call(app.clone(), &chat, window, cx))
            })
            .unwrap()
            .1
        };
        let (app, view) = cx.update(|cx| {
            let app = cx.new(|_| {
                let mut state = AppState::new(store, Mode::default());
                state.call = Some(call);
                state
            });
            app.update(cx, |state, cx| {
                state.jump_to_message(Selection::Channel(channel.into()), "t1".into(), cx);
            });
            let view = open(&app, cx);
            (app, view)
        });
        cx.run_until_parked();
        cx.update(|cx| {
            assert!(app.read(cx).pending_jump.is_some());
            assert_eq!(
                view.read(cx).outbox_route(None),
                (OutboxTarget::Thread, Some("meet-1".into()))
            );
            assert!(
                view.read(cx)
                    .rows
                    .borrow()
                    .iter()
                    .any(|row| row.key() == "meet-1-r1")
            );
            view.update(cx, |view, cx| view.jump_to_message(channel, "t1", cx));
            assert_eq!(view.read(cx).open_thread_root().as_deref(), Some("meet-1"));

            app.update(cx, |state, _| {
                let call = state.call.as_mut().unwrap();
                call.meeting_target.as_mut().unwrap().message_id = None;
            });
            assert!(CallChat::from_state(app.read(cx)).is_none());
            app.update(cx, |state, _| {
                state.call.as_mut().unwrap().model.meeting_chat =
                    Some("19:meeting_other@thread.v2".into());
            });
            let separate = open(&app, cx);
            assert_eq!(
                separate.read(cx).outbox_route(None),
                (OutboxTarget::Flat, None)
            );
        });
    }

    #[gpui_kit::test]
    fn channel_meeting_reply_keeps_user_mentions_on_edit_submit(cx: &mut TestAppContext) {
        assert_channel_reply_edit_mentions(cx, true);
    }

    #[gpui_kit::test]
    fn main_window_channel_reply_keeps_user_mentions_on_edit_submit(cx: &mut TestAppContext) {
        assert_channel_reply_edit_mentions(cx, false);
    }

    fn assert_channel_reply_edit_mentions(cx: &mut TestAppContext, in_meeting: bool) {
        let outgoing = edit_channel_reply(cx, in_meeting, |window, cx| {
            window.press("home", cx);
            window.input("@Ada ", cx);
        });
        let (html, placed) = teams_core::apply_mentions(&outgoing.html(), &outgoing.mentions);
        assert_eq!(
            html,
            r#"<p>@Ada @Ada asked <at id="0">Ada</at> and @Bo asked <at id="1">Bo</at></p>"#
        );
        assert_eq!(placed.len(), 2);
        for (id, user) in ["U1", "U2"].into_iter().enumerate() {
            assert_eq!(placed[id].id, id as u32);
            assert_eq!(
                placed[id].target,
                graph::MentionTarget::User {
                    user_id: user.into()
                }
            );
        }
    }

    #[gpui_kit::test]
    fn deleting_a_channel_reply_mention_leaves_the_literal_name_alone(cx: &mut TestAppContext) {
        let outgoing = edit_channel_reply(cx, false, |window, cx| {
            window.press("end", cx);
            window.press("backspace", cx);
        });
        let (html, placed) = teams_core::apply_mentions(&outgoing.html(), &outgoing.mentions);
        assert_eq!(
            html,
            r#"<p>@Ada asked <at id="0">Ada</at> and @Bo asked</p>"#
        );
        assert_eq!(outgoing.mentions.len(), 1);
        assert_eq!(placed.len(), 1);
        assert_eq!(
            placed[0].target,
            teams_core::MentionInput::user("U1", "Ada").target
        );
    }

    fn edit_channel_reply(
        cx: &mut TestAppContext,
        in_meeting: bool,
        edit: impl FnOnce(&mut gpui_kit::Window, &mut gpui_kit::App),
    ) -> Box<super::Outgoing> {
        cx.update(gpui_kit::init);
        let store = Arc::new(Store::open_in_memory().unwrap());
        crate::demo::seed(&store);
        let channel = "demo-channel-1-1";
        let mut reply = store
            .messages_by_id(channel, &["meet-1-r1".into()])
            .unwrap()
            .remove("meet-1-r1")
            .unwrap();
        reply.message_id = "my-meeting-reply".into();
        reply.sender_id = Some(crate::demo::DEMO_USER_ID.into());
        reply.body_html =
            r#"<p>@Ada asked <at id="0">Ada</at> and @Bo asked <at id="1">Bo</at></p>"#.into();
        reply.mentions_json = r#"[
            {"user_id":"U1","name":"Ada","id":0,"target_id":"U1"},
            {"user_id":"U2","name":"Bo","id":1,"target_id":"U2"}
        ]"#
        .into();
        store.upsert_messages(&[reply]).unwrap();

        let submitted = std::rc::Rc::new(std::cell::Cell::new(None));
        let _subscription = cx.update(|cx| {
            let chat = CallChat {
                selection: Selection::Channel(channel.into()),
                thread_root: Some("meet-1".into()),
            };
            let app = cx.new(|_| {
                let mut state = AppState::new(
                    store,
                    Mode {
                        demo: true,
                        ..Default::default()
                    },
                );
                state.selection = Some(chat.selection.clone());
                state
            });
            let (handle, view) =
                gpui_kit::open_window(WindowOptions::default(), cx, |window, cx| {
                    cx.new(|cx| {
                        if in_meeting {
                            ConversationView::for_call(app, &chat, window, cx)
                        } else {
                            ConversationView::new(app, window, cx)
                        }
                    })
                })
                .unwrap();
            let composer = view.read(cx).composer.clone();
            let saved = submitted.clone();
            let subscription = cx.subscribe(&composer, move |_, event, _| {
                if let super::ComposerEvent::Submit(outgoing) = event {
                    assert_eq!(
                        outgoing.edit.as_ref().unwrap().message_id,
                        "my-meeting-reply"
                    );
                    saved.set(Some(outgoing.clone()));
                }
            });
            cx.update_window(handle, |_, window, cx| {
                view.update(cx, |view, cx| {
                    if !in_meeting {
                        view.open_thread("meet-1".into(), window, cx);
                    }
                    view.begin_edit("my-meeting-reply", window, cx)
                });
                window.render_frame(cx);
                edit(window, cx);
                composer.update(cx, |composer, cx| composer.submit_current(window, cx));
            })
            .unwrap();
            subscription
        });
        submitted.take().expect("channel reply edit submitted")
    }

    #[gpui_kit::test]
    fn a_reply_in_a_threads_channel_never_overwrites_the_post_being_edited(
        cx: &mut TestAppContext,
    ) {
        cx.update(gpui_kit::init);
        let store = Arc::new(Store::open_in_memory().unwrap());
        crate::demo::seed(&store);
        let channel = "demo-channel-1-2";
        let posts: Vec<_> = store
            .messages(channel, None, 50)
            .unwrap()
            .into_iter()
            .filter(|post| post.reply_to_id.is_none())
            .collect();
        let is_own = |post: &&store::MessageRecord| {
            post.sender_id.as_deref() == Some(crate::demo::DEMO_USER_ID)
        };
        let own = posts.iter().find(is_own).unwrap().message_id.clone();
        let other = posts.iter().find(|post| !is_own(post)).unwrap();
        let other = other.message_id.clone();
        cx.update(|cx| {
            let app = cx.new(|_| {
                let mut state = AppState::new(
                    store,
                    Mode {
                        demo: true,
                        ..Default::default()
                    },
                );
                state.sidebar.teams = state.store.sidebar().unwrap().teams;
                state.selection = Some(Selection::Channel(channel.into()));
                state
            });
            let (handle, view) =
                gpui_kit::open_window(WindowOptions::default(), cx, |window, cx| {
                    cx.new(|cx| ConversationView::new(app, window, cx))
                })
                .unwrap();
            cx.update_window(handle, |_, window, cx| {
                view.update(cx, |view, cx| {
                    assert_eq!(view.channel_kind(cx), super::ChannelKind::Threads);
                    view.begin_edit(&own, window, cx);
                    assert!(view.composer.read(cx).is_editing());
                    view.open_reply_editor(other.clone(), None, window, cx);
                    assert!(!view.composer.read(cx).is_editing());
                    assert_eq!(view.open_thread_root(), Some(other.clone()));

                    view.back_to_threads(cx);
                    view.begin_edit(&own, window, cx);
                    view.open_thread(other, window, cx);
                    assert!(!view.composer.read(cx).is_editing(), "from the button");
                });
            })
            .unwrap();
        });
    }

    #[gpui_kit::test]
    fn editing_a_channel_post_keeps_its_mentions(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let store = Arc::new(Store::open_in_memory().unwrap());
        crate::demo::seed(&store);
        let channel = "demo-channel-1-1";
        let mut post = store
            .messages_by_id(channel, &["t1".into()])
            .unwrap()
            .remove("t1")
            .unwrap();
        post.message_id = "my-channel-post".into();
        post.sender_id = Some(crate::demo::DEMO_USER_ID.into());
        post.reply_to_id = None;
        post.subject = Some("Release plan".into());
        post.body_html = r#"<p>Ask <at id="0">Ada</at> in <at id="1">General</at></p>"#.into();
        post.mentions_json = r#"[
            {"user_id":"U1","name":"Ada","id":0,"target_id":"U1"},
            {"user_id":null,"name":"General","id":1,"target_id":"19:channel","group":true,"group_kind":"channel"}
        ]"#
        .into();
        store.upsert_messages(&[post]).unwrap();

        let submitted = std::rc::Rc::new(std::cell::Cell::new(None));
        let _subscription = cx.update(|cx| {
            let app = cx.new(|_| {
                let mut state = AppState::new(
                    store,
                    Mode {
                        demo: true,
                        ..Default::default()
                    },
                );
                state.selection = Some(Selection::Channel(channel.into()));
                state
            });
            let (handle, view) =
                gpui_kit::open_window(WindowOptions::default(), cx, |window, cx| {
                    cx.new(|cx| ConversationView::new(app, window, cx))
                })
                .unwrap();
            let composer = view.read(cx).composer.clone();
            let saved = submitted.clone();
            let subscription = cx.subscribe(&composer, move |_, event, _| {
                if let super::ComposerEvent::Submit(outgoing) = event {
                    assert_eq!(
                        outgoing.edit.as_ref().unwrap().message_id,
                        "my-channel-post"
                    );
                    saved.set(Some(outgoing.clone()));
                }
            });
            cx.update_window(handle, |_, window, cx| {
                view.update(cx, |view, cx| {
                    view.begin_edit("my-channel-post", window, cx)
                });
                window.render_frame(cx);
                window.press("end", cx);
                window.input(" again", cx);
                view.update(cx, |view, cx| {
                    view.begin_edit("my-channel-post", window, cx)
                });
                composer.update(cx, |composer, cx| composer.submit_current(window, cx));
            })
            .unwrap();
            subscription
        });
        let outgoing = submitted.take().expect("channel post edit submitted");
        assert_eq!(outgoing.subject.as_deref(), Some("Release plan"));
        let (html, placed) = teams_core::apply_mentions(&outgoing.html(), &outgoing.mentions);
        assert_eq!(
            html,
            r#"<p>Ask <at id="0">Ada</at> in <at id="1">General</at> again</p>"#
        );
        assert_eq!(placed.len(), 2);
        assert_eq!(
            placed[0].target,
            graph::MentionTarget::User {
                user_id: "U1".into()
            }
        );
        assert_eq!(
            placed[1].target,
            graph::MentionTarget::Channel {
                channel_id: "19:channel".into()
            }
        );
    }

    #[gpui_kit::test]
    fn a_marked_chat_is_read_when_a_saved_message_opens_it(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let store = Arc::new(Store::open_in_memory().unwrap());
        crate::demo::seed(&store);
        let chat = "demo-chat-mara";
        cx.update(|cx| {
            let app = cx.new(|cx| {
                let mut state = AppState::new(store.clone(), Mode::default());
                state.engine = Some(crate::app_state::test_engine(store.clone()));
                state.reload_sidebar(cx);
                state.mark_chat_unread(chat, cx);
                state
            });
            let selection = Selection::Chat(chat.into());
            let (shared, opened) = (app.clone(), selection.clone());
            let (handle, view) =
                gpui_kit::open_window(WindowOptions::default(), cx, |window, cx| {
                    cx.new(|cx| ConversationView::for_saved(shared, opened, window, cx))
                })
                .unwrap();
            assert!(!app.read(cx).keeps_unread(chat), "opened");

            app.update(cx, |state, cx| state.mark_chat_unread(chat, cx));
            assert!(app.read(cx).keeps_unread(chat), "marked while it is open");
            cx.update_window(handle, |_, window, cx| {
                view.update(cx, |view, cx| {
                    view.show_saved_message(selection, "m1", "", window, cx)
                });
            })
            .unwrap();
            assert!(!app.read(cx).keeps_unread(chat), "opened again");
        });
    }

    #[gpui_kit::test]
    fn a_reply_ends_the_mark_as_unread_of_the_open_chat(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let store = Arc::new(Store::open_in_memory().unwrap());
        crate::demo::seed(&store);
        let chat = "demo-chat-mara";
        let app = cx.update(|cx| {
            let app = cx.new(|cx| {
                let mut state = AppState::new(store.clone(), Mode::default());
                state.engine = Some(crate::app_state::test_engine(store.clone()));
                state.reload_sidebar(cx);
                state.selection = Some(Selection::Chat(chat.into()));
                state
            });
            let shared = app.clone();
            let (handle, view) =
                gpui_kit::open_window(WindowOptions::default(), cx, |window, cx| {
                    cx.new(|cx| ConversationView::new(shared, window, cx))
                })
                .unwrap();
            app.update(cx, |state, cx| state.mark_chat_unread(chat, cx));
            assert!(app.read(cx).keeps_unread(chat));
            cx.update_window(handle, |_, window, cx| {
                let composer = view.read(cx).composer.clone();
                composer.update(cx, |composer, cx| {
                    composer.set_text("done", window, cx);
                    composer.submit_current(window, cx);
                });
            })
            .unwrap();
            app
        });
        app.read_with(cx, |state, _| assert!(!state.keeps_unread(chat)));
    }

    #[gpui_kit::test]
    fn a_draft_changed_in_saved_shows_when_its_chat_comes_back(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let store = Arc::new(Store::open_in_memory().unwrap());
        crate::demo::seed(&store);
        let chat = Selection::Chat("demo-chat-1".into());
        let app = cx.update(|cx| {
            cx.new(|_| {
                let mut state = AppState::new(store.clone(), Mode::default());
                state.selection = Some(chat.clone());
                state
            })
        });
        let (main_window, main) = cx.update(|cx| {
            let app = app.clone();
            gpui_kit::open_window(WindowOptions::default(), cx, |window, cx| {
                cx.new(|cx| ConversationView::new(app, window, cx))
            })
            .unwrap()
        });
        let (saved_window, saved) = cx.update(|cx| {
            gpui_kit::open_window(WindowOptions::default(), cx, |window, cx| {
                cx.new(|cx| ConversationView::for_saved(app, chat, window, cx))
            })
            .unwrap()
        });
        // The chat list shows the same line for all these texts.
        let write_and_leave = |cx: &mut TestAppContext, in_saved: bool, text: &str| {
            let (window, view) = if in_saved {
                (saved_window, &saved)
            } else {
                (main_window, &main)
            };
            cx.update_window(window, |_, window, cx| {
                view.update(cx, |view, cx| {
                    view.set_composer_text(text, window, cx);
                    view.set_covered(true, cx);
                });
            })
            .unwrap();
            cx.run_until_parked();
        };
        let open_another_chat = |cx: &mut TestAppContext, in_saved: bool| {
            let (window, view) = if in_saved {
                (saved_window, &saved)
            } else {
                (main_window, &main)
            };
            let other = Selection::Chat("demo-chat-2".into());
            cx.update_window(window, |_, window, cx| {
                view.update(cx, |view, cx| view.open(other, window, cx));
            })
            .unwrap();
            cx.run_until_parked();
        };
        let stored = || {
            let record = store.draft("demo-chat-1").unwrap().unwrap();
            let draft = state::stored_outgoing::decode(&record.payload, &record.images);
            draft.unwrap().text().to_owned()
        };
        write_and_leave(cx, false, "Ship it on Friday");
        write_and_leave(cx, true, "Ship it\non Friday");

        main.update(cx, |main, cx| main.set_covered(false, cx));
        cx.run_until_parked();
        cx.update(|cx| {
            let composer = main.read(cx).composer.read(cx);
            assert_eq!(composer.unsent(cx).unwrap().text(), "Ship it\non Friday");
        });

        write_and_leave(cx, false, "Ship\nit on Friday");
        open_another_chat(cx, true);
        assert_eq!(stored(), "Ship\nit on Friday", "Saved had an older draft");
        let back = Selection::Chat("demo-chat-1".into());
        cx.update_window(saved_window, |_, window, cx| {
            saved.update(cx, |saved, cx| {
                saved.set_covered(false, cx);
                saved.open(back, window, cx);
            });
        })
        .unwrap();
        write_and_leave(cx, true, "Ship it on\nFriday");
        open_another_chat(cx, false);
        assert_eq!(
            stored(),
            "Ship it on\nFriday",
            "the chat had an older draft"
        );
    }

    #[gpui_kit::test]
    fn editing_a_chat_message_keeps_a_shared_contact(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let store = Arc::new(Store::open_in_memory().unwrap());
        crate::demo::seed(&store);
        let chat = "demo-chat-mara";
        let mut message = store.messages(chat, None, 1).unwrap().remove(0);
        message.message_id = "my-message".into();
        message.sender_id = Some(crate::demo::DEMO_USER_ID.into());
        message.body_html = r#"<p>Ask <at id="0">Ada</at></p>"#.into();
        message.mentions_json =
            r#"[{"user_id":"U1","name":"Ada","id":0,"target_id":"U1","shared_contact":true}]"#
                .into();
        store.upsert_messages(&[message]).unwrap();

        let submitted = std::rc::Rc::new(std::cell::Cell::new(None));
        let _subscription = cx.update(|cx| {
            let app = cx.new(|_| {
                let mut state = AppState::new(store, Mode::default());
                state.directory.me = crate::data::me(&state.store);
                state.selection = Some(Selection::Chat(chat.into()));
                state
            });
            let (handle, view) =
                gpui_kit::open_window(WindowOptions::default(), cx, |window, cx| {
                    cx.new(|cx| ConversationView::new(app, window, cx))
                })
                .unwrap();
            let composer = view.read(cx).composer.clone();
            let saved = submitted.clone();
            let subscription = cx.subscribe(&composer, move |_, event, _| {
                if let super::ComposerEvent::Submit(outgoing) = event {
                    saved.set(Some(outgoing.clone()));
                }
            });
            cx.update_window(handle, |_, window, cx| {
                view.update(cx, |view, cx| view.begin_edit("my-message", window, cx));
                window.render_frame(cx);
                window.press("end", cx);
                window.input(" today", cx);
                composer.update(cx, |composer, cx| composer.submit_current(window, cx));
            })
            .unwrap();
            subscription
        });
        let outgoing = submitted.take().expect("chat edit submitted");
        let (html, placed) = teams_core::apply_mentions(&outgoing.html(), &outgoing.mentions);
        assert_eq!(html, r#"<p>Ask <at id="0">Ada</at> today</p>"#);
        assert_eq!(
            placed[0].target,
            graph::MentionTarget::Contact {
                user_id: "U1".into()
            }
        );
    }

    #[gpui_kit::test]
    fn editing_a_channel_meeting_post_keeps_its_mentions(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let store = Arc::new(Store::open_in_memory().unwrap());
        crate::demo::seed(&store);
        let channel = "demo-channel-1-1";
        let mut post = store
            .messages_by_id(channel, &["meet-1".into()])
            .unwrap()
            .remove("meet-1")
            .unwrap();
        post.sender_id = Some(crate::demo::DEMO_USER_ID.into());
        post.reply_to_id = None;
        post.subject = Some("Standup notes".into());
        post.body_html = r#"<p>Ask <at id="0">Ada</at> in <at id="1">General</at></p>"#.into();
        post.mentions_json = r#"[
            {"user_id":"U1","name":"Ada","id":0,"target_id":"U1"},
            {"user_id":null,"name":"General","id":1,"target_id":"19:channel","group":true,"group_kind":"channel"}
        ]"#
        .into();
        store.upsert_messages(&[post]).unwrap();
        let saved_store = store.clone();

        let submitted = std::rc::Rc::new(std::cell::Cell::new(None));
        let _subscription = cx.update(|cx| {
            let chat = CallChat {
                selection: Selection::Channel(channel.into()),
                thread_root: Some("meet-1".into()),
            };
            let app = cx.new(|_| {
                let mut state = AppState::new(
                    store,
                    Mode {
                        demo: true,
                        ..Default::default()
                    },
                );
                state.selection = Some(chat.selection.clone());
                state
            });
            let (handle, view) =
                gpui_kit::open_window(WindowOptions::default(), cx, |window, cx| {
                    cx.new(|cx| ConversationView::for_call(app, &chat, window, cx))
                })
                .unwrap();
            let composer = view.read(cx).composer.clone();
            let saved = submitted.clone();
            let subscription = cx.subscribe(&composer, move |_, event, _| {
                if let super::ComposerEvent::Submit(outgoing) = event {
                    assert_eq!(outgoing.edit.as_ref().unwrap().message_id, "meet-1");
                    saved.set(Some(outgoing.clone()));
                }
            });
            cx.update_window(handle, |_, window, cx| {
                view.update(cx, |view, cx| view.begin_edit("meet-1", window, cx));
                window.render_frame(cx);
                composer.update(cx, |composer, cx| composer.submit_current(window, cx));
            })
            .unwrap();
            subscription
        });
        let outgoing = submitted
            .take()
            .expect("channel meeting post edit submitted");
        assert!(!outgoing.edit.as_ref().unwrap().post);
        assert!(outgoing.subject.is_none());
        assert_eq!(
            saved_store
                .messages_by_id(channel, &["meet-1".into()])
                .unwrap()
                .remove("meet-1")
                .unwrap()
                .subject
                .as_deref(),
            Some("Standup notes")
        );
        let (html, placed) = teams_core::apply_mentions(&outgoing.html(), &outgoing.mentions);
        assert_eq!(
            html,
            r#"<p>Ask <at id="0">Ada</at> in <at id="1">General</at></p>"#
        );
        assert_eq!(placed.len(), 2);
        assert_eq!(
            placed[0].target,
            graph::MentionTarget::User {
                user_id: "U1".into()
            }
        );
        assert_eq!(
            placed[1].target,
            graph::MentionTarget::Channel {
                channel_id: "19:channel".into()
            }
        );
    }

    const DRAFT_CHANNEL: &str = "demo-channel-1-1";

    fn view_of(
        cx: &mut TestAppContext,
        selection: Selection,
    ) -> (
        gpui_kit::AnyWindowHandle,
        gpui_kit::Entity<ConversationView>,
        Arc<Store>,
    ) {
        cx.update(gpui_kit::init);
        let store = Arc::new(Store::open_in_memory().unwrap());
        crate::demo::seed(&store);
        let (handle, view) = cx.update(|cx| {
            let app = cx.new(|_| {
                let mode = Mode {
                    demo: true,
                    ..Default::default()
                };
                let mut state = AppState::new(store.clone(), mode);
                state.selection = Some(selection);
                state
            });
            gpui_kit::open_window(WindowOptions::default(), cx, |window, cx| {
                cx.new(|cx| ConversationView::new(app, window, cx))
            })
            .unwrap()
        });
        cx.run_until_parked();
        (handle.into(), view, store)
    }

    /// Runs one user step, then returns the text in the message box and the thread it goes to.
    fn step(
        cx: &mut TestAppContext,
        handle: gpui_kit::AnyWindowHandle,
        view: &gpui_kit::Entity<ConversationView>,
        act: impl FnOnce(
            &mut ConversationView,
            &mut gpui_kit::Window,
            &mut gpui_kit::Context<ConversationView>,
        ),
    ) -> (Option<String>, Option<String>) {
        cx.update_window(handle, |_, window, cx| {
            view.update(cx, |view, cx| act(view, window, cx))
        })
        .unwrap();
        cx.run_until_parked();
        cx.update(|cx| {
            let view = view.read(cx);
            let unsent = view.composer.read(cx).unsent(cx);
            (
                unsent.map(|unsent| unsent.text().to_owned()),
                view.outbox_route(None).1,
            )
        })
    }

    fn holds(text: &str, thread: Option<&str>) -> (Option<String>, Option<String>) {
        let text = Some(text.to_owned()).filter(|text| !text.is_empty());
        (text, thread.map(str::to_owned))
    }

    const OWN_MESSAGE: &str = "my-sent-message";

    fn save_own_message(store: &Store, conversation_id: &str, subject: Option<&str>) {
        let own = store::MessageRecord {
            conversation_id: conversation_id.into(),
            message_id: OWN_MESSAGE.into(),
            sender_id: Some(crate::demo::DEMO_USER_ID.into()),
            created_at: chrono::Utc::now(),
            subject: subject.map(str::to_owned),
            body_html: "<p>sent before</p>".into(),
            mentions_json: "[]".into(),
            attachments_json: "[]".into(),
            ..Default::default()
        };
        store.upsert_messages(&[own]).unwrap();
    }

    #[gpui_kit::test]
    fn the_draft_comes_back_after_an_edit_that_could_not_be_sent(cx: &mut TestAppContext) {
        const CHAT: &str = "demo-chat-1";
        let (handle, view, store) = view_of(cx, Selection::Chat(CHAT.into()));
        save_own_message(&store, CHAT, None);
        let too_long = "a".repeat(100_000);
        for (connected, edited, notice) in [
            (true, too_long.as_str(), "message_too_large"),
            (false, "changed", "read_only_edit"),
        ] {
            for sends_again in [false, true] {
                let case = format!("connected: {connected}, sends again: {sends_again}");
                step(cx, handle, &view, |view, window, cx| {
                    view.app.update(cx, |state, _| state.mode.demo = connected);
                    view.set_composer_text("my draft", window, cx)
                });
                let refused = step(cx, handle, &view, |view, window, cx| {
                    view.begin_edit(OWN_MESSAGE, window, cx);
                    view.composer.update(cx, |composer, cx| {
                        composer.set_text(edited, window, cx);
                        composer.submit_current(window, cx);
                    });
                });
                assert_eq!(refused, holds("", None), "{case}");
                let back = step(cx, handle, &view, |view, window, cx| {
                    let said = crate::i18n::tr(&format!("conversation.notice.{notice}"));
                    assert_eq!(view.notice.take(), Some(said), "{case}");
                    view.app.update(cx, |state, _| state.mode.demo = true);
                    view.composer.update(cx, |composer, cx| {
                        assert!(composer.is_editing_message(OWN_MESSAGE), "{case}");
                        assert!(!composer.is_empty(cx), "the edited text, {case}");
                        if sends_again {
                            composer.set_text("shorter", window, cx);
                            composer.submit_current(window, cx);
                        } else {
                            composer.cancel_edit(window, cx);
                        }
                        composer.save_draft_now(cx);
                    });
                });
                assert_eq!(back, holds("my draft", None), "{case}");
                let stored = store.draft(CHAT).unwrap().expect("the stored draft");
                assert_eq!(stored.preview, "my draft", "{case}");
            }
        }
    }

    #[gpui_kit::test]
    fn the_draft_comes_back_after_a_scheduled_edit_that_could_not_be_sent(cx: &mut TestAppContext) {
        const CHAT: &str = "demo-chat-1";
        let (handle, view, _) = view_of(cx, Selection::Chat(CHAT.into()));
        let scheduled = teams_core::ScheduledDraft {
            id: "later".into(),
            client_message_id: "c1".into(),
            inner_thread_id: CHAT.into(),
            send_at: chrono::Utc::now() + chrono::Duration::days(1),
            html: "<p>see you tomorrow</p>".into(),
            properties: serde_json::json!({}),
            delivery_state: None,
        };
        let too_long = "a".repeat(100_000);
        for (case, edited, notice) in [
            ("too long", too_long.as_str(), "message_too_large"),
            ("sent meanwhile", "changed", "scheduled_edit_lost"),
            ("not connected", "changed", "read_only_nothing_changed"),
        ] {
            step(cx, handle, &view, |view, window, cx| {
                view.app.update(cx, |state, _| {
                    state.mode.demo = true;
                    state.scheduled = vec![scheduled.clone()];
                });
                view.set_composer_text("my draft", window, cx)
            });
            let refused = step(cx, handle, &view, |view, window, cx| {
                view.begin_scheduled_edit("later", window, cx);
                view.app.update(cx, |state, _| match case {
                    "sent meanwhile" => state.scheduled.clear(),
                    "not connected" => state.mode.demo = false,
                    _ => {}
                });
                view.composer.update(cx, |composer, cx| {
                    assert!(composer.is_editing(), "{case}");
                    composer.set_text(edited, window, cx);
                    composer.submit_current(window, cx);
                });
            });
            assert_eq!(refused, holds("", None), "{case}");
            let back = step(cx, handle, &view, |view, window, cx| {
                let said = crate::i18n::tr(&format!("conversation.notice.{notice}"));
                assert_eq!(view.notice.take(), Some(said), "{case}");
                view.composer.update(cx, |composer, cx| {
                    assert!(composer.is_editing(), "{case}");
                    assert!(!composer.is_empty(cx), "the edited text, {case}");
                    composer.cancel_edit(window, cx)
                });
            });
            assert_eq!(back, holds("my draft", None), "{case}");
        }
    }

    #[gpui_kit::test]
    fn an_announcement_keeps_its_headline_behind_an_edit(cx: &mut TestAppContext) {
        let (handle, view, store) = view_of(cx, Selection::Channel(DRAFT_CHANNEL.into()));
        save_own_message(&store, DRAFT_CHANNEL, Some("Release plan"));
        step(cx, handle, &view, |view, window, cx| {
            view.open_new_announcement(window, cx);
            view.set_composer_text("no merges on Friday", window, cx);
            let mut outgoing = view.composer.read(cx).unsent(cx).unwrap();
            outgoing.subject = Some("Please read".into());
            outgoing.banner = Some(teams_core::AnnouncementBanner {
                title: "Code freeze".into(),
                background: teams_core::BannerBackground::Color(String::new()),
            });
            view.composer
                .update(cx, |composer, cx| composer.restore(&outgoing, window, cx));
        });
        let too_long = "a".repeat(100_000);
        for (edited, by_card) in [
            (too_long.as_str(), false),
            (too_long.as_str(), true),
            ("shorter", false),
        ] {
            step(cx, handle, &view, |view, window, cx| {
                view.begin_edit(OWN_MESSAGE, window, cx);
                view.composer.update(cx, |composer, cx| {
                    composer.set_text(edited, window, cx);
                    composer.submit_current(window, cx);
                });
            });
            let back = step(cx, handle, &view, |view, window, cx| {
                assert_eq!(view.composer.read(cx).is_editing(), edited == too_long);
                if by_card {
                    view.cancel_new_post(window, cx);
                } else if edited == too_long {
                    view.composer
                        .update(cx, |composer, cx| composer.cancel_edit(window, cx));
                }
            });
            assert_eq!(back, holds("no merges on Friday", None));
            cx.update(|cx| {
                let view = view.read(cx);
                assert!(view.new_post_open);
                let unsent = view.composer.read(cx).unsent(cx).unwrap();
                assert_eq!(unsent.subject.as_deref(), Some("Please read"));
                let banner = unsent.banner.expect("the headline");
                assert_eq!(banner.title, "Code freeze");
            });
        }
    }

    #[gpui_kit::test]
    fn a_post_keeps_its_subject_when_its_edit_is_sent_a_second_time(cx: &mut TestAppContext) {
        let (handle, view, store) = view_of(cx, Selection::Channel(DRAFT_CHANNEL.into()));
        save_own_message(&store, DRAFT_CHANNEL, Some("Release plan"));
        step(cx, handle, &view, |view, window, cx| {
            view.begin_edit(OWN_MESSAGE, window, cx);
            view.composer.update(cx, |composer, cx| {
                composer.set_text(&"a".repeat(100_000), window, cx);
                composer.submit_current(window, cx);
            });
        });
        step(cx, handle, &view, |view, window, cx| {
            view.composer.update(cx, |composer, cx| {
                assert!(composer.is_editing_message(OWN_MESSAGE));
                composer.set_text("shorter", window, cx);
                composer.submit_current(window, cx);
            });
        });
        let edited = store
            .messages_by_id(DRAFT_CHANNEL, &[OWN_MESSAGE.into()])
            .unwrap()
            .remove(OWN_MESSAGE)
            .unwrap();
        assert!(edited.body_html.contains("shorter"));
        assert_eq!(edited.subject.as_deref(), Some("Release plan"));
    }

    /// The requests of the test engine fail, and they run outside the test's own executor.
    pub(super) fn wait_for(
        cx: &mut TestAppContext,
        what: &str,
        done: impl Fn(&mut gpui_kit::App) -> bool,
    ) {
        for _ in 0..1000 {
            cx.run_until_parked();
            if cx.update(|cx| done(cx)) {
                return;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        panic!("waited in vain for {what}");
    }

    /// From here on a change goes to Teams, which refuses it.
    fn refuse_changes(view: &mut ConversationView, cx: &mut gpui_kit::Context<ConversationView>) {
        view.app.update(cx, |state, _| {
            state.mode.demo = false;
            state.engine = Some(crate::app_state::failing_test_engine(state.store.clone()));
        });
    }

    fn back_to_demo(view: &mut ConversationView, cx: &mut gpui_kit::Context<ConversationView>) {
        view.app.update(cx, |state, _| {
            state.mode.demo = true;
            state.engine = None;
        });
    }

    /// Sends the edit in the box. Its answer cannot arrive before the executor runs again.
    fn submit_refused(
        cx: &mut TestAppContext,
        handle: gpui_kit::AnyWindowHandle,
        view: &gpui_kit::Entity<ConversationView>,
        text: &str,
    ) {
        cx.update_window(handle, |_, window, cx| {
            view.update(cx, |view, cx| {
                refuse_changes(view, cx);
                view.composer.update(cx, |composer, cx| {
                    composer.set_text(text, window, cx);
                    composer.submit_current(window, cx);
                });
            });
        })
        .unwrap();
    }

    fn stored_text(store: &Store, conversation_id: &str, message_id: &str) -> String {
        store
            .messages_by_id(conversation_id, &[message_id.into()])
            .unwrap()
            .remove(message_id)
            .unwrap()
            .body_html
    }

    const EDIT_CHAT: &str = "demo-chat-jonas";

    /// A chat whose own message has an edit that Teams refused. The edit is back in the box, unless
    /// `elsewhere`: then another chat was opened before the answer came.
    fn refused_edit(
        cx: &mut TestAppContext,
        elsewhere: bool,
    ) -> (
        gpui_kit::AnyWindowHandle,
        gpui_kit::Entity<ConversationView>,
        Arc<Store>,
    ) {
        cx.executor().allow_parking();
        let (handle, view, store) = view_of(cx, Selection::Chat(EDIT_CHAT.into()));
        save_own_message(&store, EDIT_CHAT, None);
        step(cx, handle, &view, |view, window, cx| {
            view.begin_edit(OWN_MESSAGE, window, cx)
        });
        submit_refused(cx, handle, &view, "the new words");
        step(cx, handle, &view, |view, window, cx| {
            if elsewhere {
                visit(view, "demo-chat-mara", window, cx);
            }
        });
        wait_for(cx, "the refusal", |cx| {
            view.read(cx).saving_edits.is_empty()
        });
        step(cx, handle, &view, |view, _, cx| back_to_demo(view, cx));
        (handle, view, store)
    }

    fn visit(
        view: &mut ConversationView,
        chat: &str,
        window: &mut gpui_kit::Window,
        cx: &mut gpui_kit::Context<ConversationView>,
    ) {
        view.open(Selection::Chat(chat.into()), window, cx);
    }

    fn come_back(
        view: &mut ConversationView,
        window: &mut gpui_kit::Window,
        cx: &mut gpui_kit::Context<ConversationView>,
    ) {
        visit(view, "demo-chat-mara", window, cx);
        visit(view, EDIT_CHAT, window, cx);
    }

    fn box_text(view: &ConversationView, cx: &gpui_kit::App) -> String {
        view.composer.read(cx).typed_text(cx)
    }

    fn notice_text(key: &str) -> Option<String> {
        Some(crate::i18n::tr(&format!("conversation.notice.{key}")))
    }

    fn scheduled(id: &str) -> teams_core::ScheduledDraft {
        teams_core::ScheduledDraft {
            id: id.into(),
            client_message_id: id.into(),
            inner_thread_id: EDIT_CHAT.into(),
            send_at: chrono::Utc::now() + chrono::Duration::days(1),
            html: "<p>as planned</p>".into(),
            properties: serde_json::json!({}),
            delivery_state: None,
        }
    }

    fn submit(
        view: &mut ConversationView,
        window: &mut gpui_kit::Window,
        cx: &mut gpui_kit::Context<ConversationView>,
    ) {
        view.composer
            .update(cx, |composer, cx| composer.submit_current(window, cx));
    }

    fn cancel(
        view: &mut ConversationView,
        window: &mut gpui_kit::Window,
        cx: &mut gpui_kit::Context<ConversationView>,
    ) {
        view.composer
            .update(cx, |composer, cx| composer.cancel_edit(window, cx));
    }

    /// Whether the row of a scheduled message offers Retry.
    fn change_failed(view: &ConversationView, id: &str, cx: &gpui_kit::App) -> bool {
        let failed = Delivery::Scheduled(crate::rows::ScheduledState::ChangeFailed);
        let rows = view.scheduled_rows(None, cx);
        rows.iter()
            .any(|row| row.key == format!("scheduled-{id}") && row.delivery == failed)
    }

    #[gpui_kit::test]
    fn an_edit_refused_after_another_chat_was_opened_waits_in_its_own(cx: &mut TestAppContext) {
        let (handle, view, store) = refused_edit(cx, true);
        step(cx, handle, &view, |view, window, cx| {
            assert!(!view.composer.read(cx).is_editing());
            visit(view, EDIT_CHAT, window, cx);
            view.composer
                .update(cx, |composer, cx| composer.add_text("and more", window, cx));
        });
        step(cx, handle, &view, |view, window, cx| {
            come_back(view, window, cx);
            submit(view, window, cx);
        });
        assert!(stored_text(&store, EDIT_CHAT, OWN_MESSAGE).contains("the new words and more"));
        step(cx, handle, &view, |view, window, cx| {
            come_back(view, window, cx);
            assert!(!view.composer.read(cx).is_editing(), "sent");
        });
    }

    #[gpui_kit::test]
    fn an_edit_that_could_not_be_sent_waits_while_another_chat_is_open(cx: &mut TestAppContext) {
        let (handle, view, store) = view_of(cx, Selection::Chat(EDIT_CHAT.into()));
        save_own_message(&store, EDIT_CHAT, None);
        for is_scheduled in [false, true] {
            step(cx, handle, &view, |view, window, cx| {
                view.app
                    .update(cx, |state, _| state.scheduled = vec![scheduled("later")]);
                match is_scheduled {
                    true => view.begin_scheduled_edit("later", window, cx),
                    false => view.begin_edit(OWN_MESSAGE, window, cx),
                }
                view.app.update(cx, |state, _| state.mode.demo = false);
                view.set_composer_text("the new words", window, cx);
                submit(view, window, cx);
            });
            step(cx, handle, &view, |view, window, cx| {
                back_to_demo(view, cx);
                come_back(view, window, cx);
                // A scheduled one waits on its row.
                assert_eq!(view.composer.read(cx).is_editing(), !is_scheduled);
                if is_scheduled {
                    assert!(change_failed(view, "later", cx));
                    view.begin_scheduled_edit("later", window, cx);
                }
                assert_eq!(box_text(view, cx), "the new words");
                view.rebuild(false, cx);
                cancel(view, window, cx);
            });
            step(cx, handle, &view, |view, _, cx| {
                assert!(!change_failed(view, "later", cx));
                let failed = Delivery::Scheduled(crate::rows::ScheduledState::ChangeFailed);
                let drawn = view
                    .rows
                    .borrow()
                    .iter()
                    .any(|row| matches!(row, Row::Message(row) if row.delivery == failed));
                assert!(!drawn, "the row was not built again");
                assert!(!view.app.read(cx).holds_failed_text());
            });
        }
    }

    #[gpui_kit::test]
    fn a_refused_post_edit_keeps_its_title_when_it_goes_on_in_the_thread(cx: &mut TestAppContext) {
        cx.executor().allow_parking();
        let (handle, view, store) = view_of(cx, Selection::Channel(DRAFT_CHANNEL.into()));
        save_own_message(&store, DRAFT_CHANNEL, Some("Release plan"));
        step(cx, handle, &view, |view, window, cx| {
            view.begin_edit(OWN_MESSAGE, window, cx)
        });
        step(cx, handle, &view, |view, window, cx| {
            view.subject.update(cx, |subject, cx| {
                subject.set_value("New release plan", window, cx)
            })
        });
        submit_refused(cx, handle, &view, "the new words");
        step(cx, handle, &view, |view, window, cx| {
            view.open_thread(OWN_MESSAGE.into(), window, cx);
            assert!(view.mode_thread_root().is_some());
        });
        wait_for(cx, "the refusal", |cx| {
            view.read(cx).saving_edits.is_empty()
        });
        // The field of the title does not show in the thread.
        step(cx, handle, &view, |view, window, cx| {
            assert!(!view.composer.read(cx).is_editing(), "not in the thread");
            back_to_demo(view, cx);
            view.begin_edit(OWN_MESSAGE, window, cx);
            view.composer
                .update(cx, |composer, cx| composer.add_text("and more", window, cx));
        });
        step(cx, handle, &view, |view, window, cx| {
            view.composer
                .update(cx, |composer, cx| composer.submit_current(window, cx));
        });
        let edited = store
            .messages_by_id(DRAFT_CHANNEL, &[OWN_MESSAGE.into()])
            .unwrap()
            .remove(OWN_MESSAGE)
            .unwrap();
        assert!(edited.body_html.contains("the new words and more"));
        assert_eq!(edited.subject.as_deref(), Some("New release plan"));
    }

    #[gpui_kit::test]
    fn a_waiting_edit_stays_out_of_a_post_that_has_only_a_title(cx: &mut TestAppContext) {
        let channel = || Selection::Channel(DRAFT_CHANNEL.into());
        let (handle, view, store) = view_of(cx, channel());
        save_own_message(&store, DRAFT_CHANNEL, Some("Release plan"));
        step(cx, handle, &view, |view, window, cx| {
            view.begin_edit(OWN_MESSAGE, window, cx)
        });
        step(cx, handle, &view, |view, window, cx| {
            view.app.update(cx, |state, _| state.mode.demo = false);
            view.set_composer_text("the new words", window, cx);
            submit(view, window, cx);
        });
        step(cx, handle, &view, |view, window, cx| {
            back_to_demo(view, cx);
            view.composer
                .update(cx, |composer, cx| composer.leave_edit(window, cx));
        });
        step(cx, handle, &view, |view, window, cx| {
            view.open_new_post(window, cx);
            view.restore_subject(Some("Only a title"), window, cx);
        });
        step(cx, handle, &view, |view, window, cx| {
            view.open(Selection::Chat(EDIT_CHAT.into()), window, cx)
        });
        assert!(store.draft(DRAFT_CHANNEL).unwrap().is_some());
        step(cx, handle, &view, |view, window, cx| {
            view.open(channel(), window, cx)
        });
        cx.update(|cx| {
            let view = view.read(cx);
            assert!(!view.composer.read(cx).is_editing());
            assert_eq!(view.subject.read(cx).value().as_ref(), "Only a title");
            assert!(view.app.read(cx).holds_failed_text(), "the edit waits on");
        });
        assert!(store.draft(DRAFT_CHANNEL).unwrap().is_some());
    }

    #[gpui_kit::test]
    fn a_refused_edit_ends_when_it_is_cancelled_or_its_message_deleted(cx: &mut TestAppContext) {
        for deleted in [false, true] {
            let (handle, view, store) = refused_edit(cx, deleted);
            step(cx, handle, &view, |view, window, cx| {
                assert!(view.app.read(cx).holds_failed_text());
                if deleted {
                    let found = store.messages_by_id(EDIT_CHAT, &[OWN_MESSAGE.into()]);
                    let mut message = found.unwrap().remove(OWN_MESSAGE).unwrap();
                    message.deleted = true;
                    store.upsert_messages(&[message]).unwrap();
                } else {
                    cancel(view, window, cx);
                }
                come_back(view, window, cx);
                assert!(!view.composer.read(cx).is_editing(), "deleted: {deleted}");
                assert!(!view.app.read(cx).holds_failed_text());
            });
        }
    }

    #[gpui_kit::test]
    fn escape_in_a_second_edit_of_a_message_leaves_the_refused_first(cx: &mut TestAppContext) {
        cx.executor().allow_parking();
        let (handle, view, store) = view_of(cx, Selection::Chat(EDIT_CHAT.into()));
        save_own_message(&store, EDIT_CHAT, None);
        step(cx, handle, &view, |view, window, cx| {
            view.begin_edit(OWN_MESSAGE, window, cx)
        });
        submit_refused(cx, handle, &view, "the new words");
        step(cx, handle, &view, |view, window, cx| {
            view.begin_edit(OWN_MESSAGE, window, cx);
            view.set_composer_text("a second edit", window, cx);
        });
        wait_for(cx, "the refusal", |cx| {
            view.read(cx).saving_edits.is_empty()
        });
        step(cx, handle, &view, |view, window, cx| {
            back_to_demo(view, cx);
            assert_eq!(box_text(view, cx), "a second edit");
            cancel(view, window, cx);
            view.begin_edit(OWN_MESSAGE, window, cx);
            assert_eq!(box_text(view, cx), "the new words");
        });
    }

    #[gpui_kit::test]
    fn two_refused_edits_leave_the_text_that_teams_has(cx: &mut TestAppContext) {
        cx.executor().allow_parking();
        let (handle, view, store) = view_of(cx, Selection::Chat(EDIT_CHAT.into()));
        save_own_message(&store, EDIT_CHAT, None);
        let before = stored_text(&store, EDIT_CHAT, OWN_MESSAGE);
        for text in ["the first edit", "the second edit"] {
            // Without `step`, which would wait for the first refusal.
            cx.update_window(handle, |_, window, cx| {
                view.update(cx, |view, cx| view.begin_edit(OWN_MESSAGE, window, cx))
            })
            .unwrap();
            submit_refused(cx, handle, &view, text);
            assert!(stored_text(&store, EDIT_CHAT, OWN_MESSAGE).contains(text));
        }
        let running = cx.update(|cx| view.read(cx).saving_edits[OWN_MESSAGE].borrow().running);
        assert_eq!(running, 2);
        wait_for(cx, "the refusals", |cx| {
            view.read(cx).saving_edits.is_empty()
        });
        assert_eq!(stored_text(&store, EDIT_CHAT, OWN_MESSAGE), before);
    }

    #[gpui_kit::test]
    fn a_waiting_edit_stays_out_of_a_box_that_is_written_in(cx: &mut TestAppContext) {
        const NEXT: &str = "my-next-message";
        cx.executor().allow_parking();
        let (handle, view, store) = view_of(cx, Selection::Chat(EDIT_CHAT.into()));
        save_own_message(&store, EDIT_CHAT, None);
        let found = store.messages_by_id(EDIT_CHAT, &[OWN_MESSAGE.into()]);
        let mut next = found.unwrap().remove(OWN_MESSAGE).unwrap();
        next.message_id = NEXT.into();
        store.upsert_messages(&[next]).unwrap();
        step(cx, handle, &view, |view, window, cx| {
            view.begin_edit(OWN_MESSAGE, window, cx)
        });
        submit_refused(cx, handle, &view, "the new words");
        step(cx, handle, &view, |view, window, cx| {
            view.begin_edit(NEXT, window, cx);
            view.set_composer_text("the next words", window, cx);
        });
        wait_for(cx, "the refusal", |cx| {
            view.read(cx).saving_edits.is_empty()
        });
        step(cx, handle, &view, |view, window, cx| {
            back_to_demo(view, cx);
            submit(view, window, cx);
        });
        assert!(stored_text(&store, EDIT_CHAT, NEXT).contains("the next words"));
        // Nothing typed yet: another window saved a draft of some chat.
        for typed in ["", "a new message"] {
            step(cx, handle, &view, |view, window, cx| {
                view.set_composer_text(typed, window, cx);
                view.app.update(cx, |_, cx| cx.emit(AppEvent::StoredDrafts));
            });
            cx.update(|cx| assert!(!view.read(cx).composer.read(cx).is_editing()));
        }
        step(cx, handle, &view, |view, _, cx| {
            view.set_covered(true, cx);
            view.set_covered(false, cx);
        });
        let kept = step(cx, handle, &view, |view, window, cx| {
            assert!(!view.composer.read(cx).is_editing());
            come_back(view, window, cx);
        });
        assert_eq!(kept, holds("a new message", None));
        step(cx, handle, &view, |view, window, cx| {
            view.begin_edit(OWN_MESSAGE, window, cx);
            assert_eq!(box_text(view, cx), "the new words");
        });
    }

    #[gpui_kit::test]
    fn an_agents_draft_does_not_drop_an_edit_that_came_back(cx: &mut TestAppContext) {
        let (handle, view, _) = refused_edit(cx, false);
        step(cx, handle, &view, |view, window, cx| {
            assert!(view.composer.read(cx).is_editing());
            let empty = (Vec::new(), &[][..], None);
            view.load_draft(
                "from an agent",
                &[],
                empty,
                (None, None, Default::default()),
                window,
                cx,
            );
            assert_eq!(box_text(view, cx), "from an agent");
        });
        step(cx, handle, &view, |view, window, cx| {
            view.begin_edit(OWN_MESSAGE, window, cx);
            assert_eq!(box_text(view, cx), "the new words");
        });
    }

    #[gpui_kit::test]
    fn an_edit_that_came_back_outlives_the_chat_beside_a_call(cx: &mut TestAppContext) {
        let (handle, view, _) = refused_edit(cx, true);
        let chat = CallChat {
            selection: Selection::Chat(EDIT_CHAT.into()),
            thread_root: None,
        };
        let app = view.read_with(cx, |view, _| view.app.clone());
        let (call, beside) = cx.update(|cx| {
            gpui_kit::open_window(WindowOptions::default(), cx, |window, cx| {
                cx.new(|cx| ConversationView::for_call(app, &chat, window, cx))
            })
            .unwrap()
        });
        step(cx, call, &beside, |view, window, cx| {
            assert!(view.composer.read(cx).is_editing());
            view.composer
                .update(cx, |composer, cx| composer.add_text("and more", window, cx));
        });
        drop(beside);
        cx.update_window(call, |_, window, _| window.remove_window())
            .unwrap();
        cx.run_until_parked();
        step(cx, handle, &view, |view, window, cx| {
            visit(view, EDIT_CHAT, window, cx);
            assert_eq!(box_text(view, cx), "the new words and more");
        });
    }

    #[gpui_kit::test]
    fn the_notice_of_an_edit_that_came_back_goes_with_it(cx: &mut TestAppContext) {
        let (handle, view, _) = refused_edit(cx, true);
        step(cx, handle, &view, |view, window, cx| {
            visit(view, EDIT_CHAT, window, cx);
        });
        step(cx, handle, &view, |view, window, cx| {
            assert_eq!(view.notice, notice_text("edit_failed_restored"));
            view.begin_reply(OWN_MESSAGE, window, cx);
        });
        cx.update(|cx| assert_eq!(view.read(cx).notice, None, "the box holds a reply"));
    }

    #[gpui_kit::test]
    fn an_edit_refused_in_a_covered_chat_is_said_by_the_app(cx: &mut TestAppContext) {
        cx.executor().allow_parking();
        let (handle, view, store) = view_of(cx, Selection::Chat(EDIT_CHAT.into()));
        save_own_message(&store, EDIT_CHAT, None);
        step(cx, handle, &view, |view, window, cx| {
            view.begin_edit(OWN_MESSAGE, window, cx)
        });
        submit_refused(cx, handle, &view, "the new words");
        view.update(cx, |view, cx| view.set_covered(true, cx));
        wait_for(cx, "the refusal", |cx| {
            view.read(cx).saving_edits.is_empty()
        });
        view.update(cx, |view, cx| {
            let raised = view.app.read(cx).notice.as_ref();
            assert_eq!(
                raised.map(|notice| notice.text.clone()),
                notice_text("edit_failed")
            );
        });
    }

    #[gpui_kit::test]
    fn the_text_of_a_refused_scheduled_edit_is_kept(cx: &mut TestAppContext) {
        cx.executor().allow_parking();
        let (handle, view, _) = view_of(cx, Selection::Chat(EDIT_CHAT.into()));
        for (other_chat, retries) in [(true, true), (false, false)] {
            step(cx, handle, &view, |view, window, cx| {
                back_to_demo(view, cx);
                view.app.update(cx, |state, _| {
                    state.scheduled = vec![scheduled("first"), scheduled("second")]
                });
                view.begin_scheduled_edit("first", window, cx);
            });
            submit_refused(cx, handle, &view, "the new words");
            step(cx, handle, &view, |view, window, cx| {
                if other_chat {
                    visit(view, "demo-chat-mara", window, cx);
                }
            });
            wait_for(cx, "the refusal", |cx| {
                view.read(cx).scheduled_in_flight.is_empty()
            });
            step(cx, handle, &view, |view, window, cx| {
                // Without a connection the text waits on.
                view.app.update(cx, |state, _| state.engine = None);
                visit(view, EDIT_CHAT, window, cx);
                view.retry_scheduled("first", window, cx);
                assert!(change_failed(view, "first", cx));
                back_to_demo(view, cx);
                if !other_chat {
                    view.delete_scheduled("second", window, cx);
                }
                assert!(change_failed(view, "first", cx));
                assert!(!change_failed(view, "second", cx));
                if retries {
                    view.retry_scheduled("first", window, cx);
                } else {
                    view.begin_scheduled_edit("first", window, cx);
                    view.retry_scheduled("first", window, cx);
                    assert!(change_failed(view, "first", cx), "the box goes on");
                    submit(view, window, cx);
                }
            });
            step(cx, handle, &view, |view, _, cx| {
                let html = &view.app.read(cx).scheduled[0].html;
                assert!(html.contains("the new words"), "{retries}: {html}");
                assert!(!change_failed(view, "first", cx));
            });
        }
    }

    #[gpui_kit::test]
    fn an_unsent_message_stays_in_the_chat_it_was_written_in(cx: &mut TestAppContext) {
        let chat = |id: &str| Selection::Chat(id.into());
        let (handle, view, _) = view_of(cx, chat("demo-chat-1"));
        step(cx, handle, &view, |view, window, cx| {
            view.set_composer_text("for chat one", window, cx)
        });
        let other = step(cx, handle, &view, |view, window, cx| {
            view.open(chat("demo-chat-2"), window, cx)
        });
        assert_eq!(other, holds("", None));
        let back = step(cx, handle, &view, |view, window, cx| {
            view.open(chat("demo-chat-1"), window, cx)
        });
        assert_eq!(back, holds("for chat one", None));
    }

    #[gpui_kit::test]
    fn an_unsent_reply_stays_in_the_thread_it_was_written_in(cx: &mut TestAppContext) {
        let channel = || Selection::Channel(DRAFT_CHANNEL.into());
        let (handle, view, _) = view_of(cx, channel());
        step(cx, handle, &view, |view, window, cx| {
            view.open_thread("t1".into(), window, cx);
            view.set_composer_text("for t1", window, cx);
        });
        let feed = step(cx, handle, &view, |view, _, cx| view.back_to_threads(cx));
        assert_eq!(feed, holds("", None));
        let other = step(cx, handle, &view, |view, window, cx| {
            view.open_thread("meet-1".into(), window, cx)
        });
        assert_eq!(other, holds("", Some("meet-1")));

        // A jump, such as a clicked notification, has no window at hand.
        step(cx, handle, &view, |view, window, cx| {
            view.set_composer_text("for meet-1", window, cx)
        });
        let jumped = step(cx, handle, &view, |view, _, cx| {
            view.jump_to_message(DRAFT_CHANNEL, "t1", cx)
        });
        assert_eq!(jumped, holds("for t1", Some("t1")));

        // Picking the same channel again leaves the thread too.
        let reopened = step(cx, handle, &view, |view, window, cx| {
            view.open(channel(), window, cx)
        });
        assert_eq!(reopened, holds("", None));
        let back = step(cx, handle, &view, |view, window, cx| {
            view.open_thread("meet-1".into(), window, cx)
        });
        assert_eq!(back, holds("for meet-1", Some("meet-1")));
    }

    #[gpui_kit::test]
    fn an_unsent_post_keeps_its_subject_while_a_thread_is_open(cx: &mut TestAppContext) {
        let (handle, view, store) = view_of(cx, Selection::Channel(DRAFT_CHANNEL.into()));
        step(cx, handle, &view, |view, window, cx| {
            view.open_new_post(window, cx);
            view.restore_subject(Some("Release plan"), window, cx);
            view.set_composer_text("new post", window, cx);
        });
        let thread = step(cx, handle, &view, |view, window, cx| {
            view.open_thread("t1".into(), window, cx);
            view.set_composer_text("a reply", window, cx);
        });
        assert_eq!(thread, holds("a reply", Some("t1")));
        cx.update(|cx| assert!(!view.read(cx).has_subject(cx)));
        assert_eq!(
            store.draft(DRAFT_CHANNEL).unwrap().unwrap().preview,
            "new post"
        );
        let feed = step(cx, handle, &view, |view, _, cx| view.back_to_threads(cx));
        assert_eq!(feed, holds("new post", None));
        cx.update(|cx| {
            let view = view.read(cx);
            assert!(view.new_post_open);
            assert_eq!(view.subject.read(cx).value().as_ref(), "Release plan");
        });

        // Escape folds the card away; its subject still survives a visit to a thread.
        step(cx, handle, &view, |view, window, cx| {
            view.set_composer_text("", window, cx);
            view.cancel_new_post(window, cx);
        });
        step(cx, handle, &view, |view, window, cx| {
            view.open_thread("t1".into(), window, cx)
        });
        step(cx, handle, &view, |view, _, cx| view.back_to_threads(cx));
        cx.update(|cx| {
            let subject = view.read(cx).subject.read(cx).value();
            assert_eq!(subject.as_ref(), "Release plan")
        });
    }

    #[gpui_kit::test]
    fn the_subject_of_a_closed_post_survives_other_places(cx: &mut TestAppContext) {
        let channel = || Selection::Channel(DRAFT_CHANNEL.into());
        let (handle, view, _) = view_of(cx, channel());
        step(cx, handle, &view, |view, window, cx| {
            view.open_new_post(window, cx);
            view.restore_subject(Some("Release plan"), window, cx);
            view.set_composer_text("new post", window, cx);
            view.cancel_new_post(window, cx);
        });
        let subject = |cx: &mut TestAppContext| {
            cx.update(|cx| view.read(cx).subject.read(cx).value().to_string())
        };
        step(cx, handle, &view, |view, window, cx| {
            view.open(Selection::Chat("demo-chat-1".into()), window, cx)
        });
        assert_eq!(subject(cx), "");
        step(cx, handle, &view, |view, window, cx| {
            view.open(channel(), window, cx)
        });
        assert_eq!(subject(cx), "Release plan");
        step(cx, handle, &view, |view, window, cx| {
            view.cancel_new_post(window, cx);
            view.enter_draft(window, cx)
        });
        assert_eq!(subject(cx), "");
        let back = step(cx, handle, &view, |view, window, cx| {
            view.leave_draft(window, cx);
            view.open(channel(), window, cx)
        });
        assert_eq!(back, holds("new post", None));
        assert_eq!(subject(cx), "Release plan");
    }

    #[gpui_kit::test]
    fn a_post_draft_keeps_its_subject_when_back_opens_a_thread_at_once(cx: &mut TestAppContext) {
        let channel = || Selection::Channel(DRAFT_CHANNEL.into());
        let (handle, view, _) = view_of(cx, channel());
        step(cx, handle, &view, |view, window, cx| {
            view.open_new_post(window, cx);
            view.restore_subject(Some("Release plan"), window, cx);
            view.set_composer_text("new post", window, cx);
        });
        step(cx, handle, &view, |view, window, cx| {
            view.open(Selection::Chat("demo-chat-1".into()), window, cx)
        });
        step(cx, handle, &view, |view, window, cx| {
            view.open(channel(), window, cx);
            view.open_thread("t1".into(), window, cx);
        });
        let feed = step(cx, handle, &view, |view, _, cx| view.back_to_threads(cx));
        assert_eq!(feed, holds("new post", None));
        cx.update(|cx| {
            let subject = view.read(cx).subject.read(cx).value();
            assert_eq!(subject.as_ref(), "Release plan")
        });
    }

    #[gpui_kit::test]
    fn a_post_draft_opened_from_drafts_shows_its_channel(cx: &mut TestAppContext) {
        let channel = || Selection::Channel(DRAFT_CHANNEL.into());
        let (handle, view, _) = view_of(cx, channel());
        step(cx, handle, &view, |view, window, cx| {
            view.open_new_post(window, cx);
            view.set_composer_text("new post", window, cx);
            view.open_thread("t1".into(), window, cx);
        });
        let from_thread = step(cx, handle, &view, |view, window, cx| {
            view.show_saved_message(channel(), "", "", window, cx)
        });
        assert_eq!(from_thread, holds("new post", None));
        step(cx, handle, &view, |view, window, cx| {
            view.cancel_new_post(window, cx);
            view.show_saved_message(channel(), "", "", window, cx)
        });
        cx.update(|cx| assert!(view.read(cx).new_post_open));
        step(cx, handle, &view, |view, window, cx| {
            view.open(Selection::Chat("demo-chat-1".into()), window, cx)
        });
        let from_chat = step(cx, handle, &view, |view, window, cx| {
            view.show_saved_message(channel(), "", "", window, cx)
        });
        assert_eq!(from_chat, holds("new post", None));
        cx.update(|cx| assert!(view.read(cx).new_post_open));
    }

    #[gpui_kit::test]
    fn an_unsent_post_without_a_subject_shows_again_after_a_thread(cx: &mut TestAppContext) {
        let (handle, view, _) = view_of(cx, Selection::Channel(DRAFT_CHANNEL.into()));
        step(cx, handle, &view, |view, window, cx| {
            view.open_new_post(window, cx);
            view.set_composer_text("new post", window, cx);
        });
        step(cx, handle, &view, |view, window, cx| {
            view.open_thread("t1".into(), window, cx)
        });
        let feed = step(cx, handle, &view, |view, _, cx| view.back_to_threads(cx));
        assert_eq!(feed, holds("new post", None));
        cx.update(|cx| assert!(view.read(cx).new_post_open));
    }

    #[gpui_kit::test]
    fn an_announcement_is_not_scheduled_without_its_headline(cx: &mut TestAppContext) {
        let (handle, view, _) = view_of(cx, Selection::Channel(DRAFT_CHANNEL.into()));
        let feed = step(cx, handle, &view, |view, window, cx| {
            view.open_new_announcement(window, cx);
            view.set_composer_text("no merges on Friday", window, cx);
            let mut outgoing = view.composer.read(cx).unsent(cx).unwrap();
            outgoing.banner = Some(teams_core::AnnouncementBanner {
                title: "Code freeze".into(),
                background: teams_core::BannerBackground::Color(String::new()),
            });
            view.composer.update(cx, |composer, cx| {
                composer.restore(&outgoing, window, cx);
            });
            let outgoing = view.composer.read(cx).unsent(cx).unwrap();
            assert!(outgoing.subject.is_none() && outgoing.banner.is_some());
            let tomorrow = chrono::Utc::now() + chrono::Duration::days(1);
            view.schedule(outgoing, tomorrow, window, cx);
        });
        assert_eq!(feed.0.as_deref(), Some("no merges on Friday"));
        cx.update(|cx| {
            let view = view.read(cx);
            assert!(view.app.read(cx).scheduled.is_empty());
            assert!(view.composer.read(cx).has_headline(cx));
            assert!(view.notice.is_some());
        });
    }

    #[gpui_kit::test]
    fn an_edited_scheduled_post_keeps_the_subject_it_got_in_teams(cx: &mut TestAppContext) {
        let (handle, view, _) = view_of(cx, Selection::Channel(DRAFT_CHANNEL.into()));
        step(cx, handle, &view, |view, window, cx| {
            let draft = teams_core::ScheduledDraft {
                id: "d1".into(),
                client_message_id: "c1".into(),
                inner_thread_id: DRAFT_CHANNEL.into(),
                send_at: chrono::Utc::now() + chrono::Duration::days(1),
                html: "<p>old text</p>".into(),
                properties: serde_json::json!({"subject": "Release 43", "importance": "high"}),
                delivery_state: None,
            };
            let mut outgoing = crate::scheduled_rows::scheduled_outgoing(&draft);
            outgoing.draft = teams_core::Draft::plain("new text");
            outgoing.edit = Some(crate::views::composer::EditPreview {
                message_id: "d1".into(),
                excerpt: String::new(),
                scheduled: Some(draft.send_at),
                post: false,
                kept: Default::default(),
            });
            (view.app).update(cx, |state, _| state.scheduled = vec![draft]);
            view.send_scheduled_edit(outgoing, window, cx);
        });
        cx.update(|cx| {
            let draft = view.read(cx).app.read(cx).scheduled[0].clone();
            assert!(draft.html.contains("new text"), "{}", draft.html);
            assert_eq!(draft.properties["subject"], "Release 43");
            assert_eq!(draft.properties["importance"], "high");
        });
    }

    const THREADS_CHANNEL: &str = "demo-channel-1-2";

    /// A view of a channel whose sidebar is known, so that it knows the layout of the channel.
    fn channel_view(
        cx: &mut TestAppContext,
        channel: &str,
    ) -> (
        gpui_kit::AnyWindowHandle,
        gpui_kit::Entity<ConversationView>,
        Arc<Store>,
    ) {
        cx.update(gpui_kit::init);
        let store = Arc::new(Store::open_in_memory().unwrap());
        crate::demo::seed(&store);
        let (handle, view) = channel_view_in(cx, &store, channel);
        (handle, view, store)
    }

    /// A view of a channel on a store that may hold drafts of an earlier session.
    fn channel_view_in(
        cx: &mut TestAppContext,
        store: &Arc<Store>,
        channel: &str,
    ) -> (
        gpui_kit::AnyWindowHandle,
        gpui_kit::Entity<ConversationView>,
    ) {
        let state_store = store.clone();
        let (handle, view) = cx.update(|cx| {
            let app = cx.new(|_| {
                let mode = Mode {
                    demo: true,
                    ..Default::default()
                };
                let mut state = AppState::new(state_store, mode);
                state.sidebar.teams = state.store.sidebar().unwrap().teams;
                state.selection = Some(Selection::Channel(channel.into()));
                state
            });
            gpui_kit::open_window(WindowOptions::default(), cx, |window, cx| {
                cx.new(|cx| ConversationView::new(app, window, cx))
            })
            .unwrap()
        });
        cx.run_until_parked();
        (handle.into(), view)
    }

    #[gpui_kit::test]
    fn a_post_in_several_channels_says_what_failed_and_asks_before_it_goes(
        cx: &mut TestAppContext,
    ) {
        use super::cross_post_delete::{CROSS_POST_DELETE_ALL_TAG, CROSS_POST_DELETE_TAG};
        use crate::views::cross_post::{
            CROSS_POST_CANCEL_TAG, CROSS_POST_FAILURE_TAG, CROSS_POST_MARK_TAG,
            CROSS_POST_RETRY_TAG,
        };
        cx.update(|cx| cx.set_reduce_motion(true));
        cx.executor().allow_parking();
        let (handle, view, store) = channel_view(cx, "demo-channel-2-1");
        let mut visual = gpui_kit::VisualTestContext::from_window(handle, cx);
        for tag in [
            CROSS_POST_MARK_TAG,
            CROSS_POST_FAILURE_TAG,
            CROSS_POST_RETRY_TAG,
            CROSS_POST_CANCEL_TAG,
        ] {
            assert!(visual.debug_bounds(tag).is_some(), "{tag}");
        }
        let post = crate::demo::CROSS_POST;
        visual
            .update(|window, cx| view.update(cx, |view, cx| view.ask_to_delete(post, window, cx)));
        visual.run_until_parked();
        let deleted = || {
            let found = store.messages_by_id("demo-channel-2-1", &[post.to_owned()]);
            found.unwrap()[post].deleted
        };
        assert!(!deleted(), "the dialog asks first");
        assert!(visual.debug_bounds(CROSS_POST_DELETE_ALL_TAG).is_some());
        let delete = visual.debug_bounds(CROSS_POST_DELETE_TAG).unwrap().center();
        visual.simulate_click(delete, gpui_kit::Modifiers::default());
        visual.run_until_parked();
        assert!(visual.debug_bounds(CROSS_POST_DELETE_TAG).is_none());
        assert!(deleted());
    }

    #[gpui_kit::test]
    fn a_threads_channel_also_says_which_channels_a_post_did_not_reach(cx: &mut TestAppContext) {
        use crate::views::cross_post::{CROSS_POST_FAILURE_TAG, CROSS_POST_MARK_TAG};
        cx.executor().allow_parking();
        cx.update(gpui_kit::init);
        let store = Arc::new(Store::open_in_memory().unwrap());
        crate::demo::seed(&store);
        let post = crate::demo::CROSS_POST.to_owned();
        let mut found = store
            .messages_by_id("demo-channel-2-1", std::slice::from_ref(&post))
            .unwrap();
        let record = store::MessageRecord {
            conversation_id: THREADS_CHANNEL.into(),
            created_at: chrono::Utc::now(),
            ..found.remove(&post).unwrap()
        };
        store.upsert_messages(&[record]).unwrap();
        let (handle, _view) = channel_view_in(cx, &store, THREADS_CHANNEL);
        let mut visual = gpui_kit::VisualTestContext::from_window(handle, cx);
        assert!(visual.debug_bounds(CROSS_POST_MARK_TAG).is_some());
        assert!(visual.debug_bounds(CROSS_POST_FAILURE_TAG).is_some());
    }

    #[gpui_kit::test]
    fn a_post_with_limited_replies_offers_no_reply_unless_the_user_moderates(
        cx: &mut TestAppContext,
    ) {
        use crate::views::post_card::POST_LOCK_TAG;

        const CHANNEL: &str = "demo-channel-2-1";
        let (handle, view, _) = channel_view(cx, CHANNEL);
        let mut visual = gpui_kit::VisualTestContext::from_window(handle, cx);
        let app = view.read_with(&visual, |view, _| view.app.clone());
        visual.run_until_parked();
        assert!(visual.debug_bounds(POST_LOCK_TAG).is_some());
        let in_thread = |visual: &mut gpui_kit::VisualTestContext| {
            visual.update(|window, cx| {
                view.update(cx, |view, cx| {
                    view.open_thread(crate::demo::LIMITED_POST.into(), window, cx)
                })
            });
            visual.run_until_parked();
            view.read_with(visual, |view, cx| view.channel_lock(true, cx).is_some())
        };
        assert!(in_thread(&mut visual));
        app.update(&mut visual, |state, _| {
            state.moderated_channels.insert(CHANNEL.into());
        });
        assert!(!in_thread(&mut visual));
    }

    #[gpui_kit::test]
    fn a_threads_channel_has_a_chat_composer_with_no_post_card_or_announcement(
        cx: &mut TestAppContext,
    ) {
        let (handle, view, _) = channel_view(cx, THREADS_CHANNEL);
        step(cx, handle, &view, |view, window, cx| {
            // Render once so the composer learns that it belongs to a Threads channel.
            view.sync_chat_subject(cx);
            view.open_new_post(window, cx);
        });
        cx.update(|cx| {
            let view = view.read(cx);
            assert!(view.chat_composer(cx));
            assert!(view.composer.read(cx).has_chat_subject());
            // No card is open, so Escape still reaches the pane.
            assert!(!view.new_post_open);
        });
        step(cx, handle, &view, |view, window, cx| {
            view.open_new_announcement(window, cx)
        });
        cx.update(|cx| {
            let view = view.read(cx);
            assert!(!view.new_post_open);
            assert!(!view.composer.read(cx).has_announcement());
        });
    }

    #[gpui_kit::test]
    fn a_thread_in_a_window_of_its_own_rests_at_the_bottom_in_a_threads_channel_only(
        cx: &mut TestAppContext,
    ) {
        cx.update(gpui_kit::init);
        let store = Arc::new(Store::open_in_memory().unwrap());
        crate::demo::seed(&store);
        let rests = |cx: &mut TestAppContext, channel: &str| {
            let state_store = store.clone();
            let channel = channel.to_owned();
            let view = cx.update(|cx| {
                let app = cx.new(|_| {
                    let mut state = AppState::new(state_store, Mode::default());
                    state.sidebar.teams = state.store.sidebar().unwrap().teams;
                    state
                });
                gpui_kit::open_window(WindowOptions::default(), cx, |window, cx| {
                    cx.new(|cx| {
                        ConversationView::popped_out(
                            app,
                            Selection::Channel(channel),
                            Some("t1".to_owned()),
                            window,
                            cx,
                        )
                    })
                })
                .unwrap()
                .1
            });
            cx.run_until_parked();
            cx.update(|cx| view.read(cx).posts_rest_at_bottom(false, cx))
        };
        assert!(rests(cx, THREADS_CHANNEL));
        assert!(!rests(cx, DRAFT_CHANNEL));
    }

    #[gpui_kit::test]
    fn a_posts_channel_keeps_its_post_card_and_has_no_chat_subject(cx: &mut TestAppContext) {
        let (handle, view, _) = channel_view(cx, DRAFT_CHANNEL);
        step(cx, handle, &view, |view, window, cx| {
            view.sync_chat_subject(cx);
            view.open_new_post(window, cx);
        });
        cx.update(|cx| {
            let view = view.read(cx);
            assert!(!view.chat_composer(cx));
            assert!(!view.composer.read(cx).has_chat_subject());
            assert!(view.new_post_open);
        });
    }

    #[gpui_kit::test]
    fn a_subject_typed_in_a_threads_channel_goes_with_the_post_and_makes_no_banner(
        cx: &mut TestAppContext,
    ) {
        let (handle, view, _) = channel_view(cx, THREADS_CHANNEL);
        step(cx, handle, &view, |view, window, cx| {
            view.sync_chat_subject(cx);
            view.restore_subject(Some("Release plan"), window, cx);
            view.set_composer_text("the plan", window, cx);
        });
        cx.update(|cx| {
            let post = view.read(cx).composer.read(cx).unsent(cx).unwrap();
            assert_eq!(post.subject.as_deref(), Some("Release plan"));
            assert!(post.banner.is_none());
        });
        step(cx, handle, &view, |view, window, cx| {
            view.restore_subject(None, window, cx)
        });
        cx.update(|cx| {
            let post = view.read(cx).composer.read(cx).unsent(cx).unwrap();
            assert_eq!(post.subject, None, "an empty subject makes a plain post");
        });
    }

    #[gpui_kit::test]
    fn the_subject_of_an_unsent_post_survives_a_visit_to_another_channel(cx: &mut TestAppContext) {
        let (handle, view, _) = channel_view(cx, THREADS_CHANNEL);
        step(cx, handle, &view, |view, window, cx| {
            view.sync_chat_subject(cx);
            view.restore_subject(Some("Release plan"), window, cx);
            view.set_composer_text("the plan", window, cx);
        });
        step(cx, handle, &view, |view, window, cx| {
            view.open(Selection::Channel(DRAFT_CHANNEL.into()), window, cx)
        });
        cx.update(|cx| assert!(!view.read(cx).has_subject(cx)));
        let back = step(cx, handle, &view, |view, window, cx| {
            view.open(Selection::Channel(THREADS_CHANNEL.into()), window, cx)
        });
        assert_eq!(back, holds("the plan", None));
        cx.update(|cx| {
            let view = view.read(cx);
            assert_eq!(view.subject.read(cx).value().as_ref(), "Release plan");
            assert!(!view.new_post_open);
        });
    }

    #[gpui_kit::test]
    fn the_subject_of_an_own_post_can_be_edited_in_a_threads_channel(cx: &mut TestAppContext) {
        let (handle, view, store) = channel_view(cx, THREADS_CHANNEL);
        let mut own = store
            .messages(THREADS_CHANNEL, None, 50)
            .unwrap()
            .into_iter()
            .find(|post| {
                post.reply_to_id.is_none()
                    && post.sender_id.as_deref() == Some(crate::demo::DEMO_USER_ID)
            })
            .unwrap();
        own.subject = Some("Old title".into());
        store.upsert_messages(std::slice::from_ref(&own)).unwrap();
        step(cx, handle, &view, |view, window, cx| {
            view.sync_chat_subject(cx);
            view.begin_edit(&own.message_id, window, cx);
        });
        cx.update(|cx| {
            let view = view.read(cx);
            let composer = view.composer.read(cx);
            assert!(composer.is_editing_post());
            assert_eq!(view.subject.read(cx).value().as_ref(), "Old title");
        });
        step(cx, handle, &view, |view, window, cx| {
            view.restore_subject(Some("New title"), window, cx)
        });
        let submitted = std::rc::Rc::new(std::cell::Cell::new(None));
        let saved = submitted.clone();
        let composer = cx.update(|cx| view.read(cx).composer.clone());
        let _subscription = cx.update(|cx| {
            cx.subscribe(&composer, move |_, event, _| {
                if let super::ComposerEvent::Submit(outgoing) = event {
                    saved.set(Some(outgoing.clone()));
                }
            })
        });
        cx.update_window(handle, |_, window, cx| {
            composer.update(cx, |composer, cx| composer.submit_current(window, cx))
        })
        .unwrap();
        let edit = submitted.take().expect("the edit is sent");
        assert_eq!(edit.subject.as_deref(), Some("New title"));
        assert!(edit.edit.is_some_and(|edit| edit.post));
    }

    fn type_a_titled_post(
        view: &mut ConversationView,
        window: &mut gpui_kit::Window,
        cx: &mut gpui_kit::Context<ConversationView>,
    ) {
        view.sync_chat_subject(cx);
        view.restore_subject(Some("Release plan"), window, cx);
        view.set_composer_text("the plan", window, cx);
    }

    #[gpui_kit::test]
    fn a_failed_post_comes_back_with_its_subject_and_text(cx: &mut TestAppContext) {
        let (handle, view, _) = channel_view(cx, THREADS_CHANNEL);
        step(cx, handle, &view, type_a_titled_post);
        cx.update_window(handle, |_, window, cx| {
            view.update(cx, |view, cx| {
                let mut outgoing = view.composer.read(cx).unsent(cx).unwrap();
                outgoing.subject = view.take_subject(window, cx);
                assert_eq!(outgoing.subject.as_deref(), Some("Release plan"));
                // What a send does: the box is emptied while the post is on its way.
                view.set_composer_text("", window, cx);
                assert!(!view.has_subject(cx));
                assert!(view.composer.read(cx).unsent(cx).is_none());
                view.restore_unsent("Could not send", &outgoing, None, window, cx);
                let composer = view.composer.read(cx);
                assert_eq!(composer.unsent(cx).unwrap().text(), "the plan");
                assert_eq!(view.subject.read(cx).value().as_ref(), "Release plan");
                assert!(view.notice.is_some(), "the user is told");
                assert!(!view.new_post_open, "no card opens for it");
                assert!(composer.has_chat_subject());
            });
        })
        .unwrap();
    }

    #[gpui_kit::test]
    fn an_unsent_titled_post_is_there_after_a_restart(cx: &mut TestAppContext) {
        let (handle, view, store) = channel_view(cx, THREADS_CHANNEL);
        step(cx, handle, &view, type_a_titled_post);
        cx.update(|cx| {
            let composer = view.read(cx).composer.clone();
            composer.update(cx, |composer, cx| composer.save_draft_now(cx));
        });
        let (second, restarted) = channel_view_in(cx, &store, THREADS_CHANNEL);
        let text = step(cx, second, &restarted, |_, _, _| {});
        assert_eq!(text, holds("the plan", None));
        cx.update(|cx| {
            let view = restarted.read(cx);
            assert_eq!(view.subject.read(cx).value().as_ref(), "Release plan");
            assert!(!view.new_post_open);
        });
        // A title without any text is a draft as well.
        step(cx, second, &restarted, |view, window, cx| {
            view.set_composer_text("", window, cx);
            view.composer
                .update(cx, |composer, cx| composer.save_draft_now(cx));
        });
        let (third, again) = channel_view_in(cx, &store, THREADS_CHANNEL);
        step(cx, third, &again, |_, _, _| {});
        cx.update(|cx| {
            let view = again.read(cx);
            assert_eq!(view.subject.read(cx).value().as_ref(), "Release plan");
        });
    }

    #[gpui_kit::test]
    fn the_subject_does_not_follow_the_user_into_a_chat(cx: &mut TestAppContext) {
        let (handle, view, _) = channel_view(cx, THREADS_CHANNEL);
        step(cx, handle, &view, type_a_titled_post);
        step(cx, handle, &view, |view, window, cx| {
            view.open(Selection::Chat("demo-chat-1".into()), window, cx)
        });
        cx.update_window(handle, |_, window, cx| window.render_frame(cx))
            .unwrap();
        step(cx, handle, &view, |view, window, cx| {
            view.set_composer_text("hello", window, cx)
        });
        cx.update(|cx| {
            let composer = view.read(cx).composer.read(cx);
            assert!(!composer.has_chat_subject());
            assert_eq!(composer.unsent(cx).unwrap().subject, None);
        });
        // The new chat takes the box as well.
        step(cx, handle, &view, |view, window, cx| {
            view.enter_draft(window, cx)
        });
        cx.update_window(handle, |_, window, cx| window.render_frame(cx))
            .unwrap();
        cx.update(|cx| assert!(!view.read(cx).composer.read(cx).has_chat_subject()));
    }

    #[gpui_kit::test]
    fn starting_a_post_puts_the_cursor_in_the_chat_composer(cx: &mut TestAppContext) {
        let (handle, view, _) = channel_view(cx, THREADS_CHANNEL);
        step(cx, handle, &view, |view, window, cx| {
            view.start_channel_post(window, cx)
        });
        cx.update_window(handle, |_, window, cx| {
            window.render_frame(cx);
            let composer = view.read(cx).composer.clone();
            assert!(composer.read(cx).has_focus(window, cx));
        })
        .unwrap();
    }

    #[gpui_kit::test]
    fn an_inline_reply_survives_opening_a_thread(cx: &mut TestAppContext) {
        let (handle, view, _) = view_of(cx, Selection::Channel(DRAFT_CHANNEL.into()));
        step(cx, handle, &view, |view, window, cx| {
            view.open_reply_editor("t1".into(), None, window, cx);
            let reply = view.reply_composer().cloned().unwrap();
            reply.update(cx, |reply, cx| reply.set_text("inline", window, cx));
            view.open_thread("meet-1".into(), window, cx);
        });
        step(cx, handle, &view, |view, window, cx| {
            view.back_to_threads(cx);
            view.open_reply_editor("t1".into(), None, window, cx);
        });
        cx.update(|cx| {
            let reply = view.read(cx).reply_composer().cloned().unwrap();
            assert_eq!(reply.read(cx).unsent(cx).unwrap().text(), "inline");
        });
    }

    #[gpui_kit::test]
    fn channel_meeting_drafts_are_private_to_the_post_and_drop_foreign_quotes(
        cx: &mut TestAppContext,
    ) {
        cx.update(gpui_kit::init);
        let store = Arc::new(Store::open_in_memory().unwrap());
        crate::demo::seed(&store);
        let channel = "demo-channel-1-1";
        cx.update(|cx| {
            let app = cx.new(|_| AppState::new(store.clone(), Mode::default()));
            let open = |root: &str, cx: &mut gpui_kit::App| {
                let chat = CallChat {
                    selection: Selection::Channel(channel.into()),
                    thread_root: Some(root.into()),
                };
                gpui_kit::open_window(WindowOptions::default(), cx, |window, cx| {
                    cx.new(|cx| ConversationView::for_call(app.clone(), &chat, window, cx))
                })
                .unwrap()
            };
            let (handle, view) = open("meet-1", cx);
            cx.update_window(handle, |_, window, cx| {
                view.update(cx, |view, cx| {
                    view.begin_reply("meet-1-r1", window, cx);
                    view.set_composer_text("Meeting draft", window, cx);
                    view.composer
                        .update(cx, |composer, cx| composer.save_draft_now(cx));
                });
            })
            .unwrap();

            assert!(store.draft(channel).unwrap().is_none());
            let (_, other) = open("t1", cx);
            assert!(other.read(cx).composer.read(cx).is_empty(cx));
            let (_, reopened) = open("meet-1", cx);
            let composer = reopened.read(cx).composer.read(cx);
            assert_eq!(composer.unsent(cx).unwrap().text(), "Meeting draft");
            assert!(composer.quotes("meet-1-r1"));

            // Simulate a stored quote whose message belongs to a different post.
            let mut draft = store
                .draft(&format!("{channel};messageid=meet-1"))
                .unwrap()
                .unwrap();
            draft.conversation_id = format!("{channel};messageid=t1");
            store.save_draft(&draft).unwrap();
            let (_, restored) = open("t1", cx);
            let composer = restored.read(cx).composer.read(cx);
            assert_eq!(composer.unsent(cx).unwrap().text(), "Meeting draft");
            assert!(!composer.has_replies());
        });
    }

    #[gpui_kit::test]
    fn a_short_newest_first_feed_does_not_follow_older_pages(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let store = Arc::new(Store::open_in_memory().unwrap());
        crate::demo::seed(&store);
        let channel = "demo-channel-1-1";
        let start = store.messages(channel, None, 1).unwrap()[0].created_at;
        // One long meeting fills the first database page but only one post
        // on screen. Further pages contain enough posts to fill the viewport.
        let records: Vec<_> = (0..super::CHANNEL_OPEN_LIMIT + 200)
            .map(|i| store::MessageRecord {
                conversation_id: channel.into(),
                message_id: format!("post-{i}"),
                reply_to_id: (i > 200).then(|| "post-200".into()),
                sender_id: Some("user-demo".into()),
                sender_name: Some("Demo".into()),
                created_at: start + chrono::Duration::seconds(i as i64 + 1),
                body_html: "<p>Message</p>".into(),
                links_json: "[]".into(),
                attachments_json: "[]".into(),
                reactions_json: "[]".into(),
                mentions_json: "[]".into(),
                ..Default::default()
            })
            .collect();
        store.upsert_messages(&records).unwrap();
        let (handle, view) = cx.update(|cx| {
            let app = cx.new(|_| {
                let mut state = AppState::new(store, Mode::default());
                state.selection = Some(Selection::Channel(channel.into()));
                state
            });
            gpui_kit::open_window(WindowOptions::default(), cx, |window, cx| {
                cx.new(|cx| ConversationView::new(app, window, cx))
            })
            .unwrap()
        });
        cx.run_until_parked();
        let render_pages = |cx: &mut TestAppContext| {
            for _ in 0..6 {
                cx.update_window(handle, |_, window, cx| window.render_frame(cx))
                    .unwrap();
            }
            cx.update(|cx| view.read(cx).current.as_ref().unwrap().loaded_count)
        };
        let loaded = render_pages(cx);
        cx.update(|cx| {
            assert_eq!(
                loaded,
                super::CHANNEL_OPEN_LIMIT + super::OLDER_CACHED_ROWS,
                "one older page fills the short viewport"
            );
            assert_eq!(view.read(cx).scroller.read(cx).top_item(), 0);
            view.update(cx, |this, cx| {
                this.scroll_messages(super::MessageScroll::Bottom, cx);
            });
        });
        let after_scroll = render_pages(cx);
        assert_eq!(
            after_scroll,
            loaded + super::OLDER_CACHED_ROWS,
            "End should fetch one page without chasing the loader"
        );
    }

    #[gpui_kit::test]
    fn a_reply_to_the_top_post_does_not_take_an_oldest_first_feed_along(cx: &mut TestAppContext) {
        use crate::chat_settings_actions::ChannelPostOrder;

        cx.update(gpui_kit::init);
        let store = Arc::new(Store::open_in_memory().unwrap());
        crate::demo::seed(&store);
        let channel = "demo-channel-1-1";
        let start = store.messages(channel, None, 1).unwrap()[0].created_at;
        let record = |id: String, seconds: i64, reply_to: Option<&str>| store::MessageRecord {
            conversation_id: channel.into(),
            message_id: id,
            reply_to_id: reply_to.map(str::to_owned),
            sender_id: Some("user-demo".into()),
            sender_name: Some("Demo".into()),
            created_at: start + chrono::Duration::seconds(seconds),
            body_html: "<p>Message</p>".into(),
            links_json: "[]".into(),
            attachments_json: "[]".into(),
            reactions_json: "[]".into(),
            mentions_json: "[]".into(),
            ..Default::default()
        };
        let posts: Vec<_> = (1..=super::CHANNEL_OPEN_LIMIT as i64 + 5)
            .map(|index| record(format!("post-{index}"), index, None))
            .collect();
        store.upsert_messages(&posts).unwrap();
        let (view, app) = cx.update(|cx| {
            let app = cx.new(|_| {
                let mut state = AppState::new(store.clone(), Mode::default());
                state.selection = Some(Selection::Channel(channel.into()));
                state
            });
            let shared = app.clone();
            let (_, view) = gpui_kit::open_window(WindowOptions::default(), cx, |window, cx| {
                cx.new(|cx| ConversationView::new(shared, window, cx))
            })
            .unwrap();
            (view, app)
        });
        cx.run_until_parked();
        cx.update(|cx| {
            app.update(cx, |state, cx| {
                state.set_channel_post_order(ChannelPostOrder::OldestFirst, cx)
            });
        });
        cx.update(|cx| {
            view.update(cx, |view, cx| {
                view.scroller.update(cx, |scroller, cx| {
                    scroller.stop_following();
                    assert!(scroller.scroll_to_item(0, cx));
                });
                assert!(matches!(view.rows.borrow()[0], Row::LoadOlder));
                let (top_post, next_post) = {
                    let rows = view.rows.borrow();
                    (rows[1].key().to_owned(), rows[2].key().to_owned())
                };
                store
                    .upsert_messages(&[record("reply".into(), 1000, Some(&top_post))])
                    .unwrap();

                // Older posts arrive on their own in the same update.
                view.current.as_mut().unwrap().loaded_limit += 40;
                view.rebuild(false, cx);

                assert_eq!(view.rows.borrow().last().unwrap().key(), top_post);
                let top = view.scroller.read(cx).top_item();
                assert_eq!(view.rows.borrow()[top].key(), next_post);
            });
        });
    }

    #[gpui_kit::test]
    fn channel_post_order_flips_rows_and_loader_position_on_change(cx: &mut TestAppContext) {
        use crate::chat_settings_actions::ChannelPostOrder;

        cx.update(gpui_kit::init);
        let store = Arc::new(Store::open_in_memory().unwrap());
        crate::demo::seed(&store);
        let channel_id = store
            .sidebar()
            .unwrap()
            .teams
            .iter()
            .flat_map(|team| team.channels.iter())
            .find(|channel| !store.messages(&channel.id, None, 1).unwrap().is_empty())
            .expect("demo seeds a channel with posts")
            .id
            .clone();
        let oldest_seeded = store.messages(&channel_id, None, 1000).unwrap()[0].created_at;
        let older: Vec<_> = (1..=(super::CHANNEL_OPEN_LIMIT as i64 + 5))
            .map(|minute| store::MessageRecord {
                conversation_id: channel_id.clone(),
                message_id: format!("older-post-{minute:03}"),
                sender_id: Some("user-older".into()),
                sender_name: Some("Older Example".into()),
                created_at: oldest_seeded - chrono::Duration::minutes(minute),
                body_html: format!("<p>older post {minute}</p>"),
                links_json: "[]".into(),
                attachments_json: "[]".into(),
                reactions_json: "[]".into(),
                mentions_json: "[]".into(),
                ..Default::default()
            })
            .collect();
        store.upsert_messages(&older).unwrap();

        let (view, app) = cx.update(|cx| {
            let app = cx.new(|_| {
                let mut state = AppState::new(store, Mode::default());
                state.selection = Some(Selection::Channel(channel_id.clone()));
                state
            });
            let shared = app.clone();
            let (_, view) = gpui_kit::open_window(WindowOptions::default(), cx, |window, cx| {
                cx.new(|cx| ConversationView::new(shared, window, cx))
            })
            .unwrap();
            (view, app)
        });
        cx.run_until_parked();

        // Default: newest activity first, loader at the bottom.
        let (first_key_newest, last_post_key_newest) = cx.update(|cx| {
            let rows = view.read(cx).rows.borrow();
            assert!(matches!(rows.last(), Some(Row::LoadOlder)));
            let first = rows.first().unwrap().key().to_owned();
            let last_post = rows[rows.len() - 2].key().to_owned();
            (first, last_post)
        });

        // Switch to oldest first: loader moves to top, order reverses.
        cx.update(|cx| {
            app.update(cx, |state, cx| {
                state.set_channel_post_order(ChannelPostOrder::OldestFirst, cx)
            });
        });
        cx.update(|cx| {
            let rows = view.read(cx).rows.borrow();
            assert!(matches!(rows.first(), Some(Row::LoadOlder)));
            assert_eq!(rows[1].key(), last_post_key_newest);
            assert_eq!(rows.last().unwrap().key(), first_key_newest);
        });

        // Paging older posts in OldestFirst loads more posts while keeping newest at the bottom.
        cx.update(|cx| {
            let before = view.read(cx).rows.borrow().len();
            view.update(cx, |this, cx| this.request_older(cx));
            let rows = view.read(cx).rows.borrow();
            assert!(rows.len() > before);
            assert!(!matches!(rows.first(), Some(Row::LoadOlder)));
            assert_eq!(rows.last().unwrap().key(), first_key_newest);
        });

        // Entering a thread and changing the order invalidates feed_stash so back_to_threads resets cleanly.
        cx.update(|cx| {
            view.update(cx, |this, cx| {
                this.enter_thread_mode(first_key_newest.clone(), cx);
            });
            assert!(view.read(cx).feed_stash.is_some());
            app.update(cx, |state, cx| {
                state.set_channel_post_order(ChannelPostOrder::NewestFirst, cx)
            });
        });
        cx.update(|cx| {
            assert!(view.read(cx).feed_stash.is_none());
            view.update(cx, |this, cx| this.back_to_threads(cx));
        });
        cx.update(|cx| {
            let rows = view.read(cx).rows.borrow();
            assert_eq!(rows.first().unwrap().key(), first_key_newest);
        });
    }

    #[gpui_kit::test]
    fn a_key_opens_the_reactions_of_the_newest_message(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let store = Arc::new(Store::open_in_memory().unwrap());
        crate::demo::seed(&store);
        let newest = store.messages("demo-chat-mara", None, 1).unwrap()[0]
            .message_id
            .clone();
        let mode = Mode {
            demo: true,
            ..Default::default()
        };
        let app = cx.new(|_| AppState::new(store, mode));
        let (handle, view) = cx.update(|cx| {
            gpui_kit::open_window(WindowOptions::default(), cx, |window, cx| {
                cx.new(|cx| {
                    ConversationView::popped_out(
                        app,
                        Selection::Chat("demo-chat-mara".into()),
                        None,
                        window,
                        cx,
                    )
                })
            })
            .unwrap()
        });
        let mut visual = gpui_kit::VisualTestContext::from_window(handle, cx);
        visual.run_until_parked();
        let state = |visual: &mut gpui_kit::VisualTestContext| {
            visual.run_until_parked();
            visual.update(|window, cx| {
                let view = view.read(cx);
                (
                    view.toolbar_pinned.clone(),
                    view.keyed_picker.is_some(),
                    view.focus_handle.is_focused(window),
                )
            })
        };
        visual.update(|window, cx| {
            view.update(cx, |view, cx| {
                view.focus_page(window, cx);
                view.react_to_latest(window, cx);
            })
        });
        assert_eq!(state(&mut visual), (Some(newest), true, false));
        visual.simulate_keystrokes("escape");
        assert_eq!(state(&mut visual), (None, false, true));
    }

    #[gpui_kit::test]
    fn pinned_chat_follows_rekey_without_losing_the_live_draft(cx: &mut TestAppContext) {
        use crate::backend::BackendEvent;
        use teams_core::CoreEvent;

        cx.update(gpui_kit::init);
        let store = Arc::new(Store::open_in_memory().unwrap());
        let app = cx.new(|_| AppState::new(store.clone(), Mode::default()));
        let (handle, view) = cx.update(|cx| {
            gpui_kit::open_window(WindowOptions::default(), cx, |window, cx| {
                cx.new(|cx| {
                    ConversationView::popped_out(
                        app.clone(),
                        Selection::Chat("old".into()),
                        None,
                        window,
                        cx,
                    )
                })
            })
            .unwrap()
        });
        cx.update_window(handle, |_, window, cx| {
            view.update(cx, |view, cx| {
                view.set_composer_text("follow up", window, cx)
            });
        })
        .unwrap();
        let rekey = |old_id: &str, new_id: &str, cx: &mut TestAppContext| {
            let kept_target_draft = store.rekey_chat(old_id, new_id).unwrap();
            app.update(cx, |state, cx| {
                state.apply(
                    BackendEvent::Core(CoreEvent::ChatRekeyed {
                        old_id: old_id.into(),
                        new_id: new_id.into(),
                        kept_target_draft,
                    }),
                    cx,
                );
            });
            cx.run_until_parked();
        };
        rekey("old", "new", cx);
        cx.update(|cx| {
            let view = view.read(cx);
            assert_eq!(view.conversation_id().as_deref(), Some("new"));
            let draft = view.composer.read(cx).unsent(cx).unwrap();
            assert_eq!(draft.draft.plain_text(), "follow up");
        });
        assert_eq!(store.draft("new").unwrap().unwrap().preview, "follow up");
        assert!(store.draft("old").unwrap().is_none());

        // A second redirect into a chat with its own draft must not replace it on save.
        let mut existing = store.draft("new").unwrap().unwrap();
        existing.conversation_id = "canonical".into();
        store.save_draft(&existing).unwrap();
        cx.update_window(handle, |_, window, cx| {
            view.update(cx, |view, cx| {
                view.set_composer_text("new edit", window, cx)
            });
        })
        .unwrap();
        rekey("new", "canonical", cx);
        cx.update(|cx| {
            let composer = view.read(cx).composer.clone();
            assert_eq!(
                composer.read(cx).unsent(cx).unwrap().draft.plain_text(),
                "new edit"
            );
            composer.update(cx, |composer, cx| composer.save_draft_now(cx));
        });
        assert_eq!(
            store.draft("canonical").unwrap().unwrap().preview,
            "follow up"
        );
    }

    #[gpui_kit::test]
    fn personal_account_downloads_ams_file_instead_of_failing_not_connected(
        cx: &mut TestAppContext,
    ) {
        use std::time::Duration;

        use session::{
            App as SessionApp, BoxFuture, Diagnosis, OpenedTab, Session, SessionConfig, TabChannel,
            Transport,
        };

        use crate::downloads::DownloadKey;
        use crate::i18n::tr;
        use crate::runtime;

        struct PersonalFileTab {
            base64_payload: &'static str,
        }

        impl Transport for PersonalFileTab {
            fn check(&self) -> BoxFuture<'_, session::Result<()>> {
                Box::pin(async { Ok(()) })
            }

            fn open(
                &self,
                app: SessionApp,
                events: bool,
            ) -> BoxFuture<'_, session::Result<Option<OpenedTab>>> {
                assert_eq!(app, SessionApp::Personal);
                let mut tab = TabChannel::new(events);
                let encoded = self.base64_payload;
                Box::pin(async move {
                    tokio::spawn(async move {
                        while let Some(call) = tab.commands.recv().await {
                            let expression = call.params["expression"].as_str().unwrap_or_default();
                            let value = if expression.contains("missing-object") {
                                serde_json::json!({
                                    "status": 404,
                                    "body": "not found",
                                })
                            } else {
                                serde_json::json!({
                                    "status": 200,
                                    "body": {
                                        "base64": encoded,
                                        "contentType": "application/pdf",
                                    }
                                })
                            };
                            call.respond(Ok(serde_json::json!({ "result": { "value": value } })));
                        }
                    });
                    Ok(Some((tab.control, tab.events)))
                })
            }

            fn wake(&self, _: SessionApp) -> BoxFuture<'_, session::Result<()>> {
                Box::pin(async { Ok(()) })
            }

            fn diagnose(
                &self,
                _: &'static [SessionApp],
            ) -> BoxFuture<'_, session::Result<Diagnosis>> {
                Box::pin(async { Ok(Diagnosis::default()) })
            }
        }

        cx.executor().allow_parking();
        cx.update(gpui_kit::init);
        let store = Arc::new(Store::open_in_memory().unwrap());
        let session = runtime::spawn(async {
            Session::with_transport(
                Arc::new(PersonalFileTab {
                    // "personal-attachment-bytes"
                    base64_payload: "cGVyc29uYWwtYXR0YWNobWVudC1ieXRlcw==",
                }),
                SessionConfig::for_personal(),
            )
            .await
            .unwrap()
        })
        .blocking_recv()
        .unwrap();

        let (view, app) = cx.update(|cx| {
            let app = cx.new(|_| {
                let mut state = AppState::new(store, Mode::default());
                state.personal_session = Some(session);
                state
            });
            let shared = app.clone();
            let (_, view) = gpui_kit::open_window(WindowOptions::default(), cx, |window, cx| {
                cx.new(|cx| ConversationView::new(shared, window, cx))
            })
            .unwrap();
            (view, app)
        });

        let directory = tempfile::tempdir().unwrap();
        let target = directory.path().join("report.pdf");
        let ams_url = "https://eu-api.asm.skype.com/v1/objects/0-weu-d1-abc/views/original";
        let key = DownloadKey::new("19:personal@thread.v2", "m1", ams_url);
        let card = FileCard {
            name: "report.pdf".into(),
            kind: FileKind::Pdf,
            content_type: Some("application/pdf".into()),
            size: None,
            open_url: ams_url.into(),
        };

        cx.update(|cx| {
            view.update(cx, |this, cx| {
                this.start_download(
                    key.clone(),
                    card,
                    DownloadSource::Share,
                    target.clone(),
                    false,
                    cx,
                );
            });
        });

        let wait_settled = |cx: &mut TestAppContext, key: &DownloadKey| {
            let deadline = std::time::Instant::now() + Duration::from_secs(10);
            while std::time::Instant::now() < deadline {
                cx.run_until_parked();
                let state = cx.update(|cx| app.read(cx).downloads.state(key).cloned());
                if !matches!(state, Some(crate::downloads::DownloadState::Saving(_))) {
                    return state;
                }
                std::thread::sleep(Duration::from_millis(10));
            }
            cx.update(|cx| app.read(cx).downloads.state(key).cloned())
        };

        assert_eq!(
            wait_settled(cx, &key),
            Some(crate::downloads::DownloadState::Saved(target.clone()))
        );
        assert_eq!(
            std::fs::read(&target).unwrap(),
            b"personal-attachment-bytes"
        );

        // Non-AMS links on personal accounts report an unsupported-link reason, not "not connected".
        let unsupported_url = "https://1drv.ms/b/s!example";
        let unsupported_key = DownloadKey::new("19:personal@thread.v2", "m2", unsupported_url);
        let unsupported_target = directory.path().join("other.pdf");
        let unsupported_card = FileCard {
            name: "other.pdf".into(),
            kind: FileKind::Pdf,
            content_type: None,
            size: None,
            open_url: unsupported_url.into(),
        };
        cx.update(|cx| {
            view.update(cx, |this, cx| {
                this.start_download(
                    unsupported_key.clone(),
                    unsupported_card,
                    DownloadSource::Share,
                    unsupported_target.clone(),
                    false,
                    cx,
                );
            });
        });
        match wait_settled(cx, &unsupported_key) {
            Some(crate::downloads::DownloadState::Failed(reason)) => {
                assert_ne!(reason, tr("conversation.notice.not_connected"));
                assert_eq!(reason, tr("notice.personal_link_download_unavailable"));
            }
            other => panic!("expected Failed for non-AMS personal link, got {other:?}"),
        }
        assert!(!unsupported_target.exists());

        // File library downloads fail cleanly without creating a target file on personal accounts.
        let library_key = DownloadKey::new("19:personal@thread.v2", "m2-lib", ams_url);
        let library_target = directory.path().join("library.pdf");
        let library_card = FileCard {
            name: "library.pdf".into(),
            kind: FileKind::Pdf,
            content_type: Some("application/pdf".into()),
            size: None,
            open_url: ams_url.into(),
        };
        let library_file = teams_core::LibraryFile {
            drive_id: "drive-1".into(),
            item_id: "item-1".into(),
            name: "library.pdf".into(),
            size: 12,
            cached_url: None,
            version_id: None,
        };
        cx.update(|cx| {
            view.update(cx, |this, cx| {
                this.start_download(
                    library_key.clone(),
                    library_card,
                    DownloadSource::Library(library_file),
                    library_target.clone(),
                    false,
                    cx,
                );
            });
        });
        match wait_settled(cx, &library_key) {
            Some(crate::downloads::DownloadState::Failed(reason)) => {
                assert_eq!(reason, tr("notice.personal_library_download_unavailable"));
            }
            other => panic!("expected Failed for personal library download, got {other:?}"),
        }
        assert!(!library_target.exists());

        // A 404 AMS response fails and cleans up its temporary .part file.
        let missing_url = "https://eu-api.asm.skype.com/v1/objects/missing-object/views/original";
        let missing_key = DownloadKey::new("19:personal@thread.v2", "m2-404", missing_url);
        let missing_target = directory.path().join("missing.pdf");
        let missing_card = FileCard {
            name: "missing.pdf".into(),
            kind: FileKind::Pdf,
            content_type: Some("application/pdf".into()),
            size: None,
            open_url: missing_url.into(),
        };
        cx.update(|cx| {
            view.update(cx, |this, cx| {
                this.start_download(
                    missing_key.clone(),
                    missing_card,
                    DownloadSource::Share,
                    missing_target.clone(),
                    false,
                    cx,
                );
            });
        });
        assert!(matches!(
            wait_settled(cx, &missing_key),
            Some(crate::downloads::DownloadState::Failed(_))
        ));
        assert!(!missing_target.exists());
        assert!(
            std::fs::read_dir(directory.path())
                .unwrap()
                .filter_map(Result::ok)
                .all(|entry| !entry.file_name().to_string_lossy().ends_with(".part")),
            "failed personal download must not leave a .part file behind"
        );

        // When neither work engine nor personal session is connected, "not connected" stays.
        cx.update(|cx| app.update(cx, |state, _| state.personal_session = None));
        let disconnected_key = DownloadKey::new("19:personal@thread.v2", "m3", ams_url);
        let disconnected_card = FileCard {
            name: "offline.pdf".into(),
            kind: FileKind::Pdf,
            content_type: None,
            size: None,
            open_url: ams_url.into(),
        };
        cx.update(|cx| {
            view.update(cx, |this, cx| {
                this.start_download(
                    disconnected_key.clone(),
                    disconnected_card,
                    DownloadSource::Share,
                    directory.path().join("offline.pdf"),
                    false,
                    cx,
                );
            });
        });
        assert_eq!(
            cx.update(|cx| app.read(cx).downloads.state(&disconnected_key).cloned()),
            Some(crate::downloads::DownloadState::Failed(tr(
                "conversation.notice.not_connected"
            )))
        );
    }
}
