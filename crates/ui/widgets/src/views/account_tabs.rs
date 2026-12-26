//! The experimental account tabs across the title bar: one slim tab per loaded account, behind
//! `--experimental-account-tabs`. Not a Teams feature, like the account rail: Teams switches
//! accounts from the profile picture menu.

use std::collections::HashMap;

use app_base::accounts::Slot;
use app_base::orgs::Org;
use gpui_kit::assets::IconName;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::menu::{DropdownMenu as _, PopupMenu, PopupMenuItem};
use gpui_kit::component::{h_flex, tooltip::Tooltip};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::widgets::{RAIL_BADGE, badge_pill, icon};
use crate::app_state::AppState;
use crate::format;
use crate::loaded_accounts::{
    AccountModuleCounts, AccountRow, account_settings, account_tabs_on, accounts_with_orgs, homes,
    module_counts, observe, rows, set_org_active, show_account, show_org,
};
use crate::theme;

const TAB_HEIGHT: f32 = 28.;
/// A tab truncates its label beyond this, so several accounts fit beside the search field.
const TAB_MAX_WIDTH: f32 = 160.;
const AVATAR_SIZE: f32 = 20.;
const TAB_GAP: f32 = 4.;
const TAB_INSET: f32 = 8.;
const TAB_RADIUS: f32 = 6.;
/// The chevron that marks the active tab's dropdown.
const CHEVRON_SIZE: f32 = 10.;
const ROW_GAP: f32 = 8.;
/// The dropdown stays readable when every org name is short.
const MENU_MIN_WIDTH: f32 = 200.;

/// One loaded account as a tab shows it.
struct AccountTab {
    row: AccountRow,
    /// Who is signed in to the account's home org: user id and name, for its picture.
    me: Option<(String, String)>,
    /// The account's per-module unread. The slim tab badges the total only; the expanded tab
    /// (a later step) shows each module.
    #[allow(dead_code)]
    counts: AccountModuleCounts,
    /// The tab owns the org dropdown: the shown account's, when it has more than its home org.
    org_menu: bool,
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
}

impl AccountTabsBar {
    pub fn new(cx: &mut Context<Self>) -> Self {
        // The loaded accounts change: rows come and go, unread counts move, and the setting
        // turns on and off.
        Self {
            watched_homes: Vec::new(),
            _home_observations: Vec::new(),
            _observations: observe(cx).into_iter().collect(),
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
}

impl Render for AccountTabsBar {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.watch_homes(cx);
        let tabs = snapshot(cx);
        h_flex()
            .debug_selector(|| "shell/title-bar/account-tabs".into())
            .flex_none()
            .h_full()
            .gap(px(TAB_GAP))
            .items_center()
            .children(
                tabs.iter()
                    .enumerate()
                    .map(|(index, tab)| tab_element(tab, index)),
            )
    }
}

fn tab_element(tab: &AccountTab, index: usize) -> AnyElement {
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
    let content = h_flex()
        .w_full()
        .min_w_0()
        .gap(px(TAB_INSET))
        .items_center()
        .child(avatar_disc(tab.row.index, name))
        .child(
            div()
                .min_w_0()
                .flex_1()
                .truncate()
                .text_size(px(12.))
                .text_color(color)
                .child(label.clone()),
        )
        .when(dropdown, |tab| {
            tab.child(icon(IconName::ChevronDown, CHEVRON_SIZE, color))
        });
    div()
        .id(SharedString::from(format!("account-tab-{index}")))
        .debug_selector(move || format!("shell/title-bar/account-tabs/tab-{index}").into())
        .flex_none()
        .max_w(px(TAB_MAX_WIDTH))
        .h(px(TAB_HEIGHT))
        .px(px(TAB_INSET))
        .flex()
        .gap(px(TAB_INSET))
        .items_center()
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
                .child(content)
                .dropdown_menu_with_anchor(Anchor::TopLeft, move |popup, _, cx| {
                    org_dropdown(popup, &menu_slot, cx)
                })
                .into_any_element()
        } else {
            content.into_any_element()
        })
        // The rail leaves the badge off the shown account: its unread is already visible in
        // its app items.
        .children((!active && tab.row.unread > 0).then(|| {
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
