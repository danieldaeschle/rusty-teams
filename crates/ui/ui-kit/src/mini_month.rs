//! A small month: the calendar list pane, the date picker popover and the date filters of a search.

use std::ops::RangeBounds;
use std::rc::Rc;

use chrono::{Datelike, Duration, Months, NaiveDate, Weekday};
use gpui_kit::assets::IconName;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::{Disableable as _, Sizable as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::spoken::{SpokenControl as _, joined, read_news};
use crate::theme;
use app_base::month_grid::{MONTH_GRID_DAYS, month_grid_start, week_number};
use app_base::ui_locale::tr;

pub type PickDate = Rc<dyn Fn(NaiveDate, &mut Window, &mut App)>;

/// Weekday initials in column order from the first day, in the app language.
pub fn weekday_letters(first_day: Weekday) -> [String; 7] {
    let mut day = first_day;
    std::array::from_fn(|_| {
        let letter = app_base::format::weekday_name(day, app_base::format::WeekdayWidth::Letter);
        day = day.succ();
        letter
    })
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MiniMonthCell {
    pub date: NaiveDate,
    pub in_month: bool,
    /// Inside the range the grid shows.
    pub shown: bool,
    pub today: bool,
}

pub fn mini_month_cell(
    date: NaiveDate,
    month: NaiveDate,
    shown: &[NaiveDate],
    today: NaiveDate,
) -> MiniMonthCell {
    MiniMonthCell {
        date,
        in_month: date.month() == month.month() && date.year() == month.year(),
        shown: shown.contains(&date),
        today: date == today,
    }
}

fn spoken_day(cell: &MiniMonthCell) -> String {
    let today = cell.today.then(|| tr("calendar.view.today"));
    joined([
        app_base::format::weekday_long_date_label(cell.date),
        today.unwrap_or_default(),
    ])
}

/// Weekday initials and six weeks of day cells; the shown range is a band, today a circle.
/// A click picks one of the `allowed` days.
#[allow(clippy::too_many_arguments)]
pub fn mini_month_grid(
    id: &'static str,
    month: NaiveDate,
    shown: &[NaiveDate],
    first_day: Weekday,
    today: NaiveDate,
    cell_size: f32,
    show_week_numbers: bool,
    allowed: impl RangeBounds<NaiveDate>,
    on_pick: PickDate,
) -> Div {
    let start = month_grid_start(month, first_day);
    let week_col_width = (cell_size - 6.).max(20.);
    let weeks = (0..MONTH_GRID_DAYS)
        .map(|offset| start + Duration::days(offset))
        .collect::<Vec<_>>()
        .chunks(7)
        .map(|week| {
            let week_num = week_number(week[0], first_day);
            h_flex()
                .when(show_week_numbers, |row| {
                    row.child(
                        div()
                            .w(px(week_col_width))
                            .h(px(cell_size))
                            .flex()
                            .items_center()
                            .justify_center()
                            .text_size(theme::text_caption())
                            .text_color(theme::text_muted())
                            .child(week_num.to_string()),
                    )
                })
                .children(week.iter().map(|date| {
                    let cell = mini_month_cell(*date, month, shown, today);
                    let pick = on_pick.clone();
                    let date = *date;
                    let allowed = allowed.contains(&date);
                    let id = format!("{id}-{date}");
                    div()
                        .id(SharedString::from(id.clone()))
                        .debug_selector(|| id)
                        .button_named(spoken_day(&cell))
                        .aria_toggled(cell.shown.into())
                        .size(px(cell_size))
                        .flex()
                        .items_center()
                        .justify_center()
                        .when(cell.shown, |band| band.bg(theme::popup_hover()))
                        .child(
                            div()
                                .size(px(cell_size - 4.))
                                .flex()
                                .items_center()
                                .justify_center()
                                .rounded_full()
                                .text_size(theme::text_small())
                                .text_color(if cell.in_month && allowed {
                                    theme::text()
                                } else {
                                    theme::text_faint()
                                })
                                .when(cell.today, |circle| {
                                    circle
                                        .bg(theme::accent())
                                        .text_color(theme::on_accent())
                                        .font_weight(FontWeight::SEMIBOLD)
                                })
                                .when(allowed, |circle| circle.cursor_pointer())
                                .when(allowed && !cell.today, |circle| {
                                    circle.hover(|circle| circle.bg(theme::border_strong()))
                                })
                                .child(date.day().to_string()),
                        )
                        .when(allowed, |day| {
                            day.on_press(move |_, window, cx| pick(date, window, cx))
                        })
                        .when(!allowed, |day| day.aria_disabled(true))
                }))
        })
        .collect::<Vec<_>>();
    v_flex()
        .child(
            h_flex()
                .when(show_week_numbers, |header| {
                    header.child(div().w(px(week_col_width)).h(px(cell_size)))
                })
                .children(weekday_letters(first_day).map(|letter| {
                    div()
                        .size(px(cell_size))
                        .flex()
                        .items_center()
                        .justify_center()
                        .text_size(theme::text_caption())
                        .text_color(theme::text_muted())
                        .child(letter)
                })),
        )
        .children(weeks)
}

/// The name of the month and the arrows, which give the first day of the month to go to.
/// An arrow is off when that month has none of the `allowed` days.
pub fn month_header(
    month: NaiveDate,
    allowed: impl RangeBounds<NaiveDate>,
    on_move: PickDate,
) -> Div {
    let arrow = |id: &'static str, icon, tooltip, target: Option<NaiveDate>| {
        let on_move = on_move.clone();
        Button::new(id)
            .debug_selector(move || id.into())
            .small()
            .ghost()
            .icon(icon)
            .tooltip(tr(tooltip))
            .disabled(target.is_none())
            .on_click(move |_, window, cx| on_move(target.unwrap_or(month), window, cx))
    };
    let one = Months::new(1);
    let has_earlier = month.pred_opt().is_some_and(|day| allowed.contains(&day));
    let back = month.checked_sub_months(one).filter(|_| has_earlier);
    let forward = month.checked_add_months(one);
    h_flex()
        .items_center()
        .justify_between()
        .pb(px(4.))
        .child(
            read_news(
                "date-picker-month",
                app_base::format::month_year_label(month),
            )
            .pl(px(6.))
            .text_size(theme::text_body())
            .font_weight(FontWeight::SEMIBOLD)
            .text_color(theme::text()),
        )
        .child(
            h_flex()
                .child(arrow(
                    "date-picker-back",
                    IconName::ChevronLeft,
                    "calendar.view.previous_month_short",
                    back,
                ))
                .child(arrow(
                    "date-picker-forward",
                    IconName::ChevronRight,
                    "calendar.view.next_month_short",
                    forward.filter(|day| allowed.contains(day)),
                )),
        )
}

#[cfg(test)]
mod tests {
    use chrono::NaiveDate;

    use super::mini_month_cell;

    #[test]
    fn mini_month_marks_the_shown_range_and_today() {
        let day = |d| NaiveDate::from_ymd_opt(2026, 11, d).unwrap();
        let shown: Vec<_> = (16..=20).map(day).collect();
        let cell = mini_month_cell(day(18), day(1), &shown, day(15));
        assert!(cell.in_month && cell.shown && !cell.today);
        let today = mini_month_cell(day(15), day(1), &shown, day(15));
        assert!(today.today && !today.shown);
        let outside = mini_month_cell(
            NaiveDate::from_ymd_opt(2026, 12, 1).unwrap(),
            day(1),
            &shown,
            day(15),
        );
        assert!(!outside.in_month);
    }
}
