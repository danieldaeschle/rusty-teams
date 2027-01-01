//! The tab "Pending invites": somebody asks the user to bring a shared channel into a team of theirs.

use app_ui_kit::spoken::{SpokenControl as _, joined, read_heading, read_news, read_text};
use chrono::{DateTime, Utc};
use gpui_kit::assets::IconName;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::scroll::ScrollableElement as _;
use gpui_kit::component::{Disableable as _, Sizable as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use state::all_teams::{AllTeams, TabLoad};
use state::all_teams_tabs::InviteGroup;
use teams_core::{InvitationState, ReceivedInvitation};

use super::all_teams_view::{AllTeamsView, PAGE_PADDING, ROW_INSET};
use super::avatar::person_avatar;
use super::channel_share_dialog::open_accept_invite;
use crate::app_state::AppState;
use crate::i18n::{tr, tr_with};
use crate::theme;

const ROW_HEIGHT: f32 = 52.;
const AVATAR_SIZE: f32 = 28.;
/// The channel is the widest column: "(External)" stands behind the name.
const CHANNEL_SHARE: DefiniteLength = DefiniteLength::Fraction(0.08);
const EXPIRES_WIDTH: f32 = 90.;
const ANSWER_WIDTH: f32 = 176.;
/// Narrower than this the table scrolls to the side.
pub(super) const TABLE_MIN_WIDTH: f32 = 640.;

/// Days, then hours, then minutes, as in Teams.
fn time_left(expires_at: DateTime<Utc>, now: DateTime<Utc>) -> String {
    let left = expires_at - now;
    let (key, count) = match (left.num_days(), left.num_hours()) {
        (1, _) => return tr("state.call.day_one"),
        (days, _) if days > 1 => ("state.call.day_other", days),
        (_, hours) if hours > 0 => {
            return tr_with("state.call.duration_hours", &[("n", &hours.to_string())]);
        }
        _ => {
            let minutes = left.num_minutes().max(0).to_string();
            return tr_with("state.call.duration_minutes", &[("n", &minutes)]);
        }
    };
    tr_with(key, &[("count", &count.to_string())])
}

pub(super) fn message(text: Stateful<Div>) -> Div {
    v_flex()
        .flex_1()
        .items_center()
        .justify_center()
        .gap(px(12.))
        .px(px(PAGE_PADDING))
        .child(text.text_center().text_size(theme::text_body()))
}

/// A column takes its share of the row and cuts what does not fit.
pub(super) fn cell(text: impl Into<SharedString>) -> Div {
    div()
        .flex_1()
        .min_w_0()
        .truncate()
        .text_size(theme::text_small())
        .child(text.into())
}

struct Row {
    invite: ReceivedInvitation,
    declined: bool,
    /// The teams to accept it for are being read.
    accepting: bool,
    with_organization: bool,
}

impl AllTeamsView {
    pub(super) fn invites(&self, cx: &mut Context<Self>) -> AnyElement {
        let Some(open) = &self.app.read(cx).all_teams else {
            return div().into_any_element();
        };
        match &open.invites {
            TabLoad::Loading => message(read_news(
                "all-teams-invites-loading",
                tr("calendar.view.loading"),
            ))
            .text_color(theme::text_muted())
            .into_any_element(),
            TabLoad::Failed => message(read_news(
                "all-teams-invites-failed",
                tr("all_teams.invites_failed"),
            ))
            .child(
                Button::new("all-teams-invites-retry")
                    .small()
                    .label(tr("common.retry"))
                    .on_click(cx.listener(|this, _, _, cx| {
                        (this.app).update(cx, |state, cx| state.load_channel_invites(cx));
                    })),
            )
            .into_any_element(),
            TabLoad::Loaded(_) => self.invite_groups(open, cx),
        }
    }

    fn invite_groups(&self, open: &AllTeams, cx: &App) -> AnyElement {
        let groups = InviteGroup::ALL.map(|group| (group, open.invites_in(group)));
        if groups.iter().all(|(_, invites)| invites.is_empty()) {
            return message(read_news(
                "all-teams-no-invites",
                tr("all_teams.no_invites"),
            ))
            .into_any_element();
        }
        let with_organization =
            (groups.iter().flat_map(|(_, invites)| invites)).any(|invite| invite.external);
        let groups = groups.into_iter().filter(|(_, rows)| !rows.is_empty());
        let groups = groups.map(|(group, invites)| {
            let (id, title) = match group {
                InviteGroup::NeedsAction => ("all-teams-needs-action", "all_teams.needs_action"),
                InviteGroup::OwnerApproval => {
                    ("all-teams-owner-approval", "all_teams.owner_approval")
                }
            };
            let title = format!("{} ({})", tr(title), invites.len());
            let rows = invites.into_iter().map(|invite| {
                let row = Row {
                    declined: open.declined.contains(&invite.id),
                    accepting: open.accepting.as_ref() == Some(&invite.id),
                    invite: invite.clone(),
                    with_organization,
                };
                invite_row(&self.app, row, cx)
            });
            v_flex()
                .w_full()
                .flex_none()
                .child(
                    read_heading(id, title)
                        .px(px(ROW_INSET))
                        .pt(px(16.))
                        .pb(px(6.))
                        .text_size(theme::text_body())
                        .font_weight(FontWeight::SEMIBOLD),
                )
                .child(column_names(group, with_organization))
                .children(rows)
        });
        let table = v_flex()
            .w_full()
            .min_w(px(TABLE_MIN_WIDTH))
            .flex_none()
            .children(groups);
        div()
            .relative()
            .flex_1()
            .min_h_0()
            .w_full()
            .child(
                div()
                    .id("all-teams-invites")
                    .debug_selector(|| "all-teams-invites".into())
                    .size_full()
                    .px(px(PAGE_PADDING - ROW_INSET))
                    .pb(px(PAGE_PADDING))
                    .overflow_scroll()
                    .track_scroll(&self.invites_scroll)
                    .child(table),
            )
            .horizontal_scrollbar(&self.invites_scroll)
            .into_any_element()
    }
}

fn column_names(group: InviteGroup, with_organization: bool) -> Div {
    let team = (group == InviteGroup::OwnerApproval).then(|| cell(tr("all_teams.add_to_team")));
    h_flex()
        .w_full()
        .px(px(ROW_INSET))
        .pb(px(4.))
        .gap(px(12.))
        .text_color(theme::text_muted())
        .child(cell(tr("sidebar.shared_channel")).flex_basis(CHANNEL_SHARE))
        .child(cell(tr("all_teams.sent_by")))
        .when(with_organization, |row| {
            row.child(cell(tr("shared_tab.access_org")))
        })
        .child(
            cell(tr("all_teams.expires_in"))
                .flex_none()
                .w(px(EXPIRES_WIDTH)),
        )
        .children(team)
        .child(div().flex_none().w(px(ANSWER_WIDTH)))
}

fn invite_row(app: &Entity<AppState>, row: Row, cx: &App) -> Div {
    let Row {
        invite,
        declined,
        accepting,
        with_organization,
    } = row;
    let external = invite.external.then(|| tr("all_teams.external"));
    let expires = (invite.expires_at).map(|at| time_left(at, Utc::now()));
    let organization = invite.organization.clone().unwrap_or_default();
    let team = (InviteGroup::of(&invite) == InviteGroup::OwnerApproval)
        .then(|| invite.team_name.clone().unwrap_or_default());
    let fact = |label: &str, value: &str| match value.is_empty() {
        true => String::new(),
        false => format!("{}: {value}", tr(label)),
    };
    let expires = expires.unwrap_or_default();
    let spoken = joined([
        invite.channel_name.clone(),
        external.clone().unwrap_or_default(),
        fact("all_teams.sent_by", &invite.inviter_name),
        fact("shared_tab.access_org", &organization),
        fact("all_teams.expires_in", &expires),
        fact("all_teams.add_to_team", team.as_deref().unwrap_or_default()),
    ]);
    let selector = format!("all-teams-invite/{}", invite.channel_name);
    h_flex()
        .debug_selector(move || selector)
        .w_full()
        .min_h(px(ROW_HEIGHT))
        .flex_none()
        .px(px(ROW_INSET))
        .gap(px(12.))
        .items_center()
        .rounded(px(8.))
        .hover(|row| row.bg(theme::row_hover()))
        .child(
            h_flex()
                .id(SharedString::from(format!("invite-{}", invite.id)))
                .text_reading(spoken)
                .flex_1()
                .flex_basis(CHANNEL_SHARE)
                .min_w_0()
                .gap(px(4.))
                .text_size(theme::text_body())
                .child(
                    div()
                        .min_w_0()
                        .truncate()
                        .child(invite.channel_name.clone()),
                )
                .children(external.map(|external| {
                    div()
                        .flex_none()
                        .text_color(theme::text_soft())
                        .child(external)
                })),
        )
        .child(
            h_flex()
                .flex_1()
                .min_w_0()
                .gap(px(8.))
                .items_center()
                .child(div().flex_none().size(px(AVATAR_SIZE)).child(person_avatar(
                    &app.read(cx).directory,
                    Some(&invite.inviter_id),
                    &invite.inviter_name,
                    AVATAR_SIZE,
                )))
                .child(cell(invite.inviter_name.clone())),
        )
        .when(with_organization, |row| row.child(cell(organization)))
        .child(
            cell(expires)
                .flex_none()
                .w(px(EXPIRES_WIDTH))
                .text_color(theme::text_soft()),
        )
        .children(team.map(cell))
        .child(
            h_flex()
                .flex_none()
                .w(px(ANSWER_WIDTH))
                .justify_end()
                .gap(px(8.))
                .children(answer(app, invite, declined, accepting, cx)),
        )
}

fn answer(
    app: &Entity<AppState>,
    invite: ReceivedInvitation,
    declined: bool,
    accepting: bool,
    cx: &App,
) -> Vec<AnyElement> {
    let can_answer = app.read(cx).can_answer_invites();
    let id = invite.id.clone();
    let says = |key: &str| {
        read_text(SharedString::from(format!("invite-state-{id}")), tr(key))
            .min_w_0()
            .text_right()
            .text_size(theme::text_small())
            .text_color(theme::text_soft())
            .into_any_element()
    };
    match invite.state {
        InvitationState::Sent if declined => vec![says("all_teams.you_declined")],
        InvitationState::Sent if !can_answer => Vec::new(),
        InvitationState::Sent => {
            let (decline_app, accept_app) = (app.clone(), app.clone());
            let (declined_id, decline_tag) =
                (id.clone(), format!("decline/{}", invite.channel_name));
            let accept_tag = format!("accept/{}", invite.channel_name);
            let named = |label: &str| format!("{} {}", tr(label), invite.channel_name);
            let (decline_name, accept_name) = (named("notify.decline"), named("notify.accept"));
            vec![
                div()
                    .debug_selector(move || decline_tag)
                    .child(
                        Button::new(SharedString::from(format!("invite-decline-{id}")))
                            .small()
                            .label(tr("notify.decline"))
                            .disabled(accepting)
                            .accessibility_label(decline_name)
                            .on_click(move |_, _, cx| {
                                decline_app.update(cx, |state, cx| {
                                    state.decline_channel_invite(&declined_id, cx)
                                });
                            }),
                    )
                    .into_any_element(),
                div()
                    .debug_selector(move || accept_tag)
                    .child(
                        Button::new(SharedString::from(format!("invite-accept-{id}")))
                            .small()
                            .primary()
                            .label(tr("notify.accept"))
                            .disabled(accepting)
                            .accessibility_label(accept_name)
                            .on_click(move |_, window, cx| {
                                open_accept_invite(&accept_app, &invite, window, cx)
                            }),
                    )
                    .into_any_element(),
            ]
        }
        InvitationState::Validating => vec![says("all_teams.validating")],
        InvitationState::Pending => vec![says("all_teams.owner_approval")],
        InvitationState::Declined if !can_answer => vec![says("all_teams.request_denied")],
        InvitationState::Declined => {
            let (app, removed) = (app.clone(), id.clone());
            let tag = format!("remove/{}", invite.channel_name);
            vec![
                says("all_teams.request_denied"),
                div()
                    .debug_selector(move || tag)
                    .child(
                        Button::new(SharedString::from(format!("invite-remove-{id}")))
                            .small()
                            .ghost()
                            .icon(IconName::Close)
                            .accessibility_label(tr("all_teams.remove_invite"))
                            .on_click(move |_, _, cx| {
                                app.update(cx, |state, cx| {
                                    state.remove_channel_invite(&removed, cx)
                                });
                            }),
                    )
                    .into_any_element(),
            ]
        }
        InvitationState::Revoked | InvitationState::Other => Vec::new(),
    }
}

#[cfg(test)]
mod tests {
    use chrono::{Duration, Utc};

    use super::time_left;

    #[test]
    fn the_time_left_is_told_in_the_largest_unit() {
        let _english = crate::i18n::locale_test_lock();
        let now = Utc::now();
        let left = |left: Duration| time_left(now + left, now);
        assert_eq!(left(Duration::hours(49)), "2 days");
        assert_eq!(left(Duration::hours(25)), "1 day");
        assert_eq!(left(Duration::minutes(61)), "1h");
        assert_eq!(left(Duration::minutes(59)), "59m");
        assert_eq!(left(Duration::minutes(-5)), "0m");
    }
}
