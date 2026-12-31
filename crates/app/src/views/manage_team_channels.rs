//! The channels on the page of a team: active, shared by other teams, deleted and archived.

use app_ui_kit::spoken::{SpokenControl as _, counted, joined, read_heading};
use gpui_kit::assets::IconName;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::dialog::DialogFooter;
use gpui_kit::component::{Disableable as _, Sizable as _, WindowExt as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use state::manage_team_channels::DeletedLoad;
use state::team_admin::ChannelKind;
use teams_core::DeletedChannel;

use super::manage_team_page::notice;
use super::widgets::{icon, symbol};
use crate::app_state::AppState;
use crate::i18n::{tr, tr_with};
use crate::manage_team::ManageTeam;
use crate::theme;

const ROW_HEIGHT: f32 = 40.;
const ICON_SIZE: f32 = 16.;

fn kind_icon(kind: ChannelKind) -> AnyElement {
    let color = theme::text_muted();
    match kind {
        ChannelKind::Shared => symbol("shared_channel", ICON_SIZE, color).into_any_element(),
        ChannelKind::Private => icon(IconName::Lock, ICON_SIZE, color).into_any_element(),
        ChannelKind::General | ChannelKind::Standard => {
            icon(IconName::Hash, ICON_SIZE, color).into_any_element()
        }
    }
}

/// The icon of the kind in words.
fn kind_words(kind: ChannelKind) -> String {
    match kind {
        ChannelKind::Shared => tr("sidebar.shared_channel"),
        ChannelKind::Private => tr("channel_dialog.private"),
        ChannelKind::General | ChannelKind::Standard => String::new(),
    }
}

fn row_words(name: &str, kind: ChannelKind) -> String {
    joined([name.to_owned(), kind_words(kind)])
}

fn channel_name(name: &str) -> Div {
    div()
        .flex_1()
        .min_w_0()
        .truncate()
        .text_size(theme::text_body())
        .text_color(theme::text())
        .child(name.to_owned())
}

fn row(id: String, kind: ChannelKind, name: &str, drawn_name: impl IntoElement) -> Stateful<Div> {
    let selector = format!("manage-team/channel/{name}");
    h_flex()
        .id(SharedString::from(id))
        .debug_selector(move || selector)
        .w_full()
        .h(px(ROW_HEIGHT))
        .flex_none()
        .px(px(8.))
        .gap(px(10.))
        .items_center()
        .rounded(px(8.))
        .hover(|row| row.bg(theme::row_hover()))
        .child(kind_icon(kind))
        .child(drawn_name)
}

fn group(title: &str, count: usize) -> Div {
    v_flex().w_full().child(
        read_heading(
            SharedString::from(title.to_owned()),
            format!("{} ({count})", tr(title)),
        )
        .px(px(8.))
        .pb(px(4.))
        .text_size(theme::text_body())
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(theme::text()),
    )
}

fn confirm_restore(
    app: &Entity<AppState>,
    gone: &DeletedChannel,
    window: &mut Window,
    cx: &mut App,
) {
    let (app, channel_id) = (app.clone(), gone.id.clone());
    let title = tr_with("team_page.restore_channel_title", &[("name", &gone.name)]);
    window.open_alert_dialog(cx, move |alert, _, _| {
        let (app, channel_id) = (app.clone(), channel_id.clone());
        let cancel = Button::new("restore-channel-cancel")
            .label(tr("common.cancel"))
            .on_click(|_, window, cx| window.close_dialog(cx));
        let restore = Button::new("restore-channel-confirm")
            .debug_selector(|| "manage-team/restore-channel".into())
            .primary()
            .label(tr("team_page.restore"))
            .on_click(move |_, window, cx| {
                app.update(cx, |state, cx| state.restore_channel(&channel_id, cx));
                window.close_dialog(cx);
            });
        alert
            .title(title.clone())
            .description(tr("team_page.restore_channel_text"))
            .footer(DialogFooter::new().child(cancel).child(restore))
            .on_ok(|_, _, _| false)
    });
}

pub(super) fn channels_body(
    app: &Entity<AppState>,
    state: &AppState,
    page: &ManageTeam,
    query: &str,
) -> Vec<AnyElement> {
    let mut teams = state.sidebar.teams.iter();
    let Some(team) = teams.find(|team| team.team.id == page.team_id) else {
        return Vec::new();
    };
    let groups = page.channels.groups(team, query);
    let nothing = groups.active.is_empty()
        && groups.from_other_teams.is_empty()
        && groups.deleted.is_empty()
        && groups.archived.is_empty();
    if nothing && !query.trim().is_empty() {
        return vec![notice(tr("team_page.no_channel_match")).into_any_element()];
    }
    let listed = |title: &str, channels: &[&store::ChannelRecord]| {
        let rows = channels.iter().map(|channel| {
            let (app, channel_id) = (app.clone(), channel.id.clone());
            let kind = state.channel_kind(&channel.id);
            let id = format!("team-channel-{}", channel.id);
            row(id, kind, &channel.name, channel_name(&channel.name))
                .button_named(row_words(&channel.name, kind))
                .cursor_pointer()
                .on_press(move |_, _, cx| {
                    app.update(cx, |state, cx| state.open_channel_of_team(&channel_id, cx));
                })
        });
        group(title, channels.len())
            .children(rows)
            .into_any_element()
    };
    let may_restore = !page.archived && team.rights.delete_channel;
    let gone = groups.deleted.iter().map(|gone| {
        let kind = ChannelKind::of(false, Some(&gone.channel_type));
        let name = channel_name(&gone.name)
            .id("name")
            .text_reading(row_words(&gone.name, kind));
        let row = row(format!("team-deleted-{}", gone.id), kind, &gone.name, name);
        row.when(may_restore, |row| {
            let (app, channel) = (app.clone(), (*gone).clone());
            row.child(
                Button::new(SharedString::from(format!("team-restore-{}", gone.id)))
                    .debug_selector(|| "manage-team/restore".into())
                    .ghost()
                    .small()
                    .icon(IconName::Undo2)
                    .label(tr("team_page.restore"))
                    .accessibility_label(counted(&tr("team_page.restore"), &gone.name))
                    .disabled(page.channels.restoring.contains(&gone.id))
                    .on_click(move |_, window, cx| confirm_restore(&app, &channel, window, cx)),
            )
        })
    });
    let deleted = match &page.channels.deleted {
        DeletedLoad::Loading => v_flex(),
        DeletedLoad::Failed => {
            group("team_page.deleted_channels", 0).child(notice(tr("state.team.change_failed")))
        }
        DeletedLoad::Loaded(_) => {
            group("team_page.deleted_channels", groups.deleted.len()).children(gone)
        }
    };
    vec![
        listed("team_page.active_channels", &groups.active),
        listed(
            "team_page.channels_of_other_teams",
            &groups.from_other_teams,
        ),
        deleted.into_any_element(),
        listed("team_page.archived_channels", &groups.archived),
    ]
}
