//! Teams' page "Accounts and orgs".

use app_base::orgs::Org;
use app_ui_kit::spoken::{SpokenControl as _, joined};
use gpui_kit::component::v_flex;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::app_state::AppState;
use crate::i18n::tr;
use crate::theme;
use crate::views::app_hooks;
use crate::views::settings_rows::{
    ROW_INSET, control_row, locked_toggle_row, text_button, toggle_row,
};

const ACCOUNT_GAP: f32 = 12.;
const ORG_INDENT: f32 = 16.;

pub fn render(app: &Entity<AppState>, cx: &App) -> Div {
    let mut homes = app_hooks::accounts(cx);
    if homes.is_empty() {
        homes.push(app.clone());
    }
    v_flex()
        .w_full()
        .gap(px(ACCOUNT_GAP))
        .children(
            homes
                .iter()
                .enumerate()
                .map(|(index, home)| account(index, home, cx)),
        )
        .when(app_hooks::can_add_account(cx), |page| {
            page.child(
                div().flex().px(px(ROW_INSET)).child(
                    text_button("settings-add-account", tr("status_menu.add_account"))
                        .on_press(|_, _, cx| app_hooks::add_account(cx)),
                ),
            )
        })
}

fn account(index: usize, home: &Entity<AppState>, cx: &App) -> Stateful<Div> {
    let state = home.read(cx);
    let name = state
        .directory
        .me
        .as_ref()
        .map(|me| me.display_name.clone());
    let sign_out = home.clone();
    let guests = state.orgs.list.iter().filter(|org| org.guest);
    v_flex()
        .id(("settings-account", index))
        .w_full()
        .child(control_row(
            name.unwrap_or_else(|| tr("auth.sign_in")),
            state.own_email.clone(),
            text_button(
                SharedString::from(format!("settings-account-{index}-sign-out")),
                tr("status_menu.sign_out"),
            )
            .on_press(move |_, window, cx| app_hooks::confirm_sign_out(&sign_out, window, cx)),
        ))
        .children(guests.map(|org| {
            div()
                .pl(px(ORG_INDENT))
                .child(org_row(index, home, org, cx))
        }))
}

fn org_row(index: usize, home: &Entity<AppState>, org: &Org, cx: &App) -> Stateful<Div> {
    let id = SharedString::from(format!("settings-account-{index}-org-{}", org.id));
    let (account, account_email) = (&home.read(cx).account, home.read(cx).own_email.clone());
    let loaded = app_hooks::loaded_orgs(cx).into_iter().find(|state| {
        let state = state.read(cx);
        state.account == *account && state.org().is_some_and(|loaded| loaded.id == org.id)
    });
    let locked = loaded.is_some_and(|state| {
        let state = state.read(cx);
        state.shown || state.in_call() || state.call_reports_awaiting_diagnostics()
    });
    if locked {
        let detail = tr("settings.accounts.org_in_use");
        return locked_toggle_row(id, org.name.clone(), &detail, theme::text_muted(), true)
            .aria_description(joined([account_email, detail]));
    }
    let on = home.read(cx).orgs.is_on(org);
    let detail = tr("settings.accounts.org_detail");
    let description = joined([account_email, detail.clone()]);
    let (home, org) = (home.clone(), org.clone());
    toggle_row(id, org.name.clone(), detail, theme::text_muted(), on)
        .aria_description(description)
        .on_press(move |_, window, cx| {
            app_hooks::set_org_on(&home, &org, !on, cx);
            window.refresh();
        })
}
