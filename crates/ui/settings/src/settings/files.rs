//! Teams' page "Files and links".

use app_base::open_link::{
    OfficeOpen, desktop_app_opens_links, load_office_open, save_office_open,
};
use app_ui_kit::spoken::SpokenControl as _;
use gpui_kit::component::v_flex;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::app_state::AppState;
use crate::i18n::tr;
use crate::theme;
use crate::views::settings_rows::{Choice, control_row, select_with_width, toggle_row};

const SELECT_WIDTH: f32 = 200.;

pub fn render(app: &Entity<AppState>, cx: &App) -> Div {
    let choice_matters = desktop_app_opens_links() || app.read(cx).mode.demo;
    v_flex()
        .w_full()
        .when(choice_matters, |rows| rows.child(office_row(app, cx)))
        .child(ask_where_row(app, cx))
}

fn office_row(app: &Entity<AppState>, cx: &App) -> Stateful<Div> {
    let store = app.read(cx).store.clone();
    let shows_documents = app.read(cx).shows_documents;
    let current = match load_office_open(&store) {
        OfficeOpen::ThisApp if !shows_documents => OfficeOpen::Browser,
        open => open,
    };
    let label = |open: OfficeOpen| match open {
        OfficeOpen::ThisApp => tr("settings.files.this_app"),
        OfficeOpen::Browser => tr("settings.files.browser"),
        OfficeOpen::DesktopApp => tr("settings.files.desktop_app"),
    };
    let choices = [
        OfficeOpen::ThisApp,
        OfficeOpen::DesktopApp,
        OfficeOpen::Browser,
    ]
    .into_iter()
    .filter(|open| *open != OfficeOpen::ThisApp || shows_documents)
    .map(|open| {
        let store = store.clone();
        Choice::new(label(open), open == current, move |cx| {
            save_office_open(&store, open);
            cx.refresh_windows();
        })
    })
    .collect();
    control_row(
        tr("settings.files.office"),
        tr("settings.files.office_detail"),
        select_with_width(
            "settings-office-open",
            label(current),
            SELECT_WIDTH,
            false,
            choices,
        ),
    )
}

/// Local database, like the quit question.
fn ask_where_row(app: &Entity<AppState>, cx: &App) -> Stateful<Div> {
    let store = app.read(cx).store.clone();
    let enabled = app_base::downloads::load_ask_where(&store);
    toggle_row(
        "settings-ask-where-to-save",
        tr("settings.general.ask_where_to_save"),
        tr("settings.general.ask_where_to_save_detail"),
        theme::text_muted(),
        enabled,
    )
    .on_press(move |_, window, _| {
        app_base::downloads::save_ask_where(&store, !enabled);
        window.refresh();
    })
}
