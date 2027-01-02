use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::rc::Rc;

use chrono::{Local, Utc};
use gpui_kit::assets::IconName;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::checkbox::Checkbox;
use gpui_kit::component::dialog::DialogFooter;
use gpui_kit::component::menu::{ContextMenuExt as _, DropdownMenu as _, PopupMenu, PopupMenuItem};
use gpui_kit::component::scroll::ScrollableElement as _;
use gpui_kit::component::{
    Icon, Selectable as _, Sizable as _, WindowExt as _, h_flex, tooltip::Tooltip, v_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use store::{
    ChannelNotificationLevel, ChannelNotifications, ChannelRecord, MessageImportance, SidebarTeam,
    Store,
};
use teams_core::{ChatSection, FolderSort, team_avatar_key};

use super::activity_panel::ActivityPanel;
use super::avatar::{collect_missing_faces, spec_avatar, team_avatar, with_presence};
use super::channel_menu::channel_menu;
use super::chat_menu::{ChatMenuTarget, MenuContext, chat_menu};
use super::create_channel_dialog::open_create_channel_dialog;
use super::last_views::LastViews;
use super::leave_team_dialog::confirm_leave_team;
use super::profile_card::previews_profile;
use super::scroll_edge::{scroll_offset, with_top_edge};
use super::section_dialog::{SectionNameTarget, open_section_name_dialog};
use super::section_icon::section_icon_picture;
use super::shortcuts::{
    COLLAPSE_ALL_LABEL, MARK_ALL_READ_LABEL, keys_for_label, with_current_keys,
};
use super::team_dialogs::{confirm_end_team, open_edit_team_dialog};
use super::widgets::{
    Unread, count_badge, icon, menu_hint_row, menu_icon, page_header, page_header_with_note,
    symbol, unread_marker,
};
use crate::agents::AgentsPanel;
use crate::app_state::{AppEvent, AppState, QuickView, Selection};
use crate::channel_filter::ChannelFilter;
use crate::channel_menu::{MenuEntry, TeamMenuItem, TeamMenuState, team_menu_entries};
use crate::chat_actions::TITLE_LIMIT;
use crate::chat_filter::{ChatFilter, ChatFilterPill, filtered_sections, has_no_matches};
use crate::data::{AvatarState, Directory, FAVORITES_PLACEHOLDER_ID, is_pending_folder};
use crate::format;
use crate::i18n::{tr, tr_args, tr_shortcut};
use crate::local_previews::LocalPreview;
use crate::notice::truncated;
use crate::quick_view_display::QuickViewDisplay;
use crate::settings_section::SettingsSection;
use crate::sidebar_model::{
    AvatarSpec, ChannelOrderInput, ChatItem, MentionBadge, NameStyle, NameWeight, Preview, Section,
    SectionInput, SectionKind, Step, build_sections, channel_badge, channel_hoisted,
    channel_name_style, channel_shown, channel_shows_unread, chat_name_style, deleted_chat_preview,
    empty_folder_hint, older_chats_trigger_resets, step_id, step_id_from_removed, team_badge,
    team_channel_rows, team_hoisted, team_name_style, teams_badge, teams_have_unread,
    visible_channel_ids, visible_chat_ids, wants_older_chats,
};
use crate::theme::{self, ElevatedSurface as _};
use app_ui_kit::render::elements::{emoji_label, emoji_text};
use gpui_kit::component::input::InputState;
use teams_core::TeamChange;

pub(crate) mod channel_filter_bar;
mod chat_drop;
pub mod chat_filter_bar;
pub mod list_cursor;
pub(super) mod spoken;
pub mod sync_line;

use app_ui_kit::list_cursor::RowRing;
use app_ui_kit::spoken::{SpokenControl as _, counted, joined};
use list_cursor::{LIST_CURSOR_TAG, PINNED_GROUP, Place, Row, team_group};
use spoken::{
    CHANNEL_LEVEL, Fold, ROW_LEVEL, SECTION_LEVEL, SpokenRow as _, channel_label, chat_label,
    group_label, live_words,
};
use sync_line::SyncDisplay;

pub const SIDEBAR_SCROLL_DIVIDER: &str = "shell/islands/sidebar/divider-scroll";
const COLLAPSED_TEAMS_META_KEY: &str = "sidebar_collapsed_teams";
const ROW_HEIGHT: f32 = 54.;
const ROW_MORE_TOP: f32 = 6.;
const ROW_MORE_RIGHT: f32 = 6.;
const PROPOSAL_DOT_SIZE: f32 = 8.;
const PINNED_CHANNEL_HEIGHT: f32 = 48.;
const SECTION_HEIGHT: f32 = 30.;
const SECTION_GAP: f32 = 4.;
/// Teams draws it a little over half as tall as the avatars of the rows.
const SECTION_ICON_SIZE: f32 = 20.;
const QUICK_VIEWS_SECTION_ID: &str = "quick-views";
pub const TEAMS_SECTION_ID: &str = "teams-and-channels";
const QUICK_ROW_HEIGHT: f32 = 32.;
const QUICK_ICON_SIZE: f32 = 18.;
const QUICK_VIEWS: [(QuickView, &str); 4] = [
    (QuickView::Mentions, "alternate_email"),
    (QuickView::Drafts, "edit_note"),
    (QuickView::Saved, "bookmark"),
    (QuickView::Reminders, "alarm"),
];

fn quick_view_button_id(view: QuickView) -> SharedString {
    SharedString::from(format!("quick-view-{view:?}"))
}

fn quick_view_selector(view: QuickView) -> String {
    format!("quick-view/{view:?}")
}

const HINT_HEIGHT: f32 = 26.;
const SEE_MORE_HEIGHT: f32 = 28.;
const FALLBACK_VIEWPORT: f32 = 900.;
const VIEWPORT_MARGIN: f32 = 300.;
const AVATAR_SIZE: f32 = 36.;
const TEAM_ROW_HEIGHT: f32 = 36.;
const CHANNEL_ROW_HEIGHT: f32 = 32.;
const TEAM_ICON_SIZE: f32 = 20.;
const TEAM_ICON_RADIUS: f32 = 4.;
const CHANNEL_INDENT: f32 = 60.;
pub const TEAM_ROW_TAG: &str = "sidebar/team-row";
pub const CHANNEL_ROW_TAG: &str = "sidebar/channel-row";
pub const SEE_ALL_CHANNELS_TAG: &str = "sidebar/see-all-channels";
const PRIVATE_MEMBERSHIP: &str = "private";
const SHARED_MEMBERSHIP: &str = "shared";
const REVEAL_ROW_HEIGHT: f32 = 32.;
const NEW_CHAT_BUTTON_SIZE: f32 = 32.;
pub const NEW_ITEMS_TAG: &str = "chat-list-new-items";
const NEW_ITEMS_BUTTON_WIDTH: f32 = 24.;
const NOTIFICATION_ICON_SIZE: f32 = 13.;
const MENTION_ICON_SIZE: f32 = 15.;
const IMPORTANCE_MARKER_SIZE: f32 = 16.;

fn proposal_label(agent: &str) -> String {
    tr_args(
        "sidebar.proposal_from",
        &HashMap::from([("agent".to_owned(), agent.to_owned())]),
    )
}

fn chat_row_height(compact: bool) -> f32 {
    if compact { 32. } else { ROW_HEIGHT }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SidebarTab {
    Activity,
    Chats,
    Channels,
    Meet,
    Calendar,
    Calls,
    Agents,
}

impl SidebarTab {
    pub fn title(self) -> String {
        match self {
            SidebarTab::Activity => tr("rail.activity"),
            SidebarTab::Chats => tr("rail.chat"),
            SidebarTab::Channels => tr("rail.teams"),
            SidebarTab::Meet => tr("meet.title"),
            SidebarTab::Calendar => tr("rail.calendar"),
            SidebarTab::Calls => tr("rail.calls"),
            SidebarTab::Agents => tr("rail.agents"),
        }
    }

    /// The name a saved view uses for this tab.
    pub fn key(self) -> &'static str {
        match self {
            SidebarTab::Activity => "activity",
            SidebarTab::Chats => "chats",
            SidebarTab::Channels => "channels",
            SidebarTab::Meet => "meet",
            SidebarTab::Calendar => "calendar",
            SidebarTab::Calls => "calls",
            SidebarTab::Agents => "agents",
        }
    }

    pub fn from_key(key: &str) -> Option<Self> {
        [
            SidebarTab::Activity,
            SidebarTab::Chats,
            SidebarTab::Channels,
            SidebarTab::Meet,
            SidebarTab::Calendar,
            SidebarTab::Calls,
            SidebarTab::Agents,
        ]
        .into_iter()
        .find(|tab| tab.key() == key)
    }
}

pub fn chat_row_selector(chat_id: &str) -> String {
    format!("chat-row/{chat_id}")
}

pub fn channel_row_selector(channel_id: &str) -> String {
    format!("channel-row/{channel_id}")
}

/// Whether the event changes the picture of a section's org emoji: it came in, or it can be fetched
/// now that the engine is there.
fn updates_section_icons(event: &AppEvent, directory: &Directory) -> bool {
    let mut icons = directory
        .folders
        .iter()
        .filter_map(|folder| chatsvc::custom_emoji(folder.emoji.as_deref()?));
    match event {
        AppEvent::EngineReady => icons.next().is_some(),
        AppEvent::Images(urls) => icons.any(|emoji| urls.contains(&emoji.image_url())),
        _ => false,
    }
}

pub fn section_header_selector(section_id: &str) -> String {
    format!("section-header/{section_id}")
}

#[derive(Clone)]
struct DraggedChat {
    id: String,
    title: String,
    folder_id: Option<String>,
}

struct DragGhost {
    title: String,
}

impl Render for DragGhost {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div()
            .px(px(12.))
            .py(px(6.))
            .rounded(px(8.))
            .bg(theme::surface_raised())
            .border_1()
            .border_color(theme::accent())
            .text_size(theme::text_label())
            .text_color(theme::text())
            .child(self.title.clone())
    }
}

#[derive(Clone)]
struct SectionMenuTarget {
    id: String,
    name: String,
    emoji: Option<String>,
    user_created: bool,
    previous_id: Option<String>,
    next_id: Option<String>,
    movable: bool,
    sort: Option<FolderSort>,
    unread_only: Option<bool>,
    read_only: bool,
}

const SECTION_SORTS: [(&str, FolderSort); 2] = [
    ("sidebar.sort_custom", FolderSort::Custom),
    ("sidebar.sort_most_recent", FolderSort::MostRecent),
];

const SECTION_VIEWS: [(&str, bool); 2] = [
    ("sidebar.view_all", false),
    ("sidebar.view_unread_only", true),
];

fn section_menu_targets(
    sections: &[Section],
    directory: &Directory,
    read_only: bool,
) -> Vec<SectionMenuTarget> {
    let movable_ids: HashSet<&str> = directory
        .folders
        .iter()
        .map(|folder| folder.id.as_str())
        .filter(|folder_id| !is_pending_folder(folder_id))
        .collect();
    let movable = |section: &Section| movable_ids.contains(section.id.as_str());
    let sort = |section: &Section| {
        matches!(section.kind, SectionKind::Favorites | SectionKind::Folder)
            .then(|| {
                directory
                    .folders
                    .iter()
                    .find(|folder| folder.id == section.id)
                    .map(|folder| folder.sort)
            })
            .flatten()
            .filter(|_| movable(section) && section.id != FAVORITES_PLACEHOLDER_ID)
    };
    let unread_only = |section: &Section| {
        (section.kind != SectionKind::Muted
            && movable(section)
            && section.id != FAVORITES_PLACEHOLDER_ID)
            .then_some(section.unread_only)
    };
    sections
        .iter()
        .enumerate()
        .map(|(index, section)| SectionMenuTarget {
            id: section.id.clone(),
            name: section.name.clone(),
            emoji: section.emoji.clone(),
            user_created: section.kind == SectionKind::Folder && movable(section),
            previous_id: sections[..index]
                .iter()
                .rev()
                .find(|other| movable(other))
                .map(|other| other.id.clone()),
            next_id: sections[index + 1..]
                .iter()
                .find(|other| movable(other))
                .map(|other| other.id.clone()),
            movable: movable(section),
            sort: sort(section),
            unread_only: unread_only(section),
            read_only,
        })
        .collect()
}

fn drop_target(section: &Section) -> Option<Option<String>> {
    if is_pending_folder(&section.id) {
        return None;
    }
    Some(
        matches!(section.kind, SectionKind::Favorites | SectionKind::Folder)
            .then(|| section.id.clone()),
    )
}

fn quick_view_menu(
    popup: PopupMenu,
    state: &Entity<AppState>,
    view: QuickView,
    cx: &App,
) -> PopupMenu {
    let current = state.read(cx).quick_view_displays.of(view);
    let item = |display: QuickViewDisplay| {
        let state = state.clone();
        PopupMenuItem::new(display.label()).on_click(move |_, _, cx| {
            state.update(cx, |state, cx| {
                state.set_quick_view_display(view, display, cx)
            })
        })
    };
    let shown = view
        .displays()
        .iter()
        .copied()
        .filter(|display| *display != QuickViewDisplay::Hidden);
    shown
        .fold(
            popup.label(tr("sidebar.show_quick_view")),
            |popup, display| popup.item(item(display).checked(display == current)),
        )
        .separator()
        .item(item(QuickViewDisplay::Hidden))
}

fn new_section_item(state: &Entity<AppState>, read_only: bool) -> PopupMenuItem {
    let state = state.clone();
    PopupMenuItem::new(tr("sidebar.new_section"))
        .icon(menu_icon(IconName::Plus))
        .disabled(read_only)
        .on_click(move |_, window, cx| {
            open_section_name_dialog(state.clone(), SectionNameTarget::New, window, cx);
        })
}

fn new_chat_item(state: &Entity<AppState>) -> PopupMenuItem {
    let state = state.clone();
    PopupMenuItem::new(tr("sidebar.new_message"))
        .icon(menu_icon(IconName::MessageSquare))
        .on_click(move |_, _, cx| state.update(cx, |state, cx| state.start_new_chat(cx)))
}

pub(super) fn new_storyline_post_item(state: &Entity<AppState>) -> PopupMenuItem {
    let state = state.clone();
    PopupMenuItem::new(tr("sidebar.new_storyline_post"))
        .icon(menu_icon(IconName::Pencil))
        .on_click(move |_, _, cx| state.update(cx, |state, cx| state.open_new_storyline_post(cx)))
}

/// Teams are listed in their own tab, or below the chats in the combined view.
fn lists_channels(tab: SidebarTab, state: &AppState) -> bool {
    match tab {
        SidebarTab::Channels => true,
        SidebarTab::Chats => state.combined_chat_view(),
        _ => false,
    }
}

/// The filter button above a list. The same kind of button as its neighbours, so that they
/// all react to the pointer alike.
fn filter_button(id: &'static str, glyph: IconName, active: bool, label: String) -> Button {
    Button::new(id)
        .icon(Icon::new(glyph).when(active, |icon| icon.text_color(theme::accent_text())))
        .ghost()
        .size(px(NEW_CHAT_BUTTON_SIZE))
        .rounded(px(8.))
        .selected(active)
        .accessibility_label(label)
}

fn list_menu_button(id: &'static str) -> Button {
    Button::new(id)
        .icon(IconName::Ellipsis)
        .ghost()
        .size(px(NEW_CHAT_BUTTON_SIZE))
        .rounded(px(8.))
        .accessibility_label(tr("sidebar.more_options"))
        .tooltip(tr("sidebar.more_options"))
}

pub const MARK_ALL_READ_CONFIRM_TAG: &str = "mark-all-read-confirm";
const SKIP_MARK_ALL_READ_QUESTION: &str = "sidebar.mark_all_read.dont_ask";

/// A menu item that shows the shortcut doing the same.
fn shortcut_item(label: String, shortcut: &'static str) -> PopupMenuItem {
    let row_label = label.clone();
    PopupMenuItem::element(move |_, _| {
        menu_hint_row(
            row_label.clone(),
            keys_for_label(shortcut).unwrap_or_default(),
        )
    })
    .aria_label(label)
}

fn all_teams_item(state: &Entity<AppState>) -> PopupMenuItem {
    let state = state.clone();
    PopupMenuItem::new(tr("all_teams.title"))
        .icon(menu_icon(IconName::Users))
        .on_click(move |_, _, cx| state.update(cx, |state, cx| state.open_all_teams(cx)))
}

fn mark_all_read_item(sidebar: &WeakEntity<SidebarView>, read_only: bool) -> PopupMenuItem {
    let sidebar = sidebar.clone();
    shortcut_item(tr("sidebar.mark_all_read"), MARK_ALL_READ_LABEL)
        .icon(menu_icon(IconName::Glasses))
        .disabled(read_only)
        .on_click(move |_, window, cx| {
            sidebar
                .update(cx, |sidebar, cx| sidebar.ask_mark_list_read(window, cx))
                .ok();
        })
}

fn collapse_all_item(sidebar: &WeakEntity<SidebarView>, all_collapsed: bool) -> PopupMenuItem {
    let sidebar = sidebar.clone();
    let (label, icon) = if all_collapsed {
        (tr("sidebar.expand_all"), IconName::ChevronsUpDown)
    } else {
        (tr("sidebar.collapse_all"), IconName::ChevronsDownUp)
    };
    shortcut_item(label, COLLAPSE_ALL_LABEL)
        .icon(menu_icon(icon))
        .on_click(move |_, _, cx| {
            sidebar
                .update(cx, |sidebar, cx| sidebar.collapse_list(cx))
                .ok();
        })
}

fn customize_view_item(state: &Entity<AppState>) -> PopupMenuItem {
    let state = state.clone();
    PopupMenuItem::new(tr("settings.chats.customize_view"))
        .icon(menu_icon(IconName::Settings))
        .on_click(move |_, _, cx| {
            state.update(cx, |state, cx| {
                state.open_settings(SettingsSection::Chats, cx)
            });
        })
}

fn move_section_item(
    state: &Entity<AppState>,
    label: String,
    glyph: IconName,
    folder_id: &str,
    target_id: Option<&String>,
    read_only: bool,
) -> PopupMenuItem {
    let state = state.clone();
    let folder_id = folder_id.to_owned();
    let target_id = target_id.cloned();
    PopupMenuItem::new(label)
        .icon(menu_icon(glyph))
        .disabled(read_only || target_id.is_none())
        .on_click(move |_, _, cx| {
            if let Some(target_id) = &target_id {
                state.update(cx, |state, cx| {
                    state.move_section(&folder_id, target_id, cx)
                });
            }
        })
}

fn section_menu(
    popup: PopupMenu,
    state: &Entity<AppState>,
    target: &SectionMenuTarget,
) -> PopupMenu {
    let mut popup = popup;
    if let Some(current) = target.unread_only {
        popup = SECTION_VIEWS
            .iter()
            .fold(popup.label(tr("sidebar.view")), |popup, (label, view)| {
                let (state, folder_id, view) = (state.clone(), target.id.clone(), *view);
                popup.item(
                    PopupMenuItem::new(tr(label))
                        .checked(view == current)
                        .disabled(target.read_only)
                        .on_click(move |_, _, cx| {
                            state.update(cx, |state, cx| {
                                state.show_section_unread_only(&folder_id, view, cx)
                            });
                        }),
                )
            })
            .separator();
    }
    if let Some(current) = target.sort {
        popup = SECTION_SORTS
            .iter()
            .fold(popup.label(tr("sidebar.sort")), |popup, (label, sort)| {
                let (sort_state, folder_id, sort) = (state.clone(), target.id.clone(), *sort);
                popup.item(
                    PopupMenuItem::new(tr(label))
                        .checked(sort == current)
                        .disabled(target.read_only)
                        .on_click(move |_, _, cx| {
                            sort_state
                                .update(cx, |state, cx| state.sort_section(&folder_id, sort, cx));
                        }),
                )
            })
            .separator();
    }
    if target.user_created {
        let rename_state = state.clone();
        let rename_target = SectionNameTarget::Rename {
            folder_id: target.id.clone(),
            name: target.name.clone(),
            emoji: target.emoji.clone(),
        };
        popup = popup.item(
            PopupMenuItem::new(tr("sidebar.rename_section"))
                .icon(menu_icon(IconName::Pencil))
                .disabled(target.read_only)
                .on_click(move |_, window, cx| {
                    open_section_name_dialog(
                        rename_state.clone(),
                        rename_target.clone(),
                        window,
                        cx,
                    );
                }),
        );
    }
    if target.movable {
        popup = popup
            .item(move_section_item(
                state,
                tr("sidebar.move_up"),
                IconName::ArrowUp,
                &target.id,
                target.previous_id.as_ref(),
                target.read_only,
            ))
            .item(move_section_item(
                state,
                tr("sidebar.move_down"),
                IconName::ArrowDown,
                &target.id,
                target.next_id.as_ref(),
                target.read_only,
            ))
            .separator();
    }
    popup = popup.item(new_section_item(state, target.read_only));
    if target.user_created {
        let delete_state = state.clone();
        let (folder_id, name) = (target.id.clone(), target.name.clone());
        popup = popup.separator().item(
            PopupMenuItem::element(|_, _| {
                div()
                    .text_color(theme::red_soft())
                    .child(tr("sidebar.delete_section"))
            })
            .aria_label(tr("sidebar.delete_section"))
            .icon(menu_icon(IconName::Trash).text_color(theme::red_soft()))
            .disabled(target.read_only)
            .on_click(move |_, window, cx| {
                confirm_delete_section(&delete_state, &folder_id, &name, window, cx);
            }),
        );
    }
    popup
}

fn confirm_delete_section(
    state: &Entity<AppState>,
    folder_id: &str,
    name: &str,
    window: &mut Window,
    cx: &mut App,
) {
    let state = state.clone();
    let folder_id = folder_id.to_owned();
    let mut args = HashMap::new();
    args.insert("name".to_owned(), truncated(name, TITLE_LIMIT));
    let heading = tr_args("sidebar.delete_section_title", &args);
    window.open_alert_dialog(cx, move |alert, _, _| {
        let state = state.clone();
        let folder_id = folder_id.clone();
        let cancel = Button::new("delete-section-cancel")
            .label(tr("common.cancel"))
            .on_click(|_, window, cx| window.close_dialog(cx));
        let delete = Button::new("delete-section-confirm")
            .label(tr("common.delete"))
            .danger()
            .on_click(move |_, window, cx| {
                state.update(cx, |state, cx| state.delete_section(&folder_id, cx));
                window.close_dialog(cx);
            });
        alert
            .title(heading.clone())
            .description(tr("sidebar.delete_section_detail"))
            .footer(DialogFooter::new().child(cancel).child(delete))
            .on_ok(|_, _, _| false)
    });
}

pub enum SidebarEvent {
    RestoreFocus,
    FocusConversation,
    TabChanged,
    NewChannelPost,
}

impl EventEmitter<SidebarEvent> for SidebarView {}

/// The filter of the chat list with everything else it looks at besides the chats.
#[derive(PartialEq)]
struct ActiveChatFilter {
    filter: ChatFilter,
    mentioned: HashSet<String>,
    /// The open chat stays in the list even when the filter does not match it.
    selected_id: Option<String>,
}

struct CachedChatSections {
    filter: Option<ActiveChatFilter>,
    minute: i64,
    /// Section titles and previews are built with `tr`, so a language change must rebuild them.
    locale: &'static str,
    /// The time labels are in this style, and it can change without an event.
    date_style: Option<app_base::format::DateStyle>,
    sections: Vec<Section>,
    section_menus: Vec<SectionMenuTarget>,
}

pub struct SidebarView {
    state: Entity<AppState>,
    tab: SidebarTab,
    activity_panel: Entity<ActivityPanel>,
    agents_panel: Option<Entity<AgentsPanel>>,
    collapsed_teams: HashSet<String>,
    revealed_channel_teams: HashSet<String>,
    hidden_teams_open: bool,
    list_focus: FocusHandle,
    cursor: Option<Place>,
    cursor_ring: RowRing,
    /// The list has no row for the cursor any more.
    cursor_lost: Cell<bool>,
    chats_scroll: ScrollHandle,
    older_chats_trigger_top: Cell<Option<f32>>,
    older_chats_seen: Cell<(bool, bool)>,
    section_ids: RefCell<Vec<String>>,
    sections_cache: RefCell<Option<CachedChatSections>>,
    channels_scroll: ScrollHandle,
    chat_filter: ChatFilter,
    filter_box_open: bool,
    channel_filter: crate::channel_filter::ChannelFilter,
    channel_filter_open: bool,
    channel_filter_input: Option<Entity<InputState>>,
    channel_filter_subscription: Option<Subscription>,
    filter_input: Option<Entity<InputState>>,
    filter_subscription: Option<Subscription>,
    last_views: LastViews,
    chat_drop: Option<chat_drop::ChatDropSpot>,
    sync: SyncDisplay,
    _activity_observation: Subscription,
    _subscription: Subscription,
    _agent_observation: Option<Subscription>,
    _runs_observation: Option<Subscription>,
}

fn preview_text(preview: &Preview) -> Option<(String, bool)> {
    match preview {
        Preview::Empty => None,
        Preview::Deleted => Some((deleted_chat_preview(), true)),
        Preview::Event(text) => Some((text.clone(), true)),
        Preview::Typing(text) => Some((text.clone(), true)),
        Preview::Text {
            prefix: Some(prefix),
            text,
        } => Some((format!("{prefix}: {text}"), false)),
        Preview::Text { prefix: None, text } => Some((text.clone(), false)),
    }
}

fn local_preview_row(preview: &LocalPreview, color: Hsla) -> Div {
    let row = h_flex()
        .flex_1()
        .min_w_0()
        .overflow_hidden()
        .gap(px(4.))
        .items_center()
        .text_size(theme::text_small())
        .text_color(color);
    match preview {
        LocalPreview::Draft(text) => row
            .child(
                div()
                    .flex_none()
                    .text_color(theme::accent_text())
                    .child(tr("sidebar.draft_prefix")),
            )
            .child(div().truncate().child(emoji_text(text.clone()))),
        LocalPreview::NotSent => row.child(
            div()
                .flex_none()
                .text_color(theme::red_soft())
                .child(tr("sidebar.not_sent")),
        ),
    }
}

impl SidebarView {
    pub fn new(
        state: Entity<AppState>,
        activity_panel: Entity<ActivityPanel>,
        agents_panel: Option<Entity<AgentsPanel>>,
        cx: &mut Context<Self>,
    ) -> Self {
        let subscription = cx.subscribe(&state, |this, state, event: &AppEvent, cx| {
            if let AppEvent::ChatRekeyed { old_id, new_id, .. } = event {
                this.last_views.rekey_chat(old_id, new_id);
            }
            if matches!(event, AppEvent::Sidebar | AppEvent::Directory)
                && !state.read(cx).combined_chat_view()
            {
                this.chat_filter
                    .pills
                    .retain(|pill| *pill != ChatFilterPill::Channels);
            }
            if matches!(event, AppEvent::Sidebar | AppEvent::Directory)
                && this.tab == SidebarTab::Channels
                && state.read(cx).combined_chat_view()
            {
                this.open_tab(SidebarTab::Chats, cx);
            }
            if matches!(event, AppEvent::SyncProgress) {
                this.follow_sync(cx);
            }
            if matches!(event, AppEvent::Selection) {
                if let Some(selection) = &state.read(cx).selection {
                    this.last_views.remember(selection);
                }
                if state.read(cx).new_chat {
                    this.tab = SidebarTab::Chats;
                }
                this.expand_team_of_selection(cx);
            }
            let changes_sections = match event {
                AppEvent::Sidebar | AppEvent::Directory | AppEvent::Typing | AppEvent::Refresh => {
                    true
                }
                // Besides the filter, which is compared with the kept one, only a section that
                // lists unread chats depends on the open chat and the drafts.
                AppEvent::Selection | AppEvent::LocalPreviews => {
                    let folders = &state.read(cx).directory.folders;
                    folders.iter().any(|folder| folder.unread_only)
                }
                _ => false,
            };
            if changes_sections {
                this.sections_cache.borrow_mut().take();
            }
            if matches!(
                event,
                AppEvent::Sidebar
                    | AppEvent::LiveMeeting
                    | AppEvent::CallHistory
                    | AppEvent::Selection
                    | AppEvent::Directory
                    | AppEvent::Typing
                    | AppEvent::LocalPreviews
                    | AppEvent::StoredDrafts
                    | AppEvent::Saved
                    | AppEvent::Reminders
                    | AppEvent::Pins(_)
                    | AppEvent::Refresh
            ) || updates_section_icons(event, &state.read(cx).directory)
            {
                cx.notify();
            }
        });
        let agent_observation = crate::agent_api::of_account(state.read(cx), cx)
            .map(|api| cx.observe(&api, |_, _, cx| cx.notify()));
        let runs_observation = crate::agents::runs_handle(cx).map(|runs| {
            cx.observe(&runs, |view, _, cx| {
                if view.tab == SidebarTab::Agents && !crate::agents::agents_enabled(cx) {
                    view.open_tab(SidebarTab::Chats, cx);
                }
            })
        });
        let tab = if state.read(cx).start_on_channels
            && state.read(cx).mode.capabilities().teams_and_channels
            && !state.read(cx).combined_chat_view()
        {
            SidebarTab::Channels
        } else {
            SidebarTab::Chats
        };
        let collapsed_teams = load_collapsed_teams(&state.read(cx).store);
        let activity = activity_panel.read(cx).activity();
        let activity_observation = cx.observe(&activity, |view, _, cx| {
            if view
                .chat_filter
                .has(crate::chat_filter::ChatFilterPill::Mentions)
            {
                cx.notify();
            }
        });
        let sync_progress = state.read(cx).sync_progress;
        SidebarView {
            state,
            tab,
            activity_panel,
            agents_panel,
            collapsed_teams,
            revealed_channel_teams: HashSet::new(),
            hidden_teams_open: false,
            list_focus: cx.focus_handle(),
            cursor: None,
            cursor_ring: RowRing::new(LIST_CURSOR_TAG),
            cursor_lost: Cell::new(false),
            chats_scroll: ScrollHandle::new(),
            older_chats_trigger_top: Cell::new(None),
            older_chats_seen: Cell::new((false, false)),
            section_ids: RefCell::new(Vec::new()),
            sections_cache: RefCell::new(None),
            channels_scroll: ScrollHandle::new(),
            chat_filter: ChatFilter::default(),
            filter_box_open: false,
            channel_filter: Default::default(),
            channel_filter_open: false,
            channel_filter_input: None,
            channel_filter_subscription: None,
            filter_input: None,
            filter_subscription: None,
            last_views: LastViews::default(),
            chat_drop: None,
            sync: SyncDisplay {
                shown: sync_progress,
                fading: None,
            },
            _activity_observation: activity_observation,
            _subscription: subscription,
            _agent_observation: agent_observation,
            _runs_observation: runs_observation,
        }
    }

    pub fn tab(&self) -> SidebarTab {
        self.tab
    }

    pub fn show_activity(&mut self, cx: &mut Context<Self>) {
        self.open_tab(SidebarTab::Activity, cx);
    }

    pub fn show_chats(&mut self, cx: &mut Context<Self>) {
        self.open_tab(SidebarTab::Chats, cx);
    }

    pub fn show_channels(&mut self, cx: &mut Context<Self>) {
        self.open_tab(SidebarTab::Channels, cx);
    }

    pub fn show_calls(&mut self, cx: &mut Context<Self>) {
        self.open_tab(SidebarTab::Calls, cx);
    }

    pub fn show_calendar(&mut self, cx: &mut Context<Self>) {
        self.open_tab(SidebarTab::Calendar, cx);
    }

    pub fn open_quick_view(&mut self, view: QuickView, cx: &mut Context<Self>) {
        self.open_tab(SidebarTab::Chats, cx);
        self.state
            .update(cx, |state, cx| state.open_quick_view(view, cx));
    }

    pub fn show_agents(&mut self, cx: &mut Context<Self>) {
        self.open_tab(SidebarTab::Agents, cx);
    }

    pub fn tab_available(&self, tab: SidebarTab, cx: &App) -> bool {
        let state = self.state.read(cx);
        match tab {
            SidebarTab::Agents => crate::agents::agents_enabled(cx),
            SidebarTab::Meet => state.mode.capabilities().meet_page(),
            SidebarTab::Calendar => state.calendar_available(),
            SidebarTab::Channels => state.mode.capabilities().teams_and_channels,
            SidebarTab::Calls => state.mode.capabilities().calls(),
            SidebarTab::Activity | SidebarTab::Chats => true,
        }
    }

    /// Shows the tab of the last run. [`Self::enter_tab`] follows once the user sees the window.
    /// `hidden_selection` is the conversation to open when the user goes back to its tab.
    pub fn restore_tab(
        &mut self,
        tab: SidebarTab,
        hidden_selection: Option<&Selection>,
        cx: &mut Context<Self>,
    ) {
        self.tab = if tab == SidebarTab::Channels && self.state.read(cx).combined_chat_view() {
            SidebarTab::Chats
        } else {
            tab
        };
        if let Some(selection) = hidden_selection {
            self.last_views.remember(selection);
        }
        cx.notify();
    }

    /// Closes the pages that stand over the one of the tab.
    pub fn close_covering_pages(&self, cx: &mut Context<Self>) {
        self.state.update(cx, |state, cx| {
            state.close_search_page(cx);
            state.close_organization(cx);
            state.close_contacts(cx);
            state.close_all_teams(cx);
            state.close_document(cx);
            state.close_app_page(cx);
        });
    }

    pub fn open_tab(&mut self, tab: SidebarTab, cx: &mut Context<Self>) {
        let tab = if tab == SidebarTab::Channels && self.state.read(cx).combined_chat_view() {
            self.chat_filter.drop_chat_only_pills();
            SidebarTab::Chats
        } else {
            tab
        };
        if !self.tab_available(tab, cx) {
            return;
        }
        self.close_covering_pages(cx);
        let changed = self.tab != tab;
        self.tab = tab;
        if changed {
            if tab != SidebarTab::Calendar {
                self.state.update(cx, |state, cx| state.close_calendar(cx));
            }
            self.restore_last_view(tab, cx);
            cx.emit(SidebarEvent::TabChanged);
        }
        self.enter_tab(cx);
    }

    /// What opening the current tab does besides showing it.
    pub fn enter_tab(&mut self, cx: &mut Context<Self>) {
        match self.tab {
            SidebarTab::Calls => self.state.update(cx, |state, cx| {
                state.refresh_call_history(cx);
                state.refresh_calendar(cx);
            }),
            SidebarTab::Calendar => self.state.update(cx, |state, cx| state.open_calendar(cx)),
            SidebarTab::Activity => {
                let activity = self.activity_panel.read(cx).activity();
                activity.update(cx, |activity, cx| activity.mark_seen(cx));
            }
            _ => {}
        }
        cx.notify();
    }

    fn restore_last_view(&mut self, tab: SidebarTab, cx: &mut Context<Self>) {
        let state = self.state.read(cx);
        if tab == SidebarTab::Chats && state.combined_chat_view() && state.selection.is_some() {
            return;
        }
        if tab == SidebarTab::Chats && state.new_chat && state.selection.is_none() {
            return;
        }
        let first_channel_id = self.first_channel_id(cx);
        if let Some(current) = &state.selection {
            self.last_views.remember(current);
        }
        let first_chat_id = state.sidebar.chats.first().map(|chat| chat.id.as_str());
        if let Some(selection) = self.last_views.restore(
            tab,
            state.selection.as_ref(),
            first_chat_id,
            first_channel_id.as_deref(),
        ) {
            self.state
                .update(cx, |state, cx| state.select(selection, cx));
        }
    }

    pub fn select_adjacent(&mut self, step: Step, cx: &mut Context<Self>) {
        let selection = match self.tab {
            SidebarTab::Chats if self.state.read(cx).combined_chat_view() => {
                self.adjacent_combined_selection(step, cx)
            }
            SidebarTab::Chats => self.state.read(cx).adjacent_chat_selection(step),
            SidebarTab::Channels => self.adjacent_channel_id(step, cx).map(Selection::Channel),
            SidebarTab::Activity
            | SidebarTab::Meet
            | SidebarTab::Calendar
            | SidebarTab::Calls
            | SidebarTab::Agents => None,
        };
        if let Some(selection) = selection {
            self.state
                .update(cx, |state, cx| state.select(selection, cx));
        }
    }

    fn combined_channel_filter(&self, cx: &App) -> Option<ChannelFilter> {
        (self.state.read(cx).combined_chat_view()
            && self
                .chat_filter
                .pills
                .iter()
                .all(|pill| matches!(pill, ChatFilterPill::Unread | ChatFilterPill::Channels)))
        .then(|| ChannelFilter {
            text: self.chat_filter.text.clone(),
            unread_only: self.chat_filter.has(ChatFilterPill::Unread),
        })
    }

    fn adjacent_combined_selection(&self, step: Step, cx: &App) -> Option<Selection> {
        let state = self.state.read(cx);
        let current = state.selection.as_ref().map(Selection::conversation_id);
        let sections = self.chat_sections(cx);
        let mut ids = visible_chat_ids(&sections);
        let filtered_teams;
        let expanded = HashSet::new();
        if let Some(filter) = self
            .combined_channel_filter(cx)
            .filter(|_| !self.teams_section_collapsed(cx))
        {
            let mut input = self.channel_order_input(state, current);
            input.pinned_ids = &[];
            if filter.is_active() {
                filtered_teams = filter.apply(input.teams);
                input.teams = &filtered_teams;
                input.collapsed_teams = &expanded;
            }
            let mut seen: HashSet<_> = ids.iter().copied().collect();
            ids.extend(
                visible_channel_ids(&input)
                    .into_iter()
                    .filter(|id| seen.insert(*id)),
            );
            if filter.unread_only
                && let Some(current) = current
                && !ids.contains(&current)
            {
                let read_too = ChannelFilter {
                    unread_only: false,
                    ..filter
                };
                let teams = read_too.apply(&state.sidebar.teams);
                let mut input = self.channel_order_input(state, Some(current));
                input.pinned_ids = &[];
                input.teams = &teams;
                input.collapsed_teams = &expanded;
                let mut order = visible_chat_ids(&sections);
                order.extend(visible_channel_ids(&input));
                return step_id_from_removed(&ids, &order, current, step)
                    .and_then(|id| crate::app_state::selection_for(&state.sidebar, &id));
            }
        }
        step_id(&ids, current, step)
            .and_then(|id| crate::app_state::selection_for(&state.sidebar, &id))
    }

    fn adjacent_channel_id(&self, step: Step, cx: &mut Context<Self>) -> Option<String> {
        let state = self.state.read(cx);
        let selected_channel = match &state.selection {
            Some(Selection::Channel(channel_id)) => Some(channel_id.as_str()),
            _ => None,
        };
        let input = self.channel_order_input(state, selected_channel);
        step_id(&visible_channel_ids(&input), selected_channel, step)
    }

    fn first_channel_id(&self, cx: &App) -> Option<String> {
        let input = self.channel_order_input(self.state.read(cx), None);
        visible_channel_ids(&input)
            .first()
            .map(|id| (*id).to_owned())
    }

    fn channel_order_input<'a>(
        &'a self,
        state: &'a AppState,
        selected_channel: Option<&'a str>,
    ) -> ChannelOrderInput<'a> {
        ChannelOrderInput {
            teams: &state.sidebar.teams,
            pinned_ids: &state.directory.pinned_channels,
            collapsed_teams: &self.collapsed_teams,
            revealed_channel_teams: &self.revealed_channel_teams,
            hidden_teams_open: self.hidden_teams_open,
            selected_channel,
        }
    }

    fn expand_team_of_selection(&mut self, cx: &mut Context<Self>) {
        let state = self.state.read(cx);
        let Some(Selection::Channel(channel_id)) = state.selection.clone() else {
            return;
        };
        let team_id = (state.channel_team(&channel_id)).map(|entry| entry.team.id.clone());
        if let Some(team_id) = team_id
            && self.collapsed_teams.remove(&team_id)
        {
            save_collapsed_teams(&self.state.read(cx).store, &self.collapsed_teams);
        }
    }

    fn new_chat_button(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let active = self.state.read(cx).new_chat;
        div()
            .id("new-chat")
            .role(Role::Button)
            .aria_label(tr("sidebar.new_chat"))
            .size(px(NEW_CHAT_BUTTON_SIZE))
            .flex_none()
            .flex()
            .items_center()
            .justify_center()
            .rounded(px(8.))
            .bg(theme::surface_raised())
            .cursor_pointer()
            .when(active, |button| button.bg(theme::popup_hover()))
            .hover(|button| button.bg(theme::popup_hover()))
            .tooltip(|window, cx| {
                Tooltip::new(with_current_keys(
                    tr_shortcut("sidebar.new_chat_shortcut"),
                    "New chat",
                ))
                .build(window, cx)
            })
            .child(icon(IconName::Pencil, 16., theme::text_soft()))
            .on_click(cx.listener(|this, _, _, cx| {
                this.state.update(cx, |state, cx| state.start_new_chat(cx));
            }))
    }

    /// "New section" sits here, next to New chat, as in Teams' New items menu.
    fn new_items_button(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let state = self.state.clone();
        let read_only = self.state.read(cx).mode.read_only;
        Button::new(NEW_ITEMS_TAG)
            .debug_selector(|| NEW_ITEMS_TAG.into())
            .icon(IconName::ChevronDown)
            .ghost()
            .w(px(NEW_ITEMS_BUTTON_WIDTH))
            .h(px(NEW_CHAT_BUTTON_SIZE))
            .rounded(px(8.))
            .accessibility_label(tr("sidebar.new_items"))
            .tooltip(tr("sidebar.new_items"))
            .dropdown_menu(move |menu, _, cx| {
                let show_storyline = state.read(cx).can_post_storyline();
                menu.item(new_chat_item(&state))
                    .when(show_storyline, |menu| {
                        menu.item(new_storyline_post_item(&state))
                    })
                    .item(new_section_item(&state, read_only))
            })
    }

    fn chat_list_menu_button(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let state = self.state.clone();
        let read_only = self.state.read(cx).mode.read_only;
        let sidebar = cx.entity().downgrade();
        let lists_teams =
            state.read(cx).combined_chat_view() && state.read(cx).supports_all_teams();
        list_menu_button("chat-list-more").dropdown_menu(move |menu, _, cx| {
            let all_collapsed = sidebar
                .read_with(cx, |sidebar, cx| sidebar.all_sections_collapsed(cx))
                .unwrap_or(false);
            menu.item(mark_all_read_item(&sidebar, read_only))
                .item(collapse_all_item(&sidebar, all_collapsed))
                .when(lists_teams, |menu| menu.item(all_teams_item(&state)))
                .separator()
                .item(customize_view_item(&state))
        })
    }

    fn channel_list_menu_button(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let read_only = self.state.read(cx).mode.read_only;
        let sidebar = cx.entity().downgrade();
        let state = self.state.clone();
        let lists_teams = state.read(cx).supports_all_teams();
        list_menu_button("channel-list-more").dropdown_menu(move |menu, _, cx| {
            let all_collapsed = sidebar
                .read_with(cx, |sidebar, cx| sidebar.all_sections_collapsed(cx))
                .unwrap_or(false);
            menu.item(mark_all_read_item(&sidebar, read_only))
                .item(collapse_all_item(&sidebar, all_collapsed))
                .when(lists_teams, |menu| {
                    menu.separator().item(all_teams_item(&state))
                })
        })
    }

    pub fn shows_list(&self) -> bool {
        matches!(self.tab, SidebarTab::Chats | SidebarTab::Channels)
    }

    /// Marks everything in the open list as read.
    /// Asks first, as Teams does, until the user ticks "Don't ask again".
    pub fn ask_mark_list_read(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let state = self.state.read(cx);
        if state.mode.read_only {
            return;
        }
        let skip = state.store.meta(SKIP_MARK_ALL_READ_QUESTION).ok().flatten();
        if skip.as_deref() == Some("1") {
            return self.mark_list_read(cx);
        }
        let sidebar = cx.entity().downgrade();
        let dont_ask = Rc::new(Cell::new(false));
        window.open_alert_dialog(cx, move |alert, _, _| {
            let (sidebar, ticked, chosen) = (sidebar.clone(), dont_ask.clone(), dont_ask.clone());
            let checkbox = Checkbox::new("mark-all-read-dont-ask")
                .label(tr("install.dont_ask"))
                .checked(dont_ask.get())
                .on_click(move |checked, window, _| {
                    ticked.set(*checked);
                    window.refresh();
                });
            let cancel = Button::new("mark-all-read-cancel")
                .label(tr("common.cancel"))
                .on_click(|_, window, cx| window.close_dialog(cx));
            let confirm = Button::new("mark-all-read-confirm")
                .debug_selector(|| MARK_ALL_READ_CONFIRM_TAG.into())
                .primary()
                .label(tr("sidebar.mark_all_read"))
                .on_click(move |_, window, cx| {
                    sidebar
                        .update(cx, |sidebar, cx| {
                            if chosen.get() {
                                let store = &sidebar.state.read(cx).store;
                                let _ = store.set_meta(SKIP_MARK_ALL_READ_QUESTION, "1");
                            }
                            sidebar.mark_list_read(cx)
                        })
                        .ok();
                    window.close_dialog(cx);
                });
            alert
                .title(tr("sidebar.mark_all_read_question"))
                .description(tr("sidebar.mark_all_read_detail"))
                .child(checkbox)
                .footer(DialogFooter::new().child(cancel).child(confirm))
                .on_ok(|_, _, _| false)
        });
    }

    fn mark_list_read(&mut self, cx: &mut Context<Self>) {
        let tab = self.tab;
        self.state.update(cx, |state, cx| {
            if state.mode.read_only {
                return;
            }
            if tab == SidebarTab::Chats {
                state.mark_all_chats_read(cx);
            }
            if lists_channels(tab, state) {
                state.mark_all_channels_read(cx);
            } else {
                state.mark_folder_channels_read(cx);
            }
        });
    }

    /// Whether every visible section and team in the open list is already collapsed.
    fn all_sections_collapsed(&self, cx: &App) -> bool {
        let state = self.state.read(cx);
        let mut has_target = false;
        let teams_hidden = self.tab == SidebarTab::Chats
            && lists_channels(self.tab, state)
            && self.teams_section_collapsed(cx);
        if self.tab == SidebarTab::Chats {
            let section_ids = self.section_ids.borrow();
            for id in section_ids.iter().filter(|id| !is_pending_folder(id)) {
                has_target = true;
                if !state.collapsed.contains(id) {
                    return false;
                }
            }
            if lists_channels(self.tab, state) {
                has_target = true;
                if !teams_hidden {
                    return false;
                }
            }
        }
        if lists_channels(self.tab, state) && !teams_hidden {
            let filtering = if self.tab == SidebarTab::Chats {
                self.combined_channel_filter(cx)
                    .as_ref()
                    .is_some_and(ChannelFilter::is_active)
            } else {
                self.channel_filter.is_active()
            };
            for entry in &state.sidebar.teams {
                has_target = true;
                let fold = Fold::held_open(
                    team_expanded(&entry.team.id, &self.collapsed_teams),
                    filtering,
                );
                if fold.is_open() {
                    return false;
                }
            }
        }
        has_target
    }

    /// Collapses every section and team of the open list, or expands them when all are already collapsed.
    pub fn collapse_list(&mut self, cx: &mut Context<Self>) {
        if self.all_sections_collapsed(cx) {
            if self.tab == SidebarTab::Chats {
                let mut section_ids = self.section_ids.borrow().clone();
                if lists_channels(self.tab, self.state.read(cx)) {
                    section_ids.push(TEAMS_SECTION_ID.to_owned());
                }
                self.state
                    .update(cx, |state, cx| state.expand_sections(&section_ids, cx));
            }
            if lists_channels(self.tab, self.state.read(cx)) {
                self.expand_all_teams(cx);
            }
            return;
        }
        if self.tab == SidebarTab::Chats {
            let mut section_ids = self.section_ids.borrow().clone();
            if lists_channels(self.tab, self.state.read(cx)) {
                section_ids.push(TEAMS_SECTION_ID.to_owned());
            }
            self.state
                .update(cx, |state, cx| state.collapse_sections(&section_ids, cx));
        }
        if lists_channels(self.tab, self.state.read(cx)) {
            self.collapse_all_teams(cx);
        }
    }

    fn draft_row(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let selected = self.state.read(cx).new_chat;
        let pencil = match theme::shade() {
            theme::Shade::HighContrast => theme::background(),
            theme::Shade::Dark | theme::Shade::Light => theme::text(),
        };
        h_flex()
            .id("new-chat-draft")
            .group("new-chat-draft")
            .tree_row(
                SECTION_LEVEL,
                joined([tr("sidebar.new_chat"), tr("sidebar.draft")]),
            )
            .aria_selected(selected)
            .mx(px(6.))
            .h(px(ROW_HEIGHT))
            .flex_none()
            .px(px(10.))
            .gap(px(12.))
            .items_center()
            .rounded(px(8.))
            .cursor_pointer()
            .when(selected, |row| {
                row.bg(theme::surface_raised()).contrast_outline()
            })
            .when(!selected, |row| {
                row.hover(|row| row.bg(theme::row_hover()))
                    .on_press(cx.listener(|this, _, _, cx| {
                        this.state.update(cx, |state, cx| state.start_new_chat(cx))
                    }))
            })
            .child(
                div()
                    .size(px(AVATAR_SIZE))
                    .flex_none()
                    .flex()
                    .items_center()
                    .justify_center()
                    .rounded_full()
                    .bg(theme::border_strong())
                    .child(icon(IconName::Pencil, 16., pencil)),
            )
            .child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .gap(px(2.))
                    .child(
                        div()
                            .truncate()
                            .text_size(theme::text_body())
                            .text_color(theme::text())
                            .child(tr("sidebar.new_chat")),
                    )
                    .child(
                        div()
                            .truncate()
                            .text_size(theme::text_small())
                            .text_color(theme::text_muted())
                            .child(tr("sidebar.draft")),
                    ),
            )
            .child(
                div()
                    .invisible()
                    .group_hover("new-chat-draft", |button| button.visible())
                    .child(
                        Button::new("new-chat-discard")
                            .ghost()
                            .xsmall()
                            .icon(IconName::X)
                            .tooltip(tr("proposal.discard"))
                            .on_click(cx.listener(|this, _, _, cx| {
                                cx.stop_propagation();
                                this.state
                                    .update(cx, |state, cx| state.discard_new_chat(cx))
                            })),
                    ),
            )
    }

    fn section_header(
        &self,
        section: &Section,
        menu: SectionMenuTarget,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let drop_target = drop_target(section);
        let live = section.collapsed
            && section.items.iter().any(|item| {
                item.team_id.is_some() && self.state.read(cx).running_meeting(&item.id).is_some()
            });
        let unread = if section.collapsed && section.unread_chats > 0 {
            Unread::Count(section.unread_chats)
        } else {
            Unread::None
        };
        let label = group_label(&section.name, !section.collapsed, unread, None, live);
        let toggle_id = section.id.clone();
        let menu_state = self.state.clone();
        h_flex()
            .id(SharedString::from(format!("section-{}", section.id)))
            .tree_row(SECTION_LEVEL, label)
            .cursor_here(self.cursor_on(&section.id, &Row::Section))
            .debug_selector(|| section_header_selector(&section.id))
            .h(px(SECTION_HEIGHT))
            .mt(px(SECTION_GAP))
            .mx(px(6.))
            .px(px(10.))
            .gap(px(6.))
            .items_center()
            .rounded(px(6.))
            .cursor_pointer()
            .hover(|header| header.bg(theme::row_hover()))
            .when_some(drop_target, |header, drop_target| {
                header
                    .drag_over::<DraggedChat>(|style, _, _, _| {
                        style
                            .bg(theme::drop_background())
                            .border_1()
                            .border_color(theme::accent())
                    })
                    .on_drop(cx.listener(move |this, dragged: &DraggedChat, _, cx| {
                        // Already in this section: moving would only push it to the end of the order.
                        if dragged.folder_id == drop_target {
                            return;
                        }
                        let target = drop_target.clone();
                        this.state.update(cx, |state, cx| {
                            state.move_chat(&dragged.id, target.as_deref(), cx)
                        });
                    }))
            })
            .child(icon(
                if section.collapsed {
                    IconName::ChevronRight
                } else {
                    IconName::ChevronDown
                },
                12.,
                theme::text_muted(),
            ))
            .children(section_icon_picture(
                section.emoji.as_deref(),
                SECTION_ICON_SIZE,
                &self.state.read(cx).directory,
            ))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .text_size(theme::text_small())
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(theme::text_soft())
                    .child(emoji_label(
                        section.name.clone().into(),
                        FontWeight::SEMIBOLD,
                        theme::text_soft(),
                    )),
            )
            .when(section.collapsed && section.unread_chats > 0, |header| {
                header.child(count_badge(section.unread_chats, false))
            })
            .when(live, |header| header.child(live_camera()))
            .on_toggle(
                Fold::new(!section.collapsed).fixed(is_pending_folder(&section.id)),
                section_open(&self.state, &section.id),
                cx.listener(move |this, _, _, cx| {
                    let id = toggle_id.clone();
                    this.state
                        .update(cx, |state, cx| state.toggle_collapsed(&id, cx));
                }),
            )
            .context_menu(move |popup, _, _| section_menu(popup, &menu_state, &menu))
    }

    fn shown_quick_views(&self, cx: &App) -> Vec<(QuickView, &'static str)> {
        let activity = self.activity_panel.read(cx).activity();
        let unread_mention = activity
            .read(cx)
            .feed()
            .unread_entries()
            .any(|entry| entry.kind == crate::activity::feed::Kind::Mention);
        let state = self.state.read(cx);
        let open_view = state.quick_view;
        QUICK_VIEWS
            .into_iter()
            // Teams lists Reminders only once there is one.
            .filter(|(view, _)| *view != QuickView::Reminders || !state.reminders.is_empty())
            .filter(|(view, _)| {
                let unread = *view == QuickView::Mentions && unread_mention;
                let open = open_view == Some(*view);
                state.quick_view_displays.shows(*view, unread, open)
            })
            .collect()
    }

    /// `None` while the user hides every quick view.
    fn quick_views_section(&self, cx: &mut Context<Self>) -> Option<(Div, f32)> {
        let state = self.state.read(cx);
        let collapsed = state.collapsed.contains(QUICK_VIEWS_SECTION_ID);
        let open_view = state.quick_view;
        let views = self.shown_quick_views(cx);
        if views.is_empty() {
            return None;
        }
        let mut header = section_head(
            QUICK_VIEWS_SECTION_ID,
            tr("sidebar.quick_views"),
            collapsed,
            theme::text_soft(),
        );
        if collapsed {
            for (view, glyph) in views.iter().copied() {
                header =
                    header.child(self.quick_view_shortcut(view, glyph, open_view == Some(view)));
            }
        }
        let label = group_label(
            &tr("sidebar.quick_views"),
            !collapsed,
            Unread::None,
            None,
            false,
        );
        let header = header
            .tree_row(SECTION_LEVEL, label)
            .cursor_here(self.cursor_on(QUICK_VIEWS_SECTION_ID, &Row::Section))
            .on_toggle(
                Fold::new(!collapsed),
                section_open(&self.state, QUICK_VIEWS_SECTION_ID),
                cx.listener(|this, _, _, cx| {
                    this.state.update(cx, |state, cx| {
                        state.toggle_collapsed(QUICK_VIEWS_SECTION_ID, cx)
                    });
                }),
            );
        let mut section = v_flex().w_full().child(header);
        let mut height = SECTION_GAP + SECTION_HEIGHT;
        if !collapsed {
            for (view, glyph) in views.iter().copied() {
                section =
                    section.child(self.quick_view_row(view, glyph, open_view == Some(view), cx));
                height += QUICK_ROW_HEIGHT;
            }
        }
        Some((section, height))
    }

    fn quick_view_shortcut(
        &self,
        view: QuickView,
        glyph: &'static str,
        selected: bool,
    ) -> impl IntoElement {
        let state = self.state.clone();
        let label = view.title();
        Button::new(quick_view_button_id(view))
            .ghost()
            .h(px(QUICK_ROW_HEIGHT - 8.))
            .rounded(px(6.))
            .flex_none()
            .debug_selector(move || quick_view_selector(view))
            .accessibility_label(label.clone())
            .tooltip(label.clone())
            .toggled(selected)
            .when(selected, |button| {
                button.bg(theme::surface_raised()).contrast_outline()
            })
            .child(symbol(glyph, QUICK_ICON_SIZE, theme::text_soft()))
            .on_click(move |_, _, cx| {
                cx.stop_propagation();
                state.update(cx, |state, cx| state.open_quick_view(view, cx));
            })
    }

    fn quick_view_row(
        &self,
        view: QuickView,
        glyph: &'static str,
        selected: bool,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let menu_state = self.state.clone();
        let due = match view {
            QuickView::Reminders => (self.state.read(cx).reminders).due_count(chrono::Utc::now()),
            _ => 0,
        };
        let label = if due > 0 {
            counted(&view.title(), due as u32)
        } else {
            view.title()
        };
        h_flex()
            .id(quick_view_button_id(view))
            .tree_row(ROW_LEVEL, label)
            .cursor_here(self.cursor_on(QUICK_VIEWS_SECTION_ID, &Row::Quick(view)))
            .aria_selected(selected)
            .debug_selector(move || quick_view_selector(view))
            .h(px(QUICK_ROW_HEIGHT))
            .flex_none()
            .mx(px(6.))
            .px(px(10.))
            .gap(px(10.))
            .items_center()
            .rounded(px(8.))
            .cursor_pointer()
            .when(selected, |row| {
                row.bg(theme::surface_raised()).contrast_outline()
            })
            .when(!selected, |row| row.hover(|row| row.bg(theme::row_hover())))
            .child(symbol(glyph, QUICK_ICON_SIZE, theme::text_soft()))
            .child(
                div()
                    .flex_1()
                    .text_size(theme::text_label())
                    .text_color(theme::text())
                    .child(view.title()),
            )
            .when(due > 0, |row| row.child(count_badge(due as u32, false)))
            .on_press(cx.listener(move |this, _, _, cx| {
                this.state
                    .update(cx, |state, cx| state.open_quick_view(view, cx));
            }))
            .context_menu(move |popup, _, cx| quick_view_menu(popup, &menu_state, view, cx))
    }

    fn see_more_row(&self, section: &Section, cx: &mut Context<Self>) -> impl IntoElement {
        let toggle_id = section.id.clone();
        let label = if section.hidden_count > 0 && section.unread_only {
            tr("sidebar.see_read")
        } else if section.hidden_count > 0 {
            let mut args = HashMap::new();
            args.insert("count".to_owned(), section.hidden_count.to_string());
            tr_args("sidebar.see_more", &args)
        } else {
            tr("sidebar.see_less")
        };
        div()
            .id(SharedString::from(format!("see-more-{}", section.id)))
            .role(Role::Button)
            .aria_label(label.clone())
            .cursor_here(self.cursor_on(&section.id, &Row::More))
            .mx(px(6.))
            .pl(px(10. + AVATAR_SIZE + 12.))
            .h(px(SEE_MORE_HEIGHT))
            .flex()
            .items_center()
            .rounded(px(6.))
            .cursor_pointer()
            .text_size(theme::text_small())
            .text_color(theme::accent_text())
            .hover(|row| row.bg(theme::row_hover()))
            .child(label)
            .on_press(cx.listener(move |this, _, _, cx| {
                let id = toggle_id.clone();
                this.state
                    .update(cx, |state, cx| state.toggle_list_expanded(&id, cx));
            }))
    }

    fn chat_row(
        &self,
        group: &str,
        item: &ChatItem,
        selected: bool,
        compact: bool,
        local_preview: Option<&LocalPreview>,
        proposal_agent: Option<&'static str>,
        directory: &Directory,
        cx: &Context<Self>,
    ) -> AnyElement {
        let ring = if selected {
            theme::surface_raised()
        } else {
            theme::surface()
        };
        let unread = item.unread.is_unread();
        let presence = item
            .presence_user
            .as_deref()
            .map(|user_id| directory.badge_presence_of(user_id));
        let label = chat_label(
            item,
            presence.map(|presence| presence.kind()),
            local_preview,
            proposal_agent,
            compact,
        );
        let avatar_size = if compact { 20. } else { AVATAR_SIZE };
        let avatar = spec_avatar(directory, &item.avatar, avatar_size, ring);
        let avatar = match presence {
            Some(kind) => with_presence(avatar, kind, avatar_size, ring).into_any_element(),
            None => avatar,
        };
        let profile_user = match &item.avatar {
            AvatarSpec::Single(face) if !item.is_group && item.team_id.is_none() => {
                face.user_id.as_deref()
            }
            _ => None,
        };
        let avatar = if let Some(user_id) = profile_user {
            previews_profile(
                div()
                    .id(format!("chat-profile-avatar-{}", item.id))
                    .flex_none(),
                &self.state,
                user_id,
            )
            .child(avatar)
            .into_any_element()
        } else {
            avatar
        };
        let name_style = chat_name_style(unread, selected);
        let name = div()
            .flex_1()
            .min_w_0()
            .truncate()
            .text_size(theme::text_body())
            .font_weight(name_weight(name_style))
            .text_color(name_color(name_style))
            .child(emoji_label(
                item.title.clone().into(),
                name_weight(name_style),
                name_color(name_style),
            ));
        let row_group = SharedString::from(format!("chat-row-{}", item.id));
        let time = h_flex()
            .flex_none()
            .gap(px(4.))
            .items_center()
            .text_size(theme::text_caption())
            .text_color(if unread {
                theme::accent_text()
            } else {
                theme::text_muted()
            })
            .group_hover(row_group.clone(), |time| time.invisible())
            .child(item.time_label.clone());
        let marker = match proposal_agent {
            Some(_) => Some(
                div()
                    .size(px(PROPOSAL_DOT_SIZE))
                    .flex_none()
                    .rounded_full()
                    .bg(theme::accent())
                    .into_any_element(),
            ),
            None => unread_marker(item.unread, item.muted).map(IntoElement::into_any_element),
        };
        let title = h_flex()
            .flex_1()
            .min_w_0()
            .gap(px(8.))
            .items_baseline()
            .child(name)
            .child(time);
        let lines = if compact {
            h_flex()
                .flex_1()
                .min_w_0()
                .gap(px(8.))
                .items_center()
                .child(title)
                .child(
                    h_flex()
                        .gap(px(4.))
                        .items_center()
                        .group_hover(row_group.clone(), |markers| markers.invisible())
                        .children(importance_marker(item.importance))
                        .children(marker),
                )
                .into_any_element()
        } else {
            let preview_color = if matches!(item.preview, Preview::Typing(_)) {
                theme::accent_text()
            } else if unread {
                theme::text_strong()
            } else {
                theme::text_muted()
            };
            let preview = match (proposal_agent, local_preview) {
                (Some(agent), _) => Some(
                    h_flex()
                        .flex_1()
                        .min_w_0()
                        .overflow_hidden()
                        .text_size(theme::text_small())
                        .text_color(theme::accent_text())
                        .child(div().truncate().child(proposal_label(agent))),
                ),
                (None, Some(local)) => Some(local_preview_row(local, preview_color)),
                (None, None) => preview_text(&item.preview).map(|(text, italic)| {
                    h_flex()
                        .flex_1()
                        .min_w_0()
                        .overflow_hidden()
                        .gap(px(4.))
                        .items_center()
                        .text_size(theme::text_small())
                        .when(italic, |preview| preview.italic())
                        .text_color(preview_color)
                        .child(div().truncate().child(emoji_text(text)))
                }),
            };
            v_flex()
                .flex_1()
                .min_w_0()
                .gap(px(2.))
                .child(title)
                .child(
                    h_flex()
                        .h(px(18.))
                        .gap(px(8.))
                        .items_center()
                        .child(preview.unwrap_or_else(|| div().flex_1()))
                        .children(importance_marker(item.importance))
                        .children(marker),
                )
                .into_any_element()
        };
        let state = self.state.clone();
        let chat_id = item.id.clone();
        let (warm_state, warm_chat_id) = (self.state.clone(), item.id.clone());
        let dragged = DraggedChat {
            id: item.id.clone(),
            title: item.title.clone(),
            folder_id: item.folder_id.clone(),
        };
        let reorder_folder = chat_drop::reorder_folder(item);
        let target = ChatMenuTarget {
            id: item.id.clone(),
            title: item.title.clone(),
            folder_id: item.folder_id.clone(),
            unread,
            muted: item.muted,
            is_group: item.is_group,
            member_count: item.member_count,
        };
        let more_state = self.state.clone();
        let more_target = target.clone();
        let context_state = self.state.clone();
        let more_button = div()
            .absolute()
            .top(px(ROW_MORE_TOP))
            .right(px(ROW_MORE_RIGHT))
            .invisible()
            .group_hover(row_group.clone(), |button| button.visible())
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .child(
                Button::new(SharedString::from(format!("chat-more-{}", item.id)))
                    .ghost()
                    .xsmall()
                    .icon(IconName::Ellipsis)
                    // Shows only under the mouse, and a screen reader's press would not open it.
                    .role(None::<Role>)
                    .tooltip(tr("sidebar.more_options"))
                    .dropdown_menu(move |popup, window, cx| {
                        let menu_context = MenuContext::new(&more_state, cx);
                        chat_menu(popup, window, cx, &menu_context, &more_target)
                    }),
            );
        h_flex()
            .id(SharedString::from(format!("chat-{}", item.id)))
            .tree_row(ROW_LEVEL, label)
            .cursor_here(self.cursor_on_conversation(group, &item.id))
            .aria_selected(selected)
            .debug_selector(|| chat_row_selector(&item.id))
            .group(row_group)
            .relative()
            .mx(px(6.))
            .h(px(chat_row_height(compact)))
            .flex_none()
            .px(px(10.))
            .gap(px(12.))
            .items_center()
            .rounded(px(8.))
            .cursor_pointer()
            .when(selected, |row| {
                row.bg(theme::surface_raised()).contrast_outline()
            })
            .when(!selected, |row| row.hover(|row| row.bg(theme::row_hover())))
            .on_drag(dragged, |dragged, _, _, cx| {
                let title = dragged.title.clone();
                cx.new(|_| DragGhost { title })
            })
            .when_some(reorder_folder, |row, folder_id| {
                Self::with_chat_drop_zone(row, item, folder_id, cx)
            })
            .child(avatar)
            .child(lines)
            .child(more_button)
            .children(self.chat_drop_line(&item.id, cx))
            .on_hover(move |hovered, _, cx| {
                if *hovered {
                    warm_state.update(cx, |state, _| state.warm_chat(&warm_chat_id));
                }
            })
            .on_press(move |_, _, cx| {
                let selection = Selection::Chat(chat_id.clone());
                state.update(cx, |state, cx| state.select(selection, cx));
            })
            .context_menu(move |popup, window, cx| {
                let menu_context = MenuContext::new(&context_state, cx);
                chat_menu(popup, window, cx, &menu_context, &target)
            })
            .into_any_element()
    }

    fn active_chat_filter(&self, cx: &App) -> Option<ActiveChatFilter> {
        self.chat_filter.is_active().then(|| ActiveChatFilter {
            filter: self.chat_filter.clone(),
            mentioned: self.mentioned_chats(cx),
            selected_id: self.selected_chat_id(cx),
        })
    }

    fn chat_sections(&self, cx: &App) -> Vec<Section> {
        self.sections_with(self.active_chat_filter(cx).as_ref(), cx)
    }

    fn sections_with(&self, filter: Option<&ActiveChatFilter>, cx: &App) -> Vec<Section> {
        if filter.is_some_and(|active| active.filter.has(ChatFilterPill::Channels)) {
            return Vec::new();
        }
        let state = self.state.read(cx);
        let now = Utc::now();
        let offset = app_base::format::Zone::Local;
        let kept_when_read = state.chats_kept_when_read();
        let input = SectionInput {
            chats: &state.sidebar.chats,
            teams: &state.sidebar.teams,
            directory: &state.directory,
            collapsed: &state.collapsed,
            expanded_lists: &state.expanded_lists,
            kept_when_read: &kept_when_read,
            typing: &state.typing,
            now,
            offset,
        };
        match filter {
            Some(active) => filtered_sections(
                &input,
                &active.filter,
                &active.mentioned,
                active.selected_id.as_deref(),
            ),
            None => build_sections(&input),
        }
    }

    fn list_body(&self, window_height: f32, window: &Window, cx: &mut Context<Self>) -> AnyElement {
        let cursor = self.shown_cursor(window);
        match self.tab {
            SidebarTab::Chats => self.chats_body(window_height, cursor, cx),
            SidebarTab::Channels => self.channels_body(window_height, cursor, cx),
            _ => div().into_any_element(),
        }
    }

    fn chats_body(
        &self,
        window_height: f32,
        cursor: Option<&Place>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        // Empty in a guest org, where agents do not write.
        let proposal_agents = crate::agent_api::pending_agents(&self.state.read(cx).store, cx);
        let filter = self.active_chat_filter(cx);
        let minute = Utc::now().timestamp() / 60;
        let locale = app_base::ui_locale::effective_locale(
            app_widgets::active_locale::current_preference(cx),
        );
        let date_style = app_base::format::current_date_style();
        let is_current = self.sections_cache.borrow().as_ref().is_some_and(|cached| {
            cached.minute == minute
                && cached.locale == locale
                && cached.date_style == date_style
                && cached.filter == filter
        });
        if !is_current {
            let state = self.state.read(cx);
            let sections = self.sections_with(filter.as_ref(), cx);
            let section_menus =
                section_menu_targets(&sections, &state.directory, state.mode.read_only);
            *self.section_ids.borrow_mut() =
                sections.iter().map(|section| section.id.clone()).collect();
            *self.sections_cache.borrow_mut() = Some(CachedChatSections {
                filter,
                minute,
                locale,
                date_style,
                sections,
                section_menus,
            });
        }
        let cached = self.sections_cache.borrow();
        let (sections, section_menus): (&[Section], &[SectionMenuTarget]) =
            cached.as_ref().map_or((&[], &[]), |cached| {
                (&cached.sections, &cached.section_menus)
            });

        let top = -f32::from(scroll_offset(&self.chats_scroll).y);
        let measured: f32 = f32::from(self.chats_scroll.bounds().size.height);
        let height = if measured > 1. {
            measured
        } else {
            window_height.max(FALLBACK_VIEWPORT)
        };
        let (visible_from, visible_to) = (top - VIEWPORT_MARGIN, top + height + VIEWPORT_MARGIN);
        let is_drawn = |y: f32, height: f32, cursor_spot: Option<(f32, f32)>| {
            (y + height >= visible_from && y <= visible_to) || holds_spot(y, height, cursor_spot)
        };

        let (selected, drafting) = {
            let state = self.state.read(cx);
            (
                state
                    .selection
                    .clone()
                    .filter(|_| !state.new_chat && state.quick_view.is_none()),
                state.new_chat || state.new_chat_kept,
            )
        };
        let mut faces: Vec<String> = Vec::new();
        let mut presence_users: Vec<String> = Vec::new();
        let mut y = 0.;
        let mut list = v_flex().w_full().pb(px(12.));
        let mut skipped_height = 0.;
        let mut others_end = None;
        let mut cursor_spot = None;
        let compact = !self
            .state
            .read(cx)
            .directory
            .section_settings
            .enabled(ChatSection::MessagePreviews);
        let row_height = chat_row_height(compact);
        let directory_state = self.state.clone();
        if drafting {
            list = list.child(self.draft_row(cx));
            y += ROW_HEIGHT;
        }
        if !self.chat_filter.is_active()
            && let Some((quick_views, quick_height)) = self.quick_views_section(cx)
        {
            list = list.child(quick_views);
            cursor_spot = cursor.and_then(|cursor| self.quick_view_spot(cursor, y, cx));
            y += quick_height;
        }
        let org_icons: Vec<String> = sections
            .iter()
            .filter_map(|section| section.emoji.clone())
            .filter(|key| chatsvc::custom_emoji(key).is_some())
            .collect();
        if !org_icons.is_empty() {
            let app = self.state.clone();
            cx.defer(move |cx| {
                app.update(cx, |state, cx| {
                    state.request_custom_emoji_images(&org_icons, cx)
                })
            });
        }
        let presence_now = std::time::Instant::now();
        let header_height = SECTION_GAP + SECTION_HEIGHT;
        for (section, section_menu) in sections.iter().zip(section_menus) {
            let cursor = (cursor.filter(|cursor| cursor.group == section.id)).map(|at| &at.row);
            if cursor == Some(&Row::Section) {
                cursor_spot = Some((y + SECTION_GAP, SECTION_HEIGHT));
            }
            if is_drawn(y, header_height, cursor_spot) {
                list = with_spacer(list, &mut skipped_height);
                list = list.child(self.section_header(section, section_menu.clone(), cx));
            } else {
                skipped_height += header_height;
            }
            y += header_height;
            if section.collapsed {
                continue;
            }
            if let Some(Row::Conversation(selection)) = cursor {
                let id = selection.conversation_id();
                let at = section.items.iter().position(|item| item.id == id);
                cursor_spot = at.map(|at| (y + at as f32 * row_height, row_height));
            }
            let items_height = section.items.len() as f32 * row_height;
            if !is_drawn(y, items_height, cursor_spot) {
                skipped_height += items_height;
                y += items_height;
            } else {
                for item in &section.items {
                    let on_screen = is_drawn(y, row_height, cursor_spot);
                    if on_screen && let Some(team_id) = item.team_id.as_deref() {
                        list = with_spacer(list, &mut skipped_height);
                        let is_selected = matches!(
                            selected.as_ref(),
                            Some(Selection::Channel(id)) if id == &item.id
                        );
                        let state = directory_state.read(cx);
                        let row = state
                            .sidebar
                            .teams
                            .iter()
                            .find(|entry| entry.team.id == team_id)
                            .and_then(|entry| {
                                let channel = entry.channels.iter().find(|c| c.id == item.id)?;
                                let avatar_key = team_avatar_key(team_id);
                                let photo = state.directory.avatar(&avatar_key);
                                if state.directory.needs_avatar(&avatar_key) {
                                    faces.push(avatar_key);
                                }
                                Some(self.channel_row(
                                    &section.id,
                                    &item.id,
                                    entry,
                                    channel,
                                    is_selected,
                                    state.running_meeting(&channel.id).is_some(),
                                    photo,
                                    row_height,
                                    compact,
                                ))
                            });
                        let row = row.map(|row| self.with_channel_drop_zone(row, item, cx));
                        list = list.child(
                            row.unwrap_or_else(|| div().h(px(row_height)).into_any_element()),
                        );
                    } else if on_screen {
                        list = with_spacer(list, &mut skipped_height);
                        let is_selected = matches!(
                            selected.as_ref(),
                            Some(Selection::Chat(id)) if id == &item.id
                        );
                        let state = directory_state.read(cx);
                        let directory = &state.directory;
                        let pushed = state.presence_pushed();
                        collect_missing_faces(&item.avatar, directory, &mut faces);
                        if let Some(user_id) = item.presence_user.as_deref()
                            && directory.needs_presence(user_id, presence_now, pushed)
                        {
                            presence_users.push(user_id.to_owned());
                        }
                        let local_preview =
                            state.local_previews.get(&item.id).filter(|_| !is_selected);
                        list = list.child(self.chat_row(
                            &section.id,
                            item,
                            is_selected,
                            compact,
                            local_preview,
                            proposal_agents.get(&item.id).copied(),
                            directory,
                            cx,
                        ));
                    } else {
                        skipped_height += row_height;
                    }
                    y += row_height;
                }
            }
            // A list of unread chats is short: its end says nothing about how far the user scrolled.
            if section.kind == SectionKind::Others
                && (!section.unread_only || section.list_expanded)
            {
                others_end = Some(y);
            }
            if section.hidden_count > 0 || section.list_expanded {
                if cursor == Some(&Row::More) {
                    cursor_spot = Some((y, SEE_MORE_HEIGHT));
                }
                if is_drawn(y, SEE_MORE_HEIGHT, cursor_spot) {
                    list = with_spacer(list, &mut skipped_height);
                    list = list.child(self.see_more_row(section, cx));
                } else {
                    skipped_height += SEE_MORE_HEIGHT;
                }
                y += SEE_MORE_HEIGHT;
            }
            if section.show_empty_hint {
                if is_drawn(y, HINT_HEIGHT, None) {
                    list = with_spacer(list, &mut skipped_height);
                    list = list.child(
                        div()
                            .ml(px(16.))
                            .mr(px(16.))
                            .h(px(HINT_HEIGHT))
                            .flex()
                            .items_center()
                            .text_size(theme::text_small())
                            .italic()
                            .text_color(theme::text_faint())
                            .child(empty_folder_hint()),
                    );
                } else {
                    skipped_height += HINT_HEIGHT;
                }
                y += HINT_HEIGHT;
            }
        }
        let (has_older, loading_older) = self.state.read(cx).older_chats();
        let previous = self.older_chats_seen.replace((has_older, loading_older));
        if older_chats_trigger_resets(previous, (has_older, loading_older)) {
            self.older_chats_trigger_top.set(None);
        }
        if has_older
            && wants_older_chats(
                others_end,
                top + height * 2.,
                top,
                self.older_chats_trigger_top.get(),
                loading_older,
            )
        {
            self.older_chats_trigger_top.set(Some(top));
            let state = self.state.clone();
            cx.defer(move |cx| state.read(cx).request_older_chats());
        }
        if loading_older {
            y += SEE_MORE_HEIGHT;
            list = with_spacer(list, &mut skipped_height);
            list = list.child(
                div()
                    .pl(px(16. + AVATAR_SIZE + 12.))
                    .h(px(SEE_MORE_HEIGHT))
                    .flex()
                    .items_center()
                    .text_size(theme::text_small())
                    .italic()
                    .text_color(theme::text_faint())
                    .child(tr("sidebar.loading_older")),
            );
        }
        list = with_spacer(list, &mut skipped_height);
        self.request_lazy_data(faces, presence_users, cx);
        let mut has_channels = false;
        if let Some(filter) = self.combined_channel_filter(cx) {
            let mut band = ChannelWindow {
                from: visible_from,
                to: visible_to,
                y,
                skipped: 0.,
                list,
                cursor: cursor.cloned(),
                cursor_spot,
            };
            has_channels = self.append_channels(&mut band, true, &filter, cx);
            list = with_spacer(band.list, &mut band.skipped);
            cursor_spot = band.cursor_spot;
        }
        let selected_chat_id = self.selected_chat_id(cx);
        if self.chat_filter.is_active()
            && !has_channels
            && has_no_matches(sections, selected_chat_id.as_deref())
        {
            list = list.child(self.filter_empty_state(cx));
        }
        drop(cached);
        self.cursor_lost
            .set(cursor.is_some() && cursor_spot.is_none());
        let list = self.with_cursor_ring(list, cursor_spot, &self.chats_scroll, cx);
        let scroll_area =
            self.takes_list_keys(cursor.is_some(), cx)
                .id("chats-scroll")
                .role(Role::Tree)
                .aria_label(self.tab.title())
                .flex_1()
                .min_h_0()
                .overflow_y_scrollbar()
                .track_scroll(&self.chats_scroll)
                .on_scroll_wheel(cx.listener(|this, _: &ScrollWheelEvent, _, cx| {
                    this.forget_chat_drop_on_scroll(cx)
                }))
                .child(list);
        with_top_edge(scroll_area, &self.chats_scroll, SIDEBAR_SCROLL_DIVIDER).into_any_element()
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
        let state = self.state.clone();
        cx.defer(move |cx| {
            state.update(cx, |state, cx| {
                state.request_avatars(faces, cx);
                state.request_presence(presence_users, cx);
            });
        });
    }

    fn channel_row(
        &self,
        group: &str,
        channel_id: &str,
        entry: &SidebarTeam,
        channel: &ChannelRecord,
        selected: bool,
        live: bool,
        team_photo: Option<&AvatarState>,
        height: f32,
        compact: bool,
    ) -> AnyElement {
        let team = &entry.team;
        let unread = channel_shows_unread(entry, channel);
        let notifications = entry.channel_notifications(channel_id);
        let badge = channel_badge(entry, channel_id);
        let name_style = channel_name_style(unread, true, selected);
        let state = self.state.clone();
        let menu_state = self.state.clone();
        let menu_channel_id = channel_id.to_owned();
        let selection = Selection::Channel(channel_id.to_owned());
        let time = channel_activity(channel);
        let team_name = (!compact).then_some(team.name.as_str());
        let label = channel_label(
            channel,
            team_name,
            unread,
            badge,
            notifications.level,
            live,
            time.clone(),
        );
        h_flex()
            .id(SharedString::from(format!("pinned-{channel_id}")))
            .tree_row(ROW_LEVEL, label)
            .cursor_here(self.cursor_on_conversation(group, channel_id))
            .aria_selected(selected)
            .debug_selector(|| channel_row_selector(channel_id))
            .mx(px(6.))
            .h(px(height))
            .px(px(10.))
            .gap(px(12.))
            .items_center()
            .rounded(px(8.))
            .cursor_pointer()
            .when(selected, |row| {
                row.bg(theme::surface_raised()).contrast_outline()
            })
            .when(!selected, |row| row.hover(|row| row.bg(theme::row_hover())))
            .child(if compact {
                team_avatar(team_photo, &team.name, &team.id, 20., 5.)
            } else {
                team_avatar(team_photo, &team.name, &team.id, 28., 7.)
            })
            .child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .gap(px(1.))
                    .child(
                        h_flex()
                            .gap(px(8.))
                            .items_baseline()
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .truncate()
                                    .text_size(theme::text_label())
                                    .font_weight(name_weight(name_style))
                                    .text_color(name_color(name_style))
                                    .child(emoji_label(
                                        channel.name.clone().into(),
                                        name_weight(name_style),
                                        name_color(name_style),
                                    )),
                            )
                            .children(notification_badge(notifications.level))
                            .child(
                                div()
                                    .flex_none()
                                    .text_size(theme::text_caption())
                                    .text_color(if unread {
                                        theme::accent_text()
                                    } else {
                                        theme::text_muted()
                                    })
                                    .child(time),
                            )
                            // A compact row has one line, like a compact chat row.
                            .when(compact, |line| line.children(badge.map(mention_badge))),
                    )
                    .when(!compact, |lines| {
                        lines.child(
                            h_flex()
                                .gap(px(8.))
                                .items_center()
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .truncate()
                                        .text_size(theme::text_small())
                                        .text_color(theme::text_muted())
                                        .child(team.name.clone()),
                                )
                                .children(badge.map(mention_badge)),
                        )
                    }),
            )
            .when(live, |row| row.child(live_camera()))
            .on_press(move |_, _, cx| {
                let channel_id = selection.conversation_id();
                state.update(cx, |state, cx| {
                    state.select_channel_from_sidebar(channel_id, cx)
                });
            })
            .context_menu(move |popup, window, cx| {
                channel_menu(
                    popup,
                    window,
                    cx,
                    menu_state.clone(),
                    &menu_channel_id,
                    notifications,
                )
            })
            .into_any_element()
    }

    /// The channels in the chat list, all closed at once. A filter looks into them anyway.
    fn teams_section_collapsed(&self, cx: &App) -> bool {
        !self.chat_filter.is_active() && self.state.read(cx).collapsed.contains(TEAMS_SECTION_ID)
    }

    /// Closed, it tells what the rows of closed teams would tell.
    fn teams_section_header(
        &self,
        teams: &[SidebarTeam],
        live: bool,
        collapsed: bool,
    ) -> impl IntoElement {
        let badge = teams_badge(teams).filter(|_| collapsed);
        let (color, unread) = if collapsed && teams_have_unread(teams) {
            (theme::text(), Unread::Dot)
        } else {
            (theme::text_soft(), Unread::None)
        };
        let state = self.state.clone();
        let name = tr("settings.notifications.teams_channels");
        let label = group_label(&name, !collapsed, unread, badge, live);
        section_head(TEAMS_SECTION_ID, name, collapsed, color)
            .tree_row(SECTION_LEVEL, label)
            .cursor_here(self.cursor_on(TEAMS_SECTION_ID, &Row::Section))
            .children(badge.map(mention_badge))
            .when(live, |header| header.child(live_camera()))
            .on_toggle(
                Fold::new(!collapsed),
                section_open(&self.state, TEAMS_SECTION_ID),
                move |_, _, cx| {
                    state.update(cx, |state, cx| state.toggle_collapsed(TEAMS_SECTION_ID, cx))
                },
            )
    }

    fn plain_header(&self, group: &str, label: String, live: bool) -> impl IntoElement {
        div()
            .id(SharedString::from(format!("header-{label}")))
            .tree_row(SECTION_LEVEL, joined([label.clone(), live_words(live)]))
            .cursor_here(self.cursor_on(group, &Row::Section))
            .h(px(SECTION_HEIGHT))
            .mt(px(SECTION_GAP))
            .px(px(16.))
            .flex()
            .items_center()
            .text_size(theme::text_small())
            .font_weight(FontWeight::SEMIBOLD)
            .text_color(theme::text_soft())
            .child(div().flex_1().min_w_0().truncate().child(label))
            .when(live, |row| row.child(live_camera()))
    }

    fn team_block(
        &self,
        band: &mut ChannelWindow,
        entry: &SidebarTeam,
        hoisted_only: bool,
        filtering: bool,
        selected: Option<&Selection>,
        state: &AppState,
        team_keys: &mut Vec<String>,
        view: &Entity<Self>,
    ) {
        let directory = &state.directory;
        let team_id = &entry.team.id;
        let fold = Fold::held_open(team_expanded(team_id, &self.collapsed_teams), filtering);
        let expanded = fold.is_open();
        let revealed = self.revealed_channel_teams.contains(team_id);
        let total_height = team_block_height(entry, expanded, hoisted_only, revealed, selected);
        let group = team_group(team_id, hoisted_only);
        let holds_cursor = (band.cursor.as_ref()).is_some_and(|cursor| cursor.group == group);
        if !holds_cursor && (band.y >= band.to || band.y + total_height <= band.from) {
            band.y += total_height;
            band.skipped += total_height;
            return;
        }
        band.mark(TEAM_ROW_HEIGHT, |at| {
            at.group == group && matches!(at.row, Row::Team(_))
        });
        band.place_with(TEAM_ROW_HEIGHT, || {
            let avatar_key = team_avatar_key(team_id);
            let team_photo = directory.avatar(&avatar_key);
            if directory.needs_avatar(&avatar_key) {
                team_keys.push(avatar_key);
            }
            let name_style = team_name_style(entry, expanded);
            let badge = team_badge(entry, expanded);
            let live = !expanded
                && entry
                    .channels
                    .iter()
                    .any(|channel| state.running_meeting(&channel.id).is_some());
            let unread = if name_style.highlighted {
                Unread::Dot
            } else {
                Unread::None
            };
            let label = group_label(&entry.team.name, expanded, unread, badge, live);
            let toggle_id = team_id.clone();
            let toggle_view = view.clone();
            let (open_view, open_id) = (view.clone(), team_id.clone());
            let is_open =
                move |cx: &App| team_expanded(&open_id, &open_view.read(cx).collapsed_teams);
            let (team_menu_state, team_menu_id) = (self.state.clone(), team_id.clone());
            let team_menu_flags = menu_state_of_team(state, entry);
            h_flex()
                .id(SharedString::from(format!(
                    "{}team-{team_id}",
                    id_prefix(hoisted_only)
                )))
                .tree_row(ROW_LEVEL, label)
                .cursor_here(self.cursor_on(&group, &Row::Team(team_id.clone())))
                .debug_selector(|| TEAM_ROW_TAG.into())
                .mx(px(6.))
                .h(px(TEAM_ROW_HEIGHT))
                .flex_none()
                .px(px(10.))
                .gap(px(8.))
                .items_center()
                .rounded(px(8.))
                .cursor_pointer()
                .hover(|row| row.bg(theme::row_hover()))
                .child(icon(
                    if expanded {
                        IconName::ChevronDown
                    } else {
                        IconName::ChevronRight
                    },
                    14.,
                    theme::text_muted(),
                ))
                .child(team_avatar(
                    team_photo,
                    &entry.team.name,
                    &entry.team.id,
                    TEAM_ICON_SIZE,
                    TEAM_ICON_RADIUS,
                ))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .text_size(theme::text_label())
                        .font_weight(name_weight(name_style))
                        .text_color(name_color(name_style))
                        .child(emoji_label(
                            entry.team.name.clone().into(),
                            name_weight(name_style),
                            name_color(name_style),
                        )),
                )
                .children(badge.map(mention_badge))
                .when(live, |row| row.child(live_camera()))
                .on_toggle(fold, is_open, move |_, _, cx| {
                    toggle_view.update(cx, |this, cx| this.toggle_team(&toggle_id, cx));
                })
                .context_menu(move |popup, _, _| {
                    team_menu(
                        popup,
                        team_menu_state.clone(),
                        &team_menu_id,
                        team_menu_flags,
                    )
                })
        });
        if !expanded {
            return;
        }
        // A channel listed under several teams is highlighted in one of them.
        let shown_in = match selected {
            Some(Selection::Channel(id)) => {
                (state.channel_team(id)).map(|team| team.team.id == entry.team.id)
            }
            _ => None,
        };
        let is_selected = |channel: &ChannelRecord| {
            shown_in != Some(false)
                && matches!(selected, Some(Selection::Channel(id)) if id == &channel.id)
        };
        let rows = team_channel_rows(entry, hoisted_only, revealed, is_selected);
        for channel in &rows.shown {
            band.mark_channel(&group, &channel.id, CHANNEL_ROW_HEIGHT);
            band.place_with(CHANNEL_ROW_HEIGHT, || {
                let selected_row = is_selected(channel);
                self.team_channel_row(
                    &group,
                    channel,
                    hoisted_only,
                    state.running_meeting(&channel.id).is_some(),
                    selected_row,
                    channel_name_style(
                        channel_shows_unread(entry, channel),
                        channel_shown(entry, &channel.id),
                        selected_row,
                    ),
                    entry.channel_notifications(&channel.id),
                    channel_badge(entry, &channel.id),
                )
            });
        }
        if rows.hidden_count == 0 {
            return;
        }
        for channel in rows.revealed {
            band.mark_channel(&group, &channel.id, CHANNEL_ROW_HEIGHT);
            band.place_with(CHANNEL_ROW_HEIGHT, || {
                self.team_channel_row(
                    &group,
                    channel,
                    hoisted_only,
                    state.running_meeting(&channel.id).is_some(),
                    false,
                    channel_name_style(channel_shows_unread(entry, channel), false, false),
                    entry.channel_notifications(&channel.id),
                    channel_badge(entry, &channel.id),
                )
            });
        }
        band.mark(CHANNEL_ROW_HEIGHT, |at| {
            at.group == group && matches!(at.row, Row::AllChannels(_))
        });
        band.place_with(CHANNEL_ROW_HEIGHT, || {
            let toggle_id = team_id.clone();
            let toggle_view = view.clone();
            self.see_all_channels_row(
                SharedString::from(format!("hidden-channels-{team_id}")),
                self.cursor_on(&group, &Row::AllChannels(team_id.clone())),
                revealed,
                move |_, _, cx| {
                    toggle_view.update(cx, |this, cx| {
                        if !this.revealed_channel_teams.remove(&toggle_id) {
                            this.revealed_channel_teams.insert(toggle_id.clone());
                        }
                        cx.notify();
                    });
                },
            )
        });
    }

    fn see_all_channels_row(
        &self,
        id: SharedString,
        has_cursor: bool,
        open: bool,
        on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
    ) -> impl IntoElement {
        let label = if open {
            tr("sidebar.see_fewer_channels")
        } else {
            tr("sidebar.see_all_channels")
        };
        h_flex()
            .id(id)
            .debug_selector(|| SEE_ALL_CHANNELS_TAG.into())
            .role(Role::Button)
            .aria_label(label.clone())
            .cursor_here(has_cursor)
            .mx(px(6.))
            .h(px(CHANNEL_ROW_HEIGHT))
            .flex_none()
            .pl(px(CHANNEL_INDENT))
            .pr(px(10.))
            .items_center()
            .rounded(px(8.))
            .cursor_pointer()
            .hover(|row| row.bg(theme::row_hover()))
            .text_size(theme::text_label())
            .text_color(theme::accent_text())
            .child(label)
            .on_press(on_click)
    }

    fn reveal_row(
        &self,
        id: SharedString,
        label: String,
        fold: Fold,
        indent: f32,
        is_open: impl Fn(&App) -> bool + 'static,
        on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
    ) -> impl IntoElement {
        let open = fold.is_open();
        let spoken = group_label(&label, open, Unread::None, None, false);
        h_flex()
            .id(id)
            .tree_row(ROW_LEVEL, spoken)
            .cursor_here(self.cursor_on(TEAMS_SECTION_ID, &Row::HiddenTeams))
            .mx(px(6.))
            .h(px(REVEAL_ROW_HEIGHT))
            .flex_none()
            .pl(px(indent))
            .pr(px(10.))
            .gap(px(8.))
            .items_center()
            .rounded(px(8.))
            .cursor_pointer()
            .hover(|row| row.bg(theme::row_hover()))
            .child(icon(
                if open {
                    IconName::ChevronDown
                } else {
                    IconName::ChevronRight
                },
                12.,
                theme::text_faint(),
            ))
            .child(
                div()
                    .text_size(theme::text_small())
                    .text_color(theme::text_muted())
                    .child(label),
            )
            .on_toggle(fold, is_open, on_click)
    }

    fn team_channel_row(
        &self,
        group: &str,
        channel: &ChannelRecord,
        hoisted: bool,
        live: bool,
        is_selected: bool,
        name_style: NameStyle,
        notifications: ChannelNotifications,
        badge: Option<MentionBadge>,
    ) -> impl IntoElement {
        let state = self.state.clone();
        let menu_state = self.state.clone();
        let menu_channel_id = channel.id.clone();
        let selection = Selection::Channel(channel.id.clone());
        let team_id = channel.team_id.clone();
        let time = channel_activity(channel);
        let label = channel_label(
            channel,
            None,
            name_style.highlighted,
            badge,
            notifications.level,
            live,
            time.clone(),
        );
        h_flex()
            .id(SharedString::from(format!(
                "{}channel-{}-{}",
                id_prefix(hoisted),
                channel.team_id,
                channel.id
            )))
            .tree_row(CHANNEL_LEVEL, label)
            .cursor_here(self.cursor_on_conversation(group, &channel.id))
            .aria_selected(is_selected)
            .debug_selector(|| CHANNEL_ROW_TAG.into())
            .mx(px(6.))
            .h(px(CHANNEL_ROW_HEIGHT))
            .flex_none()
            .pl(px(CHANNEL_INDENT))
            .pr(px(10.))
            .gap(px(8.))
            .items_center()
            .rounded(px(8.))
            .cursor_pointer()
            .when(is_selected, |row| row.bg(theme::surface_raised()))
            .when(!is_selected, |row| {
                row.hover(|row| row.bg(theme::row_hover()))
            })
            .child(
                h_flex()
                    .flex_1()
                    .min_w_0()
                    .gap(px(4.))
                    .items_center()
                    .child(
                        div()
                            .min_w_0()
                            .truncate()
                            .text_size(theme::text_label())
                            .font_weight(name_weight(name_style))
                            .text_color(name_color(name_style))
                            .child(emoji_label(
                                channel.name.clone().into(),
                                name_weight(name_style),
                                name_color(name_style),
                            )),
                    )
                    .when(is_private_channel(channel), |name| {
                        name.child(div().flex_none().child(symbol(
                            "lock",
                            14.,
                            theme::text_muted(),
                        )))
                    })
                    .when(is_shared_channel(channel), |name| {
                        name.child(div().flex_none().child(symbol(
                            "shared_channel",
                            14.,
                            theme::text_muted(),
                        )))
                    }),
            )
            .children(notification_badge(notifications.level))
            .child(
                div()
                    .flex_none()
                    .text_size(theme::text_caption())
                    .text_color(theme::text_muted())
                    .child(time),
            )
            .children(badge.map(mention_badge))
            .when(live, |row| row.child(live_camera()))
            .on_press(move |_, _, cx| {
                let channel_id = selection.conversation_id();
                state.update(cx, |state, cx| {
                    state.select_channel_in_team(channel_id, &team_id, cx)
                });
            })
            .context_menu(move |popup, window, cx| {
                channel_menu(
                    popup,
                    window,
                    cx,
                    menu_state.clone(),
                    &menu_channel_id,
                    notifications,
                )
            })
    }

    fn collapse_all_teams(&mut self, cx: &mut Context<Self>) {
        let teams = &self.state.read(cx).sidebar.teams;
        self.collapsed_teams
            .extend(teams.iter().map(|entry| entry.team.id.clone()));
        save_collapsed_teams(&self.state.read(cx).store, &self.collapsed_teams);
        cx.notify();
    }

    fn expand_all_teams(&mut self, cx: &mut Context<Self>) {
        let teams = &self.state.read(cx).sidebar.teams;
        for entry in teams {
            self.collapsed_teams.remove(&entry.team.id);
        }
        save_collapsed_teams(&self.state.read(cx).store, &self.collapsed_teams);
        cx.notify();
    }

    fn channels_body(
        &self,
        window_height: f32,
        cursor: Option<&Place>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let top = -f32::from(scroll_offset(&self.channels_scroll).y);
        let measured: f32 = f32::from(self.channels_scroll.bounds().size.height);
        let height = if measured > 1. {
            measured
        } else {
            window_height.max(FALLBACK_VIEWPORT)
        };
        let mut band = ChannelWindow {
            from: top - VIEWPORT_MARGIN,
            to: top + height + VIEWPORT_MARGIN,
            y: 0.,
            skipped: 0.,
            list: v_flex().w_full().pb(px(12.)),
            cursor: cursor.cloned(),
            cursor_spot: None,
        };
        self.append_channels(&mut band, false, &self.channel_filter, cx);
        self.cursor_lost
            .set(cursor.is_some() && band.cursor_spot.is_none());
        let list = with_spacer(band.list, &mut band.skipped);
        let list = self.with_cursor_ring(list, band.cursor_spot, &self.channels_scroll, cx);
        let scroll_area = self
            .takes_list_keys(cursor.is_some(), cx)
            .id("channels-scroll")
            .role(Role::Tree)
            .aria_label(self.tab.title())
            .flex_1()
            .min_h_0()
            .overflow_y_scrollbar()
            .track_scroll(&self.channels_scroll)
            .child(list);
        with_top_edge(scroll_area, &self.channels_scroll, SIDEBAR_SCROLL_DIVIDER).into_any_element()
    }

    /// Adds the teams and channels below what `band` already holds. False when there are none.
    fn append_channels(
        &self,
        band: &mut ChannelWindow,
        combined: bool,
        filter: &ChannelFilter,
        cx: &mut Context<Self>,
    ) -> bool {
        let view = cx.entity();
        let filtering = filter.is_active();
        let collapsed = combined && self.teams_section_collapsed(cx);
        let mut team_keys = Vec::new();
        let has_teams = {
            let state = self.state.read(cx);
            let filtered_teams = filtering.then(|| filter.apply(&state.sidebar.teams));
            let teams: &[SidebarTeam] = filtered_teams.as_deref().unwrap_or(&state.sidebar.teams);
            if combined && filtering && teams.is_empty() {
                return false;
            }
            let pinned_ids: &[String] = if combined || filtering {
                &[]
            } else {
                &state.directory.pinned_channels
            };
            let selected = state.selection.as_ref().filter(|_| !state.new_chat);
            let directory = &state.directory;
            if !pinned_ids.is_empty() {
                if band.to <= 0. {
                    let mut pinned_count = 0usize;
                    for id in pinned_ids {
                        if teams
                            .iter()
                            .any(|entry| entry.channels.iter().any(|channel| &channel.id == id))
                        {
                            pinned_count += 1;
                        }
                    }
                    if pinned_count > 0 {
                        let pinned_height = SECTION_GAP
                            + SECTION_HEIGHT
                            + pinned_count as f32 * PINNED_CHANNEL_HEIGHT;
                        band.y += pinned_height;
                        band.skipped += pinned_height;
                    }
                } else {
                    let by_channel: HashMap<&str, (&SidebarTeam, &ChannelRecord)> = teams
                        .iter()
                        .flat_map(|entry| {
                            entry
                                .channels
                                .iter()
                                .map(move |channel| (channel.id.as_str(), (entry, channel)))
                        })
                        .collect();
                    let pinned: Vec<(&SidebarTeam, &ChannelRecord)> = pinned_ids
                        .iter()
                        .filter_map(|id| by_channel.get(id.as_str()).copied())
                        .collect();
                    if !pinned.is_empty() {
                        band.mark_section(PINNED_GROUP);
                        band.place_with(SECTION_GAP + SECTION_HEIGHT, || {
                            self.plain_header(PINNED_GROUP, tr("sidebar.pinned"), false)
                        });
                        for (entry, channel) in pinned {
                            band.mark_channel(PINNED_GROUP, &channel.id, PINNED_CHANNEL_HEIGHT);
                            band.place_with(PINNED_CHANNEL_HEIGHT, || {
                                let avatar_key = team_avatar_key(&entry.team.id);
                                let team_photo = directory.avatar(&avatar_key);
                                if directory.needs_avatar(&avatar_key) {
                                    team_keys.push(avatar_key);
                                }
                                let is_selected = matches!(
                                    selected,
                                    Some(Selection::Channel(id)) if id == &channel.id
                                );
                                self.channel_row(
                                    PINNED_GROUP,
                                    &channel.id,
                                    entry,
                                    channel,
                                    is_selected,
                                    state.running_meeting(&channel.id).is_some(),
                                    team_photo,
                                    PINNED_CHANNEL_HEIGHT,
                                    false,
                                )
                            });
                        }
                    }
                }
            }
            band.mark_section(TEAMS_SECTION_ID);
            band.place_with(SECTION_GAP + SECTION_HEIGHT, || {
                let live = teams
                    .iter()
                    .flat_map(|team| &team.channels)
                    .any(|channel| state.running_meeting(&channel.id).is_some());
                // Alone in its tab, or filtered, the list has nothing to close.
                if combined && !self.chat_filter.is_active() {
                    self.teams_section_header(teams, live, collapsed)
                        .into_any_element()
                } else {
                    let label = tr("settings.notifications.teams_channels");
                    self.plain_header(TEAMS_SECTION_ID, label, live)
                        .into_any_element()
                }
            });
            if collapsed {
                return !teams.is_empty();
            }
            let hidden_teams: Vec<&SidebarTeam> =
                teams.iter().filter(|entry| entry.hidden).collect();
            for entry in teams
                .iter()
                .filter(|entry| !entry.hidden || team_hoisted(entry))
            {
                self.team_block(
                    band,
                    entry,
                    entry.hidden,
                    filtering,
                    selected,
                    state,
                    &mut team_keys,
                    &view,
                );
            }
            if !hidden_teams.is_empty() {
                let holds_selection = hidden_teams.iter().any(|entry| team_holds(entry, selected));
                let fold = Fold::held_open(self.hidden_teams_open, holds_selection);
                band.mark(REVEAL_ROW_HEIGHT, |at| at.row == Row::HiddenTeams);
                band.place_with(REVEAL_ROW_HEIGHT, || {
                    let (open_view, toggle_view) = (view.clone(), view.clone());
                    self.reveal_row(
                        "hidden-teams".into(),
                        format!("{} ({})", tr("sidebar.hidden_teams"), hidden_teams.len()),
                        fold,
                        10.,
                        move |cx| open_view.read(cx).hidden_teams_open,
                        move |_, _, cx| {
                            toggle_view.update(cx, |this, cx| {
                                this.hidden_teams_open = !this.hidden_teams_open;
                                cx.notify();
                            });
                        },
                    )
                });
                if fold.is_open() {
                    for entry in hidden_teams {
                        self.team_block(
                            band,
                            entry,
                            false,
                            filtering,
                            selected,
                            state,
                            &mut team_keys,
                            &view,
                        );
                    }
                }
            }
            !teams.is_empty()
        };
        self.request_lazy_data(team_keys, Vec::new(), cx);
        has_teams
    }
}

/// The header of a section that is no chat folder: nothing can be dropped on it.
fn section_head(id: &'static str, label: String, collapsed: bool, color: Hsla) -> Stateful<Div> {
    h_flex()
        .id(id)
        .debug_selector(|| section_header_selector(id))
        .h(px(SECTION_HEIGHT))
        .flex_none()
        .mt(px(SECTION_GAP))
        .mx(px(6.))
        .px(px(10.))
        .gap(px(6.))
        .items_center()
        .rounded(px(6.))
        .cursor_pointer()
        .hover(|header| header.bg(theme::row_hover()))
        .child(icon(
            if collapsed {
                IconName::ChevronRight
            } else {
                IconName::ChevronDown
            },
            12.,
            theme::text_muted(),
        ))
        .child(
            div()
                .flex_1()
                .min_w_0()
                .truncate()
                .text_size(theme::text_small())
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(color)
                .child(label),
        )
}

fn name_weight(style: NameStyle) -> FontWeight {
    match style.weight {
        NameWeight::Regular => FontWeight::NORMAL,
        NameWeight::Semibold => FontWeight::SEMIBOLD,
        NameWeight::Bold => FontWeight::BOLD,
    }
}

fn name_color(style: NameStyle) -> Hsla {
    if style.highlighted {
        theme::text()
    } else {
        theme::text_muted()
    }
}

/// Teams chat list: red Important / AlertUrgent glyph while the last unread message is marked.
fn importance_marker(importance: MessageImportance) -> Option<Icon> {
    let name = match importance {
        MessageImportance::Normal => return None,
        MessageImportance::High => "priority_high",
        MessageImportance::Urgent => "notification_important_fill",
    };
    Some(symbol(name, IMPORTANCE_MARKER_SIZE, theme::red()))
}

fn mention_badge(badge: MentionBadge) -> AnyElement {
    match badge {
        MentionBadge::Count(count) => count_badge(count, false).into_any_element(),
        MentionBadge::Channel => {
            icon(IconName::Hash, MENTION_ICON_SIZE, theme::accent_text()).into_any_element()
        }
        MentionBadge::Team => {
            icon(IconName::Users, MENTION_ICON_SIZE, theme::accent_text()).into_any_element()
        }
    }
}

fn live_camera() -> impl IntoElement {
    symbol("meeting_live", 15., theme::accent_text())
}

fn notification_badge(level: ChannelNotificationLevel) -> Option<impl IntoElement> {
    let name = match level {
        ChannelNotificationLevel::BannerAndFeed => IconName::Bell,
        ChannelNotificationLevel::Off => IconName::BellOff,
        ChannelNotificationLevel::Feed => return None,
    };
    Some(icon(name, NOTIFICATION_ICON_SIZE, theme::text_muted()))
}

pub(super) fn menu_state_of_team(state: &AppState, entry: &SidebarTeam) -> TeamMenuState {
    TeamMenuState {
        hidden: entry.hidden,
        can_add_channel: entry.rights.add_channel,
        can_leave: entry.rights.leave,
        tags_off: !state.offers_tags(),
        owner: state.owner_menu(&entry.team.id),
    }
}

pub(super) fn team_menu(
    popup: PopupMenu,
    state: Entity<AppState>,
    team_id: &str,
    flags: TeamMenuState,
) -> PopupMenu {
    let mut popup = popup;
    for entry in team_menu_entries(flags) {
        let MenuEntry::Item(item) = entry else {
            popup = popup.separator();
            continue;
        };
        let (action_state, action_id) = (state.clone(), team_id.to_owned());
        popup = popup.item(
            PopupMenuItem::new(item.label())
                .icon(menu_icon(match item {
                    TeamMenuItem::AddChannel => IconName::Plus,
                    TeamMenuItem::Show => IconName::Eye,
                    TeamMenuItem::Hide => IconName::EyeOff,
                    TeamMenuItem::ManageTeam => IconName::Settings,
                    TeamMenuItem::ManageTags => IconName::Tag,
                    TeamMenuItem::CopyLink => IconName::Link,
                    TeamMenuItem::Leave => IconName::LogOut,
                    TeamMenuItem::Edit => IconName::Pencil,
                    TeamMenuItem::Archive => IconName::Archive,
                    TeamMenuItem::Restore => IconName::ArchiveRestore,
                    TeamMenuItem::Delete => IconName::Trash,
                }))
                .on_click(move |_, window, cx| {
                    if item == TeamMenuItem::AddChannel {
                        open_create_channel_dialog(action_state.clone(), &action_id, window, cx);
                        return;
                    }
                    if item == TeamMenuItem::Leave {
                        confirm_leave_team(action_state.clone(), &action_id, window, cx);
                        return;
                    }
                    if item == TeamMenuItem::Edit {
                        open_edit_team_dialog(action_state.clone(), &action_id, window, cx);
                        return;
                    }
                    if matches!(item, TeamMenuItem::Archive | TeamMenuItem::Delete) {
                        let delete = item == TeamMenuItem::Delete;
                        confirm_end_team(action_state.clone(), &action_id, delete, window, cx);
                        return;
                    }
                    action_state.update(cx, |state, cx| match item {
                        TeamMenuItem::AddChannel
                        | TeamMenuItem::Leave
                        | TeamMenuItem::Edit
                        | TeamMenuItem::Archive
                        | TeamMenuItem::Delete => {}
                        TeamMenuItem::Restore => {
                            state.change_team(&action_id, TeamChange::Restore, cx)
                        }
                        TeamMenuItem::Show => state.set_team_shown(&action_id, true, cx),
                        TeamMenuItem::Hide => state.set_team_shown(&action_id, false, cx),
                        TeamMenuItem::ManageTeam => state.open_manage_team(&action_id, cx),
                        TeamMenuItem::ManageTags => state.open_manage_tags(&action_id, cx),
                        TeamMenuItem::CopyLink => state.copy_team_link(&action_id, cx),
                    });
                }),
        );
    }
    popup
}

/// A hidden team with a mention is listed a second time above, so its rows need ids of their own.
fn id_prefix(hoisted: bool) -> &'static str {
    if hoisted { "hoisted-" } else { "" }
}

fn section_open(state: &Entity<AppState>, id: &str) -> impl Fn(&App) -> bool + 'static {
    let (state, id) = (state.clone(), id.to_owned());
    move |cx| !state.read(cx).collapsed.contains(&id)
}

fn team_expanded(team_id: &str, collapsed_teams: &HashSet<String>) -> bool {
    !collapsed_teams.contains(team_id)
}

fn load_collapsed_teams(store: &Store) -> HashSet<String> {
    store
        .meta(COLLAPSED_TEAMS_META_KEY)
        .ok()
        .flatten()
        .map(|value| parse_collapsed_teams(&value))
        .unwrap_or_default()
}

fn save_collapsed_teams(store: &Store, collapsed_teams: &HashSet<String>) {
    let _ = store.set_meta(
        COLLAPSED_TEAMS_META_KEY,
        &serialize_collapsed_teams(collapsed_teams),
    );
}

fn serialize_collapsed_teams(collapsed_teams: &HashSet<String>) -> String {
    let mut team_ids: Vec<&String> = collapsed_teams.iter().collect();
    team_ids.sort_unstable();
    serde_json::to_string(&team_ids).unwrap_or_default()
}

fn parse_collapsed_teams(value: &str) -> HashSet<String> {
    serde_json::from_str(value).unwrap_or_default()
}

fn team_holds(entry: &SidebarTeam, selected: Option<&Selection>) -> bool {
    entry
        .channels
        .iter()
        .any(|channel| selected == Some(&Selection::Channel(channel.id.clone())))
}

fn is_private_channel(channel: &ChannelRecord) -> bool {
    channel
        .membership_type
        .as_deref()
        .is_some_and(|membership| membership.eq_ignore_ascii_case(PRIVATE_MEMBERSHIP))
}

fn is_shared_channel(channel: &ChannelRecord) -> bool {
    channel
        .membership_type
        .as_deref()
        .is_some_and(|membership| membership.eq_ignore_ascii_case(SHARED_MEMBERSHIP))
}

fn channel_activity(channel: &ChannelRecord) -> String {
    channel
        .last_message_at
        .map(|time| {
            format::channel_time_label(
                time,
                Local::now().date_naive(),
                app_base::format::Zone::Local,
            )
        })
        .unwrap_or_default()
}

/// The row with the keyboard is drawn wherever it is: a screen reader is on it.
fn holds_spot(top: f32, height: f32, cursor_spot: Option<(f32, f32)>) -> bool {
    cursor_spot
        .is_some_and(|(spot, spot_height)| (top..top + height).contains(&(spot + spot_height / 2.)))
}

fn with_spacer(list: Div, skipped_height: &mut f32) -> Div {
    let height = std::mem::take(skipped_height);
    if height > 0. {
        list.child(div().h(px(height)).flex_none())
    } else {
        list
    }
}

fn team_block_height(
    entry: &SidebarTeam,
    expanded: bool,
    hoisted_only: bool,
    revealed: bool,
    selected: Option<&Selection>,
) -> f32 {
    if !expanded {
        return TEAM_ROW_HEIGHT;
    }
    let rows = if hoisted_only {
        entry
            .channels
            .iter()
            .filter(|channel| channel_hoisted(entry, &channel.id))
            .count()
    } else {
        let mut shown = 0usize;
        let mut hidden = 0usize;
        for channel in &entry.channels {
            let is_selected = matches!(selected, Some(Selection::Channel(id)) if id == &channel.id);
            if is_selected || channel_shown(entry, &channel.id) {
                shown += 1;
            } else {
                hidden += 1;
            }
        }
        shown
            + if hidden > 0 {
                1 + if revealed { hidden } else { 0 }
            } else {
                0
            }
    };
    TEAM_ROW_HEIGHT + rows as f32 * CHANNEL_ROW_HEIGHT
}

struct ChannelWindow {
    from: f32,
    to: f32,
    y: f32,
    skipped: f32,
    list: Div,
    cursor: Option<Place>,
    cursor_spot: Option<(f32, f32)>,
}

impl ChannelWindow {
    /// Called before a row is placed: remembers where it is when the keyboard's cursor is on it.
    fn mark(&mut self, height: f32, is_here: impl FnOnce(&Place) -> bool) {
        if self.cursor.as_ref().is_some_and(is_here) {
            self.cursor_spot = Some((self.y, height));
        }
    }

    fn mark_section(&mut self, id: &str) {
        let top = self.y;
        self.mark(SECTION_HEIGHT, |at| {
            at.group == id && at.row == Row::Section
        });
        if let Some(spot) = self.cursor_spot.as_mut().filter(|spot| spot.0 == top) {
            spot.0 += SECTION_GAP;
        }
    }

    fn mark_channel(&mut self, group: &str, channel_id: &str, height: f32) {
        self.mark(height, |at| {
            at.group == group && at.shows_conversation(channel_id)
        });
    }

    fn place_with<E: IntoElement>(&mut self, height: f32, build: impl FnOnce() -> E) {
        let start = self.y;
        self.y += height;
        let near = start < self.to && self.y > self.from;
        if near || holds_spot(start, height, self.cursor_spot) {
            let list = std::mem::replace(&mut self.list, div());
            let list = with_spacer(list, &mut self.skipped);
            self.list = list.child(build());
        } else {
            self.skipped += height;
        }
    }
}

/// The changes that belong to no chat.
const OWN_STATUS: &str = "";
const STATUS_CARD_MARGIN: f32 = 8.;

impl Render for SidebarView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.forget_ended_chat_drop(cx);
        let window_height = f32::from(window.viewport_size().height);
        let mut list = self.list_body(window_height, window, cx);
        if self.cursor_lost.take() {
            self.leave_the_row_that_went(cx);
            list = self.list_body(window_height, window, cx);
        }
        let body = match self.tab {
            SidebarTab::Activity => self.activity_panel.clone().into_any_element(),
            SidebarTab::Chats | SidebarTab::Channels => list,
            SidebarTab::Agents => match &self.agents_panel {
                Some(panel) => panel.clone().into_any_element(),
                None => div().into_any_element(),
            },
            SidebarTab::Calls | SidebarTab::Calendar | SidebarTab::Meet => div().into_any_element(),
        };
        let (sync_note, sync_line) = self.sync_parts(cx).unzip();
        let header = match self.tab {
            SidebarTab::Chats => Some(
                v_flex()
                    .relative()
                    .flex_none()
                    .child(
                        page_header_with_note(&self.tab.title(), sync_note)
                            .child(self.chat_list_menu_button(cx))
                            .child(self.filter_toggle_button(cx))
                            .child(
                                h_flex()
                                    .flex_none()
                                    .child(self.new_chat_button(cx))
                                    .child(self.new_items_button(cx)),
                            ),
                    )
                    .child(self.filter_bar(cx))
                    .children(sync_line),
            ),
            SidebarTab::Channels => Some(
                v_flex()
                    .flex_none()
                    .child(
                        page_header(&self.tab.title())
                            .child(self.channel_list_menu_button(cx))
                            .child(self.channel_filter_button(cx))
                            .child(self.new_channel_items_button(cx)),
                    )
                    .child(self.channel_filter_bar(cx)),
            ),
            SidebarTab::Agents => Some(page_header(&self.tab.title())),
            SidebarTab::Activity | SidebarTab::Calls | SidebarTab::Calendar | SidebarTab::Meet => {
                None
            }
        };
        v_flex()
            .debug_selector(|| "shell/islands/sidebar".into())
            .w_full()
            .h_full()
            .flex_none()
            .bg(theme::surface())
            .rounded(px(10.))
            .overflow_hidden()
            .children(header)
            .children(app_widgets::views::change_card::change_cards(
                &crate::agent_api::account_store(self.state.read(cx), cx),
                OWN_STATUS,
                (STATUS_CARD_MARGIN, STATUS_CARD_MARGIN),
                cx,
            ))
            .child(body)
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;

    use teams_core::FolderSort;

    use super::{
        QUICK_VIEWS, QuickView, drop_target, parse_collapsed_teams, quick_view_button_id,
        quick_view_selector, section_menu_targets, serialize_collapsed_teams, team_expanded,
        updates_section_icons,
    };
    use crate::app_state::AppEvent;
    use crate::data::{
        Directory, FAVORITES_PLACEHOLDER_ID, FolderInfo, FolderKind, PENDING_FOLDER_PREFIX,
    };
    use crate::sidebar_model::{Section, SectionKind};

    fn section(id: &str, kind: SectionKind) -> Section {
        Section {
            id: id.to_owned(),
            name: id.to_owned(),
            emoji: None,
            kind,
            collapsed: false,
            count: 0,
            unread_chats: 0,
            items: Vec::new(),
            hidden_count: 0,
            list_expanded: false,
            unread_only: false,
            show_empty_hint: false,
        }
    }

    #[test]
    fn a_section_icon_redraws_the_list_for_its_own_picture_and_the_engine() {
        let org_emoji = "party;0-demo-abc";
        let url = chatsvc::custom_emoji(org_emoji).unwrap().image_url();
        let with_icon = |emoji: &str| {
            let mut directory = Directory::default();
            directory.folders = vec![FolderInfo {
                id: "work".into(),
                name: "Work".into(),
                kind: FolderKind::UserCreated,
                expanded: None,
                sort: FolderSort::Custom,
                conversation_ids: Vec::new(),
                unread_only: false,
                emoji: Some(emoji.into()),
            }];
            directory
        };
        let (org, standard) = (with_icon(org_emoji), with_icon("launch"));
        let arrived = AppEvent::Images(vec!["other".into(), url]);
        assert!(updates_section_icons(&arrived, &org));
        assert!(!updates_section_icons(&arrived, &standard));
        assert!(!updates_section_icons(
            &AppEvent::Images(vec!["other".into()]),
            &org
        ));
        assert!(updates_section_icons(&AppEvent::EngineReady, &org));
        assert!(!updates_section_icons(&AppEvent::EngineReady, &standard));
    }

    #[test]
    fn pending_sections_take_no_dropped_chats() {
        let pending = format!("{PENDING_FOLDER_PREFIX}1");
        assert_eq!(drop_target(&section(&pending, SectionKind::Folder)), None);
        assert_eq!(
            drop_target(&section("work", SectionKind::Folder)),
            Some(Some("work".to_owned()))
        );
        assert_eq!(
            drop_target(&section("recent", SectionKind::Others)),
            Some(None)
        );
    }

    #[test]
    fn sort_is_offered_on_favorites_and_custom_sections_the_server_knows() {
        let folder = |id: &str, kind, sort| FolderInfo {
            id: id.to_owned(),
            name: id.to_owned(),
            kind,
            expanded: None,
            sort,
            unread_only: false,
            conversation_ids: Vec::new(),
            emoji: None,
        };
        let pending = format!("{PENDING_FOLDER_PREFIX}1");
        let mut directory = Directory::default();
        directory.folders = vec![
            folder("fav", FolderKind::Favorites, FolderSort::Custom),
            folder("work", FolderKind::UserCreated, FolderSort::MostRecent),
            folder(&pending, FolderKind::UserCreated, FolderSort::Custom),
            folder("recent", FolderKind::Recent, FolderSort::MostRecent),
        ];
        let sections = [
            section("fav", SectionKind::Favorites),
            section("work", SectionKind::Folder),
            section(&pending, SectionKind::Folder),
            section("recent", SectionKind::Others),
        ];
        let sorts: Vec<Option<FolderSort>> = section_menu_targets(&sections, &directory, false)
            .into_iter()
            .map(|target| target.sort)
            .collect();
        assert_eq!(
            sorts,
            [
                Some(FolderSort::Custom),
                Some(FolderSort::MostRecent),
                None,
                None
            ]
        );

        let mut placeholder = Directory::default();
        placeholder.folders = vec![folder(
            FAVORITES_PLACEHOLDER_ID,
            FolderKind::Favorites,
            FolderSort::Custom,
        )];
        let sections = [section(FAVORITES_PLACEHOLDER_ID, SectionKind::Favorites)];
        assert_eq!(
            section_menu_targets(&sections, &placeholder, false)[0].sort,
            None
        );
    }

    #[gpui_kit::test]
    fn the_filter_box_follows_the_language_and_keeps_its_text(cx: &mut gpui_kit::TestAppContext) {
        use app_base::ui_locale::LocalePreference;
        use gpui_kit::AppContext as _;

        use crate::activity_center::ActivityCenter;
        use crate::app_state::AppState;
        use crate::views::activity_panel::ActivityPanel;

        let _guard = crate::i18n::locale_test_lock();
        cx.update(gpui_kit::init);
        let store = std::sync::Arc::new(store::Store::open_in_memory().unwrap());
        let (_, cx) = cx.add_window_view(|_, _| gpui_kit::Empty);
        let input = cx.update(|window, cx| {
            let app = cx.new(|_| AppState::new(store.clone(), Default::default()));
            let activity = cx.new(|cx| ActivityCenter::new(app.clone(), window, cx));
            let panel = cx.new(|cx| ActivityPanel::new(app.clone(), activity, cx));
            let sidebar = cx.new(|cx| super::SidebarView::new(app, panel, None, cx));
            sidebar.update(cx, |sidebar, cx| {
                sidebar.toggle_filter_box(window, cx);
                sidebar.filter_input.clone().unwrap()
            })
        });
        cx.update(|window, cx| input.update(cx, |input, cx| input.set_value("mara", window, cx)));
        let mut shown_in = |language| {
            cx.update(|_, cx| {
                crate::active_locale::set_preference(LocalePreference::Fixed(language), &store, cx)
            });
            input.read_with(cx, |input, _| {
                assert_eq!(input.value().as_ref(), "mara");
                input.presentation().placeholder().to_string()
            })
        };
        assert_eq!(shown_in("de"), "Nach Person oder Chatname filtern");
        assert_ne!(shown_in("en"), "Nach Person oder Chatname filtern");
    }

    #[test]
    fn teams_start_expanded() {
        assert!(team_expanded("t1", &HashSet::new()));
    }

    #[test]
    fn collapsed_team_stays_closed() {
        let collapsed = HashSet::from(["t1".to_owned()]);
        assert!(!team_expanded("t1", &collapsed));
        assert!(team_expanded("t2", &collapsed));
    }

    #[test]
    fn collapsed_teams_round_trip_as_json() {
        let collapsed = HashSet::from(["b".to_owned(), "a".to_owned()]);
        let json = serialize_collapsed_teams(&collapsed);
        assert_eq!(json, r#"["a","b"]"#);
        assert_eq!(parse_collapsed_teams(&json), collapsed);
        assert!(parse_collapsed_teams("garbage").is_empty());
    }

    #[test]
    fn quick_views_have_one_keyed_shortcut_each() {
        let ids: Vec<String> = QUICK_VIEWS
            .iter()
            .map(|(view, _)| quick_view_button_id(*view).to_string())
            .collect();
        let mut unique = ids.clone();
        unique.sort();
        unique.dedup();
        assert_eq!(unique.len(), QUICK_VIEWS.len());
        for view in [
            QuickView::Mentions,
            QuickView::Drafts,
            QuickView::Saved,
            QuickView::Reminders,
        ] {
            assert!(ids.contains(&quick_view_button_id(view).to_string()));
            assert_eq!(quick_view_selector(view), format!("quick-view/{view:?}"));
        }
    }

    #[gpui_kit::test]
    fn the_drawn_list_follows_every_change_of_the_filter(cx: &mut gpui_kit::TestAppContext) {
        use crate::activity_center::ActivityCenter;
        use crate::app_state::{AppState, Selection};
        use crate::chat_filter::ChatFilterPill;
        use crate::views::activity_panel::ActivityPanel;
        use gpui_kit::AppContext as _;

        let _guard = crate::i18n::locale_test_lock();
        cx.update(gpui_kit::init);
        let store = std::sync::Arc::new(store::Store::open_in_memory().unwrap());
        let chat = |id: &str, kind: &str, unread| store::ChatRecord {
            id: id.into(),
            kind: kind.into(),
            title: id.into(),
            unread,
            last_message_at: Some(chrono::Utc::now() - chrono::Duration::days(20)),
            ..Default::default()
        };
        store
            .upsert_chats(&[
                chat("apple", "group", true),
                chat("banana", "group", false),
                chat("cherry", "meeting", true),
            ])
            .unwrap();
        let (_, cx) = cx.add_window_view(|_, _| gpui_kit::Empty);
        let (app, sidebar) = cx.update(|window, cx| {
            let app = cx.new(|_| AppState::new(store.clone(), Default::default()));
            let activity = cx.new(|cx| ActivityCenter::new(app.clone(), window, cx));
            let panel = cx.new(|cx| ActivityPanel::new(app.clone(), activity, cx));
            let sidebar = cx.new(|cx| super::SidebarView::new(app.clone(), panel, None, cx));
            app.update(cx, |state, cx| state.reload_sidebar(cx));
            (app, sidebar)
        });
        let drawn = |cx: &mut gpui_kit::VisualTestContext| {
            let mut ids: Vec<String> = cx.update(|window, cx| {
                sidebar.update(cx, |view, cx| {
                    drop(view.list_body(900., window, cx));
                    let cached = view.sections_cache.borrow();
                    let sections = &cached.as_ref().unwrap().sections;
                    assert_eq!(sections, &view.chat_sections(cx));
                    crate::sidebar_model::visible_chat_ids(sections)
                        .into_iter()
                        .map(str::to_owned)
                        .collect()
                })
            });
            ids.sort();
            ids.join(" ")
        };
        macro_rules! change {
            ($view:ident, $change:expr) => {
                cx.update(|_, cx| sidebar.update(cx, |$view, _| $change))
            };
        }
        assert_eq!(drawn(cx), "apple banana cherry");
        change!(view, view.chat_filter.toggle(ChatFilterPill::Unread));
        assert_eq!(drawn(cx), "apple cherry");
        change!(view, view.chat_filter.toggle(ChatFilterPill::Chats));
        assert_eq!(drawn(cx), "apple");
        cx.update(|_, cx| {
            app.update(cx, |state, _| {
                state.selection = Some(Selection::Chat("banana".into()))
            })
        });
        assert_eq!(drawn(cx), "apple banana");
        cx.update(|_, cx| {
            store
                .upsert_chats(&[chat("apricot", "group", true)])
                .unwrap();
            app.update(cx, |state, cx| {
                state.selection = None;
                state.reload_sidebar(cx);
            })
        });
        assert_eq!(drawn(cx), "apple apricot");
        change!(view, view.chat_filter.text = "apr".into());
        assert_eq!(drawn(cx), "apricot");
        let section = sidebar.read_with(cx, |view, _| view.section_ids.borrow()[0].clone());
        cx.update(|_, cx| app.update(cx, |state, cx| state.toggle_collapsed(&section, cx)));
        assert_eq!(drawn(cx), "");
        cx.update(|_, cx| app.update(cx, |state, cx| state.toggle_collapsed(&section, cx)));
        change!(view, view.chat_filter.clear());
        assert_eq!(drawn(cx), "apple apricot banana cherry");

        // The mentions come from the activity feed, not from the state of the chats.
        change!(view, view.chat_filter.toggle(ChatFilterPill::Mentions));
        assert_eq!(drawn(cx), "");
        let mut mention = teams_core::ActivityItem {
            message_id: "1".into(),
            activity_type: "mentionInChat".into(),
            source_thread_id: "banana".into(),
            timestamp_ms: 1,
            version_ms: 1,
            ..Default::default()
        };
        for (read, list) in [(false, "banana"), (true, "")] {
            mention.read_flag = read;
            let snapshot = teams_core::ActivitySnapshot {
                items: vec![mention.clone()],
                ..Default::default()
            };
            let feed = serde_json::to_string(&snapshot).unwrap();
            store.set_meta("activity_feed", &feed).unwrap();
            cx.update(|_, cx| app.update(cx, |_, cx| cx.emit(AppEvent::Activity)));
            assert_eq!(drawn(cx), list);
        }
        change!(view, view.chat_filter.clear());

        // `drawn` compares the time labels too.
        for locale in ["de-DE", "en-US"] {
            app_base::format::set_date_locale(Some(locale));
            assert_eq!(drawn(cx), "apple apricot banana cherry");
        }
        app_base::format::set_date_style(None);
    }
}
