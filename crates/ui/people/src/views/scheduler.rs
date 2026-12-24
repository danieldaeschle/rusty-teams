//! Teams' Scheduler: everybody's day side by side, with the meeting as a block to drag. Beside the
//! form it shows the own day only, from top to bottom.

use std::cell::Cell;
use std::rc::Rc;

use chatsvc::BusyTime;
use chatsvc::ical::TimeZoneChoice;
use chrono::{DateTime, Duration, Local, NaiveDate, NaiveTime, Timelike as _, Utc};
use gpui_kit::assets::IconName;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::date_picker::{DatePicker, DatePickerState};
use gpui_kit::component::time_field::{TimeField, TimeFieldState};
use gpui_kit::component::{Disableable as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::new_meeting_dialog::{DATE_FIELD_WIDTH, TIME_FIELD_WIDTH, labeled};
use crate::app_state::AppState;
use crate::call::scheduler::{Lane, LaneKind, LaneOwner, everybody, suggestions};
use crate::call::utc_of;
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
/// Suggested times are within these hours.
const WORK_HOURS: (u32, u32) = (8, 18);
const FIRST_SHOWN_MINUTE: i64 = 7 * 60 + 30;
/// The day beside the form.
pub const DAY_VIEW_WIDTH: f32 = 250.;
const DAY_VIEW_HEIGHT: f32 = 460.;
const DAY_HOUR_HEIGHT: f32 = 44.;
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
    /// The grabbed place in the block, in minutes after its start.
    Move(i64),
    Start,
    End,
}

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
        if (minute - self.end).abs() <= edge {
            Drag::End
        } else if (minute - self.start).abs() <= edge {
            Drag::Start
        } else if (self.start..self.end).contains(&minute) {
            Drag::Move(minute - self.start)
        } else {
            Drag::Move(0)
        }
    }

    fn dragged(self, drag: Drag, minute: i64) -> Block {
        match drag {
            Drag::Move(grab) => {
                let length = self.length();
                let start = snapped(minute - grab).clamp(0, DAY_MINUTES - length);
                Block {
                    start,
                    end: start + length,
                }
            }
            Drag::Start => Block {
                start: snapped(minute).clamp(0, self.end - SNAP_MINUTES),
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

/// The form's times are on one day, and a day has no 24:00: that is 23:59 (ADR 0023).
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

/// The block moved: the rooms have to be asked for its new time.
pub struct TimeChanged;

pub struct Scheduler {
    state: Entity<AppState>,
    date: Entity<DatePickerState>,
    start: Entity<TimeFieldState>,
    end: Entity<TimeFieldState>,
    owners: Vec<LaneOwner>,
    /// The zone the times of the form are in, `None` for the one of the computer.
    zone: Option<TimeZoneChoice>,
    lanes: Vec<Lane>,
    loaded_for: Option<(DateTime<Utc>, Vec<LaneOwner>)>,
    /// Only the own day, beside the form.
    as_day: bool,
    /// The meeting being edited. It must not make its own time look taken.
    edited: Option<(DateTime<Utc>, DateTime<Utc>)>,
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
        date: Entity<DatePickerState>,
        start: Entity<TimeFieldState>,
        end: Entity<TimeFieldState>,
        owners: Vec<LaneOwner>,
        zone: Option<TimeZoneChoice>,
        cx: &mut Context<Self>,
    ) -> Self {
        let subscriptions = vec![
            cx.observe(&date, |this: &mut Self, _, cx| {
                this.load(cx);
                cx.notify();
            }),
            cx.observe(&start, |_, _, cx| cx.notify()),
            cx.observe(&end, |_, _, cx| cx.notify()),
        ];
        let scroll = ScrollHandle::new();
        scroll.set_offset(point(px(-x_of(FIRST_SHOWN_MINUTE)), px(0.)));
        let mut this = Scheduler {
            state,
            date,
            start,
            end,
            owners,
            zone,
            lanes: Vec::new(),
            loaded_for: None,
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

    fn day(&self, cx: &App) -> Option<(NaiveDate, DateTime<Utc>)> {
        let date = self.date.read(cx).date().start()?;
        let midnight = match self.zone {
            Some(picked) => utc_of(&picked.zone, date, NaiveTime::MIN),
            None => utc_of(&Local, date, NaiveTime::MIN),
        };
        Some((date, midnight?))
    }

    fn load(&mut self, cx: &mut Context<Self>) {
        let Some((_, midnight)) = self.day(cx) else {
            return;
        };
        let wanted = (midnight, self.owners.clone());
        if self.loaded_for.as_ref() == Some(&wanted) {
            return;
        }
        self.lanes.retain(|lane| {
            self.loaded_for
                .as_ref()
                .is_some_and(|(day, _)| *day == midnight)
                && self.owners.contains(&lane.owner)
        });
        self.loaded_for = Some(wanted.clone());
        let answer = self.state.read(cx).day_lanes(
            self.owners.clone(),
            midnight,
            midnight + Duration::minutes(DAY_MINUTES),
        );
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
                    cx.notify();
                }
            })
            .ok();
        })
        .detach();
    }

    fn block(&self, cx: &App) -> Block {
        let start = minute_of(self.start.read(cx).time());
        let mut end = minute_of(self.end.read(cx).time());
        // 23:59 in the form stands for 24:00, see `time_at`.
        if end == DAY_MINUTES - 1 {
            end = DAY_MINUTES;
        }
        Block {
            start,
            end: end.max((start + SNAP_MINUTES).min(DAY_MINUTES)),
        }
    }

    fn set_block(&mut self, block: Block, window: &mut Window, cx: &mut Context<Self>) {
        self.start.update(cx, |field, cx| {
            field.set_time(time_at(block.start), window, cx)
        });
        self.end.update(cx, |field, cx| {
            field.set_time(time_at(block.end), window, cx)
        });
        cx.emit(TimeChanged);
        cx.notify();
    }

    fn minute_at(&self, position: Point<Pixels>) -> Option<i64> {
        let bounds = self.timeline.get()?;
        if self.as_day {
            let below = f32::from(position.y - bounds.top());
            return Some((below / DAY_HOUR_HEIGHT * 60.).round() as i64);
        }
        Some((f32::from(position.x - bounds.left()) / HOUR_WIDTH * 60.).round() as i64)
    }

    /// Starts of the suggested times, in minutes of the day.
    fn suggested(&self, cx: &App) -> Vec<i64> {
        let Some((_, midnight)) = self.day(cx) else {
            return Vec::new();
        };
        let at = |hour: u32| midnight + Duration::hours(i64::from(hour));
        let block = self.block(cx);
        suggestions(
            &self.lanes,
            at(WORK_HOURS.0),
            at(WORK_HOURS.1),
            Duration::minutes(block.length()),
        )
        .into_iter()
        .filter(|start| *start > Utc::now())
        .map(|start| (start - midnight).num_minutes())
        .collect()
    }

    fn take_suggestion(&mut self, start: i64, window: &mut Window, cx: &mut Context<Self>) {
        let length = self.block(cx).length();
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
        h_flex()
            .gap(px(8.))
            .items_end()
            .child(div().w(px(DATE_FIELD_WIDTH)).child(labeled(
                &tr("calls.meeting.date"),
                DatePicker::new(&self.date).cleanable(false),
            )))
            .child(div().w(px(TIME_FIELD_WIDTH)).child(labeled(
                &tr("calls.meeting.start"),
                TimeField::new(&self.start),
            )))
            .child(
                div()
                    .w(px(TIME_FIELD_WIDTH))
                    .child(labeled(&tr("calls.meeting.end"), TimeField::new(&self.end))),
            )
            .child(div().flex_1())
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
            )
    }

    fn names(&self, rows: &[Row], window: Option<(DateTime<Utc>, DateTime<Utc>)>) -> Div {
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
        let Some((date, midnight)) = self.day(cx) else {
            return div();
        };
        let block = self.block(cx);
        let at = |minute: i64| midnight + Duration::minutes(minute);
        let is_free = |lane: &Lane| lane.is_free(at(block.start), at(block.end));
        // The user is the first owner.
        let own = self.owners.first();
        let mine = self.lanes.iter().find(|lane| Some(&lane.owner) == own);
        let taken = mine.and_then(is_free) == Some(false);
        let entries: Vec<Div> = mine
            .and_then(|lane| lane.busy.as_ref())
            .into_iter()
            .flatten()
            .filter_map(|entry| {
                let start = (entry.start - midnight).num_minutes().max(0);
                let end = (entry.end - midnight).num_minutes().min(DAY_MINUTES);
                (start < end).then(|| {
                    let text = (end - start >= DAY_TEXT_MINUTES)
                        .then(|| self.subject_of(entry, cx))
                        .flatten();
                    day_entry(start, end)
                        .bg(entry_color(entry))
                        .children(text.map(|text| div().truncate().child(text)))
                })
            })
            .collect();
        let label = |minute| crate::format::clock_label(&time_at(minute));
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
                day_entry(block.start, block.end)
                    .debug_selector(|| DAY_BLOCK_TAG.into())
                    .border_l_2()
                    .border_color(color)
                    .bg(color.opacity(0.3))
                    .child(div().truncate().child(format!(
                        "{} - {}",
                        label(block.start),
                        label(block.end)
                    )))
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
        midnight: DateTime<Utc>,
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
                let start = (entry.start - midnight).num_minutes().max(0);
                let end = (entry.end - midnight).num_minutes().min(DAY_MINUTES);
                (start < end).then(|| entry_block(top, start, end, entry_color(entry)))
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
                    .w(px(x_of(block.end - block.start)))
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
        let block = self.block(cx);
        let day = self.day(cx).map(|(_, midnight)| midnight);
        let meeting = day.map(|midnight| {
            (
                midnight + Duration::minutes(block.start),
                midnight + Duration::minutes(block.end),
            )
        });
        let header = self.header(cx);
        let rows = self.rows();
        let names = self.names(&rows, meeting);
        let timeline = day.map(|midnight| self.timeline(&rows, midnight, cx));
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
    use super::{Block, DAY_MINUTES, Drag};

    const NOON: Block = Block {
        start: 720,
        end: 750,
    };

    #[test]
    fn the_block_is_moved_or_resized_by_the_place_it_is_grabbed_at() {
        assert_eq!(NOON.grabbed(720), Drag::Start);
        assert_eq!(NOON.grabbed(750), Drag::End);
        assert_eq!(NOON.grabbed(735), Drag::Move(15));
        assert_eq!(NOON.grabbed(600), Drag::Move(0));
        let moved = NOON.dragged(Drag::Move(15), 801);
        assert_eq!((moved.start, moved.end), (780, 810));
        let longer = NOON.dragged(Drag::End, 803);
        assert_eq!((longer.start, longer.end), (720, 810));
    }

    #[test]
    fn the_block_stays_on_its_day_and_keeps_a_length() {
        let late = NOON.dragged(Drag::Move(0), 5000);
        assert_eq!((late.start, late.end), (DAY_MINUTES - 30, DAY_MINUTES));
        let early = NOON.dragged(Drag::Move(0), -90);
        assert_eq!((early.start, early.end), (0, 30));
        let cut_short = Block {
            start: DAY_MINUTES - 10,
            end: DAY_MINUTES,
        };
        let moved = cut_short.dragged(Drag::Move(0), 540);
        assert_eq!((moved.start, moved.end), (540, 555));
        assert_eq!(NOON.dragged(Drag::Start, 900).start, 735);
        assert_eq!(NOON.dragged(Drag::End, 100).end, 735);
    }
}
