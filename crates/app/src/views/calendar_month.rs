use app_base::format::clock_format;
use app_base::format::{WeekdayWidth, weekday_name};
use chatsvc::CalendarEvent;
use chrono::{Datelike, FixedOffset, NaiveDate, Weekday};
use gpui_kit::component::menu::ContextMenuExt as _;
use gpui_kit::component::{h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::calendar_event_dialog::open_calendar_event;
use super::calendar_view::event_menu;
use crate::app_state::AppState;
use crate::call::week_grid::{WeekDay, is_effective_all_day, month_shown};
use crate::theme;

pub const MONTH_GRID_TAG: &str = "shell/islands/calendar/month";
const WEEKDAY_HEADER_HEIGHT: f32 = 32.;
const VISIBLE_EVENTS: usize = 3;
const DAY_NUMBER_SIZE: f32 = 24.;
const CHIP_HEIGHT: f32 = 20.;

fn day_events(day: &WeekDay) -> Vec<usize> {
    let mut timed: Vec<(i64, usize)> = day
        .blocks
        .iter()
        .map(|block| (block.start_minute, block.event_index))
        .collect();
    timed.sort();
    day.all_day
        .iter()
        .copied()
        .chain(timed.into_iter().map(|(_, index)| index))
        .collect()
}

fn more_label(hidden: usize) -> String {
    let mut args = std::collections::HashMap::new();
    args.insert("count".to_owned(), hidden.to_string());
    app_base::ui_locale::tr_args("calendar.view.more", &args)
}

fn event_chip(
    state: &Entity<AppState>,
    id: SharedString,
    event: &CalendarEvent,
    color: Hsla,
    offset: FixedOffset,
    send_response: bool,
) -> AnyElement {
    let open_state = state.clone();
    let open_event = event.clone();
    let menu_state = state.clone();
    let menu_event = event.clone();
    let all_day = is_effective_all_day(event, offset);
    let time = (!all_day).then(|| {
        event
            .start
            .with_timezone(&offset)
            .format(clock_format())
            .to_string()
    });
    h_flex()
        .id(id)
        .h(px(CHIP_HEIGHT))
        .flex_none()
        .w_full()
        .px(px(6.))
        .gap(px(6.))
        .items_center()
        .rounded(px(6.))
        .bg(color.opacity(if all_day { 0.28 } else { 0.14 }))
        .hover(move |chip| chip.bg(color.opacity(if all_day { 0.4 } else { 0.24 })))
        .text_size(theme::text_caption())
        .text_color(theme::text())
        .children(time.map(|time| div().flex_none().text_color(theme::text_soft()).child(time)))
        .child(div().flex_1().min_w_0().truncate().child({
            let mut sources = event.sources.clone();
            if sources.is_empty() {
                sources.push(event.source);
            }
            sources.sort_by_key(|source| source.label());
            sources.dedup();
            if sources.len() == 1 && sources[0] == chatsvc::CalendarSource::Outlook {
                event.subject.clone()
            } else {
                let names = sources
                    .iter()
                    .map(|source| source.label())
                    .collect::<Vec<_>>()
                    .join("+");
                format!("{} · {names}", event.subject)
            }
        }))
        // The chip opens its meeting; the rest of the cell opens the day.
        .on_click(move |_, window, cx| {
            cx.stop_propagation();
            open_calendar_event(open_state.clone(), open_event.clone(), window, cx);
        })
        .context_menu(move |menu, _, _| event_menu(menu, &menu_state, &menu_event, send_response))
        .into_any_element()
}

#[allow(clippy::too_many_arguments)]
fn day_cell(
    state: &Entity<AppState>,
    day: &WeekDay,
    events: &[CalendarEvent],
    colors: &[Hsla],
    shown_month: NaiveDate,
    today: NaiveDate,
    offset: FixedOffset,
    send_response: bool,
) -> Stateful<Div> {
    let date = day.date;
    let in_month = date.month() == shown_month.month();
    let is_today = date == today;
    let indexes = day_events(day);
    let hidden = indexes.len().saturating_sub(VISIBLE_EVENTS);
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
    v_flex()
        .id(SharedString::from(format!("calendar-month-{date}")))
        .flex_1()
        .min_w_0()
        .h_full()
        .p(px(4.))
        .gap(px(2.))
        .overflow_hidden()
        .cursor_pointer()
        .when(!in_month, |cell| cell.bg(theme::background().opacity(0.35)))
        .hover(|cell| cell.bg(theme::row_hover()))
        .child(
            h_flex().child(
                div()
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
        .children(
            indexes
                .iter()
                .take(VISIBLE_EVENTS)
                .filter_map(|index| Some((*index, events.get(*index)?, *colors.get(*index)?)))
                .map(|(index, event, color)| {
                    let id = SharedString::from(format!("calendar-month-{date}-event-{index}"));
                    event_chip(state, id, event, color, offset, send_response)
                }),
        )
        .when(hidden > 0, |cell| {
            cell.child(
                div()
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

fn horizontal_line() -> Div {
    div().w_full().h(px(1.)).flex_none().bg(theme::border())
}

fn vertical_line() -> Div {
    div().w(px(1.)).h_full().flex_none().bg(theme::border())
}

#[allow(clippy::too_many_arguments)]
pub fn month_grid(
    state: &Entity<AppState>,
    start: NaiveDate,
    days: &[WeekDay],
    events: &[CalendarEvent],
    colors: &[Hsla],
    today: NaiveDate,
    offset: FixedOffset,
    weekdays: [Weekday; 7],
    send_response: bool,
) -> Div {
    let shown_month = month_shown(start);
    let mut rows = v_flex().flex_1().min_h_0().w_full();
    for week in days.chunks(7) {
        let mut row = h_flex().flex_1().min_h_0().w_full();
        for (position, day) in week.iter().enumerate() {
            if position > 0 {
                row = row.child(vertical_line());
            }
            row = row.child(day_cell(
                state,
                day,
                events,
                colors,
                shown_month,
                today,
                offset,
                send_response,
            ));
        }
        rows = rows.child(horizontal_line()).child(row);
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
    use super::{WeekDay, day_events, more_label};
    use crate::call::week_grid::WeekBlock;
    use chrono::NaiveDate;

    #[test]
    fn a_day_lists_all_day_events_first_then_by_start() {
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
        assert_eq!(day_events(&day), [4, 1, 2]);
        let _guard = crate::i18n::locale_test_lock();
        app_base::ui_locale::apply_locale("en");
        assert_eq!(more_label(2), "+2 more");
        app_base::ui_locale::apply_locale("de");
        assert_eq!(more_label(2), "+2 weitere");
        app_base::ui_locale::apply_locale("en");
    }
}
