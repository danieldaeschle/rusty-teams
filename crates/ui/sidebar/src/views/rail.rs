use gpui_kit::assets::IconName;
use gpui_kit::component::menu::{ContextMenuExt as _, PopupMenu, PopupMenuItem};
use gpui_kit::component::{tooltip::Tooltip, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::app_tile::app_outline;
use super::more_apps::{AppPicked, MoreApps};
use super::org_activity::OrgActivityBar;
use super::shortcuts::{keys_for_label, number_tabs};
use super::sidebar::spoken::unread_words;
use super::sidebar::{SidebarTab, SidebarView};
use super::widgets::{RAIL_BADGE, Unread, badge_pill, filled_icon, icon};
use crate::activity_center::ActivityCenter;
use crate::agents::{AgentRuns, runs_handle};
use crate::app_state::{AppEvent, AppState};
use crate::i18n::tr;
use crate::sidebar_model::{any_unread_channel, unread_chat_count};
use crate::theme;
use app_ui_kit::layout::{RAIL_ITEM_HEIGHT, RAIL_ITEM_WIDTH, RAIL_WIDTH};
use app_ui_kit::list_cursor::{RING_WIDTH, TabStop as _};
use app_ui_kit::spoken::{counted, joined};
use teams_core::BarApp;

const ITEM_GAP: f32 = 2.;
const ITEM_RADIUS: f32 = 8.;
const ICON_SIZE: f32 = 20.;
/// What a symbol fills of its `ICON_SIZE`. App outlines come without that margin.
const APP_ICON_SIZE: f32 = 17.;
/// The bar beside the open entry, as in Teams.
const OPEN_BAR: (f32, f32) = (4., 24.);
pub const RAIL_OPEN_BAR_TAG: &str = "shell/islands/rail/open-bar";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RailBadge {
    None,
    Count(u32),
    Dot,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct RailItem {
    tab: SidebarTab,
    label: String,
    shortcut_label: &'static str,
    icon: IconName,
    badge: RailBadge,
}

fn count_badge_for(count: usize) -> RailBadge {
    match count {
        0 => RailBadge::None,
        count => RailBadge::Count(count.min(u32::MAX as usize) as u32),
    }
}

fn rail_items(
    activity_unread: usize,
    unread_chats: usize,
    channel_dot: bool,
    calendar: bool,
    show_channels: bool,
    calls: bool,
    meet: bool,
    agents_running: Option<usize>,
) -> Vec<RailItem> {
    let mut items = vec![
        RailItem {
            tab: SidebarTab::Activity,
            label: tr("rail.activity"),
            shortcut_label: "Open Activity",
            icon: IconName::Bell,
            badge: count_badge_for(activity_unread),
        },
        RailItem {
            tab: SidebarTab::Chats,
            label: tr("rail.chat"),
            shortcut_label: "Show Chats",
            icon: IconName::MessageSquare,
            badge: if !show_channels && channel_dot && unread_chats == 0 {
                RailBadge::Dot
            } else {
                count_badge_for(unread_chats)
            },
        },
        RailItem {
            tab: SidebarTab::Channels,
            label: tr("rail.teams"),
            shortcut_label: "Show Channels",
            icon: IconName::Users,
            badge: if channel_dot {
                RailBadge::Dot
            } else {
                RailBadge::None
            },
        },
        RailItem {
            tab: SidebarTab::Meet,
            label: tr("meet.title"),
            shortcut_label: "",
            icon: IconName::Video,
            badge: RailBadge::None,
        },
        RailItem {
            tab: SidebarTab::Calendar,
            label: tr("rail.calendar"),
            shortcut_label: "Open Calendar",
            icon: IconName::Calendar,
            badge: RailBadge::None,
        },
        RailItem {
            tab: SidebarTab::Calls,
            label: tr("rail.calls"),
            shortcut_label: "Show Calls",
            icon: IconName::Phone,
            badge: RailBadge::None,
        },
    ];
    if !show_channels {
        items.retain(|item| item.tab != SidebarTab::Channels);
    }
    if !calendar {
        items.retain(|item| item.tab != SidebarTab::Calendar);
    }
    if !meet {
        items.retain(|item| item.tab != SidebarTab::Meet);
    }
    if !calls {
        items.retain(|item| item.tab != SidebarTab::Calls);
    }
    if let Some(running) = agents_running {
        items.push(RailItem {
            tab: SidebarTab::Agents,
            label: tr("rail.agents"),
            shortcut_label: "Open Agents",
            icon: IconName::Bot,
            badge: count_badge_for(running),
        });
    }
    items
}

/// The names in the saved order. Not the labels: those change with the language.
const TAB_KEYS: [(SidebarTab, &str); 7] = [
    (SidebarTab::Activity, "activity"),
    (SidebarTab::Chats, "chat"),
    (SidebarTab::Channels, "teams"),
    (SidebarTab::Meet, "meet"),
    (SidebarTab::Calendar, "calendar"),
    (SidebarTab::Calls, "calls"),
    (SidebarTab::Agents, "agents"),
];

/// Every tab in the saved order. A tab the saved order does not know comes at its usual place.
fn order_from(saved: &str) -> Vec<SidebarTab> {
    let mut order: Vec<SidebarTab> = Vec::new();
    for name in saved.split(',') {
        let known = TAB_KEYS.iter().find(|(_, key)| *key == name);
        if let Some((tab, _)) = known.filter(|(tab, _)| !order.contains(tab)) {
            order.push(*tab);
        }
    }
    for (index, (tab, _)) in TAB_KEYS.iter().enumerate() {
        if !order.contains(tab) {
            order.insert(index.min(order.len()), *tab);
        }
    }
    order
}

fn order_text(order: &[SidebarTab]) -> String {
    let keys = order.iter().filter_map(|tab| {
        let (_, key) = TAB_KEYS.iter().find(|(known, _)| known == tab)?;
        Some(*key)
    });
    keys.collect::<Vec<_>>().join(",")
}

/// `tab` at place `to` of the shown ones. The hidden ones keep their neighbours.
fn moved(
    order: &[SidebarTab],
    shown: &[SidebarTab],
    tab: SidebarTab,
    to: usize,
) -> Vec<SidebarTab> {
    let mut others: Vec<SidebarTab> = shown.iter().copied().filter(|one| *one != tab).collect();
    others.insert(to.min(others.len()), tab);
    let place = others.iter().position(|one| *one == tab).unwrap_or(0);
    let mut order: Vec<SidebarTab> = order.iter().copied().filter(|one| *one != tab).collect();
    let index = match place.checked_sub(1).map(|before| others[before]) {
        Some(before) => order.iter().position(|one| *one == before).map(|at| at + 1),
        None => others
            .get(1)
            .and_then(|after| order.iter().position(|one| one == after)),
    };
    order.insert(index.unwrap_or(order.len()), tab);
    order
}

/// What stands in the bar, from top to bottom.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Entry {
    Tab(SidebarTab),
    /// By the id of the app.
    App(String),
}

impl Entry {
    fn is_agents(&self) -> bool {
        *self == Entry::Tab(SidebarTab::Agents)
    }

    /// Its name where the order is saved.
    fn key(&self) -> String {
        match self {
            Entry::Tab(tab) => order_text(&[*tab]),
            Entry::App(id) => id.clone(),
        }
    }
}

/// The pinned apps below the part of Teams that they follow.
fn entries(
    order: &[SidebarTab],
    shown: &[SidebarTab],
    apps: &[(String, Option<&str>)],
) -> Vec<Entry> {
    let mut entries = Vec::new();
    let below = |tab: Option<SidebarTab>, entries: &mut Vec<Entry>| {
        let key = tab.map(|tab| order_text(&[tab]));
        let apps = (apps.iter()).filter(|(_, after)| *after == key.as_deref());
        entries.extend(apps.map(|(id, _)| Entry::App(id.clone())));
    };
    below(None, &mut entries);
    for tab in order {
        if shown.contains(tab) {
            entries.push(Entry::Tab(*tab));
        }
        below(Some(*tab), &mut entries);
    }
    entries
}

/// The place among the parts of Teams for one that is dragged over `row`.
fn place_at(rows: &[Entry], dragged: SidebarTab, row: usize) -> usize {
    let from = rows.iter().position(|one| *one == Entry::Tab(dragged));
    let passed = if from.is_some_and(|from| row < from) {
        row
    } else {
        row + 1
    };
    let passed = rows.iter().take(passed);
    let tabs = passed.filter(|one| matches!(one, Entry::Tab(tab) if *tab != dragged));
    tabs.count()
}

/// An entry on its way to another place.
struct DraggedTab(SidebarTab);

struct TabGhost(IconName);

impl Render for TabGhost {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div()
            .w(px(RAIL_ITEM_WIDTH))
            .h(px(RAIL_ITEM_HEIGHT))
            .flex()
            .items_center()
            .justify_center()
            .rounded(px(ITEM_RADIUS))
            .bg(theme::surface_raised())
            .opacity(0.9)
            .child(icon(self.0, ICON_SIZE, theme::text()))
    }
}

fn tooltip_text(item: &RailItem) -> SharedString {
    match keys_for_label(item.shortcut_label) {
        Some(keys) => format!("{} ({keys})", item.label).into(),
        None => item.label.clone().into(),
    }
}

fn spoken_label(item: &RailItem) -> String {
    let badge = match (item.badge, item.tab) {
        (RailBadge::None, _) => String::new(),
        (RailBadge::Dot, _) => unread_words(Unread::Dot),
        (RailBadge::Count(running), SidebarTab::Agents) => {
            counted(&tr("agents.panel.running"), running)
        }
        (RailBadge::Count(count), _) => unread_words(Unread::Count(count)),
    };
    joined([item.label.clone(), badge])
}

/// An entry was picked, also the one that is open already.
pub struct EntryPicked;

impl EventEmitter<EntryPicked> for RailView {}

pub struct RailView {
    state: Entity<AppState>,
    activity: Entity<ActivityCenter>,
    sidebar: Entity<SidebarView>,
    runs: Option<Entity<AgentRuns>>,
    order: Vec<SidebarTab>,
    menu_open: bool,
    other_orgs: Entity<OrgActivityBar>,
    more_apps: Entity<MoreApps>,
    focus: Vec<(Entry, FocusHandle)>,
    rows: Vec<Entry>,
    _observations: Vec<Subscription>,
}

/// `names`: hovering shows the name, which would cover an open menu.
fn item_element(item: &RailItem, active: bool, names: bool) -> Stateful<Div> {
    let tooltip = tooltip_text(item);
    let color = if active {
        theme::accent_text()
    } else {
        theme::text_muted()
    };
    let tag = format!("rail/{}", order_text(&[item.tab]));
    frame(format!("rail-{}", item.label), tag)
        .aria_label(spoken_label(item))
        .aria_selected(active)
        .child(if active {
            filled_icon(item.icon, ICON_SIZE, color)
        } else {
            icon(item.icon, ICON_SIZE, color)
        })
        .children(badge(item.badge))
        .when(names, |button| {
            button.tooltip(move |window, cx| Tooltip::new(tooltip.clone()).build(window, cx))
        })
}

fn frame(id: String, tag: String) -> Stateful<Div> {
    div()
        .id(SharedString::from(id))
        .debug_selector(move || tag)
        .relative()
        .w(px(RAIL_ITEM_WIDTH))
        .h(px(RAIL_ITEM_HEIGHT))
        .flex()
        .flex_none()
        .items_center()
        .justify_center()
        .rounded(px(ITEM_RADIUS))
        .tab_stop_with_ring()
        .menu_key_as_right_click()
        .cursor_pointer()
        // Windows reports the selection of a tab, not that of a button.
        .role(Role::Tab)
        .hover(|button| button.bg(theme::row_hover()))
}

impl RailView {
    pub fn new(
        state: Entity<AppState>,
        activity: Entity<ActivityCenter>,
        sidebar: Entity<SidebarView>,
        cx: &mut Context<Self>,
    ) -> Self {
        let mut observations = vec![
            cx.subscribe(&state, |rail, state, event: &AppEvent, cx| {
                if matches!(event, AppEvent::RailOrder) {
                    let saved = state
                        .read(cx)
                        .store
                        .meta(teams_core::META_RAIL_ORDER)
                        .ok()
                        .flatten();
                    rail.order = order_from(&saved.unwrap_or_default());
                    cx.notify();
                } else if rail_event(event) {
                    cx.notify();
                }
            }),
            cx.observe(&activity, |_, _, cx| cx.notify()),
            cx.observe(&sidebar, |_, _, cx| cx.notify()),
        ];
        let more_apps = cx.new(|_| MoreApps::new(state.clone()));
        observations.push(cx.subscribe(&more_apps, |_, _, _: &AppPicked, cx| cx.emit(EntryPicked)));
        let runs = runs_handle(cx);
        if let Some(runs) = &runs {
            observations.push(cx.observe(runs, |_, _, cx| cx.notify()));
        }
        let saved = state
            .read(cx)
            .store
            .meta(teams_core::META_RAIL_ORDER)
            .ok()
            .flatten();
        RailView {
            order: order_from(&saved.unwrap_or_default()),
            menu_open: false,
            other_orgs: cx.new(|_| OrgActivityBar::new(state.clone())),
            more_apps,
            focus: (order_from("").into_iter())
                .map(|tab| (Entry::Tab(tab), cx.focus_handle().tab_index(0)))
                .collect(),
            rows: Vec::new(),
            state,
            activity,
            sidebar,
            runs,
            _observations: observations,
        }
    }

    fn move_tab(
        &mut self,
        tab: SidebarTab,
        shown: &[SidebarTab],
        to: usize,
        cx: &mut Context<Self>,
    ) {
        let order = moved(&self.order, shown, tab, to);
        if order == self.order {
            return;
        }
        let teams_changed = !self
            .order
            .iter()
            .filter(|one| **one != SidebarTab::Agents)
            .eq(order.iter().filter(|one| **one != SidebarTab::Agents));
        let visible_teams_keys: Vec<String> = shown
            .iter()
            .filter(|one| **one != SidebarTab::Agents)
            .map(|one| order_text(&[*one]))
            .collect();
        self.order = order;
        let text = order_text(&self.order);
        self.state.update(cx, |state, cx| {
            state.save_app_bar_order(text, visible_teams_keys, teams_changed, cx)
        });
        cx.notify();
    }

    fn focus_of(&self, entry: &Entry) -> Option<&FocusHandle> {
        let found = self.focus.iter().find(|(one, _)| one == entry);
        found.map(|(_, focus)| focus)
    }

    pub fn focus_open_entry(&self, window: &mut Window, cx: &mut App) {
        let entry = match self.state.read(cx).open_bar_app() {
            Some(app) => Entry::App(app.to_owned()),
            None => Entry::Tab(self.sidebar.read(cx).tab()),
        };
        if let Some(focus) = self.focus_of(&entry) {
            window.focus(focus, cx);
        }
    }

    /// Opens the app at a place of the bar, counted from 0.
    pub fn open_app_at(&mut self, place: usize, cx: &mut Context<Self>) {
        if let Some(Entry::App(id)) = self.rows.get(place).cloned() {
            (self.state).update(cx, |state, cx| state.open_personal_app(&id, cx));
            cx.emit(EntryPicked);
        }
    }

    pub fn close_other_orgs(&self, cx: &mut App) {
        self.other_orgs.update(cx, |orgs, cx| orgs.close(cx));
        self.more_apps.update(cx, |apps, cx| apps.close(cx));
    }

    fn focused(&self, shown: &[Entry], window: &Window) -> Option<usize> {
        shown.iter().position(|entry| {
            self.focus_of(entry)
                .is_some_and(|focus| focus.is_focused(window))
        })
    }

    /// The arrow keys go on from the entry that was clicked.
    fn follow_click(&self, entry: &Entry, window: &mut Window, cx: &mut App) {
        let bar_has_keyboard = (self.focus.iter()).any(|(_, focus)| focus.is_focused(window));
        if let Some(focus) = self.focus_of(entry).filter(|_| bar_has_keyboard) {
            window.focus(focus, cx);
        }
    }

    /// The bar is one stop of the Tab key: the arrow keys go from entry to entry.
    fn on_key(
        &self,
        event: &KeyDownEvent,
        shown: &[Entry],
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(at) = self
            .focused(shown, window)
            .filter(|_| !event.keystroke.modifiers.modified())
        else {
            return;
        };
        let to = match event.keystroke.key.as_str() {
            "up" => at.saturating_sub(1),
            "down" => at + 1,
            "home" => 0,
            "end" => shown.len() - 1,
            _ => return,
        };
        cx.stop_propagation();
        if let Some(focus) = shown.get(to).and_then(|entry| self.focus_of(entry)) {
            window.focus(focus, cx);
            cx.notify();
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn item(
        &self,
        row: usize,
        index: usize,
        item: &RailItem,
        shown: &[SidebarTab],
        active: bool,
        is_stop: bool,
        cx: &Context<Self>,
    ) -> AnyElement {
        let (tab, glyph) = (item.tab, item.icon);
        let sidebar = self.sidebar.clone();
        let rail = cx.weak_entity();
        let shown = shown.to_vec();
        let entry = item_element(item, active, !self.menu_open)
            .when_some(self.focus_of(&Entry::Tab(tab)), |entry, focus| {
                entry.track_focus(&focus.clone().tab_stop(is_stop))
            })
            // Counted from 0: the platform adapters add 1.
            .aria_position_in_set(row)
            .on_click(cx.listener(move |rail, _, window, cx| {
                rail.follow_click(&Entry::Tab(tab), window, cx);
                sidebar.update(cx, |sidebar, cx| sidebar.open_tab(tab, cx));
                cx.emit(EntryPicked);
            }))
            .on_drag(DraggedTab(tab), move |_, _, _, cx| {
                cx.new(|_| TabGhost(glyph))
            })
            .context_menu(move |menu, _, cx| {
                watch_menu(&rail, cx);
                let entry = |label: &str, to: usize| {
                    let (rail, shown) = (rail.clone(), shown.clone());
                    PopupMenuItem::new(tr(label)).on_click(move |_, _, cx| {
                        rail.update(cx, |rail, cx| rail.move_tab(tab, &shown, to, cx))
                            .ok();
                    })
                };
                let menu = match index.checked_sub(1) {
                    Some(up) => menu.item(entry("sidebar.move_up", up)),
                    None => menu,
                };
                if index + 1 < shown.len() {
                    menu.item(entry("sidebar.move_down", index + 1))
                } else {
                    menu
                }
            });
        in_bar(active, entry)
    }

    /// An app of the user between the parts of Teams.
    fn app_item(
        &self,
        row: usize,
        app: &BarApp,
        shown: &[Entry],
        active: bool,
        is_stop: bool,
        cx: &Context<Self>,
    ) -> AnyElement {
        let entry = Entry::App(app.app.app_id.clone());
        let state = self.state.read(cx);
        let can_pin = state.personal_apps.can_pin;
        let color = if active {
            theme::accent_text()
        } else {
            theme::text_muted()
        };
        let picture = app_outline(&state.directory, app, APP_ICON_SIZE, color, active);
        // Agents has no place in the account.
        let known = |entry: &&Entry| !entry.is_agents();
        let above = shown[..row].iter().rev().filter(known);
        let above: Vec<String> = above.map(Entry::key).collect();
        let below = shown[row + 1..].iter().filter(known);
        let below: Vec<String> = below.map(Entry::key).collect();
        let (id, name) = (app.app.app_id.clone(), app.app.name.clone());
        let (rail, state) = (cx.weak_entity(), self.state.clone());
        let focus = self.focus_of(&entry).cloned();
        let button = frame(format!("rail-app-{id}"), format!("rail/{id}"))
            .aria_label(name.clone())
            .aria_selected(active)
            .child(picture)
            .when(!self.menu_open, |button| {
                button.tooltip(move |window, cx| Tooltip::new(name.clone()).build(window, cx))
            })
            .when_some(focus, |button, focus| {
                button.track_focus(&focus.tab_stop(is_stop))
            })
            .aria_position_in_set(row)
            .on_click(cx.listener({
                let id = id.clone();
                move |rail, _, window, cx| {
                    rail.follow_click(&Entry::App(id.clone()), window, cx);
                    (rail.state).update(cx, |state, cx| state.open_personal_app(&id, cx));
                    cx.emit(EntryPicked);
                }
            }))
            .context_menu(move |menu, _, cx| {
                if !can_pin {
                    return menu;
                }
                watch_menu(&rail, cx);
                let step = |label: &str, beside: &[String], up: bool| {
                    let (state, id, beside) = (state.clone(), id.clone(), beside.to_vec());
                    (!beside.is_empty()).then(|| {
                        PopupMenuItem::new(tr(label)).on_click(move |_, _, cx| {
                            let beside = beside.clone();
                            state.update(cx, |state, cx| state.move_bar_app(&id, beside, up, cx));
                        })
                    })
                };
                let (state, unpinned) = (state.clone(), id.clone());
                let menu = menu.item(PopupMenuItem::new(tr("rail.unpin_app")).on_click(
                    move |_, _, cx| {
                        state.update(cx, |state, cx| state.pin_app(&unpinned, false, cx));
                    },
                ));
                [
                    step("sidebar.move_up", &above, true),
                    step("sidebar.move_down", &below, false),
                ]
                .into_iter()
                .flatten()
                .fold(menu, |menu, item| menu.item(item))
            });
        in_bar(active, button)
    }

    fn agents_running(&self, cx: &App) -> Option<usize> {
        let runs = self.runs.as_ref()?;
        crate::agents::agents_enabled(cx).then(|| runs.read(cx).running_count())
    }
}

/// Names of entries do not cover an open menu.
fn watch_menu(rail: &WeakEntity<RailView>, cx: &mut Context<PopupMenu>) {
    let tell = |open: bool| {
        let rail = rail.clone();
        move |cx: &mut App| {
            rail.update(cx, |rail, cx| {
                rail.menu_open = open;
                cx.notify();
            })
            .ok();
        }
    };
    cx.defer(tell(true));
    let closed = tell(false);
    cx.subscribe(&cx.entity(), move |_, _, _: &DismissEvent, cx| closed(cx))
        .detach();
}

fn in_bar(active: bool, entry: impl IntoElement) -> AnyElement {
    div()
        .relative()
        .w_full()
        .flex()
        .justify_center()
        .children(active.then(open_bar))
        .child(entry)
        .into_any_element()
}

fn rail_event(event: &AppEvent) -> bool {
    matches!(
        event,
        AppEvent::Sidebar
            | AppEvent::Directory
            | AppEvent::Status
            | AppEvent::CallHistory
            | AppEvent::Activity
            | AppEvent::Selection
            | AppEvent::Refresh
    )
}

/// Beside the entry, not on it: hovering colours only the entry.
fn open_bar() -> Div {
    let (width, height) = OPEN_BAR;
    div()
        .debug_selector(|| RAIL_OPEN_BAR_TAG.into())
        .absolute()
        .left(px((RAIL_WIDTH - RAIL_ITEM_WIDTH) / 2. - width))
        .top(px((RAIL_ITEM_HEIGHT - height) / 2.))
        .w(px(width))
        .h(px(height))
        .rounded_full()
        .bg(theme::accent())
}

fn badge(badge: RailBadge) -> Option<Div> {
    Some(match badge {
        RailBadge::None => return None,
        RailBadge::Dot => div()
            .absolute()
            .top(px(13. - RING_WIDTH))
            .left(px(33. - RING_WIDTH))
            .size(px(7.))
            .rounded_full()
            .bg(theme::accent()),
        RailBadge::Count(count) => {
            badge_pill(count, RAIL_BADGE, theme::accent(), theme::on_accent())
                .absolute()
                .top(px(10. - RING_WIDTH))
                .left(px(30. - RING_WIDTH))
        }
    })
}

impl Render for RailView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let active = self.sidebar.read(cx).tab();
        let activity_unread = self.activity.read(cx).feed().bell_count() + {
            let store = crate::agent_api::account_store(self.state.read(cx), cx);
            crate::agent_api::unseen_proposal_count(&store, cx)
        };
        let (unread_chats, channel_dot, calendar, show_channels, calls, meet, show_agents) = {
            let state = self.state.read(cx);
            let caps = state.mode.capabilities();
            (
                unread_chat_count(&state.sidebar.chats),
                any_unread_channel(&state.sidebar),
                state.calendar_available(),
                caps.teams_and_channels && !state.combined_chat_view(),
                caps.calls(),
                caps.meet_page(),
                caps.mcp_agents,
            )
        };
        let agents = if show_agents {
            self.agents_running(cx)
        } else {
            None
        };
        let mut items = rail_items(
            activity_unread,
            unread_chats as usize,
            channel_dot,
            calendar,
            show_channels,
            calls,
            meet,
            agents,
        );
        let place = |item: &RailItem| self.order.iter().position(|tab| *tab == item.tab);
        items.sort_by_key(place);
        let shown: Vec<SidebarTab> = items.iter().map(|item| item.tab).collect();
        let apps: Vec<BarApp> = (self.state.read(cx).personal_apps.pinned().cloned()).collect();
        let places: Vec<(String, Option<&str>)> = (apps.iter())
            .map(|app| (app.app.app_id.clone(), app.after))
            .collect();
        let rows = entries(&self.order, &shown, &places);
        for row in &rows {
            if self.focus_of(row).is_none() {
                (self.focus).push((row.clone(), cx.focus_handle().tab_index(0)));
            }
        }
        let labels: Vec<Option<&'static str>> = (rows.iter())
            .map(|entry| {
                let item = items.iter().find(|item| *entry == Entry::Tab(item.tab));
                item.map(|item| item.shortcut_label)
            })
            .collect();
        // The keys belong to the whole app: two windows with different bars would redraw each other
        // without end.
        if window.is_window_active() {
            number_tabs(&labels, cx);
        }
        let open_app = self.state.read(cx).open_bar_app().map(str::to_owned);
        let is_open = |entry: &Entry| match (entry, &open_app) {
            (Entry::App(id), Some(open)) => id == open,
            (Entry::Tab(tab), None) => *tab == active,
            _ => false,
        };
        let stop = self
            .focused(&rows, window)
            .or_else(|| rows.iter().position(is_open))
            .unwrap_or(0);
        let entries: Vec<AnyElement> = rows
            .iter()
            .enumerate()
            .filter_map(|(row, entry)| {
                let (is_stop, open) = (row == stop, is_open(entry));
                Some(match entry {
                    Entry::Tab(tab) => {
                        let index = items.iter().position(|item| item.tab == *tab)?;
                        self.item(row, index, &items[index], &shown, open, is_stop, cx)
                    }
                    Entry::App(id) => {
                        let app = apps.iter().find(|app| app.app.app_id == *id)?;
                        self.app_item(row, app, &rows, open, is_stop, cx)
                    }
                })
            })
            .collect();
        let more_apps =
            (!self.state.read(cx).personal_apps.list.is_empty()).then(|| self.more_apps.clone());
        let keys_go_to = rows.clone();
        self.rows = rows.clone();
        let tabs = v_flex()
            .id("rail")
            .role(Role::TabList)
            .aria_size_of_set(entries.len())
            .on_key_down(cx.listener(move |rail, event, window, cx| {
                rail.on_key(event, &keys_go_to, window, cx)
            }))
            // The others make room while the entry is on its way.
            .on_drag_move(
                cx.listener(move |rail, event: &DragMoveEvent<DraggedTab>, _, cx| {
                    let tab = event.drag(cx).0;
                    let below = f32::from(event.event.position.y - event.bounds.top()).max(0.);
                    let row = (below / (RAIL_ITEM_HEIGHT + ITEM_GAP)) as usize;
                    let to = place_at(&rows, tab, row);
                    rail.move_tab(tab, &shown, to, cx);
                }),
            )
            .w_full()
            .items_center()
            .gap(px(ITEM_GAP))
            .children(entries);
        v_flex()
            .debug_selector(|| "shell/islands/rail".into())
            .w(px(RAIL_WIDTH))
            .h_full()
            .flex_none()
            .justify_between()
            .child(
                v_flex()
                    .w_full()
                    .items_center()
                    .gap(px(ITEM_GAP))
                    .child(tabs)
                    .children(more_apps),
            )
            .child(self.other_orgs.clone())
    }
}

#[cfg(test)]
mod tests {
    use app_base::ui_locale::apply_locale;

    use super::{
        RailBadge, count_badge_for, moved, order_from, order_text, rail_items, spoken_label,
        tooltip_text,
    };
    use crate::i18n::tr;
    use crate::views::sidebar::SidebarTab;

    #[test]
    fn items_follow_the_spec_order() {
        let _guard = crate::i18n::locale_test_lock();
        apply_locale("en");
        let tabs: Vec<SidebarTab> = rail_items(0, 0, false, true, true, true, false, None)
            .iter()
            .map(|item| item.tab)
            .collect();
        assert_eq!(
            tabs,
            [
                SidebarTab::Activity,
                SidebarTab::Chats,
                SidebarTab::Channels,
                SidebarTab::Calendar,
                SidebarTab::Calls
            ]
        );
    }

    #[test]
    fn a_pinned_app_stands_below_the_part_of_teams_it_follows() {
        let order = order_from("");
        let shown = [SidebarTab::Activity, SidebarTab::Chats, SidebarTab::Calls];
        let apps = [
            ("first".to_owned(), None),
            // Teams is not shown, its place is kept.
            ("tasks".to_owned(), Some("teams")),
            ("polls".to_owned(), Some("teams")),
        ];
        let keys: Vec<String> = (super::entries(&order, &shown, &apps).iter())
            .map(super::Entry::key)
            .collect();
        assert_eq!(
            keys,
            ["first", "activity", "chat", "tasks", "polls", "calls"]
        );
    }

    #[test]
    fn a_dragged_entry_passes_apps_in_both_directions() {
        use super::Entry::{App, Tab};
        let rows = [
            Tab(SidebarTab::Chats),
            App("tasks".into()),
            Tab(SidebarTab::Calendar),
            Tab(SidebarTab::Calls),
        ];
        let places = |tab| [0, 1, 2, 3].map(|row| super::place_at(&rows, tab, row));
        assert_eq!(places(SidebarTab::Calls), [0, 1, 1, 2]);
        assert_eq!(places(SidebarTab::Chats), [0, 0, 1, 2]);
    }

    #[test]
    fn a_saved_order_keeps_every_entry_once() {
        assert_eq!(
            order_text(&order_from("")),
            "activity,chat,teams,meet,calendar,calls,agents"
        );
        assert_eq!(
            order_text(&order_from("calls,chat,calls,unknown,activity")),
            "calls,chat,teams,meet,calendar,activity,agents"
        );
    }

    #[test]
    fn an_entry_moves_past_the_ones_that_show() {
        let order = order_from("");
        // Teams and Calendar are not there for a personal account.
        let shown = [
            SidebarTab::Activity,
            SidebarTab::Chats,
            SidebarTab::Calls,
            SidebarTab::Agents,
        ];
        let after = |tab, to| order_text(&moved(&order, &shown, tab, to));
        assert_eq!(
            after(SidebarTab::Calls, 0),
            "calls,activity,chat,teams,meet,calendar,agents"
        );
        assert_eq!(
            after(SidebarTab::Activity, 1),
            "chat,activity,teams,meet,calendar,calls,agents"
        );
        assert_eq!(
            after(SidebarTab::Chats, 9),
            "activity,teams,meet,calendar,calls,agents,chat"
        );
        assert_eq!(after(SidebarTab::Chats, 1), order_text(&order));
    }

    #[test]
    fn a_personal_account_has_meet_instead_of_calendar_and_calls() {
        apply_locale("en");
        let tabs: Vec<SidebarTab> = rail_items(0, 0, false, false, false, false, true, None)
            .iter()
            .map(|item| item.tab)
            .collect();
        assert_eq!(
            tabs,
            [SidebarTab::Activity, SidebarTab::Chats, SidebarTab::Meet]
        );
    }

    #[test]
    fn calendar_is_left_out_when_unavailable() {
        let _guard = crate::i18n::locale_test_lock();
        apply_locale("en");
        let tabs: Vec<SidebarTab> = rail_items(0, 0, false, false, true, true, false, None)
            .iter()
            .map(|item| item.tab)
            .collect();
        assert!(!tabs.contains(&SidebarTab::Calendar));
        assert_eq!(tabs.len(), 4);
    }

    #[test]
    fn agents_comes_last_and_only_when_actions_exist() {
        let _guard = crate::i18n::locale_test_lock();
        apply_locale("en");
        assert_eq!(
            rail_items(0, 0, false, true, true, true, false, None).len(),
            5
        );
        let with_agents = rail_items(0, 0, false, true, true, true, false, Some(2));
        assert_eq!(with_agents.len(), 6);
        assert_eq!(with_agents[5].tab, SidebarTab::Agents);
        assert_eq!(with_agents[5].label, tr("rail.agents"));
        assert_eq!(with_agents[5].badge, RailBadge::Count(2));
        assert_eq!(
            rail_items(0, 0, false, true, true, true, false, Some(0))[5].badge,
            RailBadge::None
        );
    }

    #[test]
    fn badges_follow_the_unread_inputs() {
        let _guard = crate::i18n::locale_test_lock();
        apply_locale("en");
        let items = rail_items(3, 5, true, true, true, true, false, None);
        assert_eq!(items[0].badge, RailBadge::Count(3));
        assert_eq!(items[1].badge, RailBadge::Count(5));
        assert_eq!(items[2].badge, RailBadge::Dot);
        assert_eq!(items[3].badge, RailBadge::None);
        assert_eq!(items[4].badge, RailBadge::None);
        let quiet = rail_items(0, 0, false, true, true, true, false, None);
        assert!(quiet.iter().all(|item| item.badge == RailBadge::None));
        assert_eq!(count_badge_for(usize::MAX), RailBadge::Count(u32::MAX));
    }

    #[test]
    fn an_entry_says_what_its_badge_shows() {
        let _guard = crate::i18n::locale_test_lock();
        apply_locale("en");
        let labels = |items: Vec<super::RailItem>| -> Vec<String> {
            items.iter().map(spoken_label).collect()
        };
        assert_eq!(
            labels(rail_items(3, 120, true, true, true, true, false, Some(2))),
            [
                "Activity, Unread: 3",
                "Chat, Unread: 120",
                "Teams, Unread",
                "Calendar",
                "Calls",
                "Agents, Running: 2",
            ]
        );
        assert_eq!(
            labels(rail_items(0, 0, true, false, false, false, false, Some(0))),
            ["Activity", "Chat, Unread", "Agents"]
        );
    }

    #[test]
    fn every_item_shows_its_shortcut_in_the_tooltip() {
        let _guard = crate::i18n::locale_test_lock();
        let modifier = if cfg!(target_os = "macos") {
            "Cmd"
        } else {
            "Ctrl"
        };
        for locale in ["en", "fr"] {
            apply_locale(locale);
            let items = rail_items(0, 0, false, true, true, true, false, Some(0));
            let tooltips: Vec<_> = items
                .iter()
                .map(|item| tooltip_text(item).to_string())
                .collect();
            assert_eq!(
                tooltips,
                [
                    format!("{} ({modifier}+1)", tr("rail.activity")),
                    format!("{} ({modifier}+2)", tr("rail.chat")),
                    format!("{} ({modifier}+3)", tr("rail.teams")),
                    format!("{} ({modifier}+4)", tr("rail.calendar")),
                    format!("{} ({modifier}+5)", tr("rail.calls")),
                    format!("{} ({modifier}+6)", tr("rail.agents")),
                ]
            );
        }
    }
}
