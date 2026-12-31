use app_base::format::clock_label;
use app_base::format::{WeekdayWidth, weekday_name};
use app_base::month_grid::week_number;
use std::rc::Rc;

use app_ui_kit::spoken::{SpokenControl as _, joined};
use chatsvc::CalendarEvent;
use chrono::{Datelike, Local, NaiveDate, Weekday};
use gpui_kit::component::menu::ContextMenuExt as _;
use gpui_kit::component::{h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::calendar_event_dialog::{event_tooltip, open_calendar_event};
use super::calendar_view::event_menu;
use super::spoken_event::{SpokenEvent, event_id, spoken_day};
use crate::CalendarState;
use crate::call::week_grid::{
    AllDayBar, WeekDay, all_day_bars, all_day_lanes, bar_start_time, is_effective_all_day,
    month_shown,
};
use crate::theme;

pub const MONTH_GRID_TAG: &str = "shell/islands/calendar/month";
const WEEKDAY_HEADER_HEIGHT: f32 = 32.;
const WEEK_NUMBER_WIDTH: f32 = 28.;
const VISIBLE_EVENTS: usize = 3;
const DAY_NUMBER_SIZE: f32 = 24.;
const CHIP_HEIGHT: f32 = 20.;
const CELL_PADDING: f32 = 4.;
const CHIP_GAP: f32 = 2.;

/// A day's timed events by start. All-day events, and timed ones of a day or longer, are drawn
/// as bars across the week.
pub(super) fn timed_events(day: &WeekDay) -> Vec<usize> {
    let mut timed: Vec<(i64, usize)> = day
        .blocks
        .iter()
        .map(|block| (block.start_minute, block.event_index))
        .collect();
    timed.sort();
    timed.into_iter().map(|(_, index)| index).collect()
}

/// The height of `lanes` lines of chips, gaps between them included.
fn lanes_height(lanes: usize) -> f32 {
    lanes as f32 * (CHIP_HEIGHT + CHIP_GAP) - if lanes > 0 { CHIP_GAP } else { 0. }
}

fn more_label(hidden: usize) -> String {
    let mut args = std::collections::HashMap::new();
    args.insert("count".to_owned(), hidden.to_string());
    app_base::ui_locale::tr_args("calendar.view.more", &args)
}

fn event_chip(
    state: &Entity<CalendarState>,
    id: SharedString,
    event: &CalendarEvent,
    color: Hsla,
    send_response: bool,
    // The first day of this part of the bar, when the event is drawn as a bar.
    bar: Option<NaiveDate>,
) -> AnyElement {
    let open_state = state.clone();
    let open_event = Rc::new(event.clone());
    let menu_state = state.clone();
    let menu_event = event.clone();
    // The time is the wall clock of the meeting's own date, also across a daylight saving switch.
    let (all_day, start) = match bar {
        Some(first_day) => (true, bar_start_time(event, first_day, Local)),
        None => {
            let all_day = is_effective_all_day(event, Local);
            (
                all_day,
                (!all_day).then(|| event.start.with_timezone(&Local)),
            )
        }
    };
    let time = start.map(|start| clock_label(&start));
    let subject_tag = format!("calendar-event/{}", event.subject);
    h_flex()
        .id(id)
        .debug_selector(move || subject_tag)
        .h(px(CHIP_HEIGHT))
        .flex_none()
        .w_full()
        .px(px(6.))
        .gap(px(6.))
        .items_center()
        .relative()
        .rounded(px(6.))
        .bg(color.opacity(if all_day { 0.28 } else { 0.14 }))
        .hover(move |chip| chip.bg(color.opacity(if all_day { 0.4 } else { 0.24 })))
        .text_size(theme::text_caption())
        .text_color(theme::text())
        .children(time.map(|time| div().flex_none().text_color(theme::text_soft()).child(time)))
        .child(div().flex_1().min_w_0().truncate().child({
            let label = super::calendar_view::source_label(event);
            if label.is_empty() {
                event.subject.clone()
            } else {
                format!("{} · {label}", event.subject)
            }
        }))
        .child(SpokenEvent {
            id: "spoken".into(),
            calendar: state.clone(),
            event: open_event.clone(),
            whose: None,
        })
        .tooltip(event_tooltip(event))
        // The chip opens its meeting; the rest of the cell opens the day.
        .on_click(move |_, window, cx| {
            cx.stop_propagation();
            let event = CalendarEvent::clone(&open_event);
            open_calendar_event(open_state.clone(), event, window, cx);
        })
        .context_menu(move |menu, window, cx| {
            event_menu(menu, &menu_state, &menu_event, send_response, window, cx)
        })
        .into_any_element()
}

#[allow(clippy::too_many_arguments)]
fn day_cell(
    state: &Entity<CalendarState>,
    day: &WeekDay,
    events: &[CalendarEvent],
    colors: &[Hsla],
    shown_month: NaiveDate,
    today: NaiveDate,
    send_response: bool,
    (bar_lanes, hidden_bars): (usize, usize),
) -> Stateful<Div> {
    let date = day.date;
    let in_month = date.month() == shown_month.month();
    let is_today = date == today;
    let indexes = timed_events(day);
    let shown_timed = VISIBLE_EVENTS - bar_lanes;
    let hidden = hidden_bars + indexes.len().saturating_sub(shown_timed);
    let number = if date.day() == 1 {
        format!(
            "{} {}",
            app_base::format::month_name(date)
                .chars()
                .take(3)
                .collect::<String>(),
            date.day()
        )
    } else {
        date.day().to_string()
    };
    let open_state = state.clone();
    let open_day = {
        let state = state.clone();
        move |cx: &mut App| state.update(cx, |state, cx| state.show_calendar_day(date, cx))
    };
    let open_from_more = open_day.clone();
    let spoken_date = spoken_day(date, today);
    v_flex()
        .id(SharedString::from(format!("calendar-month-{date}")))
        .flex_1()
        .min_w_0()
        .h_full()
        .p(px(CELL_PADDING))
        .gap(px(CHIP_GAP))
        .overflow_hidden()
        .cursor_pointer()
        .when(!in_month, |cell| cell.bg(theme::background().opacity(0.35)))
        .hover(|cell| cell.bg(theme::row_hover()))
        .child(
            h_flex().child(
                div()
                    .id("day")
                    .button_named(spoken_date.clone())
                    .on_a11y_action(AccessibleAction::Click, move |_, _, cx| open_day(cx))
                    .h(px(DAY_NUMBER_SIZE))
                    .min_w(px(DAY_NUMBER_SIZE))
                    .px(px(6.))
                    .flex()
                    .items_center()
                    .justify_center()
                    .rounded_full()
                    .text_size(theme::text_small())
                    .when(is_today, |number| {
                        number
                            .bg(theme::accent())
                            .text_color(theme::on_accent())
                            .font_weight(FontWeight::SEMIBOLD)
                    })
                    .when(!is_today, |number| {
                        number.text_color(if in_month {
                            theme::text()
                        } else {
                            theme::text_faint()
                        })
                    })
                    .child(number),
            ),
        )
        // Room for the all-day bars, which the week row draws on top.
        .when(bar_lanes > 0, |cell| {
            cell.child(div().flex_none().h(px(lanes_height(bar_lanes))))
        })
        .children(
            indexes
                .iter()
                .take(shown_timed)
                .filter_map(|index| Some((*index, events.get(*index)?, *colors.get(*index)?)))
                .map(|(index, event, color)| {
                    let id = event_id(events, index);
                    let id = SharedString::from(format!("calendar-month-{date}-{id}"));
                    event_chip(state, id, event, color, send_response, None)
                }),
        )
        .when(hidden > 0, |cell| {
            cell.child(
                div()
                    .id("more")
                    .button_named(joined([more_label(hidden), spoken_date]))
                    .on_a11y_action(AccessibleAction::Click, move |_, _, cx| open_from_more(cx))
                    .px(px(6.))
                    .text_size(theme::text_caption())
                    .text_color(theme::text_muted())
                    .child(more_label(hidden)),
            )
        })
        .on_click(move |_, _, cx| {
            open_state.update(cx, |state, cx| state.show_calendar_day(date, cx));
        })
}

/// An all-day event, or a timed one of a day or longer, as one bar over the days it covers in
/// this week, as Outlook draws it.
fn week_bar(
    state: &Entity<CalendarState>,
    week: &[WeekDay],
    bar: &AllDayBar,
    events: &[CalendarEvent],
    colors: &[Hsla],
    send_response: bool,
) -> Option<AnyElement> {
    let event = events.get(bar.event_index)?;
    let color = *colors.get(bar.event_index)?;
    let columns = week.len() as f32;
    let first_day = week.get(bar.first)?.date;
    let id = SharedString::from(format!(
        "calendar-month-{first_day}-bar-{}",
        event_id(events, bar.event_index)
    ));
    Some(
        div()
            .absolute()
            // Below the day number, on the bar's line.
            .top(px(CELL_PADDING
                + DAY_NUMBER_SIZE
                + CHIP_GAP
                + bar.lane as f32 * (CHIP_HEIGHT + CHIP_GAP)))
            .left(relative(bar.first as f32 / columns))
            .w(relative((bar.last - bar.first + 1) as f32 / columns))
            .px(px(CELL_PADDING))
            .child(event_chip(
                state,
                id,
                event,
                color,
                send_response,
                Some(first_day),
            ))
            .into_any_element(),
    )
}

fn horizontal_line() -> Div {
    div().w_full().h(px(1.)).flex_none().bg(theme::border())
}

fn vertical_line() -> Div {
    div().w(px(1.)).h_full().flex_none().bg(theme::border())
}

fn week_number_cell(week_num: u32) -> Div {
    div()
        .w(px(WEEK_NUMBER_WIDTH))
        .h_full()
        .flex_none()
        .pt(px(CELL_PADDING))
        .flex()
        .items_start()
        .justify_center()
        .child(
            div()
                .h(px(DAY_NUMBER_SIZE))
                .flex()
                .items_center()
                .justify_center()
                .text_size(theme::text_caption())
                .text_color(theme::text_muted())
                .child(week_num.to_string()),
        )
}

#[allow(clippy::too_many_arguments)]
pub fn month_grid(
    state: &Entity<CalendarState>,
    start: NaiveDate,
    days: &[WeekDay],
    events: &[CalendarEvent],
    colors: &[Hsla],
    today: NaiveDate,
    weekdays: [Weekday; 7],
    show_week_numbers: bool,
    send_response: bool,
) -> Div {
    let shown_month = month_shown(start);
    let first_day = weekdays[0];
    let mut rows = v_flex().flex_1().min_h_0().w_full();
    for week in days.chunks(7) {
        let bars = all_day_bars(week);
        let bar_lanes = all_day_lanes(&bars).min(VISIBLE_EVENTS);
        let week_num = week.first().map(|day| week_number(day.date, first_day));
        let mut row = h_flex().size_full();
        for (position, day) in week.iter().enumerate() {
            if position > 0 {
                row = row.child(vertical_line());
            }
            let hidden_bars = bars
                .iter()
                .filter(|bar| bar.lane >= bar_lanes && (bar.first..=bar.last).contains(&position))
                .count();
            row = row.child(day_cell(
                state,
                day,
                events,
                colors,
                shown_month,
                today,
                send_response,
                (bar_lanes, hidden_bars),
            ));
        }
        let shown_bars = bars
            .iter()
            .filter(|bar| bar.lane < bar_lanes)
            .filter_map(|bar| week_bar(state, week, bar, events, colors, send_response));
        rows = rows.child(horizontal_line()).child(
            h_flex()
                .flex_1()
                .min_h_0()
                .w_full()
                .when(show_week_numbers, |outer| {
                    outer
                        .children(week_num.map(week_number_cell))
                        .child(vertical_line())
                })
                .child(
                    div()
                        .relative()
                        .flex_1()
                        .min_w_0()
                        .h_full()
                        // A short window must not let bars paint over the next week.
                        .overflow_hidden()
                        .child(row)
                        .children(shown_bars),
                ),
        );
    }
    v_flex()
        .debug_selector(|| MONTH_GRID_TAG.into())
        .flex_1()
        .min_h_0()
        .w_full()
        .child(
            h_flex()
                .h(px(WEEKDAY_HEADER_HEIGHT))
                .flex_none()
                .w_full()
                .when(show_week_numbers, |header| {
                    header
                        .child(div().w(px(WEEK_NUMBER_WIDTH)).flex_none())
                        .child(div().w(px(1.)).flex_none())
                })
                .children(weekdays.iter().map(|day| {
                    div()
                        .flex_1()
                        .px(px(10.))
                        .text_size(theme::text_small())
                        .text_color(theme::text_muted())
                        .child(weekday_name(*day, WeekdayWidth::Short))
                })),
        )
        .child(rows)
}

#[cfg(test)]
mod tests {
    use super::{WeekDay, lanes_height, more_label, timed_events};
    use crate::call::week_grid::WeekBlock;
    use chrono::NaiveDate;

    #[test]
    fn a_day_lists_its_timed_events_by_start_and_leaves_all_day_ones_to_the_bars() {
        let block = |event_index, start_minute| WeekBlock {
            event_index,
            start_minute,
            end_minute: start_minute + 30,
            lane: 0,
            lanes: 1,
        };
        let day = WeekDay {
            date: NaiveDate::from_ymd_opt(2026, 11, 9).unwrap(),
            all_day: vec![4],
            blocks: vec![block(2, 600), block(1, 540)],
        };
        assert_eq!(timed_events(&day), [1, 2]);
        assert_eq!(lanes_height(0), 0.);
        assert_eq!(lanes_height(2), 42.);
        let _guard = crate::i18n::locale_test_lock();
        app_base::ui_locale::apply_locale("en");
        assert_eq!(more_label(2), "+2 more");
        app_base::ui_locale::apply_locale("de");
        assert_eq!(more_label(2), "+2 weitere");
        app_base::ui_locale::apply_locale("en");
    }
}
