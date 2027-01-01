use crate::i18n::{tr, tr_with};
use std::cell::RefCell;
use std::collections::{HashMap, HashSet, VecDeque};
use std::ops::Range;
use std::rc::Rc;

use app_ui_kit::list_cursor::{ListCursor, ListKey, RowSpot, TabStop as _, part_in_view};
use app_ui_kit::render::elements::emoji_text;
use app_ui_kit::spoken::{SpokenControl as _, joined, read_heading, read_text};
use chrono::{DateTime, Local, NaiveDate, TimeZone, Utc};
use gpui_kit::assets::IconName;
use gpui_kit::component::menu::ContextMenuExt as _;
use gpui_kit::component::scroll::ScrollableElement as _;
use gpui_kit::component::{h_flex, tooltip::Tooltip, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use store::Sidebar;

use super::activity_menu::activity_menu;
use super::avatar::person_avatar;
use super::image_memory::bounded;
use super::scroll_edge::with_top_edge;
use super::sidebar::SIDEBAR_SCROLL_DIVIDER;
use super::widgets::{Corner, corner_badge, dot, icon, symbol};
use crate::activity::{Entry, Filter, Kind, event_line};
use crate::activity_center::ActivityCenter;
use crate::agent_api::{
    self,
    pending::{PendingKind, PendingProposal, conversation_label as proposal_conversation_label},
};
use crate::app_state::{AppEvent, AppState, chat_title};
use crate::chat_filter::{fewer_filters, more_filters};
use crate::data::{Directory, ImageEntry, is_one_on_one};
use crate::emoticons::picture;
use crate::format;
use crate::notice::truncated;
use crate::people::resolve_names;
use crate::rows::{custom_emoji_image, reaction_text};
use crate::theme::{self, ElevatedSurface as _};
use crate::views::app_hooks::LiveChatListWidth;

const AVATAR_SIZE: f32 = 32.;
const KIND_MARKER_SIZE: f32 = 16.;
const BUTTON_SIZE: f32 = 32.;
const MARK_READ_SIZE: f32 = 20.;
const ROW_HEIGHT: f32 = 58.;
const EVENT_LINE_HEIGHT: f32 = 16.;
const HEADLINE_LINE_HEIGHT: f32 = 18.;
const ROW_CHROME_WIDTH: f32 = 12. + 20. + AVATAR_SIZE + 2. * 12. + 56.;
const RECAP_TILE_RADIUS: f32 = 6.;
const RECAP_GLYPH_SIZE: f32 = 20.;
const POLICY_ICON: IconName = IconName::TriangleAlert;
const HEADER_HEIGHT: f32 = 30.;
const EMPTY_HEIGHT: f32 = 84.;
const LIST_PADDING: f32 = 12.;
const VIEWPORT_MARGIN: f32 = 300.;
const SPOKEN_DETAIL_LIMIT: usize = 120;
const FILTER_KEY: &str = "activity_filter";
pub const ACTIVITY_PROPOSALS_TAG: &str = "shell/islands/sidebar/activity-proposals";
pub const ACTIVITY_CURSOR_TAG: &str = "shell/islands/sidebar/activity-cursor";
const ENTRY_ROW: &str = "activity-row-";
const PROPOSAL_ROW: &str = "activity-proposal-";

pub enum ActivityPanelEvent {
    OpenSettings,
    Open {
        conversation_id: String,
        message_id: String,
        link: Option<String>,
    },
    /// A calendar item: Teams opens the event in its own calendar, not the link.
    OpenEvent {
        start: chrono::DateTime<chrono::Utc>,
        subjects: Vec<String>,
    },
}

pub struct ActivityPanel {
    app: Entity<AppState>,
    activity: Entity<ActivityCenter>,
    filter: Filter,
    more_filters_open: bool,
    scroll: ScrollHandle,
    cursor: ListCursor,
    /// Where the rows of the last frame lie.
    spots: Vec<(SharedString, RowSpot)>,
    resolved_names: HashMap<String, String>,
    looked_up: HashSet<String>,
    waiting_images: HashSet<String>,
    /// The person just did something that can leave the list empty.
    say_empty: bool,
    _observations: [Subscription; 3],
}

impl EventEmitter<ActivityPanelEvent> for ActivityPanel {}

fn activity_event(event: &AppEvent) -> bool {
    matches!(
        event,
        AppEvent::Activity
            | AppEvent::Sidebar
            | AppEvent::Directory
            | AppEvent::Messages(_)
            | AppEvent::Saved
            | AppEvent::Selection
            | AppEvent::Refresh
    )
}

impl ActivityPanel {
    pub fn activity(&self) -> Entity<ActivityCenter> {
        self.activity.clone()
    }

    pub fn new(
        app: Entity<AppState>,
        activity: Entity<ActivityCenter>,
        cx: &mut Context<Self>,
    ) -> Self {
        let observations = [
            cx.subscribe(&app, |this, _, event: &AppEvent, cx| {
                let retry = match event {
                    AppEvent::Images(keys) => {
                        keys.iter().any(|key| this.waiting_images.contains(key))
                    }
                    // Cached activity can be visible before the account connects.
                    AppEvent::Status => !this.waiting_images.is_empty(),
                    _ => false,
                };
                if matches!(event, AppEvent::Sidebar | AppEvent::Directory) {
                    this.look_up_missing_names_again();
                }
                if activity_event(event) || retry {
                    cx.notify();
                }
            }),
            cx.observe(&activity, |_, _, cx| cx.notify()),
            // The rows wrap to the width the list has while its edge is dragged.
            cx.observe_global::<LiveChatListWidth>(|_, cx| cx.notify()),
        ];
        let filter = app
            .read(cx)
            .store
            .meta(FILTER_KEY)
            .ok()
            .flatten()
            .and_then(|key| Filter::from_key(&key))
            .unwrap_or_default();
        ActivityPanel {
            app,
            activity,
            filter,
            more_filters_open: false,
            scroll: ScrollHandle::new(),
            cursor: ListCursor::new(ACTIVITY_CURSOR_TAG, cx),
            spots: Vec::new(),
            resolved_names: HashMap::new(),
            looked_up: HashSet::new(),
            waiting_images: HashSet::new(),
            say_empty: false,
            _observations: observations,
        }
    }

    fn look_up_missing_names_again(&mut self) {
        let resolved = &self.resolved_names;
        self.looked_up
            .retain(|user_id| resolved.contains_key(user_id));
    }

    fn open(&mut self, id: &str, cx: &mut Context<Self>) {
        let Some(entry) = self.activity.read(cx).feed().get(id) else {
            return;
        };
        if is_join_request(entry) {
            let team = entry.conversation_id.clone();
            let opened = self
                .app
                .update(cx, |state, cx| state.open_join_requests(&team, cx));
            if opened {
                self.activity
                    .update(cx, |activity, cx| activity.mark_read(id, cx));
                return;
            }
        }
        let Some(entry) = self.activity.read(cx).feed().get(id) else {
            return;
        };
        let stored_reply = entry.reply_id.clone().filter(|reply_id| {
            self.app
                .read(cx)
                .store
                .messages_by_id(&entry.conversation_id, std::slice::from_ref(reply_id))
                .is_ok_and(|found| !found.is_empty())
        });
        let calendar_item = entry
            .calendar_event()
            .filter(|_| self.app.read(cx).calendar_available());
        let event = match calendar_item {
            Some((start, subjects)) => ActivityPanelEvent::OpenEvent { start, subjects },
            None => ActivityPanelEvent::Open {
                conversation_id: entry.conversation_id.clone(),
                message_id: stored_reply.unwrap_or_else(|| entry.message_id.clone()),
                link: entry.link.clone(),
            },
        };
        self.activity
            .update(cx, |activity, cx| activity.mark_read(id, cx));
        cx.emit(event);
    }

    fn on_key(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let Some(key) = self.cursor.key(event, &self.spots, window) else {
            return;
        };
        cx.stop_propagation();
        cx.notify();
        if let ListKey::Press(row) = key {
            self.open_row(&row, cx);
        }
    }

    fn open_row(&mut self, row: &str, cx: &mut Context<Self>) {
        if let Some(id) = row.strip_prefix(ENTRY_ROW) {
            return self.open(id, cx);
        }
        let account = agent_api::account_store(self.app.read(cx), cx);
        let mut proposals = agent_api::pending_proposals(&account, cx).into_iter();
        if let Some(pending) = proposals.find(|pending| proposal_row_id(pending) == row) {
            self.open_proposal(&pending, cx);
        }
    }

    fn filter_pill(&self, filter: Filter, cx: &mut Context<Self>) -> impl IntoElement {
        let selected = filter == self.filter;
        div()
            .id(ElementId::Name(
                format!("activity-filter-{}", filter.label()).into(),
            ))
            .h(px(24.))
            .px(px(10.))
            .tab_stop_with_ring()
            .flex()
            .flex_none()
            .items_center()
            .rounded_full()
            .contrast_outline()
            .cursor_pointer()
            .text_size(theme::text_small())
            .when(selected, |pill| {
                pill.bg(theme::accent())
                    .text_color(theme::on_accent())
                    .ring_on_accent()
            })
            .when(!selected, |pill| {
                pill.bg(theme::surface_raised())
                    .text_color(theme::text_soft())
                    .hover(|pill| pill.bg(theme::border_strong()))
            })
            .child(filter.label())
            .button_named(filter.label())
            .aria_toggled(Toggled::from(selected))
            .on_press(cx.listener(move |this, _, _, cx| {
                this.filter = filter;
                this.cursor.reset();
                this.say_empty = true;
                let _ = this.app.read(cx).store.set_meta(FILTER_KEY, filter.key());
                cx.notify();
            }))
    }

    fn more_filters_button(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let open = self.more_filters_open;
        let label = if open {
            fewer_filters()
        } else {
            more_filters()
        };
        div()
            .id("activity-filter-more")
            .size(px(24.))
            .tab_stop_with_ring()
            .flex()
            .flex_none()
            .items_center()
            .justify_center()
            .rounded_full()
            .cursor_pointer()
            .bg(theme::surface_raised())
            .hover(|pill| pill.bg(theme::border_strong()))
            .icon_button_named(label)
            .child(icon(
                if open {
                    IconName::ChevronUp
                } else {
                    IconName::ChevronDown
                },
                14.,
                theme::text_soft(),
            ))
            .on_press(cx.listener(|this, _, _, cx| {
                this.more_filters_open = !this.more_filters_open;
                cx.notify();
            }))
    }

    fn header(&self, cx: &mut Context<Self>) -> Div {
        let overflow_active = Filter::OVERFLOW.contains(&self.filter);
        let mut pills: Vec<AnyElement> = Filter::PRIMARY
            .into_iter()
            .map(|filter| self.filter_pill(filter, cx).into_any_element())
            .collect();
        if self.more_filters_open || overflow_active {
            pills.extend(
                Filter::OVERFLOW
                    .into_iter()
                    .map(|filter| self.filter_pill(filter, cx).into_any_element()),
            );
        }
        if !overflow_active {
            pills.push(self.more_filters_button(cx).into_any_element());
        }
        v_flex()
            .flex_none()
            .child(
                h_flex()
                    .h(px(52.))
                    .pl(px(16.))
                    .pr(px(12.))
                    .gap(px(4.))
                    .items_center()
                    .child(
                        read_heading("activity-title", tr("rail.activity"))
                            .flex_1()
                            .text_size(theme::text_heading())
                            .font_weight(FontWeight::BOLD)
                            .text_color(theme::text()),
                    )
                    .child(
                        div()
                            .id("activity-mark-all-read")
                            .px(px(6.))
                            .h(px(BUTTON_SIZE))
                            .tab_stop_with_ring()
                            .flex()
                            .items_center()
                            .rounded(px(8.))
                            .cursor_pointer()
                            .text_size(theme::text_small())
                            .text_color(theme::accent_text())
                            .hover(|button| button.bg(theme::surface_raised()))
                            .child(tr("sidebar.mark_all_read"))
                            .button_named(tr("sidebar.mark_all_read"))
                            .on_press(cx.listener(|this, _, _, cx| {
                                this.say_empty = true;
                                this.activity
                                    .update(cx, |activity, cx| activity.mark_all_read(cx));
                                cx.notify();
                            })),
                    )
                    .child(
                        div()
                            .id("activity-settings")
                            .size(px(BUTTON_SIZE))
                            .tab_stop_with_ring()
                            .flex()
                            .flex_none()
                            .items_center()
                            .justify_center()
                            .rounded(px(8.))
                            .cursor_pointer()
                            .hover(|button| button.bg(theme::surface_raised()))
                            .child(icon(IconName::Settings, 16., theme::text_muted()))
                            .button_named(tr("activity.notification_settings"))
                            .on_press(cx.listener(|_, _, _, cx| {
                                cx.emit(ActivityPanelEvent::OpenSettings);
                            })),
                    ),
            )
            .child(
                h_flex()
                    .px(px(16.))
                    .pb(px(12.))
                    .flex_wrap()
                    .gap(px(6.))
                    .children(pills),
            )
    }

    fn mark_read(&mut self, id: &str, cx: &mut Context<Self>) {
        self.say_empty = true;
        self.activity
            .update(cx, |activity, cx| activity.mark_read(id, cx));
    }

    fn row(
        &self,
        entry: &Entry,
        text: &RowText,
        picture: Option<RowPicture>,
        list: &RowList,
    ) -> AnyElement {
        let (menu_app, menu_activity) = (self.app.clone(), self.activity.clone());
        let menu_entry = entry.clone();
        let words = entry_words(entry, text, list);
        // The menu is also around a row without a picture: it is part of the id of what is in it.
        row_frame(words, text.height(), picture, list)
            .context_menu(move |popup, window, cx| {
                activity_menu(popup, &menu_app, &menu_activity, &menu_entry, window, cx)
            })
            .into_any_element()
    }

    fn picture(
        &self,
        entry: &Entry,
        text: &RowText,
        images: &mut ReactionImages<'_>,
    ) -> RowPicture {
        let actor = entry.latest_actor();
        let avatar = if is_recap(entry) {
            recap_tile().into_any_element()
        } else if is_policy_notice(entry) {
            policy_avatar().into_any_element()
        } else {
            person_avatar(
                images.directory,
                actor.and_then(|actor| actor.user_id.as_deref()),
                actor.map_or("", |actor| actor.display_name(&self.resolved_names)),
                AVATAR_SIZE,
            )
            .into_any_element()
        };
        let group = SharedString::from(format!("activity-row-group-{}", entry.id));
        let (marker, detail) = match (entry.kind, entry.glyphs.first()) {
            (Kind::Reaction, Some(glyph)) => images.render(glyph, detail(entry), group.clone()),
            _ => (
                kind_marker(entry, group.clone()),
                detail_text(detail(entry)),
            ),
        };
        RowPicture {
            avatar,
            marker,
            group,
            headline_wraps: text.headline_wraps,
            alarming: is_alarming(entry),
            detail,
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn proposal_row(
        &self,
        pending: &PendingProposal,
        account: std::sync::Arc<store::Store>,
        sidebar: &Sidebar,
        images: &mut ReactionImages<'_>,
        list: &RowList,
    ) -> AnyElement {
        let group = SharedString::from(format!("activity-proposal-group-{}", pending.id));
        let label = proposal_conversation_label(sidebar, &pending.conversation_id);
        let proposal_id = pending.id.clone();
        let opened = pending.clone();
        let (reader, panel) = (list.panel.clone(), list.panel.clone());
        let (marker, detail) = match &pending.kind {
            PendingKind::Reaction { glyph, .. } => {
                images.render(glyph, pending.detail(), group.clone())
            }
            PendingKind::Reply { .. } | PendingKind::Change { .. } => {
                let marker_icon = match &pending.kind {
                    PendingKind::Change {
                        action: mcp::MessageAction::Delete,
                        ..
                    } => IconName::Trash,
                    PendingKind::Change { .. } => IconName::Pencil,
                    _ => IconName::MessageCircle,
                };
                (
                    marker_frame(group.clone()).child(icon(marker_icon, 10., theme::text_muted())),
                    detail_text(pending.detail()),
                )
            }
        };
        let words = RowWords {
            element_id: proposal_row_id(pending),
            headline: pending.headline(label.as_deref()),
            detail: pending.detail(),
            lines: Vec::new(),
            unread: !pending.seen,
            time: format::list_time_label(pending.created_at, list.today, list.offset),
            mark_read: Rc::new(move |cx| {
                reader.update(cx, |this, cx| {
                    this.say_empty = true;
                    agent_api::mark_proposal_seen(&account, &proposal_id, cx);
                    cx.notify();
                });
            }),
            open: Rc::new(move |cx| panel.update(cx, |this, cx| this.open_proposal(&opened, cx))),
        };
        let picture = RowPicture {
            avatar: agent_avatar().into_any_element(),
            marker,
            group,
            headline_wraps: false,
            alarming: false,
            detail,
        };
        row_frame(words, ROW_HEIGHT, Some(picture), list).into_any_element()
    }

    fn open_proposal(&mut self, pending: &PendingProposal, cx: &mut Context<Self>) {
        let account = agent_api::account_store(self.app.read(cx), cx);
        agent_api::mark_proposal_seen(&account, &pending.id, cx);
        if agent_api::open_in_home_org(
            &self.app,
            &pending.conversation_id,
            pending.jump_message_id(),
            cx,
        ) {
            return;
        }
        cx.emit(ActivityPanelEvent::Open {
            conversation_id: pending.conversation_id.clone(),
            message_id: pending.jump_message_id().to_owned(),
            link: None,
        });
    }
}

fn entry_row_id(entry: &Entry) -> String {
    format!("{ENTRY_ROW}{}", entry.id)
}

fn proposal_row_id(pending: &PendingProposal) -> String {
    format!("{PROPOSAL_ROW}{}", pending.id)
}

/// What every row of a frame needs.
struct RowList {
    panel: Entity<ActivityPanel>,
    today: NaiveDate,
    offset: app_base::format::Zone,
    /// The row that the keys work on.
    with_keys: Option<SharedString>,
}

/// What a row says and does.
struct RowWords {
    element_id: String,
    headline: String,
    detail: String,
    lines: Vec<String>,
    unread: bool,
    time: String,
    mark_read: RowAction,
    open: RowAction,
}

/// What only a row on the screen needs.
struct RowPicture {
    group: SharedString,
    avatar: AnyElement,
    marker: Div,
    headline_wraps: bool,
    alarming: bool,
    detail: Div,
}

type RowAction = Rc<dyn Fn(&mut App)>;

impl RowWords {
    fn spoken(&self) -> String {
        let unread = self.unread.then(|| tr("sidebar.row_unread"));
        joined([
            self.headline.clone(),
            unread.unwrap_or_default(),
            truncated(&self.detail, SPOKEN_DETAIL_LIMIT),
            joined(self.lines.clone()),
            self.time.clone(),
        ])
    }
}

fn entry_words(entry: &Entry, text: &RowText, list: &RowList) -> RowWords {
    let (read_id, open_id) = (entry.id.clone(), entry.id.clone());
    let (reader, panel) = (list.panel.clone(), list.panel.clone());
    RowWords {
        element_id: entry_row_id(entry),
        headline: text.headline.clone(),
        detail: detail(entry),
        lines: text.lines.clone(),
        unread: !entry.read,
        time: format::list_time_label(entry.updated_at, list.today, list.offset),
        mark_read: Rc::new(move |cx| reader.update(cx, |this, cx| this.mark_read(&read_id, cx))),
        open: Rc::new(move |cx| panel.update(cx, |this, cx| this.open(&open_id, cx))),
    }
}

/// The button that is drawn needs the mouse over the row. This one stands beside the row: macOS
/// leaves out what is inside a button.
fn spoken_mark_read(words: &RowWords) -> Option<Stateful<Div>> {
    let mark_read = words.mark_read.clone();
    words.unread.then(|| {
        div()
            .id("spoken-mark-read")
            .absolute()
            .bottom_0()
            .right_0()
            .size(px(1.))
            .button_named(joined([tr("activity.mark_read"), words.headline.clone()]))
            .on_a11y_action(AccessibleAction::Click, move |_, _, cx| mark_read(cx))
    })
}

/// Without a picture the row is only there for a screen reader, which goes on past the rows on the
/// screen without scrolling.
fn row_frame(
    words: RowWords,
    height: f32,
    picture: Option<RowPicture>,
    list: &RowList,
) -> Stateful<Div> {
    let spoken_mark_read = spoken_mark_read(&words);
    let open = words.open.clone();
    let row = SharedString::from(words.element_id.clone());
    let has_keys = list.with_keys.as_ref() == Some(&row);
    let panel = list.panel.clone();
    let button = h_flex()
        .id(ElementId::Name(words.element_id.clone().into()))
        .button_named(words.spoken())
        .on_press(move |_, _, cx| open(cx))
        .when(has_keys, |button| button.aria_active_descendant())
        .h(px(height))
        .flex_none();
    v_flex()
        .id(ElementId::Name(
            format!("{}-frame", words.element_id).into(),
        ))
        .relative()
        .flex_none()
        .mx(px(6.))
        .capture_any_mouse_down(move |_, _, cx| {
            panel.update(cx, |panel, _| panel.cursor.go_to(row.clone()))
        })
        .child(match picture {
            Some(picture) => draw_row(button, words, picture),
            None => button,
        })
        .children(spoken_mark_read)
}

fn draw_row(button: Stateful<Div>, words: RowWords, picture: RowPicture) -> Stateful<Div> {
    let RowWords {
        element_id,
        headline,
        lines,
        unread,
        time,
        mark_read,
        ..
    } = words;
    let RowPicture {
        group,
        avatar,
        marker,
        headline_wraps,
        alarming,
        detail,
    } = picture;
    let selector = element_id.clone();
    button
        .debug_selector(move || selector)
        .group(group.clone())
        .px(px(10.))
        .py(px(8.))
        .gap(px(12.))
        .items_start()
        .rounded(px(8.))
        .cursor_pointer()
        .hover(|row| row.bg(theme::row_hover()))
        .child(
            div()
                .relative()
                .flex_none()
                .size(px(AVATAR_SIZE))
                .child(avatar)
                .child(marker),
        )
        .child(
            v_flex()
                .flex_1()
                .min_w_0()
                .gap(px(2.))
                .child(
                    div()
                        .when(headline_wraps, |headline| {
                            headline.line_clamp(2).text_ellipsis()
                        })
                        .when(!headline_wraps, |headline| headline.truncate())
                        .text_size(theme::text_label())
                        .line_height(px(HEADLINE_LINE_HEIGHT))
                        .font_weight(if unread {
                            FontWeight::SEMIBOLD
                        } else {
                            FontWeight::NORMAL
                        })
                        .text_color(if alarming {
                            theme::red_tint()
                        } else if unread {
                            theme::text()
                        } else {
                            theme::text_soft()
                        })
                        .child(headline),
                )
                .child(detail.text_size(theme::text_small()).text_color(if unread {
                    theme::text_soft()
                } else {
                    theme::text_muted()
                }))
                .children(lines.into_iter().map(|line| {
                    div()
                        .truncate()
                        .text_size(theme::text_small())
                        .text_color(theme::text_muted())
                        .child(line)
                })),
        )
        .child(
            v_flex()
                .flex_none()
                .items_end()
                .child(
                    div()
                        .text_size(theme::text_caption())
                        .text_color(theme::text_muted())
                        .child(time),
                )
                .child(status_slot(element_id, unread, group, mark_read)),
        )
}

fn agent_avatar() -> Div {
    icon_avatar(theme::accent(), IconName::Bot, theme::on_accent())
}

fn policy_avatar() -> Div {
    icon_avatar(theme::red_soft(), POLICY_ICON, theme::red_tint())
}

fn icon_avatar(background: Hsla, name: IconName, color: Hsla) -> Div {
    div()
        .size(px(AVATAR_SIZE))
        .flex()
        .items_center()
        .justify_center()
        .rounded_full()
        .bg(background)
        .child(icon(name, 16., color))
}

fn admits_proposal(filter: Filter, pending: &PendingProposal) -> bool {
    match filter {
        Filter::All => true,
        Filter::Mentions => false,
        Filter::Unread => !pending.seen,
        Filter::Replies | Filter::Reactions | Filter::MissedCalls => false,
    }
}

fn status_slot(element_id: String, unread: bool, group: SharedString, mark_read: RowAction) -> Div {
    let slot = div()
        .h(px(MARK_READ_SIZE))
        .flex()
        .flex_none()
        .items_center()
        .justify_end();
    if !unread {
        return slot;
    }
    // Toggle visibility, never display: gpui reads hover in prepaint and paint from different frames.
    slot.relative()
        .w(px(MARK_READ_SIZE))
        .child(
            div()
                .flex()
                .group_hover(group.clone(), |wrapper| wrapper.invisible())
                .mr(px(8.))
                .child(dot(8.)),
        )
        .child(
            div()
                .id(ElementId::Name(format!("{element_id}-mark-read").into()))
                .absolute()
                .top_0()
                .right_0()
                .invisible()
                .group_hover(group, |button| button.visible())
                .size(px(MARK_READ_SIZE))
                .flex()
                .items_center()
                .justify_center()
                .rounded(px(6.))
                .bg(theme::surface_raised())
                .cursor_pointer()
                .child(icon(IconName::Check, 12., theme::text()))
                .tooltip(|window, cx| Tooltip::new(tr("activity.mark_read")).build(window, cx))
                .on_click(move |_, _, cx| {
                    cx.stop_propagation();
                    mark_read(cx);
                }),
        )
}

fn marker_frame(row_group: SharedString) -> Div {
    corner_badge(Corner::BottomRight, 4.)
        .size(px(KIND_MARKER_SIZE))
        .flex()
        .items_center()
        .justify_center()
        .rounded_full()
        .border_2()
        .border_color(theme::surface())
        .group_hover(row_group, |marker| marker.border_color(theme::row_hover()))
        .bg(theme::surface_raised())
        .text_size(px(10.))
}

fn detail_text(text: String) -> Div {
    div().truncate().child(emoji_text(text))
}

struct ReactionImages<'a> {
    directory: &'a Directory,
    missing: HashMap<String, teams_core::ImageRef>,
}

impl<'a> ReactionImages<'a> {
    fn lookup(&mut self, image: teams_core::ImageRef) -> Option<&'a ImageEntry> {
        if let Some(entry) = self.directory.image(&image.url) {
            return Some(entry);
        }
        self.missing.entry(image.url.clone()).or_insert(image);
        None
    }

    fn render(&mut self, glyph: &str, text: String, group: SharedString) -> (Div, Div) {
        let marker = marker_frame(group).overflow_hidden();
        let Some(image) = custom_emoji_image(glyph) else {
            return (
                marker
                    .font_family(theme::EMOJI_FONT_FAMILY)
                    .child(picture(glyph, KIND_MARKER_SIZE - 2.)),
                detail_text(text),
            );
        };
        let heart = || icon(IconName::Heart, 10., theme::text_muted()).into_any_element();
        let Some(entry) = self.lookup(image) else {
            return (marker.child(heart()), detail_text(text));
        };
        let source = bounded(entry.path.clone());
        let label = reaction_text(glyph);
        // Replace only the leading reaction, never a matching shortcode in the message.
        let line = match text.strip_prefix(&label) {
            Some(rest) => h_flex()
                .min_w_0()
                .overflow_hidden()
                .items_center()
                .child(
                    img(source.clone())
                        .id(ElementId::Name(
                            format!("activity-reaction-preview-{}", glyph).into(),
                        ))
                        .h(px(14.))
                        .min_w(px(14.))
                        .max_w(px(96.))
                        .object_fit(ObjectFit::Contain)
                        .with_fallback(move || {
                            detail_text(label.clone())
                                .debug_selector(|| "activity-reaction-name".into())
                                .into_any_element()
                        })
                        .debug_selector(|| "activity-reaction-preview".into()),
                )
                .child(detail_text(rest.to_owned()).min_w_0().flex_1()),
            None => detail_text(text),
        };
        (
            marker.child(
                img(source)
                    .id(ElementId::Name(
                        format!("activity-reaction-badge-{}", glyph).into(),
                    ))
                    .size(px(KIND_MARKER_SIZE - 4.))
                    .object_fit(ObjectFit::Contain)
                    .with_fallback(heart)
                    .debug_selector(|| "activity-reaction-badge".into()),
            ),
            line,
        )
    }
}

fn kind_marker(entry: &Entry, row_group: SharedString) -> Div {
    marker_frame(row_group).child(kind_glyph(entry, 10.))
}

/// The sign for what an entry is about.
pub(super) fn kind_glyph(entry: &Entry, size: f32) -> AnyElement {
    let muted_icon = |name: IconName| icon(name, size, theme::text_muted()).into_any_element();
    let red_icon = |name: IconName| icon(name, size, theme::red()).into_any_element();
    match entry.kind {
        Kind::Mention => div()
            .text_size(px(size))
            .text_color(theme::accent_text())
            .font_weight(FontWeight::BOLD)
            .child("@")
            .into_any_element(),
        Kind::Reaction => muted_icon(IconName::Heart),
        Kind::MissedCall => red_icon(IconName::PhoneOff),
        Kind::Reply => muted_icon(IconName::Reply),
        Kind::Call => muted_icon(IconName::Phone),
        Kind::Posted => muted_icon(IconName::MessageSquare),
        Kind::Team => muted_icon(IconName::Users),
        Kind::App => muted_icon(IconName::AppWindow),
        Kind::Other => match entry.activity_type.as_str() {
            "priority" => red_icon(POLICY_ICON),
            "dueReminder" | "dueReminderInChat" => muted_icon(IconName::AlarmClock),
            "threadActivity" => muted_icon(IconName::MessageSquare),
            "joinInvite" => muted_icon(IconName::Users),
            _ => muted_icon(IconName::Bell),
        },
    }
}

struct SidebarIndex<'a> {
    chats: HashMap<&'a str, &'a store::ChatRecord>,
    channels: HashMap<&'a str, (&'a str, &'a str)>,
}

impl<'a> SidebarIndex<'a> {
    fn new(sidebar: &'a Sidebar) -> Self {
        let mut chats = HashMap::with_capacity(sidebar.chats.len());
        for chat in &sidebar.chats {
            chats.entry(chat.id.as_str()).or_insert(chat);
        }
        let mut channels = HashMap::new();
        for team in &sidebar.teams {
            for channel in &team.channels {
                channels
                    .entry(channel.id.as_str())
                    .or_insert((team.team.name.as_str(), channel.name.as_str()));
            }
        }
        Self { chats, channels }
    }

    fn channel_of(&self, conversation_id: &str) -> Option<(&'a str, &'a str)> {
        self.channels.get(conversation_id).copied()
    }

    fn conversation_label(&self, conversation_id: &str) -> Option<String> {
        if let Some(chat) = self.chats.get(conversation_id) {
            return match (is_one_on_one(chat), chat.title.trim().is_empty()) {
                (true, _) => None,
                (false, true) => Some(tr_with(
                    "activity.chat_with",
                    &[("names", &chat_title(chat))],
                )),
                (false, false) => Some(chat_title(chat)),
            };
        }
        self.channel_of(conversation_id)
            .map(|(team_name, channel_name)| format!("{team_name} > {channel_name}"))
    }
}

pub(super) fn headline(
    entry: &Entry,
    sidebar: &Sidebar,
    resolved_names: &HashMap<String, String>,
) -> String {
    headline_with_index(entry, &SidebarIndex::new(sidebar), resolved_names)
}

fn headline_with_index(
    entry: &Entry,
    sidebar: &SidebarIndex<'_>,
    resolved_names: &HashMap<String, String>,
) -> String {
    let actor = entry
        .latest_actor()
        .map(|actor| {
            let name = actor.display_name(resolved_names);
            if name == crate::reaction_model::UNKNOWN_REACTOR {
                tr("common.unknown")
            } else {
                name.to_owned()
            }
        })
        .unwrap_or_default();
    let names = if entry.count > 1 && matches!(entry.kind, Kind::Reaction | Kind::Reply) {
        format!("{actor} +{}", entry.count - 1)
    } else {
        actor.clone()
    };
    let channel = sidebar.channel_of(&entry.conversation_id);
    let verb = match (entry.kind, entry.subtype.as_str()) {
        (Kind::Mention, "everyone") => tr_with("activity.mentioned_everyone", &[("names", &names)]),
        (Kind::Mention, "channel") => match channel {
            Some((_, channel_name)) => tr_with(
                "activity.mentioned_name",
                &[("names", &names), ("target", channel_name)],
            ),
            None => tr_with("activity.mentioned_channel", &[("names", &names)]),
        },
        (Kind::Mention, "team") => match channel {
            Some((team_name, _)) => tr_with(
                "activity.mentioned_name",
                &[("names", &names), ("target", team_name)],
            ),
            None => tr_with("activity.mentioned_team", &[("names", &names)]),
        },
        (Kind::Mention, _) => tr_with("activity.mentioned_you", &[("names", &names)]),
        (Kind::Reply, _) => reply_headline(entry, &names),
        (Kind::Reaction, _) => tr_with("activity.reacted", &[("names", &names)]),
        (Kind::MissedCall, _) => tr_with("activity.missed_call_from", &[("actor", &actor)]),
        (Kind::Call, "voicemail") => tr_with("activity.voicemail_from", &[("actor", &actor)]),
        (Kind::Call, "missedMeetingNudge") => {
            tr_with("activity.asked_join_meeting", &[("actor", &actor)])
        }
        (Kind::Call, _) => actor,
        (Kind::Posted, "channelReplyMessage") => tr_with("activity.replied", &[("names", &names)]),
        (Kind::Posted, _) => tr_with("activity.posted_new_message", &[("names", &names)]),
        (Kind::Team, "promotedToTeamAdmin") => {
            return tr_with(
                "activity.made_owner",
                &[("actor", &actor), ("team", &team_label(entry, channel))],
            );
        }
        (Kind::Team, subtype) => {
            let key = match subtype {
                "pendingSelfJoinRequest" => "activity.asked_to_join",
                "pendingOnBehalfOfJoinRequest" | "pendingOnBehalfOfJoinRequestMultiple" => {
                    "activity.asked_to_add"
                }
                "addedToSharedChannel" => "activity.shared_channel_you",
                "promotedToSharedChannelOwner" => "activity.made_channel_owner",
                "teamShareTeamOwnerNotify" => "activity.shared_channel_team",
                "channelOwnerUnshareTeamOwnerNotify" | "hostOwnerUnshareTeamOwnerNotify" => {
                    "activity.unshared_channel_team"
                }
                "teamOwnerUnshareChannelOwnerNotify" | "hostOwnerUnshareChannelOwnerNotify" => {
                    "activity.unshared_channel"
                }
                "addedToTeam" | "" => "activity.added_you",
                _ => return actor,
            };
            return tr_with(
                key,
                &[("actor", &actor), ("team", &team_label(entry, channel))],
            );
        }
        (Kind::App, _) => match &entry.title {
            Some(title) => return title.clone(),
            None => entry.source_label.clone().unwrap_or(actor),
        },
        (Kind::Other, subtype) => {
            let key = match (entry.activity_type.as_str(), subtype) {
                ("dLP", "warning") => "activity.message_flagged",
                ("dLP", _) => "activity.message_blocked",
                ("priority", _) => "activity.sent_urgent",
                ("dueReminder" | "dueReminderInChat", _) => "activity.reminder_due",
                ("threadActivity", "messageMoveCompleted") => "activity.moved_to_channel",
                ("threadActivity", "convertChatCompleted") => "activity.converted_chat",
                ("joinInvite", _) => "activity.has_joined",
                _ => return actor,
            };
            return tr_with(key, &[("actor", &actor)]);
        }
    };
    verb
}

fn reply_headline(entry: &Entry, names: &str) -> String {
    match entry.activity_type.as_str() {
        "reply" => tr_with("activity.replied_to_post", &[("names", names)]),
        "replyInChat" => tr_with("activity.replied_to_message", &[("names", names)]),
        _ => tr_with("activity.replied", &[("names", names)]),
    }
}

fn is_policy_notice(entry: &Entry) -> bool {
    entry.activity_type == "dLP"
}

fn is_alarming(entry: &Entry) -> bool {
    is_policy_notice(entry) || (entry.activity_type == "priority" && !entry.read)
}

fn is_join_request(entry: &Entry) -> bool {
    matches!(
        entry.subtype.as_str(),
        "pendingSelfJoinRequest"
            | "pendingOnBehalfOfJoinRequest"
            | "pendingOnBehalfOfJoinRequestMultiple"
    )
}

fn team_label(entry: &Entry, channel: Option<(&str, &str)>) -> String {
    channel
        .map(|(team_name, _)| team_name.to_owned())
        .or_else(|| entry.source_label.clone())
        .unwrap_or_else(|| tr("activity.a_team"))
}

fn detail(entry: &Entry) -> String {
    match entry.kind {
        Kind::Reaction if !entry.glyphs.is_empty() => tr_with(
            "activity.reaction_to",
            &[
                (
                    "glyphs",
                    &entry
                        .glyphs
                        .iter()
                        .map(|glyph| reaction_text(glyph))
                        .collect::<Vec<_>>()
                        .join(" "),
                ),
                ("preview", &entry.preview),
            ],
        ),
        Kind::MissedCall if entry.count > 1 => tr_with(
            "activity.missed_calls",
            &[("count", &entry.count.to_string())],
        ),
        _ => entry.preview.clone(),
    }
}

fn group_header(label: impl Into<SharedString>) -> Stateful<Div> {
    let label = label.into();
    read_heading(SharedString::from(format!("activity-group-{label}")), label)
        .h(px(HEADER_HEIGHT - 4.))
        .mt(px(4.))
        .px(px(16.))
        .flex()
        .flex_none()
        .items_center()
        .text_size(theme::text_caption())
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(theme::text_muted())
}

struct RowText {
    headline: String,
    headline_wraps: bool,
    lines: Vec<String>,
}

impl RowText {
    fn new(
        entry: &Entry,
        sidebar: &SidebarIndex<'_>,
        headline: String,
        headline_wraps: bool,
    ) -> Self {
        let lines = entry
            .event_range
            .map(|(start, end)| event_line(start, end, &Local))
            .into_iter()
            .chain(location_line_with_index(entry, sidebar))
            .collect();
        Self {
            headline,
            headline_wraps,
            lines,
        }
    }

    fn height(&self) -> f32 {
        row_height(self.headline_wraps, self.lines.len())
    }
}

fn row_height(headline_wraps: bool, extra_lines: usize) -> f32 {
    let headline_extra = if headline_wraps {
        HEADLINE_LINE_HEIGHT
    } else {
        0.
    };
    ROW_HEIGHT + headline_extra + extra_lines as f32 * EVENT_LINE_HEIGHT
}

fn is_recap(entry: &Entry) -> bool {
    entry.kind == Kind::App && entry.subtype.starts_with("recapIsReady")
}

fn recap_tile() -> Div {
    div()
        .size(px(AVATAR_SIZE))
        .flex_none()
        .rounded(px(RECAP_TILE_RADIUS))
        .bg(theme::accent())
        .flex()
        .items_center()
        .justify_center()
        .child(symbol("recap", RECAP_GLYPH_SIZE, theme::white()))
}

const HEADLINE_WRAP_CACHE_LIMIT: usize = 4096;

#[derive(Default)]
struct HeadlineWrapCache {
    entries: HashMap<(u64, u32), bool>,
    order: VecDeque<(u64, u32)>,
}

impl HeadlineWrapCache {
    fn get(&self, key: &(u64, u32)) -> Option<bool> {
        self.entries.get(key).copied()
    }

    fn insert(&mut self, key: (u64, u32), wraps: bool, limit: usize) {
        if let Some(existing) = self.entries.get_mut(&key) {
            *existing = wraps;
            return;
        }
        while self.entries.len() >= limit {
            let Some(oldest) = self.order.pop_front() else {
                break;
            };
            self.entries.remove(&oldest);
        }
        self.entries.insert(key, wraps);
        self.order.push_back(key);
    }
}

fn headline_wraps(headline: &str, text_width: f32, window: &mut Window) -> bool {
    if text_width <= 0. {
        return false;
    }
    let hash = text_hash(headline);
    let key = (hash, text_width.to_bits());
    if let Some(cached) = HEADLINE_WRAPS.with(|cache| cache.borrow().get(&key)) {
        return cached;
    }
    let mut run = window.text_style().to_run(headline.len());
    run.font.weight = FontWeight::SEMIBOLD;
    let width = window
        .text_system()
        .shape_line_by_hash(hash, headline.len(), px(13.), &[run], None, || {
            headline.to_owned().into()
        })
        .width;
    let wraps = f32::from(width) > text_width;
    HEADLINE_WRAPS.with(|cache| {
        cache
            .borrow_mut()
            .insert(key, wraps, HEADLINE_WRAP_CACHE_LIMIT);
    });
    wraps
}

fn text_hash(text: &str) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    text.hash(&mut hasher);
    hasher.finish()
}

thread_local! {
    static HEADLINE_WRAPS: RefCell<HeadlineWrapCache> = RefCell::new(HeadlineWrapCache::default());
}

#[cfg(test)]
fn location_line(entry: &Entry, sidebar: &Sidebar) -> Option<String> {
    location_line_with_index(entry, &SidebarIndex::new(sidebar))
}

fn location_line_with_index(entry: &Entry, sidebar: &SidebarIndex<'_>) -> Option<String> {
    match entry.kind {
        Kind::Mention | Kind::Reply | Kind::Reaction | Kind::Posted => {
            sidebar.conversation_label(&entry.conversation_id)
        }
        _ => None,
    }
}

enum Slot<'a> {
    Proposals(Vec<PendingProposal>),
    Header(String),
    Row(&'a Entry, RowText),
    Empty,
}

impl Slot<'_> {
    fn height(&self) -> f32 {
        match self {
            Slot::Proposals(proposals) => HEADER_HEIGHT + proposals.len() as f32 * ROW_HEIGHT,
            Slot::Header(_) => HEADER_HEIGHT,
            Slot::Row(_, text) => text.height(),
            Slot::Empty => EMPTY_HEIGHT,
        }
    }
}

/// Where the rows lie in the list, by the ids of their elements.
fn row_spots(slots: &[Slot<'_>]) -> Vec<(SharedString, RowSpot)> {
    let mut spots = Vec::new();
    let mut top = 0.;
    for slot in slots {
        match slot {
            Slot::Proposals(proposals) => {
                let tops = (0..).map(|index| top + HEADER_HEIGHT + index as f32 * ROW_HEIGHT);
                spots.extend(proposals.iter().zip(tops).map(|(pending, top)| {
                    let height = ROW_HEIGHT;
                    (proposal_row_id(pending).into(), RowSpot { top, height })
                }));
            }
            Slot::Row(entry, text) => {
                let height = text.height();
                spots.push((entry_row_id(entry).into(), RowSpot { top, height }));
            }
            Slot::Header(_) | Slot::Empty => {}
        }
        top += slot.height();
    }
    spots
}

#[derive(Debug, PartialEq)]
struct VisibleSlots {
    range: Range<usize>,
    before: f32,
    after: f32,
}

fn visible_slots(heights: &[f32], from: f32, to: f32) -> VisibleSlots {
    let mut position = 0.;
    let mut first = heights.len();
    let mut last = heights.len();
    let mut before = 0.;
    for (index, height) in heights.iter().enumerate() {
        let end = position + height;
        if first == heights.len() && end >= from {
            first = index;
            before = position;
        }
        if position > to {
            last = index;
            break;
        }
        position = end;
    }
    if first == heights.len() {
        before = position;
    }
    let last = last.max(first);
    let after = heights[last..].iter().sum();
    VisibleSlots {
        range: first..last,
        before,
        after,
    }
}

/// `said` only after a press: a message read in the open chat also empties the list again.
fn empty_text(filter: Filter, said: bool) -> Stateful<Div> {
    read_text("activity-empty", filter.empty_label())
        .when(said, |text| text.aria_live_polite())
        .h(px(EMPTY_HEIGHT))
        .flex()
        .flex_none()
        .items_center()
        .justify_center()
        .text_size(theme::text_label())
        .text_color(theme::text_muted())
}

impl Render for ActivityPanel {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let now: DateTime<Local> = Local::now();
        let (today, offset) = (now.date_naive(), app_base::format::Zone::Local);
        let app = self.app.clone();
        let activity = self.activity.clone();
        let state = app.read(cx);
        let sections = activity
            .read(cx)
            .feed()
            .sections(self.filter, today, offset);
        let list_width = cx
            .try_global::<LiveChatListWidth>()
            .and_then(|live| live.0)
            .unwrap_or(state.chat_list_width)
            .shown(f32::from(window.viewport_size().width));
        let text_width = list_width - ROW_CHROME_WIDTH;
        let mut slots: Vec<Slot> = Vec::new();
        let account = agent_api::account_store(state, cx);
        let proposals: Vec<PendingProposal> = agent_api::pending_proposals(&account, cx)
            .into_iter()
            .filter(|pending| admits_proposal(self.filter, pending))
            .collect();
        if !proposals.is_empty() {
            slots.push(Slot::Proposals(proposals));
        }
        let sidebar_index = SidebarIndex::new(&state.sidebar);
        for section in &sections {
            slots.push(Slot::Header(section.bucket.label()));
            slots.extend(section.entries.iter().map(|entry| {
                let text = headline_with_index(entry, &sidebar_index, &self.resolved_names);
                let wraps = headline_wraps(&text, text_width, window);
                Slot::Row(entry, RowText::new(entry, &sidebar_index, text, wraps))
            }));
        }
        if slots.is_empty() {
            slots.push(Slot::Empty);
        }
        let heights: Vec<f32> = slots.iter().map(Slot::height).collect();
        self.spots = row_spots(&slots);
        self.cursor.follow(&self.spots, &self.scroll, window);
        let list_height = heights.iter().sum::<f32>() + LIST_PADDING;
        let shown = part_in_view(&self.scroll, list_height, window);
        let visible = visible_slots(
            &heights,
            shown.start - VIEWPORT_MARGIN,
            shown.end + VIEWPORT_MARGIN,
        );
        let spoken = window.is_a11y_active();
        let named = if spoken {
            0..slots.len()
        } else {
            visible.range.clone()
        };
        let unresolved: Vec<String> = slots[named]
            .iter()
            .filter_map(|slot| match slot {
                Slot::Row(entry, _) => Some(entry.unresolved_user_ids()),
                _ => None,
            })
            .flatten()
            .filter(|user_id| !self.looked_up.contains(*user_id))
            .cloned()
            .collect();
        if !unresolved.is_empty() {
            self.looked_up.extend(unresolved.iter().cloned());
            let newly_resolved = resolve_names(state, &unresolved);
            if !newly_resolved.is_empty() {
                self.resolved_names.extend(newly_resolved);
                for slot in &mut slots {
                    if let Slot::Row(entry, text) = slot {
                        text.headline =
                            headline_with_index(entry, &sidebar_index, &self.resolved_names);
                    }
                }
            }
        }
        let list = RowList {
            panel: cx.entity(),
            today,
            offset,
            with_keys: self.cursor.row_with_the_keys(window).cloned(),
        };
        let mut rows: Vec<AnyElement> = Vec::new();
        let mut images = ReactionImages {
            directory: &state.directory,
            missing: HashMap::new(),
        };
        if visible.before > 0. && !spoken {
            rows.push(div().h(px(visible.before)).flex_none().into_any_element());
        }
        let mut say_empty = false;
        for (index, slot) in slots.into_iter().enumerate() {
            let drawn = visible.range.contains(&index);
            if !drawn && !spoken {
                continue;
            }
            rows.push(match slot {
                Slot::Proposals(proposals) => v_flex()
                    .debug_selector(|| ACTIVITY_PROPOSALS_TAG.into())
                    .child(group_header(tr("activity.agent_proposals")))
                    .children(proposals.iter().map(|pending| {
                        self.proposal_row(
                            pending,
                            account.clone(),
                            &state.sidebar,
                            &mut images,
                            &list,
                        )
                    }))
                    .into_any_element(),
                Slot::Header(label) => group_header(label).into_any_element(),
                Slot::Row(entry, text) => {
                    let picture = drawn.then(|| self.picture(entry, &text, &mut images));
                    self.row(entry, &text, picture, &list)
                }
                Slot::Empty => {
                    say_empty = self.say_empty;
                    empty_text(self.filter, say_empty).into_any_element()
                }
            });
        }
        self.say_empty = say_empty;
        self.waiting_images = images.missing.keys().cloned().collect();
        if !images.missing.is_empty() {
            let requests = images.missing.into_values().collect();
            cx.defer(move |cx| app.update(cx, |state, cx| state.request_images(requests, cx)));
        }
        if visible.after > 0. && !spoken {
            rows.push(div().h(px(visible.after)).flex_none().into_any_element());
        }
        let rows = self
            .cursor
            .hold(
                v_flex().w_full().flex_none().children(rows),
                ("activity-rows", tr("rail.activity")),
                &self.spots,
                &self.scroll,
                window,
                cx,
            )
            .on_key_down(cx.listener(Self::on_key));
        let list = v_flex()
            .id("activity-list")
            .flex_1()
            .min_h_0()
            .pb(px(LIST_PADDING))
            .overflow_y_scrollbar()
            .track_scroll(&self.scroll)
            .child(rows);
        v_flex()
            .flex_1()
            .min_h_0()
            .child(self.header(cx))
            .child(with_top_edge(list, &self.scroll, SIDEBAR_SCROLL_DIVIDER))
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;
    use std::sync::Arc;

    use chrono::{Local, TimeZone, Utc};
    use gpui_kit::{AppContext as _, Modifiers, TestAppContext};
    use store::{ChatRecord, Sidebar, Store};

    use super::{
        ActivityPanel, ROW_HEIGHT, VIEWPORT_MARGIN, VisibleSlots, detail, headline, location_line,
        visible_slots,
    };
    use crate::activity::{Actor, Entry, Filter, Kind};
    use crate::activity_center::ActivityCenter;
    use crate::app_state::{AppEvent, AppState, Mode};

    fn entry(kind: Kind, count: u32) -> Entry {
        Entry {
            id: "1".into(),
            conversation_id: "chat".into(),
            kind,
            message_id: "m1".into(),
            actors: vec![Actor {
                user_id: Some("u1".into()),
                name: "Anna".into(),
            }],
            preview: "hello".into(),
            glyphs: vec!["A".into(), "B".into()],
            count,
            updated_at: Utc.with_ymd_and_hms(2026, 10, 8, 9, 0, 0).unwrap(),
            ..Entry::default()
        }
    }

    fn with(kind: Kind, activity_type: &str, subtype: &str, count: u32) -> Entry {
        Entry {
            activity_type: activity_type.into(),
            subtype: subtype.into(),
            ..entry(kind, count)
        }
    }

    #[test]
    fn only_rows_near_the_viewport_are_built() {
        let heights = vec![ROW_HEIGHT; 300];
        let viewport = 900.;
        let at_top = visible_slots(&heights, -VIEWPORT_MARGIN, viewport + VIEWPORT_MARGIN);
        assert_eq!(
            at_top,
            VisibleSlots {
                range: 0..21,
                before: 0.,
                after: 279. * ROW_HEIGHT,
            }
        );
        let scrolled = visible_slots(
            &heights,
            5000. - VIEWPORT_MARGIN,
            5000. + viewport + VIEWPORT_MARGIN,
        );
        assert_eq!(scrolled.range, 81..107);
        assert_eq!(scrolled.before, 81. * ROW_HEIGHT);
        assert_eq!(scrolled.after, 193. * ROW_HEIGHT);
        let past_the_end = visible_slots(&heights, 90_000., 91_000.);
        assert_eq!(past_the_end.range, 300..300);
        assert_eq!(past_the_end.before, 300. * ROW_HEIGHT);
        assert_eq!(past_the_end.after, 0.);
    }

    #[test]
    fn detail_follows_the_kind() {
        assert_eq!(detail(&entry(Kind::Mention, 1)), "hello");
        assert_eq!(detail(&entry(Kind::Reaction, 1)), "A B to: hello");
        assert_eq!(detail(&entry(Kind::MissedCall, 3)), "3 missed calls");
        assert_eq!(detail(&entry(Kind::Reply, 2)), "hello");
    }

    #[test]
    fn custom_reaction_fallback_keeps_the_name_and_message_without_the_object_id() {
        let mut reaction = entry(Kind::Reaction, 2);
        reaction.glyphs = vec!["party;0-demo-party".into(), "👍".into()];
        reaction.preview = "Try :party:".into();
        assert_eq!(detail(&reaction), ":party: 👍 to: Try :party:");
    }

    #[test]
    fn event_line_shows_the_meeting_time_in_local_time() {
        let start = chrono::DateTime::from_timestamp_millis(1793865600000).unwrap();
        let end = chrono::DateTime::from_timestamp_millis(1793869200000).unwrap();
        let berlin = chrono::FixedOffset::east_opt(3600).unwrap();
        assert_eq!(
            super::event_line(start, end, &berlin),
            "Nov 5, 09:00 - 10:00"
        );
        let next_day = chrono::DateTime::from_timestamp_millis(1793955600000).unwrap();
        assert_eq!(
            super::event_line(start, next_day, &berlin),
            "Nov 5, 09:00 - Nov 6, 10:00"
        );
    }

    #[test]
    fn headline_uses_the_teams_activity_texts() {
        let sidebar = Sidebar {
            chats: vec![ChatRecord {
                id: "chat".into(),
                kind: "oneOnOne".into(),
                ..Default::default()
            }],
            teams: Vec::new(),
        };
        let cases = [
            (
                with(Kind::Mention, "mentionInChat", "person", 1),
                "Anna mentioned you",
            ),
            (
                with(Kind::Mention, "mentionInChat", "everyone", 1),
                "Anna mentioned Everyone",
            ),
            (
                with(Kind::Reaction, "reactionInChat", "like", 1),
                "Anna reacted to your message",
            ),
            (
                with(Kind::Reaction, "reactionInChat", "like", 3),
                "Anna +2 reacted to your message",
            ),
            (
                with(Kind::Reply, "reply", "", 1),
                "Anna replied to your post",
            ),
            (with(Kind::Reply, "replyToReply", "", 1), "Anna replied"),
            (
                with(Kind::MissedCall, "call", "missedCall", 1),
                "Missed call from Anna",
            ),
            (
                with(Kind::Call, "call", "missedMeetingNudge", 1),
                "Anna asked you to join a meeting",
            ),
            (
                with(Kind::Posted, "follow", "channelNewMessage", 1),
                "Anna posted a new message",
            ),
            (
                with(Kind::Other, "dLP", "notifySender", 1),
                "Your message has been blocked",
            ),
            (
                with(Kind::Other, "dLP", "warning", 1),
                "Your message has been flagged",
            ),
            (
                with(Kind::Other, "priority", "oneOnOneChat", 1),
                "Anna sent an urgent message",
            ),
            (
                with(Kind::Other, "dueReminderInChat", "", 1),
                "Reminder due",
            ),
            (
                with(Kind::Other, "threadActivity", "convertChatCompleted", 1),
                "Anna converted your chat to a channel",
            ),
            (with(Kind::Other, "unknownType", "", 1), "Anna"),
        ];
        for (entry, expected) in cases {
            assert_eq!(headline(&entry, &sidebar, &HashMap::new()), expected);
        }
    }

    #[test]
    fn a_policy_notice_stays_red_and_an_urgent_message_only_until_it_is_read() {
        for (activity_type, read, alarming) in [
            ("dLP", false, true),
            ("dLP", true, true),
            ("priority", false, true),
            ("priority", true, false),
            ("reply", false, false),
        ] {
            let entry = Entry {
                read,
                ..with(Kind::Other, activity_type, "", 1)
            };
            assert_eq!(super::is_alarming(&entry), alarming, "{activity_type}");
        }
    }

    #[test]
    fn headline_names_channel_and_team_mentions() {
        let sidebar = Sidebar {
            chats: Vec::new(),
            teams: vec![store::SidebarTeam {
                access: Default::default(),
                rights: Default::default(),
                team: store::TeamRecord {
                    id: "team".into(),
                    name: "Platform".into(),
                },
                channels: vec![store::ChannelRecord {
                    id: "chat".into(),
                    team_id: "team".into(),
                    name: "Releases".into(),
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
        };
        assert_eq!(
            headline(
                &with(Kind::Mention, "mention", "channel", 1),
                &sidebar,
                &HashMap::new()
            ),
            "Anna mentioned Releases"
        );
        assert_eq!(
            location_line(&with(Kind::Mention, "mention", "channel", 1), &sidebar).as_deref(),
            Some("Platform > Releases")
        );
        assert_eq!(
            headline(
                &with(Kind::Mention, "mention", "team", 1),
                &sidebar,
                &HashMap::new()
            ),
            "Anna mentioned Platform"
        );
        assert_eq!(
            headline(
                &with(Kind::Team, "teamMembershipChange", "addedToTeam", 1),
                &sidebar,
                &HashMap::new()
            ),
            "Anna added you to Platform"
        );
        for (subtype, text) in [
            ("pendingSelfJoinRequest", "Anna requested to join Platform"),
            (
                "pendingOnBehalfOfJoinRequestMultiple",
                "Anna requested to add members to Platform",
            ),
            ("addedToSharedChannel", "Anna shared a channel with you"),
            (
                "promotedToSharedChannelOwner",
                "Anna made you an owner of a channel",
            ),
            (
                "teamShareTeamOwnerNotify",
                "Anna shared a channel with your team",
            ),
            (
                "channelOwnerUnshareTeamOwnerNotify",
                "Anna stopped sharing a channel with your team",
            ),
            (
                "teamOwnerUnshareChannelOwnerNotify",
                "Anna stopped sharing the channel with a team",
            ),
            ("somethingNew", "Anna"),
        ] {
            assert_eq!(
                headline(
                    &with(Kind::Team, "teamMembershipChange", subtype, 1),
                    &sidebar,
                    &HashMap::new()
                ),
                text
            );
        }
    }

    #[test]
    fn headline_resolves_an_unknown_actor() {
        let mut stale = with(Kind::Reaction, "reactionInChat", "like", 1);
        stale.actors[0].name = "Unknown".into();
        let sidebar = Sidebar::default();
        let resolved = HashMap::from([("u1".to_owned(), "Anna".to_owned())]);
        assert_eq!(
            headline(&stale, &sidebar, &resolved),
            "Anna reacted to your message"
        );
    }

    fn demo_app(cx: &mut TestAppContext) -> gpui_kit::Entity<AppState> {
        cx.update(gpui_kit::init);
        let store = Arc::new(Store::open_in_memory().unwrap());
        crate::demo::seed(&store);
        let mode = Mode {
            demo: true,
            read_only: false,
            demo_sync: None,
            ..Default::default()
        };
        cx.update(|cx| {
            cx.new(|_| {
                let mut state = AppState::new(store, mode);
                crate::demo::seed_directory(&mut state);
                state
            })
        })
    }

    #[gpui_kit::test]
    fn custom_reaction_appears_in_the_badge_and_preview_when_its_image_arrives(
        cx: &mut TestAppContext,
    ) {
        let app = demo_app(cx);
        let url = chatsvc::custom_emoji(crate::demo::CUSTOM_REACTIONS[1])
            .unwrap()
            .image_url();
        let image = app.update(cx, |state, _| state.directory.images.remove(&url).unwrap());
        let (panel, cx) = cx.add_window_view(|window, cx| {
            let activity = cx.new(|cx| ActivityCenter::new(app.clone(), window, cx));
            let mut panel = ActivityPanel::new(app.clone(), activity, cx);
            panel.filter = Filter::Reactions;
            panel
        });
        cx.update(|window, cx| window.draw(cx).clear(cx));
        assert!(cx.debug_bounds("activity-row-demo-activity-2").is_some());
        assert!(cx.debug_bounds("activity-reaction-preview").is_none());
        assert!(cx.update(|_, cx| panel.read(cx).waiting_images.contains(&url)));
        let notified = std::rc::Rc::new(std::cell::Cell::new(false));
        let _subscription = cx.update(|_, cx| {
            let notified = notified.clone();
            cx.observe(&panel, move |_, _| notified.set(true))
        });
        cx.update(|_, cx| app.update(cx, |_, cx| cx.emit(AppEvent::Images(vec!["other".into()]))));
        assert!(!notified.get());
        cx.update(|_, cx| {
            app.update(cx, |state, cx| {
                state.directory.images.insert(url.clone(), image);
                cx.emit(AppEvent::Images(vec![url]));
            })
        });
        assert!(notified.get());
        cx.update(|window, cx| window.draw(cx).clear(cx));
        assert!(cx.debug_bounds("activity-reaction-badge").is_some());
        assert!(cx.debug_bounds("activity-reaction-preview").is_some());
        assert!(cx.update(|_, cx| panel.read(cx).waiting_images.is_empty()));
    }

    #[gpui_kit::test]
    fn unreadable_cached_reaction_shows_its_name(cx: &mut TestAppContext) {
        let app = demo_app(cx);
        let url = chatsvc::custom_emoji(crate::demo::CUSTOM_REACTIONS[1])
            .unwrap()
            .image_url();
        let broken = tempfile::NamedTempFile::new().unwrap();
        app.update(cx, |state, _| {
            state.directory.set_image(&url, broken.path())
        });
        let (_, cx) = cx.add_window_view(|window, cx| {
            let activity = cx.new(|cx| ActivityCenter::new(app.clone(), window, cx));
            let mut panel = ActivityPanel::new(app, activity, cx);
            panel.filter = Filter::Reactions;
            panel
        });
        cx.update(|window, cx| window.draw(cx).clear(cx));
        cx.run_until_parked();
        cx.update(|window, cx| window.draw(cx).clear(cx));
        let name = cx.debug_bounds("activity-reaction-name").unwrap();
        assert!(name.size.width > gpui_kit::px(14.));
    }

    #[gpui_kit::test]
    fn row_sliding_under_a_resting_mouse_draws(cx: &mut TestAppContext) {
        let app = demo_app(cx);
        let (panel, cx) = cx.add_window_view(|window, cx| {
            let activity = cx.new(|cx| ActivityCenter::new(app.clone(), window, cx));
            let mut panel = ActivityPanel::new(app.clone(), activity, cx);
            panel.filter = Filter::Unread;
            panel
        });
        cx.update(|window, cx| window.draw(cx).clear(cx));
        let activity = cx.update(|_, cx| panel.read(cx).activity.clone());
        let first_unread = cx.update(|_, cx| {
            let now = Local::now();
            activity.read(cx).feed().sections(
                Filter::Unread,
                now.date_naive(),
                app_base::format::Zone::Local,
            )[0]
            .entries[0]
                .id
                .clone()
        });
        let selector: &'static str = format!("activity-row-{first_unread}").leak();
        let first_row = cx.debug_bounds(selector).unwrap();
        cx.simulate_mouse_move(first_row.center(), None, Modifiers::none());
        cx.update(|window, cx| window.draw(cx).clear(cx));
        cx.update(|_, cx| {
            activity.update(cx, |activity, cx| activity.mark_read(&first_unread, cx))
        });
        cx.update(|window, cx| window.draw(cx).clear(cx));
    }

    #[gpui_kit::test]
    fn an_empty_list_is_said_only_after_a_press(cx: &mut TestAppContext) {
        let app = demo_app(cx);
        let (panel, cx) = cx.add_window_view(|window, cx| {
            let activity = cx.new(|cx| ActivityCenter::new(app.clone(), window, cx));
            let mut panel = ActivityPanel::new(app.clone(), activity, cx);
            panel.filter = Filter::Unread;
            panel.say_empty = true;
            panel
        });
        cx.update(|window, cx| window.draw(cx).clear(cx));
        assert!(!cx.update(|_, cx| panel.read(cx).say_empty));
        let activity = cx.update(|_, cx| panel.read(cx).activity.clone());
        let unread: Vec<String> = cx.update(|_, cx| {
            let unread = activity.read(cx).feed().unread_entries();
            unread.map(|entry| entry.id.clone()).collect()
        });
        let (last, others) = unread.split_last().unwrap();
        cx.update(|_, cx| {
            activity.update(cx, |activity, cx| activity.mark_read_on_screen(others, cx))
        });
        cx.update(|window, cx| window.draw(cx).clear(cx));
        cx.update(|_, cx| panel.update(cx, |panel, cx| panel.mark_read(last, cx)));
        cx.update(|window, cx| window.draw(cx).clear(cx));
        assert!(cx.update(|_, cx| panel.read(cx).say_empty));
    }

    #[gpui_kit::test]
    fn a_missing_name_is_looked_up_again_when_people_change(cx: &mut TestAppContext) {
        let app = demo_app(cx);
        let (panel, cx) = cx.add_window_view(|window, cx| {
            let activity = cx.new(|cx| ActivityCenter::new(app.clone(), window, cx));
            let mut panel = ActivityPanel::new(app.clone(), activity, cx);
            panel.looked_up = ["ada", "bob"].map(str::to_owned).into();
            panel.resolved_names = [("ada".to_owned(), "Ada".to_owned())].into();
            panel
        });
        for (event, asks_again) in [
            (AppEvent::Activity, false),
            (AppEvent::Selection, false),
            (AppEvent::Sidebar, true),
        ] {
            app.update(cx, |_, cx| cx.emit(event));
            let looked_up = cx.update(|_, cx| panel.read(cx).looked_up.clone());
            assert!(looked_up.contains("ada"));
            assert_eq!(!looked_up.contains("bob"), asks_again);
        }
    }

    #[test]
    fn headline_wrap_cache_evicts_oldest_without_clearing_active_entries() {
        let mut cache = super::HeadlineWrapCache::default();
        cache.insert((1, 100), true, 3);
        cache.insert((2, 100), false, 3);
        cache.insert((3, 100), true, 3);
        // Inserting a 4th entry evicts only the oldest (1), keeping (2) and (3).
        cache.insert((4, 100), false, 3);
        assert_eq!(cache.get(&(1, 100)), None);
        assert_eq!(cache.get(&(2, 100)), Some(false));
        assert_eq!(cache.get(&(3, 100)), Some(true));
        assert_eq!(cache.get(&(4, 100)), Some(false));
        // Updating an existing key does not evict anything.
        cache.insert((2, 100), true, 3);
        assert_eq!(cache.get(&(2, 100)), Some(true));
        assert_eq!(cache.get(&(3, 100)), Some(true));
        assert_eq!(cache.get(&(4, 100)), Some(false));
    }
}
