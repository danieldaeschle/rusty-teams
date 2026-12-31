//! Teams' Scheduler: everybody's day side by side, with the meeting as a block to drag. Beside the
//! form it shows the own day only, from top to bottom.

use std::cell::Cell;
use std::rc::Rc;

use chatsvc::BusyTime;
use chatsvc::ical::TimeZoneChoice;
use chrono::{DateTime, Duration, Local, NaiveDate, NaiveTime, Timelike as _, Utc};
use gpui_kit::assets::IconName;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::calendar::Date;
use gpui_kit::component::date_picker::DatePickerState;
use gpui_kit::component::time_field::TimeFieldState;
use gpui_kit::component::{Disableable as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::new_meeting_dialog::date_and_time;
use crate::app_state::AppState;
use crate::call::scheduler::{Lane, LaneKind, LaneOwner, everybody, suggestions};
use crate::call::week_grid::{wall_span, week_range};
use crate::call::{form_window, utc_of};
use crate::i18n::tr;
use crate::theme;

const NAMES_WIDTH: f32 = 200.;
const HOUR_WIDTH: f32 = 56.;
const HOURS_HEIGHT: f32 = 24.;
const GROUP_HEIGHT: f32 = 30.;
const LANE_HEIGHT: f32 = 34.;
const ENTRY_INSET: f32 = 4.;
const GRID_MAX_HEIGHT: f32 = 400.;
const HANDLE: f32 = 6.;
const DAY_MINUTES: i64 = 24 * 60;
const SNAP_MINUTES: i64 = 15;
/// Teams tells who is busy for less than 62 days at once.
const MOST_DAYS: i64 = 60;
/// Suggested times are within these hours.
const WORK_HOURS: (i64, i64) = (8, 18);
const FIRST_SHOWN_MINUTE: i64 = 7 * 60 + 30;
/// The day beside the form.
pub const DAY_VIEW_WIDTH: f32 = 250.;
const DAY_VIEW_HEIGHT: f32 = 460.;
const DAY_HOUR_HEIGHT: f32 = 44.;
const TWO_LINES_MINUTES: i64 = 60;
const DAY_LABEL_WIDTH: f32 = 52.;
const DAY_PEOPLE_HEIGHT: f32 = 108.;
/// Shorter entries have no room for text.
const DAY_TEXT_MINUTES: i64 = 20;
pub const DAY_VIEW_TAG: &str = "scheduler/day";
pub const DAY_BLOCK_TAG: &str = "scheduler/day/block";
pub const SCHEDULER_BLOCK_TAG: &str = "scheduler/block";
pub const SCHEDULER_NEXT_TAG: &str = "scheduler/next-suggestion";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Drag {
    /// `grab` is the grabbed place in the block, in minutes after its start. `overnight` is
    /// whether the block ran over midnight then: such a block may do so again on its way.
    Move {
        grab: i64,
        overnight: bool,
    },
    Start,
    End,
}

/// The meeting on the timeline, in minutes of the day it starts on. One that runs over midnight
/// ends after `DAY_MINUTES`, and only its first day is drawn.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Block {
    pub start: i64,
    pub end: i64,
}

fn snapped(minute: i64) -> i64 {
    (minute + SNAP_MINUTES / 2).div_euclid(SNAP_MINUTES) * SNAP_MINUTES
}

impl Block {
    /// Its length anywhere else: one that midnight cuts short has the shortest length again.
    fn length(self) -> i64 {
        (self.end - self.start).max(SNAP_MINUTES)
    }

    /// What a mouse at `minute` grabs. Beside the block, the block comes to the mouse.
    fn grabbed(self, minute: i64) -> Drag {
        let edge = (HANDLE / HOUR_WIDTH * 60.).ceil() as i64;
        let overnight = self.end > DAY_MINUTES;
        // The end of an overnight block is not drawn, so there is nothing to grab.
        if !overnight && (minute - self.end).abs() <= edge {
            Drag::End
        } else if (minute - self.start).abs() <= edge {
            Drag::Start
        } else if (self.start..self.end).contains(&minute) {
            Drag::Move {
                grab: minute - self.start,
                overnight,
            }
        } else {
            Drag::Move { grab: 0, overnight }
        }
    }

    fn dragged(self, drag: Drag, minute: i64) -> Block {
        match drag {
            Drag::Move { grab, overnight } => {
                let length = self.length();
                // A block of one day stays on it.
                let latest = match overnight {
                    true => DAY_MINUTES - SNAP_MINUTES,
                    false => DAY_MINUTES - length,
                };
                let start = snapped(minute - grab).clamp(0, latest);
                Block {
                    start,
                    end: start + length,
                }
            }
            Drag::Start => Block {
                start: snapped(minute).clamp(0, self.end.min(DAY_MINUTES) - SNAP_MINUTES),
                ..self
            },
            Drag::End => Block {
                end: snapped(minute)
                    .clamp((self.start + SNAP_MINUTES).min(DAY_MINUTES), DAY_MINUTES),
                ..self
            },
        }
    }
}

fn minute_of(time: NaiveTime) -> i64 {
    i64::from(time.num_seconds_from_midnight() / 60)
}

/// A day has no 24:00: that is 23:59, so that a block of one day stays on it (ADR 0023).
fn time_at(minute: i64) -> NaiveTime {
    let minute = minute.clamp(0, DAY_MINUTES - 1);
    NaiveTime::from_num_seconds_from_midnight_opt(minute as u32 * 60, 0).unwrap_or_default()
}

fn x_of(minute: i64) -> f32 {
    minute as f32 / 60. * HOUR_WIDTH
}

fn y_of(minute: i64) -> f32 {
    minute as f32 / 60. * DAY_HOUR_HEIGHT
}

/// From one moment to another.
type Moments = (DateTime<Utc>, DateTime<Utc>);

/// The block moved: the rooms have to be asked for its new time.
pub struct TimeChanged;

/// The fields of the form that say when the meeting is.
pub struct FormTimeFields {
    pub date: Entity<DatePickerState>,
    pub start: Entity<TimeFieldState>,
    pub end_date: Entity<DatePickerState>,
    pub end: Entity<TimeFieldState>,
}

pub struct Scheduler {
    state: Entity<AppState>,
    when: FormTimeFields,
    owners: Vec<LaneOwner>,
    /// The zone the times of the form are in, `None` for the one of the computer.
    zone: Option<TimeZoneChoice>,
    lanes: Vec<Lane>,
    loaded_for: Option<(Moments, Vec<LaneOwner>)>,
    /// Until when the `lanes` say who is busy.
    lanes_until: Option<DateTime<Utc>>,
    /// Only the own day, beside the form.
    as_day: bool,
    /// The meeting being edited. It must not make its own time look taken.
    edited: Option<Moments>,
    drag: Option<Drag>,
    timeline: Rc<Cell<Option<Bounds<Pixels>>>>,
    scroll: ScrollHandle,
    day_scroll: ScrollHandle,
    _subscriptions: Vec<Subscription>,
}

impl EventEmitter<TimeChanged> for Scheduler {}

impl Scheduler {
    pub fn new(
        state: Entity<AppState>,
        when: FormTimeFields,
        owners: Vec<LaneOwner>,
        zone: Option<TimeZoneChoice>,
        cx: &mut Context<Self>,
    ) -> Self {
        let mut subscriptions: Vec<Subscription> = [&when.date, &when.end_date]
            .into_iter()
            .map(|date| {
                cx.observe(date, |this: &mut Self, _, cx| {
                    this.load(cx);
                    cx.notify();
                })
            })
            .collect();
        subscriptions
            .extend([&when.start, &when.end].map(|time| cx.observe(time, |_, _, cx| cx.notify())));
        let scroll = ScrollHandle::new();
        scroll.set_offset(point(px(-x_of(FIRST_SHOWN_MINUTE)), px(0.)));
        let mut this = Scheduler {
            state,
            when,
            owners,
            zone,
            lanes: Vec::new(),
            loaded_for: None,
            lanes_until: None,
            as_day: true,
            edited: None,
            drag: None,
            timeline: Rc::default(),
            scroll,
            day_scroll: ScrollHandle::new(),
            _subscriptions: subscriptions,
        };
        let shown = (this.block(cx).start - 60).max(0);
        this.day_scroll.set_offset(point(px(0.), px(-y_of(shown))));
        this.load(cx);
        this
    }

    pub fn set_as_day(&mut self, as_day: bool, cx: &mut Context<Self>) {
        self.as_day = as_day;
        self.drag = None;
        cx.notify();
    }

    pub fn set_edited(&mut self, start: DateTime<Utc>, end: DateTime<Utc>) {
        self.edited = Some((start, end));
    }

    pub fn set_zone(&mut self, zone: Option<TimeZoneChoice>, cx: &mut Context<Self>) {
        self.zone = zone;
        self.load(cx);
        cx.notify();
    }

    pub fn set_owners(&mut self, owners: Vec<LaneOwner>, cx: &mut Context<Self>) {
        if self.owners != owners {
            self.owners = owners;
            self.load(cx);
            cx.notify();
        }
    }

    /// The date and when it starts and ends. It has 23 or 25 hours when a daylight saving switch
    /// falls on it, so a minute of the day is one of the wall clock, as in the calendar (ADR 0060).
    fn day(&self, cx: &App) -> Option<(NaiveDate, Moments)> {
        let date = self.when.date.read(cx).date().start()?;
        Some((date, self.days(date, 1)))
    }

    fn days(&self, date: NaiveDate, count: i64) -> Moments {
        match self.zone {
            Some(picked) => week_range(date, count, picked.zone),
            None => week_range(date, count, Local),
        }
    }

    /// How many midnights the meeting runs over.
    fn nights(&self, date: NaiveDate, cx: &App) -> i64 {
        let end_date = self.when.end_date.read(cx).date().start();
        end_date.map_or(0, |end_date| (end_date - date).num_days())
    }

    /// The moment the form saves for `minute`. `None` for one the clock skips.
    fn moment(&self, date: NaiveDate, minute: i64) -> Option<DateTime<Utc>> {
        match self.zone {
            Some(picked) => utc_of(&picked.zone, date, time_at(minute)),
            None => utc_of(&Local, date, time_at(minute)),
        }
    }

    /// The minutes of the day between two moments, `None` when it has none of them.
    fn minutes(&self, moments: Moments, date: NaiveDate, day: Moments) -> Option<(i64, i64)> {
        match self.zone {
            Some(picked) => wall_span(moments, date, day, picked.zone),
            None => wall_span(moments, date, day, Local),
        }
        .filter(|(start, end)| start < end)
    }

    /// When the meeting starts and ends, as the form saves it: the block can be drawn longer.
    fn meeting(&self, cx: &App) -> Option<Moments> {
        let date = self.when.date.read(cx).date().start()?;
        let end_date = date.checked_add_signed(Duration::days(self.nights(date, cx)))?;
        let start = date.and_time(self.when.start.read(cx).time());
        let end = end_date.and_time(self.when.end.read(cx).time());
        match self.zone {
            Some(picked) => form_window(start, end, &picked.zone),
            None => form_window(start, end, &Local),
        }
    }

    /// The meeting, when it is known who is busy until its end.
    fn checked_meeting(&self, cx: &App) -> Option<Moments> {
        let until = self.lanes_until?;
        self.meeting(cx).filter(|(_, end)| *end <= until)
    }

    fn load(&mut self, cx: &mut Context<Self>) {
        let Some(date) = self.when.date.read(cx).date().start() else {
            return;
        };
        let nights = self.nights(date, cx).clamp(0, MOST_DAYS - 1);
        let days = self.days(date, nights + 1);
        let wanted = (days, self.owners.clone());
        if self.loaded_for.as_ref() == Some(&wanted) {
            return;
        }
        // The first day is the one that is drawn, so its entries stay while the end moves.
        self.lanes.retain(|lane| {
            self.loaded_for
                .as_ref()
                .is_some_and(|(loaded, _)| loaded.0 == days.0)
                && self.owners.contains(&lane.owner)
        });
        self.loaded_for = Some(wanted.clone());
        let answer = self
            .state
            .read(cx)
            .day_lanes(self.owners.clone(), days.0, days.1);
        cx.spawn(async move |this, cx| {
            let Ok(mut lanes) = answer.await else {
                return;
            };
            this.update(cx, |this, cx| {
                if this.loaded_for.as_ref() == Some(&wanted) {
                    for lane in &mut lanes {
                        if let Some(busy) = &mut lane.busy {
                            busy.retain(|entry| this.edited != Some((entry.start, entry.end)));
                        }
                    }
                    this.lanes = lanes;
                    this.lanes_until = Some(days.1);
                    cx.notify();
                }
            })
            .ok();
        })
        .detach();
    }

    /// The times of the form, in minutes of the first day.
    fn typed(&self, cx: &App) -> Block {
        let date = self.when.date.read(cx).date().start();
        let nights = date.map_or(0, |date| self.nights(date, cx));
        Block {
            start: minute_of(self.when.start.read(cx).time()),
            end: nights * DAY_MINUTES + minute_of(self.when.end.read(cx).time()),
        }
    }

    fn block(&self, cx: &App) -> Block {
        let Block { start, mut end } = self.typed(cx);
        // 23:59 in the form stands for 24:00, see `time_at`.
        if end == DAY_MINUTES - 1 {
            end = DAY_MINUTES;
        }
        Block {
            start,
            end: end.max((start + SNAP_MINUTES).min(DAY_MINUTES)),
        }
    }

    /// How long the meeting is in the form: the block of a shorter one is drawn longer.
    fn length(&self, cx: &App) -> i64 {
        let typed = self.typed(cx);
        let block = self.block(cx);
        if typed.start < typed.end && block.end != DAY_MINUTES {
            typed.end - typed.start
        } else {
            block.length()
        }
    }

    /// Leaves the end alone where the form says it already: 24:00 is 23:59 or the midnight of the
    /// next day there.
    fn set_block(&mut self, block: Block, window: &mut Window, cx: &mut Context<Self>) {
        self.when.start.update(cx, |field, cx| {
            field.set_time(time_at(block.start), window, cx)
        });
        let typed_end = self.typed(cx).end;
        let said =
            typed_end == block.end || (block.end == DAY_MINUTES && typed_end == DAY_MINUTES - 1);
        if !said {
            self.set_end(block.end, window, cx);
        }
        cx.emit(TimeChanged);
        cx.notify();
    }

    fn set_end(&mut self, end: i64, window: &mut Window, cx: &mut Context<Self>) {
        let date = self.when.date.read(cx).date().start();
        let overnight = date.is_some_and(|date| self.nights(date, cx) > 0)
            || matches!(
                self.drag,
                Some(Drag::Move {
                    overnight: true,
                    ..
                })
            );
        // A block of one day stays on it, see `time_at`.
        let (nights, minute) = match end < DAY_MINUTES || (end == DAY_MINUTES && !overnight) {
            true => (0, end),
            false => (end.div_euclid(DAY_MINUTES), end.rem_euclid(DAY_MINUTES)),
        };
        let end_date = date.and_then(|date| date.checked_add_signed(Duration::days(nights)));
        if end_date != self.when.end_date.read(cx).date().start() {
            self.when.end_date.update(cx, |field, cx| {
                field.set_date(Date::Single(end_date), window, cx)
            });
        }
        self.when
            .end
            .update(cx, |field, cx| field.set_time(time_at(minute), window, cx));
    }

    fn minute_at(&self, position: Point<Pixels>) -> Option<i64> {
        let bounds = self.timeline.get()?;
        if self.as_day {
            let below = f32::from(position.y - bounds.top());
            return Some((below / DAY_HOUR_HEIGHT * 60.).round() as i64);
        }
        Some((f32::from(bounds.from_start(position.x)) / HOUR_WIDTH * 60.).round() as i64)
    }

    /// Starts of the suggested times, in minutes of the day.
    fn suggested(&self, cx: &App) -> Vec<i64> {
        let Some((date, day)) = self.day(cx) else {
            return Vec::new();
        };
        let at = |hour: i64| self.moment(date, hour * 60);
        let Some((from, until)) = at(WORK_HOURS.0).zip(at(WORK_HOURS.1)) else {
            return Vec::new();
        };
        let length = Duration::minutes(self.length(cx));
        suggestions(&self.lanes, from, until, length)
            .into_iter()
            .filter(|start| *start > Utc::now())
            .filter_map(|start| self.minutes((start, start + length), date, day))
            .map(|(start, _)| start)
            .collect()
    }

    fn take_suggestion(&mut self, start: i64, window: &mut Window, cx: &mut Context<Self>) {
        let length = self.length(cx);
        self.set_block(
            Block {
                start,
                end: start + length,
            },
            window,
            cx,
        );
        let shown = (start - 60).max(0);
        self.scroll.set_offset(point(px(-x_of(shown)), px(0.)));
    }

    /// The rows from top to bottom: a group's title, or a lane.
    fn rows(&self) -> Vec<Row<'_>> {
        let mut rows = vec![Row::Everybody];
        for (kind, title) in [
            (LaneKind::Required, "calls.meeting.required_people"),
            (LaneKind::Optional, "calls.meeting.optional_people"),
            (LaneKind::Room, "calls.meeting.rooms"),
        ] {
            let mut owners = self
                .owners
                .iter()
                .filter(|owner| owner.kind == kind)
                .peekable();
            if owners.peek().is_none() {
                continue;
            }
            rows.push(Row::Group(title));
            rows.extend(owners.map(|owner| {
                let lane = self.lanes.iter().find(|lane| lane.owner == *owner);
                Row::Lane(owner, lane)
            }));
        }
        rows
    }

    fn header(&self, cx: &mut Context<Self>) -> Div {
        let block = self.block(cx);
        let suggested = self.suggested(cx);
        let before = suggested.iter().rev().find(|start| **start < block.start);
        let after = suggested.iter().find(|start| **start > block.start);
        let arrow = |id: &'static str, icon, label: &str, target: Option<i64>| {
            Button::new(id)
                .ghost()
                .icon(icon)
                .tooltip(tr(label))
                .disabled(target.is_none())
                .on_click(cx.listener(move |this, _, window, cx| {
                    if let Some(target) = target {
                        this.take_suggestion(target, window, cx);
                    }
                }))
        };
        // A meeting that is longer than a working day has no suggestions, whoever is free.
        let fits_a_day = self.length(cx) <= (WORK_HOURS.1 - WORK_HOURS.0) * 60;
        let suggestions = h_flex()
            .gap(px(8.))
            .items_end()
            .child(arrow(
                "scheduler-previous",
                IconName::ChevronLeft,
                "calls.meeting.suggestion_previous",
                before.copied(),
            ))
            .child(
                div()
                    .h(px(32.))
                    .flex()
                    .items_center()
                    .text_size(theme::text_label())
                    .text_color(theme::text_soft())
                    .child(tr(if suggested.is_empty() {
                        "calls.meeting.suggestions_none"
                    } else {
                        "calls.meeting.suggestions"
                    })),
            )
            .child(
                div()
                    .debug_selector(|| SCHEDULER_NEXT_TAG.into())
                    .child(arrow(
                        "scheduler-next",
                        IconName::ChevronRight,
                        "calls.meeting.suggestion_next",
                        after.copied(),
                    )),
            );
        h_flex()
            .flex_wrap()
            .gap(px(8.))
            .items_end()
            .child(date_and_time(
                &tr("calls.meeting.start"),
                &self.when.date,
                Some(&self.when.start),
            ))
            .child(date_and_time(
                &tr("calls.meeting.end"),
                &self.when.end_date,
                Some(&self.when.end),
            ))
            .child(div().flex_1())
            .when(fits_a_day, |row| row.child(suggestions))
    }

    fn names(&self, rows: &[Row], window: Option<Moments>) -> Div {
        v_flex()
            .w(px(NAMES_WIDTH))
            .flex_none()
            .pt(px(HOURS_HEIGHT))
            .children(rows.iter().map(|row| {
                match row {
                    Row::Everybody => name_cell(LANE_HEIGHT)
                        .font_weight(FontWeight::SEMIBOLD)
                        .child(tr("calls.meeting.availability")),
                    Row::Group(title) => name_cell(GROUP_HEIGHT)
                        .text_size(theme::text_caption())
                        .text_color(theme::text_muted())
                        .child(tr(title)),
                    Row::Lane(owner, lane) => {
                        let free = lane
                            .zip(window)
                            .and_then(|(lane, (start, end))| lane.is_free(start, end));
                        availability_row(owner, free)
                    }
                }
            }))
    }

    /// Lets the mouse move and resize the block on `timeline`.
    fn draggable(&self, timeline: Stateful<Div>, cx: &mut Context<Self>) -> Stateful<Div> {
        timeline
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, event: &MouseDownEvent, window, cx| {
                    let Some(minute) = this.minute_at(event.position) else {
                        return;
                    };
                    let block = this.block(cx);
                    let drag = block.grabbed(minute);
                    this.drag = Some(drag);
                    this.set_block(block.dragged(drag, minute), window, cx);
                }),
            )
            .on_mouse_move(cx.listener(|this, event: &MouseMoveEvent, window, cx| {
                if event.pressed_button != Some(MouseButton::Left) {
                    this.drag = None;
                }
                let Some((drag, minute)) = this.drag.zip(this.minute_at(event.position)) else {
                    return;
                };
                let block = this.block(cx);
                let moved = block.dragged(drag, minute);
                if moved != block {
                    this.set_block(moved, window, cx);
                }
            }))
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|this, _, _, _| this.drag = None),
            )
    }

    /// The subject of an own entry, when the calendar of the app has it.
    fn subject_of(&self, entry: &BusyTime, cx: &App) -> Option<String> {
        let state = self.state.read(cx);
        let mut events = state
            .calendar_events
            .iter()
            .chain(&state.grid_events.events);
        events
            .find(|event| !event.cancelled && (event.start, event.end) == (entry.start, entry.end))
            .map(|event| event.subject.clone())
    }

    fn day_view(&self, cx: &mut Context<Self>) -> Div {
        let Some((date, day)) = self.day(cx) else {
            return div();
        };
        let block = self.block(cx);
        let meeting = self.checked_meeting(cx);
        let is_free = |lane: &Lane| meeting.and_then(|(start, end)| lane.is_free(start, end));
        // The user is the first owner.
        let own = self.owners.first();
        let mine = self.lanes.iter().find(|lane| Some(&lane.owner) == own);
        let taken = mine.and_then(is_free) == Some(false);
        let entries: Vec<Div> = mine
            .and_then(|lane| lane.busy.as_ref())
            .into_iter()
            .flatten()
            .filter_map(|entry| {
                let (start, end) = self.minutes((entry.start, entry.end), date, day)?;
                let text = (end - start >= DAY_TEXT_MINUTES)
                    .then(|| self.subject_of(entry, cx))
                    .flatten();
                Some(
                    day_entry(start, end)
                        .bg(entry_color(entry))
                        .children(text.map(|text| div().truncate().child(text))),
                )
            })
            .collect();
        let label = |minute| crate::format::clock_label(&time_at(minute));
        // The midnight of the next day, when the form says it, is not the 23:59 of this one.
        let ends_later = block.end > DAY_MINUTES || self.typed(cx).end == DAY_MINUTES;
        let end_label = match ends_later {
            true => {
                let end_date = date + Duration::days(block.end.div_euclid(DAY_MINUTES));
                let day = crate::format::weekday_date_label(end_date);
                format!("{day} {}", label(block.end.rem_euclid(DAY_MINUTES)))
            }
            false => label(block.end),
        };
        let shown_end = block.end.min(DAY_MINUTES);
        let color = if taken {
            theme::red_soft()
        } else {
            theme::accent()
        };
        let measured = self.timeline.clone();
        let hours = div()
            .id("scheduler-day-timeline")
            .relative()
            .w_full()
            .h(px(24. * DAY_HOUR_HEIGHT))
            .cursor_pointer()
            .child(
                canvas(
                    move |bounds, _, _| measured.set(Some(bounds)),
                    |_, _, _, _| {},
                )
                .absolute()
                .size_full(),
            )
            .children((0..24).map(|hour| {
                div()
                    .absolute()
                    .top(px(hour as f32 * DAY_HOUR_HEIGHT))
                    .left_0()
                    .w_full()
                    .border_t_1()
                    .border_color(theme::border())
                    .text_size(theme::text_caption())
                    .text_color(theme::text_muted())
                    .child(label(hour * 60))
            }))
            .children(entries)
            .child(
                day_entry(block.start, shown_end)
                    .debug_selector(|| DAY_BLOCK_TAG.into())
                    .border_l_2()
                    .border_color(color)
                    .bg(color.opacity(0.3))
                    // A short block has room for one line; its times stand in the form above.
                    .when(
                        !taken || shown_end - block.start >= TWO_LINES_MINUTES,
                        |shown| {
                            shown.child(
                                div()
                                    .truncate()
                                    .child(format!("{} - {end_label}", label(block.start))),
                            )
                        },
                    )
                    .when(taken, |shown| {
                        shown.child(div().truncate().child(tr("calls.meeting.you_unavailable")))
                    }),
            );
        let hours = self.draggable(hours, cx);
        let people = self.owners.iter().skip(1).map(|owner| {
            let lane = self.lanes.iter().find(|lane| lane.owner == *owner);
            availability_row(owner, lane.and_then(is_free))
        });
        v_flex()
            .debug_selector(|| DAY_VIEW_TAG.into())
            .w(px(DAY_VIEW_WIDTH))
            .flex_none()
            .gap(px(8.))
            .child(
                div()
                    .text_size(theme::text_label())
                    .font_weight(FontWeight::SEMIBOLD)
                    .child(crate::format::weekday_date_year_label(date)),
            )
            .child(
                div()
                    .id("scheduler-day-scroll")
                    .w_full()
                    .h(px(DAY_VIEW_HEIGHT))
                    .overflow_y_scroll()
                    .track_scroll(&self.day_scroll)
                    .child(hours),
            )
            .child(
                v_flex()
                    .id("scheduler-day-people")
                    .w_full()
                    .max_h(px(DAY_PEOPLE_HEIGHT))
                    .overflow_y_scroll()
                    .children(people),
            )
    }

    fn timeline(
        &self,
        rows: &[Row],
        (date, day): (NaiveDate, Moments),
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let height = HOURS_HEIGHT + rows.iter().map(Row::height).sum::<f32>();
        let block = self.block(cx);
        let mut top = HOURS_HEIGHT;
        let mut entries: Vec<Div> = Vec::new();
        for row in rows {
            let (busy, unknown) = match row {
                Row::Everybody => (everybody(&self.lanes), false),
                Row::Group(_) => (Vec::new(), false),
                Row::Lane(_, lane) => (
                    lane.and_then(|lane| lane.busy.clone()).unwrap_or_default(),
                    lane.is_some_and(|lane| lane.busy.is_none()),
                ),
            };
            if !matches!(row, Row::Group(_)) {
                entries.push(lane_ground(top));
            }
            if unknown {
                entries.push(entry_block(top, 0, DAY_MINUTES, theme::border_strong()));
            }
            entries.extend(busy.iter().filter_map(|entry| {
                let (start, end) = self.minutes((entry.start, entry.end), date, day)?;
                Some(entry_block(top, start, end, entry_color(entry)))
            }));
            top += row.height();
        }
        let measured = self.timeline.clone();
        let grid = div()
            .id("scheduler-timeline")
            .relative()
            .flex_none()
            .w(px(24. * HOUR_WIDTH))
            .h(px(height))
            .cursor_pointer()
            .child(
                canvas(
                    move |bounds, _, _| measured.set(Some(bounds)),
                    |_, _, _, _| {},
                )
                .absolute()
                .size_full(),
            )
            .children((0..24).map(|hour| {
                div()
                    .absolute()
                    .left(px(hour as f32 * HOUR_WIDTH))
                    .top_0()
                    .h_full()
                    .border_l_1()
                    .border_color(theme::border())
                    .pl(px(4.))
                    .text_size(theme::text_caption())
                    .text_color(theme::text_muted())
                    .child(crate::format::clock_label(&time_at(hour * 60)))
            }))
            .children(entries)
            .child(
                div()
                    .debug_selector(|| SCHEDULER_BLOCK_TAG.into())
                    .absolute()
                    .left(px(x_of(block.start)))
                    .w(px(x_of(block.end.min(DAY_MINUTES) - block.start)))
                    .top(px(HOURS_HEIGHT))
                    .bottom_0()
                    .rounded(px(6.))
                    .border_x_2()
                    .border_color(theme::accent())
                    .bg(theme::accent().opacity(0.18)),
            );
        let grid = self.draggable(grid, cx);
        div()
            .id("scheduler-scroll")
            .flex_1()
            .min_w_0()
            .overflow_x_scroll()
            .track_scroll(&self.scroll)
            .child(grid)
    }
}

enum Row<'a> {
    Everybody,
    Group(&'static str),
    Lane(&'a LaneOwner, Option<&'a Lane>),
}

impl Row<'_> {
    fn height(&self) -> f32 {
        match self {
            Row::Group(_) => GROUP_HEIGHT,
            _ => LANE_HEIGHT,
        }
    }
}

fn name_cell(height: f32) -> Div {
    h_flex()
        .h(px(height))
        .flex_none()
        .items_center()
        .pr(px(12.))
        .text_size(theme::text_label())
}

/// Somebody's name and whether they are free at the time of the meeting, if that is known.
fn availability_row(owner: &LaneOwner, free: Option<bool>) -> Div {
    name_cell(LANE_HEIGHT)
        .justify_between()
        .gap(px(8.))
        .child(div().min_w_0().truncate().child(owner.invitee.name.clone()))
        .children(free.map(|free| {
            let (color, text) = if free {
                (theme::green(), "calls.meeting.room_available")
            } else {
                (theme::red_soft(), "calls.meeting.room_unavailable")
            };
            div()
                .flex_none()
                .text_size(theme::text_caption())
                .text_color(color)
                .child(tr(text))
        }))
}

/// An entry of the day view.
fn day_entry(start: i64, end: i64) -> Div {
    v_flex()
        .absolute()
        .top(px(y_of(start)))
        .h(px(y_of(end - start)))
        .left(px(DAY_LABEL_WIDTH))
        .right_0()
        .px(px(6.))
        .overflow_hidden()
        .rounded(px(4.))
        .text_size(theme::text_caption())
}

fn lane_ground(top: f32) -> Div {
    entry_block(top, 0, DAY_MINUTES, theme::surface_raised())
}

fn entry_block(top: f32, start: i64, end: i64, color: Hsla) -> Div {
    div()
        .absolute()
        .left(px(x_of(start)))
        .w(px(x_of(end - start)))
        .top(px(top + ENTRY_INSET))
        .h(px(LANE_HEIGHT - 2. * ENTRY_INSET))
        .rounded(px(4.))
        .bg(color)
}

/// The kinds of the legend, with the text of the Show as menu.
fn legend() -> [(Hsla, &'static str); 5] {
    [
        (theme::accent().opacity(0.75), "calls.meeting.show_as_busy"),
        (
            theme::accent().opacity(0.35),
            "calls.meeting.show_as_tentative",
        ),
        (
            theme::red_soft().opacity(0.6),
            "calls.meeting.show_as_out_of_office",
        ),
        (
            theme::green().opacity(0.35),
            "calls.meeting.show_as_working_elsewhere",
        ),
        (theme::border_strong(), "calls.meeting.show_as_unknown"),
    ]
}

fn entry_color(entry: &BusyTime) -> Hsla {
    let [busy, tentative, away, elsewhere, _] = legend().map(|(color, _)| color);
    match entry.status.to_ascii_lowercase().as_str() {
        "tentative" => tentative,
        "oof" => away,
        "workingelsewhere" => elsewhere,
        _ => busy,
    }
}

impl Render for Scheduler {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if self.as_day {
            return self.day_view(cx);
        }
        let header = self.header(cx);
        let rows = self.rows();
        let names = self.names(&rows, self.checked_meeting(cx));
        let timeline = self.day(cx).map(|day| self.timeline(&rows, day, cx));
        v_flex()
            .gap(px(16.))
            .child(header)
            .child(
                div()
                    .id("scheduler-grid")
                    .max_h(px(GRID_MAX_HEIGHT))
                    .overflow_y_scroll()
                    .child(h_flex().items_start().child(names).children(timeline)),
            )
            .child(
                h_flex()
                    .flex_wrap()
                    .gap(px(16.))
                    .text_size(theme::text_caption())
                    .text_color(theme::text_muted())
                    .children(legend().into_iter().map(|(color, label)| {
                        h_flex()
                            .gap(px(6.))
                            .items_center()
                            .child(div().size(px(10.)).rounded(px(3.)).bg(color))
                            .child(tr(label))
                    })),
            )
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use chatsvc::BusyTime;
    use chatsvc::ical::{TimeZoneChoice, time_zone_choices};
    use chrono::{Duration, NaiveDate, NaiveTime};
    use gpui_kit::component::date_picker::DatePickerState;
    use gpui_kit::component::time_field::TimeFieldState;
    use gpui_kit::{AppContext as _, Entity, TestAppContext, VisualTestContext, WindowOptions};
    use store::Store;

    use super::{
        Block, DAY_BLOCK_TAG, DAY_MINUTES, Drag, FormTimeFields, Lane, LaneKind, LaneOwner,
        Scheduler,
    };
    use crate::app_state::{AppState, Mode};
    use crate::call::schedule::Invitee;
    use crate::call::utc_of;

    fn moved_by(grab: i64) -> Drag {
        Drag::Move {
            grab,
            overnight: false,
        }
    }

    const NOON: Block = Block {
        start: 720,
        end: 750,
    };

    #[test]
    fn the_block_is_moved_or_resized_by_the_place_it_is_grabbed_at() {
        assert_eq!(NOON.grabbed(720), Drag::Start);
        assert_eq!(NOON.grabbed(750), Drag::End);
        assert_eq!(NOON.grabbed(735), moved_by(15));
        assert_eq!(NOON.grabbed(600), moved_by(0));
        let moved = NOON.dragged(moved_by(15), 801);
        assert_eq!((moved.start, moved.end), (780, 810));
        let longer = NOON.dragged(Drag::End, 803);
        assert_eq!((longer.start, longer.end), (720, 810));
    }

    #[test]
    fn the_block_stays_on_its_day_and_keeps_a_length() {
        let late = NOON.dragged(moved_by(0), 5000);
        assert_eq!((late.start, late.end), (DAY_MINUTES - 30, DAY_MINUTES));
        let early = NOON.dragged(moved_by(0), -90);
        assert_eq!((early.start, early.end), (0, 30));
        let cut_short = Block {
            start: DAY_MINUTES - 10,
            end: DAY_MINUTES,
        };
        let moved = cut_short.dragged(moved_by(0), 540);
        assert_eq!((moved.start, moved.end), (540, 555));
        assert_eq!(NOON.dragged(Drag::Start, 900).start, 735);
        assert_eq!(NOON.dragged(Drag::End, 100).end, 735);
    }

    #[test]
    fn a_block_over_midnight_starts_on_its_day() {
        let night = Block {
            start: 1320,
            end: DAY_MINUTES + 120,
        };
        let drag = night.grabbed(1330);
        let grabbed = Drag::Move {
            grab: 10,
            overnight: true,
        };
        assert_eq!(drag, grabbed);
        let late = night.dragged(drag, 5000);
        assert_eq!((late.start, late.end), (1425, 1425 + 240));
        let early = night.dragged(drag, 610);
        assert_eq!(early.dragged(drag, 1330), night, "and back");
        let shortly_after = Block {
            end: DAY_MINUTES + 5,
            ..night
        };
        assert_ne!(shortly_after.grabbed(DAY_MINUTES - 1), Drag::End);
        assert_eq!((early.start, early.end), (600, 840));
        assert_eq!(night.dragged(Drag::Start, 5000).start, 1425);
    }

    fn zone(name: &str) -> TimeZoneChoice {
        time_zone_choices()
            .into_iter()
            .find(|choice| choice.zone.name() == name)
            .expect("zone")
    }

    fn time(hour: u32) -> NaiveTime {
        NaiveTime::from_hms_opt(hour, 0, 0).unwrap()
    }

    /// The day beside a form that says 10:00 to 11:00.
    fn open(
        zone: TimeZoneChoice,
        date: NaiveDate,
        cx: &mut TestAppContext,
    ) -> (VisualTestContext, Entity<Scheduler>) {
        cx.update(gpui_kit::init);
        let store = Arc::new(Store::open_in_memory().unwrap());
        let mode = Mode {
            demo: true,
            ..Default::default()
        };
        let (handle, scheduler) = cx.update(|cx| {
            let app = cx.new(|_| AppState::new(store, mode));
            gpui_kit::open_window(WindowOptions::default(), cx, |window, cx| {
                let [date, end_date] = [date; 2].map(|date| {
                    cx.new(|cx| {
                        let mut picker = DatePickerState::new(window, cx);
                        picker.set_date(date, window, cx);
                        picker
                    })
                });
                let [start, end] = [10, 11].map(|hour| {
                    cx.new(|cx| {
                        let mut field = TimeFieldState::new(window, cx);
                        field.set_time(time(hour), window, cx);
                        field
                    })
                });
                let when = FormTimeFields {
                    date,
                    start,
                    end_date,
                    end,
                };
                cx.new(|cx| Scheduler::new(app, when, Vec::new(), Some(zone), cx))
            })
            .unwrap()
        });
        cx.run_until_parked();
        (VisualTestContext::from_window(handle, cx), scheduler)
    }

    #[gpui_kit::test]
    fn a_taken_time_is_taken_on_the_day_of_a_daylight_saving_switch(cx: &mut TestAppContext) {
        // The suggestions leave out the past, so the dates are far ahead.
        for (name, month, day, hours) in [
            ("Europe/Berlin", 3, 28, 24),
            ("Europe/Berlin", 3, 29, 23),
            ("Europe/Berlin", 10, 25, 25),
            // The switch skips midnight.
            ("America/Santiago", 9, 6, 23),
        ] {
            let zone = zone(name);
            let date = NaiveDate::from_ymd_opt(2037, month, day).unwrap();
            let at = |hour| utc_of(&zone.zone, date, time(hour)).unwrap();
            let (mut visual, scheduler) = open(zone, date, cx);
            assert!(visual.debug_bounds(DAY_BLOCK_TAG).is_some(), "{name}");
            scheduler.update(&mut visual, |scheduler, cx| {
                let lane = Lane {
                    owner: LaneOwner {
                        kind: LaneKind::Required,
                        invitee: Invitee {
                            user_id: "ana".into(),
                            name: "Ana".into(),
                            mail: None,
                        },
                    },
                    busy: Some(vec![BusyTime {
                        start: at(10),
                        end: at(11),
                        status: "busy".into(),
                    }]),
                };
                let (_, day) = scheduler.day(cx).unwrap();
                assert_eq!(day.1 - day.0, Duration::hours(hours), "{name} {date}");
                let drawn = scheduler.minutes((at(10), at(11)), date, day);
                assert_eq!(drawn, Some((600, 660)), "{name} {date}");
                let (start, end) = scheduler.meeting(cx).unwrap();
                assert_eq!(lane.is_free(start, end), Some(false), "{name} {date}");
                scheduler.lanes = vec![lane];
                let free: Vec<i64> = (480..=1020)
                    .step_by(30)
                    .filter(|start| !(570..=630).contains(start))
                    .collect();
                assert_eq!(scheduler.suggested(cx), free, "{name} {date}");
            });
        }
    }

    #[gpui_kit::test]
    fn everybody_is_asked_for_until_the_last_day(cx: &mut TestAppContext) {
        let date = NaiveDate::from_ymd_opt(2037, 3, 9).unwrap();
        let (mut visual, scheduler) = open(zone("Europe/Berlin"), date, cx);
        let loaded_days = |days: i64, visual: &mut VisualTestContext| {
            let end_date = scheduler.read_with(visual, |this, _| this.when.end_date.clone());
            visual.update(|window, cx| {
                end_date.update(cx, |field, cx| {
                    field.set_date(date + Duration::days(days), window, cx)
                })
            });
            visual.run_until_parked();
            scheduler.read_with(visual, |scheduler, cx| {
                let ((start, end), _) = scheduler.loaded_for.clone().unwrap();
                (
                    (end - start).num_hours(),
                    scheduler.checked_meeting(cx).is_some(),
                )
            })
        };
        assert_eq!(loaded_days(2, &mut visual), (3 * 24, true));
        assert_eq!(loaded_days(0, &mut visual), (24, true));
        assert_eq!(loaded_days(-1, &mut visual), (24, false));
        // Too long to ask for, so nobody is shown as free.
        assert!(!loaded_days(90, &mut visual).1);
    }

    #[gpui_kit::test]
    fn a_suggestion_keeps_the_length_of_a_short_meeting(cx: &mut TestAppContext) {
        let date = NaiveDate::from_ymd_opt(2037, 3, 9).unwrap();
        let (mut visual, scheduler) = open(zone("Europe/Berlin"), date, cx);
        let at = |hour, minute| NaiveTime::from_hms_opt(hour, minute, 0).unwrap();
        visual.update(|window, cx| {
            scheduler.update(cx, |scheduler, cx| {
                let when = &scheduler.when;
                (when.start).update(cx, |field, cx| field.set_time(at(9, 25), window, cx));
                (when.end).update(cx, |field, cx| field.set_time(at(9, 35), window, cx));
                // The block is drawn until 9:40, where the suggested time ends.
                scheduler.take_suggestion(9 * 60 + 30, window, cx);
                let time = |field: &Entity<TimeFieldState>| field.read(cx).time();
                let when = &scheduler.when;
                assert_eq!((time(&when.start), time(&when.end)), (at(9, 30), at(9, 40)));
            })
        });
    }

    #[gpui_kit::test]
    fn a_zone_whose_day_ends_later_is_loaded_again(cx: &mut TestAppContext) {
        // Both start this date at the same moment, but only Berlin loses an hour of it.
        let date = NaiveDate::from_ymd_opt(2037, 3, 29).unwrap();
        let (mut visual, scheduler) = open(zone("Europe/Berlin"), date, cx);
        scheduler.update(&mut visual, |scheduler, cx| {
            let hours = |scheduler: &Scheduler| {
                let ((start, end), _) = scheduler.loaded_for.clone().unwrap();
                (end - start).num_hours()
            };
            assert_eq!(hours(scheduler), 23);
            scheduler.set_zone(Some(zone("Africa/Lagos")), cx);
            assert_eq!(hours(scheduler), 24);
        });
    }

    #[gpui_kit::test]
    fn a_short_meeting_is_checked_for_its_own_times(cx: &mut TestAppContext) {
        // The block is drawn 15 minutes long, to 02:05, which the clock skips on this date.
        let date = NaiveDate::from_ymd_opt(2037, 3, 29).unwrap();
        let berlin = zone("Europe/Berlin");
        let (mut visual, scheduler) = open(berlin, date, cx);
        let times = [50, 55].map(|minute| NaiveTime::from_hms_opt(1, minute, 0).unwrap());
        visual.update(|window, cx| {
            let (start, end) = {
                let scheduler = scheduler.read(cx);
                (scheduler.when.start.clone(), scheduler.when.end.clone())
            };
            start.update(cx, |field, cx| field.set_time(times[0], window, cx));
            end.update(cx, |field, cx| field.set_time(times[1], window, cx));
        });
        let saved = times.map(|time| utc_of(&berlin.zone, date, time).unwrap());
        let meeting = scheduler.read_with(&visual, |scheduler, cx| scheduler.meeting(cx));
        assert_eq!(meeting, Some((saved[0], saved[1])));

        visual.update(|window, cx| {
            scheduler.update(cx, |scheduler, cx| {
                scheduler.take_suggestion(600, window, cx);
                assert_eq!(scheduler.when.start.read(cx).time(), time(10));
                assert_eq!(
                    scheduler.when.end.read(cx).time(),
                    NaiveTime::from_hms_opt(10, 5, 0).unwrap()
                );
            })
        });
    }
}
