//! Settings > Accounts and orgs, as in Teams desktop (Microsoft support, "Manage accounts and
//! organizations in Microsoft Teams"): the loaded accounts, each with Sign out, or Remove for one
//! beside others that nobody is signed in to (it has nothing to sign out), and per org the
//! toggle that turns its notifications and its place in the profile menu on or off. Below them
//! the experimental account group of the rail, which Teams does not have, and below
//! that the experimental account tabs in the title bar, also Teams-free.

use app_base::orgs::Org;
use app_base::ui_locale::tr_with;
use gpui_kit::component::v_flex;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::i18n::tr;
use crate::loaded_accounts::{
    self, ACCOUNT_RAIL_FLAG, ACCOUNT_TABS_FLAG, AccountSettings, EXPANDED_TABS_FLAG,
    account_rail_forced, account_tabs_forced, expanded_tabs_forced,
};
use crate::theme;
use crate::views::app_hooks;
use crate::views::settings_rows::{
    ROW_INSET, caption, control_row, locked_toggle_row, text_button, toggle_row,
};

const DISABLED_OPACITY: f32 = 0.4;
const ACCOUNT_GAP: f32 = 12.;
const ORG_INSET: f32 = 3. * ROW_INSET;

pub fn render(cx: &App) -> Div {
    let accounts = loaded_accounts::account_settings(cx);
    let several = accounts.len() > 1;
    v_flex()
        .w_full()
        .child(
            div()
                .w_full()
                .px(px(ROW_INSET))
                .pt(px(6.))
                .text_size(px(13.))
                .line_height(px(18.))
                .text_color(theme::text_muted())
                .child(tr("settings.accounts_orgs.intro")),
        )
        .child(caption(tr("settings.caption.accounts")))
        .children(
            accounts
                .into_iter()
                .flat_map(|account| account_rows(account, several)),
        )
        .child(caption(tr("settings.caption.experimental")))
        .child(rail_row(cx))
        .child(tabs_row(cx))
        .child(expanded_row(cx))
}

/// The account: who is signed in, else its address, with Sign out, or Remove when nobody is
/// signed in to it and others are loaded; below it its orgs, indented.
fn account_rows(account: AccountSettings, several: bool) -> Vec<AnyElement> {
    let index = account.row.index;
    let home_org = account
        .orgs
        .iter()
        .find(|(org, _)| !org.guest)
        .map(|(org, _)| org.name.clone());
    let (title, detail) = match account.name.clone() {
        Some(name) => (
            name,
            std::iter::once(account.row.label.clone())
                .chain(home_org)
                .collect::<Vec<_>>()
                .join(" \u{b7} "),
        ),
        None => (account.row.label.clone(), home_org.unwrap_or_default()),
    };
    let action = if several && !account.row.signed_in {
        let slot = account.row.slot.clone();
        text_button(
            SharedString::from(format!("settings-account-{index}-remove")),
            tr("settings.accounts_orgs.remove"),
        )
        .on_click(move |_, _, cx| loaded_accounts::close_account(slot.clone(), cx))
    } else {
        let shown = account.shown.clone();
        text_button(
            SharedString::from(format!("settings-account-{index}-sign-out")),
            tr("status_menu.sign_out"),
        )
        .on_click(move |_, window, cx| app_hooks::confirm_sign_out(&shown, window, cx))
    };
    let mut rows = vec![
        control_row(title, detail, action)
            .when(index > 0, |row| row.mt(px(ACCOUNT_GAP)))
            .into_any_element(),
    ];
    // A single org needs no toggle: it is the account.
    if account.orgs.len() > 1 {
        let slot = account.row.slot.clone();
        rows.extend(account.orgs.into_iter().map(|(org, on)| {
            org_row(index, slot.clone(), org, on)
                .pl(px(ORG_INSET))
                .into_any_element()
        }));
    }
    rows
}

fn org_row(index: usize, slot: app_base::accounts::Slot, org: Org, on: bool) -> Stateful<Div> {
    let id = SharedString::from(format!("settings-account-{index}-org-{}", org.id));
    if !org.guest {
        return locked_toggle_row(
            id,
            org.name.clone(),
            tr("settings.accounts_orgs.home_org_detail"),
            theme::text_muted(),
            true,
        )
        .opacity(DISABLED_OPACITY);
    }
    toggle_row(
        id,
        tr("status_menu.guest_org").replace("%{name}", &org.name),
        "",
        theme::text_muted(),
        on,
    )
    .on_click(move |_, _, cx| loaded_accounts::set_org_active(slot.clone(), org.clone(), !on, cx))
}

fn rail_row(cx: &App) -> Stateful<Div> {
    if account_rail_forced(cx) {
        return locked_toggle_row(
            "settings-account-rail",
            tr("settings.accounts_orgs.rail"),
            tr_with(
                "settings.accounts_orgs.rail_forced",
                &[("flag", ACCOUNT_RAIL_FLAG)],
            ),
            theme::text_muted(),
            true,
        )
        .opacity(DISABLED_OPACITY);
    }
    let on = loaded_accounts::account_rail_saved(cx);
    toggle_row(
        "settings-account-rail",
        tr("settings.accounts_orgs.rail"),
        tr("settings.accounts_orgs.rail_detail"),
        theme::text_muted(),
        on,
    )
    .on_click(move |_, _, cx| loaded_accounts::set_account_rail(!on, cx))
}

fn tabs_row(cx: &App) -> Stateful<Div> {
    if account_tabs_forced(cx) {
        return locked_toggle_row(
            "settings-account-tabs",
            tr("settings.accounts_orgs.tabs"),
            tr_with(
                "settings.accounts_orgs.tabs_forced",
                &[("flag", ACCOUNT_TABS_FLAG)],
            ),
            theme::text_muted(),
            true,
        )
        .opacity(DISABLED_OPACITY);
    }
    let on = loaded_accounts::account_tabs_saved(cx);
    toggle_row(
        "settings-account-tabs",
        tr("settings.accounts_orgs.tabs"),
        tr("settings.accounts_orgs.tabs_detail"),
        theme::text_muted(),
        on,
    )
    .on_click(move |_, _, cx| loaded_accounts::set_account_tabs(!on, cx))
}

/// The expanded account tabs: the tab grows to double height and shows the account's
/// per-module unread. The taller chrome only shows while the account tabs show at all,
/// which needs more than one loaded account.
fn expanded_row(cx: &App) -> Stateful<Div> {
    if expanded_tabs_forced(cx) {
        return locked_toggle_row(
            "settings-expanded-account-tabs",
            tr("settings.accounts_orgs.expanded"),
            tr_with(
                "settings.accounts_orgs.expanded_forced",
                &[("flag", EXPANDED_TABS_FLAG)],
            ),
            theme::text_muted(),
            true,
        )
        .opacity(DISABLED_OPACITY);
    }
    let on = loaded_accounts::expanded_tabs_saved(cx);
    toggle_row(
        "settings-expanded-account-tabs",
        tr("settings.accounts_orgs.expanded"),
        tr("settings.accounts_orgs.expanded_detail"),
        theme::text_muted(),
        on,
    )
    .on_click(move |_, _, cx| loaded_accounts::set_expanded_tabs(!on, cx))
}
