use gpui_kit::assets::IconName;
use gpui_kit::component::menu::{ContextMenuExt as _, PopupMenuItem};
use gpui_kit::component::{tooltip::Tooltip, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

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

const ITEM_GAP: f32 = 2.;
const ITEM_RADIUS: f32 = 8.;
const ICON_SIZE: f32 = 20.;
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
const TAB_KEYS: [(SidebarTab, &str); 6] = [
    (SidebarTab::Activity, "activity"),
    (SidebarTab::Chats, "chat"),
    (SidebarTab::Channels, "teams"),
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
    focus: Vec<(SidebarTab, FocusHandle)>,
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
    div()
        .id(SharedString::from(format!("rail-{}", item.label)))
        .debug_selector({
            let tab = item.tab;
            move || format!("rail/{}", order_text(&[tab]))
        })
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
        .aria_label(spoken_label(item))
        .aria_selected(active)
        .hover(|button| button.bg(theme::row_hover()))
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
            focus: (order_from("").into_iter())
                .map(|tab| (tab, cx.focus_handle().tab_index(0)))
                .collect(),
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

    fn focus_of(&self, tab: SidebarTab) -> Option<&FocusHandle> {
        let found = self.focus.iter().find(|(one, _)| *one == tab);
        found.map(|(_, focus)| focus)
    }

    pub fn focus_open_entry(&self, window: &mut Window, cx: &mut App) {
        if let Some(focus) = self.focus_of(self.sidebar.read(cx).tab()) {
            window.focus(focus, cx);
        }
    }

    pub fn close_other_orgs(&self, cx: &mut App) {
        self.other_orgs.update(cx, |orgs, cx| orgs.close(cx));
    }

    fn focused(&self, shown: &[SidebarTab], window: &Window) -> Option<usize> {
        shown.iter().position(|tab| {
            self.focus_of(*tab)
                .is_some_and(|focus| focus.is_focused(window))
        })
    }

    /// The arrow keys go on from the entry that was clicked.
    fn follow_click(&self, tab: SidebarTab, window: &mut Window, cx: &mut App) {
        let bar_has_keyboard = (self.focus.iter()).any(|(_, focus)| focus.is_focused(window));
        if let Some(focus) = self.focus_of(tab).filter(|_| bar_has_keyboard) {
            window.focus(focus, cx);
        }
    }

    /// The bar is one stop of the Tab key: the arrow keys go from entry to entry.
    fn on_key(
        &self,
        event: &KeyDownEvent,
        shown: &[SidebarTab],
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
        if let Some(focus) = shown.get(to).and_then(|tab| self.focus_of(*tab)) {
            window.focus(focus, cx);
            cx.notify();
        }
    }

    fn item(
        &self,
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
            .when_some(self.focus_of(tab), |entry, focus| {
                entry.track_focus(&focus.clone().tab_stop(is_stop))
            })
            // Counted from 0: the platform adapters add 1.
            .aria_position_in_set(index)
            .on_click(cx.listener(move |rail, _, window, cx| {
                rail.follow_click(tab, window, cx);
                sidebar.update(cx, |sidebar, cx| sidebar.open_tab(tab, cx));
                cx.emit(EntryPicked);
            }))
            .on_drag(DraggedTab(tab), move |_, _, _, cx| {
                cx.new(|_| TabGhost(glyph))
            })
            .context_menu(move |menu, _, cx| {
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
        div()
            .relative()
            .w_full()
            .flex()
            .justify_center()
            .children(active.then(open_bar))
            .child(entry)
            .into_any_element()
    }

    fn agents_running(&self, cx: &App) -> Option<usize> {
        let runs = self.runs.as_ref()?;
        crate::agents::agents_enabled(cx).then(|| runs.read(cx).running_count())
    }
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
        let (unread_chats, channel_dot, calendar, show_channels, calls, show_agents) = {
            let state = self.state.read(cx);
            let caps = state.mode.capabilities();
            (
                unread_chat_count(&state.sidebar.chats),
                any_unread_channel(&state.sidebar),
                state.calendar_available(),
                caps.teams_and_channels && !state.combined_chat_view(),
                caps.calls(),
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
            agents,
        );
        let place = |item: &RailItem| self.order.iter().position(|tab| *tab == item.tab);
        items.sort_by_key(place);
        let shown: Vec<SidebarTab> = items.iter().map(|item| item.tab).collect();
        let labels: Vec<&'static str> = items.iter().map(|item| item.shortcut_label).collect();
        // The keys belong to the whole app: two windows with different bars would redraw each other
        // without end.
        if window.is_window_active() {
            number_tabs(&labels, cx);
        }
        let stop = self
            .focused(&shown, window)
            .or_else(|| shown.iter().position(|tab| *tab == active))
            .unwrap_or(0);
        let entries: Vec<AnyElement> = items
            .iter()
            .enumerate()
            .map(|(index, item)| {
                let is_stop = index == stop;
                self.item(index, item, &shown, item.tab == active, is_stop, cx)
            })
            .collect();
        let keys_go_to = shown.clone();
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
                    let to = (below / (RAIL_ITEM_HEIGHT + ITEM_GAP)) as usize;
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
            .child(tabs)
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
        let tabs: Vec<SidebarTab> = rail_items(0, 0, false, true, true, true, None)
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
    fn a_saved_order_keeps_every_entry_once() {
        assert_eq!(
            order_text(&order_from("")),
            "activity,chat,teams,calendar,calls,agents"
        );
        assert_eq!(
            order_text(&order_from("calls,chat,calls,unknown,activity")),
            "calls,chat,teams,calendar,activity,agents"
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
            "calls,activity,chat,teams,calendar,agents"
        );
        assert_eq!(
            after(SidebarTab::Activity, 1),
            "chat,activity,teams,calendar,calls,agents"
        );
        assert_eq!(
            after(SidebarTab::Chats, 9),
            "activity,teams,calendar,calls,agents,chat"
        );
        assert_eq!(after(SidebarTab::Chats, 1), order_text(&order));
    }

    #[test]
    fn personal_context_shows_only_activity_and_chats() {
        apply_locale("en");
        let tabs: Vec<SidebarTab> = rail_items(0, 0, false, false, false, false, None)
            .iter()
            .map(|item| item.tab)
            .collect();
        assert_eq!(tabs, [SidebarTab::Activity, SidebarTab::Chats]);
    }

    #[test]
    fn calendar_is_left_out_when_unavailable() {
        let _guard = crate::i18n::locale_test_lock();
        apply_locale("en");
        let tabs: Vec<SidebarTab> = rail_items(0, 0, false, false, true, true, None)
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
        assert_eq!(rail_items(0, 0, false, true, true, true, None).len(), 5);
        let with_agents = rail_items(0, 0, false, true, true, true, Some(2));
        assert_eq!(with_agents.len(), 6);
        assert_eq!(with_agents[5].tab, SidebarTab::Agents);
        assert_eq!(with_agents[5].label, tr("rail.agents"));
        assert_eq!(with_agents[5].badge, RailBadge::Count(2));
        assert_eq!(
            rail_items(0, 0, false, true, true, true, Some(0))[5].badge,
            RailBadge::None
        );
    }

    #[test]
    fn badges_follow_the_unread_inputs() {
        let _guard = crate::i18n::locale_test_lock();
        apply_locale("en");
        let items = rail_items(3, 5, true, true, true, true, None);
        assert_eq!(items[0].badge, RailBadge::Count(3));
        assert_eq!(items[1].badge, RailBadge::Count(5));
        assert_eq!(items[2].badge, RailBadge::Dot);
        assert_eq!(items[3].badge, RailBadge::None);
        assert_eq!(items[4].badge, RailBadge::None);
        let quiet = rail_items(0, 0, false, true, true, true, None);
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
            labels(rail_items(3, 120, true, true, true, true, Some(2))),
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
            labels(rail_items(0, 0, true, false, false, false, Some(0))),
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
            let items = rail_items(0, 0, false, true, true, true, Some(0));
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
