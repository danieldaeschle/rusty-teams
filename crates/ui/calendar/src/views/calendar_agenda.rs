//! The agenda: the events from a day on as one list, by day, as in Teams.

use app_ui_kit::spoken::{SpokenControl as _, joined, read_text};
use std::rc::Rc;

use app_base::format::{clock_label, weekday_date_label};
use chatsvc::CalendarEvent;
use chrono::{DateTime, Local, NaiveDate, Utc};
use gpui_kit::assets::IconName;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::menu::ContextMenuExt as _;
use gpui_kit::component::{Sizable as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::calendar_event_dialog::{event_tooltip, open_calendar_event};
use super::calendar_month::timed_events;
use super::calendar_view::{
    event_fill, event_menu, event_title, join_time_is_now, open_meeting_on, status_bar,
};
use super::new_meeting_dialog::open_new_meeting;
use super::spoken_event::{SpokenEvent, event_id, near_day, spoken_day};
use crate::CalendarState;
use crate::app_state::AppState;
use crate::call::history::duration_label;
use crate::call::week_grid::{WeekDay, event_look, is_effective_all_day};
use crate::i18n::{tr, tr_with};
use crate::theme;
use crate::views::widgets::icon;

pub const AGENDA_TAG: &str = "shell/islands/calendar/agenda";
const SIDE_PADDING: f32 = 16.;
const TIME_WIDTH: f32 = 84.;
const DAY_HEIGHT: f32 = 40.;
const NOW_DOT_SIZE: f32 = 8.;
/// Rows left below the window when the next days are asked for.
const ROWS_AHEAD: usize = 10;

#[derive(Debug, Clone, Copy, PartialEq)]
enum AgendaRow {
    Day(NaiveDate),
    Event {
        day: NaiveDate,
        index: usize,
    },
    /// Between the events that started today and those to come.
    Now,
    /// The first day has no events; other days without events are left out.
    Empty(NaiveDate),
}

fn agenda_rows(days: &[WeekDay], events: &[CalendarEvent], now: DateTime<Utc>) -> Vec<AgendaRow> {
    let today = now.with_timezone(&Local).date_naive();
    let mut rows = Vec::new();
    for (position, day) in days.iter().enumerate() {
        let timed = timed_events(day);
        if day.all_day.is_empty() && timed.is_empty() {
            if position == 0 {
                rows.extend([AgendaRow::Day(day.date), AgendaRow::Empty(day.date)]);
            }
            continue;
        }
        rows.push(AgendaRow::Day(day.date));
        let row = |index: usize| AgendaRow::Event {
            day: day.date,
            index,
        };
        rows.extend(day.all_day.iter().copied().map(row));
        let (started, coming): (Vec<usize>, Vec<usize>) = timed
            .into_iter()
            .partition(|index| events.get(*index).is_some_and(|event| event.start <= now));
        rows.extend(started.into_iter().map(row));
        if day.date == today {
            rows.push(AgendaRow::Now);
        }
        rows.extend(coming.into_iter().map(row));
    }
    rows
}

pub(super) struct AgendaDraw<'a> {
    pub calendar: &'a Entity<CalendarState>,
    pub state: &'a Entity<AppState>,
    pub days: &'a [WeekDay],
    pub events: Vec<CalendarEvent>,
    pub colors: Vec<Hsla>,
    pub now: DateTime<Utc>,
    pub send_response: bool,
}

pub(super) struct AgendaList {
    list: ListState,
    rows: Vec<AgendaRow>,
    events: Rc<Vec<CalendarEvent>>,
}

struct RowDraw {
    calendar: Entity<CalendarState>,
    state: Entity<AppState>,
    events: Rc<Vec<CalendarEvent>>,
    colors: Vec<Hsla>,
    now: DateTime<Utc>,
    send_response: bool,
}

impl AgendaList {
    pub(super) fn new(calendar: &Entity<CalendarState>) -> Self {
        let list = ListState::new(0, ListAlignment::Top, px(400.));
        let calendar = calendar.downgrade();
        list.set_scroll_handler(move |event, _, cx| {
            if event.visible_range.end + ROWS_AHEAD >= event.count {
                calendar
                    .update(cx, |calendar, cx| calendar.extend_agenda(cx))
                    .ok();
            }
        });
        AgendaList {
            list,
            rows: Vec::new(),
            events: Rc::default(),
        }
    }

    pub(super) fn scroll_to_top(&self) {
        self.list.scroll_to(ListOffset::default());
    }

    pub(super) fn render(&mut self, draw: AgendaDraw) -> Div {
        let rows = agenda_rows(draw.days, &draw.events, draw.now);
        if rows != self.rows || *self.events != draw.events {
            let top = self.list.logical_scroll_top();
            self.list.reset(rows.len());
            if rows.first() == self.rows.first() {
                self.list.scroll_to(top);
            }
            self.rows = rows;
            self.events = Rc::new(draw.events);
        }
        let row = RowDraw {
            calendar: draw.calendar.clone(),
            state: draw.state.clone(),
            events: self.events.clone(),
            colors: draw.colors,
            now: draw.now,
            send_response: draw.send_response,
        };
        let today = draw.now.with_timezone(&Local).date_naive();
        let top = self.list.logical_scroll_top().item_ix;
        let shown_day = self.rows[..self.rows.len().min(top + 1)]
            .iter()
            .rev()
            .find_map(|row| match row {
                AgendaRow::Day(date) => Some(*date),
                _ => None,
            });
        let rows = self.rows.clone();
        v_flex()
            .debug_selector(|| AGENDA_TAG.into())
            .relative()
            .flex_1()
            .min_h_0()
            .w_full()
            .child(
                list(self.list.clone(), move |index, _, cx| {
                    match rows.get(index) {
                        Some(AgendaRow::Day(date)) => day_header(*date, today)
                            .id(SharedString::from(format!("calendar-agenda-{date}")))
                            .heading_reading(spoken_day(*date, today))
                            .into_any_element(),
                        Some(AgendaRow::Event { day, index }) => row.event(*day, *index, cx),
                        Some(AgendaRow::Now) => now_line().into_any_element(),
                        Some(AgendaRow::Empty(date)) => row.empty(*date, today, cx),
                        None => Empty.into_any_element(),
                    }
                })
                .size_full(),
            )
            // The day of the first row stays in sight.
            .children(shown_day.map(|date| {
                day_header(date, today)
                    .absolute()
                    .top_0()
                    .left_0()
                    .right_0()
                    .block_mouse_except_scroll()
                    .bg(theme::surface())
            }))
    }
}

fn day_header(date: NaiveDate, today: NaiveDate) -> Div {
    let near = near_day(date, today);
    h_flex()
        .w_full()
        .h(px(DAY_HEIGHT))
        .px(px(SIDE_PADDING))
        .gap(px(8.))
        .items_center()
        .text_size(theme::text_label())
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(if date == today {
            theme::accent_text()
        } else {
            theme::text()
        })
        .child(weekday_date_label(date))
        .children(near.map(|near| {
            h_flex()
                .gap(px(8.))
                .child(div().text_color(theme::text_faint()).child("|"))
                .child(near)
        }))
}

fn now_line() -> Div {
    h_flex()
        .w_full()
        .px(px(SIDE_PADDING))
        .pb(px(6.))
        .items_center()
        .child(
            div()
                .flex_none()
                .size(px(NOW_DOT_SIZE))
                .rounded_full()
                .bg(theme::accent()),
        )
        .child(div().flex_1().h(px(1.)).bg(theme::accent()))
}

impl RowDraw {
    fn empty(&self, date: NaiveDate, today: NaiveDate, cx: &App) -> AnyElement {
        let creates = (self.state.read(cx).mode.capabilities()).changes_calendar();
        let text = if date == today {
            tr("calendar.view.agenda_empty_today")
        } else {
            tr_with(
                "calendar.view.agenda_empty_day",
                &[("date", &weekday_date_label(date))],
            )
        };
        let state = self.state.clone();
        h_flex()
            .w_full()
            .px(px(SIDE_PADDING))
            .pb(px(12.))
            .gap(px(8.))
            .items_center()
            .text_size(theme::text_small())
            .text_color(theme::text_muted())
            .child(read_text(
                SharedString::from(format!("calendar-agenda-empty-{date}")),
                text,
            ))
            .when(date >= today && creates, |row| {
                row.child(
                    Button::new("calendar-agenda-schedule")
                        .small()
                        .ghost()
                        .label(tr("calendar.view.schedule_meeting"))
                        .on_click(move |_, window, cx| {
                            if date > today {
                                open_meeting_on(state.clone(), date, window, cx)
                            } else {
                                open_new_meeting(state.clone(), window, cx)
                            }
                        }),
                )
            })
            .into_any_element()
    }

    fn event(&self, day: NaiveDate, index: usize, cx: &App) -> AnyElement {
        let (Some(event), Some(color)) = (self.events.get(index), self.colors.get(index)) else {
            return Empty.into_any_element();
        };
        let look = event_look(event);
        let all_day = is_effective_all_day(event, Local);
        let (time, length) = if all_day {
            (tr("calendar.peek.all_day"), None)
        } else {
            let length = duration_label((event.end - event.start).num_seconds());
            (
                clock_label(&event.start.with_timezone(&Local)),
                Some(length),
            )
        };
        let detail = [&event.location, &event.organizer_name]
            .into_iter()
            .flatten()
            .filter(|text| !text.is_empty())
            .cloned()
            .collect::<Vec<_>>()
            .join(" · ");
        let subject_tag = format!("calendar-event/{}", event.subject);
        let (open_state, open_event) = (self.calendar.clone(), Rc::new(event.clone()));
        let (menu_state, menu_event) = (self.calendar.clone(), event.clone());
        let send_response = self.send_response;
        div()
            .w_full()
            .px(px(SIDE_PADDING))
            .pb(px(6.))
            .child(
                h_flex()
                    .id(SharedString::from(format!(
                        "calendar-agenda-{day}-{}",
                        event_id(&self.events, index)
                    )))
                    .debug_selector(move || subject_tag)
                    .w_full()
                    .items_stretch()
                    .overflow_hidden()
                    .rounded(px(8.))
                    .bg(event_fill(look, *color))
                    .when(event.cancelled || event.end <= self.now, |card| {
                        card.opacity(0.6)
                    })
                    .cursor_pointer()
                    .hover(|card| card.opacity(0.9))
                    .relative()
                    .children(
                        status_bar(look, *color)
                            .map(|bar| bar.absolute().top_0().bottom_0().left_0()),
                    )
                    .child(
                        v_flex()
                            .flex_none()
                            .w(px(TIME_WIDTH))
                            .pl(px(16.))
                            .py(px(10.))
                            .text_size(theme::text_small())
                            .text_color(theme::text())
                            .child(time)
                            .children(length.map(|length| {
                                div()
                                    .text_size(theme::text_caption())
                                    .text_color(theme::text_muted())
                                    .child(length)
                            })),
                    )
                    .child(
                        v_flex()
                            .flex_1()
                            .min_w_0()
                            .py(px(10.))
                            .child(
                                h_flex()
                                    .gap(px(6.))
                                    .items_center()
                                    .text_size(theme::text_small())
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(theme::text())
                                    .child(div().min_w_0().truncate().child(event_title(event)))
                                    .when(event.series, |title| {
                                        title.child(icon(IconName::Repeat, 12., theme::text_soft()))
                                    }),
                            )
                            .when(!detail.is_empty(), |column| {
                                column.child(
                                    div()
                                        .truncate()
                                        .text_size(theme::text_caption())
                                        .text_color(theme::text_muted())
                                        .child(detail),
                                )
                            }),
                    )
                    .child(SpokenEvent {
                        id: "spoken".into(),
                        calendar: self.calendar.clone(),
                        event: open_event.clone(),
                        whose: None,
                    })
                    .child(self.actions(day, event, cx))
                    .tooltip(event_tooltip(event))
                    .on_click({
                        let event = open_event;
                        move |_, window, cx| {
                            open_calendar_event(
                                open_state.clone(),
                                CalendarEvent::clone(&event),
                                window,
                                cx,
                            );
                        }
                    })
                    .context_menu(move |menu, window, cx| {
                        event_menu(menu, &menu_state, &menu_event, send_response, window, cx)
                    }),
            )
            .into_any_element()
    }

    fn actions(&self, day: NaiveDate, event: &CalendarEvent, cx: &App) -> Div {
        let id = |name: &str| SharedString::from(format!("{name}-{}-{day}", event.object_id));
        let in_meeting = (event.thread_id.as_deref())
            .is_some_and(|thread_id| self.state.read(cx).is_in_meeting_of(thread_id));
        let live = join_time_is_now(event, self.now) || in_meeting;
        let joinable =
            event.online && !event.cancelled && event.join_url.is_some() && event.end > self.now;
        let chat = event.thread_id.clone().map(|thread_id| {
            let calendar = self.calendar.clone();
            Button::new(id("calendar-agenda-chat"))
                .small()
                .ghost()
                .icon(IconName::MessageSquare)
                .tooltip(tr("calendar.view.chat_with_participants"))
                .accessibility_label(joined([
                    tr("calendar.view.chat_with_participants"),
                    event.subject.clone(),
                ]))
                .on_click(move |_, _, cx| {
                    cx.stop_propagation();
                    calendar.update(cx, |calendar, cx| {
                        calendar.open_meeting_chat(Some(&thread_id), cx)
                    });
                })
        });
        let join = (joinable || in_meeting).then(|| {
            let (state, event) = (self.state.clone(), event.clone());
            Button::new(id("calendar-agenda-join"))
                .small()
                .map(|button| {
                    if live {
                        button.primary()
                    } else {
                        button.outline()
                    }
                })
                .label(tr("common.join"))
                .accessibility_label(joined([tr("common.join"), event.subject.clone()]))
                .on_click(move |_, _, cx| {
                    cx.stop_propagation();
                    state.update(cx, |state, cx| {
                        state.join_calendar_meeting(event.join_url.as_deref(), &event.subject, cx)
                    });
                })
        });
        h_flex()
            .flex_none()
            .px(px(12.))
            .gap(px(6.))
            .items_center()
            .children(chat)
            .children(join)
    }
}

#[cfg(test)]
mod tests {
    use chatsvc::CalendarEvent;
    use chrono::{DateTime, Duration, Local, NaiveDate, TimeZone as _, Utc};

    use super::{AgendaRow, agenda_rows};
    use crate::call::week_grid::week_days;

    fn at(day: u32, hour: u32) -> DateTime<Utc> {
        let local = Local.with_ymd_and_hms(2026, 11, day, hour, 0, 0).unwrap();
        local.with_timezone(&Utc)
    }

    fn event(start: DateTime<Utc>, all_day: bool) -> CalendarEvent {
        CalendarEvent {
            start,
            end: start + Duration::hours(if all_day { 24 } else { 1 }),
            all_day,
            ..Default::default()
        }
    }

    #[test]
    fn the_list_marks_now_and_leaves_out_later_days_without_events() {
        let date = |day| NaiveDate::from_ymd_opt(2026, 11, day).unwrap();
        let events = [
            event(at(9, 15), false),
            event(at(9, 8), false),
            event(at(11, 0), true),
        ];
        let dates: Vec<NaiveDate> = (9..13).map(date).collect();
        let rows = agenda_rows(&week_days(&events, &dates, Local), &events, at(9, 12));
        let row = |day, index| AgendaRow::Event {
            day: date(day),
            index,
        };
        assert_eq!(
            rows,
            [
                AgendaRow::Day(date(9)),
                row(9, 1),
                AgendaRow::Now,
                row(9, 0),
                AgendaRow::Day(date(11)),
                row(11, 2),
            ]
        );
        let rows = agenda_rows(&week_days(&events, &dates[1..], Local), &events, at(9, 12));
        assert_eq!(
            rows[..2],
            [AgendaRow::Day(date(10)), AgendaRow::Empty(date(10))]
        );
    }
}
