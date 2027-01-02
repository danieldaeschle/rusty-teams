use std::cell::Cell;
use std::collections::{HashMap, HashSet};
use std::ops::Range;
use std::rc::Rc;
use std::time::{Duration, Instant};

use chrono::{DateTime, Utc};
use gpui_kit::component::{
    ActiveTheme as _, Sizable as _,
    button::ButtonVariants as _,
    input::{
        InlineToken, InputContent, InputEvent, InputState, Paste, RangeDecorationCollection,
        TextDecoration, TextDecorationCollection, TextareaMode, TextareaState,
    },
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use teams_core::{
    CODE_HEADER_MARK, CUSTOM_EMOJI_MARK, Draft, Edit, EnterKeyBehavior, FormatState, MarkKind,
    MentionCandidate, MentionInput, OBJECT_MARK, TABLE_MARK, TypingStyle, UpArrowBehavior,
    UploadedFile, changed_span, map_offset, reverse_edits,
};

pub mod agent_actions;
mod alt_text;
pub mod app_picker;
mod attach_menu;
pub mod clip_dialog;
mod cloud_picker;
mod code_language;
mod cross_post;
mod custom_emoji;
pub mod delivery;
mod drafts;
mod emoji_pictures;
mod enter_hint;
mod format_menus;
pub mod link_access;
pub mod markdown;
mod menu_keys;
mod menu_press;
pub mod plus_menu;
mod post;
pub mod rewrite;
#[cfg(any(test, feature = "test-support"))]
pub use post::CHAT_SUBJECT_TAG;
pub use post::SUBJECT_PLACEHOLDER;
#[cfg(any(test, feature = "test-support"))]
pub use post::{
    POST_ANNOUNCEMENT_TAG, POST_ANNOUNCEMENT_TOGGLE_TAG, POST_AUDIENCE_TAG, POST_CARD_DIVIDER_TAG,
    POST_CARD_FOOTER_TAG, POST_CARD_HEADER_TAG, POST_CARD_SEND_TAG, POST_CARD_SUBJECT_TAG,
};
mod rule;
mod schedule;
pub mod send_suggestion;
mod slash;
mod table;

mod history;
mod mentions;
mod render;
pub mod reply_limit;
mod spelling;
#[cfg(test)]
mod tests;
mod toolbar;
mod upload;
pub mod voice;
use history::step_kind;
use mentions::Copied;
#[cfg(any(test, feature = "test-support"))]
pub use mentions::active_mention;
use upload::{image_id, image_token};

use super::attachment_tray::{AttachmentTray, LoadedFile, UploadResult};
use super::draft_style::draft_style;
use super::emoji_popup::{self, EmojiPopup};
use super::format_toolbar::FormatButton;
use super::fun_picker::{FunPicker, FunPickerEvent};
use super::link_preview::ComposeLink;
use super::submitted_text::submitted_text;
use crate::active_locale::{ActiveLocale, follow_placeholder};
use crate::app_state::{AppEvent, AppState};
use crate::emoji;
use crate::i18n::tr;
pub use crate::outgoing::{EditPreview, KeptAttachments, MAX_REPLIES, Outgoing, ReplyPreview};
#[cfg(test)]
use crate::remote_image::RemoteImage;
use crate::theme;
use crate::typing::OutgoingTyping;
use format_menus::FormatPopup;
use slash::SlashPopup;
use table::{TableMenu, TablePicker, TableViews};

const MIN_ROWS: usize = 1;
const MAX_ROWS: usize = 8;
const MENTION_DEBOUNCE: Duration = Duration::from_millis(150);
const MENTION_LIMIT: usize = 8;
const LINK_PREVIEW_DEBOUNCE: Duration = Duration::from_millis(600);
const MENTION_QUERY_MAX_CHARS: usize = 32;
const MENTION_QUERY_MAX_WORDS: usize = 3;
const POPUP_WIDTH: f32 = 380.;
const POPUP_ROW_HEIGHT: f32 = 44.;
const POPUP_PADDING: f32 = 6.;
const POPUP_GAP: f32 = 6.;
pub const MENTION_POPUP_TAG: &str = "composer/mention-popup";
const DEMO_UPLOAD_STEPS: u8 = 10;
const SEND_DIVIDER_HEIGHT: f32 = 20.;
const COMPOSER_ICON_SIZE: f32 = 20.;
const COMPOSER_BUTTON_SIZE: f32 = 32.;
const COMPOSER_BUTTON_INSET: f32 = 6.;
pub const COMPOSER_BOX_TAG: &str = "composer";
pub const COMPOSER_ACTIONS_TAG: &str = "composer/actions";

pub const COMPOSER_STACKED_ACTIONS_TAG: &str = "composer/stacked-actions";
const STACKED_ACTIONS_WIDTH: f32 = 400.;
pub const COMPOSER_INPUT_TAG: &str = "composer/input";
pub const COMPOSER_SEND_TAG: &str = "composer/send";
pub const COMPOSER_FORMAT_TAG: &str = "composer/actions/format";
pub const COMPOSER_FORMAT_BAR_TAG: &str = "composer/format-bar";
pub const COMPOSER_FORMAT_DIVIDER_TAG: &str = "composer/format-bar/divider";
/// gpui-kit draws a `Size::Size` button's icon at this fraction of the button size.
const BUTTON_ICON_SCALE: f32 = 0.75;
const DEMO_UPLOAD_STEP: Duration = Duration::from_millis(120);
const DEMO_FAILURE_STEP: u8 = 6;
const HISTORY_LIMIT: usize = 200;
const PASTE_HINT_DURATION: Duration = Duration::from_secs(4);
const IMAGE_TOKEN_PREFIX: &str = "image-";

pub fn bind_keys(cx: &mut App) {
    super::shortcuts::bind_scopes(cx, &[super::shortcuts::Scope::Composer]);
    super::shortcuts::bind_composer_paging_keys(cx);
}

enum UploadEvent {
    /// Asked before the chat gets access: somebody from outside can have joined meanwhile.
    MayShare(tokio::sync::oneshot::Sender<bool>),
    Progress(u8),
    Uploaded(UploadedFile),
    Finished(UploadResult),
}

enum UploadHandle {
    Network(tokio::task::AbortHandle),
    Demo(Task<()>),
}

impl UploadHandle {
    fn cancel(self) {
        match self {
            UploadHandle::Network(handle) => handle.abort(),
            UploadHandle::Demo(task) => drop(task),
        }
    }
}

pub enum ComposerEvent {
    Submit(Box<Outgoing>),
    Schedule {
        outgoing: Box<Outgoing>,
        send_at: DateTime<Utc>,
    },
    EditLast,
    FocusMessages,
    Typing,
    Edited,
    ClosePost,
    RestorePost(Option<String>),
    ShowParticipants,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum MentionAction {
    AddSomeone,
    ShareContact,
}

struct MentionPopup {
    range: Range<usize>,
    query: String,
    candidates: Vec<MentionCandidate>,
    /// Offers "Add someone to the chat" as the row below the candidates.
    add_someone: bool,
    /// Offers "Share someone's contact info" as the last row.
    share_contact: bool,
    /// `None` while nobody matches: Enter then sends the message, unless a row was `displaced`.
    highlighted: Option<usize>,
    /// The user moved the highlight, so an answer for the same text keeps it.
    moved: bool,
    /// The highlighted row went away with an answer: Enter waits for a new pick.
    displaced: bool,
    scroll: ScrollHandle,
}

impl MentionPopup {
    fn row_count(&self) -> usize {
        self.candidates.len() + self.actions().len()
    }

    /// The rows below the candidates.
    fn actions(&self) -> Vec<MentionAction> {
        [
            (self.add_someone, MentionAction::AddSomeone),
            (self.share_contact, MentionAction::ShareContact),
        ]
        .into_iter()
        .filter_map(|(offered, action)| offered.then_some(action))
        .collect()
    }

    fn action_at(&self, row: usize) -> Option<MentionAction> {
        let index = row.checked_sub(self.candidates.len())?;
        self.actions().get(index).copied()
    }

    /// The action rows are outside the list and always in view.
    fn scroll_to_highlighted(&self) {
        if let Some(row) = self.highlighted.filter(|row| *row < self.candidates.len()) {
            self.scroll.scroll_to_item(row);
        }
    }
}

/// An automatic edit Backspace takes back while nothing changed since.
struct Conversion {
    value: String,
    cursor: usize,
    before: Draft,
    restore: Vec<Edit>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum StepKind {
    Typing {
        at: usize,
        after_space: bool,
    },
    Deleting {
        start: usize,
        end: usize,
    },
    CellTyping {
        table: usize,
        row: usize,
        column: usize,
    },
    /// A picture of a rich paste arriving after its text; it joins the paste's step.
    PastedImage,
    Other,
}

/// One state of the composer's own undo history: text, tokens, formatting and selection.
struct HistoryStep {
    draft: Draft,
    tokens: Vec<(Range<usize>, InlineToken)>,
    selection: Range<usize>,
    /// The table cell last used when the step was made.
    cell: Option<(String, teams_core::Cell)>,
    manual_code_headers: HashSet<String>,
    kind: StepKind,
}

struct LinkEditor {
    range: Range<usize>,
    /// The draft text `range` belongs to. The format bar or a loaded picture can change it.
    draft_text: String,
    /// What was selected before, for the way back into the message.
    selection: Range<usize>,
    /// `None` when the selection has more than one line or pictures a text field cannot hold.
    text: Option<Entity<InputState>>,
    field: Entity<InputState>,
    refused: bool,
    _edits: Subscription,
}

type DraftDecorations = (
    TextDecorationCollection<TextareaMode>,
    RangeDecorationCollection<TextareaMode>,
);

pub struct Composer {
    app: Entity<AppState>,
    input: Entity<TextareaState>,
    conversation_id: Option<String>,
    #[cfg(test)]
    prefetched_channel: Option<String>,
    /// Root post of the channel thread the box writes in: each thread keeps its own draft.
    draft_thread: Option<String>,
    inline: bool,
    replies: Vec<ReplyPreview>,
    editing: Option<EditPreview>,
    /// The number and the last known content, when the box holds an edit that Teams did not take.
    failed_edit: Option<(u64, Outgoing)>,
    /// The draft's attachments while a sent message is edited: `tray` holds the edit's then.
    tray_before_edit: Option<AttachmentTray>,
    /// The text the edit started from.
    edited_text: Option<String>,
    mention_inputs: HashMap<String, MentionInput>,
    mention_counter: usize,
    popup: Option<MentionPopup>,
    composed_text: Option<SharedString>,
    lookup: Option<Task<()>>,
    emoji_popup: Option<EmojiPopup>,
    emoji_dismissed_at: Option<usize>,
    /// From a completed shortcode's closing colon (exclusive) to the caret.
    pending_shortcode: Option<Range<usize>>,
    slash_popup: Option<SlashPopup>,
    slash_dismissed: bool,
    recent_emoji: emoji::Recent,
    conversion: Option<Conversion>,
    undone_value: Option<String>,
    previous_value: String,
    typing: OutgoingTyping,
    draft: Draft,
    decorations: DraftDecorations,
    spelling: spelling::Spelling,
    pending_style: Option<TypingStyle>,
    history: Vec<HistoryStep>,
    history_index: usize,
    /// The history step of a rich paste whose pictures are still loading.
    paste_step: Option<usize>,
    pasted_markdown: Option<String>,
    paste_hint: Option<Task<()>>,
    /// The clipboard HTML read of a paste in progress; dropped when the draft is replaced.
    paste: Option<Task<()>>,
    toolbar_dismissed: Option<Range<usize>>,
    mouse_selecting: bool,
    link_editor: Option<LinkEditor>,
    composer_bounds: Rc<Cell<Option<Bounds<Pixels>>>>,
    /// The menus of the buttons open below the box.
    menus_below: Cell<bool>,
    extra_input_width: Rc<Cell<Pixels>>,
    tray: AttachmentTray,
    uploads: HashMap<u64, UploadHandle>,
    demo_failed: HashSet<u64>,
    carry_images_into: Option<String>,
    /// The stored draft as this chat showed it, to tell whether the user changed it since.
    loaded_draft: drafts::DraftContent,
    preserve_stored_draft: Option<String>,
    kept_target_draft: Option<String>,
    draft_save: Option<Task<()>>,
    draft_writes: drafts::DraftWrites,
    saved_images: Option<drafts::ImageFingerprint>,
    /// The draft as this composer last loaded or stored it, `None` while that is not known.
    synced_draft: Option<drafts::DraftContent>,
    /// When that draft was saved, in milliseconds.
    synced_at: Option<i64>,
    schedule: Option<schedule::SchedulePopover>,
    voice: Option<voice::Voice>,
    voice_task: Option<Task<()>>,
    voice_turn: u64,
    unsent_voice: HashMap<String, std::sync::Arc<state::voice_messages::VoiceClip>>,
    /// What is on its way to Teams.
    scheduling: Option<schedule::ScheduledContent>,
    /// The uploaded files of that message, by tray item. Teams may already point at them, so
    /// nothing here deletes them until the request has failed.
    scheduled_files: Vec<(u64, teams_core::UploadedFile)>,
    /// The importance the message had: it goes back when the message is not scheduled.
    scheduled_importance: store::MessageImportance,
    scheduling_for: Option<String>,
    scheduling_thread: Option<String>,
    drawn_suggestion: send_suggestion::DrawnSuggestion,
    /// The subject of a post draft just loaded, until the view has put it in its field.
    restored_subject: Option<Option<String>>,
    /// With the pictures in it and the places of those still loading.
    draft_before_edit: Option<(Outgoing, Vec<u64>, HashMap<u64, usize>)>,
    pending_anchors: HashMap<u64, usize>,
    link: ComposeLink,
    fun_picker: Entity<FunPicker>,
    fun_open: Rc<Cell<bool>>,
    /// The GIFs open with the next frame, once the popover of the picker is there.
    gif_wanted: Rc<Cell<bool>>,
    tables: TableViews,
    table_counter: usize,
    table_picker: Option<TablePicker>,
    table_menu: Option<TableMenu>,
    /// The first line of the code block whose language menu is open.
    code_language_menu: Option<usize>,
    /// The first line of the code block whose "..." options menu is open.
    code_options_menu: Option<usize>,
    code_options_at: Point<Pixels>,
    /// Code block header token IDs whose language was chosen by the user.
    manual_code_headers: HashSet<String>,
    /// The next headers are of a loaded draft, which does not say who chose the language.
    code_headers_loaded: bool,
    format_popup: Option<FormatPopup>,
    /// The row of `format_popup` that the arrow keys went to.
    format_menu_row: Option<usize>,
    format_overflow: bool,
    format_bar: HashSet<String>,
    post_subject: Option<Entity<InputState>>,
    /// The subject line of a chat-style channel composer: it shows under the format bar, or while it has text.
    chat_subject: Option<Entity<InputState>>,
    #[cfg(target_os = "macos")]
    previous_subject: String,
    announcement: Option<post::AnnouncementDraft>,
    audience: Option<(String, usize)>,
    /// The channel whose size was asked for, until the answer, so typing does not ask again. It
    /// stays after a failure.
    audience_asked: Option<String>,
    active_cell: Option<(String, teams_core::Cell)>,
    table_selection: Option<(String, table::TableLine)>,
    cell_style: Option<(String, teams_core::Cell, TypingStyle)>,
    caret_before_table: usize,
    caret_text: String,
    importance: store::MessageImportance,
    rewrite: rewrite::RewritePanel,
    attach_menu: attach_menu::AttachMenu,
    cloud_picker: Option<(Entity<cloud_picker::CloudPicker>, Subscription)>,
    /// The reply in a thread goes to the chat as well. Like in Teams, for one message.
    share_in_main: bool,
    delivery_menu: bool,
    /// The new post is for the author and the moderators to answer.
    limit_replies: bool,
    reply_limit_menu: bool,
    /// The further channels of the post. `None` while it is for this channel alone.
    cross_post_channels: Option<Vec<String>>,
    cross_post_menu: bool,
    plus_menu: bool,
    app_picker: Option<app_picker::AppPicker>,
    /// What apps made for the message.
    app_cards: Vec<teams_core::OutgoingCard>,
    /// The menus that were open when the mouse button went down.
    menus_at_press: menu_press::OpenMenus,
    /// The mode this box last saw.
    writes_markdown: bool,
    previewing: bool,
    preview_focus: FocusHandle,
    message_look: Option<markdown::MessageLook>,
    _placeholder: Subscription,
    _subscriptions: [Subscription; 6],
}

impl EventEmitter<ComposerEvent> for Composer {}

/// With "Start a new line", plain Enter breaks the line and only Ctrl+Enter sends.
pub fn enter_starts_line(behavior: EnterKeyBehavior, shift: bool, secondary: bool) -> bool {
    behavior == EnterKeyBehavior::NewLine && !shift && !secondary
}

pub fn enter_behavior(setting: EnterKeyBehavior, expanded: bool) -> EnterKeyBehavior {
    if expanded {
        EnterKeyBehavior::NewLine
    } else {
        setting
    }
}

pub fn up_arrow_event(behavior: UpArrowBehavior) -> Option<ComposerEvent> {
    match behavior {
        UpArrowBehavior::EditLastMessage => Some(ComposerEvent::EditLast),
        UpArrowBehavior::NavigateToMessages => Some(ComposerEvent::FocusMessages),
        UpArrowBehavior::StayInCompose => None,
    }
}

pub fn is_plain_enter(event: &InputEvent) -> bool {
    matches!(event, InputEvent::PressEnter { shift: false, .. })
}

impl Composer {
    pub fn new(app: Entity<AppState>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let input = cx.new(|cx| {
            TextareaState::new(window, cx)
                .auto_grow(MIN_ROWS, MAX_ROWS)
                .submit_on_enter(true)
                .placeholder(tr("composer.placeholder"))
        });
        let placeholder = follow_placeholder(&input, || tr("composer.placeholder"), window, cx);
        let subscription = cx.subscribe_in(&input, window, Self::on_input_event);
        let observer = cx.observe_in(&input, window, |this, _, window, cx| {
            this.track_spelling_input(cx);
            this.redirect_caret_from_table(window, cx);
            this.follow_composition(window, cx);
            cx.notify();
        });
        let image_observer = cx.observe(&app, |this, _, cx| {
            this.follow_send_suggestion(cx);
            if this.link_image_pending(cx) || this.missing_pictures(cx).next().is_some() {
                cx.notify();
            }
        });
        let emoji_observer = cx.subscribe_in(&app, window, Self::on_emoji_event);
        let fun_picker = cx.new(|cx| FunPicker::new(app.clone(), window, cx));
        let picker_subscription = cx.subscribe_in(&fun_picker, window, Self::on_fun_pick);
        let locale_observer = cx.observe_global::<ActiveLocale>(|this, cx| {
            this.emoji_popup = None;
            this.update_emoji(cx);
            cx.notify();
        });
        let spelling_decorations = input.update(cx, |state, cx| {
            state.create_decorations_collection(Vec::new(), cx)
        });
        let decorations = input.update(cx, |state, cx| {
            (
                state.create_decorations_collection(Vec::new(), cx),
                state.create_range_decorations_collection(Vec::new(), cx),
            )
        });
        let spelling = spelling::Spelling::new(spelling_decorations, &app, cx);
        let recent_emoji = emoji::Recent::load(&app.read(cx).store);
        let writes_markdown = app.read(cx).markdown_mode;
        Composer {
            app,
            input,
            conversation_id: None,
            #[cfg(test)]
            prefetched_channel: None,
            draft_thread: None,
            inline: false,
            replies: Vec::new(),
            editing: None,
            failed_edit: None,
            tray_before_edit: None,
            edited_text: None,
            mention_inputs: HashMap::new(),
            mention_counter: 0,
            popup: None,
            composed_text: None,
            lookup: None,
            emoji_popup: None,
            emoji_dismissed_at: None,
            pending_shortcode: None,
            slash_popup: None,
            slash_dismissed: false,
            recent_emoji,
            conversion: None,
            undone_value: None,
            previous_value: String::new(),
            typing: OutgoingTyping::default(),
            draft: Draft::default(),
            decorations,
            spelling,
            pending_style: None,
            history: vec![HistoryStep {
                draft: Draft::default(),
                tokens: Vec::new(),
                selection: 0..0,
                cell: None,
                manual_code_headers: HashSet::new(),
                kind: StepKind::Other,
            }],
            history_index: 0,
            paste_step: None,
            pasted_markdown: None,
            paste_hint: None,
            paste: None,
            toolbar_dismissed: None,
            mouse_selecting: false,
            link_editor: None,
            composer_bounds: Rc::new(Cell::new(None)),
            menus_below: Cell::new(false),
            extra_input_width: Rc::new(Cell::new(px(0.))),
            tray: AttachmentTray::default(),
            uploads: HashMap::new(),
            demo_failed: HashSet::new(),
            carry_images_into: None,
            loaded_draft: None,
            preserve_stored_draft: None,
            kept_target_draft: None,
            draft_save: None,
            draft_writes: drafts::DraftWrites::default(),
            saved_images: None,
            synced_draft: None,
            synced_at: None,
            schedule: None,
            voice: None,
            voice_task: None,
            voice_turn: 0,
            unsent_voice: HashMap::new(),
            scheduling: None,
            scheduled_files: Vec::new(),
            scheduled_importance: store::MessageImportance::Normal,
            scheduling_for: None,
            scheduling_thread: None,
            drawn_suggestion: Default::default(),
            restored_subject: None,
            draft_before_edit: None,
            pending_anchors: HashMap::new(),
            link: ComposeLink::default(),
            fun_picker,
            fun_open: Rc::default(),
            gif_wanted: Rc::default(),
            tables: TableViews::default(),
            table_counter: 0,
            table_picker: None,
            table_menu: None,
            code_language_menu: None,
            code_options_menu: None,
            code_options_at: Point::default(),
            manual_code_headers: HashSet::new(),
            code_headers_loaded: false,
            format_popup: None,
            format_menu_row: None,
            format_overflow: false,
            format_bar: HashSet::new(),
            post_subject: None,
            chat_subject: None,
            #[cfg(target_os = "macos")]
            previous_subject: String::new(),
            announcement: None,
            audience: None,
            audience_asked: None,
            active_cell: None,
            table_selection: None,
            cell_style: None,
            caret_before_table: 0,
            caret_text: String::new(),
            importance: store::MessageImportance::Normal,
            rewrite: rewrite::RewritePanel::default(),
            attach_menu: attach_menu::AttachMenu::default(),
            cloud_picker: None,
            share_in_main: false,
            limit_replies: false,
            cross_post_channels: None,
            cross_post_menu: false,
            delivery_menu: false,
            reply_limit_menu: false,
            plus_menu: false,
            app_picker: None,
            app_cards: Vec::new(),
            menus_at_press: menu_press::OpenMenus::default(),
            writes_markdown,
            previewing: false,
            preview_focus: cx.focus_handle(),
            message_look: None,
            _placeholder: placeholder,
            _subscriptions: [
                subscription,
                observer,
                image_observer,
                emoji_observer,
                picker_subscription,
                locale_observer,
            ],
        }
    }

    fn on_input_event(
        &mut self,
        input: &Entity<TextareaState>,
        event: &InputEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        cx.notify();
        if matches!(event, InputEvent::Focus) {
            self.prefetch_mentions(cx);
        }
        if matches!(event, InputEvent::Focus | InputEvent::Change) {
            self.table_selection = None;
        }
        if matches!(event, InputEvent::Change) {
            self.previewing = false;
            self.on_change(window, cx);
            self.sync_text_pictures(window, cx);
            self.update_emoji(cx);
            self.update_mention(cx);
            if self.mentions_team_or_channel(cx) {
                self.load_audience(cx);
            }
            self.update_slash(cx);
            self.update_link_preview(cx);
            self.schedule_draft_save(cx);
            self.ask_send_suggestion(cx);
            self.schedule_spellcheck(true, cx);
            cx.emit(ComposerEvent::Edited);
        }
        // A held Enter opened this chat or picked a name: the user has not read what it would send.
        if window.key_is_held() {
            return;
        }
        let value = input.read(cx).value();
        if submitted_text(event, &value).is_some() || (is_plain_enter(event) && self.can_send(cx)) {
            self.submit_current(window, cx);
        }
    }

    pub fn close_popup(&mut self) {
        self.close_mention_popup();
        self.emoji_popup = None;
        self.slash_popup = None;
    }

    fn report_typing(&mut self, has_text: bool, cx: &mut Context<Self>) {
        if self.editing.is_some() {
            return;
        }
        if self.typing.on_text(has_text, Instant::now()) {
            cx.emit(ComposerEvent::Typing);
        }
    }

    pub fn stop_typing(&mut self) {
        self.typing.reset();
    }

    fn on_change(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let state = self.input.read(cx);
        let (value, input_cursor) = (state.value().to_string(), state.cursor());
        self.report_typing(!value.trim().is_empty(), cx);
        let previous = std::mem::replace(&mut self.previous_value, value.clone());
        if previous != value {
            if let Some(pending) = &mut self.pending_shortcode {
                if input_cursor == pending.end + 1
                    && emoji::typed_char(&previous, &value, input_cursor) == Some(' ')
                {
                    pending.end = input_cursor;
                } else {
                    self.pending_shortcode = None;
                }
            }
            // The menu names its block by line, which an edit can move.
            self.code_language_menu = None;
            self.code_options_menu = None;
            let (start, old_end, new_end) = changed_span(&previous, &value);
            self.shift_anchors(start, old_end, new_end);
        }
        if value == self.draft.text() {
            self.refresh_style(cx);
            return;
        }
        let (start, old_end, new_end) = changed_span(self.draft.text(), &value);
        let images_only = start == old_end
            && new_end > start
            && value[start..new_end].chars().all(|c| c == OBJECT_MARK);
        let mut kind = step_kind(&previous, &value, input_cursor);
        let typing = self.pending_style.take();
        let cursor = self.draft.apply_edit(&value, input_cursor, typing.as_ref());
        let edits = self.draft.take_edits();
        self.apply_to_input(edits, cursor..cursor, window, cx);
        if images_only {
            // A picture that finished loading keeps the format switched on for the next text.
            self.pending_style = typing.map(|mut style| {
                if style.at >= start {
                    style.at += new_end - start;
                }
                style
            });
            kind = StepKind::PastedImage;
        }
        self.record(kind, cx);
        if let Some(pasted) = self.pasted_markdown.take()
            && self.convert_paste(&pasted, cursor, window, cx)
        {
            return;
        }
        let typed = emoji::typed_char(&previous, self.draft.text(), cursor);
        if typed.is_some() {
            let converted = if self.app.read(cx).markdown_mode {
                self.close_code_block(cursor, window, cx)
            } else {
                self.convert_markdown(cursor, window, cx)
            };
            if converted {
                return;
            }
        }
        if matches!(typed, Some(' ' | '\n')) && self.convert_link(cursor, window, cx) {
            return;
        }
        if !self.convert_emoji(typed, cursor, window, cx) {
            #[cfg(target_os = "macos")]
            self.apply_macos_typing_aid(typed, cursor, window, cx);
        }
    }

    fn convert_link(&mut self, cursor: usize, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let before = self.draft.clone();
        if !self.draft.autolink_typed(cursor) {
            return false;
        }
        self.finish_conversion(before, cursor, window, cx);
        true
    }

    fn convert_markdown(
        &mut self,
        cursor: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let before = self.draft.clone();
        let fence_line = before.line_at(cursor.saturating_sub(1));
        let explicit_plain_fence = before
            .line_ranges()
            .get(fence_line)
            .and_then(|range| before.text().get(range.clone()))
            .is_some_and(teams_core::is_explicit_plain_fence);
        let Some((cursor, style)) = self.draft.convert_typed(cursor) else {
            self.draft.take_edits();
            return false;
        };
        self.finish_conversion(before, cursor, window, cx);
        if explicit_plain_fence && let Some(token_id) = self.code_header_token_at(cursor, cx) {
            self.manual_code_headers.insert(token_id);
            if let Some(last) = self.history.last_mut() {
                last.manual_code_headers = self.manual_code_headers.clone();
            }
        }
        self.pending_style = (!style.is_empty()).then_some(style);
        true
    }

    /// Enter after a ``` opens a code block in Markdown mode too, so a typed ``` closes it.
    fn close_code_block(
        &mut self,
        cursor: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let before = self.draft.clone();
        let Some(cursor) = self.draft.close_typed_fence(cursor) else {
            self.draft.take_edits();
            return false;
        };
        self.finish_conversion(before, cursor, window, cx);
        true
    }

    fn convert_emoji(
        &mut self,
        typed: Option<char>,
        cursor: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.draft.in_code(cursor) {
            return false;
        }
        if typed == Some(':') {
            self.app.update(cx, AppState::load_custom_emoji);
            if self.convert_custom_emoji(cursor..cursor, window, cx) {
                return true;
            }
        }
        let value = self.draft.text();
        let found = match typed {
            Some(':') => emoji::closing_code(value, cursor)
                .and_then(|(range, code)| Some((range, emoji::lookup(code)?))),
            Some(' ') => emoji::smiley_before_space(value, cursor),
            _ => None,
        };
        let Some((range, glyph)) = found else {
            return false;
        };
        let before = self.draft.clone();
        self.draft.replace(range.clone(), glyph);
        self.finish_conversion(before, cursor + glyph.len() - range.len(), window, cx);
        self.remember_emoji(glyph, cx);
        true
    }

    fn finish_conversion(
        &mut self,
        before: Draft,
        cursor: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let edits = self.draft.take_edits();
        let restore = reverse_edits(&edits, before.text());
        self.apply_to_input(edits, cursor..cursor, window, cx);
        self.record(StepKind::Other, cx);
        self.conversion = Some(Conversion {
            value: self.draft.text().to_owned(),
            cursor,
            before,
            restore,
        });
    }

    fn convert_paste(
        &mut self,
        pasted: &str,
        cursor: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let normalized = pasted.replace("\r\n", "\n");
        let Some(start) = [pasted, normalized.as_str()]
            .into_iter()
            .find_map(|inserted| {
                cursor
                    .checked_sub(inserted.len())
                    .filter(|start| self.draft.text().get(*start..cursor) == Some(inserted))
            })
        else {
            return false;
        };
        let pasted = normalized;
        let lines = Draft::from_markdown(&pasted).slice(0..usize::MAX);
        let cursor = self.draft.paste_lines(start..cursor, &lines);
        let changed_text = self.draft.text().get(start..cursor) != Some(pasted.as_str());
        self.commit(Some(cursor), window, cx);
        if !changed_text {
            return true;
        }
        self.paste_hint = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(PASTE_HINT_DURATION).await;
            this.update(cx, |this, cx| {
                this.paste_hint = None;
                cx.notify();
            })
            .ok();
        }));
        true
    }

    /// Puts the draft's pending edits into the input, then places the selection.

    fn apply_to_input(
        &mut self,
        edits: Vec<Edit>,
        selection: Range<usize>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.input.update(cx, |state, cx| {
            let edited = !edits.is_empty();
            if edited {
                state.apply_edits(&edits, window, cx);
            }
            if edited || state.selected_range() != selection {
                state.set_selected_range(selection.clone(), cx);
            }
        });
        for anchor in self.pending_anchors.values_mut() {
            *anchor = map_offset(&edits, *anchor);
        }
        let value = self.input.read(cx).value().to_string();
        if value != self.draft.text() {
            self.draft.apply_edit(&value, selection.end, None);
            self.draft.take_edits();
        }
        self.previous_value = value;
        self.refresh_style(cx);
        self.sync_tables(window, cx);
    }

    /// Adds the current state as an undo step. Typing and deleting runs merge into one step;
    /// a typed space ends a typing step.

    /// Ctrl+Z / Ctrl+Y move through the composer's own history; the input's is never used.

    fn refresh_style(&mut self, cx: &mut Context<Self>) {
        let mut style = draft_style(&self.draft, cx.theme().mono_font_family.clone());
        style.text.extend(
            self.input
                .read(cx)
                .tokens()
                .iter()
                .filter(|span| span.token().is_displayed_as_text())
                .map(|span| {
                    TextDecoration::new(
                        span.range(),
                        HighlightStyle {
                            color: Some(theme::mention_text()),
                            font_weight: Some(FontWeight::SEMIBOLD),
                            ..Default::default()
                        },
                    )
                }),
        );
        let (text, ranges) = &self.decorations;
        text.set(style.text, cx);
        ranges.set(style.ranges, cx);
        self.input.update(cx, |state, cx| {
            state.set_line_indents(style.indents, cx);
            state.set_line_labels(style.labels, theme::text_faint(), cx);
            state.set_hanging_indents(style.markers, cx);
        });
    }

    fn load_draft(
        &mut self,
        draft: Draft,
        content: InputContent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.leave_rewrite(window, cx);
        self.previewing = false;
        let end = draft.text().len();
        self.input.update(cx, |state, cx| {
            state.set_value(content, window, cx);
            state.set_selected_range(end..end, cx);
        });
        self.previous_value = draft.text().to_owned();
        self.composed_text = None;
        self.draft = draft;
        self.pending_shortcode = None;
        self.code_language_menu = None;
        self.code_options_menu = None;
        self.manual_code_headers.clear();
        self.code_headers_loaded = true;
        self.pending_style = None;
        self.conversion = None;
        self.pasted_markdown = None;
        self.paste_hint = None;
        self.paste = None;
        self.link_editor = None;
        self.toolbar_dismissed = None;
        self.pending_anchors.clear();
        self.active_cell = None;
        self.table_selection = None;
        self.cell_style = None;
        self.table_picker = None;
        self.format_popup = None;
        self.format_overflow = false;
        self.sync_tables(window, cx);
        self.history.clear();
        self.history_index = 0;
        self.record(StepKind::Other, cx);
        self.refresh_style(cx);
        self.schedule_spellcheck(false, cx);
    }

    /// Returns the cursor, kept at the same spot relative to the text after `range`.
    fn replace_text(
        &mut self,
        range: Range<usize>,
        text: &str,
        cursor: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> usize {
        let cursor = cursor + text.len() - range.len();
        self.input.update(cx, |state, cx| {
            state.set_selected_range(range, cx);
            state.replace(text.to_owned(), window, cx);
            state.set_selected_range(cursor..cursor, cx);
        });
        cursor
    }

    fn selection(&self, cx: &App) -> Range<usize> {
        self.input.read(cx).selected_range()
    }

    fn break_line(&mut self, shift: bool, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let selection = self.selection(cx);
        if !selection.is_empty() {
            return false;
        }
        let line = self.draft.line_at(selection.start);
        let explicit_plain_fence = self
            .draft
            .line_ranges()
            .get(line)
            .and_then(|range| self.draft.text().get(range.clone()))
            .is_some_and(teams_core::is_explicit_plain_fence);
        match self.draft.break_line(selection.start, shift) {
            Some(cursor) => {
                self.draft.link_word_ending_at(selection.start);
                self.commit(Some(cursor), window, cx);
                if explicit_plain_fence
                    && let Some(token_id) = self.code_header_token_at(cursor, cx)
                {
                    self.manual_code_headers.insert(token_id);
                    if let Some(last) = self.history.last_mut() {
                        last.manual_code_headers = self.manual_code_headers.clone();
                    }
                }
                true
            }
            None => false,
        }
    }

    fn backspace_at_start(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let selection = self.selection(cx);
        if !selection.is_empty() {
            return false;
        }
        match self.draft.backspace_at_start(selection.start) {
            Some(cursor) => {
                self.commit(Some(cursor), window, cx);
                true
            }
            None => false,
        }
    }

    fn delete_forward(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let selection = self.selection(cx);
        if !selection.is_empty() {
            return false;
        }
        match self.draft.delete_forward(selection.start) {
            Some(cursor) => {
                self.commit(Some(cursor), window, cx);
                true
            }
            None => false,
        }
    }

    /// The arrow key that goes on in the text leaves a quote where it can go no further: the
    /// left one in right-to-left text.
    fn step_out_of_quote(&mut self, to_left: bool, window: &mut Window, cx: &mut Context<Self>) {
        if !self.input.focus_handle(cx).is_focused(window)
            || self.side_input_focused(window, cx)
            || self.link_editor.is_some()
            || self.cell_has_focus(window, cx)
            || !self.input.read(cx).arrow_key_ends_the_text(to_left)
        {
            return;
        }
        if self.leave_quote(self.draft.text().len(), window, cx) {
            cx.stop_propagation();
        }
    }

    fn leave_quote(&mut self, caret: usize, window: &mut Window, cx: &mut Context<Self>) -> bool {
        self.leave_block_at_end(caret, Draft::leave_quote_at_end, window, cx)
    }

    fn leave_code_block(
        &mut self,
        caret: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if !self.input.focus_handle(cx).is_focused(window) || !self.on_last_row(caret, cx) {
            return false;
        }
        self.leave_block_at_end(caret, Draft::leave_code_block_at_end, window, cx)
    }

    /// A long line wraps, and Down goes through all of its rows first.
    fn on_last_row(&self, caret: usize, cx: &App) -> bool {
        let input = self.input.read(cx);
        let top = |at: usize| input.range_to_bounds(&(at..at)).map(|bounds| bounds.top());
        top(caret) == top(self.draft.text().len())
    }

    fn leave_block_at_end(
        &mut self,
        caret: usize,
        leave: fn(&mut Draft, usize) -> Option<usize>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let selection = self.selection(cx);
        if !selection.is_empty() || self.input.read(cx).value().as_ref() != self.draft.text() {
            return false;
        }
        match leave(&mut self.draft, caret) {
            Some(cursor) => {
                self.commit(Some(cursor), window, cx);
                true
            }
            None => false,
        }
    }

    /// Backspace right after a table or Delete right before one goes into it instead of
    /// joining the line with the table's.
    fn enter_table_beside(
        &mut self,
        after: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let selection = self.selection(cx);
        if !selection.is_empty() || self.input.read(cx).value().as_ref() != self.draft.text() {
            return false;
        }
        let found = if after {
            self.draft.table_before(selection.start)
        } else {
            self.draft.table_after(selection.start)
        };
        let Some(index) = found else {
            return false;
        };
        self.focus_table_line(index, after, window, cx);
        true
    }

    fn side_input_focused(&self, window: &Window, cx: &App) -> bool {
        self.rewrite.input_focused(window, cx)
            || self.attach_menu.input_focused(window, cx)
            || (self.app_picker.as_ref()).is_some_and(|picker| picker.input_focused(window, cx))
    }

    fn cell_has_focus(&self, window: &Window, cx: &App) -> bool {
        self.focused_cell(window, cx).is_some()
    }

    fn paste_plain(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let cell = self.focused_cell_input(window, cx);
        if cell.is_none() && !self.input.focus_handle(cx).is_focused(window) {
            window.dispatch_action(Box::new(Paste), cx);
            return;
        }
        let Some(text) = cx.read_from_clipboard().and_then(|item| item.text()) else {
            self.paste_html_without_text(true, window, cx);
            return;
        };
        let text = text
            .replace("\r\n", "\n")
            .replace([OBJECT_MARK, TABLE_MARK, CUSTOM_EMOJI_MARK], "");
        if let Some(input) = cell {
            input.update(cx, |state, cx| state.replace(text, window, cx));
            return;
        }
        self.pasted_markdown = None;
        self.input
            .update(cx, |state, cx| state.replace(text, window, cx));
    }

    fn indent(&mut self, outdent: bool, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let selection = self.selection(cx);
        if !self.draft.indent(selection, outdent) {
            return false;
        }
        self.commit(None, window, cx);
        true
    }

    fn copy_selection(&mut self, cx: &mut Context<Self>) -> bool {
        let selection = self.selection(cx);
        if selection.is_empty() || self.draft.text().get(selection.clone()).is_none() {
            return false;
        }
        let selected = &self.draft.text()[selection.clone()];
        let lines = if selected.contains(OBJECT_MARK) {
            self.draft.slice_without_objects(selection.clone())
        } else {
            self.draft.slice(selection.clone())
        };
        let text = if selected.contains([TABLE_MARK, CUSTOM_EMOJI_MARK]) {
            Draft::from_lines(&lines).plain_text()
        } else {
            selected.replace([OBJECT_MARK, CODE_HEADER_MARK], "")
        };
        if text.is_empty() {
            return true;
        }
        let mentions = self.copied_mentions(selection, cx);
        cx.write_to_clipboard(ClipboardItem::new_string_with_json_metadata(
            text,
            Copied { lines, mentions },
        ));
        true
    }

    fn copied(item: &ClipboardItem, text: &str) -> Option<Copied> {
        item.entries().iter().find_map(|entry| match entry {
            ClipboardEntry::String(string) if string.text() == text => {
                string.metadata_json().or_else(|| {
                    let lines = string.metadata_json()?;
                    let mentions = Vec::new();
                    Some(Copied { lines, mentions })
                })
            }
            _ => None,
        })
    }

    fn remember_emoji(&mut self, glyph: &str, cx: &App) {
        let store = &self.app.read(cx).store;
        self.recent_emoji.reload(store);
        self.recent_emoji.push(glyph);
        self.recent_emoji.save(store);
    }

    fn update_emoji(&mut self, cx: &mut Context<Self>) {
        self.update_emoji_matches(false, cx);
    }

    fn update_emoji_matches(&mut self, catalog_changed: bool, cx: &mut Context<Self>) {
        let state = self.input.read(cx);
        let found = emoji::active_query(&state.value(), state.cursor())
            .filter(|_| !self.draft.in_code(state.cursor()));
        if found.as_ref().map(|(range, _)| range.start) != self.emoji_dismissed_at {
            self.emoji_dismissed_at = None;
        }
        let found = found.filter(|_| self.emoji_dismissed_at.is_none());
        let Some((range, query)) = found else {
            self.emoji_popup = None;
            return;
        };
        let unchanged = self
            .emoji_popup
            .as_ref()
            .is_some_and(|popup| popup.query == query && popup.range == range);
        if unchanged && !catalog_changed {
            return;
        }
        let app = self.app.read(cx);
        let custom = &app.custom_emoji;
        let matches = emoji::suggestions(
            &query,
            &self.recent_emoji.reaction_glyphs(custom),
            custom,
            emoji_popup::LIMIT,
            3,
        );
        if matches.is_empty() {
            self.emoji_popup = None;
            return;
        }
        let popup = EmojiPopup::new(
            range,
            query,
            matches,
            teams_core::skin_tone(&app.store),
            self.emoji_popup.as_ref(),
        );
        self.request_emoji_images(
            popup.matches.iter().filter_map(|found| match found {
                emoji::Suggestion::Custom { key, .. } => Some(key.as_str()),
                _ => None,
            }),
            cx,
        );
        let glyphs: Vec<String> = popup
            .matches
            .iter()
            .filter_map(|found| match found {
                emoji::Suggestion::BuiltIn(found) => {
                    Some(crate::emoticons::with_tone(found.glyph, popup.skin_tone))
                }
                _ => None,
            })
            .collect();
        self.request_pictures_of(glyphs.iter().map(String::as_str), cx);
        self.emoji_popup = Some(popup);
    }

    fn accept_emoji(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(popup) = self.emoji_popup.take() else {
            return;
        };
        match popup.selected() {
            Some(emoji::Suggestion::Custom { key, .. }) => {
                // Different custom emoji share the same input marker and cursor.
                self.conversion = None;
                let cursor = self
                    .draft
                    .replace_with_custom_emoji(popup.range.clone(), key);
                self.commit(Some(cursor), window, cx);
                self.remember_emoji(key, cx);
            }
            Some(emoji::Suggestion::BuiltIn(found)) => {
                let glyph = crate::emoticons::with_tone(found.glyph, popup.skin_tone);
                let cursor = popup.range.end;
                self.replace_text(popup.range, &glyph, cursor, window, cx);
                self.remember_emoji(&crate::emoticons::without_tone(&glyph), cx);
            }
            None => return,
        }
        cx.notify();
    }

    /// Whether a list of commands, people or emoji lies over the messages.
    pub fn shows_list(&self) -> bool {
        self.slash_popup.is_some() || self.emoji_popup.is_some() || self.popup.is_some()
    }

    fn popup_is_open(&self) -> bool {
        self.slash_popup
            .as_ref()
            .is_some_and(|popup| !popup.commands.is_empty())
            || self.emoji_popup.is_some()
            || self
                .popup
                .as_ref()
                .is_some_and(|popup| popup.row_count() > 0)
    }

    /// No row is picked yet, but the lookup for the typed name is still running.
    fn mention_is_pending(&self) -> bool {
        self.popup.as_ref().is_some_and(|popup| {
            popup.highlighted.is_none()
                && (popup.displaced
                    || self
                        .lookup
                        .as_ref()
                        .is_some_and(|lookup| !lookup.is_ready()))
        })
    }

    fn popup_row_is_highlighted(&self) -> bool {
        self.popup_is_open()
            && (self.slash_popup.is_some()
                || self.emoji_popup.is_some()
                || self
                    .popup
                    .as_ref()
                    .is_some_and(|popup| popup.highlighted.is_some()))
    }

    /// Whether Up moves in the open list. A mention list without a picked row closes: the key
    /// belongs to the caret then, as in "@nobody".
    fn popup_takes_up(&mut self, cx: &mut Context<Self>) -> bool {
        let displaced = self.popup.as_ref().is_some_and(|popup| popup.displaced);
        if displaced || self.popup_row_is_highlighted() {
            return true;
        }
        if self.popup.is_some() {
            self.close_mention_popup();
            cx.notify();
        }
        false
    }

    /// Page Up, Page Down, Home and End scroll the messages only from the message
    /// box itself while it holds nothing, and no menu or edit could take the key.
    /// The inline reply box of a channel post sits inside the list it would scroll.
    fn paging_keys_scroll_messages(&self, window: &Window, cx: &App) -> bool {
        !self.inline
            && self.input.focus_handle(cx).is_focused(window)
            && !self.cell_has_focus(window, cx)
            && self.table_menu.is_none()
            && self.link_editor.is_none()
            && self.schedule.is_none()
            && !self.popup_is_open()
            && self.editing.is_none()
            && self.draft.text().is_empty()
            && self.is_empty(cx)
    }

    /// The paging keys arrive as scroll actions; anywhere they should edit text,
    /// they go back to the focused field as the movement they replace.
    fn paging_key(&mut self, movement: impl Action, window: &mut Window, cx: &mut Context<Self>) {
        if self.paging_keys_scroll_messages(window, cx) {
            cx.propagate();
        } else {
            window.dispatch_action(Box::new(movement), cx);
        }
    }

    fn move_highlight(&mut self, delta: isize, cx: &mut Context<Self>) {
        if let Some(popup) = self.slash_popup.as_mut() {
            popup.move_highlight(delta);
            cx.notify();
        } else if let Some(popup) = self.emoji_popup.as_mut() {
            popup.move_highlight(delta);
            cx.notify();
        } else if let Some(popup) = self.popup.as_mut() {
            let last = popup.row_count().saturating_sub(1);
            popup.highlighted = Some(
                popup
                    .highlighted
                    .map_or(0, |row| row.saturating_add_signed(delta).min(last)),
            );
            popup.moved = true;
            popup.displaced = false;
            popup.scroll_to_highlighted();
            cx.notify();
        }
    }

    fn accept_popup(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.slash_popup.is_some() {
            self.accept_slash(window, cx);
        } else if self.emoji_popup.is_some() {
            self.accept_emoji(window, cx);
        } else {
            self.accept_mention(window, cx);
        }
    }

    pub fn inline(mut self) -> Self {
        self.inline = true;
        self
    }

    /// `placeholder` runs again when the language changes.
    pub fn set_placeholder(
        &mut self,
        placeholder: impl Fn() -> String + 'static,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.input.update(cx, |state, cx| {
            state.set_placeholder(placeholder(), window, cx)
        });
        self._placeholder = follow_placeholder(&self.input, placeholder, window, cx);
    }

    pub fn set_conversation(
        &mut self,
        conversation_id: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.set_conversation_thread(conversation_id, None, window, cx);
    }

    /// Whether the box writes in this conversation and, for a channel, in this thread.
    pub fn is_in(&self, conversation_id: &str, thread_root: Option<&str>) -> bool {
        self.conversation_id.as_deref() == Some(conversation_id)
            && self.draft_thread.as_deref() == thread_root
    }

    /// Moves the box to a conversation, or to one thread of a channel. The text typed so far
    /// stays behind as the draft of the place it was written in.
    pub fn set_conversation_thread(
        &mut self,
        conversation_id: &str,
        thread_root: Option<&str>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.set_placeholder(|| tr("composer.placeholder"), window, cx);
        if !self.is_in(conversation_id, thread_root) {
            self.save_draft_now(cx);
            self.preserve_stored_draft = None;
            self.draft_save = None;
            self.saved_images = None;
            self.synced_draft = None;
            self.draft_before_edit = None;
            let carry = self.carry_images_into.take().as_deref() == Some(conversation_id);
            self.leave_place(carry, cx);
            self.take_voice(conversation_id);
            self.conversation_id = Some(conversation_id.to_owned());
            self.draft_thread = thread_root.map(str::to_owned);
            self.restored_subject = None;
            self.close_rewrite();
            self.close_attach_menu(window, cx);
            self.app_picker = None;
            if !carry {
                self.app_cards.clear();
            }
            let dropped = if carry {
                self.tray.keep_images_only()
            } else {
                self.tray.clear()
            };
            self.cancel_uploads();
            self.discard_uploaded(dropped, cx);
            self.remove_orphan_image_tokens(window, cx);
            self.replies.clear();
            self.link.reset();
            if self.editing.take().is_some() {
                self.load_draft(Draft::default(), InputContent::new(""), window, cx);
            }
            self.mention_inputs.clear();
            self.close_popup();
            self.schedule = None;
            self.table_picker = None;
            self.table_menu = None;
            self.format_popup = None;
            self.format_overflow = false;
            self.reset_delivery();
            let kept_draft = self.kept_target_draft.take().as_deref() == Some(conversation_id);
            if !carry {
                self.load_stored_draft(window, cx);
            } else if kept_draft {
                self.preserve_stored_draft = Some(conversation_id.to_owned());
            }
            // After the draft: loading it empties the tray.
            if let Some(place) = self.place() {
                self.tray.take_back(&place);
            }
            if self.files_refused(cx) {
                self.drop_refused_files(cx);
            }
            cx.notify();
        } else {
            self.carry_images_into = None;
        }
    }

    /// Quotes one more message after the others. `false` when Teams allows no further quote.
    pub fn add_reply(&mut self, reply: ReplyPreview, cx: &mut Context<Self>) -> bool {
        self.end_edit_tray(false, cx);
        self.editing = None;
        let known = self.quotes(&reply.message_id);
        let fits = known || self.replies.len() < MAX_REPLIES;
        if fits && !known {
            self.replies.push(reply);
            self.schedule_draft_save(cx);
        }
        cx.notify();
        fits
    }

    /// Drops the quotes `keep` says no to.
    pub fn retain_replies(&mut self, keep: impl Fn(&str) -> bool, cx: &mut Context<Self>) {
        self.replies.retain(|reply| keep(&reply.message_id));
        self.schedule_draft_save(cx);
        cx.notify();
    }

    pub fn quotes(&self, message_id: &str) -> bool {
        self.replies
            .iter()
            .any(|reply| reply.message_id == message_id)
    }

    pub fn has_replies(&self) -> bool {
        !self.replies.is_empty()
    }

    pub fn begin_edit(&mut self, draft: Outgoing, window: &mut Window, cx: &mut Context<Self>) {
        if self.editing.is_none() {
            self.save_draft_now(cx);
            let image_ids = self.live_image_ids(cx);
            let loading = self.pending_anchors.clone();
            self.draft_before_edit = Some((self.compose(cx), image_ids, loading));
        }
        self.restore(&draft, window, cx);
        self.failed_edit = None;
        if draft.edit.as_ref().is_some_and(|edit| edit.post) {
            self.begin_post_edit(draft.subject.as_deref(), window, cx);
        }
        self.focus(window, cx);
    }

    /// Goes on with an edit that Teams did not take, see [`state::failed_edits`].
    pub fn resume_edit(
        &mut self,
        number: u64,
        edit: Outgoing,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.begin_edit(edit.clone(), window, cx);
        self.failed_edit = Some((number, edit));
    }

    /// The user gives the edit up, also one that Teams did not take.
    pub fn cancel_edit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let failed = &self.app.read(cx).failed_edits;
        if let Some((number, _)) =
            (self.failed_edit).take_if(|(number, _)| failed.is_current(*number))
        {
            self.app.update(cx, |state, cx| {
                state.failed_edits.settle(number, false);
                cx.emit(AppEvent::Scheduled);
            });
        }
        self.leave_edit(window, cx);
    }

    /// Something else needs the box. An edit that Teams did not take can go on later.
    pub fn leave_edit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.end_edit_tray(false, cx);
        self.close_edit_menus(window, cx);
        self.editing = None;
        self.restore_draft_before_edit(window, cx);
    }

    /// What was changed in an edit that Teams did not take is kept with it.
    pub fn keep_failed_edit(&mut self, cx: &mut Context<Self>) {
        let keeps_files = (self.editing.as_ref()).is_some_and(|edit| edit.kept.keeps_files());
        if self.editing.is_none()
            || self.failed_edit.is_none()
            || self.is_empty(cx) && !keeps_files && !self.edits_scheduled_files(cx)
        {
            return;
        }
        let edit = self.compose(cx);
        if let Some((number, known)) = &mut self.failed_edit
            && *known != edit
            && self.app.read(cx).failed_edits.is_current(*number)
        {
            let number = *number;
            known.clone_from(&edit);
            self.app
                .update(cx, |state, _| state.failed_edits.change(number, edit));
        }
    }

    /// Leaves edit mode without putting the previous draft back. Used when a proposal or
    /// revision is about to replace the composer contents.
    pub fn abandon_edit(&mut self, cx: &mut Context<Self>) {
        self.end_edit_tray(false, cx);
        self.editing = None;
        self.importance = (self.draft_before_edit.take())
            .map_or(store::MessageImportance::Normal, |(draft, _, _)| {
                draft.importance
            });
        cx.notify();
    }

    fn close_edit_menus(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.close_attach_menu(window, cx);
        self.close_app_picker(window, cx);
        self.plus_menu = false;
        self.delivery_menu = false;
        self.reply_limit_menu = false;
        self.cross_post_menu = false;
    }

    fn restore_draft_before_edit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        match self.draft_before_edit.take() {
            Some((outgoing, image_ids, loading)) => {
                let image_ids = image_ids
                    .into_iter()
                    .filter(|id| self.tray.image(*id).is_some())
                    .collect();
                self.set_post_subject(outgoing.subject.as_deref().unwrap_or_default(), window, cx);
                self.restore_content(&outgoing, image_ids, window, cx);
                let mut loaded = Vec::new();
                for (id, anchor) in loading {
                    if self.tray.image(id).is_some() {
                        loaded.push(id);
                    } else if !self.tray.is_reading(id) {
                        continue;
                    }
                    self.pending_anchors.insert(id, anchor);
                }
                loaded.sort_unstable();
                for id in loaded {
                    self.insert_image_token(id, window, cx);
                }
            }
            None => {
                self.set_post_subject("", window, cx);
                self.set_text("", window, cx);
            }
        }
    }

    fn outgoing(&self, cx: &App) -> Option<Outgoing> {
        self.can_send(cx).then(|| self.compose(cx))
    }

    /// What the user wrote: all of a new message, and of an edit what is not as it was sent.
    fn typed_span(&self, text: &str) -> Option<Range<usize>> {
        let sent = self.edited_text.as_deref();
        match sent.filter(|_| self.editing.is_some()) {
            Some(sent) if sent == text => None,
            Some(sent) => {
                let (start, _, end) = changed_span(sent, text);
                Some(start..end)
            }
            None => Some(0..text.len()),
        }
    }

    fn compose(&self, cx: &App) -> Outgoing {
        let state = self.input.read(cx);
        let mut draft = self.current_draft(cx);
        let image_spans: Vec<(Range<usize>, u64)> = state
            .tokens()
            .iter()
            .filter_map(|span| Some((span.range(), image_id(span.token())?)))
            .collect();
        let image_ids: Vec<u64> = image_spans
            .iter()
            .filter(|(_, id)| self.tray.image(*id).is_some())
            .map(|(_, id)| *id)
            .collect();
        let removed_images: Vec<Edit> = image_spans
            .iter()
            .filter(|(_, id)| self.tray.image(*id).is_none())
            .map(|(range, _)| (range.clone(), String::new()))
            .collect();
        for (range, _) in removed_images.iter().rev() {
            draft.replace(range.clone(), "");
        }
        draft.take_edits();
        let placed_mentions: Vec<(MentionInput, Range<usize>)> = state
            .tokens()
            .iter()
            .filter_map(|span| {
                let mut input = self.mention_inputs.get(span.token().id().as_ref())?.clone();
                input.text = span.token().text().strip_prefix('@')?.to_owned();
                let start = map_offset(&removed_images, span.range().start);
                Some((input, start..start + span.range().len()))
            })
            .collect();
        let mut mentions: Vec<MentionInput> = placed_mentions
            .iter()
            .filter_map(|(input, range)| input.clone().at_offset(&draft, range.start))
            .collect();
        let untrimmed = draft;
        let mut draft = untrimmed.trimmed();
        // Only blank text is trimmed off, so the first match is the draft itself.
        let trimmed_start = untrimmed.text().find(draft.text());
        let typed = self.typed_span(untrimmed.text());
        let attachments_apply = self.can_add_attachments(cx);
        if self.undone_value.as_deref() != Some(state.value().as_ref())
            && let Some((range, glyph)) = emoji::trailing_smiley(draft.text())
            && !draft.in_code(range.end - 1)
        {
            draft.replace(range, glyph);
            draft.take_edits();
        }
        if self.app.read(cx).markdown_mode
            && let Some(cut) = trimmed_start
            && let Some(placed) = placed_mentions
                .into_iter()
                .map(|(input, range)| {
                    Some((
                        input,
                        range.start.checked_sub(cut)?..range.end.checked_sub(cut)?,
                    ))
                })
                .collect::<Option<Vec<_>>>()
            && let Some(converted) = draft.markdown_with_mentions(
                &placed,
                typed.map(|typed| typed.start.saturating_sub(cut)..typed.end.saturating_sub(cut)),
            )
        {
            (draft, mentions) = converted;
        }
        // A title that Teams did not take yet goes along where its field does not show.
        let title = (self.failed_edit.as_ref())
            .filter(|_| self.editing.is_some() && !self.subject_applies())
            .filter(|(_, known)| known.edit.as_ref().is_some_and(|edit| edit.post))
            .map(|(_, known)| known.subject.clone());
        let has_title = title.is_some();
        Outgoing {
            draft,
            subject: title.unwrap_or_else(|| self.post_subject_text(cx)),
            mentions,
            replies: self.replies.clone(),
            // Without the subject field, as in a thread, the edit must leave the post's title alone.
            edit: self.editing.clone().map(|edit| EditPreview {
                post: has_title || edit.post && self.subject_applies(),
                ..edit
            }),
            link_preview: (self.link.shown())
                .filter(|_| self.editing.is_none())
                .cloned(),
            // Where nothing can be added these are the pictures the message has already.
            images: self.tray.images_in(&image_ids),
            files: if attachments_apply {
                self.tray.outgoing_files()
            } else {
                Vec::new()
            },
            importance: self.sendable_importance(cx),
            banner: self.announcement_banner(cx),
            share_in_main: self.shares_in_main(),
            limit_replies: self.limits_replies(cx),
            cross_post_channels: self.cross_post_channels(cx),
            cards: self.app_cards().to_vec(),
        }
    }

    /// The draft, or the plain input text while a change is still on its way to the draft.
    fn current_draft(&self, cx: &App) -> Draft {
        let value = self.input.read(cx).value();
        if self.draft.text() == value.as_ref() {
            self.draft.clone()
        } else {
            Draft::plain(&value)
        }
    }

    fn is_draft_blank(&self, cx: &App) -> bool {
        let value = self.input.read(cx).value();
        if self.draft.text() == value.as_ref() {
            self.draft.is_blank()
        } else {
            Draft::plain(&value).is_blank()
        }
    }

    fn can_send(&self, cx: &App) -> bool {
        // Files the message keeps need no text beside them.
        let has_text = !self.is_draft_blank(cx)
            || (self.editing.as_ref()).is_some_and(|edit| edit.kept.keeps_files());
        if !self.can_add_attachments(cx) {
            return has_text
                || !self.live_image_ids(cx).is_empty()
                || self.edits_scheduled_files(cx);
        }
        (has_text || self.has_attachments(cx)) && !self.tray.blocks_send()
    }

    /// A scheduled message that keeps its files or pictures needs no text.
    fn edits_scheduled_files(&self, cx: &App) -> bool {
        let Some(edit) = (self.editing.as_ref()).filter(|edit| edit.scheduled.is_some()) else {
            return false;
        };
        (self.app.read(cx).scheduled.iter())
            .find(|draft| draft.id == edit.message_id)
            .is_some_and(|draft| {
                !crate::scheduled_rows::scheduled_outgoing(draft)
                    .files
                    .is_empty()
                    || !teams_core::scheduled_pictures(&draft.html).is_empty()
            })
    }

    fn has_attachments(&self, cx: &App) -> bool {
        self.tray.has_chips()
            || !self.app_cards().is_empty()
            || self
                .input
                .read(cx)
                .tokens()
                .iter()
                .any(|span| image_id(span.token()).is_some_and(|id| self.tray.image(id).is_some()))
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn typed_text(&self, cx: &App) -> String {
        self.input.read(cx).value().to_string()
    }

    pub fn is_editing(&self) -> bool {
        self.editing.is_some()
    }

    /// A scheduled message is on its way to Teams.
    pub fn is_scheduling(&self) -> bool {
        self.scheduling.is_some()
    }

    pub fn is_editing_message(&self, message_id: &str) -> bool {
        self.editing
            .as_ref()
            .is_some_and(|edit| edit.scheduled.is_none() && edit.message_id == message_id)
    }

    pub fn is_editing_scheduled(&self, draft_id: &str) -> bool {
        (self.editing.as_ref())
            .is_some_and(|edit| edit.scheduled.is_some() && edit.message_id == draft_id)
    }

    pub fn is_editing_post(&self) -> bool {
        self.editing.as_ref().is_some_and(|edit| edit.post)
    }

    /// Images that no longer sit in the text give way to new attachments.

    fn on_fun_pick(
        &mut self,
        _: &Entity<FunPicker>,
        event: &FunPickerEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match event {
            FunPickerEvent::Emoji(glyph) => self.insert_emoji(glyph, window, cx),
            FunPickerEvent::Image(image) => self.insert_remote_image(image.clone(), window, cx),
            FunPickerEvent::EditedSticker(png) => {
                let picture = Image::from_bytes(ImageFormat::Png, png.clone());
                self.add_pasted_image(picture, window, cx);
                self.focus(window, cx);
            }
        }
    }

    fn insert_emoji(&mut self, glyph: &str, window: &mut Window, cx: &mut Context<Self>) {
        // IME text can sit in the field before the draft has it, and the selection counts it.
        self.on_change(window, cx);
        let range = self.selection(cx);
        let cursor = range.end;
        // A custom emoji is an object, so it cannot take the Code format of the text it replaces
        // or of the style switched on at the caret.
        let into_code = self.draft.in_code(range.start)
            || match self.draft.text()[range.clone()].chars().next() {
                Some(first) => {
                    let first = range.start..range.start + first.len_utf8();
                    self.draft.state(first, &MarkKind::Code) == FormatState::On
                }
                None => self.pending_style.as_ref().is_some_and(|style| {
                    style.at == range.start && style.add.contains(&MarkKind::Code)
                }),
            };
        match chatsvc::custom_emoji(glyph) {
            Some(_) if !into_code => {
                let start = range.start;
                let style = self.pending_style.take().filter(|style| style.at == start);
                let before = self.draft.clone();
                let end = self.draft.replace_with_custom_emoji(range, glyph);
                self.finish_conversion(before, end, window, cx);
                // The format switched on at the caret goes on after the emoji.
                self.pending_style = style.map(|style| TypingStyle { at: end, ..style });
                // Backspace removes the emoji, there is no typed text to bring back.
                self.conversion = None;
                self.schedule_draft_save(cx);
            }
            // Code keeps plain text.
            Some(emoji) => {
                let name = format!(":{}:", emoji.name);
                self.replace_text(range, &name, cursor, window, cx);
            }
            None => {
                self.replace_text(range, glyph, cursor, window, cx);
            }
        }
        self.remember_emoji(glyph, cx);
        cx.notify();
    }

    pub fn submit_current(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.scheduling.is_some()
            && self.scheduling_for == self.conversation_id
            && self.scheduling_thread == self.draft_thread
        {
            return;
        }
        if self.files_refused(cx) && self.drop_refused_files(cx) {
            cx.notify();
            return;
        }
        let was_editing = self.editing.is_some();
        let Some(outgoing) = self.outgoing(cx) else {
            return;
        };
        self.put_suggestion_away(self.suggested_send_time(cx), cx);
        self.typing.reset();
        self.load_draft(Draft::default(), InputContent::new(""), window, cx);
        self.mention_inputs.clear();
        if self.editing.is_none() {
            self.tray.clear();
            self.app_cards.clear();
            self.clear_stored_draft(cx);
        } else {
            self.end_edit_tray(true, cx);
            self.close_edit_menus(window, cx);
        }
        self.replies.clear();
        self.editing = None;
        self.link.reset();
        self.close_popup();
        self.reset_delivery();
        self.close_announcement(window, cx);
        if was_editing {
            self.restore_draft_before_edit(window, cx);
        } else if self.preserve_stored_draft.is_some() {
            self.load_stored_draft(window, cx);
        }
        cx.emit(ComposerEvent::Submit(Box::new(outgoing)));
        cx.notify();
    }

    fn with_mention_tokens(
        &mut self,
        mut content: InputContent,
        draft: &Draft,
        mentions: &[MentionInput],
    ) -> InputContent {
        let text = draft.text();
        let mut cursor = 0;
        for mention in mentions {
            let Some(range) = mention.draft_range(draft, cursor) else {
                continue;
            };
            self.mention_counter += 1;
            let token_id = format!("mention-{}", self.mention_counter);
            let mut token = InlineToken::new(token_id.clone(), text[range.clone()].to_owned());
            if matches!(mention.target, teams_core::MentionTarget::User { .. }) {
                token = token.display_as_text();
            }
            if matches!(mention.target, teams_core::MentionTarget::Contact { .. }) {
                token = token.with_label(mention.text.clone());
            }
            if let Ok(next) = content.clone().with_token(range.clone(), token) {
                content = next;
                self.mention_inputs
                    .insert(token_id, mention.clone().without_occurrence());
                cursor = range.end;
            }
        }
        content
    }

    pub fn restore(&mut self, outgoing: &Outgoing, window: &mut Window, cx: &mut Context<Self>) {
        let image_ids = match &outgoing.edit {
            None => {
                self.end_edit_tray(false, cx);
                self.cancel_uploads();
                self.tray.restore(&outgoing.images, &outgoing.files)
            }
            Some(edit) => {
                self.close_edit_menus(window, cx);
                self.clear_edit_tray(false, cx);
                if edit.scheduled.is_some() {
                    Vec::new()
                } else {
                    self.begin_edit_tray();
                    self.tray.restore(&outgoing.images, &outgoing.files)
                }
            }
        };
        self.restore_content(outgoing, image_ids, window, cx);
        self.load_missing_pictures(cx);
    }

    fn restore_content(
        &mut self,
        outgoing: &Outgoing,
        image_ids: Vec<u64>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.mention_inputs.clear();
        let text = outgoing.draft.text();
        let mut content = InputContent::new(text.to_owned());
        for ((offset, _), id) in text.match_indices(OBJECT_MARK).zip(image_ids) {
            let range = offset..offset + OBJECT_MARK.len_utf8();
            if let Ok(next) = content.clone().with_token(range, image_token(id)) {
                content = next;
            }
        }
        let content = self.with_mention_tokens(content, &outgoing.draft, &outgoing.mentions);
        self.load_draft(outgoing.draft.clone(), content, window, cx);
        self.replies = outgoing.replies.clone();
        self.editing = outgoing.edit.clone();
        self.edited_text = outgoing.edit.is_some().then(|| text.to_owned());
        self.link.restore(outgoing.link_preview.clone());
        self.check_link_access(cx);
        self.importance = outgoing.importance;
        if outgoing.edit.is_none() {
            self.share_in_main = outgoing.share_in_main;
            self.limit_replies = outgoing.limit_replies;
            self.cross_post_channels =
                Some(outgoing.cross_post_channels.clone()).filter(|channels| !channels.is_empty());
            self.app_cards = outgoing.cards.clone();
            self.restore_announcement(outgoing.banner.as_ref(), window, cx);
            if !self.inline && (outgoing.subject.is_some() || outgoing.banner.is_some()) {
                self.restored_subject = Some(outgoing.subject.clone());
                cx.emit(ComposerEvent::RestorePost(outgoing.subject.clone()));
            }
        }
        self.close_popup();
        self.schedule_draft_save(cx);
        cx.notify();
    }

    /// Text and mentions replace the draft; images join the tray, where oversized ones upload as files.
    pub fn load_proposal(
        &mut self,
        text: &str,
        mentions: &[MentionInput],
        pictures: Vec<(String, Vec<u8>)>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.editing.is_some() {
            self.abandon_edit(cx);
        }
        // Replace leftover pictures; file chips stay so a running upload is not dropped.
        // Pending reads stay too: `add_pending` uses the same Reading state for files.
        self.tray.discard_images_except(&[]);
        let draft = emoji::draft_from_markdown(text, &self.app.read(cx).custom_emoji);
        self.mention_inputs.clear();
        let content =
            self.with_mention_tokens(InputContent::new(draft.text().to_owned()), &draft, mentions);
        self.load_draft(draft, content, window, cx);
        self.update_emoji(cx);
        self.update_mention(cx);
        self.update_link_preview(cx);
        let mut all_pictures = true;
        for (name, bytes) in pictures {
            let ids = self.add_pending(std::slice::from_ref(&name), cx);
            let Some(&id) = ids.first() else {
                all_pictures = false;
                continue;
            };
            let loaded = LoadedFile {
                file_name: Some(name),
                ..LoadedFile::new(bytes)
            };
            self.finish_reading(id, Ok(loaded), window, cx);
        }
        cx.notify();
        all_pictures
    }

    /// Markdown in `text` arrives formatted.
    pub fn set_text(&mut self, text: &str, window: &mut Window, cx: &mut Context<Self>) {
        let draft = Draft::from_markdown(text);
        let content = InputContent::new(draft.text().to_owned());
        self.load_draft(draft, content, window, cx);
        self.mention_inputs.clear();
        self.update_emoji(cx);
        self.update_mention(cx);
        self.update_link_preview(cx);
        cx.notify();
    }

    /// Types `text` at the end, after a space.
    pub fn add_text(&mut self, text: &str, window: &mut Window, cx: &mut Context<Self>) {
        self.input.update(cx, |input, cx| {
            let before = input.value();
            let gap = !before.is_empty() && !before.ends_with(char::is_whitespace);
            let end = before.len();
            input.set_selected_range(end..end, cx);
            input.insert(format!("{}{text}", if gap { " " } else { "" }), window, cx);
        });
    }

    pub fn unsent(&self, cx: &App) -> Option<Outgoing> {
        (!self.draft.is_blank() && self.editing.is_none()).then(|| self.compose(cx))
    }

    pub fn is_empty(&self, cx: &App) -> bool {
        self.draft.is_blank() && !self.has_attachments(cx)
    }

    /// The first word an IME is still composing: the draft gets it only once it is committed.
    pub fn has_uncommitted_start(&self, cx: &App) -> bool {
        self.draft.is_blank() && !self.input.read(cx).value().trim().is_empty()
    }

    pub fn focus(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if std::mem::take(&mut self.previewing) {
            cx.notify();
        }
        self.input.update(cx, |state, cx| state.focus(window, cx));
    }

    pub fn has_focus(&self, window: &Window, cx: &App) -> bool {
        self.input.focus_handle(cx).contains_focused(window, cx) || self.cell_has_focus(window, cx)
    }

    /// Whether the input with the keyboard (a table cell or the main input) holds IME marked (not
    /// yet committed) text.
    pub fn is_composing(&self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let input = self
            .focused_cell_input(window, cx)
            .unwrap_or_else(|| self.input.clone());
        input.update(cx, |state, cx| {
            state.marked_text_range(window, cx).is_some()
        })
    }

    /// Marked IME text (Vietnamese Telex, Japanese, ...) changes the input without
    /// `InputEvent::Change`, which only comes once the word is committed. The input also
    /// notifies on every caret blink, so only new text counts.
    fn follow_composition(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let marked = self.input.update(cx, |state, cx| {
            state
                .marked_text_range(window, cx)
                .is_some()
                .then(|| state.value())
        });
        let changed = match (&self.composed_text, &marked) {
            (None, None) => return,
            (Some(before), None) => *before != self.input.read(cx).value(),
            (before, Some(_)) => *before != marked,
        };
        self.composed_text = marked;
        if changed {
            self.update_mention(cx);
            if self.mentions_team_or_channel(cx) {
                self.load_audience(cx);
            }
        }
    }

    fn render_emoji_popup(
        &self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let popup = self.emoji_popup.as_ref()?;
        let colon = popup.range.start..popup.range.start + 1;
        let anchor = self
            .input
            .read(cx)
            .range_to_bounds(&colon)
            .map(|bounds| bounds.origin);
        if anchor.is_none() {
            window.request_animation_frame();
        }
        let composer = cx.entity().downgrade();
        Some(emoji_popup::render(
            popup,
            &self.app.read(cx).directory,
            anchor,
            move |index, window, cx| {
                composer
                    .update(cx, |this, cx| {
                        if let Some(popup) = this.emoji_popup.as_mut() {
                            popup.highlighted = index;
                        }
                        this.accept_emoji(window, cx);
                    })
                    .ok();
            },
        ))
    }
}
