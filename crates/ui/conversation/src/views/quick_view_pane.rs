mod row_focus;

use std::collections::HashMap;
use std::rc::Rc;
use std::time::Instant;

use app_base::format::Zone;
use app_ui_kit::render::elements::emoji_text;
use app_ui_kit::spoken::{SpokenControl as _, counted, joined, read_heading, read_news, read_text};
use chrono::{DateTime, Local, NaiveDate, Utc};
use gpui_kit::assets::IconName;
use gpui_kit::component::scroll::ScrollableElement as _;
use gpui_kit::component::{h_flex, tooltip::Tooltip, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use store::{ReminderRecord, Sidebar};
use teams_core::{SavedMessage, team_avatar_key};

use self::row_focus::{RowFocus, RowHandles};
use super::avatar::{
    collect_missing_faces, person_avatar, spec_avatar, team_avatar, with_presence,
};
use super::conversation::{ConversationView, hosted_conversation};
use super::scroll_edge::with_top_edge;
use super::shared_tab::filter_chip;
use super::widgets::icon;
use crate::activity::{Entry, Kind};
use crate::activity_center::ActivityCenter;
use crate::i18n::tr;

use crate::app_state::{
    AppEvent, AppState, QuickView, selection_for, selection_for_or_store, selection_title,
};
use crate::data::{Person, PresenceKind};
use crate::format;
use crate::local_previews::LocalPreview;
use crate::notice::truncated;
use crate::reminders::ReminderSet;
use crate::scheduled::{conversation_of, thread_root_of};
use crate::sidebar_model::{AvatarSpec, avatar_for, chat_is_group, chat_presence_user};
use crate::theme::{self, ElevatedSurface as _};

const QUICK_VIEW_SCROLL_DIVIDER: &str = "shell/islands/main/quick-view-divider-scroll";
pub const QUICK_VIEW_EMPTY: &str = "shell/islands/main/quick-view-empty";
const HEADER_HEIGHT: f32 = 60.;
const HEADER_PADDING: f32 = 20.;
const AVATAR_SIZE: f32 = 32.;
const SENDER_AVATAR_SIZE: f32 = 16.;
const BUTTON_SIZE: f32 = 24.;
const BUTTON_INSET: f32 = 8.;
const ROW_PADDING: f32 = 12.;
const RING_WIDTH: f32 = 2.;
const PREVIEW_LINES: usize = 2;
const LIST_PADDING: f32 = 8.;
const LIST_MAX_WIDTH: f32 = 860.;
const SAVED_LIST_WIDTH: f32 = 500.;
const SPOKEN_PREVIEW_LIMIT: usize = 120;
const SPOKEN_ROW_LIMIT: usize = 60;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QuickRow {
    pub conversation_id: String,
    pub message_id: Option<String>,
    pub root_id: Option<String>,
    pub author_id: Option<String>,
    pub author: String,
    pub place: String,
    pub time: String,
    pub preview: String,
    pub avatar: Option<AvatarSpec>,
    pub team_avatar: Option<(String, String)>,
    pub presence_user: Option<String>,
    pub is_group: bool,
    pub saved: Option<SavedMessage>,
    /// A reminder row: its button completes the reminder, as Teams' hover action does.
    pub reminder: bool,
    /// The time shows as due, in Teams' alert colour.
    pub due: bool,
}

/// What the button in a row does.
struct RowAction {
    name: String,
    /// The words of the row, for a screen reader.
    row: String,
    icon: IconName,
    run: Rc<dyn Fn(&mut App)>,
}

impl QuickRow {
    fn words(&self) -> String {
        joined([
            self.author.clone(),
            truncated(&self.preview, SPOKEN_PREVIEW_LIMIT),
            self.place.clone(),
            self.time.clone(),
        ])
    }

    /// A saved message is listed under its chat, and names its author only in a group.
    fn saved_words(&self, presence: Option<PresenceKind>) -> String {
        let author = self.is_group.then(|| self.author.clone());
        joined([
            self.place.clone(),
            presence.map(PresenceKind::label).unwrap_or_default(),
            author.unwrap_or_default(),
            truncated(&self.preview, SPOKEN_PREVIEW_LIMIT),
            self.time.clone(),
        ])
    }

    fn key(&self) -> String {
        let message = self.message_id.as_deref().unwrap_or_default();
        format!("quick-row-{}-{message}", self.conversation_id)
    }
}

/// Rows come and go, so an id does not count them. One message can be listed twice: the lower row
/// is older and has the first id, so it keeps it when a newer one comes.
fn row_ids(rows: &[QuickRow]) -> Vec<SharedString> {
    let mut seen: HashMap<String, usize> = HashMap::new();
    let id = |row: &QuickRow| {
        let key = row.key();
        let times = seen.entry(key.clone()).or_default();
        *times += 1;
        SharedString::from(format!("{key}-{times}"))
    };
    let mut ids: Vec<_> = rows.iter().rev().map(id).collect();
    ids.reverse();
    ids
}

/// The button in a row reacts only while the mouse shows it, so the keyboard and a screen reader
/// have one of their own. It lies beside the row: macOS leaves out what is inside a button.
fn spoken_row(
    id: SharedString,
    row: Stateful<Div>,
    action: Option<&RowAction>,
    handles: &RowHandles,
) -> AnyElement {
    let spoken_action = action.map(|action| {
        let (run, pressed) = (action.run.clone(), action.run.clone());
        action_spot("spoken-action", BUTTON_INSET)
            .button_named(joined([
                action.name.clone(),
                truncated(&action.row, SPOKEN_ROW_LIMIT),
            ]))
            .track_focus(&handles.button)
            // A click leaves the keyboard where it is, such as in the reply field.
            .on_mouse_down(MouseButton::Left, |_, window, _| window.prevent_default())
            .border(px(RING_WIDTH))
            .focus_visible(|button| button.border_color(theme::accent()))
            .on_a11y_action(AccessibleAction::Click, move |_, _, cx| pressed(cx))
            .on_click(move |event, _, cx| {
                if event.is_keyboard() {
                    run(cx)
                }
            })
    });
    let tag = id.clone();
    div()
        .id(id)
        .debug_selector(move || tag.to_string())
        .relative()
        .w_full()
        .child(row)
        .children(spoken_action)
        .into_any_element()
}

fn action_spot(id: &'static str, inset: f32) -> Stateful<Div> {
    div()
        .id(id)
        .absolute()
        .right(px(inset))
        .top(px(inset))
        .size(px(BUTTON_SIZE))
        .rounded(px(6.))
}

fn row_frame(words: String, group: SharedString, handles: &RowHandles) -> Stateful<Div> {
    h_flex()
        .id("quick-row")
        .button_named(words)
        .group(group)
        .track_focus(&handles.row)
        .relative()
        .w_full()
        .p(px(ROW_PADDING - RING_WIDTH))
        .gap(px(12.))
        .items_start()
        .rounded(px(8.))
        .border(px(RING_WIDTH))
        .focus_visible(|row| row.border_color(theme::accent()))
        .cursor_pointer()
}

/// `shown`: also without the mouse over the row.
fn action_button(action: &RowAction, group: SharedString, shown: bool) -> Stateful<Div> {
    let (name, run) = (action.name.clone(), action.run.clone());
    // Its place counts from inside the border of the row.
    action_spot("quick-row-action", BUTTON_INSET - RING_WIDTH)
        .flex()
        .items_center()
        .justify_center()
        .cursor_pointer()
        .when(!shown, |button| {
            (button.invisible()).group_hover(group, |button| button.visible())
        })
        .hover(|button| button.bg(theme::popup_hover()))
        .child(icon(action.icon, 14., theme::text_muted()))
        .tooltip(move |window, cx| Tooltip::new(name.clone()).build(window, cx))
        .on_click(move |_, _, cx| {
            cx.stop_propagation();
            run(cx)
        })
}

fn place_of(sidebar: &Sidebar, conversation_id: &str) -> Option<String> {
    selection_for(sidebar, conversation_id).map(|selection| selection_title(sidebar, &selection))
}

fn time_label(time: DateTime<Utc>, today: NaiveDate, offset: Zone) -> String {
    format::list_time_label(time, today, offset)
}

pub fn mention_rows(
    entries: &[Entry],
    sidebar: &Sidebar,
    today: NaiveDate,
    offset: Zone,
) -> Vec<QuickRow> {
    let mut mentions: Vec<&Entry> = entries
        .iter()
        .filter(|entry| entry.kind == Kind::Mention)
        .collect();
    mentions.sort_by(|left, right| right.updated_at.cmp(&left.updated_at));
    mentions
        .into_iter()
        .map(|entry| {
            let actor = entry.actors.first();
            QuickRow {
                conversation_id: entry.conversation_id.clone(),
                message_id: Some(entry.source_message_id().to_owned()).filter(|id| !id.is_empty()),
                root_id: entry.reply_id.is_some().then(|| entry.message_id.clone()),
                author_id: actor.and_then(|actor| actor.user_id.clone()),
                author: actor
                    .map(|actor| actor.name.clone())
                    .unwrap_or_else(|| tr("quick_view.unknown_author")),
                place: place_of(sidebar, &entry.conversation_id)
                    .or_else(|| entry.source_label.clone())
                    .unwrap_or_default(),
                time: time_label(entry.updated_at, today, offset),
                preview: entry.preview.clone(),
                avatar: None,
                team_avatar: None,
                presence_user: None,
                is_group: false,
                saved: None,
                reminder: false,
                due: false,
            }
        })
        .collect()
}

pub fn draft_rows(previews: &HashMap<String, LocalPreview>, sidebar: &Sidebar) -> Vec<QuickRow> {
    let mut rows: Vec<QuickRow> = previews
        .iter()
        .filter_map(|(conversation_id, preview)| {
            let LocalPreview::Draft(text) = preview else {
                return None;
            };
            // A draft of a channel thread opens that thread.
            let thread_root = thread_root_of(conversation_id).map(str::to_owned);
            let conversation_id = conversation_of(conversation_id);
            let place = place_of(sidebar, conversation_id)?;
            Some(QuickRow {
                conversation_id: conversation_id.to_owned(),
                message_id: thread_root.clone(),
                root_id: thread_root,
                author_id: None,
                author: place.clone(),
                place: String::new(),
                time: String::new(),
                preview: text.clone(),
                avatar: None,
                team_avatar: None,
                presence_user: None,
                is_group: false,
                saved: None,
                reminder: false,
                due: false,
            })
        })
        .collect();
    rows.sort_by_cached_key(|row| store::name_sort_key(&row.author));
    rows
}

pub fn saved_rows(
    items: &[SavedMessage],
    sidebar: &Sidebar,
    me: Option<&Person>,
    today: NaiveDate,
    offset: Zone,
) -> Vec<QuickRow> {
    items
        .iter()
        .map(|item| {
            let chat = sidebar
                .chats
                .iter()
                .find(|chat| chat.id == item.conversation_id);
            let team = sidebar.teams.iter().find(|entry| {
                entry
                    .channels
                    .iter()
                    .any(|channel| channel.id == item.conversation_id)
            });
            let author = item
                .author_name
                .as_deref()
                .map(str::trim)
                .filter(|name| !name.is_empty())
                .map(str::to_owned)
                .unwrap_or_else(|| tr("quick_view.unknown_author"));
            let place = place_of(sidebar, &item.conversation_id)
                .or_else(|| {
                    item.topic
                        .as_deref()
                        .map(str::trim)
                        .filter(|topic| !topic.is_empty())
                        .map(str::to_owned)
                })
                .unwrap_or_else(|| author.clone());
            QuickRow {
                conversation_id: item.conversation_id.clone(),
                message_id: Some(item.message_id.clone()),
                root_id: Some(item.root_id.clone()),
                author_id: item.author_id.clone(),
                author,
                place,
                time: time_label(item.saved_at, today, offset),
                preview: item.preview.clone(),
                avatar: chat.map(|chat| avatar_for(chat, me)),
                team_avatar: team.map(|entry| (entry.team.id.clone(), entry.team.name.clone())),
                presence_user: chat.and_then(|chat| chat_presence_user(chat, me)),
                is_group: chat.map_or_else(|| team.is_some(), chat_is_group),
                saved: Some(item.clone()),
                reminder: false,
                due: false,
            }
        })
        .collect()
}

/// The filters above Teams' list of saved messages. One at a time.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SavedFilter {
    Chats,
    Channels,
}

impl SavedFilter {
    const ALL: [SavedFilter; 2] = [SavedFilter::Chats, SavedFilter::Channels];

    fn label(self) -> String {
        tr(match self {
            SavedFilter::Chats => "quick_view.saved_chats",
            SavedFilter::Channels => "quick_view.saved_channels",
        })
    }

    fn empty_text(self) -> String {
        tr(match self {
            SavedFilter::Chats => "quick_view.saved_chats_empty",
            SavedFilter::Channels => "quick_view.saved_channels_empty",
        })
    }

    /// The channel of a saved post can be missing in the sidebar, after leaving its team.
    fn admits(self, conversation_id: &str, sidebar: &Sidebar) -> bool {
        let channel = teams_core::roster_event::has_channel_id(conversation_id)
            || (sidebar.teams.iter())
                .flat_map(|entry| &entry.channels)
                .any(|channel| channel.id == conversation_id);
        channel == (self == SavedFilter::Channels)
    }
}

/// The filters above Teams' reminder list.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReminderFilter {
    Due,
    Upcoming,
    Completed,
}

impl ReminderFilter {
    const ALL: [ReminderFilter; 3] = [
        ReminderFilter::Due,
        ReminderFilter::Upcoming,
        ReminderFilter::Completed,
    ];

    fn label(self) -> String {
        tr(match self {
            ReminderFilter::Due => "quick_view.reminder_due",
            ReminderFilter::Upcoming => "quick_view.reminder_upcoming",
            ReminderFilter::Completed => "quick_view.reminder_completed",
        })
    }
}

/// Due reminders first, then upcoming ones, each soonest first, then the completed ones. Without
/// a filter only the open ones show.
pub fn reminder_rows(
    reminders: &ReminderSet,
    filters: &[ReminderFilter],
    sidebar: &Sidebar,
    now: DateTime<Local>,
) -> Vec<QuickRow> {
    let utc_now = now.with_timezone(&Utc);
    let row = |item: &ReminderRecord, kind: ReminderFilter| QuickRow {
        conversation_id: item.conversation_id.clone(),
        message_id: Some(item.message_id.clone()),
        root_id: item.root_id.clone(),
        author_id: item.author_id.clone(),
        author: item
            .author_name
            .clone()
            .unwrap_or_else(|| tr("quick_view.unknown_author")),
        place: place_of(sidebar, &item.conversation_id).unwrap_or_default(),
        time: match kind {
            ReminderFilter::Upcoming => crate::reminders::due_label(item.remind_at, now),
            kind => kind.label(),
        },
        preview: item.preview.clone(),
        avatar: None,
        team_avatar: None,
        presence_user: None,
        is_group: false,
        saved: None,
        reminder: kind != ReminderFilter::Completed,
        due: kind == ReminderFilter::Due,
    };
    let (due, upcoming): (Vec<_>, Vec<_>) = reminders
        .items()
        .iter()
        .partition(|item| item.remind_at <= utc_now);
    [
        (ReminderFilter::Due, due),
        (ReminderFilter::Upcoming, upcoming),
        (
            ReminderFilter::Completed,
            reminders.completed().iter().collect(),
        ),
    ]
    .into_iter()
    .filter(|(kind, _)| match filters {
        [] => *kind != ReminderFilter::Completed,
        filters => filters.contains(kind),
    })
    .flat_map(|(kind, items)| items.into_iter().map(move |item| (kind, item)))
    .map(|(kind, item)| row(item, kind))
    .collect()
}

pub enum QuickViewEvent {
    Open {
        conversation_id: String,
        message_id: Option<String>,
    },
}

pub struct QuickViewPane {
    app: Entity<AppState>,
    activity: Entity<ActivityCenter>,
    scroll: ScrollHandle,
    focus: FocusHandle,
    row_focus: RowFocus,
    selected_saved: Option<(String, String)>,
    detail_conversation: Option<Entity<ConversationView>>,
    covered: bool,
    reminder_filters: Vec<ReminderFilter>,
    saved_filter: Option<SavedFilter>,
    _observations: [Subscription; 2],
}

impl EventEmitter<QuickViewEvent> for QuickViewPane {}

fn quick_event(event: &AppEvent) -> bool {
    matches!(
        event,
        AppEvent::Saved
            | AppEvent::Reminders
            | AppEvent::LocalPreviews
            | AppEvent::StoredDrafts
            | AppEvent::Sidebar
            | AppEvent::Directory
            | AppEvent::Messages(_)
            | AppEvent::Selection
            | AppEvent::Activity
            | AppEvent::Refresh
    )
}

impl QuickViewPane {
    pub fn new(
        app: Entity<AppState>,
        activity: Entity<ActivityCenter>,
        cx: &mut Context<Self>,
    ) -> Self {
        let observations = [
            cx.subscribe(&app, |this, app, event: &AppEvent, cx| {
                if !quick_event(event) {
                    return;
                }
                let state = app.read(cx);
                if state.quick_view != Some(QuickView::Saved) {
                    this.hide_detail(cx);
                } else if let Some((conversation_id, message_id)) = &this.selected_saved {
                    let still_saved = state.saved.items().iter().any(|item| {
                        &item.conversation_id == conversation_id && &item.message_id == message_id
                    });
                    if !still_saved {
                        this.hide_detail(cx);
                    }
                }
                cx.notify();
            }),
            cx.observe(&activity, |_, _, cx| cx.notify()),
        ];
        QuickViewPane {
            app,
            activity,
            scroll: ScrollHandle::new(),
            focus: cx.focus_handle(),
            row_focus: RowFocus::default(),
            selected_saved: None,
            detail_conversation: None,
            covered: false,
            reminder_filters: Vec::new(),
            saved_filter: None,
            _observations: observations,
        }
    }

    /// Updates whether the quick-view pane is hidden behind another tab or overlay.
    pub fn set_covered(&mut self, covered: bool, cx: &mut Context<Self>) {
        if self.covered == covered {
            return;
        }
        self.covered = covered;
        self.cover_detail(cx);
    }

    /// The view stays: a reply begun under a channel post is stored nowhere else.
    fn hide_detail(&mut self, cx: &mut Context<Self>) {
        self.selected_saved = None;
        self.cover_detail(cx);
    }

    /// A detail nobody sees must not mark its chat read, and hands its draft over.
    fn cover_detail(&self, cx: &mut Context<Self>) {
        let covered = self.covered || self.selected_saved.is_none();
        if let Some(detail) = &self.detail_conversation {
            detail.update(cx, |view, cx| view.set_covered(covered, cx));
        }
    }

    /// Puts the keyboard on the row that had it last, or on the first one.
    pub fn focus_list(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let target = self.row_focus.current().unwrap_or(&self.focus);
        window.focus(target, cx);
        self.row_focus.reveal_soon();
        cx.notify();
    }

    fn on_list_key(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        if event.keystroke.modifiers.modified() {
            return;
        }
        if let Some(target) = self.row_focus.target(&event.keystroke.key, window) {
            window.focus(target, cx);
            self.row_focus.reveal_soon();
            cx.stop_propagation();
            cx.notify();
        }
    }

    /// Keeps the keyboard in the list when its row goes, as after "Complete".
    fn follow_rows(
        &mut self,
        rows: &[QuickRow],
        ids: &[SharedString],
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Vec<RowHandles> {
        let has_button = |row: &QuickRow| row.saved.is_some() || row.reminder;
        let rows: Vec<_> = (ids.iter().cloned())
            .zip(rows.iter().map(has_button))
            .collect();
        let had_focus = self.row_focus.has_focus(window);
        if let Some(next) = self.row_focus.follow(&rows, window, cx) {
            window.focus(&next, cx);
        } else if had_focus && rows.is_empty() {
            window.focus(&self.focus, cx);
        }
        self.row_focus.note_focused(window, cx);
        self.row_focus.handles(window)
    }

    fn rows(&self, view: QuickView, cx: &App) -> Vec<QuickRow> {
        let state = self.app.read(cx);
        let offset = Zone::Local;
        let today = Local::now().date_naive();
        match view {
            QuickView::Mentions => mention_rows(
                self.activity.read(cx).feed().entries(),
                &state.sidebar,
                today,
                offset,
            ),
            QuickView::Drafts => draft_rows(&state.local_previews, &state.sidebar),
            QuickView::Saved => saved_rows(
                state.saved.items(),
                &state.sidebar,
                state.directory.me.as_ref(),
                today,
                offset,
            )
            .into_iter()
            .filter(|row| {
                (self.saved_filter)
                    .is_none_or(|filter| filter.admits(&row.conversation_id, &state.sidebar))
            })
            .collect(),
            QuickView::Reminders => reminder_rows(
                &state.reminders,
                &self.reminder_filters,
                &state.sidebar,
                Local::now(),
            ),
        }
    }

    fn request_lazy_data(
        &self,
        faces: Vec<String>,
        presence_users: Vec<String>,
        cx: &mut Context<Self>,
    ) {
        if faces.is_empty() && presence_users.is_empty() {
            return;
        }
        let app = self.app.clone();
        cx.defer(move |cx| {
            app.update(cx, |state, cx| {
                state.request_avatars(faces, cx);
                state.request_presence(presence_users, cx);
            });
        });
    }

    fn select_saved(
        &mut self,
        conversation_id: &str,
        message_id: &str,
        root_id: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let selection = {
            let state = self.app.read(cx);
            selection_for_or_store(&state.sidebar, &state.store, conversation_id)
        };
        let Some(selection) = selection else {
            return;
        };
        self.selected_saved = Some((conversation_id.to_owned(), message_id.to_owned()));
        let detail = match &self.detail_conversation {
            Some(detail) => detail.clone(),
            None => {
                let app = self.app.clone();
                let initial = selection.clone();
                let covered = self.covered;
                let entity = cx.new(|cx| {
                    let mut view = ConversationView::for_saved(app, initial, window, cx);
                    view.set_covered(covered, cx);
                    view
                });
                self.detail_conversation = Some(entity.clone());
                entity
            }
        };
        self.cover_detail(cx);
        detail.update(cx, |view, cx| {
            view.show_saved_message(selection, message_id, root_id, window, cx);
            view.take_focus(window, cx);
        });
        cx.notify();
    }

    fn header(&self, view: QuickView, count: usize) -> Div {
        let shows_count = view != QuickView::Saved && count > 0;
        h_flex()
            .h(px(HEADER_HEIGHT))
            .flex_none()
            .px(px(HEADER_PADDING))
            .gap(px(8.))
            .items_center()
            .child(
                read_heading("quick-view-title", view.title())
                    .when(shows_count, |title| {
                        title.heading_reading(counted(&view.title(), count))
                    })
                    .text_size(theme::text_heading())
                    .font_weight(FontWeight::BOLD)
                    .text_color(theme::text()),
            )
            .when(shows_count, |header| {
                header.child(
                    div()
                        .text_size(theme::text_small())
                        .text_color(theme::text_muted())
                        .child(count.to_string()),
                )
            })
    }

    fn reminder_filter_bar(&self, cx: &Context<Self>) -> Div {
        h_flex()
            .flex_none()
            .px(px(HEADER_PADDING))
            .pt(px(12.))
            .gap(px(8.))
            .children(ReminderFilter::ALL.map(|filter| {
                let active = self.reminder_filters.contains(&filter);
                filter_chip(
                    ElementId::Name(format!("reminder-filter-{filter:?}").into()),
                    filter.label(),
                    active,
                )
                .on_press(cx.listener(move |this, _, _, cx| {
                    if active {
                        this.reminder_filters.retain(|chosen| *chosen != filter);
                    } else {
                        this.reminder_filters.push(filter);
                    }
                    cx.notify();
                }))
            }))
    }

    fn saved_filter_bar(&self, cx: &Context<Self>) -> Div {
        h_flex()
            .flex_none()
            .flex_wrap()
            .px(px(HEADER_PADDING))
            .pt(px(12.))
            .gap(px(8.))
            .children(SavedFilter::ALL.map(|filter| {
                let active = self.saved_filter == Some(filter);
                filter_chip(
                    ElementId::Name(format!("saved-filter-{filter:?}").into()),
                    filter.label(),
                    active,
                )
                .on_press(cx.listener(move |this, _, _, cx| {
                    this.saved_filter = (!active).then_some(filter);
                    cx.notify();
                }))
            }))
    }

    fn row_action(&self, row: &QuickRow) -> Option<RowAction> {
        let app = self.app.clone();
        if let Some(item) = row.saved.clone() {
            return Some(RowAction {
                name: tr("quick_view.unsave"),
                row: row.saved_words(None),
                icon: IconName::BookmarkOff,
                run: Rc::new(move |cx| {
                    let entry = item.clone();
                    app.update(cx, |state, cx| state.set_saved(entry, false, cx));
                }),
            });
        }
        let conversation_id = row.conversation_id.clone();
        let message_id = row.message_id.clone().unwrap_or_default();
        row.reminder.then(|| RowAction {
            name: tr("quick_view.complete"),
            row: row.words(),
            icon: IconName::Check,
            run: Rc::new(move |cx| {
                app.update(cx, |state, cx| {
                    state.complete_reminder(&conversation_id, &message_id, cx)
                })
            }),
        })
    }

    fn row(
        &self,
        id: SharedString,
        row: &QuickRow,
        handles: &RowHandles,
        cx: &Context<Self>,
    ) -> AnyElement {
        let group = SharedString::from(format!("{id}-group"));
        let (conversation_id, message_id) = (row.conversation_id.clone(), row.message_id.clone());
        let action = self.row_action(row);
        let time_color = if row.due {
            theme::red()
        } else {
            theme::text_muted()
        };
        let directory = &self.app.read(cx).directory;
        let button = action
            .as_ref()
            .map(|action| action_button(action, group.clone(), handles.button_shown));
        let drawn = row_frame(row.words(), group, handles)
            .hover(|row| row.bg(theme::row_hover()))
            .child(div().flex_none().size(px(AVATAR_SIZE)).child(person_avatar(
                directory,
                row.author_id.as_deref(),
                &row.author,
                AVATAR_SIZE,
            )))
            .child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .gap(px(2.))
                    .child(
                        h_flex()
                            .gap(px(8.))
                            .items_baseline()
                            .child(
                                div()
                                    .flex_none()
                                    .text_size(theme::text_body())
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(theme::text())
                                    .child(row.author.clone()),
                            )
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .truncate()
                                    .text_size(theme::text_small())
                                    .text_color(theme::text_muted())
                                    .child(row.place.clone()),
                            )
                            .child(
                                div()
                                    .flex_none()
                                    .pr(px(BUTTON_SIZE + 8.))
                                    .text_size(theme::text_small())
                                    .text_color(time_color)
                                    .child(row.time.clone()),
                            ),
                    )
                    .child(
                        div()
                            .line_clamp(PREVIEW_LINES)
                            .text_ellipsis()
                            .text_size(theme::text_body())
                            .line_height(relative(1.4))
                            .text_color(theme::text_soft())
                            .child(emoji_text(row.preview.clone())),
                    ),
            )
            .children(button)
            .on_press(cx.listener(move |_, _, _, cx| {
                cx.emit(QuickViewEvent::Open {
                    conversation_id: conversation_id.clone(),
                    message_id: message_id.clone(),
                });
            }));
        spoken_row(id, drawn, action.as_ref(), handles)
    }

    fn saved_avatar(&self, row: &QuickRow, ring: Hsla, cx: &App) -> AnyElement {
        let directory = &self.app.read(cx).directory;
        if let Some(spec) = &row.avatar {
            let base = spec_avatar(directory, spec, AVATAR_SIZE, ring);
            return if let Some(user_id) = row.presence_user.as_deref() {
                with_presence(base, directory.presence_of(user_id), AVATAR_SIZE, ring)
                    .into_any_element()
            } else {
                base
            };
        }
        if let Some((team_id, team_name)) = &row.team_avatar {
            return team_avatar(
                directory.avatar(&team_avatar_key(team_id)),
                team_name,
                team_id,
                AVATAR_SIZE,
                6.,
            )
            .into_any_element();
        }
        person_avatar(
            directory,
            row.author_id.as_deref(),
            &row.author,
            AVATAR_SIZE,
        )
    }

    fn saved_message_line(&self, row: &QuickRow, cx: &App) -> AnyElement {
        let preview_text = |text: String| {
            div()
                .flex_1()
                .min_w_0()
                .line_clamp(PREVIEW_LINES)
                .text_ellipsis()
                .text_size(theme::text_label())
                .line_height(relative(1.4))
                .text_color(theme::text_soft())
                .child(emoji_text(text))
        };
        if !row.is_group {
            return preview_text(row.preview.clone()).into_any_element();
        }
        let directory = &self.app.read(cx).directory;
        let line_text = if row.preview.is_empty() {
            row.author.clone()
        } else {
            format!("{}: {}", row.author, row.preview)
        };
        h_flex()
            .gap(px(6.))
            .items_start()
            .child(
                div()
                    .flex_none()
                    .mt(px(2.))
                    .size(px(SENDER_AVATAR_SIZE))
                    .child(person_avatar(
                        directory,
                        row.author_id.as_deref(),
                        &row.author,
                        SENDER_AVATAR_SIZE,
                    )),
            )
            .child(preview_text(line_text))
            .into_any_element()
    }

    fn saved_row(
        &self,
        id: SharedString,
        row: &QuickRow,
        handles: &RowHandles,
        cx: &Context<Self>,
    ) -> AnyElement {
        let group = SharedString::from(format!("{id}-group"));
        let selected = self
            .selected_saved
            .as_ref()
            .is_some_and(|(conversation_id, message_id)| {
                conversation_id == &row.conversation_id
                    && Some(message_id.as_str()) == row.message_id.as_deref()
            });
        let ring = if selected {
            theme::surface_raised()
        } else {
            theme::surface()
        };
        let avatar = self.saved_avatar(row, ring, cx);
        let message_line = self.saved_message_line(row, cx);
        let presence = (row.presence_user.as_deref())
            .map(|user_id| self.app.read(cx).directory.presence_of(user_id).kind())
            .filter(|kind| *kind != PresenceKind::Unknown);
        let action = self.row_action(row);
        let button = action
            .as_ref()
            .map(|action| action_button(action, group.clone(), handles.button_shown));
        let conversation_id = row.conversation_id.clone();
        let message_id = row.message_id.clone();
        let root_id = row.root_id.clone();
        let drawn = row_frame(row.saved_words(presence), group.clone(), handles)
            .aria_toggled(selected.into())
            .when(selected, |row| {
                row.bg(theme::surface_raised()).contrast_outline()
            })
            .when(!selected, |row| row.hover(|row| row.bg(theme::row_hover())))
            .child(div().flex_none().size(px(AVATAR_SIZE)).child(avatar))
            .child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .gap(px(2.))
                    .child(
                        h_flex()
                            .gap(px(8.))
                            .items_baseline()
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .truncate()
                                    .text_size(theme::text_body())
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(theme::text())
                                    .child(emoji_text(row.place.clone())),
                            )
                            .child(
                                div()
                                    .flex_none()
                                    .text_size(theme::text_small())
                                    .text_color(theme::text_muted())
                                    .group_hover(group, |time| time.invisible())
                                    .when(handles.button_shown, |time| time.invisible())
                                    .child(row.time.clone()),
                            ),
                    )
                    .child(message_line),
            )
            .children(button)
            .on_press(cx.listener(move |this, _, window, cx| {
                this.select_saved(
                    &conversation_id,
                    message_id.as_deref().unwrap_or_default(),
                    root_id.as_deref().unwrap_or_default(),
                    window,
                    cx,
                );
            }));
        spoken_row(id, drawn, action.as_ref(), handles)
    }

    fn saved_detail_pane(&self, cx: &App) -> AnyElement {
        if self.selected_saved.is_some()
            && let Some(detail) = &self.detail_conversation
        {
            return hosted_conversation(detail.clone(), cx).into_any_element();
        }
        v_flex()
            .flex_1()
            .size_full()
            .items_center()
            .justify_center()
            .px(px(32.))
            .gap(px(16.))
            .child(
                div()
                    .size(px(64.))
                    .rounded_full()
                    .bg(theme::surface_raised())
                    .flex()
                    .items_center()
                    .justify_center()
                    .child(icon(IconName::Bookmark, 28., theme::accent_text())),
            )
            .child(
                div()
                    .max_w(px(320.))
                    .text_center()
                    .text_size(theme::text_body())
                    .line_height(relative(1.45))
                    .text_color(theme::text_muted())
                    .child(read_text(
                        "saved-detail-empty",
                        tr("quick_view.saved_detail_empty"),
                    )),
            )
            .into_any_element()
    }

    fn list_column(
        &self,
        view: QuickView,
        mut list: Vec<AnyElement>,
        count: usize,
        mut max_row_width: Option<f32>,
        filters: Option<Div>,
        cx: &Context<Self>,
    ) -> Stateful<Div> {
        if list.is_empty() {
            max_row_width = None;
            list.push(
                div()
                    .debug_selector(|| QUICK_VIEW_EMPTY.into())
                    .py(px(32.))
                    .px(px(24.))
                    .text_center()
                    .text_size(theme::text_label())
                    .text_color(theme::text_muted())
                    .child(read_news(
                        "quick-view-empty",
                        match self.saved_filter {
                            Some(filter) if view == QuickView::Saved && filters.is_some() => {
                                filter.empty_text()
                            }
                            _ => view.empty_text(),
                        },
                    ))
                    .into_any_element(),
            );
        }
        v_flex()
            .id("quick-view-column")
            .group_named(view.title())
            .track_focus(&self.focus)
            .on_key_down(cx.listener(Self::on_list_key))
            .child(self.header(view, count))
            .child(div().w_full().h(px(1.)).flex_none().bg(theme::border()))
            .children(filters)
            .child(with_top_edge(
                v_flex()
                    .id("quick-view-list")
                    .flex_1()
                    .min_h_0()
                    .px(px(HEADER_PADDING - 12.))
                    .py(px(LIST_PADDING))
                    .overflow_y_scrollbar()
                    .track_scroll(&self.scroll)
                    .child(
                        v_flex()
                            .on_children_prepainted(self.row_focus.reveal(
                                LIST_PADDING,
                                &self.scroll,
                                cx.entity_id(),
                            ))
                            .w_full()
                            .when_some(max_row_width, |column, max_w| column.max_w(px(max_w)))
                            .children(list),
                    ),
                &self.scroll,
                QUICK_VIEW_SCROLL_DIVIDER,
            ))
    }
}

impl Render for QuickViewPane {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let view = self.app.read(cx).quick_view.unwrap_or(QuickView::Saved);
        let rows = self.rows(view, cx);
        let ids = row_ids(&rows);
        let handles = self.follow_rows(&rows, &ids, window, cx);
        if view == QuickView::Saved {
            let mut faces = Vec::new();
            let mut presence_users = Vec::new();
            {
                let state = self.app.read(cx);
                let directory = &state.directory;
                let pushed = state.presence_pushed();
                let presence_now = Instant::now();
                for row in &rows {
                    if let Some(spec) = &row.avatar {
                        collect_missing_faces(spec, directory, &mut faces);
                    } else if let Some((team_id, _)) = &row.team_avatar {
                        let key = team_avatar_key(team_id);
                        if directory.needs_avatar(&key) {
                            faces.push(key);
                        }
                    } else if let Some(author_id) = row.author_id.as_deref()
                        && directory.needs_avatar(author_id)
                    {
                        faces.push(author_id.to_owned());
                    }
                    if row.is_group
                        && let Some(author_id) = row.author_id.as_deref()
                        && directory.needs_avatar(author_id)
                    {
                        faces.push(author_id.to_owned());
                    }
                    if let Some(user_id) = row.presence_user.as_deref()
                        && directory.needs_presence(user_id, presence_now, pushed)
                    {
                        presence_users.push(user_id.to_owned());
                    }
                }
            }
            self.request_lazy_data(faces, presence_users, cx);

            let list: Vec<AnyElement> = rows
                .iter()
                .zip(ids)
                .zip(&handles)
                .map(|((row, id), handles)| self.saved_row(id, row, handles, cx))
                .collect();
            let any_saved = !self.app.read(cx).saved.items().is_empty();
            let filters = any_saved.then(|| self.saved_filter_bar(cx));
            return h_flex()
                .debug_selector(|| "shell/islands/main".into())
                .flex_1()
                .w_full()
                .min_w_0()
                .h_full()
                .rounded(px(10.))
                .bg(theme::surface())
                .overflow_hidden()
                .child(
                    self.list_column(view, list, rows.len(), None, filters, cx)
                        .w(px(SAVED_LIST_WIDTH))
                        .max_w(relative(0.55))
                        .flex_none()
                        .h_full(),
                )
                .child(div().w(px(1.)).h_full().flex_none().bg(theme::border()))
                .child(
                    v_flex()
                        .flex_1()
                        .min_w_0()
                        .h_full()
                        .child(self.saved_detail_pane(cx)),
                )
                .into_any_element();
        }
        let list: Vec<AnyElement> = rows
            .iter()
            .zip(ids)
            .zip(&handles)
            .map(|((row, id), handles)| self.row(id, row, handles, cx))
            .collect();
        let filters = (view == QuickView::Reminders).then(|| self.reminder_filter_bar(cx));
        self.list_column(view, list, rows.len(), Some(LIST_MAX_WIDTH), filters, cx)
            .debug_selector(|| "shell/islands/main".into())
            .flex_1()
            .w_full()
            .min_w_0()
            .h_full()
            .rounded(px(10.))
            .bg(theme::surface())
            .overflow_hidden()
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use std::collections::{HashMap, HashSet};

    use chrono::{FixedOffset, NaiveDate, TimeZone, Utc};
    use store::{ChatRecord, MemberRecord, Sidebar};
    use teams_core::SavedMessage;

    use super::{ReminderFilter, SavedFilter, draft_rows, mention_rows, reminder_rows, saved_rows};
    use crate::activity::{Actor, Entry, Kind};
    use crate::data::Person;
    use crate::local_previews::LocalPreview;
    use crate::sidebar_model::AvatarSpec;

    fn entry(id: &str, kind: Kind, minute: u32) -> Entry {
        Entry {
            id: id.to_owned(),
            conversation_id: "19:chat".to_owned(),
            kind,
            message_id: format!("m-{id}"),
            actors: vec![Actor {
                user_id: Some("ada".to_owned()),
                name: "Ada".to_owned(),
            }],
            preview: "@Dana look".to_owned(),
            updated_at: Utc.with_ymd_and_hms(2026, 11, 8, 9, minute, 0).unwrap(),
            ..Entry::default()
        }
    }

    /// Two rows with one id can't both be in the accessibility tree.
    #[test]
    fn a_message_listed_twice_has_two_ids() {
        let entries = [
            entry("a", Kind::Mention, 1),
            entry("a", Kind::Mention, 2),
            entry("b", Kind::Mention, 3),
        ];
        let offset = FixedOffset::east_opt(0).unwrap().into();
        let today = NaiveDate::from_ymd_opt(2026, 11, 8).unwrap();
        let rows = mention_rows(&entries, &Sidebar::default(), today, offset);
        let ids = super::row_ids(&rows);
        let distinct: HashSet<_> = ids.iter().collect();
        assert_eq!(distinct.len(), 3, "{ids:?}");
        let before = super::row_ids(&rows[2..]);
        assert_eq!(before[0], ids[2], "a row keeps its id under a newer one");
    }

    #[test]
    fn a_saved_filter_keeps_chats_or_channels() {
        let mut sidebar = Sidebar::default();
        sidebar.teams.push(store::SidebarTeam {
            team: store::TeamRecord {
                id: "team".into(),
                name: "Team".into(),
            },
            channels: vec![store::ChannelRecord {
                id: "listed".into(),
                team_id: "team".into(),
                name: "Listed".into(),
                membership_type: None,
                last_message_at: None,
                unread: false,
            }],
            hidden: false,
            rights: Default::default(),
            hidden_channel_ids: Vec::new(),
            threaded_channel_ids: Vec::new(),
            notifications: Default::default(),
            mentions: Default::default(),
            access: Default::default(),
        });
        let admits = |filter: SavedFilter, id| filter.admits(id, &sidebar);
        assert!(admits(SavedFilter::Channels, "listed"));
        assert!(admits(SavedFilter::Channels, "19:old@thread.skype"));
        assert!(admits(SavedFilter::Chats, "19:a@thread.v2"));
        assert!(!admits(SavedFilter::Channels, "19:a@thread.v2"));
        assert!(admits(SavedFilter::Channels, "19:left@thread.tacv2"));
        assert!(!admits(SavedFilter::Chats, "19:left@thread.tacv2"));
    }

    #[test]
    fn reminders_show_the_open_ones_or_what_the_filters_ask_for() {
        let now = chrono::Local::now();
        let listed = |id: &str, minutes, completed: bool| teams_core::MessageReminder {
            conversation_id: "19:chat".to_owned(),
            message_id: id.to_owned(),
            root_id: id.to_owned(),
            author_id: None,
            author_name: None,
            preview: String::new(),
            due_at: now.to_utc() + chrono::Duration::minutes(minutes),
            completed_at: completed.then(|| now.to_utc()),
        };
        let reminders = crate::reminders::ReminderSet::default().synced(
            vec![
                listed("later", 60, false),
                listed("due", -5, false),
                listed("done", -90, true),
            ],
            now.to_utc(),
        );
        let shown = |filters: &[ReminderFilter]| -> Vec<String> {
            reminder_rows(&reminders, filters, &Sidebar::default(), now)
                .into_iter()
                .filter_map(|row| row.message_id)
                .collect()
        };
        assert_eq!(shown(&[]), ["due", "later"]);
        assert_eq!(shown(&[ReminderFilter::Upcoming]), ["later"]);
        assert_eq!(shown(&[ReminderFilter::Completed]), ["done"]);
        assert_eq!(
            shown(&[ReminderFilter::Completed, ReminderFilter::Due]),
            ["due", "done"]
        );
    }

    #[test]
    fn mentions_list_only_mentions_newest_first() {
        let entries = [
            entry("a", Kind::Mention, 1),
            entry("b", Kind::Reaction, 2),
            entry("c", Kind::Mention, 3),
        ];
        let offset = FixedOffset::east_opt(0).unwrap().into();
        let today = NaiveDate::from_ymd_opt(2026, 11, 8).unwrap();
        let rows = mention_rows(&entries, &Sidebar::default(), today, offset);
        let ids: Vec<_> = rows
            .iter()
            .map(|row| row.message_id.clone().unwrap())
            .collect();
        assert_eq!(ids, ["m-c", "m-a"]);
        assert_eq!(rows[0].author, "Ada");
        assert_eq!(rows[0].root_id, None);

        let mut reply = entry("d", Kind::Mention, 4);
        reply.reply_id = Some("r-d".to_owned());
        let rows = mention_rows(&[reply], &Sidebar::default(), today, offset);
        assert_eq!(rows[0].message_id.as_deref(), Some("r-d"));
        assert_eq!(rows[0].root_id.as_deref(), Some("m-d"));
    }

    #[test]
    fn a_thread_draft_is_listed_under_its_channel_and_opens_the_thread() {
        let store = store::Store::open_in_memory().unwrap();
        crate::demo::seed(&store);
        let sidebar = store.sidebar().unwrap();
        let previews = HashMap::from([(
            "demo-channel-1-1;messageid=t1".to_owned(),
            LocalPreview::Draft("a reply".to_owned()),
        )]);
        let rows = draft_rows(&previews, &sidebar);
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].conversation_id, "demo-channel-1-1");
        assert_eq!(rows[0].message_id.as_deref(), Some("t1"));
    }

    #[test]
    fn drafts_skip_unsent_and_unknown_conversations() {
        let previews = HashMap::from([
            ("19:gone".to_owned(), LocalPreview::Draft("lost".to_owned())),
            ("19:chat".to_owned(), LocalPreview::NotSent),
        ]);
        assert!(draft_rows(&previews, &Sidebar::default()).is_empty());
    }

    #[test]
    fn saved_rows_distinguish_one_on_one_and_group_chats() {
        let me = Person {
            user_id: "me".to_owned(),
            display_name: "Me".to_owned(),
        };
        let sidebar = Sidebar {
            chats: vec![
                ChatRecord {
                    id: "19:one-on-one".to_owned(),
                    kind: "oneOnOne".to_owned(),
                    title: "Ada Example".to_owned(),
                    members: vec![
                        MemberRecord {
                            user_id: Some("me".to_owned()),
                            display_name: "Me".to_owned(),
                        },
                        MemberRecord {
                            user_id: Some("ada".to_owned()),
                            display_name: "Ada Example".to_owned(),
                        },
                    ],
                    ..ChatRecord::default()
                },
                ChatRecord {
                    id: "19:group".to_owned(),
                    kind: "group".to_owned(),
                    title: String::new(),
                    members: vec![
                        MemberRecord {
                            user_id: Some("me".to_owned()),
                            display_name: "Me".to_owned(),
                        },
                        MemberRecord {
                            user_id: Some("ada".to_owned()),
                            display_name: "Ada Example".to_owned(),
                        },
                        MemberRecord {
                            user_id: Some("bob".to_owned()),
                            display_name: "Bob Builder".to_owned(),
                        },
                    ],
                    ..ChatRecord::default()
                },
            ],
            ..Sidebar::default()
        };
        let saved = vec![
            SavedMessage {
                conversation_id: "19:one-on-one".to_owned(),
                message_id: "m1".to_owned(),
                root_id: "m1".to_owned(),
                author_id: Some("ada".to_owned()),
                author_name: Some("Ada Example".to_owned()),
                preview: "Hey".to_owned(),
                saved_at: Utc.with_ymd_and_hms(2026, 10, 5, 9, 0, 0).unwrap(),
                topic: None,
            },
            SavedMessage {
                conversation_id: "19:group".to_owned(),
                message_id: "m2".to_owned(),
                root_id: "m2".to_owned(),
                author_id: Some("bob".to_owned()),
                author_name: Some("Bob Builder".to_owned()),
                preview: "See you".to_owned(),
                saved_at: Utc.with_ymd_and_hms(2026, 10, 5, 10, 0, 0).unwrap(),
                topic: None,
            },
        ];
        let offset = FixedOffset::east_opt(0).unwrap().into();
        let today = NaiveDate::from_ymd_opt(2026, 11, 8).unwrap();
        let rows = saved_rows(&saved, &sidebar, Some(&me), today, offset);
        assert_eq!(rows.len(), 2);

        assert!(!rows[0].is_group);
        assert_eq!(rows[0].place, "Ada Example");
        assert_eq!(rows[0].presence_user.as_deref(), Some("ada"));
        assert!(matches!(rows[0].avatar, Some(AvatarSpec::Single(_))));

        assert!(rows[1].is_group);
        assert_eq!(rows[1].author, "Bob Builder");
        assert_eq!(rows[1].presence_user, None);
        assert!(matches!(rows[1].avatar, Some(AvatarSpec::Pair(_, _))));
    }
}
