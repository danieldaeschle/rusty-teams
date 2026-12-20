use gpui_kit::assets::IconName;
use gpui_kit::component::{
    button::{Button, ButtonVariants as _},
    menu::{DropdownMenu as _, PopupMenu},
    tooltip::Tooltip,
    v_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::avatar::person_avatar;
use super::connection_banner::BANNER_HEIGHT;
use super::shell::MEETING_BANNER_HEIGHT;
use super::shortcuts::keys_for_label;
use super::sidebar::{SidebarTab, SidebarView};
use super::status_menu::{MENU_WIDTH, switch_row};
use super::title_bar::TITLE_BAR_HEIGHT;
use super::widgets::{RAIL_BADGE, badge_pill, filled_icon, icon};
use crate::activity::ActivityCenter;
use crate::agents::{AgentRuns, runs_handle};
use crate::app_state::{AppEvent, AppState};
use crate::data::AvatarState;
use crate::i18n::tr;
use crate::loaded_accounts::{AccountOrgs, accounts_with_orgs, show_account, show_org};
use crate::sidebar_model::{any_unread_channel, unread_chat_count};
use crate::theme;
use app_base::accounts::Slot;
use app_base::orgs::Org;
use app_ui_kit::layout::{ISLAND_GAP, RAIL_ITEM_WIDTH, RAIL_WIDTH, rail_collapsed};

const ITEM_HEIGHT: f32 = 52.;
const ITEM_GAP: f32 = 2.;
const ICON_SIZE: f32 = 20.;
const LABEL_INSET: f32 = 2.;
const LABEL_HEIGHT: f32 = 12.;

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
            badge: count_badge_for(unread_chats),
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

fn display_label(item: &RailItem) -> String {
    match item.tab {
        SidebarTab::Chats => tr("rail.chat_short"),
        SidebarTab::Calendar => tr("rail.calendar_short"),
        _ => item.label.clone(),
    }
}

/// Turns on the experimental account group at the bottom of the rail for one run; Settings >
/// Accounts and orgs turns it on for good. Not a Teams feature: Teams switches accounts and orgs
/// from the profile picture menu.
pub const ACCOUNT_RAIL_FLAG: &str = "--experimental-account-rail";

/// Present when the app started with [`ACCOUNT_RAIL_FLAG`].
pub struct AccountRail;

impl Global for AccountRail {}

pub fn enable_account_rail(cx: &mut App) {
    cx.set_global(AccountRail);
}

/// Whether the start flag turns the account group on for this run, whatever the setting says.
pub fn account_rail_forced(cx: &App) -> bool {
    cx.has_global::<AccountRail>()
}

/// Whether the rail shows the account group: the start flag, else Settings > Accounts and orgs.
pub fn account_rail_on(cx: &App) -> bool {
    account_rail_forced(cx) || crate::loaded_accounts::account_rail_saved(cx)
}

pub(crate) const APPS_TAG: &str = "shell/islands/rail/apps";
pub(crate) const ACCOUNTS_TAG: &str = "shell/islands/rail/accounts";
pub(crate) const ACCOUNTS_ICONS_TAG: &str = "shell/islands/rail/accounts/icons";
pub(crate) const ACCOUNTS_SHOWN_TAG: &str = "shell/islands/rail/accounts/icons/shown";
pub(crate) const ACCOUNTS_MORE_TAG: &str = "shell/islands/rail/accounts/icons/more";
const ACCOUNT_SLOT_HEIGHT: f32 = 44.;
const ACCOUNT_SLOT_GAP: f32 = 2.;
const ACCOUNT_AVATAR_SIZE: f32 = 32.;
const ORG_TILE_RADIUS: f32 = 8.;
const SEPARATOR_INSET: f32 = 6.;
const SEPARATOR_WIDTH: f32 = 32.;
const SEPARATOR_SPACE: f32 = 2. * SEPARATOR_INSET + 1.;
/// The line between two accounts' icons, inside the icon column.
const ACCOUNT_SEPARATOR_INSET: f32 = 3.;
const ACCOUNT_SEPARATOR_WIDTH: f32 = 24.;
const ACCOUNT_SEPARATOR_SPACE: f32 = 2. * ACCOUNT_SEPARATOR_INSET + 1.;
const SIGN_IN_SIZE: f32 = 14.;
const SIGN_IN_ICON_SIZE: f32 = 10.;
/// The connection banner above the islands and the gap below it.
const BANNER_SPACE: f32 = BANNER_HEIGHT + ISLAND_GAP;

/// What an account group icon shows when clicked. Accounts go by their slot, not their place in
/// the list: a menu open while an account goes must not pick its neighbour.
#[derive(Debug, Clone, PartialEq, Eq)]
enum AccountTarget {
    /// The account, in the org it showed last.
    Account(Slot),
    /// This org of the account.
    Org(Slot, Org),
}

impl AccountTarget {
    fn account(&self) -> &Slot {
        match self {
            AccountTarget::Account(slot) | AccountTarget::Org(slot, _) => slot,
        }
    }

    /// Deferred, so a click during an update of the loaded accounts is safe.
    fn switch(&self, cx: &mut App) {
        match self {
            AccountTarget::Account(slot) => show_account(slot.clone(), cx),
            AccountTarget::Org(slot, org) => show_org(slot.clone(), org.clone(), cx),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum IconFace {
    /// The signed-in person's picture or initials.
    Person {
        user_id: Option<String>,
        name: String,
    },
    /// Org initials on a tile, like a team's.
    Org { id: String, name: String },
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct AccountIcon {
    target: AccountTarget,
    /// The account's place in the list when the icons were built, for its picture and its hue.
    index: usize,
    /// The org's place in its account, for its shade of the account's hue.
    shade: usize,
    face: IconFace,
    /// Org and account, for the tooltip and the "more" menu's row.
    label: String,
    /// Chats with new messages, as the account menu counts them.
    badge: usize,
    /// The window's org: highlighted, and it keeps a place when the group runs out of room.
    current: bool,
    sign_in: bool,
}

/// What an icon is called: the org as the account menu names it, then the account.
fn icon_label(org: Option<&str>, account: &str) -> String {
    match org {
        Some(org) if !org.is_empty() => format!("{org} \u{2014} {account}"),
        _ => account.to_owned(),
    }
}

/// The account group's icons, in the account menu's order: one per org of an account with
/// several, else one for the account. None with the group off, or with a single icon.
fn account_icons(enabled: bool, accounts: &[AccountOrgs]) -> Vec<AccountIcon> {
    if !enabled {
        return Vec::new();
    }
    let mut icons = Vec::new();
    for account in accounts {
        let row = &account.row;
        if account.orgs.is_empty() {
            let (user_id, name) = match &account.me {
                Some((user_id, name)) => (Some(user_id.clone()), name.clone()),
                None => (None, row.label.clone()),
            };
            icons.push(AccountIcon {
                target: AccountTarget::Account(row.slot.clone()),
                index: row.index,
                shade: 0,
                face: IconFace::Person { user_id, name },
                label: icon_label(account.home_org.as_deref(), &row.label),
                badge: if row.shown { 0 } else { row.unread },
                current: row.shown,
                sign_in: false,
            });
            continue;
        }
        for (shade, org) in account.orgs.iter().enumerate() {
            let current = row.shown && org.active;
            icons.push(AccountIcon {
                target: AccountTarget::Org(row.slot.clone(), org.org.clone()),
                index: row.index,
                shade,
                face: IconFace::Org {
                    id: org.org.id.clone(),
                    name: org.org.name.clone(),
                },
                label: icon_label(Some(&org_label(&org.org)), &row.label),
                badge: if current { 0 } else { org.unread },
                current,
                sign_in: org.sign_in,
            });
        }
    }
    if icons.len() < 2 {
        icons.clear();
    }
    icons
}

/// The account menu's name for an org.
fn org_label(org: &Org) -> String {
    if org.guest {
        tr("status_menu.guest_org").replace("%{name}", &org.name)
    } else {
        org.name.clone()
    }
}

/// The room the account group has: the rail below the title bar and the banners `above` the
/// islands, above the islands' bottom gap, less the app items. A `folded` rail sits in the
/// title bar menu's flyout, which keeps a gap above it too. Known before layout, so the group
/// needs no measuring frame.
fn group_height(window_height: f32, above: f32, folded: bool, app_items: usize) -> f32 {
    let flyout = if folded { ISLAND_GAP } else { 0. };
    let rail = window_height - TITLE_BAR_HEIGHT - above - ISLAND_GAP - flyout;
    let apps = app_items as f32 * ITEM_HEIGHT + app_items.saturating_sub(1) as f32 * ITEM_GAP;
    rail - apps
}

/// Whether a separator goes between the visible icons `before` and `after`: they belong to
/// different accounts.
fn separates(icons: &[AccountIcon], before: usize, after: usize) -> bool {
    icons[before].target.account() != icons[after].target.account()
}

/// The height of the icon column showing `visible`, with a separator between accounts and
/// "more" last when `more`.
fn column_height(icons: &[AccountIcon], visible: &[usize], more: bool) -> f32 {
    let separators = visible
        .windows(2)
        .filter(|pair| separates(icons, pair[0], pair[1]))
        .count();
    let slots = visible.len() + usize::from(more);
    let children = slots + separators;
    if children == 0 {
        return 0.;
    }
    slots as f32 * ACCOUNT_SLOT_HEIGHT
        + separators as f32 * ACCOUNT_SEPARATOR_SPACE
        + (children - 1) as f32 * ACCOUNT_SLOT_GAP
}

/// The icons shown in a group `height` high, and the ones behind the "more" icon: all of them
/// when they fit, else the most first ones that fit beside "more", the window's org taking the
/// last place when it would go behind it. Without room for an icon and "more" the window's org
/// shows alone; without room for one icon the group shows nothing.
fn fit_icons(icons: &[AccountIcon], height: f32) -> (Vec<usize>, Vec<usize>) {
    let room = height - SEPARATOR_SPACE;
    let all: Vec<usize> = (0..icons.len()).collect();
    if column_height(icons, &all, false) <= room {
        return (all, Vec::new());
    }
    let current = icons.iter().position(|icon| icon.current);
    for shown in (1..icons.len()).rev() {
        let mut visible: Vec<usize> = (0..shown).collect();
        if let Some(current) = current
            && current >= shown
        {
            visible[shown - 1] = current;
        }
        if column_height(icons, &visible, true) <= room {
            let hidden = all
                .into_iter()
                .filter(|index| !visible.contains(index))
                .collect();
            return (visible, hidden);
        }
    }
    let alone = vec![current.unwrap_or(0)];
    if !icons.is_empty() && column_height(icons, &alone, false) <= room {
        return (alone, Vec::new());
    }
    (Vec::new(), Vec::new())
}

fn tooltip_text(item: &RailItem) -> SharedString {
    match keys_for_label(item.shortcut_label) {
        Some(keys) => format!("{} ({keys})", item.label).into(),
        None => item.label.clone().into(),
    }
}

/// What the shell hears from the rail.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RailEvent {
    /// An entry of the account group's "more" menu was picked. The folded rail's flyout closes
    /// on a release inside it, but the menu is over the flyout: the release on an entry never
    /// reaches it, and a pick that leaves the window as it is would leave the flyout open.
    AccountPicked,
}

impl EventEmitter<RailEvent> for RailView {}

pub struct RailView {
    state: Entity<AppState>,
    activity: Entity<ActivityCenter>,
    sidebar: Entity<SidebarView>,
    runs: Option<Entity<AgentRuns>>,
    /// Every loaded account's home org, watched for the group's badges and pictures.
    watched_homes: Vec<Entity<AppState>>,
    _home_observations: Vec<Subscription>,
    _observations: Vec<Subscription>,
}

fn item_element(item: &RailItem, active: bool) -> Stateful<Div> {
    let tooltip = tooltip_text(item);
    let color = if active {
        theme::accent_text()
    } else {
        theme::text_muted()
    };
    div()
        .id(SharedString::from(format!("rail-{}", item.label)))
        .relative()
        .w(px(RAIL_ITEM_WIDTH))
        .h(px(ITEM_HEIGHT))
        .flex()
        .flex_col()
        .flex_none()
        .items_center()
        .justify_center()
        .pt(px(2.))
        .gap(px(4.))
        .rounded(px(10.))
        .cursor_pointer()
        .when(active, |button| button.bg(theme::surface_raised()))
        .when(!active, |button| {
            button.hover(|button| button.bg(theme::row_hover()))
        })
        .child(if active {
            filled_icon(item.icon, ICON_SIZE, color)
        } else {
            icon(item.icon, ICON_SIZE, color)
        })
        .child(
            div()
                .max_w(px(RAIL_ITEM_WIDTH - 2. * LABEL_INSET))
                .truncate()
                .h(px(LABEL_HEIGHT))
                .text_size(px(9.))
                .line_height(px(LABEL_HEIGHT))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(color)
                .child(display_label(item)),
        )
        .children(badge(item.badge))
        .tooltip(move |window, cx| Tooltip::new(tooltip.clone()).build(window, cx))
}

impl RailView {
    pub fn new(
        state: Entity<AppState>,
        activity: Entity<ActivityCenter>,
        sidebar: Entity<SidebarView>,
        cx: &mut Context<Self>,
    ) -> Self {
        let mut observations = vec![
            cx.subscribe(&state, |_, _, event: &AppEvent, cx| {
                if rail_event(event) {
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
        // Always: the setting turns the account group on and off while the app runs.
        if let Some(accounts) = crate::loaded_accounts::handle(cx) {
            observations.push(cx.observe(&accounts, |_, _, cx| cx.notify()));
        }
        RailView {
            state,
            activity,
            sidebar,
            runs,
            watched_homes: Vec::new(),
            _home_observations: Vec::new(),
            _observations: observations,
        }
    }

    /// Re-renders when an account's home org changes: its unread chats, its guest orgs' unread
    /// chats (shared into it), its sign-in marks and its picture live there.
    fn watch_homes(&mut self, cx: &mut Context<Self>) {
        let homes = crate::loaded_accounts::homes(cx);
        if homes == self.watched_homes {
            return;
        }
        self._home_observations = homes
            .iter()
            .map(|home| cx.observe(home, |_, _, cx| cx.notify()))
            .collect();
        self.watched_homes = homes;
    }

    /// The account group: as many icons as fit below the app items, then "more" for the rest.
    /// It takes the room the app items leave and never pushes them.
    fn account_group(
        &self,
        icons: &[AccountIcon],
        height: f32,
        rail: WeakEntity<RailView>,
        cx: &App,
    ) -> Div {
        let (visible, hidden) = fit_icons(icons, height);
        let group = v_flex()
            .debug_selector(|| ACCOUNTS_TAG.into())
            .relative()
            .flex_1()
            .min_h_0()
            .w(px(RAIL_ITEM_WIDTH))
            .items_center()
            .justify_end()
            .overflow_hidden();
        if visible.is_empty() {
            return group;
        }
        let homes = &self.watched_homes;
        group
            .child(
                div()
                    .flex_none()
                    .w(px(SEPARATOR_WIDTH))
                    .h(px(1.))
                    .my(px(SEPARATOR_INSET))
                    .bg(theme::border()),
            )
            .child(
                v_flex()
                    .debug_selector(|| ACCOUNTS_ICONS_TAG.into())
                    .flex_none()
                    .items_center()
                    .gap(px(ACCOUNT_SLOT_GAP))
                    .children(visible.iter().enumerate().flat_map(|(place, &index)| {
                        let separator = (place > 0 && separates(icons, visible[place - 1], index))
                            .then(account_separator);
                        separator.into_iter().chain([account_icon_element(
                            &icons[index],
                            homes,
                            cx,
                        )])
                    }))
                    .when(!hidden.is_empty(), |column| {
                        column.child(more_icon(icons, &hidden, rail))
                    }),
            )
    }

    fn item(&self, item: &RailItem, active: bool) -> AnyElement {
        let tab = item.tab;
        let sidebar = self.sidebar.clone();
        item_element(item, active)
            .on_click(move |_, _, cx| {
                sidebar.update(cx, |sidebar, cx| sidebar.open_tab(tab, cx));
            })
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
            // The live meeting strip above the islands takes room from the account group.
            | AppEvent::LiveMeeting
            | AppEvent::Call
    )
}

fn badge(badge: RailBadge) -> Option<Div> {
    Some(match badge {
        RailBadge::None => return None,
        RailBadge::Dot => div()
            .absolute()
            .top(px(8.))
            .left(px(31.))
            .size(px(7.))
            .rounded_full()
            .bg(theme::accent()),
        RailBadge::Count(count) => {
            badge_pill(count, RAIL_BADGE, theme::accent(), theme::on_accent())
                .absolute()
                .top(px(5.))
                .left(px(28.))
        }
    })
}

/// The line between two accounts' icons.
fn account_separator() -> AnyElement {
    div()
        .flex_none()
        .w(px(ACCOUNT_SEPARATOR_WIDTH))
        .h(px(1.))
        .my(px(ACCOUNT_SEPARATOR_INSET))
        .bg(theme::border())
        .into_any_element()
}

/// Lightness steps of an account's hue for its orgs: the home org takes the hue itself, the
/// others alternate darker and lighter.
const SHADE_STEPS: [f32; 6] = [0., -0.06, 0.03, -0.11, 0.055, -0.16];
/// Bounds that keep the shades apart; the steps stay inside them for the whole palette.
const SHADE_LIGHTNESS: (f32, f32) = (0.08, 0.5);

/// The tile colour of the org at `shade` in the account at `account`: one palette hue per
/// account, a lighter or darker shade of it per org. Dark enough for white initials in every
/// theme.
fn tile_color(account: usize, shade: usize) -> Hsla {
    let base = theme::avatar_color(account);
    let step = SHADE_STEPS[shade % SHADE_STEPS.len()];
    let (low, high) = SHADE_LIGHTNESS;
    hsla(base.h, base.s, (base.l + step).clamp(low, high), 1.)
}

/// Initials on a tile of `color`; round for an account, rounded square for an org.
fn initials_tile(initials: String, color: Hsla, radius: f32) -> AnyElement {
    div()
        .size(px(ACCOUNT_AVATAR_SIZE))
        .flex_none()
        .flex()
        .items_center()
        .justify_center()
        .rounded(px(radius))
        .bg(color)
        .text_color(theme::white())
        .text_size(px((ACCOUNT_AVATAR_SIZE * 0.4).round()))
        .font_weight(FontWeight::SEMIBOLD)
        .child(initials)
        .into_any_element()
}

fn account_face(icon: &AccountIcon, homes: &[Entity<AppState>], cx: &App) -> AnyElement {
    let color = tile_color(icon.index, icon.shade);
    match &icon.face {
        IconFace::Person { user_id, name } => {
            let directory = homes.get(icon.index).map(|home| &home.read(cx).directory);
            let photo = directory
                .zip(user_id.as_deref())
                .is_some_and(|(directory, id)| {
                    matches!(
                        directory.avatar(id),
                        Some(AvatarState::Ready(_) | AvatarState::Icon(_))
                    )
                });
            match directory {
                Some(directory) if photo => {
                    person_avatar(directory, user_id.as_deref(), name, ACCOUNT_AVATAR_SIZE)
                }
                _ => initials_tile(
                    crate::format::initials(name),
                    color,
                    ACCOUNT_AVATAR_SIZE / 2.,
                ),
            }
        }
        IconFace::Org { name, .. } => {
            initials_tile(crate::format::team_initials(name), color, ORG_TILE_RADIUS)
        }
    }
}

fn account_icon_element(entry: &AccountIcon, homes: &[Entity<AppState>], cx: &App) -> AnyElement {
    let index = entry.index;
    let id = match &entry.target {
        AccountTarget::Account(_) => format!("rail-account-{index}"),
        AccountTarget::Org(_, org) => format!("rail-account-{index}-org-{}", org.id),
    };
    let tooltip: SharedString = if entry.sign_in {
        format!("{}\n{}", entry.label, tr("status_menu.org_sign_in")).into()
    } else {
        entry.label.clone().into()
    };
    let target = entry.target.clone();
    div()
        .id(SharedString::from(id))
        .relative()
        .w(px(RAIL_ITEM_WIDTH))
        .h(px(ACCOUNT_SLOT_HEIGHT))
        .flex()
        .flex_none()
        .items_center()
        .justify_center()
        .rounded(px(10.))
        .cursor_pointer()
        .when(entry.current, |slot| {
            slot.debug_selector(|| ACCOUNTS_SHOWN_TAG.into())
        })
        .when(entry.current, |slot| slot.bg(theme::surface_raised()))
        .when(!entry.current, |slot| {
            slot.hover(|slot| slot.bg(theme::row_hover()))
        })
        .child(account_face(entry, homes, cx))
        .children(badge(count_badge_for(entry.badge)))
        // The account menu's sign for an org that needs the user to sign in again.
        .when(entry.sign_in, |slot| {
            slot.child(
                div()
                    .absolute()
                    .bottom(px(2.))
                    .right(px(6.))
                    .size(px(SIGN_IN_SIZE))
                    .flex()
                    .items_center()
                    .justify_center()
                    .rounded_full()
                    .bg(theme::background())
                    .child(icon(
                        IconName::TriangleAlert,
                        SIGN_IN_ICON_SIZE,
                        theme::amber(),
                    )),
            )
        })
        .tooltip(move |window, cx| Tooltip::new(tooltip.clone()).build(window, cx))
        .on_click(move |_, _, cx| target.switch(cx))
        .into_any_element()
}

/// The icons that did not fit, behind one icon with their unread chats added up; its menu lists
/// them like the account menu's rows.
fn more_icon(icons: &[AccountIcon], hidden: &[usize], rail: WeakEntity<RailView>) -> AnyElement {
    let unread = hidden.iter().map(|&index| icons[index].badge).sum();
    let rows: Vec<AccountIcon> = hidden.iter().map(|&index| icons[index].clone()).collect();
    div()
        .debug_selector(|| ACCOUNTS_MORE_TAG.into())
        .relative()
        .flex_none()
        .w(px(RAIL_ITEM_WIDTH))
        .h(px(ACCOUNT_SLOT_HEIGHT))
        // The folded rail's flyout closes on a release inside it: the menu opens instead.
        .on_mouse_up(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .child(
            Button::new("rail-accounts-more")
                .ghost()
                .p_0()
                .w(px(RAIL_ITEM_WIDTH))
                .h(px(ACCOUNT_SLOT_HEIGHT))
                .rounded(px(10.))
                .tooltip(tr("rail.accounts_more"))
                .child(icon(IconName::Ellipsis, ICON_SIZE, theme::text_muted()))
                .dropdown_menu_with_anchor(Anchor::BottomLeft, move |popup, _, _| {
                    more_menu(popup, &rows, &rail)
                }),
        )
        .children(badge(count_badge_for(unread)))
        .into_any_element()
}

fn more_menu(popup: PopupMenu, rows: &[AccountIcon], rail: &WeakEntity<RailView>) -> PopupMenu {
    let mut popup = popup.min_w(px(MENU_WIDTH));
    let mut account = None;
    for row in rows {
        let slot = row.target.account();
        if account.is_some_and(|account| account != slot) {
            popup = popup.separator();
        }
        account = Some(slot);
        let target = row.target.clone();
        let rail = rail.clone();
        popup = popup.item(
            switch_row(row.label.clone(), row.sign_in, row.badge)
                .checked(row.current)
                .on_click(move |_, _, cx| {
                    target.switch(cx);
                    rail.update(cx, |_, cx| cx.emit(RailEvent::AccountPicked))
                        .ok();
                }),
        );
    }
    popup
}

/// The height of the banners the shell shows above the islands.
fn banners_above(state: &AppState) -> f32 {
    let connection = if state.connection_banner_text().is_some() {
        BANNER_SPACE
    } else {
        0.
    };
    let meeting = if state.meeting_banner().is_some() {
        MEETING_BANNER_HEIGHT
    } else {
        0.
    };
    connection + meeting
}

impl Render for RailView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let active = self.sidebar.read(cx).tab();
        let activity_unread = self.activity.read(cx).feed().bell_count()
            + crate::agent_api::unseen_proposal_count(cx);
        let (unread_chats, channel_dot, calendar, show_channels, calls, show_agents, above) = {
            let state = self.state.read(cx);
            let caps = state.mode.capabilities();
            (
                unread_chat_count(&state.sidebar.chats),
                any_unread_channel(&state.sidebar),
                state.calendar_available(),
                caps.teams_and_channels,
                caps.calls(),
                caps.mcp_agents,
                banners_above(state),
            )
        };
        let agents = if show_agents {
            self.agents_running(cx)
        } else {
            None
        };
        let items = rail_items(
            activity_unread,
            unread_chats as usize,
            channel_dot,
            calendar,
            show_channels,
            calls,
            agents,
        );
        let icons = if account_rail_on(cx) {
            self.watch_homes(cx);
            account_icons(true, &accounts_with_orgs(cx))
        } else {
            Vec::new()
        };
        let rail = v_flex()
            .debug_selector(|| "shell/islands/rail".into())
            .w(px(RAIL_WIDTH))
            .h_full()
            .flex_none()
            .items_center()
            .pt(px(0.));
        let viewport = window.viewport_size();
        let height = group_height(
            f32::from(viewport.height),
            above,
            rail_collapsed(f32::from(viewport.width)),
            items.len(),
        );
        let items = items.iter().map(|item| self.item(item, item.tab == active));
        if icons.is_empty() {
            return rail.gap(px(ITEM_GAP)).children(items);
        }
        rail.child(
            v_flex()
                .debug_selector(|| APPS_TAG.into())
                .flex_none()
                .items_center()
                .gap(px(ITEM_GAP))
                .children(items),
        )
        .child(self.account_group(&icons, height, cx.weak_entity(), cx))
    }
}

#[cfg(test)]
mod tests {
    use app_base::orgs::Org;
    use app_base::ui_locale::apply_locale;

    use app_base::accounts::Slot;
    use gpui_kit::TestAppContext;

    use super::{
        ACCOUNT_SEPARATOR_SPACE, ACCOUNT_SLOT_GAP, ACCOUNT_SLOT_HEIGHT, AccountIcon, AccountTarget,
        BANNER_SPACE, IconFace, MEETING_BANNER_HEIGHT, RailBadge, SEPARATOR_SPACE, SHADE_STEPS,
        account_icons, column_height, count_badge_for, display_label, fit_icons, group_height,
        rail_items, separates, tile_color, tooltip_text,
    };
    use crate::i18n::tr;
    use crate::loaded_accounts::tests::{FIRST, SECOND, demo_accounts, guest, slot, two_accounts};
    use crate::loaded_accounts::{AccountOrgs, AccountRow, OrgRow, accounts_with_orgs};
    use crate::views::sidebar::SidebarTab;
    use gpui_kit::Hsla;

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
    fn french_rail_uses_short_labels_and_preserves_full_tooltips() {
        let _guard = crate::i18n::locale_test_lock();
        apply_locale("fr");
        let items = rail_items(0, 0, false, true, true, true, None);
        let chat = items
            .iter()
            .find(|item| item.tab == SidebarTab::Chats)
            .unwrap();
        let calendar = items
            .iter()
            .find(|item| item.tab == SidebarTab::Calendar)
            .unwrap();
        assert_eq!(display_label(chat), "Tchat");
        assert_eq!(display_label(calendar), "Agenda");
        assert_eq!(chat.label, "Conversation");
        assert_eq!(calendar.label, "Calendrier");
        assert!(tooltip_text(chat).starts_with("Conversation"));
        assert!(tooltip_text(calendar).starts_with("Calendrier"));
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
    fn every_item_shows_its_shortcut_in_the_tooltip() {
        let _guard = crate::i18n::locale_test_lock();
        let modifier = if cfg!(target_os = "macos") {
            "Cmd"
        } else {
            "Ctrl"
        };
        for locale in ["en", "fr"] {
            apply_locale(locale);
            let shift = tr("shortcuts.key.shift");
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
                    format!("{} ({modifier}+{shift}+4)", tr("rail.calendar")),
                    format!("{} ({modifier}+5)", tr("rail.calls")),
                    format!("{} ({modifier}+6)", tr("rail.agents")),
                ]
            );
        }
    }

    fn org(id: &str, name: &str, guest: bool) -> Org {
        Org {
            id: id.to_owned(),
            name: name.to_owned(),
            guest,
        }
    }

    fn org_row(org: Org, unread: usize, active: bool, sign_in: bool) -> OrgRow {
        OrgRow {
            org,
            unread,
            active,
            sign_in,
        }
    }

    fn account_slot(index: usize) -> Slot {
        Some(format!("account-{index}"))
    }

    fn account(index: usize, unread: usize, shown: bool, orgs: Vec<OrgRow>) -> AccountOrgs {
        AccountOrgs {
            row: AccountRow {
                index,
                slot: account_slot(index),
                label: format!("user{index}@example.com"),
                signed_in: true,
                unread,
                shown,
            },
            me: Some((format!("user-{index}"), format!("User {index}"))),
            home_org: Some(format!("Home {index}")),
            orgs,
        }
    }

    /// The shown account with three orgs, the window on its home org, an account with one, and
    /// another account with two orgs behind them.
    fn three_accounts() -> Vec<AccountOrgs> {
        vec![
            account(
                0,
                3,
                true,
                vec![
                    org_row(org("home", "Contoso", false), 2, true, false),
                    org_row(org("fab", "Fabrikam", true), 1, false, false),
                    org_row(org("north", "Northwind", true), 0, false, true),
                ],
            ),
            account(1, 3, false, Vec::new()),
            account(
                2,
                5,
                false,
                vec![
                    org_row(org("home-2", "Litware", false), 4, true, false),
                    org_row(org("fab", "Fabrikam", true), 1, false, false),
                ],
            ),
        ]
    }

    #[test]
    fn an_account_with_several_orgs_gets_one_icon_per_org_and_one_with_its_home_org_alone() {
        let _guard = crate::i18n::locale_test_lock();
        apply_locale("en");
        let icons = account_icons(true, &three_accounts());
        let targets: Vec<_> = icons.iter().map(|icon| icon.target.clone()).collect();
        assert_eq!(
            targets,
            [
                AccountTarget::Org(account_slot(0), org("home", "Contoso", false)),
                AccountTarget::Org(account_slot(0), org("fab", "Fabrikam", true)),
                AccountTarget::Org(account_slot(0), org("north", "Northwind", true)),
                AccountTarget::Account(account_slot(1)),
                AccountTarget::Org(account_slot(2), org("home-2", "Litware", false)),
                AccountTarget::Org(account_slot(2), org("fab", "Fabrikam", true)),
            ]
        );
        assert_eq!(
            icons.iter().map(|icon| icon.index).collect::<Vec<_>>(),
            [0, 0, 0, 1, 2, 2]
        );
        assert_eq!(
            icons[3].face,
            IconFace::Person {
                user_id: Some("user-1".to_owned()),
                name: "User 1".to_owned()
            }
        );
        assert_eq!(
            icons[1].face,
            IconFace::Org {
                id: "fab".to_owned(),
                name: "Fabrikam".to_owned()
            }
        );
    }

    #[test]
    fn every_icon_names_its_org_and_account() {
        let _guard = crate::i18n::locale_test_lock();
        apply_locale("en");
        let labels: Vec<_> = account_icons(true, &three_accounts())
            .into_iter()
            .map(|icon| icon.label)
            .collect();
        assert_eq!(
            labels,
            [
                "Contoso \u{2014} user0@example.com",
                "Fabrikam (Guest) \u{2014} user0@example.com",
                "Northwind (Guest) \u{2014} user0@example.com",
                "Home 1 \u{2014} user1@example.com",
                "Litware \u{2014} user2@example.com",
                "Fabrikam (Guest) \u{2014} user2@example.com",
            ]
        );
        let mut unknown = account(1, 0, false, Vec::new());
        unknown.home_org = None;
        let icons = account_icons(true, &[account(0, 0, true, Vec::new()), unknown]);
        assert_eq!(icons[1].label, "user1@example.com");
    }

    #[test]
    fn only_the_window_org_is_highlighted_and_each_chat_counts_once() {
        let _guard = crate::i18n::locale_test_lock();
        apply_locale("en");
        let icons = account_icons(true, &three_accounts());
        let summary: Vec<_> = icons
            .iter()
            .map(|icon| (icon.current, icon.badge, icon.sign_in))
            .collect();
        assert_eq!(
            summary,
            [
                // The window's org: its chats are in the app items already.
                (true, 0, false),
                (false, 1, false),
                (false, 0, true),
                // An account with only its home org: the account's count.
                (false, 3, false),
                // Each org of another account: its own count.
                (false, 4, false),
                (false, 1, false),
            ]
        );
    }

    #[test]
    fn a_single_icon_or_the_flag_off_shows_no_group() {
        let _guard = crate::i18n::locale_test_lock();
        apply_locale("en");
        assert!(account_icons(false, &three_accounts()).is_empty());
        assert!(account_icons(true, &[]).is_empty());
        assert!(account_icons(true, &[account(0, 0, true, Vec::new())]).is_empty());
        let alone = [
            account(0, 0, true, Vec::new()),
            account(1, 2, false, Vec::new()),
        ];
        let icons = account_icons(true, &alone);
        assert_eq!(icons.len(), 2);
        assert!(icons[0].current);
        assert_eq!(icons[1].badge, 2);
    }

    /// `count` icons, `per_account` to an account, the one at `current` the window's org.
    fn icons(count: usize, per_account: usize, current: usize) -> Vec<AccountIcon> {
        (0..count)
            .map(|index| AccountIcon {
                target: AccountTarget::Account(account_slot(index / per_account)),
                index: index / per_account,
                shade: index % per_account,
                face: IconFace::Person {
                    user_id: None,
                    name: String::new(),
                },
                label: String::new(),
                badge: 0,
                current: index == current,
                sign_in: false,
            })
            .collect()
    }

    /// The group height that holds exactly `slots` icons without separators.
    fn height_for(slots: usize) -> f32 {
        SEPARATOR_SPACE
            + slots as f32 * ACCOUNT_SLOT_HEIGHT
            + slots.saturating_sub(1) as f32 * ACCOUNT_SLOT_GAP
    }

    #[test]
    fn separators_between_accounts_count_in_the_column_height() {
        let one_account = icons(3, 3, 0);
        assert_eq!(
            column_height(&one_account, &[0, 1, 2], false),
            3. * 44. + 2. * 2.
        );
        let three_accounts = icons(3, 1, 0);
        // Two separators of 1 + 2 * 3, each adding a gap of 2.
        assert_eq!(
            column_height(&three_accounts, &[0, 1, 2], false),
            3. * 44. + 2. * 7. + 4. * 2.
        );
        // "More" after the last icon has no separator before it.
        assert_eq!(column_height(&three_accounts, &[0], true), 2. * 44. + 2.);
        assert_eq!(column_height(&three_accounts, &[], false), 0.);
        assert!(separates(&three_accounts, 0, 1));
        assert!(!separates(&one_account, 0, 1));
    }

    #[test]
    fn icons_that_do_not_fit_go_behind_more_and_the_window_org_stays() {
        // One account: no separators.
        let all: Vec<usize> = (0..12).collect();
        assert_eq!(
            fit_icons(&icons(12, 12, 11), height_for(12)),
            (all.clone(), Vec::new())
        );
        assert_eq!(
            fit_icons(&icons(12, 12, 11), height_for(20)),
            (all, Vec::new())
        );
        assert_eq!(
            fit_icons(&icons(12, 12, 11), height_for(4)),
            (vec![0, 1, 11], (2..=10).collect())
        );
        assert_eq!(
            fit_icons(&icons(12, 12, 1), height_for(4)),
            (vec![0, 1, 2], (3..12).collect())
        );
        assert_eq!(
            fit_icons(&icons(3, 3, 2), height_for(2)),
            (vec![2], vec![0, 1])
        );
        // Room for one icon: the window's org alone, no "more"; no room: no group.
        assert_eq!(
            fit_icons(&icons(3, 3, 2), height_for(1)),
            (vec![2], Vec::new())
        );
        assert_eq!(fit_icons(&icons(3, 3, 2), 0.), (Vec::new(), Vec::new()));
    }

    #[test]
    fn separators_take_room_from_the_icons() {
        // Four accounts of three orgs: all twelve need 3 separators more than twelve slots.
        let many = icons(12, 3, 0);
        let all: Vec<usize> = (0..12).collect();
        assert!(!fit_icons(&many, height_for(12)).1.is_empty());
        assert_eq!(
            fit_icons(
                &many,
                height_for(12) + 3. * (ACCOUNT_SEPARATOR_SPACE + ACCOUNT_SLOT_GAP)
            ),
            (all, Vec::new())
        );
        // Five places: four icons and "more" without separators, but the fourth icon starts the
        // second account, so its separator leaves room for three.
        assert_eq!(
            fit_icons(&many, height_for(5)),
            (vec![0, 1, 2], (3..12).collect())
        );
    }

    #[test]
    fn the_group_gets_the_rail_height_the_app_items_leave() {
        // 480 high: 48 title bar, 6 bottom gap, five items of 52 with four gaps of 2.
        assert_eq!(group_height(480., 0., false, 5), 158.);
        // The connection banner takes its 32 and the gap below it.
        assert_eq!(group_height(480., BANNER_SPACE, false, 5), 120.);
        // The live meeting strip takes its 34.
        assert_eq!(group_height(480., MEETING_BANNER_HEIGHT, false, 5), 124.);
        // The folded rail's flyout keeps a gap above the rail.
        assert_eq!(group_height(480., 0., true, 5), 152.);
        // 158 holds three icons of one account; 120 two.
        assert_eq!(
            fit_icons(&icons(3, 3, 0), group_height(480., 0., false, 5))
                .0
                .len(),
            3
        );
        assert_eq!(
            fit_icons(&icons(3, 3, 0), group_height(480., BANNER_SPACE, false, 5))
                .0
                .len(),
            1
        );
    }

    #[test]
    fn each_account_has_its_hue_and_each_org_its_shade() {
        let accounts = crate::theme::avatar_palette_len();
        for account in 0..accounts {
            for other in (account + 1)..accounts {
                assert_ne!(tile_color(account, 0), tile_color(other, 0));
            }
            let shades: Vec<_> = (0..SHADE_STEPS.len())
                .map(|shade| tile_color(account, shade))
                .collect();
            for (index, shade) in shades.iter().enumerate() {
                assert!(
                    !shades[index + 1..].contains(shade),
                    "account {account} repeats a shade"
                );
                assert_eq!(shade.h, tile_color(account, 0).h, "one hue per account");
            }
        }
        assert_eq!(tile_color(1, 2), tile_color(1, 2), "stable");
    }

    fn luminance(color: Hsla) -> f32 {
        let rgb = color.to_rgb();
        let channel = |value: f32| {
            if value <= 0.03928 {
                value / 12.92
            } else {
                ((value + 0.055) / 1.055).powf(2.4)
            }
        };
        0.2126 * channel(rgb.r) + 0.7152 * channel(rgb.g) + 0.0722 * channel(rgb.b)
    }

    #[test]
    fn white_initials_stay_readable_on_every_tile_in_every_theme() {
        for shade in crate::theme::Shade::ALL {
            crate::theme::set_thread_shade(Some(shade));
            let white = luminance(crate::theme::white());
            for account in 0..crate::theme::avatar_palette_len() {
                for org in 0..SHADE_STEPS.len() {
                    let tile = luminance(tile_color(account, org));
                    let contrast = (white + 0.05) / (tile + 0.05);
                    assert!(
                        contrast >= 4.5,
                        "{shade:?} account {account} org {org}: contrast {contrast:.2}"
                    );
                }
            }
        }
        crate::theme::set_thread_shade(None);
    }

    #[gpui_kit::test]
    fn the_demo_accounts_give_three_three_one_and_two_icons_with_lines_between(
        cx: &mut TestAppContext,
    ) {
        let (_accounts, _homes) = demo_accounts("rail-demo", cx);
        let icons = cx.update(|cx| {
            let _guard = crate::i18n::locale_test_lock();
            apply_locale("en");
            account_icons(true, &accounts_with_orgs(cx))
        });
        let per_account: Vec<_> = (0..4)
            .map(|index| icons.iter().filter(|icon| icon.index == index).count())
            .collect();
        assert_eq!(per_account, [3, 3, 1, 2]);
        assert!(matches!(icons[6].target, AccountTarget::Account(_)));
        assert_eq!(
            icons[6].label,
            "Woodgrove Bank \u{2014} rowan.reyes@woodgrove.example"
        );
        assert_eq!(
            icons[8].label,
            "Tailspin Toys (Guest) \u{2014} kai.morgan@adatum.example"
        );
        let all: Vec<usize> = (0..icons.len()).collect();
        let separators = all
            .windows(2)
            .filter(|pair| separates(&icons, pair[0], pair[1]))
            .count();
        assert_eq!(separators, 3);
        assert!(icons[8].badge > 0, "the guest org's new chat");
    }

    #[gpui_kit::test]
    fn the_setting_turns_the_group_on_live_and_orgs_turned_off_leave_it(cx: &mut TestAppContext) {
        let (_accounts, _homes) = demo_accounts("rail-setting", cx);
        cx.update(|cx| assert!(!super::account_rail_on(cx), "off by default"));
        cx.update(|cx| crate::loaded_accounts::set_account_rail(true, cx));
        cx.run_until_parked();
        cx.update(|cx| assert!(super::account_rail_on(cx)));

        let (slot, guest) = cx.update(|cx| {
            let last = accounts_with_orgs(cx).pop().expect("the demo accounts");
            let guest = last
                .orgs
                .iter()
                .find(|row| row.org.guest)
                .map(|row| row.org.clone())
                .expect("a guest org");
            (last.row.slot, guest)
        });
        cx.update(|cx| crate::loaded_accounts::set_org_active(slot, guest, false, cx));
        cx.run_until_parked();
        let icons = cx.update(|cx| {
            let _guard = crate::i18n::locale_test_lock();
            apply_locale("en");
            account_icons(true, &accounts_with_orgs(cx))
        });
        let per_account: Vec<_> = (0..4)
            .map(|index| icons.iter().filter(|icon| icon.index == index).count())
            .collect();
        assert_eq!(per_account, [3, 3, 1, 1], "its home org alone again");
        assert!(matches!(icons[7].target, AccountTarget::Account(_)));

        cx.update(|cx| crate::loaded_accounts::set_account_rail(false, cx));
        cx.run_until_parked();
        cx.update(|cx| assert!(!super::account_rail_on(cx)));
        cx.update(super::enable_account_rail);
        cx.update(|cx| assert!(super::account_rail_on(cx), "the start flag wins"));
    }

    #[gpui_kit::test]
    fn a_click_switches_in_place_even_while_the_accounts_update(cx: &mut TestAppContext) {
        let (accounts, first, second) = two_accounts(cx);
        let second_guest = guest(&second, cx);
        // The first account with its home org alone: one icon for the account.
        cx.update(|cx| {
            first.update(cx, |state, _| {
                let home = state.orgs.list[0].clone();
                state.orgs.replace_list(vec![home]);
            })
        });
        let icons = cx.update(|cx| {
            let _guard = crate::i18n::locale_test_lock();
            apply_locale("en");
            account_icons(true, &accounts_with_orgs(cx))
        });
        let shown = |cx: &mut TestAppContext| {
            cx.update(|cx| {
                let state = accounts.read(cx).shown(cx).expect("an account is shown");
                let index = crate::loaded_accounts::rows(cx)
                    .iter()
                    .position(|row| row.shown);
                (index, state.read(cx).org().cloned())
            })
        };
        let org_click = icons
            .iter()
            .map(|icon| icon.target.clone())
            .find(|target| *target == AccountTarget::Org(slot(SECOND), second_guest.clone()))
            .expect("the other account's guest org has an icon");
        // A click landing while the loaded accounts are being updated.
        cx.update(|cx| accounts.update(cx, |_, cx| org_click.switch(cx)));
        cx.run_until_parked();
        assert_eq!(shown(cx), (Some(1), Some(second_guest)));

        let account_click = icons[0].target.clone();
        assert_eq!(account_click, AccountTarget::Account(slot(FIRST)));
        // And while a state they hold is being updated.
        cx.update(|cx| first.update(cx, |_, cx| account_click.switch(cx)));
        cx.run_until_parked();
        let home = cx.update(|cx| first.read(cx).org().cloned());
        assert_eq!(shown(cx), (Some(0), home));
        cx.update(|cx| assert_eq!(accounts.read(cx).shown(cx), Some(first.clone())));
    }
}
