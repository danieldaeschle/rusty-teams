//! The experimental account tabs across the title bar: one slim tab per loaded account, behind
//! `--experimental-account-tabs`. Not a Teams feature, like the account rail: Teams switches
//! accounts from the profile picture menu.

use std::collections::HashMap;

use app_base::accounts::Slot;
use gpui_kit::component::{h_flex, tooltip::Tooltip};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::widgets::{RAIL_BADGE, badge_pill};
use crate::app_state::AppState;
use crate::format;
use crate::loaded_accounts::{
    AccountModuleCounts, AccountRow, account_tabs_on, accounts_with_orgs, homes, module_counts,
    observe, rows, show_account,
};
use crate::theme;

const TAB_HEIGHT: f32 = 28.;
/// A tab truncates its label beyond this, so several accounts fit beside the search field.
const TAB_MAX_WIDTH: f32 = 160.;
const AVATAR_SIZE: f32 = 20.;
const TAB_GAP: f32 = 4.;
const TAB_INSET: f32 = 8.;
const TAB_RADIUS: f32 = 6.;

/// One loaded account as a tab shows it.
struct AccountTab {
    row: AccountRow,
    /// Who is signed in to the account's home org: user id and name, for its picture.
    me: Option<(String, String)>,
    /// The account's per-module unread. The slim tab badges the total only; the expanded tab
    /// (a later step) shows each module.
    #[allow(dead_code)]
    counts: AccountModuleCounts,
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
        .map(|account| AccountTab {
            counts: counts.get(&account.row.slot).copied().unwrap_or_default(),
            me: account.me,
            row: account.row,
        })
        .collect()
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
    let label = tab.row.label.clone();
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
        .child(avatar_disc(tab.row.index, name))
        .child(
            div()
                .min_w_0()
                .truncate()
                .text_size(px(12.))
                .text_color(color)
                .child(label.clone()),
        )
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
