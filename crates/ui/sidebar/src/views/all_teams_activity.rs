//! The tab "Analytics": how much each team of the user is used.

use app_ui_kit::list_cursor::{RING_WIDTH, TabStop as _};
use app_ui_kit::spoken::{SpokenControl as _, joined, read_news, read_text};
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::menu::{DropdownMenu as _, PopupMenuItem};
use gpui_kit::component::scroll::ScrollableElement as _;
use gpui_kit::component::{Sizable as _, h_flex, v_flex};
use gpui_kit::*;
use state::all_teams::TabLoad;
use teams_core::{ActivityRange, TeamActivity, TeamKind};

use super::all_teams_invites::{TABLE_MIN_WIDTH, cell, message};
use super::all_teams_view::{AllTeamsView, PAGE_PADDING, ROW_INSET};
use crate::format::calendar_range_label;
use crate::i18n::tr;
use crate::theme;

const ROW_HEIGHT: f32 = 44.;
const CHART_WIDTH: f32 = 56.;
const CHART_HEIGHT: f32 = 20.;
/// What Teams does not tell.
const UNKNOWN: &str = "-";

fn range_label(range: ActivityRange) -> String {
    tr(match range {
        ActivityRange::Week => "all_teams.last_7_days",
        ActivityRange::Month => "all_teams.last_30_days",
        ActivityRange::Quarter => "all_teams.last_90_days",
    })
}

fn kind_label(kind: TeamKind) -> String {
    tr(match kind {
        TeamKind::Public => "all_teams.public",
        TeamKind::Private => "all_teams.private",
        TeamKind::WholeOrganization => "all_teams.whole_organization",
    })
}

/// The columns after the name, in the order of Teams.
const COLUMNS: [&str; 6] = [
    "all_teams.people_column",
    "all_teams.active_users",
    "all_teams.active_guests",
    "all_teams.posts",
    "all_teams.replies",
    "all_teams.team_type",
];

fn values(team: &TeamActivity, people: Option<u32>) -> [String; 6] {
    let number = |value: Option<u64>| value.map_or(UNKNOWN.into(), |value| value.to_string());
    [
        number(people.map(u64::from)),
        number(team.active_users),
        number(team.active_guests),
        number(team.posts),
        number(team.replies),
        team.kind.map_or(UNKNOWN.into(), kind_label),
    ]
}

/// The height of each day from the bottom, from 0 to 1.
fn heights(days: &[u64]) -> Vec<f32> {
    let most = days.iter().copied().max().unwrap_or_default().max(1) as f32;
    days.iter().map(|day| *day as f32 / most).collect()
}

fn chart(days: &[u64]) -> impl IntoElement + use<> {
    let heights = heights(days);
    canvas(
        |_, _, _| (),
        move |bounds, _, window, _| {
            if heights.len() < 2 {
                return;
            }
            let step = bounds.size.width / (heights.len() - 1) as f32;
            let mut line = PathBuilder::stroke(px(1.5));
            for (at, height) in heights.iter().enumerate() {
                let to = point(
                    bounds.left() + step * at as f32,
                    bounds.bottom() - bounds.size.height * *height,
                );
                match at {
                    0 => line.move_to(to),
                    _ => line.line_to(to),
                }
            }
            if let Ok(line) = line.build() {
                window.paint_path(line, theme::accent());
            }
        },
    )
    .flex_none()
    .w(px(CHART_WIDTH))
    .h(px(CHART_HEIGHT))
}

impl AllTeamsView {
    pub(super) fn activity(&self, cx: &mut Context<Self>) -> Div {
        let Some(open) = &self.app.read(cx).all_teams else {
            return div();
        };
        let range = open.range;
        let period = open
            .activity
            .loaded()
            .and_then(|activity| Some(calendar_range_label(activity.start?, activity.end?)));
        let content = match &open.activity {
            TabLoad::Loading => message(read_news(
                "all-teams-activity-loading",
                tr("calendar.view.loading"),
            ))
            .text_color(theme::text_muted())
            .into_any_element(),
            TabLoad::Failed => message(read_news(
                "all-teams-activity-failed",
                tr("all_teams.activity_failed"),
            ))
            .child(
                Button::new("all-teams-activity-retry")
                    .small()
                    .label(tr("common.retry"))
                    .on_click(cx.listener(|this, _, _, cx| {
                        (this.app).update(cx, |state, cx| state.load_teams_activity(cx));
                    })),
            )
            .into_any_element(),
            TabLoad::Loaded(activity) if activity.teams.is_empty() => message(read_news(
                "all-teams-activity-none",
                tr("all_teams.no_results"),
            ))
            .into_any_element(),
            TabLoad::Loaded(activity) => {
                let count = activity.teams.len();
                self.activity_table(count, cx)
            }
        };
        v_flex()
            .debug_selector(|| "all-teams-activity".into())
            .flex_1()
            .min_h_0()
            .w_full()
            .child(
                h_flex()
                    .flex_none()
                    .px(px(PAGE_PADDING))
                    .py(px(8.))
                    .gap(px(12.))
                    .items_center()
                    .child(self.range_button(range))
                    .children(period.map(|period| {
                        read_text("all-teams-activity-period", period)
                            .text_size(theme::text_small())
                            .text_color(theme::text_muted())
                    })),
            )
            .child(content)
    }

    fn range_button(&self, chosen: ActivityRange) -> impl IntoElement + use<> {
        let app = self.app.clone();
        div().debug_selector(|| "all-teams-range".into()).child(
            Button::new("all-teams-range")
                .ghost()
                .small()
                .label(range_label(chosen))
                .dropdown_caret(true)
                .dropdown_menu(move |menu, _, _| {
                    ActivityRange::ALL.into_iter().fold(menu, |menu, range| {
                        let app = app.clone();
                        let item = PopupMenuItem::new(range_label(range)).checked(range == chosen);
                        menu.item(item.on_click(move |_, _, cx| {
                            app.update(cx, |state, cx| state.show_activity_of(range, cx));
                        }))
                    })
                }),
        )
    }

    fn activity_table(&self, count: usize, cx: &mut Context<Self>) -> AnyElement {
        let names = h_flex()
            .flex_none()
            .w_full()
            .px(px(PAGE_PADDING))
            .pb(px(4.))
            .gap(px(12.))
            .text_color(theme::text_muted())
            .child(cell(tr("new_chat.name")).flex_basis(relative(0.2)))
            .children(COLUMNS.map(|column| cell(tr(column))));
        let rows = cx.processor(|this, range: std::ops::Range<usize>, _, cx| {
            let state = this.app.read(cx);
            let open = state.all_teams.as_ref();
            let teams = open.and_then(|open| open.activity.loaded());
            let teams = teams.and_then(|activity| activity.teams.get(range));
            let rows = teams.unwrap_or_default().iter().map(|team| {
                let about = open.and_then(|open| open.about.get(&team.group_id));
                let people = about.map(|about| about.people).filter(|people| *people > 0);
                let known =
                    (state.sidebar.teams.iter()).any(|entry| entry.team.id == team.group_id);
                this.activity_row(team, people, known)
            });
            rows.collect::<Vec<_>>()
        });
        let table = v_flex()
            .h_full()
            .w_full()
            .min_w(px(TABLE_MIN_WIDTH))
            .child(names)
            .child(
                uniform_list("all-teams-activity-list", count, rows)
                    .track_scroll(&self.activity_scroll)
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .px(px(PAGE_PADDING - ROW_INSET))
                    .pb(px(PAGE_PADDING - ROW_INSET)),
            );
        div()
            .relative()
            .flex_1()
            .min_h_0()
            .w_full()
            .child(
                div()
                    .id("all-teams-activity-table")
                    .size_full()
                    .overflow_x_scroll()
                    .restrict_scroll_to_axis()
                    .track_scroll(&self.sideways_scroll)
                    .child(table),
            )
            .horizontal_scrollbar(&self.sideways_scroll)
            .into_any_element()
    }

    /// A team that is not in the list of the user cannot be opened.
    fn activity_row(&self, team: &TeamActivity, people: Option<u32>, known: bool) -> AnyElement {
        let values = values(team, people);
        let facts = COLUMNS.iter().zip(&values);
        let facts = facts.map(|(column, value)| format!("{}: {value}", tr(column)));
        let spoken = joined(std::iter::once(team.name.clone()).chain(facts));
        let selector = format!("all-teams-activity/{}", team.name);
        let cells = values.into_iter().enumerate().map(|(at, value)| match at {
            1 => h_flex()
                .flex_1()
                .min_w_0()
                .gap(px(8.))
                .items_center()
                .overflow_hidden()
                .child(
                    div()
                        .flex_none()
                        .text_size(theme::text_small())
                        .child(value),
                )
                .child(chart(&team.daily_users)),
            _ => cell(value),
        });
        let row = h_flex()
            .id(SharedString::from(format!("activity-{}", team.group_id)))
            .debug_selector(move || selector)
            .h(px(ROW_HEIGHT))
            .flex_none()
            .w_full()
            .px(px(ROW_INSET))
            .gap(px(12.))
            .items_center()
            .rounded(px(8.))
            .child(
                cell(team.name.clone())
                    .flex_basis(relative(0.2))
                    .text_size(theme::text_body())
                    .font_weight(FontWeight::SEMIBOLD),
            )
            .children(cells);
        if !known {
            return row.text_reading(spoken).into_any_element();
        }
        let (app, team_id) = (self.app.clone(), team.group_id.clone());
        row.button_named(spoken)
            .border_color(transparent_black())
            .tab_stop_with_ring()
            .px(px(ROW_INSET - RING_WIDTH))
            .cursor_pointer()
            .hover(|row| row.bg(theme::row_hover()))
            .on_press(move |_: &ClickEvent, _, cx| {
                app.update(cx, |state, cx| state.open_team_channels(&team_id, cx))
            })
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::heights;

    #[test]
    fn the_busiest_day_is_the_highest_and_no_use_is_flat() {
        assert_eq!(heights(&[2, 4, 0]), [0.5, 1., 0.]);
        assert_eq!(heights(&[0, 0]), [0., 0.]);
        assert!(heights(&[]).is_empty());
    }
}
