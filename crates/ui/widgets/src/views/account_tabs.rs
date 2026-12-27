//! The experimental account tabs across the title bar: one slim tab per loaded account, behind
//! `--experimental-account-tabs`. Not a Teams feature, like the account rail: Teams switches
//! accounts from the profile picture menu.

use std::collections::HashMap;

use app_base::accounts::Slot;
use app_base::orgs::Org;
use gpui_kit::assets::IconName;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::menu::{DropdownMenu as _, PopupMenu, PopupMenuItem};
use gpui_kit::component::{h_flex, tooltip::Tooltip, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::title_bar::{BarMetrics, ROW_GAP as BAR_ROW_GAP};
use super::widgets::{RAIL_BADGE, badge_pill, icon};
use crate::app_state::AppState;
use crate::format;
use crate::i18n::tr;
use crate::loaded_accounts::{
    AccountModuleCounts, AccountRow, account_settings, account_tabs_on, accounts_with_orgs,
    expanded_tabs_on, homes, module_counts, observe, rows, set_org_active, show_account, show_org,
};
use crate::theme;

const TAB_HEIGHT: f32 = 28.;
/// A tab truncates its label beyond this, so several accounts fit beside the search field.
const TAB_MAX_WIDTH: f32 = 160.;
/// An expanded tab carries the module icon row under the name, so it takes more room.
const EXPANDED_TAB_HEIGHT: f32 = 80.;
const EXPANDED_TAB_MAX_WIDTH: f32 = 240.;
const AVATAR_SIZE: f32 = 20.;
const TAB_GAP: f32 = 4.;
const TAB_INSET: f32 = 8.;
const TAB_RADIUS: f32 = 6.;
/// The gap between the name row and the module icon row of an expanded tab.
const EXPANDED_ROW_GAP: f32 = 4.;
const MODULE_ICON_SIZE: f32 = 14.;
const MODULE_GAP: f32 = 6.;
const MODULE_COUNT_SIZE: f32 = 10.;
/// The chevron that marks the active tab's dropdown.
const CHEVRON_SIZE: f32 = 10.;
const ROW_GAP: f32 = 8.;
/// The dropdown stays readable when every org name is short.
const MENU_MIN_WIDTH: f32 = 200.;
/// An icon tab: the avatar alone, for when the full tabs do not fit the title bar.
const ICON_TAB_WIDTH: f32 = AVATAR_SIZE + 2. * TAB_INSET;
/// The "More accounts" entry takes an icon tab's room.
const OVERFLOW_WIDTH: f32 = ICON_TAB_WIDTH;
/// The ellipsis of the "More accounts" entry.
const OVERFLOW_ICON_SIZE: f32 = 14.;
/// The badge on an icon tab rides the avatar's corner, like the rail's icons.
const ICON_BADGE_TOP: f32 = -4.;
const ICON_BADGE_RIGHT: f32 = -5.;

/// One loaded account as a tab shows it.
struct AccountTab {
    row: AccountRow,
    /// Who is signed in to the account's home org: user id and name, for its picture.
    me: Option<(String, String)>,
    /// The account's per-module unread. The slim tab badges the total only; the expanded tab
    /// shows each module.
    counts: AccountModuleCounts,
    /// The tab owns the org dropdown: the shown account's, when it has more than its home org.
    org_menu: bool,
}

/// One module icon of an expanded tab: the rail's icon and label, and the account's unread for
/// it. `count` is `None` when the module has no unread of its own to show: the teams unread is
/// already inside the chat count, and two numbers would imply two independent totals.
struct Module {
    key: &'static str,
    icon: IconName,
    count: Option<usize>,
}

/// The modules of an expanded tab, in the rail's order. The icons are the rail's own; agents act
/// on the first account only, so another account's count is a real 0.
fn modules(counts: &AccountModuleCounts) -> [Module; 6] {
    [
        Module {
            key: "rail.activity",
            icon: IconName::Bell,
            count: Some(counts.activity),
        },
        Module {
            key: "rail.chat",
            icon: IconName::MessageSquare,
            count: Some(counts.chat),
        },
        Module {
            key: "rail.teams",
            icon: IconName::Users,
            count: None,
        },
        Module {
            key: "rail.calendar",
            icon: IconName::Calendar,
            count: Some(counts.calendar),
        },
        Module {
            key: "rail.calls",
            icon: IconName::Phone,
            count: Some(counts.calls),
        },
        Module {
            key: "rail.agents",
            icon: IconName::Bot,
            count: Some(counts.agents),
        },
    ]
}

/// One org of the dropdown.
struct OrgEntry {
    org: Org,
    /// Chats with new messages in the org.
    unread: usize,
    /// The org the account shows: it carries the checkmark.
    shown: bool,
    /// An org turned off in Settings > Accounts and orgs: greyed, and a click turns it on.
    on: bool,
}

/// The dropdown's orgs in their order: the shown one, the others that are on, the ones turned
/// off.
struct OrgSections {
    shown: OrgEntry,
    on: Vec<OrgEntry>,
    off: Vec<OrgEntry>,
}

/// How far the bar has degraded to fit the title bar: every tab at its natural width (the
/// expanded tabs first, the slim ones under them), every tab an icon, or the icons that fit
/// with the rest behind the "More accounts" entry.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Level {
    ExpandedFull,
    SlimFull,
    Icons,
    Overflow,
}

/// The degradation ladder's state: the level that shows, the tabs' natural widths as the last
/// paint measured them at each full level, and the width the bar itself took then. The widths
/// decide when a wider level fits again, so they are kept per level and reset when the
/// accounts change.
struct Fold {
    level: Level,
    slim: Vec<f32>,
    expanded: Vec<f32>,
    /// How far into the window the bar's last paint started: the fixed leading chrome before
    /// it, which does not move when the tabs overflow.
    fixed_leading: f32,
    /// The stored widths belong to these accounts: their labels and unread.
    signature: Vec<(String, usize)>,
    /// The expanded setting the widths belong to: a flip changes what the full tabs measure,
    /// so the fold starts over.
    expanded_on: bool,
}

impl Fold {
    fn new(tabs: &[AccountTab], expanded: bool) -> Self {
        Self {
            level: if expanded {
                Level::ExpandedFull
            } else {
                Level::SlimFull
            },
            slim: Vec::new(),
            expanded: Vec::new(),
            fixed_leading: 0.,
            signature: signature(tabs),
            expanded_on: expanded,
        }
    }

    /// Steps the level to the widest one that fits: down while the level does not fit, up
    /// while a wider one does. An unmeasured level counts as fitting, so the bar renders it
    /// once to have its widths measured.
    fn settle(&mut self, expanded: bool, tab_count: usize, budget: f32) {
        if self.level == Level::ExpandedFull && !expanded {
            self.level = Level::SlimFull;
        }
        loop {
            match self.level {
                Level::Overflow
                    if row_width(&icon_widths(tab_count)) + OVERFLOW_WIDTH + TAB_GAP <= budget =>
                {
                    self.level = Level::Icons;
                }
                Level::Icons | Level::SlimFull
                    if expanded && fits_measured(&self.expanded, budget) =>
                {
                    self.level = Level::ExpandedFull;
                }
                Level::Icons if fits_measured(&self.slim, budget) => self.level = Level::SlimFull,
                _ => break,
            }
        }
        loop {
            match self.level {
                Level::ExpandedFull if !fits_unmeasured(&self.expanded, budget) => {
                    self.level = Level::SlimFull;
                }
                Level::SlimFull if !fits_unmeasured(&self.slim, budget) => {
                    self.level = Level::Icons;
                }
                Level::Icons if row_width(&icon_widths(tab_count)) > budget => {
                    self.level = Level::Overflow;
                }
                _ => break,
            }
        }
    }

    /// The widths the last paint measured at `level`, when the paint measured the full tabs.
    fn measured_at(&mut self, level: Level) -> Option<&mut Vec<f32>> {
        match level {
            Level::ExpandedFull => Some(&mut self.expanded),
            Level::SlimFull => Some(&mut self.slim),
            Level::Icons | Level::Overflow => None,
        }
    }
}

/// What the accounts' tabs would measure, so the stored widths are dropped when they no
/// longer belong: a changed label or unread changes a tab's width.
fn signature(tabs: &[AccountTab]) -> Vec<(String, usize)> {
    tabs.iter()
        .map(|tab| (tab.row.label.clone(), tab.row.unread))
        .collect()
}

/// One icon width per tab.
fn icon_widths(count: usize) -> Vec<f32> {
    vec![ICON_TAB_WIDTH; count]
}

/// The width a row of `widths` takes with the gaps between them.
fn row_width(widths: &[f32]) -> f32 {
    widths.iter().sum::<f32>() + widths.len().saturating_sub(1) as f32 * TAB_GAP
}

/// Whether the measured widths fit `budget`.
fn fits_measured(widths: &[f32], budget: f32) -> bool {
    !widths.is_empty() && row_width(widths) <= budget
}

/// Whether the widths fit, assuming widths that were never measured do: the bar renders that
/// level once to measure it.
fn fits_unmeasured(widths: &[f32], budget: f32) -> bool {
    widths.is_empty() || row_width(widths) <= budget
}

/// The tabs the overflow level keeps as icons and the ones behind the entry: the first ones
/// that fit, the shown account always kept. The entry's room is reserved first.
fn overflow_plan(count: usize, shown: usize, budget: f32) -> (Vec<usize>, Vec<usize>) {
    let room = budget - OVERFLOW_WIDTH - TAB_GAP;
    let mut kept = Vec::new();
    let mut hidden = Vec::new();
    let mut used = 0.;
    for index in 0..count {
        let width = ICON_TAB_WIDTH + f32::from(!kept.is_empty()) * TAB_GAP;
        if used + width <= room || index == shown {
            if used + width > room {
                // The shown tab takes the last place, like the rail's window org: an earlier
                // icon makes room for it.
                if let Some(position) = kept.iter().rposition(|&kept| kept != shown) {
                    used -= ICON_TAB_WIDTH + TAB_GAP;
                    hidden.push(kept.remove(position));
                }
            }
            used += width;
            kept.push(index);
        } else {
            hidden.push(index);
        }
    }
    (kept, hidden)
}

/// The chrome the budget assumes before the title bar's first healthy measurement arrived:
/// the fixed leading controls, the trailing ones and the row's gaps, generously rounded. A
/// finite guess keeps the ladder walking down — an unbounded room would keep the full tabs
/// rendering, and an overflowing row never delivers the measurement that would end it.
///
/// Invariant: the guess must exceed the real chrome (fixed leading + trailing + the row's two
/// gaps), or the first frames would degrade tabs that would actually fit. The real chrome is
/// ~120–150 px of leading plus ~90–240 px of trailing today; if the leading chrome ever grows
/// past this constant, the guess itself overflows the row and the deadlock this constant
/// exists to break comes back. `assert_measured_chrome` watches the measured side of it.
const UNMEASURED_CHROME: f32 = 400.;

/// The measured fixed leading chrome must stay under the unmeasured guess: a leading chrome
/// wider than [`UNMEASURED_CHROME`] would make the guess smaller than the real room, and the
/// bar would fold tabs on its first frames that the title bar actually has room for.
fn assert_measured_chrome(fixed_leading: f32) {
    debug_assert!(
        fixed_leading < UNMEASURED_CHROME,
        "the fixed leading chrome {fixed_leading} px outgrew the {UNMEASURED_CHROME} px \
         unmeasured guess; raise UNMEASURED_CHROME"
    );
}

/// The room the title bar leaves the tab row: from the bar's own start — the fixed leading
/// chrome ends where the bar begins, overflow or not — to the trailing controls, with the
/// row's two gaps cleared. The chrome's bounds are the last paint's measurement, one frame
/// behind like the search's span; before the first measurement the room is guessed, and the
/// ladder settles once the measurement arrives.
fn budget(window: &mut Window, metrics: &BarMetrics, fixed_leading: f32) -> f32 {
    let window_width = f32::from(window.viewport_size().width);
    let Some(reserved) = metrics.get() else {
        return (window_width - UNMEASURED_CHROME).max(0.);
    };
    (window_width - reserved.trailing_from_right - fixed_leading - 2. * BAR_ROW_GAP).max(0.)
}

/// The tabs the bar shows, in the account menu's order. None when the setting is off or a
/// single account is loaded, matching the rail's account group.
fn snapshot(cx: &App) -> Vec<AccountTab> {
    if !account_tabs_on(cx) || rows(cx).len() <= 1 {
        return Vec::new();
    }
    let counts: HashMap<Slot, AccountModuleCounts> = module_counts(cx).into_iter().collect();
    accounts_with_orgs(cx)
        .into_iter()
        .map(|account| {
            let org_menu = account.row.shown && org_sections(&account.row.slot, cx).is_some();
            AccountTab {
                counts: counts.get(&account.row.slot).copied().unwrap_or_default(),
                me: account.me,
                org_menu,
                row: account.row,
            }
        })
        .collect()
}

/// The org dropdown of the account of `slot`: the org it shows first, then the ones on, then
/// the turned-off ones, greyed. None when the account has only its home org: a dropdown would
/// add nothing. The unread comes from the orgs that are on; a turned-off org sends none.
fn org_sections(slot: &Slot, cx: &App) -> Option<OrgSections> {
    let account = accounts_with_orgs(cx)
        .into_iter()
        .find(|account| &account.row.slot == slot)?;
    let settings = account_settings(cx)
        .into_iter()
        .find(|settings| &settings.row.slot == slot)?;
    if settings.orgs.len() < 2 {
        return None;
    }
    let unread: HashMap<&str, usize> = account
        .orgs
        .iter()
        .map(|row| (row.org.id.as_str(), row.unread))
        .collect();
    let shown_state = settings.shown.read(cx);
    let mut entries: Vec<OrgEntry> = settings
        .orgs
        .into_iter()
        .map(|(org, on)| OrgEntry {
            unread: unread.get(org.id.as_str()).copied().unwrap_or(0),
            shown: shown_state.orgs.is_active(&org),
            on,
            org,
        })
        .collect();
    let shown = entries.iter().position(|entry| entry.shown).unwrap_or(0);
    let shown = entries.remove(shown);
    let (off, on) = entries.into_iter().partition(|entry| !entry.on);
    Some(OrgSections { shown, on, off })
}

/// The account tab bar. The title bar keeps it mounted even while it shows nothing, so it
/// re-renders by itself when the loaded accounts or the setting change: it observes them, as
/// the account rail does.
pub struct AccountTabsBar {
    /// The home orgs the `_home_observations` watch, so they are re-subscribed only when the
    /// loaded accounts change.
    watched_homes: Vec<Entity<AppState>>,
    _home_observations: Vec<Subscription>,
    _observations: Vec<Subscription>,
    /// Where the title bar's paint measured its chrome, which decides the room the tabs get.
    metrics: BarMetrics,
    /// The degradation ladder: which of the tabs fit, as the last paints measured.
    fold: Fold,
}

impl AccountTabsBar {
    pub fn new(metrics: BarMetrics, cx: &mut Context<Self>) -> Self {
        // The loaded accounts change: rows come and go, unread counts move, and the setting
        // turns on and off.
        Self {
            watched_homes: Vec::new(),
            _home_observations: Vec::new(),
            _observations: observe(cx).into_iter().collect(),
            metrics,
            fold: Fold::new(&[], false),
        }
    }

    /// Re-renders when an account's home org changes: the display name the initials and the
    /// label show lives there, as the rail's `watch_homes` says.
    fn watch_homes(&mut self, cx: &mut Context<Self>) {
        let homes = homes(cx);
        if homes == self.watched_homes {
            return;
        }
        self._home_observations = homes
            .iter()
            .map(|home| cx.observe(home, |_, _, cx| cx.notify()))
            .collect();
        self.watched_homes = homes;
    }

    /// What the bar's last paint measured: the full tabs' natural widths at that level, and
    /// the width the bar took. Re-renders while something moved, so the ladder settles like
    /// the search's span does.
    fn painted(&mut self, level: Level, children: &[Bounds<Pixels>], cx: &mut Context<Self>) {
        let Some(first) = children.first() else {
            return;
        };
        let fixed_leading = f32::from(first.left());
        let mut moved = (self.fold.fixed_leading - fixed_leading).abs() > 0.5;
        assert_measured_chrome(fixed_leading);
        self.fold.fixed_leading = fixed_leading;
        if let Some(widths) = self.fold.measured_at(level) {
            let measured: Vec<f32> = children
                .iter()
                .map(|bounds| f32::from(bounds.size.width))
                .collect();
            let unchanged = widths.len() == measured.len()
                && widths
                    .iter()
                    .zip(&measured)
                    .all(|(width, new)| (width - new).abs() <= 0.5);
            if !unchanged {
                *widths = measured;
                moved = true;
            }
        }
        if moved {
            cx.notify();
        }
    }
}

impl Render for AccountTabsBar {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.watch_homes(cx);
        let tabs = snapshot(cx);
        let expanded = expanded_tabs_on(cx);
        // A changed account or a flipped expanded setting invalidates the stored widths: the
        // fold starts over at the widest level the setting allows. Without the reset a
        // mid-session toggle-on could never climb back to the expanded tabs, because their
        // widths from the slim paints do not exist.
        if self.fold.signature != signature(&tabs) || self.fold.expanded_on != expanded {
            self.fold = Fold::new(&tabs, expanded);
        }
        let room = budget(window, &self.metrics, self.fold.fixed_leading);
        self.fold.settle(expanded, tabs.len(), room);
        let level = self.fold.level;
        let children: Vec<AnyElement> = match level {
            Level::ExpandedFull => tabs
                .iter()
                .enumerate()
                .map(|(index, tab)| tab_element(tab, index, true))
                .collect(),
            Level::SlimFull => tabs
                .iter()
                .enumerate()
                .map(|(index, tab)| tab_element(tab, index, false))
                .collect(),
            Level::Icons => tabs
                .iter()
                .enumerate()
                .map(|(index, tab)| icon_tab(tab, index))
                .collect(),
            Level::Overflow => {
                let shown = tabs.iter().position(|tab| tab.row.shown).unwrap_or(0);
                let (kept, hidden) = overflow_plan(tabs.len(), shown, room);
                let kept = kept
                    .into_iter()
                    .map(|index| icon_tab(&tabs[index], index))
                    .collect::<Vec<_>>();
                let unread: usize = hidden.iter().map(|&index| tabs[index].row.unread).sum();
                let slots: Vec<Slot> = hidden
                    .iter()
                    .map(|&index| tabs[index].row.slot.clone())
                    .collect();
                kept.into_iter()
                    .chain(std::iter::once(overflow_entry(slots, unread)))
                    .collect()
            }
        };
        let this = cx.entity().downgrade();
        h_flex()
            .debug_selector(|| "shell/title-bar/account-tabs".into())
            .flex_none()
            .h_full()
            .gap(px(TAB_GAP))
            .items_center()
            .children(children)
            .on_children_prepainted(move |children: Vec<Bounds<Pixels>>, _, cx| {
                this.update(cx, |bar, cx| bar.painted(level, &children, cx))
                    .ok();
            })
    }
}

fn tab_element(tab: &AccountTab, index: usize, expanded: bool) -> AnyElement {
    let active = tab.row.shown;
    let name = tab
        .me
        .as_ref()
        .map(|(_, name)| name.as_str())
        .unwrap_or(&tab.row.label);
    let color = if active {
        theme::accent_text()
    } else {
        theme::text_muted()
    };
    let slot = tab.row.slot.clone();
    let menu_slot = tab.row.slot.clone();
    let label = tab.row.label.clone();
    // The shown account's orgs sit behind a dropdown on its tab; a plain tab has none.
    let dropdown = tab.org_menu;
    let content = if expanded {
        expanded_content(tab, index, name)
    } else {
        slim_content(tab, index, name, color, dropdown)
    };
    div()
        .id(SharedString::from(format!("account-tab-{index}")))
        .debug_selector(move || format!("shell/title-bar/account-tabs/tab-{index}").into())
        .flex_none()
        .max_w(px(if expanded {
            EXPANDED_TAB_MAX_WIDTH
        } else {
            TAB_MAX_WIDTH
        }))
        .h(px(if expanded {
            EXPANDED_TAB_HEIGHT
        } else {
            TAB_HEIGHT
        }))
        .px(px(TAB_INSET))
        .flex()
        .gap(px(TAB_INSET))
        .items_center()
        .rounded(px(TAB_RADIUS))
        // Nothing inside a tab may paint over its neighbor: the label's own bound truncates
        // it, and this clips any other child that ever outgrows the tab.
        .overflow_hidden()
        .cursor_pointer()
        // The rail's active styling: raised while shown, a hover shade otherwise.
        .when(active, |tab| tab.bg(theme::surface_raised()))
        .when(!active, |tab| tab.hover(|tab| tab.bg(theme::row_hover())))
        .child(if dropdown {
            Button::new(SharedString::from(format!("account-tab-menu-{index}")))
                .ghost()
                .p_0()
                .w_full()
                .h_full()
                .child(content)
                .dropdown_menu_with_anchor(Anchor::TopLeft, move |popup, _, cx| {
                    org_dropdown(popup, &menu_slot, cx)
                })
                .into_any_element()
        } else {
            content.into_any_element()
        })
        // The rail leaves the badge off the shown account: its unread is already visible in
        // its app items. An expanded tab carries its counts in the module row instead.
        .children((!active && !expanded && tab.row.unread > 0).then(|| {
            let unread = tab.row.unread.min(u32::MAX as usize) as u32;
            badge_pill(unread, RAIL_BADGE, theme::accent(), theme::on_accent()).debug_selector(
                move || format!("shell/title-bar/account-tabs/badge-{index}").into(),
            )
        }))
        .tooltip(move |window, cx| Tooltip::new(label.clone()).build(window, cx))
        // Deferred inside, like the rail's switch: a click may land while the loaded accounts
        // are being updated.
        .on_click(move |_, _, cx| show_account(slot.clone(), cx))
        .into_any_element()
}

/// The icon tab: the avatar alone with its unread riding the corner, for when the full tabs
/// do not fit the title bar. The shown account keeps its org dropdown; a click still targets
/// the account through the deferred hook.
fn icon_tab(tab: &AccountTab, index: usize) -> AnyElement {
    let active = tab.row.shown;
    let name = tab
        .me
        .as_ref()
        .map(|(_, name)| name.as_str())
        .unwrap_or(&tab.row.label);
    let slot = tab.row.slot.clone();
    let menu_slot = tab.row.slot.clone();
    let dropdown = tab.org_menu;
    let label = tab.row.label.clone();
    let avatar = h_flex()
        .items_center()
        .justify_center()
        .child(avatar_disc(tab.row.index, name));
    div()
        .id(SharedString::from(format!("account-tab-{index}")))
        .debug_selector(move || format!("shell/title-bar/account-tabs/tab-{index}").into())
        .relative()
        .flex_none()
        .w(px(ICON_TAB_WIDTH))
        .h(px(TAB_HEIGHT))
        .flex()
        .items_center()
        .justify_center()
        .rounded(px(TAB_RADIUS))
        .cursor_pointer()
        // The rail's active styling: raised while shown, a hover shade otherwise.
        .when(active, |tab| tab.bg(theme::surface_raised()))
        .when(!active, |tab| tab.hover(|tab| tab.bg(theme::row_hover())))
        .child(if dropdown {
            Button::new(SharedString::from(format!("account-tab-menu-{index}")))
                .ghost()
                .p_0()
                .w_full()
                .h_full()
                .child(avatar)
                .dropdown_menu_with_anchor(Anchor::TopLeft, move |popup, _, cx| {
                    org_dropdown(popup, &menu_slot, cx)
                })
                .into_any_element()
        } else {
            avatar.into_any_element()
        })
        // The badge rides the avatar's corner, like the rail's icons: the tab keeps its size.
        .children((!active && tab.row.unread > 0).then(|| {
            let unread = tab.row.unread.min(u32::MAX as usize) as u32;
            div()
                .absolute()
                .top(px(ICON_BADGE_TOP))
                .right(px(ICON_BADGE_RIGHT))
                .child(
                    badge_pill(unread, RAIL_BADGE, theme::accent(), theme::on_accent())
                        .debug_selector(move || {
                            format!("shell/title-bar/account-tabs/badge-{index}").into()
                        }),
                )
        }))
        .tooltip(move |window, cx| Tooltip::new(label.clone()).build(window, cx))
        // Deferred inside, like the full tab: a click may land while the loaded accounts are
        // being updated.
        .on_click(move |_, _, cx| show_account(slot.clone(), cx))
        .into_any_element()
}

/// The "More accounts" entry that stands for the tabs that did not fit. Its menu lists them
/// like the account tabs would show them, read when it opens, so the rows match the accounts
/// as they are.
fn overflow_entry(slots: Vec<Slot>, unread: usize) -> AnyElement {
    div()
        .id("account-tabs-overflow")
        .debug_selector(|| "shell/title-bar/account-tabs/overflow".into())
        .relative()
        .flex_none()
        .w(px(OVERFLOW_WIDTH))
        .h(px(TAB_HEIGHT))
        .child(
            Button::new("account-tabs-overflow-button")
                .ghost()
                .p_0()
                .w(px(OVERFLOW_WIDTH))
                .h(px(TAB_HEIGHT))
                .rounded(px(TAB_RADIUS))
                .tooltip(tr("account_tabs.accounts_more"))
                .child(icon(
                    IconName::Ellipsis,
                    OVERFLOW_ICON_SIZE,
                    theme::text_muted(),
                ))
                .dropdown_menu_with_anchor(Anchor::TopLeft, move |popup, _, cx| {
                    overflow_menu(popup, &slots, cx)
                }),
        )
        // The accounts behind the entry sum their unread onto it, like the rail's more icon.
        .children((unread > 0).then(|| {
            let unread = unread.min(u32::MAX as usize) as u32;
            div()
                .absolute()
                .top(px(ICON_BADGE_TOP))
                .right(px(ICON_BADGE_RIGHT))
                .child(
                    badge_pill(unread, RAIL_BADGE, theme::accent(), theme::on_accent())
                        .debug_selector(|| "shell/title-bar/account-tabs/overflow/unread".into()),
                )
        }))
        .into_any_element()
}

/// The overflow menu: one row per account behind the entry, in the tabs' order, with the
/// account's unread on it. The rows read the loaded accounts when the menu opens; an account
/// that went away in the meantime takes no row.
fn overflow_menu(mut popup: PopupMenu, slots: &[Slot], cx: &App) -> PopupMenu {
    let hidden: Vec<AccountRow> = rows(cx)
        .into_iter()
        .filter(|row| slots.contains(&row.slot))
        .collect();
    popup = popup.min_w(px(MENU_MIN_WIDTH));
    for (position, row) in hidden.iter().enumerate() {
        popup = popup.item(overflow_row(row, position));
    }
    popup
}

/// One account of the overflow menu. A click shows the account through the deferred hook,
/// like its tab's click does.
fn overflow_row(row: &AccountRow, position: usize) -> PopupMenuItem {
    let label = row.label.clone();
    let slot = row.slot.clone();
    let unread = row.unread;
    let aria = label.clone();
    PopupMenuItem::element(move |_, _| {
        h_flex()
            .w_full()
            .gap(px(ROW_GAP))
            .items_center()
            .child(
                div()
                    .min_w_0()
                    .flex_1()
                    .truncate()
                    .text_color(theme::text())
                    .child(label.clone()),
            )
            .when(unread > 0, |row| {
                row.child(
                    badge_pill(
                        unread.min(u32::MAX as usize) as u32,
                        RAIL_BADGE,
                        theme::accent(),
                        theme::on_accent(),
                    )
                    .debug_selector(move || {
                        format!("account-tabs/overflow-unread/{position}").into()
                    }),
                )
            })
    })
    .aria_label(aria)
    .on_click(move |_, _, cx| show_account(slot.clone(), cx))
}

/// The widest a tab's label may lay out: the tab's cap minus its padding, the avatar, one gap,
/// and the chevron on a tab with the org dropdown. The shown account's content sits inside a
/// `Button` whose root stops the flex-shrink chain, so `.truncate()` alone never binds there
/// and the label would paint over the next tab; the explicit bound truncates it in every
/// path, like the rail's own label.
fn label_bound(expanded: bool, dropdown: bool) -> Pixels {
    let cap = if expanded {
        EXPANDED_TAB_MAX_WIDTH
    } else {
        TAB_MAX_WIDTH
    };
    let chevron = if dropdown { TAB_INSET + CHEVRON_SIZE } else { 0. };
    px(cap - 2. * TAB_INSET - AVATAR_SIZE - TAB_INSET - chevron)
}

/// The slim tab's row: avatar, name, and the dropdown chevron on the shown account's tab.
fn slim_content(tab: &AccountTab, index: usize, name: &str, color: Hsla, dropdown: bool) -> Div {
    h_flex()
        .w_full()
        .min_w_0()
        .gap(px(TAB_INSET))
        .items_center()
        .child(avatar_disc(tab.row.index, name))
        .child(
            div()
                .debug_selector(move || {
                    format!("shell/title-bar/account-tabs/tab-{index}/label").into()
                })
                .max_w(label_bound(false, dropdown))
                .min_w_0()
                .flex_1()
                .truncate()
                .text_size(px(12.))
                .text_color(color)
                .child(tab.row.label.clone()),
        )
        .when(dropdown, |row| {
            row.child(icon(IconName::ChevronDown, CHEVRON_SIZE, color))
        })
}

/// The expanded tab: the name row on top and the module icon row underneath, with the account's
/// per-module unread. Every tab shows it in expanded mode; an inactive account's icons dim
/// while their count is 0.
fn expanded_content(tab: &AccountTab, index: usize, name: &str) -> Div {
    let active = tab.row.shown;
    let color = if active {
        theme::accent_text()
    } else {
        theme::text_muted()
    };
    let name_row = h_flex()
        .w_full()
        .min_w_0()
        .gap(px(TAB_INSET))
        .items_center()
        .child(avatar_disc(tab.row.index, name))
        .child(
            div()
                .debug_selector(move || {
                    format!("shell/title-bar/account-tabs/tab-{index}/label").into()
                })
                .max_w(label_bound(true, tab.org_menu))
                .min_w_0()
                .flex_1()
                .truncate()
                .text_size(px(12.))
                .text_color(color)
                .child(tab.row.label.clone()),
        )
        .when(tab.org_menu, |row| {
            row.child(icon(IconName::ChevronDown, CHEVRON_SIZE, color))
        });
    let counts = tab.counts;
    let modules_row = h_flex()
        .w_full()
        .min_w_0()
        .gap(px(MODULE_GAP))
        .items_center()
        .children(
            modules(&counts)
                .iter()
                .map(|module| module_element(index, module, !active)),
        );
    v_flex()
        .w_full()
        .min_w_0()
        .gap(px(EXPANDED_ROW_GAP))
        .child(name_row)
        .child(modules_row)
}

/// One module icon of an expanded tab, with its unread count beside it. A count of 0 shows
/// nothing, and a module without a count of its own never shows one. An inactive account's
/// icon dims while its count is 0.
fn module_element(tab: usize, module: &Module, inactive: bool) -> AnyElement {
    let name = module.key.strip_prefix("rail.").unwrap_or(module.key);
    let count = module.count.unwrap_or(0);
    let dimmed = inactive && count == 0;
    let icon_color = if dimmed {
        theme::text_muted()
    } else {
        theme::text()
    };
    // The teams unread is inside the chat count: the tooltip says so instead of a second number.
    let tooltip = match module.count {
        Some(_) => tr(module.key),
        None => format!(
            "{} \u{b7} {}",
            tr(module.key),
            tr("account_tabs.teams_in_chat")
        ),
    };
    h_flex()
        .id(SharedString::from(format!(
            "account-tab-{tab}-module-{name}"
        )))
        .debug_selector(move || {
            format!("shell/title-bar/account-tabs/tab-{tab}/module-{name}").into()
        })
        .flex_none()
        .gap(px(2.))
        .items_center()
        .child(icon(module.icon, MODULE_ICON_SIZE, icon_color))
        .when_some(module.count.filter(|count| *count > 0), |item, count| {
            let unread = count.min(u32::MAX as usize) as u32;
            item.child(
                div()
                    .debug_selector(move || {
                        format!("shell/title-bar/account-tabs/tab-{tab}/module-{name}/count").into()
                    })
                    .flex_none()
                    .text_size(px(MODULE_COUNT_SIZE))
                    .line_height(px(MODULE_ICON_SIZE))
                    .text_color(theme::text())
                    .child(format::badge_text(unread)),
            )
        })
        .tooltip(move |window, cx| Tooltip::new(tooltip.clone()).build(window, cx))
        .into_any_element()
}

/// The dropdown of the shown account's tab: the org it shows first, then the ones on, then the
/// turned-off ones, greyed. Read at open time, so the rows match the accounts as they are.
fn org_dropdown(mut popup: PopupMenu, slot: &Slot, cx: &App) -> PopupMenu {
    let Some(sections) = org_sections(slot, cx) else {
        return popup;
    };
    popup = popup
        .min_w(px(MENU_MIN_WIDTH))
        .item(org_row(&sections.shown, slot));
    if !sections.on.is_empty() || !sections.off.is_empty() {
        popup = popup.separator();
    }
    for entry in &sections.on {
        popup = popup.item(org_row(entry, slot));
    }
    if !sections.off.is_empty() {
        popup = popup.separator();
        for entry in &sections.off {
            popup = popup.item(org_row(entry, slot));
        }
    }
    popup
}

/// One org of the dropdown. A turned-off org is greyed, not hidden: a click turns it back on
/// without switching to it; an org that is on shows the account in it.
fn org_row(entry: &OrgEntry, slot: &Slot) -> PopupMenuItem {
    let org = entry.org.clone();
    let slot = slot.clone();
    let label = org.name.clone();
    let row_label = label.clone();
    let badge_org = org.clone();
    let unread = entry.unread;
    let shown = entry.shown;
    let on = entry.on;
    PopupMenuItem::element(move |_, _| {
        let badge_id = badge_org.id.clone();
        h_flex()
            .w_full()
            .gap(px(ROW_GAP))
            .items_center()
            .child(
                div()
                    .min_w_0()
                    .flex_1()
                    .truncate()
                    .text_color(if on {
                        theme::text()
                    } else {
                        theme::text_muted()
                    })
                    .child(row_label.clone()),
            )
            // Only the orgs that are on get chats with new messages.
            .when(on && unread > 0, |row| {
                row.child(
                    badge_pill(
                        unread.min(u32::MAX as usize) as u32,
                        RAIL_BADGE,
                        theme::accent(),
                        theme::on_accent(),
                    )
                    .debug_selector(move || format!("account-tabs/menu-unread/{badge_id}").into()),
                )
            })
    })
    .aria_label(label)
    .checked(shown)
    .toggled_when(move |_| shown)
    .on_click(move |_, _, cx| {
        if on {
            show_org(slot.clone(), org.clone(), cx);
        } else {
            set_org_active(slot.clone(), org.clone(), true, cx);
        }
    })
}

/// The account's initials on a disc, one palette hue per account like the rail's tiles.
fn avatar_disc(index: usize, name: &str) -> Div {
    div()
        .size(px(AVATAR_SIZE))
        .flex_none()
        .flex()
        .items_center()
        .justify_center()
        .rounded_full()
        .bg(theme::avatar_color(index))
        .text_color(theme::white())
        .text_size(px((AVATAR_SIZE * 0.4).round()))
        .font_weight(FontWeight::SEMIBOLD)
        .child(format::initials(name))
}
