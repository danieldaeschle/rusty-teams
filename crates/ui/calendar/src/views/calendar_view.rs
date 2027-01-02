use app_ui_kit::spoken::{
    SpokenControl as _, announcement, joined, read_heading, read_news, read_text,
};
use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::time::Duration;

use app_base::format::{self, WeekdayWidth, weekday_name};
use chatsvc::outlook_cloud_settings::ShortenEvents;
use chatsvc::{CalendarEvent, EventChange, ResponseType, ShowAs, join_info_text};
use chrono::{
    DateTime, Datelike, Local, NaiveDate, NaiveTime, Offset as _, TimeZone, Timelike, Utc,
};
use gpui_kit::assets::IconName;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::dialog::DialogFooter;
use gpui_kit::component::menu::{ContextMenuExt as _, DropdownMenu as _, PopupMenu, PopupMenuItem};
use gpui_kit::component::{Icon, Selectable as _, Sizable as _};
use gpui_kit::component::{WindowExt as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::calendar_agenda::{AgendaDraw, AgendaList};
use super::calendar_date_picker::{DatePickerButton, PageDates};
use super::calendar_event_dialog::actions::{
    SWATCH_SIZE, cancels_meeting, category_choices, confirm_delete, duplicate_copy,
};
use super::calendar_event_dialog::{
    can_answer, event_tooltip, known_details, marked_if_cancelled, open_calendar_event,
};
use super::calendar_filter::{self, CalendarFilter};
use super::calendar_month::month_grid;
use super::calendar_picker;
use super::forward_meeting_dialog::open_forward_meeting;
use super::join_dialog::open_join_with_id;
use super::meeting_proposal_card::meeting_proposal_cards;
use super::new_meeting_dialog::{
    open_meeting_copy, open_new_all_day_meeting, open_new_meeting, open_new_meeting_at,
    show_as_label,
};
use super::rsvp_menu::rsvp_menu;
use super::scroll_edge::scroll_offset;
use super::shortcuts::{
    CalendarDayView, CalendarMonthView, CalendarNewEvent, CalendarNextMonth, CalendarNextPeriod,
    CalendarNextWeek, CalendarPreviousMonth, CalendarPreviousPeriod, CalendarPreviousWeek,
    CalendarToToday, CalendarWeekView, CalendarWorkWeekView, Scope, bind_scopes,
};
use super::spoken_event::{SpokenEvent, event_id, event_key, spoken_day};
use crate::app_state::{AppEvent, AppState};
use crate::call::calendar_now::{
    DEFAULT_GRID_VIEWPORT, FollowNow, MANUAL_SCROLL_EPSILON, NOW_BIAS_FRACTION, hour_height,
    now_scroll_offset_y, offset_differs, shows_hour_grid, work_start_scroll_offset_y,
};
use crate::call::can_forward;
use crate::call::schedule::{DEFAULT_LENGTH_MINUTES, utc_of};
use crate::call::slot_select::{FormTimes, SlotSelection, drop_slot, minute_at, resized_duration};
use crate::call::week_grid::{
    CalendarSpan, EventLook, WeekBlock, WeekDay, WeekLayout, all_day_bars, all_day_dates,
    all_day_lanes, calendar_index, event_look, free_all_day_lane, hour_label, hours_in_zone,
    month_shown, secondary_hour_label, week_days,
};
use crate::event_change::can_move_series;
use crate::event_change::{can_change_own_copy, toggled_category};
use crate::i18n::tr;
use crate::people_calendars::PeopleCalendars;
use crate::theme;
use crate::views::widgets::icon;
use crate::week::CalendarLoadFailure;
use crate::{CalendarState, calendar};

const GUTTER_WIDTH: f32 = 50.;
/// Room for "오후 11시": a 12-hour clock that writes the hour with units.
const UNIT_GUTTER_WIDTH: f32 = 60.;
const HEADER_HEIGHT: f32 = 52.;
const DAY_HEADER_HEIGHT: f32 = 56.;
const ALL_DAY_HEIGHT: f32 = 26.;
/// As in Teams: with more lines the row shows four and a half and scrolls, until it is opened.
const ALL_DAY_LINES: usize = 4;
const ALL_DAY_SHOWN: f32 = 4.5;
const BLOCK_GAP: f32 = 2.;
/// Right of the meetings of a day, so that another one can start at the same time, as in Teams.
const FREE_STRIP: f32 = 14.;
/// Opens a meeting without a time of its own, once all day is turned off in the form.
const MORNING_HOUR: i64 = 9;
const MINOR_LINE_OPACITY: f32 = 0.45;
const OFF_HOURS_OPACITY: f32 = 0.85;
const NOW_ELSEWHERE_OPACITY: f32 = 0.4;
pub const CALENDAR_HEADER_TAG: &str = "shell/islands/calendar/header";
pub const CALENDAR_DAY_HEADERS_TAG: &str = "shell/islands/calendar/day-headers";
pub const CALENDAR_NEW_MEETING_TAG: &str = "shell/islands/calendar/header/new-meeting";
pub const CALENDAR_SPAN_BUTTON_TAG: &str = "shell/islands/calendar/header/span";
pub const CALENDAR_MERGE_TAG: &str = "shell/islands/calendar/header/merge";
pub const CALENDAR_FILTER_TAG: &str = "shell/islands/calendar/header/filter";
pub const PEOPLE_LOADING_TAG: &str = "shell/islands/calendar/people-loading";
pub const PEOPLE_NOTICE_TAG: &str = "shell/islands/calendar/people-notice";
pub const CALENDAR_PANELS_TAG: &str = "shell/islands/calendar/panels";
pub const COMPACT_HEADER_WIDTH: f32 = 960.;
/// Header widths below which button labels give way to icons (German labels are longest).
const SECONDARY_LABELS_WIDTH: f32 = 1080.;
const PRIMARY_LABELS_WIDTH: f32 = 780.;
const FILTER_LABEL_WIDTH: f32 = 140.;
/// The date these widths have room for, such as "December 2026".
const USUAL_TITLE_WIDTH: f32 = 110.;

pub fn bind_keys(cx: &mut App) {
    bind_scopes(cx, &[Scope::Calendar]);
}

/// Which header buttons keep their text at a given header width.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HeaderLabels {
    /// Today, view and New meeting.
    pub primary: bool,
    /// Join with an ID and Meet now.
    pub secondary: bool,
}

/// `title_width` is the width of the date in the header.
pub fn header_labels(header_width: f32, title_width: f32) -> HeaderLabels {
    let width = header_width - (title_width - USUAL_TITLE_WIDTH).max(0.);
    HeaderLabels {
        primary: width >= PRIMARY_LABELS_WIDTH,
        secondary: width >= SECONDARY_LABELS_WIDTH,
    }
}
const BUSY_FILL_OPACITY: f32 = 0.28;
const FREE_FILL_OPACITY: f32 = 0.12;
const STATUS_BAR_WIDTH: f32 = 4.;
const HATCH_STRIPE: f32 = 1.5;
const HATCH_GAP: f32 = 2.5;
/// The Join button gives way when the title would get less.
const TITLE_ROOM: f32 = 80.;
const SMALL_TITLE_HEIGHT: f32 = 20.;
const TODAY_MARK_HEIGHT: f32 = 3.;
const NOW_DOT_SIZE: f32 = 8.;
/// Space between two calendars shown side by side.
const PANEL_GAP: f32 = 12.;
const PANEL_TITLE_HEIGHT: f32 = 40.;
/// Narrowest day column with calendars side by side; the grid scrolls sideways below it.
const PANEL_DAY_WIDTH: f32 = 100.;
const PANEL_SINGLE_DAY_WIDTH: f32 = 240.;
const CLOCK_TICK: Duration = Duration::from_secs(30);
const CHROME_HEIGHT: f32 = HEADER_HEIGHT + DAY_HEADER_HEIGHT + ALL_DAY_HEIGHT;
const SELECTION_FILL_OPACITY: f32 = 0.24;
/// Height below which the picked block drops its time label.
const SELECTION_LABEL_HEIGHT: f32 = 18.;
/// Pointer travel that turns a press on a meeting into a drag.
const DRAG_THRESHOLD: f32 = 4.;
const RESIZE_EDGE_HEIGHT: f32 = 5.;

/// A left press on an empty slot that is still held; the block grows from `anchor`.
#[derive(Debug, Clone, Copy)]
struct SlotDrag {
    date: NaiveDate,
    anchor: i64,
}

/// A held left press on a meeting of mine; past `DRAG_THRESHOLD` it drags the meeting or its end.
#[derive(Debug, Clone)]
struct EventDrag {
    event: CalendarEvent,
    color: Hsla,
    /// Where the press was on the grid's content, so scrolling counts as travel.
    pressed: Point<Pixels>,
    moved: bool,
    /// Day and start minute under the pointer; `None` outside the user's own columns, where a
    /// release cancels.
    target: Option<(NaiveDate, i64)>,
    resize: bool,
    /// Length in minutes under the pointer; only a resize changes it.
    minutes: i64,
}

impl EventDrag {
    fn duration_minutes(&self) -> i64 {
        (self.event.end - self.event.start).num_minutes()
    }

    /// The length on the clock, which differs from the real one when the clocks change in between.
    fn clock_minutes(&self) -> i64 {
        let local = |moment: DateTime<Utc>| moment.with_timezone(&Local).naive_local();
        (local(self.event.end) - local(self.event.start)).num_minutes()
    }

    fn origin(&self) -> (NaiveDate, i64) {
        let date = self.event.start.with_timezone(&Local).date_naive();
        (date, minute_of_day(self.event.start))
    }

    /// The new start and end, `None` when it was dropped where it started or outside.
    fn new_times(&self) -> Option<(DateTime<Utc>, DateTime<Utc>)> {
        let (date, minute) = self.target?;
        if self.resize {
            // The start stays as it is, not as read back from the clock.
            let start = self.event.start;
            let change = self.minutes - self.clock_minutes();
            let end = (change != 0).then(|| resized_end(&Local, self.event.end, change));
            return Some((start, end??)).filter(|(start, end)| end > start);
        }
        if (date, minute) == self.origin() {
            return None;
        }
        let time = NaiveTime::from_num_seconds_from_midnight_opt(minute as u32 * 60, 0)?;
        let start = utc_of(&Local, date, time)?;
        Some((start, start + (self.event.end - self.event.start)))
    }
}

/// A held left press on an all-day bar or a timed bar in the all-day row; past `DRAG_THRESHOLD`
/// it moves the meeting to the day under the pointer, keeping the days it covers.
#[derive(Debug, Clone)]
struct AllDayDrag {
    event: CalendarEvent,
    color: Hsla,
    pressed: Point<Pixels>,
    /// The day under the pointer when the press started, to move the bar by whole days.
    anchor: NaiveDate,
    moved: bool,
    /// Day the event's first day lands on; `None` outside the user's own day columns.
    target: Option<NaiveDate>,
    /// The event's first day and how many days it covers.
    first: NaiveDate,
    days: i64,
}

impl AllDayDrag {
    /// The new first day and the day after the last one; `None` when it stayed where it was or was
    /// dropped outside the columns.
    fn new_dates(&self) -> Option<(NaiveDate, NaiveDate)> {
        let target = self.target?;
        (target != self.first).then(|| (target, target + chrono::Duration::days(self.days)))
    }
}

/// `end` moved by this many minutes on the clock. Its seconds stay.
fn resized_end<Zone: TimeZone>(
    zone: &Zone,
    end: DateTime<Utc>,
    minutes: i64,
) -> Option<DateTime<Utc>> {
    let before = end.with_timezone(zone);
    let clock = before.naive_local() + chrono::Duration::minutes(minutes);
    // Of an hour that comes twice, the one the meeting ended in.
    if let chrono::LocalResult::Ambiguous(first, second) = zone.from_local_datetime(&clock)
        && second.offset().fix() == before.offset().fix()
        && first.offset().fix() != second.offset().fix()
    {
        return Some(second.to_utc());
    }
    utc_of(zone, clock.date(), clock.time())
}

fn minute_of_day(moment: DateTime<Utc>) -> i64 {
    let local = moment.with_timezone(&Local);
    i64::from(local.hour() * 60 + local.minute())
}

/// One calendar of the hour grid: the user's own calendars together, or one colleague's.
struct Panel {
    /// `None` for the user's own calendars.
    person: Option<String>,
    title: String,
    /// The entries of the shown days are not there yet.
    loading: bool,
    color: Hsla,
    days: Vec<WeekDay>,
    events: Vec<CalendarEvent>,
    colors: Vec<Hsla>,
}

impl Panel {
    /// The colleague of this calendar, `None` for the user's own.
    fn whose(&self) -> Option<String> {
        self.person.as_ref().map(|_| self.title.clone())
    }
}

/// Narrowest width of the side by side calendars, hour labels included.
fn panels_min_width(panels: usize, days: usize, gutter: f32) -> f32 {
    let day = if days == 1 {
        PANEL_SINGLE_DAY_WIDTH
    } else {
        PANEL_DAY_WIDTH
    };
    let gaps = panels.saturating_sub(1) as f32 * PANEL_GAP;
    gutter + panels as f32 * days as f32 * day + gaps
}

pub struct CalendarView {
    state: Entity<AppState>,
    calendar: Entity<CalendarState>,
    scroll: ScrollHandle,
    /// Sideways scroll of the calendars shown side by side.
    panel_scroll: ScrollHandle,
    follow_now: FollowNow,
    seen_scroll_to_now: u64,
    filter: Option<CalendarFilter>,
    agenda: AgendaList,
    last_programmatic_offset: f32,
    skip_manual_check: bool,
    clock_running: bool,
    shown: bool,
    /// Row height of one hour and minor lines per hour, from the time scale.
    hour_height: f32,
    steps_per_hour: usize,
    /// Block of empty slots picked on the hour grid for a new meeting.
    slot_selection: Option<SlotSelection>,
    /// Whether the last frame showed any part of the picked block.
    selection_in_sight: Rc<Cell<bool>>,
    /// The width of the time strip as drawn last.
    gutter: Cell<f32>,
    slot_drag: Option<SlotDrag>,
    /// Focus for the calendar view so calendar shortcuts apply while it is active.
    focus_handle: FocusHandle,
    event_drag: Option<EventDrag>,
    /// A held left press on a bar of the all-day row.
    all_day_drag: Option<AllDayDrag>,
    all_day_open: bool,
    /// The release that ends a drag must not also open the meeting.
    dragged: bool,
    /// Where the last frame put the user's own day columns.
    day_columns: Rc<RefCell<Vec<(NaiveDate, Bounds<Pixels>)>>>,
    /// Focus for the hour grid, so Escape can drop the picked block.
    grid_focus: FocusHandle,
    /// True when Calendar is hidden or covered by an app overlay.
    covered: bool,
    _observation: Subscription,
    _calendar_observation: Subscription,
    _agent_observation: Option<Subscription>,
}

fn calendar_event(event: &AppEvent) -> bool {
    matches!(
        event,
        AppEvent::Settings(_)
            | AppEvent::Sidebar
            | AppEvent::Directory
            | AppEvent::Status
            | AppEvent::Selection
            | AppEvent::Refresh
    )
}

impl CalendarView {
    pub fn new(state: Entity<AppState>, cx: &mut Context<Self>) -> Self {
        let observation = cx.subscribe(&state, |_, _, event: &AppEvent, cx| {
            if calendar_event(event) {
                cx.notify();
            }
        });
        let calendar = calendar(&state, cx);
        let agenda = AgendaList::new(&calendar);
        let calendar_observation = cx.observe(&calendar, |_, _, cx| cx.notify());
        let agent_observation = crate::agent_api::of_account(state.read(cx), cx)
            .map(|api| cx.observe(&api, |_, _, cx| cx.notify()));
        CalendarView {
            state,
            calendar,
            scroll: ScrollHandle::new(),
            panel_scroll: ScrollHandle::new(),
            follow_now: FollowNow { active: true },
            filter: None,
            agenda,
            seen_scroll_to_now: 0,
            last_programmatic_offset: 0.,
            skip_manual_check: false,
            clock_running: false,
            shown: false,
            hour_height: hour_height(Default::default()),
            steps_per_hour: 2,
            slot_selection: None,
            selection_in_sight: Rc::default(),
            gutter: Cell::default(),
            slot_drag: None,
            focus_handle: cx.focus_handle(),
            event_drag: None,
            all_day_drag: None,
            all_day_open: false,
            dragged: false,
            day_columns: Rc::default(),
            grid_focus: cx.focus_handle(),
            covered: false,
            _observation: observation,
            _calendar_observation: calendar_observation,
            _agent_observation: agent_observation,
        }
    }

    fn grid_viewport_height(window: &Window) -> f32 {
        (f32::from(window.viewport_size().height) - CHROME_HEIGHT).max(DEFAULT_GRID_VIEWPORT * 0.5)
    }

    fn align_scroll_to_now(&mut self, window: &Window) {
        let local = Local::now();
        let offset = now_scroll_offset_y(
            local.hour(),
            local.minute(),
            self.hour_height,
            Self::grid_viewport_height(window),
            NOW_BIAS_FRACTION,
        );
        self.set_programmatic_offset(offset);
    }

    /// A range without today opens at work start instead of midnight.
    fn align_scroll_to_work_start(&mut self, work_start_minute: i64, window: &Window) {
        let offset = work_start_scroll_offset_y(
            work_start_minute,
            self.hour_height,
            Self::grid_viewport_height(window),
        );
        self.set_programmatic_offset(offset);
    }

    fn set_programmatic_offset(&mut self, offset: f32) {
        self.scroll.set_offset(point(px(0.), px(offset)));
        self.last_programmatic_offset = offset;
        self.skip_manual_check = true;
    }

    fn sync_follow_from_state(&mut self, window: &Window, cx: &mut Context<Self>) {
        let (scroll_to_now, span, today_visible, work_start) = {
            let state = self.calendar.read(cx);
            let today_visible = state.calendar_shows_today();
            let prefs = &state.calendar_prefs;
            self.hour_height = hour_height(prefs.time_scale);
            self.steps_per_hour = prefs.time_scale.steps_per_hour() as usize;
            (
                state.calendar_scroll_to_now,
                state.calendar_week.span,
                today_visible,
                prefs.work_hours.minute_range().0,
            )
        };
        if span == CalendarSpan::Month {
            self.stop_clock();
            return;
        }
        self.ensure_clock(cx);
        if span == CalendarSpan::Agenda {
            if scroll_to_now != self.seen_scroll_to_now {
                self.seen_scroll_to_now = scroll_to_now;
                self.agenda.scroll_to_top();
            }
            return;
        }
        if scroll_to_now != self.seen_scroll_to_now {
            self.seen_scroll_to_now = scroll_to_now;
            if today_visible {
                self.follow_now.request_align();
            } else {
                self.align_scroll_to_work_start(work_start, window);
                return;
            }
        }
        if self.skip_manual_check {
            self.skip_manual_check = false;
        } else if self.follow_now.active
            && offset_differs(
                f32::from(scroll_offset(&self.scroll).y),
                self.last_programmatic_offset,
                MANUAL_SCROLL_EPSILON,
            )
        {
            self.follow_now.note_manual_scroll();
        }
        if self.follow_now.should_follow(today_visible) {
            self.align_scroll_to_now(window);
        }
    }

    fn ensure_clock(&mut self, cx: &mut Context<Self>) {
        if self.clock_running {
            return;
        }
        self.clock_running = true;
        cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(CLOCK_TICK).await;
                let keep = this
                    .update(cx, |view, cx| {
                        let span = view.calendar.read(cx).calendar_week.span;
                        if span == CalendarSpan::Month {
                            view.clock_running = false;
                            return false;
                        }
                        if view.shown {
                            cx.notify();
                        }
                        true
                    })
                    .unwrap_or(false);
                if !keep {
                    break;
                }
            }
        })
        .detach();
    }

    fn stop_clock(&mut self) {
        self.clock_running = false;
    }

    pub fn set_shown(&mut self, shown: bool, cx: &mut Context<Self>) {
        if self.shown == shown {
            return;
        }
        self.shown = shown;
        if shown {
            cx.notify();
        }
    }

    pub fn focus(&self, window: &mut Window, cx: &mut App) {
        window.focus(&self.focus_handle, cx);
    }

    pub fn has_focus(&self, window: &Window) -> bool {
        self.focus_handle.is_focused(window) || self.grid_focus.is_focused(window)
    }

    pub fn set_covered(&mut self, covered: bool, cx: &mut Context<Self>) {
        if self.covered != covered {
            self.covered = covered;
            cx.notify();
        }
    }

    fn run_shortcut(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
        action: impl FnOnce(&mut Self, &mut Window, &mut Context<Self>),
    ) {
        let popup_open = window
            .context_stack()
            .iter()
            .any(|context| context.contains("PopupMenu") || context.contains("Popover"));
        if self.covered || popup_open || window.has_active_dialog(cx) {
            cx.propagate();
            return;
        }
        action(self, window, cx);
    }

    fn on_grid_scroll_wheel(
        &mut self,
        event: &ScrollWheelEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // Scrolling sideways to another person keeps the grid at the current time.
        let delta = event.delta.pixel_delta(window.line_height());
        if scrolls_time(delta) {
            self.follow_now.note_manual_scroll();
        }
        if self.slot_drag.is_some() || self.event_drag.is_some() || self.all_day_drag.is_some() {
            // A wheel turn moves the grid under a still pointer; follow it once the
            // new offset is in.
            cx.on_next_frame(window, |view, window, cx| {
                view.drag_to(window.mouse_position(), cx)
            });
        }
        cx.notify();
    }

    fn step_minutes(&self) -> i64 {
        60 / self.steps_per_hour.max(1) as i64
    }

    /// A window position with its height measured from midnight: the day's columns scroll
    /// together, so the scroll container's top plus its offset is where midnight sits.
    fn content_position(&self, position: Point<Pixels>) -> Point<Pixels> {
        let content_top = self.scroll.bounds().top() + scroll_offset(&self.scroll).y;
        point(position.x, position.y - content_top)
    }

    /// Grid step under a window position.
    fn minute_at_position(&self, position: Point<Pixels>) -> i64 {
        minute_at(
            f32::from(self.content_position(position).y),
            self.hour_height,
            self.step_minutes(),
        )
    }

    fn one_slot(&self, date: NaiveDate, position: Point<Pixels>) -> SlotSelection {
        let minute = self.minute_at_position(position);
        SlotSelection::between(date, minute, minute, self.step_minutes())
    }

    /// Left press on an empty slot: start picking a block, or a double click opens
    /// New meeting at that slot with the default meeting length, as Teams does.
    fn press_slot(
        &mut self,
        date: NaiveDate,
        event: &MouseDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let slot = self.one_slot(date, event.position);
        if event.click_count >= 2 {
            self.clear_slot_selection(cx);
            let meeting =
                SlotSelection::starting_at(date, slot.start_minute, DEFAULT_LENGTH_MINUTES);
            open_meeting_for(self.state.clone(), meeting, window, cx);
            return;
        }
        self.slot_drag = Some(SlotDrag {
            date,
            anchor: slot.start_minute,
        });
        self.slot_selection = Some(slot);
        cx.notify();
    }

    fn drag_slot_to(&mut self, position: Point<Pixels>, cx: &mut Context<Self>) {
        let Some(drag) = self.slot_drag else {
            return;
        };
        let minute = self.minute_at_position(position);
        let selection = SlotSelection::between(drag.date, drag.anchor, minute, self.step_minutes());
        if self.slot_selection != Some(selection) {
            self.slot_selection = Some(selection);
            cx.notify();
        }
    }

    fn end_slot_drag(&mut self, cx: &mut Context<Self>) {
        if self.slot_drag.take().is_some() {
            cx.notify();
        }
    }

    fn press_event(
        &mut self,
        event: CalendarEvent,
        color: Hsla,
        position: Point<Pixels>,
        resize: bool,
        cx: &mut Context<Self>,
    ) {
        self.clear_slot_selection(cx);
        let mut drag = EventDrag {
            pressed: self.content_position(position),
            moved: false,
            target: None,
            resize,
            minutes: 0,
            event,
            color,
        };
        drag.target = Some(drag.origin());
        drag.minutes = match resize {
            true => drag.clock_minutes(),
            false => drag.duration_minutes(),
        };
        self.event_drag = Some(drag);
        cx.notify();
    }

    fn drag_event_to(&mut self, position: Point<Pixels>, cx: &mut Context<Self>) {
        let content = self.content_position(position);
        let (hour_height, step) = (self.hour_height, self.step_minutes());
        // Columns run on under the grid's edges and the pinned hour labels.
        let panels = self.panel_scroll.bounds();
        let visible = self.scroll.bounds().contains(&position)
            && panels.contains(&position)
            && panels.from_start(position.x) >= px(self.gutter.get());
        let date = self
            .day_columns
            .borrow()
            .iter()
            .find(|(_, column)| {
                visible && position.x >= column.left() && position.x < column.right()
            })
            .map(|(date, _)| *date);
        let Some(drag) = &mut self.event_drag else {
            return;
        };
        let away = content - drag.pressed;
        drag.moved |= f32::from(away.x).abs().max(f32::from(away.y).abs()) > DRAG_THRESHOLD;
        if !drag.moved {
            return;
        }
        let (start, length) = (minute_of_day(drag.event.start), drag.duration_minutes());
        let travel = f32::from(away.y);
        if drag.resize {
            let length = drag.clock_minutes();
            drag.target = date.map(|_| drag.origin());
            drag.minutes = match date {
                Some(_) => resized_duration(start, length, travel, hour_height, step),
                None => length,
            };
        } else {
            drag.target = drop_slot(date, start, length, travel, hour_height, step);
        }
        cx.notify();
    }

    fn drag_to(&mut self, position: Point<Pixels>, cx: &mut Context<Self>) {
        self.drag_slot_to(position, cx);
        self.drag_event_to(position, cx);
        self.drag_all_day_to(position, cx);
    }

    fn end_drag(&mut self, position: Point<Pixels>, window: &mut Window, cx: &mut Context<Self>) {
        self.end_slot_drag(cx);
        // Where the button was let go decides, not the last move.
        self.drag_event_to(position, cx);
        self.drag_all_day_to(position, cx);
        self.end_all_day_drag(window, cx);
        let Some(drag) = self.event_drag.take() else {
            return;
        };
        cx.notify();
        if !drag.moved {
            return;
        }
        self.dragged = true;
        let Some((start, end)) = drag.new_times() else {
            return;
        };
        if is_occurrence(&drag.event) || invites_others(&drag.event) {
            ask_what_to_move(self.calendar.clone(), drag.event, start, end, window, cx);
        } else {
            self.calendar.update(cx, |state, cx| {
                state.move_calendar_event(&drag.event, start, end, false, cx)
            });
        }
    }

    fn cancel_event_drag(&mut self, cx: &mut Context<Self>) -> bool {
        let Some(drag) = self.event_drag.take() else {
            return false;
        };
        self.dragged = drag.moved;
        cx.notify();
        true
    }

    fn cancel_all_day_drag(&mut self, cx: &mut Context<Self>) -> bool {
        let Some(drag) = self.all_day_drag.take() else {
            return false;
        };
        self.dragged = drag.moved;
        cx.notify();
        true
    }

    /// The day column under a window position in the all-day row, from the columns the grid drew.
    fn all_day_day_at(&self, position: Point<Pixels>) -> Option<NaiveDate> {
        let panels = self.panel_scroll.bounds();
        let visible =
            panels.contains(&position) && panels.from_start(position.x) >= px(self.gutter.get());
        if !visible {
            return None;
        }
        self.day_columns
            .borrow()
            .iter()
            .find(|(_, column)| position.x >= column.left() && position.x < column.right())
            .map(|(date, _)| *date)
    }

    fn press_all_day_event(
        &mut self,
        event: CalendarEvent,
        color: Hsla,
        position: Point<Pixels>,
        cx: &mut Context<Self>,
    ) {
        self.clear_slot_selection(cx);
        let (first, end) = all_day_dates(&event, Local);
        let days = (end - first).num_days().max(1);
        let anchor = self.all_day_day_at(position).unwrap_or(first);
        self.all_day_drag = Some(AllDayDrag {
            event,
            color,
            pressed: position,
            anchor,
            moved: false,
            target: Some(first),
            first,
            days,
        });
        cx.notify();
    }

    fn drag_all_day_to(&mut self, position: Point<Pixels>, cx: &mut Context<Self>) {
        let day = self.all_day_day_at(position);
        let Some(drag) = &mut self.all_day_drag else {
            return;
        };
        let away = position - drag.pressed;
        drag.moved |= f32::from(away.x).abs().max(f32::from(away.y).abs()) > DRAG_THRESHOLD;
        if !drag.moved {
            return;
        }
        drag.target =
            day.map(|day| drag.first + chrono::Duration::days((day - drag.anchor).num_days()));
        cx.notify();
    }

    fn end_all_day_drag(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(drag) = self.all_day_drag.take() else {
            return;
        };
        cx.notify();
        if !drag.moved {
            return;
        }
        self.dragged = true;
        let Some((first, end_exclusive)) = drag.new_dates() else {
            return;
        };
        let (start, end) = if drag.event.all_day {
            (
                first.and_time(NaiveTime::MIN).and_utc(),
                end_exclusive.and_time(NaiveTime::MIN).and_utc(),
            )
        } else {
            let origin = drag.event.start.with_timezone(&Local);
            let date = origin.date_naive() + (first - drag.first);
            let Some(start) = utc_of(&Local, date, origin.time()) else {
                return;
            };
            (start, start + (drag.event.end - drag.event.start))
        };
        if is_occurrence(&drag.event) || invites_others(&drag.event) {
            ask_what_to_move(self.calendar.clone(), drag.event, start, end, window, cx);
        } else {
            self.calendar.update(cx, |state, cx| {
                state.move_calendar_event(&drag.event, start, end, false, cx)
            });
        }
    }

    /// Right press on an empty slot: keep the picked block when the press is inside
    /// it, otherwise pick just that slot, so the menu always has a block to use.
    fn right_press_slot(
        &mut self,
        date: NaiveDate,
        event: &MouseDownEvent,
        cx: &mut Context<Self>,
    ) {
        self.slot_drag = None;
        let minute = self.minute_at_position(event.position);
        if !self
            .slot_selection
            .is_some_and(|selection| selection.contains(date, minute))
        {
            self.slot_selection = Some(self.one_slot(date, event.position));
        }
        cx.notify();
    }

    /// The picked block for a new meeting. One out of sight may be long forgotten, so it is
    /// dropped.
    fn take_slot_selection(&mut self, cx: &mut Context<Self>) -> Option<SlotSelection> {
        let in_sight = self.selection_in_sight.get();
        let picked = self.slot_selection.filter(|_| in_sight);
        self.clear_slot_selection(cx);
        picked
    }

    fn clear_slot_selection(&mut self, cx: &mut Context<Self>) {
        self.slot_drag = None;
        if self.slot_selection.take().is_some() {
            cx.notify();
        }
    }

    /// While a block is being picked or a meeting dragged, follow the pointer outside the grid and over
    /// meetings too. Releases are caught on the grid itself (see `grid`), whose
    /// listeners already exist when the press lands.
    fn slot_drag_listener(&self, cx: &Context<Self>) -> impl IntoElement {
        let view = cx.entity().downgrade();
        canvas(
            |_, _, _| {},
            move |_, _, window, _| {
                let moved = view.clone();
                window.on_mouse_event(move |event: &MouseMoveEvent, phase, window, cx| {
                    if !phase.bubble() {
                        return;
                    }
                    let held = event.pressed_button == Some(MouseButton::Left);
                    moved
                        .update(cx, |view, cx| {
                            if held {
                                view.drag_to(event.position, cx);
                            } else {
                                view.end_drag(event.position, window, cx);
                            }
                        })
                        .ok();
                });
            },
        )
        .absolute()
        .size_full()
    }

    fn creates_meetings(&self, cx: &App) -> bool {
        self.state.read(cx).mode.capabilities().changes_calendar()
    }

    /// Invisible layer under a day's meetings that takes presses on empty slots.
    fn slot_layer(&self, date: NaiveDate, cx: &Context<Self>) -> impl IntoElement {
        let (menu_view, menu_state) = (cx.entity().downgrade(), self.state.clone());
        div()
            .id(SharedString::from(format!("calendar-slots-{date}")))
            .absolute()
            .top_0()
            .left_0()
            .size_full()
            // Capture runs before the context menu notes which element to give focus
            // back to, so Escape reaches the grid after the menu closes.
            .capture_any_mouse_down(cx.listener(|view, _: &MouseDownEvent, window, cx| {
                window.focus(&view.grid_focus, cx)
            }))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |view, event: &MouseDownEvent, window, cx| {
                    view.press_slot(date, event, window, cx)
                }),
            )
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(move |view, event: &MouseDownEvent, _, cx| {
                    view.right_press_slot(date, event, cx)
                }),
            )
            .context_menu(move |menu, _, _| {
                let (view, state) = (menu_view.clone(), menu_state.clone());
                menu.item(
                    PopupMenuItem::new(tr("calendar.view.new_meeting"))
                        .icon(IconName::Plus)
                        .on_click(move |_, window, cx| {
                            new_meeting_from_grid(&view, state.clone(), window, cx)
                        }),
                )
            })
    }

    /// The picked block: an accent fill and bar, with its times when there is room.
    fn selection_block(&self, selection: &SlotSelection, gutter: f32) -> Div {
        let row = self.hour_height;
        let top = selection.start_minute as f32 / 60. * row;
        let height = (selection.end_minute - selection.start_minute) as f32 / 60. * row;
        // The times New meeting will open with, so the label and the form agree.
        let label = selection.form_times(Local).label();
        div()
            .absolute()
            .top(px(top))
            .h(px(height))
            .left_0()
            .right_0()
            .px(px(BLOCK_GAP))
            .child(record_in_sight(&self.selection_in_sight, gutter))
            .child(
                h_flex()
                    .size_full()
                    .items_start()
                    .overflow_hidden()
                    .rounded(px(6.))
                    .bg(theme::accent().opacity(SELECTION_FILL_OPACITY))
                    .child(
                        div()
                            .flex_none()
                            .w(px(STATUS_BAR_WIDTH))
                            .h_full()
                            .bg(theme::accent()),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .pl(px(5.))
                            .pr(px(4.))
                            .text_size(theme::text_caption())
                            .line_height(px(16.))
                            .text_color(theme::accent_text())
                            .truncate()
                            .when(height >= SELECTION_LABEL_HEIGHT, |text| text.child(label)),
                    ),
            )
    }

    /// `merged` is `None` while there is nothing to merge.
    #[allow(clippy::too_many_arguments)]
    fn header(
        &self,
        start: NaiveDate,
        span: CalendarSpan,
        layout: &WeekLayout,
        compact: bool,
        labels: HeaderLabels,
        merged: Option<bool>,
        cx: &Context<Self>,
    ) -> impl IntoElement {
        let (span_state, merge_state) = (self.calendar.clone(), self.calendar.clone());
        let label = |key: &'static str| labels.primary.then(|| tr(key));
        let secondary = |key: &'static str| labels.secondary.then(|| tr(key));
        let (today, back, forward) = (
            self.calendar.clone(),
            self.calendar.clone(),
            self.calendar.clone(),
        );
        let marked = self.calendar.read(cx).calendar_marked_dates();
        let (join_state, meet_state, new_state) =
            (self.state.clone(), self.state.clone(), self.state.clone());
        let grid = cx.entity().downgrade();
        let pane_state = self.calendar.clone();
        let (back_tip, forward_tip) = match span {
            CalendarSpan::Day => ("calendar.view.previous_day", "calendar.view.next_day"),
            CalendarSpan::Month => ("calendar.view.previous_month", "calendar.view.next_month"),
            _ => ("calendar.view.previous_week", "calendar.view.next_week"),
        };
        // The title has no weekday for a day, and only a month for a list that moves by weeks.
        let one_day = matches!(span, CalendarSpan::Day | CalendarSpan::Agenda);
        let spoken_dates = if one_day {
            spoken_day(start, Local::now().date_naive())
        } else {
            span.title(start, layout)
        };
        let pane_shown = !self.calendar.read(cx).calendar_prefs.pane_hidden;
        let creates = self.creates_meetings(cx);
        h_flex()
            .debug_selector(|| CALENDAR_HEADER_TAG.into())
            .h(px(HEADER_HEIGHT))
            .flex_none()
            .items_center()
            .gap(px(8.))
            .px(px(16.))
            .child(announcement("calendar-shown", spoken_dates))
            .when(!compact, |header| {
                header.child(
                    Button::new("calendar-pane-toggle")
                        .small()
                        .ghost()
                        .icon(IconName::PanelLeft)
                        .tooltip(tr("calendar.view.toggle_pane"))
                        .toggled(pane_shown)
                        .on_click(move |_, _, cx| {
                            pane_state.update(cx, |state, cx| {
                                state.update_calendar_prefs(
                                    |prefs| prefs.pane_hidden = !prefs.pane_hidden,
                                    cx,
                                )
                            })
                        }),
                )
            })
            .child(
                Button::new("calendar-today")
                    .small()
                    .outline()
                    .icon(IconName::Calendar)
                    .when_some(label("calendar.view.today"), |button, text| {
                        button.label(text)
                    })
                    .tooltip(tr("calendar.view.today"))
                    .on_click(move |_, _, cx| {
                        today.update(cx, |state, cx| state.calendar_to_today(cx))
                    }),
            )
            .child(
                Button::new("calendar-back")
                    .small()
                    .ghost()
                    .icon(IconName::ChevronLeft)
                    .tooltip(tr(back_tip))
                    .on_click(move |_, _, cx| {
                        back.update(cx, |state, cx| state.shift_calendar_week(-1, cx))
                    }),
            )
            .child(
                Button::new("calendar-forward")
                    .small()
                    .ghost()
                    .icon(IconName::ChevronRight)
                    .tooltip(tr(forward_tip))
                    .on_click(move |_, _, cx| {
                        forward.update(cx, |state, cx| state.shift_calendar_week(1, cx))
                    }),
            )
            .child(
                h_flex()
                    .flex_1()
                    .min_w_0()
                    .overflow_hidden()
                    .child(DatePickerButton {
                        calendar_state: self.calendar.clone(),
                        title: span.title(start, layout),
                        page: PageDates {
                            shown: marked,
                            month: if span == CalendarSpan::Month {
                                month_shown(start)
                            } else {
                                start
                            },
                            first_day: layout.first_day,
                            show_week_numbers: self
                                .calendar
                                .read(cx)
                                .calendar_prefs
                                .show_week_numbers,
                        },
                    }),
            )
            .children(merged.map(|merged| {
                Button::new("calendar-merge")
                    .debug_selector(|| CALENDAR_MERGE_TAG.into())
                    .small()
                    .ghost()
                    .icon(IconName::Layers)
                    .selected(merged)
                    .toggled(merged)
                    .accessibility_label(tr("calendar.view.merge_tip"))
                    .when_some(secondary("calendar.view.merge"), |button, text| {
                        button.label(text)
                    })
                    .tooltip(tr(if merged {
                        "calendar.view.split_tip"
                    } else {
                        "calendar.view.merge_tip"
                    }))
                    .on_click(move |_, _, cx| {
                        merge_state.update(cx, |state, cx| {
                            state
                                .update_calendar_behaviour(|prefs| prefs.merge_people = !merged, cx)
                        })
                    })
            }))
            .child(self.filter_button(labels, cx))
            .child(
                Button::new("calendar-span")
                    .debug_selector(|| CALENDAR_SPAN_BUTTON_TAG.into())
                    .small()
                    .ghost()
                    .icon(IconName::LayoutGrid)
                    .accessibility_label(span.label())
                    .map(|button| {
                        if labels.primary {
                            button.label(span.label())
                        } else {
                            // An icon-only button is a square, which cuts the arrow off.
                            // It gets the width and padding it has with a label.
                            button.w_auto().px_2()
                        }
                    })
                    .dropdown_caret(true)
                    .dropdown_menu(move |menu, _, _| {
                        CalendarSpan::ALL.iter().fold(menu, |menu, &choice| {
                            let state = span_state.clone();
                            menu.item(
                                PopupMenuItem::new(choice.label())
                                    .checked(choice == span)
                                    .on_click(move |_, _, cx| {
                                        state.update(cx, |state, cx| {
                                            state.set_calendar_span(choice, cx)
                                        })
                                    }),
                            )
                        })
                    }),
            )
            .child(
                Button::new("calendar-join-id")
                    .small()
                    .outline()
                    .icon(IconName::Hash)
                    .when_some(secondary("calendar.view.join_with_id"), |button, text| {
                        button.label(text)
                    })
                    .tooltip(tr("calendar.view.join_with_id"))
                    .on_click(move |_, window, cx| {
                        open_join_with_id(join_state.clone(), window, cx)
                    }),
            )
            .children(creates.then(|| {
                Button::new("calendar-meet-now")
                    .small()
                    .outline()
                    .icon(IconName::Video)
                    .when_some(secondary("calendar.view.meet_now"), |button, text| {
                        button.label(text)
                    })
                    .tooltip(tr("calendar.view.meet_now"))
                    .on_click(move |_, _, cx| {
                        meet_state.update(cx, |state, cx| state.start_meet_now(cx))
                    })
            }))
            .children(creates.then(|| {
                Button::new("calendar-new-meeting")
                    .debug_selector(|| CALENDAR_NEW_MEETING_TAG.into())
                    .small()
                    .primary()
                    .icon(IconName::Plus)
                    .when_some(label("calendar.view.new_meeting"), |button, text| {
                        button.label(text)
                    })
                    .tooltip(tr("calendar.view.new_meeting"))
                    .on_click(move |_, window, cx| {
                        new_meeting_from_grid(&grid, new_state.clone(), window, cx)
                    })
            }))
    }

    fn pick_filter(&mut self, choice: Option<CalendarFilter>, cx: &mut Context<Self>) {
        self.filter = choice.filter(|choice| self.filter.as_ref() != Some(choice));
        cx.notify();
    }

    fn filter_button(&self, labels: HeaderLabels, cx: &Context<Self>) -> impl IntoElement {
        let (view, chosen) = (cx.entity().downgrade(), self.filter.clone());
        let calendar = self.calendar.clone();
        let title = tr("calendar.filter.title");
        let (label, name) = match &chosen {
            Some(filter) => (filter.label(), format!("{title}: {}", filter.label())),
            None => (title.clone(), title),
        };
        Button::new("calendar-filter")
            .debug_selector(|| CALENDAR_FILTER_TAG.into())
            .small()
            .ghost()
            .icon(IconName::Funnel)
            .selected(chosen.is_some())
            .accessibility_label(name.clone())
            // The label can be cut off or left out.
            .tooltip(name)
            .map(|button| {
                if labels.primary {
                    // A long category name must not push the other buttons out of the header.
                    button.child(div().max_w(px(FILTER_LABEL_WIDTH)).truncate().child(label))
                } else {
                    button.w_auto().px_2()
                }
            })
            .dropdown_caret(true)
            .dropdown_menu(move |menu, window, cx| {
                let state = calendar.read(cx);
                // The presets leave out the categories without a color.
                let listed: Vec<String> = (state.app().iter())
                    .flat_map(|app| &app.read(cx).outlook_categories)
                    .map(|category| category.name.clone())
                    .collect();
                let categories = category_choices(&state.category_presets, &listed);
                filter_menu(menu, &view, chosen.as_ref(), categories, window, cx)
            })
    }

    /// Day number above the full weekday name; today in the accent colour with its bar.
    fn day_headers(
        &self,
        panels: &[Panel],
        today: NaiveDate,
        gutter: f32,
        zone_labels: Option<(String, String)>,
    ) -> impl IntoElement {
        h_flex()
            .relative()
            .debug_selector(|| CALENDAR_DAY_HEADERS_TAG.into())
            .h(px(DAY_HEADER_HEIGHT))
            .flex_none()
            .border_b_1()
            .border_color(theme::border())
            .child(div().w(px(gutter)).flex_none())
            .children(panels.iter().enumerate().map(|(index, panel)| {
                panel_box(index)
                    .h_full()
                    .children(panel.days.iter().map(|day| {
                        let is_today = day.date == today;
                        let (number_color, name_color) = if is_today {
                            (theme::accent_text(), theme::accent_text())
                        } else {
                            (theme::text(), theme::text_soft())
                        };
                        v_flex()
                            .id(SharedString::from(format!(
                                "calendar-day-{index}-{}",
                                day.date
                            )))
                            .heading_reading(joined([
                                panel.whose().unwrap_or_default(),
                                spoken_day(day.date, today),
                            ]))
                            .relative()
                            .flex_1()
                            .min_w_0()
                            .h_full()
                            .justify_center()
                            .px(px(12.))
                            .border_l_1()
                            .border_color(theme::border())
                            .when(is_today, |header| {
                                header.child(
                                    div()
                                        .absolute()
                                        .top_0()
                                        .left_0()
                                        .right_0()
                                        .h(px(TODAY_MARK_HEIGHT))
                                        .bg(theme::accent()),
                                )
                            })
                            .child(
                                div()
                                    .text_size(theme::text_title())
                                    .line_height(px(24.))
                                    .text_color(number_color)
                                    .when(is_today, |number| {
                                        number.font_weight(FontWeight::SEMIBOLD)
                                    })
                                    .child(format::calendar_day_number(day.date)),
                            )
                            .child(
                                div()
                                    .text_size(theme::text_small())
                                    .text_color(name_color)
                                    .truncate()
                                    .child(weekday_name(day.date.weekday(), WeekdayWidth::Full)),
                            )
                    }))
            }))
            .child(self.pinned_gutter(gutter).when_some(
                zone_labels,
                |strip, (secondary_label, local_label)| {
                    let col = base_gutter_width();
                    let zone_cell = |label: String, w: f32| {
                        div().w(px(w)).pr(px(8.)).flex().justify_end().child(
                            div()
                                .max_w_full()
                                .truncate()
                                .text_size(theme::text_caption())
                                .text_color(theme::text_muted())
                                .child(label),
                        )
                    };
                    strip.flex().items_end().pb(px(4.)).child(
                        h_flex()
                            .w_full()
                            .child(zone_cell(secondary_label, gutter - col))
                            .child(zone_cell(local_label, col)),
                    )
                },
            ))
    }

    /// Name of each calendar in its colour, with the X that hides it. A narrow window has no
    /// calendar list to bring one back, so no X either.
    fn panel_titles(&self, panels: &[Panel], compact: bool, gutter: f32) -> impl IntoElement {
        h_flex()
            .relative()
            .h(px(PANEL_TITLE_HEIGHT))
            .flex_none()
            .border_b_1()
            .border_color(theme::border())
            .child(div().w(px(gutter)).flex_none())
            .children(panels.iter().enumerate().map(|(index, panel)| {
                let (state, person) = (self.calendar.clone(), panel.person.clone());
                panel_box(index)
                    .h_full()
                    .items_center()
                    .border_l_1()
                    .border_color(theme::border())
                    .pl(px(12.))
                    .pr(px(6.))
                    .child(
                        read_heading(
                            SharedString::from(format!("calendar-panel-{index}")),
                            panel.title.clone(),
                        )
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .text_size(theme::text_label())
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(panel.color),
                    )
                    .when(panel.loading, |title| {
                        title.child(
                            read_text(
                                SharedString::from(format!("calendar-panel-loading-{index}")),
                                tr("calendar.view.loading"),
                            )
                            .debug_selector(|| PEOPLE_LOADING_TAG.into())
                            .flex_none()
                            .px(px(6.))
                            .text_size(theme::text_small())
                            .text_color(theme::text_muted()),
                        )
                    })
                    .when(!compact, |title| {
                        title.child(
                            Button::new(SharedString::from(format!(
                                "calendar-panel-close-{}",
                                panel.person.as_deref().unwrap_or("own")
                            )))
                            .xsmall()
                            .ghost()
                            .icon(IconName::Close)
                            .tooltip(tr("calendar.view.hide_calendar"))
                            .accessibility_label(joined([
                                tr("calendar.view.hide_calendar"),
                                panel.title.clone(),
                            ]))
                            .on_click(move |_, _, cx| {
                                state.update(cx, |state, cx| match &person {
                                    Some(id) => state.toggle_person_calendar(id, cx),
                                    None => state.hide_own_calendars(cx),
                                })
                            }),
                        )
                    })
            }))
            .child(self.pinned_gutter(gutter))
    }

    /// Covers the space over the hour labels while the calendars scroll sideways under it.
    fn pinned_gutter(&self, gutter: f32) -> Div {
        div()
            .absolute()
            .top_0()
            .left(px(self.panel_offset()))
            .w(px(gutter))
            .h_full()
            .bg(theme::surface())
            .block_mouse_except_scroll()
    }

    /// How far the calendars are scrolled sideways.
    fn panel_offset(&self) -> f32 {
        -f32::from(scroll_offset(&self.panel_scroll).x)
    }

    fn all_day_toggle(&self, cx: &Context<Self>) -> Button {
        let (icon, label) = match self.all_day_open {
            true => (IconName::ChevronUp, "calendar.view.collapse_all_day"),
            false => (IconName::ChevronDown, "calendar.view.expand_all_day"),
        };
        Button::new("calendar-all-day-toggle")
            .debug_selector(|| "calendar-all-day-toggle".into())
            .xsmall()
            .ghost()
            .icon(icon)
            .tooltip(tr(label))
            .accessibility_label(tr(label))
            .on_click(cx.listener(|this, _, _, cx| {
                this.all_day_open = !this.all_day_open;
                cx.notify();
            }))
    }

    fn all_day_row(
        &self,
        panels: &[Panel],
        send_response: bool,
        gutter: f32,
        cx: &Context<Self>,
    ) -> Stateful<Div> {
        // Each all-day event, and each timed one of a day or longer, is one bar over the days it
        // covers. As in Teams, the bar shows no start time here; the month view's bar does.
        let bars: Vec<_> = panels
            .iter()
            .map(|panel| all_day_bars(&panel.days))
            .collect();
        let dragging = self.all_day_drag.as_ref().filter(|drag| drag.moved);
        // First and last column and the line of the dragged bar.
        let dropped: Vec<Option<(usize, usize, usize)>> = panels
            .iter()
            .zip(&bars)
            .map(|(panel, bars)| {
                let drag = dragging.filter(|_| panel.person.is_none())?;
                let first = drag.target?;
                let end = first + chrono::Duration::days(drag.days);
                let covered = |day: &WeekDay| day.date >= first && day.date < end;
                let first = panel.days.iter().position(covered)?;
                let last = panel.days.iter().rposition(covered)?;
                let moving = panel.events.iter().position(|event| *event == drag.event);
                let moving = moving.unwrap_or(usize::MAX);
                Some((first, last, free_all_day_lane(bars, first, last, moving)))
            })
            .collect();
        let lanes = bars
            .iter()
            .map(|bars| all_day_lanes(bars))
            .chain(dropped.iter().flatten().map(|(_, _, lane)| lane + 1))
            .max()
            .unwrap_or(0)
            // An empty row stays, to double-click in.
            .max(1);
        let chip_height = ALL_DAY_HEIGHT - 2. * BLOCK_GAP;
        let pitch = chip_height + BLOCK_GAP;
        let height = BLOCK_GAP + lanes as f32 * pitch;
        let shown = match lanes > ALL_DAY_LINES && !self.all_day_open {
            true => BLOCK_GAP + ALL_DAY_SHOWN * pitch,
            false => height,
        };
        let row_view = cx.entity().downgrade();
        h_flex()
            .id("calendar-all-day-row")
            .relative()
            .flex_none()
            .border_b_1()
            .border_color(theme::border())
            .child(div().w(px(gutter)).flex_none())
            .child(
                div()
                    .id("calendar-all-day-lines")
                    .debug_selector(|| "calendar-all-day-lines".into())
                    .flex_1()
                    .min_w_0()
                    .h(px(shown))
                    .overflow_y_scroll()
                    .restrict_scroll_to_axis()
                    .child(h_flex().w_full().children(
                panels
                    .iter()
                    .zip(&bars)
                    .enumerate()
                    .map(|(index, (panel, bars))| {
                        let Panel {
                            days,
                            events,
                            colors,
                            ..
                        } = panel;
                        let columns = days.len() as f32;
                        let own = panel.person.is_none();
                        let creates = self.creates_meetings(cx);
                        let preview = dragging
                            .zip(dropped[index])
                            .map(|(drag, (first_col, last_col, lane))| {
                                let span = (last_col - first_col + 1) as f32;
                                let look = event_look(&drag.event);
                                    div()
                                        .absolute()
                                        .top(px(BLOCK_GAP + lane as f32 * pitch))
                                        .left(relative(first_col as f32 / columns))
                                        .w(relative(span / columns))
                                        .pl(px(BLOCK_GAP))
                                        .pr(px(FREE_STRIP))
                                        .child(
                                            div()
                                                .h(px(chip_height))
                                                .flex()
                                                .items_center()
                                                .overflow_hidden()
                                                .rounded(px(6.))
                                                .bg(event_fill(look, drag.color))
                                                .opacity(0.85)
                                                .when(look == EventLook::OutOfOffice, |chip| {
                                                    chip.child(hatched_bar(theme::out_of_office()))
                                                })
                                                .child(
                                                    div()
                                                        .flex_1()
                                                        .min_w_0()
                                                        .px(px(6.))
                                                        .text_size(theme::text_small())
                                                        .truncate()
                                                        .child(event_title(&drag.event)),
                                                ),
                                        )
                            });
                        panel_box(index).child(
                            div()
                                .relative()
                                .flex_1()
                                .min_w_0()
                                .h(px(height))
                                .child(h_flex().size_full().children(days.iter().map(|day| {
                                    let (state, date) = (self.state.clone(), day.date);
                                    div()
                                        .id(SharedString::from(format!(
                                            "calendar-all-day-slot-{index}-{date}"
                                        )))
                                        .debug_selector(move || {
                                            format!("calendar-all-day-slot/{index}/{date}")
                                        })
                                        // New meetings go into the user's own calendar.
                                        .when(own && creates, |slot| {
                                            slot.on_mouse_down(
                                                MouseButton::Left,
                                                move |event, window, cx| {
                                                    if event.click_count == 2 {
                                                        open_all_day(
                                                            state.clone(),
                                                            date,
                                                            window,
                                                            cx,
                                                        );
                                                    }
                                                },
                                            )
                                        })
                                        .flex_1()
                                        .min_w_0()
                                        .h_full()
                                        .border_l_1()
                                        .border_color(theme::border())
                                })))
                                .children(bars.iter().filter_map(|bar| {
                                    let event = Rc::new(events.get(bar.event_index)?.clone());
                                    let color = *colors.get(bar.event_index)?;
                                    if own
                                        && dragging.is_some_and(|drag| {
                                            event_key(&drag.event) == event_key(&event)
                                        })
                                    {
                                        return None;
                                    }
                                    let look = event_look(&event);
                                    let subject_tag = format!("calendar-event/{}", event.subject);
                                    let tooltip = (self.event_drag.is_none()
                                        && self.all_day_drag.is_none())
                                    .then(|| event_tooltip(&event));
                                    let open_state = self.calendar.clone();
                                    let click_view = row_view.clone();
                                    let press_view = row_view.clone();
                                    let press_event = CalendarEvent::clone(&event);
                                    let (menu_state, menu_event) =
                                        (self.calendar.clone(), CalendarEvent::clone(&event));
                                    // Day-qualified id: a multi-day event has one bar per week.
                                    let id = SharedString::from(format!(
                                        "calendar-all-day-{}-{}",
                                        event_id(events, bar.event_index),
                                        days.get(bar.first)?.date
                                    ));
                                    Some(
                                        div()
                                            .absolute()
                                            .top(px(BLOCK_GAP + bar.lane as f32 * pitch))
                                            .left(relative(bar.first as f32 / columns))
                                            .w(relative(
                                                (bar.last - bar.first + 1) as f32 / columns,
                                            ))
                                            .pl(px(BLOCK_GAP))
                                            .pr(px(if own { FREE_STRIP } else { BLOCK_GAP }))
                                            .child(
                                                div()
                                                    .id(id)
                                                    .block_mouse_except_scroll()
                                                    .debug_selector(move || subject_tag)
                                                    .h(px(chip_height))
                                                    .flex()
                                                    .items_center()
                                                    .overflow_hidden()
                                                    .rounded(px(6.))
                                                    .bg(event_fill(look, color))
                                                    .cursor_pointer()
                                                    .when(look == EventLook::OutOfOffice, |chip| {
                                                        chip.child(hatched_bar(
                                                            theme::out_of_office(),
                                                        ))
                                                    })
                                                    .child(
                                                        div()
                                                            .flex_1()
                                                            .min_w_0()
                                                            .px(px(6.))
                                                            .text_size(theme::text_small())
                                                            .truncate()
                                                            .child(event_title(&event)),
                                                    )
                                                    .child(SpokenEvent {
                                                        id: "spoken".into(),
                                                        calendar: self.calendar.clone(),
                                                        event: event.clone(),
                                                        whose: panel.whose(),
                                                    })
                                                    .when_some(tooltip, |chip, tooltip| {
                                                        chip.tooltip(tooltip)
                                                    })
                                                    .on_mouse_down(
                                                        MouseButton::Left,
                                                        move |press: &MouseDownEvent,
                                                              window,
                                                              cx| {
                                                            press_view
                                                                .update(cx, |view, cx| {
                                                                    view.dragged = false;
                                                                    if own
                                                                        && view
                                                                            .calendar
                                                                            .read(cx)
                                                                            .can_move_event(&press_event)
                                                                    {
                                                                        window.focus(
                                                                            &view.grid_focus,
                                                                            cx,
                                                                        );
                                                                        view.press_all_day_event(
                                                                            press_event.clone(),
                                                                            color,
                                                                            press.position,
                                                                            cx,
                                                                        );
                                                                    }
                                                                })
                                                                .ok();
                                                        },
                                                    )
                                                    .on_click(move |_, window, cx| {
                                                        if click_view
                                                            .read_with(cx, |view, _| view.dragged)
                                                            .unwrap_or(false)
                                                        {
                                                            return;
                                                        }
                                                        open_calendar_event(
                                                            open_state.clone(),
                                                            CalendarEvent::clone(&event),
                                                            window,
                                                            cx,
                                                        );
                                                    })
                                                    .context_menu(move |menu, window, cx| {
                                                        event_menu(
                                                            menu,
                                                            &menu_state,
                                                            &menu_event,
                                                            send_response,
                                                            window,
                                                            cx,
                                                        )
                                                    }),
                                            ),
                                    )
                                }))
                                .children(preview),
                        )
                    }),
            )))
            .child(
                self.pinned_gutter(gutter)
                    .flex()
                    .justify_center()
                    .pt(px(BLOCK_GAP))
                    .when(lanes > ALL_DAY_LINES, |gutter| {
                        gutter.child(self.all_day_toggle(cx))
                    }),
            )
            .on_mouse_up(MouseButton::Left, {
                let view = row_view.clone();
                move |event: &MouseUpEvent, window, cx| {
                    view.update(cx, |view, cx| view.end_drag(event.position, window, cx))
                        .ok();
                }
            })
            .on_mouse_up_out(MouseButton::Left, {
                let view = row_view;
                move |event: &MouseUpEvent, window, cx| {
                    view.update(cx, |view, cx| view.end_drag(event.position, window, cx))
                        .ok();
                }
            })
    }

    fn event_block(
        &self,
        block: &WeekBlock,
        event: &CalendarEvent,
        event_id: String,
        color: Hsla,
        day: NaiveDate,
        send_response: bool,
        whose: Option<String>,
        cx: &Context<Self>,
    ) -> impl IntoElement + use<> {
        let movable = whose.is_none() && self.calendar.read(cx).can_move_event(event);
        let (drag_event, view) = (event.clone(), cx.entity().downgrade());
        let resize_event = event.clone();
        let top = block.start_minute as f32 / 60. * self.hour_height;
        let height = ((block.end_minute - block.start_minute) as f32 / 60. * self.hour_height
            - BLOCK_GAP)
            .max(14.);
        let width = 1. / block.lanes as f32;
        let compact = height < 36.;
        let small = height < SMALL_TITLE_HEIGHT;
        let title_size = if small { 10. } else { 12. };
        let title_line = if small { 14. } else { 16. };
        let pad_y = if compact { 1. } else { 3. };
        // Title and organizer flow as one text; tall blocks wrap it over more lines.
        let lines = (((height - pad_y * 2.) / title_line).floor() as usize).clamp(1, 8);
        let look = event_look(event);
        let in_meeting = (event.thread_id.as_deref())
            .is_some_and(|thread_id| self.state.read(cx).is_in_meeting_of(thread_id));
        // Skip on tiny blocks — the button would crush the title.
        let can_join = !compact
            && event.online
            && !event.cancelled
            && event.join_url.is_some()
            && (join_time_is_now(event, Utc::now()) || in_meeting);
        let open_state = self.calendar.clone();
        let open_event = Rc::new(event.clone());
        let (menu_state, menu_event) = (self.calendar.clone(), event.clone());
        let (join_state, join_url, subject) = (
            self.state.clone(),
            event.join_url.clone(),
            event.subject.clone(),
        );
        let (title_color, detail_color) = match look {
            EventLook::Busy | EventLook::OutOfOffice => (theme::text(), theme::text_soft()),
            EventLook::Free | EventLook::Tentative => (theme::text_soft(), theme::text_muted()),
        };
        // Day-qualified id: overnight / multi-day spans reuse object_id per column.
        let subject_tag = format!("calendar-event/{}", event.subject);
        let tooltip = self.event_drag.is_none().then(|| event_tooltip(event));
        div()
            .id(SharedString::from(format!(
                "calendar-event-{event_id}-{day}"
            )))
            .debug_selector(move || subject_tag)
            // Presses on a meeting must not reach the empty-slot layer under it.
            .block_mouse_except_scroll()
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |view, press: &MouseDownEvent, window, cx| {
                    view.dragged = false;
                    // The bottom edge's listener runs first and may have started a resize.
                    let resizing = view.event_drag.as_ref().is_some_and(|drag| drag.resize);
                    if movable && !resizing {
                        // So Escape reaches the grid.
                        window.focus(&view.grid_focus, cx);
                        view.press_event(drag_event.clone(), color, press.position, false, cx);
                    }
                }),
            )
            .absolute()
            .top(px(top))
            .h(px(height))
            .left(relative(width * block.lane as f32))
            .w(relative(width))
            .px(px(BLOCK_GAP))
            // Before Join, which is read after it and lies over it.
            .child(SpokenEvent {
                id: "spoken".into(),
                calendar: self.calendar.clone(),
                event: open_event.clone(),
                whose,
            })
            .child(
                h_flex()
                    .size_full()
                    .items_start()
                    .overflow_hidden()
                    .rounded(px(6.))
                    .bg(event_fill(look, color))
                    .when(event.cancelled, |block| block.opacity(0.6))
                    .cursor_pointer()
                    .children(status_bar(look, color))
                    .child(
                        // What does not fit beside the title goes to a second row, out of sight.
                        h_flex()
                            .flex_1()
                            .min_w_0()
                            .h_full()
                            .flex_wrap()
                            .items_start()
                            .overflow_hidden()
                            .child(
                                div()
                                    .flex_grow(1.)
                                    .flex_shrink(1.)
                                    .flex_basis(px(TITLE_ROOM))
                                    .min_w_0()
                                    .pl(px(5.))
                                    .pr(px(4.))
                                    .h_full()
                                    .py(px(pad_y))
                                    .overflow_hidden()
                                    .text_size(px(title_size))
                                    .line_height(px(title_line))
                                    .text_color(detail_color)
                                    .line_clamp(lines)
                                    .text_ellipsis()
                                    .child(title_and_organizer(event, title_color)),
                            )
                            .when(event.series, |block| {
                                block.child(
                                    div().flex_none().pt(px(pad_y + 1.)).pr(px(4.)).child(icon(
                                        IconName::Repeat,
                                        12.,
                                        detail_color,
                                    )),
                                )
                            })
                            .when(can_join, |block| {
                                block.child(
                                    div()
                                        .flex_none()
                                        .pr(px(4.))
                                        .pt(px(3.))
                                        // A press on Join does not pick the meeting up.
                                        .on_mouse_down(MouseButton::Left, |_, _, cx| {
                                            cx.stop_propagation()
                                        })
                                        .child(
                                            Button::new(SharedString::from(format!(
                                                "calendar-join-{event_id}-{day}"
                                            )))
                                            .xsmall()
                                            .primary()
                                            .label(tr("common.join"))
                                            .accessibility_label(joined([
                                                tr("common.join"),
                                                event.subject.clone(),
                                            ]))
                                            // A narrow block has no room to click it in.
                                            .on_press(move |_, _, cx| {
                                                cx.stop_propagation();
                                                join_state.update(cx, |state, cx| {
                                                    state.join_calendar_meeting(
                                                        join_url.as_deref(),
                                                        &subject,
                                                        cx,
                                                    )
                                                });
                                            }),
                                        ),
                                )
                            }),
                    ),
            )
            .when_some(tooltip, |block, tooltip| block.tooltip(tooltip))
            .when(movable, |block| {
                block.child(
                    div()
                        .absolute()
                        .bottom_0()
                        .left(px(BLOCK_GAP))
                        .right(px(BLOCK_GAP))
                        .h(px(RESIZE_EDGE_HEIGHT))
                        .cursor_ns_resize()
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |view, press: &MouseDownEvent, window, cx| {
                                window.focus(&view.grid_focus, cx);
                                let event = resize_event.clone();
                                view.press_event(event, color, press.position, true, cx);
                            }),
                        ),
                )
            })
            .on_click(move |_, window, cx| {
                if view.read_with(cx, |view, _| view.dragged).unwrap_or(false) {
                    return;
                }
                let event = CalendarEvent::clone(&open_event);
                open_calendar_event(open_state.clone(), event, window, cx);
            })
            .context_menu(move |menu, window, cx| {
                event_menu(menu, &menu_state, &menu_event, send_response, window, cx)
            })
    }

    #[allow(clippy::too_many_arguments)]
    fn grid(
        &self,
        panels: &[Panel],
        layout: &WeekLayout,
        work_minutes: (i64, i64),
        today: NaiveDate,
        now: DateTime<Utc>,
        send_response: bool,
        gutter: f32,
        secondary_hours: Option<Vec<String>>,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let row = self.hour_height;
        let steps = self.steps_per_hour;
        let total_height = 24. * row;
        let twelve_hour = format::twelve_hour_clock();
        let now_minute = {
            let local = now.with_timezone(&Local);
            local.hour() * 60 + local.minute()
        };
        let now_top = now_minute as f32 / 60. * row;
        let today_shown = panels
            .iter()
            .any(|panel| panel.days.iter().any(|day| day.date == today));
        let minute_y = |minute: i64| minute as f32 / 60. * row;
        let selection = self.slot_selection;
        let dragging =
            self.slot_drag.is_some() || self.event_drag.is_some() || self.all_day_drag.is_some();
        let drag = self.event_drag.as_ref().filter(|drag| drag.moved);
        div()
            .id("calendar-grid")
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .restrict_scroll_to_axis()
            .track_scroll(&self.scroll)
            .track_focus(&self.grid_focus)
            .on_key_down(cx.listener(|view, event: &KeyDownEvent, _, cx| {
                if event.keystroke.key != "escape" {
                    return;
                }
                if view.cancel_event_drag(cx) || view.cancel_all_day_drag(cx) {
                    cx.stop_propagation();
                } else if view.slot_selection.is_some() {
                    view.clear_slot_selection(cx);
                    cx.stop_propagation();
                }
            }))
            .on_scroll_wheel(cx.listener(Self::on_grid_scroll_wheel))
            // Inside the grid, or outside it and over meetings (whose hitboxes block
            // the grid's): either way a left release ends the drag.
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|view, event: &MouseUpEvent, window, cx| {
                    view.end_drag(event.position, window, cx)
                }),
            )
            .on_mouse_up_out(
                MouseButton::Left,
                cx.listener(|view, event: &MouseUpEvent, window, cx| {
                    view.end_drag(event.position, window, cx)
                }),
            )
            .when(dragging, |grid| grid.child(self.slot_drag_listener(cx)))
            .child(
                h_flex()
                    .relative()
                    .h(px(total_height))
                    .w_full()
                    .child(div().w(px(gutter)).flex_none())
                    .children(panels.iter().enumerate().map(|(index, panel)| {
                        let own = panel.person.is_none();
                        let creates = self.creates_meetings(cx);
                        panel_box(index)
                            .h_full()
                            .children(panel.days.iter().map(|day| {
                                let work_day = layout.is_work_day(day.date.weekday());
                                let (work_start, work_end) = work_minutes;
                                let shade = |top: f32, height: f32| {
                                    div()
                                        .absolute()
                                        .top(px(top))
                                        .left_0()
                                        .right_0()
                                        .h(px(height))
                                        .bg(theme::background().opacity(OFF_HOURS_OPACITY))
                                };
                                let shading = if work_day {
                                    vec![
                                        shade(0., minute_y(work_start)),
                                        shade(
                                            minute_y(work_end),
                                            total_height - minute_y(work_end),
                                        ),
                                    ]
                                } else {
                                    vec![shade(0., total_height)]
                                };
                                div()
                                    .id(SharedString::from(format!(
                                        "calendar-column-{index}-{}",
                                        day.date
                                    )))
                                    .group_named(joined([
                                        panel.whose().unwrap_or_default(),
                                        spoken_day(day.date, today),
                                    ]))
                                    .relative()
                                    .flex_1()
                                    .min_w_0()
                                    .h_full()
                                    .border_l_1()
                                    .border_color(theme::border())
                                    // New meetings go into the user's own calendar.
                                    .when(own && creates, |column| {
                                        column
                                            .child(record_column(&self.day_columns, day.date))
                                            .child(self.slot_layer(day.date, cx))
                                    })
                                    .children(shading)
                                    .children((1..24 * steps).map(|step| {
                                        let line = div()
                                            .absolute()
                                            .top(px(step as f32 * row / steps as f32))
                                            .left_0()
                                            .right_0()
                                            .h(px(1.));
                                        if step % steps == 0 {
                                            line.bg(theme::border())
                                        } else {
                                            line.bg(theme::border().opacity(MINOR_LINE_OPACITY))
                                        }
                                    }))
                                    .children(
                                        selection
                                            .filter(|selection| own && selection.date == day.date)
                                            .map(|selection| {
                                                self.selection_block(&selection, gutter)
                                            }),
                                    )
                                    .child(
                                        div()
                                            .absolute()
                                            .top_0()
                                            .bottom_0()
                                            .left_0()
                                            .right(px(if own { FREE_STRIP } else { 0. }))
                                            .children(
                                                day.blocks
                                                    .iter()
                                                    // The dragged meeting is drawn under the pointer.
                                                    .filter(|block| {
                                                        !(own
                                                            && drag.is_some_and(|drag| {
                                                                let event = &panel.events
                                                                    [block.event_index];
                                                                event_key(&drag.event)
                                                                    == event_key(event)
                                                            }))
                                                    })
                                                    .map(|block| {
                                                        self.event_block(
                                                            block,
                                                            &panel.events[block.event_index],
                                                            event_id(
                                                                &panel.events,
                                                                block.event_index,
                                                            ),
                                                            panel.colors[block.event_index],
                                                            day.date,
                                                            send_response,
                                                            panel.whose(),
                                                            cx,
                                                        )
                                                    }),
                                            )
                                            .children(
                                                drag.filter(|drag| {
                                                    // Outside the columns the meeting waits where it was.
                                                    own && drag.target.unwrap_or(drag.origin()).0
                                                        == day.date
                                                })
                                                .map(|drag| {
                                                    let minute =
                                                        drag.target.unwrap_or(drag.origin()).1;
                                                    let block = WeekBlock {
                                                        event_index: 0,
                                                        start_minute: minute,
                                                        end_minute: minute + drag.minutes,
                                                        lane: 0,
                                                        lanes: 1,
                                                    };
                                                    self.event_block(
                                                        &block,
                                                        &drag.event,
                                                        event_key(&drag.event),
                                                        drag.color,
                                                        day.date,
                                                        send_response,
                                                        panel.whose(),
                                                        cx,
                                                    )
                                                }),
                                            ),
                                    )
                                    .when(today_shown && day.date != today, |column| {
                                        column.child(
                                            div()
                                                .absolute()
                                                .top(px(now_top))
                                                .left_0()
                                                .right_0()
                                                .h(px(1.))
                                                .bg(theme::accent().opacity(NOW_ELSEWHERE_OPACITY)),
                                        )
                                    })
                                    .when(day.date == today, |column| {
                                        column
                                            .child(
                                                div()
                                                    .absolute()
                                                    .top(px(now_top - 1.))
                                                    .left_0()
                                                    .right_0()
                                                    .h(px(2.))
                                                    .bg(theme::accent()),
                                            )
                                            .child(
                                                div()
                                                    .absolute()
                                                    .top(px(now_top - NOW_DOT_SIZE / 2.))
                                                    .left_0()
                                                    .size(px(NOW_DOT_SIZE))
                                                    .rounded_full()
                                                    .bg(theme::accent()),
                                            )
                                    })
                            }))
                    }))
                    .child(self.pinned_gutter(gutter).map(|strip| {
                        let hour_cell = |text: Option<String>, w: f32| {
                            div()
                                .w(px(w))
                                .h(px(row))
                                .pt(px(2.))
                                .pr(px(8.))
                                .flex()
                                .justify_end()
                                .text_size(theme::text_caption())
                                .text_color(theme::text_muted())
                                .children(text)
                        };
                        let col = base_gutter_width();
                        if let Some(sec_hours) = secondary_hours {
                            let sec_col = gutter - col;
                            strip.child(
                                h_flex()
                                    .w_full()
                                    .child(v_flex().w(px(sec_col)).children((0..24).map(|hour| {
                                        let label = (hour > 0)
                                            .then(|| sec_hours.get(hour as usize).cloned())
                                            .flatten();
                                        hour_cell(label, sec_col)
                                    })))
                                    .child(v_flex().w(px(col)).children((0..24).map(|hour| {
                                        let label =
                                            (hour > 0).then(|| hour_label(hour, twelve_hour));
                                        hour_cell(label, col)
                                    }))),
                            )
                        } else {
                            strip.children((0..24).map(|hour| {
                                let label = (hour > 0).then(|| hour_label(hour, twelve_hour));
                                hour_cell(label, col)
                            }))
                        }
                    })),
            )
    }
}

fn record_column(
    columns: &Rc<RefCell<Vec<(NaiveDate, Bounds<Pixels>)>>>,
    date: NaiveDate,
) -> impl IntoElement {
    let columns = columns.clone();
    canvas(
        move |bounds, _, _| columns.borrow_mut().push((date, bounds)),
        |_, _, _, _| {},
    )
    .absolute()
    .size_full()
}

fn moved_to(event: &CalendarEvent, start: DateTime<Utc>, end: DateTime<Utc>) -> String {
    if event.all_day {
        let day_label = format::weekday_date_year_label;
        let first = start.date_naive();
        let last = (end.date_naive() - chrono::Duration::days(1)).max(first);
        let all_day = tr("calendar.peek.all_day");
        return if last > first {
            format!("{all_day} · {} - {}", day_label(first), day_label(last))
        } else {
            format!("{all_day} · {}", day_label(first))
        };
    }
    let local = |moment: DateTime<Utc>| moment.with_timezone(&Local);
    let (from, to) = (local(start), local(end));
    format!(
        "{}, {} - {}",
        format::weekday_date_label(from.date_naive()),
        format::clock_label(&from),
        format::clock_label(&to)
    )
}

fn is_occurrence(event: &CalendarEvent) -> bool {
    event.series || event.series_master_id.is_some()
}

/// Outlook tells everybody who is invited about the new time. The Teams calendar lists a meeting
/// without its people, so any online meeting counts.
fn invites_others(event: &CalendarEvent) -> bool {
    event.online || !event.attendees.is_empty() || event.response_counts.is_some()
}

/// A slip of the mouse must not tell others about a new time. An occurrence of a series moves alone
/// or, when it is moved within its day, with the whole series.
fn ask_what_to_move(
    calendar: Entity<CalendarState>,
    event: CalendarEvent,
    start: DateTime<Utc>,
    end: DateTime<Utc>,
    window: &mut Window,
    cx: &mut App,
) {
    window.open_alert_dialog(cx, move |alert, _, _| {
        let choice = |id: &'static str, label: &str, series: bool| {
            let (calendar, event) = (calendar.clone(), event.clone());
            Button::new(id)
                .label(tr(label))
                .on_click(move |_, window, cx| {
                    calendar.update(cx, |state, cx| {
                        state.move_calendar_event(&event, start, end, series, cx)
                    });
                    window.close_dialog(cx);
                })
        };
        let cancel = Button::new("calendar-move-cancel")
            .label(tr("common.cancel"))
            .on_click(|_, window, cx| window.close_dialog(cx));
        let series = can_move_series(&event, start, end)
            .then(|| choice("calendar-move-series", "calendar.peek.entire_series", true));
        let label = if is_occurrence(&event) {
            "calendar.peek.this_occurrence"
        } else {
            "calls.meeting.send_update"
        };
        let occurrence = choice("calendar-move-occurrence", label, false).primary();
        let title = event_title(&event);
        let name = match title.is_empty() {
            true => tr("calendar.peek.no_title"),
            false => title.clone(),
        };
        alert
            .accessibility_label(name)
            .title(title)
            .description(moved_to(&event, start, end))
            .footer(
                DialogFooter::new()
                    .child(cancel)
                    .children(series)
                    .child(occurrence),
            )
            .on_ok(|_, _, _| false)
    });
}

/// One calendar's share of a row; every row uses it, so the columns line up.
fn panel_box(index: usize) -> Div {
    h_flex()
        .flex_1()
        .min_w_0()
        .when(index > 0, |panel| panel.ml(px(PANEL_GAP)))
}

/// Width of one column of hour labels.
fn base_gutter_width() -> f32 {
    if format::twelve_hour_clock() && format::writes_units() {
        UNIT_GUTTER_WIDTH
    } else {
        GUTTER_WIDTH
    }
}

/// Width of the time strip on the left of the day/week grid.
fn gutter_width_for(two_zones: bool, fractional_12h: bool) -> f32 {
    if !two_zones {
        return base_gutter_width();
    }
    let sec_col = if fractional_12h {
        UNIT_GUTTER_WIDTH
    } else {
        base_gutter_width()
    };
    base_gutter_width() + sec_col
}

/// The form times of a picked block, shortened as Teams web shortens a meeting made from the grid
/// (Outlook's "end meetings early"). The form ends a block that runs to midnight at 23:59, so a
/// late start can leave no time: the block is then kept as picked.
fn shortened_form<Tz: chrono::TimeZone + Copy>(
    picked: SlotSelection,
    shorten: ShortenEvents,
    zone: Tz,
) -> FormTimes {
    let (start_minute, end_minute) = shorten.apply(picked.start_minute, picked.end_minute);
    let shortened = SlotSelection {
        start_minute,
        end_minute,
        ..picked
    }
    .form_times(zone);
    let full = picked.form_times(zone);
    // Times a daylight saving switch skips move to when the clock resumes, which can leave the
    // shortened block longer than the picked one: the picked times then.
    let within = shortened.start >= full.start && shortened.end <= full.end;
    if shortened.end > shortened.start && within {
        shortened
    } else {
        full
    }
}

fn record_in_sight(in_sight: &Rc<Cell<bool>>, gutter: f32) -> impl IntoElement {
    let in_sight = in_sight.clone();
    canvas(
        move |bounds, window, _| {
            let mut visible = window.content_mask().bounds;
            // The hour labels cover the start of the grid while the calendars scroll sideways.
            if !mirrored() {
                visible.origin.x += px(gutter);
            }
            visible.size.width -= px(gutter);
            in_sight.set(!visible.intersect(&bounds).is_empty());
        },
        |_, _, _, _| {},
    )
    .absolute()
    .size_full()
}

/// New meeting at the block picked on the grid, or at the next half hour without one.
fn new_meeting_from_grid(
    view: &WeakEntity<CalendarView>,
    state: Entity<AppState>,
    window: &mut Window,
    cx: &mut App,
) {
    let picked = view
        .update(cx, |view, cx| view.take_slot_selection(cx))
        .ok()
        .flatten();
    open_new_meeting_with_selection(picked, state, window, cx);
}

fn open_new_meeting_with_selection(
    picked: Option<SlotSelection>,
    state: Entity<AppState>,
    window: &mut Window,
    cx: &mut App,
) {
    match picked {
        Some(picked) => open_meeting_for(state, picked, window, cx),
        None => open_new_meeting(state, window, cx),
    }
}

/// New meeting over the whole of a day picked in the all-day row.
fn open_all_day(state: Entity<AppState>, date: NaiveDate, window: &mut Window, cx: &mut App) {
    let start = SlotSelection::starting_at(date, MORNING_HOUR * 60, DEFAULT_LENGTH_MINUTES);
    let shorten = calendar(&state, cx).read(cx).shorten_events;
    let form = shortened_form(start, shorten, Local);
    open_new_all_day_meeting(state, form.date, (form.start, form.end), window, cx);
}

/// New meeting on the morning of `date`.
pub(super) fn open_meeting_on(
    state: Entity<AppState>,
    date: NaiveDate,
    window: &mut Window,
    cx: &mut App,
) {
    let morning = SlotSelection::starting_at(date, MORNING_HOUR * 60, DEFAULT_LENGTH_MINUTES);
    open_meeting_for(state, morning, window, cx);
}

/// New meeting for a block picked on the grid.
fn open_meeting_for(
    state: Entity<AppState>,
    picked: SlotSelection,
    window: &mut Window,
    cx: &mut App,
) {
    let shorten = calendar(&state, cx).read(cx).shorten_events;
    let form = shortened_form(picked, shorten, Local);
    open_new_meeting_at(state, form.date, form.start, form.end, window, cx);
}

/// Loading line and one notice per failed source, under the calendar header.
fn load_notices(
    state: &Entity<CalendarState>,
    failures: &[CalendarLoadFailure],
    loading: bool,
) -> Vec<Div> {
    let mut rows = Vec::new();
    if loading {
        rows.push(loading_line(tr("calendar.view.loading")));
    }
    for failure in failures {
        let action = state.clone();
        let sign_in = failure.sign_in;
        let mut args = std::collections::HashMap::new();
        args.insert("source".to_owned(), failure.source.label().to_owned());
        let label = if sign_in {
            tr("auth.sign_in")
        } else {
            tr("common.retry")
        };
        rows.push(failure_notice(
            crate::i18n::tr_args("calendar.view.source_failed", &args),
            Button::new(SharedString::from(format!(
                "calendar-retry-{}",
                failure.source.label()
            )))
            .label(label)
            .tooltip(failure.message.clone())
            .on_click(move |_, _, cx| {
                action.update(cx, |state, cx| {
                    if sign_in {
                        state.connect_google_calendar(cx);
                    } else {
                        state.retry_calendar_week(cx);
                    }
                })
            }),
        ));
    }
    rows
}

fn loading_line(text: String) -> Div {
    h_flex()
        .flex_none()
        .px(px(16.))
        .pb(px(6.))
        .text_size(theme::text_small())
        .text_color(theme::text_muted())
        .child(
            read_text(SharedString::from(text.clone()), text)
                .min_w_0()
                .truncate(),
        )
}

/// Whose entries are on their way, for one grid without the list pane: neither a title nor a
/// row marks them there.
fn people_loading(people: &PeopleCalendars) -> Option<Div> {
    let names: Vec<&str> = people
        .selected()
        .filter(|person| people.loading(&person.id))
        .map(|person| person.name.as_str())
        .collect();
    (!names.is_empty()).then(|| {
        loading_line(format!(
            "{}: {}",
            names.join(", "),
            tr("calendar.view.loading")
        ))
        .debug_selector(|| PEOPLE_LOADING_TAG.into())
    })
}

fn failure_notice(message: String, button: Button) -> Div {
    h_flex()
        .flex_none()
        .mx(px(16.))
        .mb(px(6.))
        .px(px(12.))
        .py(px(6.))
        .gap(px(12.))
        .items_center()
        .rounded(px(6.))
        .bg(theme::red_tint())
        .text_size(theme::text_label())
        .text_color(theme::text())
        .child(
            read_news(SharedString::from(message.clone()), message)
                .flex_1()
                .min_w_0()
                .truncate(),
        )
        .child(button.xsmall().outline())
}

/// What did not load of the people's calendars. The list pane marks it; without the pane, a
/// person whose entries are missing would look free.
fn people_notice(calendar: &Entity<CalendarState>, people: &PeopleCalendars) -> Option<Div> {
    let mut missing: Vec<String> = people
        .selected()
        .filter(|person| people.week(&person.id).is_some_and(|week| week.failed))
        .map(|person| person.name.clone())
        .collect();
    if people.list_failed {
        missing.insert(0, tr("calendar.view.people_calendars"));
    }
    if missing.is_empty() {
        return None;
    }
    let source = std::collections::HashMap::from([("source".to_owned(), missing.join(", "))]);
    let calendar = calendar.clone();
    let notice = failure_notice(
        crate::i18n::tr_args("calendar.view.source_failed", &source),
        Button::new("calendar-retry-people")
            .label(tr("common.retry"))
            .on_click(move |_, _, cx| {
                calendar.update(cx, |state, cx| state.retry_calendar_week(cx))
            }),
    );
    Some(notice.debug_selector(|| PEOPLE_NOTICE_TAG.into()))
}

/// A sideways turn does not count, nor a touch that only stops a running scroll.
fn scrolls_time(delta: Point<Pixels>) -> bool {
    delta != Point::default() && delta.y.abs() >= delta.x.abs()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum MenuEntry {
    Open,
    Duplicate,
    Chat,
    Join,
    CopyJoinInfo,
    Forward,
    Delete,
    Answer,
    ShowAs,
    Categorize,
}

/// The entries of the right-click menu in the order of Teams web, one list per section.
/// Each one is there when the event details offer it.
fn menu_sections(event: &CalendarEvent, read_only: bool, categories: bool) -> Vec<Vec<MenuEntry>> {
    let writable = !event.source.is_read_only();
    let own_copy = can_change_own_copy(event) && !read_only;
    let online = event.online && event.join_url.is_some();
    let duplicate = writable && !read_only;
    [
        vec![(MenuEntry::Open, true), (MenuEntry::Duplicate, duplicate)],
        vec![
            (MenuEntry::Chat, event.thread_id.is_some()),
            (MenuEntry::Join, online && !event.cancelled),
            (MenuEntry::CopyJoinInfo, online),
            (MenuEntry::Forward, can_forward(event)),
        ],
        vec![(MenuEntry::Delete, writable && !read_only)],
        vec![(MenuEntry::Answer, can_answer(event))],
        vec![
            (MenuEntry::ShowAs, own_copy),
            (MenuEntry::Categorize, own_copy && categories),
        ],
    ]
    .into_iter()
    .map(|section| {
        section
            .into_iter()
            .filter_map(|(entry, offered)| offered.then_some(entry))
            .collect::<Vec<_>>()
    })
    .filter(|section| !section.is_empty())
    .collect()
}

pub(super) fn event_menu(
    menu: PopupMenu,
    state: &Entity<CalendarState>,
    event: &CalendarEvent,
    send_response: bool,
    window: &mut Window,
    cx: &mut Context<PopupMenu>,
) -> PopupMenu {
    let calendar = state.read(cx);
    let Some(app) = calendar.app() else {
        return menu;
    };
    let categories = category_choices(&calendar.category_presets, &event.categories);
    let busy = calendar
        .calendar_changes_in_flight
        .contains(&event.object_id);
    let sections = menu_sections(event, calendar.is_read_only(), !categories.is_empty());
    let mut menu = menu;
    for (index, section) in sections.into_iter().enumerate() {
        if index > 0 {
            menu = menu.separator();
        }
        for entry in section {
            menu = match entry {
                MenuEntry::Open => menu.item(open_item(state, event)),
                MenuEntry::Duplicate => menu.item(duplicate_item(state, &app, event)),
                MenuEntry::Chat => menu.item(chat_item(state, event)),
                MenuEntry::Join => menu.item(join_item(state, event)),
                MenuEntry::CopyJoinInfo => menu.item(copy_join_info_item(app.clone(), event)),
                MenuEntry::Forward => forward_entry(menu, &app, event, window, cx),
                MenuEntry::Delete => menu.item(delete_item(state, event)),
                MenuEntry::Answer => {
                    rsvp_menu(menu, state, &event.object_id, event.response, send_response)
                }
                MenuEntry::ShowAs => show_as_entry(menu, state, event, busy, window, cx),
                MenuEntry::Categorize => {
                    categorize_entry(menu, state, event, categories.clone(), busy, window, cx)
                }
            };
        }
    }
    menu
}

fn open_item(state: &Entity<CalendarState>, event: &CalendarEvent) -> PopupMenuItem {
    let (state, event) = (state.clone(), event.clone());
    PopupMenuItem::new(tr("common.open"))
        .icon(IconName::ExternalLink)
        .on_click(move |_, window, cx| {
            open_calendar_event(state.clone(), event.clone(), window, cx);
        })
}

fn join_item(state: &Entity<CalendarState>, event: &CalendarEvent) -> PopupMenuItem {
    let (state, event) = (state.clone(), event.clone());
    PopupMenuItem::new(tr("common.join"))
        .icon(IconName::Video)
        .on_click(move |_, _, cx| {
            state.update(cx, |state, cx| {
                state.join_calendar_meeting(event.join_url.as_deref(), &event.subject, cx)
            })
        })
}

fn copy_join_info_item(app: Entity<AppState>, event: &CalendarEvent) -> PopupMenuItem {
    let link = event.join_url.as_deref().unwrap_or_default();
    let info = join_info_text(link, event.dial_in.as_ref());
    copy_join_info_entry(app, info)
}

/// The menu is gone after the press, so a notice tells that the text was copied.
pub(super) fn copy_join_info_entry(app: Entity<AppState>, info: String) -> PopupMenuItem {
    PopupMenuItem::new(tr("calendar.view.copy_join_info"))
        .icon(IconName::Copy)
        .on_click(move |_, _, cx| {
            cx.write_to_clipboard(ClipboardItem::new_string(info.clone()));
            app.update(cx, |state, cx| {
                state.raise_notice(tr("calls.meeting_info.copied"), None, cx)
            });
        })
}

fn chat_item(state: &Entity<CalendarState>, event: &CalendarEvent) -> PopupMenuItem {
    let (state, thread_id) = (state.clone(), event.thread_id.clone());
    PopupMenuItem::new(tr("calendar.view.chat_with_participants"))
        .icon(IconName::MessageSquare)
        .on_click(move |_, _, cx| {
            state.update(cx, |state, cx| {
                state.open_meeting_chat(thread_id.as_deref(), cx)
            })
        })
}

/// The grid can lack the text and the people of an event, so the copy waits for them.
fn duplicate_item(
    state: &Entity<CalendarState>,
    app: &Entity<AppState>,
    event: &CalendarEvent,
) -> PopupMenuItem {
    let (state, app, event) = (state.clone(), app.clone(), event.clone());
    PopupMenuItem::new(tr("calendar.actions.duplicate"))
        .icon(IconName::Copy)
        .on_click(move |_, window, cx| {
            let loaded = state.update(cx, |state, cx| {
                state.enrich_calendar_event(&event.object_id, cx)
            });
            let (state, app, event) = (state.clone(), app.clone(), event.clone());
            window
                .spawn(cx, async move |cx| {
                    loaded.await;
                    cx.update(|window, cx| {
                        let event = known_details(&event, &state, &app, cx);
                        let me = app.read(cx).directory.me.as_ref();
                        let me = me.map(|me| me.display_name.as_str());
                        let copy = duplicate_copy(&event, me);
                        open_meeting_copy(app, copy, window, cx);
                    })
                    .ok();
                })
                .detach();
        })
}

fn forward_entry(
    menu: PopupMenu,
    app: &Entity<AppState>,
    event: &CalendarEvent,
    window: &mut Window,
    cx: &mut Context<PopupMenu>,
) -> PopupMenu {
    let forward = {
        let (app, event) = (app.clone(), event.clone());
        move |label: &str, series: bool| {
            let (app, event) = (app.clone(), event.clone());
            PopupMenuItem::new(tr(label)).on_click(move |_, window, cx| {
                open_forward_meeting(app.clone(), event.clone(), series, window, cx);
            })
        }
    };
    if event.series_master_id.is_none() {
        return menu.item(forward("calendar.peek.forward", false).icon(IconName::Forward));
    }
    menu.submenu_with_icon(
        Some(Icon::new(IconName::Forward)),
        tr("calendar.peek.forward"),
        window,
        cx,
        move |submenu, _, _| {
            submenu
                .item(forward("calendar.peek.forward_occurrence", false))
                .item(forward("calendar.peek.forward_series", true))
        },
    )
}

fn delete_item(state: &Entity<CalendarState>, event: &CalendarEvent) -> PopupMenuItem {
    let label = tr(if cancels_meeting(event) {
        "calendar.actions.cancel_meeting"
    } else {
        "common.delete"
    });
    let (state, event) = (state.clone(), event.clone());
    PopupMenuItem::new(label)
        .icon(IconName::Trash)
        .on_click(move |_, window, cx| confirm_delete(state.clone(), &event, window, cx))
}

/// A menu item that changes the user's own copy of the event.
fn change_item(
    item: PopupMenuItem,
    state: &Entity<CalendarState>,
    event: &CalendarEvent,
    change: EventChange,
    busy: bool,
) -> PopupMenuItem {
    let (state, event) = (state.clone(), event.clone());
    item.disabled(busy).on_click(move |_, _, cx| {
        state.update(cx, |state, cx| {
            state.change_calendar_event(&event, change.clone(), cx)
        });
    })
}

/// The change replaces the whole list, and the grid can lack categories the event has, so they are
/// loaded first.
fn toggle_category_item(
    item: PopupMenuItem,
    state: &Entity<CalendarState>,
    event: &CalendarEvent,
    name: &str,
    busy: bool,
) -> PopupMenuItem {
    let (state, event, name) = (state.clone(), event.clone(), name.to_owned());
    item.disabled(busy).on_click(move |_, _, cx| {
        let loaded = state.update(cx, |state, cx| {
            state.enrich_calendar_event(&event.object_id, cx)
        });
        let (state, event, name) = (state.clone(), event.clone(), name.clone());
        cx.spawn(async move |cx| {
            loaded.await;
            cx.update(|cx| {
                let Some(app) = state.read(cx).app() else {
                    return;
                };
                let event = known_details(&event, &state, &app, cx);
                let change = EventChange::Categories(toggled_category(&event.categories, &name));
                state.update(cx, |state, cx| {
                    state.change_calendar_event(&event, change, cx)
                });
            });
        })
        .detach();
    })
}

fn category_item(name: &str, color: Option<Hsla>) -> PopupMenuItem {
    let label = name.to_owned();
    PopupMenuItem::element(move |_, _| {
        h_flex()
            .gap(px(8.))
            .items_center()
            .child(
                div()
                    .size(px(SWATCH_SIZE))
                    .flex_none()
                    .rounded_full()
                    .bg(color.unwrap_or_else(theme::text_muted)),
            )
            .child(label.clone())
    })
    .aria_label(name.to_owned())
}

fn filter_item(
    item: PopupMenuItem,
    view: &WeakEntity<CalendarView>,
    chosen: Option<&CalendarFilter>,
    choice: Option<CalendarFilter>,
) -> PopupMenuItem {
    let view = view.clone();
    item.checked(chosen == choice.as_ref())
        .on_click(move |_, _, cx| {
            view.update(cx, |view, cx| view.pick_filter(choice.clone(), cx))
                .ok();
        })
}

fn filter_menu(
    menu: PopupMenu,
    view: &WeakEntity<CalendarView>,
    chosen: Option<&CalendarFilter>,
    categories: Vec<(String, Option<Hsla>)>,
    window: &mut Window,
    cx: &mut Context<PopupMenu>,
) -> PopupMenu {
    use CalendarFilter as Filter;
    let entry =
        |label: String, choice| filter_item(PopupMenuItem::new(label), view, chosen, choice);
    let named = |choice: Filter| (choice.label(), choice);
    let mut menu = menu
        .item(entry(tr("calendar.filter.all"), None))
        .separator()
        .item(entry(
            Filter::Appointments.label(),
            Some(Filter::Appointments),
        ));
    let group = |menu: PopupMenu,
                 title: &str,
                 entries: Vec<(String, Filter)>,
                 window: &mut Window,
                 cx: &mut Context<PopupMenu>| {
        let (view, chosen) = (view.clone(), chosen.cloned());
        menu.submenu(tr(title), window, cx, move |submenu, _, _| {
            entries.iter().fold(submenu, |submenu, (label, choice)| {
                let item = PopupMenuItem::new(label.clone());
                submenu.item(filter_item(
                    item,
                    &view,
                    chosen.as_ref(),
                    Some(choice.clone()),
                ))
            })
        })
    };
    let meetings = vec![
        (tr("calendar.filter.all"), Filter::Meetings),
        named(Filter::Organizer),
        named(Filter::Attendee),
        named(Filter::Canceled),
    ];
    menu = group(menu, "calendar.filter.meetings", meetings, window, cx);
    if !categories.is_empty() {
        let (view, chosen) = (view.clone(), chosen.cloned());
        let title = tr("calendar.filter.categories");
        menu = menu.submenu(title, window, cx, move |submenu, _, _| {
            categories.iter().fold(submenu, |submenu, (name, color)| {
                let choice = Some(Filter::Category(name.clone()));
                let item = category_item(name, *color);
                submenu.item(filter_item(item, &view, chosen.as_ref(), choice))
            })
        });
    }
    let show_as = [
        ShowAs::Free,
        ShowAs::WorkingElsewhere,
        ShowAs::Tentative,
        ShowAs::Busy,
        ShowAs::OutOfOffice,
    ];
    let show_as = show_as.map(|show_as| named(Filter::ShowAs(show_as)));
    menu = group(menu, "calls.meeting.show_as", show_as.into(), window, cx);
    let recurrence = vec![named(Filter::Single), named(Filter::Series)];
    menu = group(menu, "calendar.filter.recurrence", recurrence, window, cx);
    let privacy = vec![named(Filter::Private), named(Filter::NotPrivate)];
    group(menu, "calendar.filter.privacy", privacy, window, cx)
}

fn show_as_entry(
    menu: PopupMenu,
    state: &Entity<CalendarState>,
    event: &CalendarEvent,
    busy: bool,
    window: &mut Window,
    cx: &mut Context<PopupMenu>,
) -> PopupMenu {
    let (state, event) = (state.clone(), event.clone());
    menu.submenu(
        tr("calls.meeting.show_as"),
        window,
        cx,
        move |submenu, _, _| {
            ShowAs::ALL.into_iter().fold(submenu, |submenu, show_as| {
                let item =
                    PopupMenuItem::new(show_as_label(show_as)).checked(show_as == event.show_as);
                let change = EventChange::ShowAs(show_as);
                submenu.item(change_item(item, &state, &event, change, busy))
            })
        },
    )
}

fn categorize_entry(
    menu: PopupMenu,
    state: &Entity<CalendarState>,
    event: &CalendarEvent,
    choices: Vec<(String, Option<Hsla>)>,
    busy: bool,
    window: &mut Window,
    cx: &mut Context<PopupMenu>,
) -> PopupMenu {
    let (state, event) = (state.clone(), event.clone());
    menu.submenu_with_icon(
        Some(Icon::new(IconName::Tag)),
        tr("calendar.actions.categorize"),
        window,
        cx,
        move |submenu, _, _| {
            let submenu = choices.iter().fold(submenu, |submenu, (name, color)| {
                let item = category_item(name, *color).checked(event.categories.contains(name));
                submenu.item(toggle_category_item(item, &state, &event, name, busy))
            });
            if event.categories.is_empty() {
                return submenu;
            }
            let item = PopupMenuItem::new(tr("calendar.actions.clear_categories"));
            let change = EventChange::Categories(Vec::new());
            submenu
                .separator()
                .item(change_item(item, &state, &event, change, busy))
        },
    )
}

pub(super) fn event_fill(look: EventLook, color: Hsla) -> Hsla {
    match look {
        EventLook::Busy | EventLook::OutOfOffice => color.opacity(BUSY_FILL_OPACITY),
        EventLook::Free | EventLook::Tentative => color.opacity(FREE_FILL_OPACITY),
    }
}

pub(super) fn status_bar(look: EventLook, color: Hsla) -> Option<Div> {
    match look {
        EventLook::Busy => Some(plain_bar().bg(color)),
        EventLook::Tentative => Some(hatched_bar(color)),
        EventLook::OutOfOffice => Some(hatched_bar(theme::out_of_office())),
        EventLook::Free => None,
    }
}

fn plain_bar() -> Div {
    div().flex_none().w(px(STATUS_BAR_WIDTH)).h_full()
}

fn hatched_bar(color: Hsla) -> Div {
    plain_bar()
        .bg(color.opacity(BUSY_FILL_OPACITY))
        .child(
            div()
                .size_full()
                .bg(pattern_slash(color, HATCH_STRIPE, HATCH_GAP)),
        )
}

/// "Daily Standup Zulal Fouque": bold title, organizer right after it on the same line.
fn title_and_organizer(event: &CalendarEvent, title_color: Hsla) -> StyledText {
    let title = event_title(event);
    let text = match event.organizer_name.as_deref() {
        Some(organizer) if !organizer.is_empty() => format!("{title} {organizer}"),
        _ => title.clone(),
    };
    StyledText::new(text).with_highlights([(
        0..title.len(),
        HighlightStyle {
            color: Some(title_color),
            font_weight: Some(FontWeight::SEMIBOLD),
            ..Default::default()
        },
    )])
}

pub(super) fn event_title(event: &CalendarEvent) -> String {
    let subject = marked_if_cancelled(event, event.subject.clone());
    let label = source_label(event);
    if label.is_empty() {
        subject
    } else {
        format!("{subject} · {label}")
    }
}

/// What follows the subject: nothing for the default Outlook calendar, the calendar's name for
/// another Outlook calendar, otherwise the sources ("Google", "Outlook+Google").
pub(crate) fn source_label(event: &CalendarEvent) -> String {
    let mut sources = event.sources.clone();
    if sources.is_empty() {
        sources.push(event.source);
    }
    // A group copy of a meeting already in the default calendar adds nothing to say.
    if sources.contains(&chatsvc::CalendarSource::Outlook) {
        sources.retain(|source| *source != chatsvc::CalendarSource::OutlookOther);
    }
    sources.sort_by_key(|source| source.label());
    sources.dedup();
    let own = [
        chatsvc::CalendarSource::Outlook,
        chatsvc::CalendarSource::Personal,
    ];
    if sources.len() == 1 && own.contains(&sources[0]) {
        return String::new();
    }
    if sources.len() == 1 && sources[0] == chatsvc::CalendarSource::OutlookOther {
        return event.calendar_name.clone().unwrap_or_default();
    }
    sources
        .iter()
        .map(|source| source.label())
        .collect::<Vec<_>>()
        .join("+")
}

impl Render for CalendarView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let window_width = f32::from(window.viewport_size().width);
        let compact = window_width < COMPACT_HEADER_WIDTH;
        self.selection_in_sight.set(false);
        self.day_columns.borrow_mut().clear();
        self.sync_follow_from_state(window, cx);
        let state = self.calendar.read(cx);
        let start = state.calendar_start();
        let own_hidden = state.calendar_prefs.own_hidden;
        let (mut events, failures) = if own_hidden {
            (Vec::new(), Vec::new())
        } else {
            let week = &state.calendar_week;
            (week.events.clone(), week.failures.clone())
        };
        let loading = state.calendar_week.loading && events.is_empty() && !own_hidden;
        events.retain(|event| calendar_filter::shows(self.filter.as_ref(), event));
        let send_response = state.rsvp_send_response;
        let span = state.calendar_week.span;
        let layout = state.calendar_layout();
        let dates = state.calendar_dates();
        let days = week_days(&events, &dates, Local);
        // A picked block goes away once its day scrolls out of view or Month shows.
        if self.slot_selection.is_some_and(|picked| {
            !shows_hour_grid(span) || !picked.fits(&dates, self.step_minutes())
        }) {
            self.slot_selection = None;
            self.slot_drag = None;
        }
        let today = Local::now().date_naive();
        let now = Utc::now();
        let accounts = state.calendar_accounts();
        let colors: Vec<Hsla> = events
            .iter()
            .map(|event| {
                crate::settings::category_preset(event, &state.category_presets)
                    .and_then(theme::category_color)
                    .unwrap_or_else(|| theme::calendar_color(calendar_index(event, &accounts)))
            })
            .collect();
        let own_shown = state.own_calendars_shown();
        let merged = state.calendar_prefs.merge_people;
        // The month and the agenda always have one grid.
        let one_grid = merged || !shows_hour_grid(span);
        let mut panels = Vec::new();
        let person_colors = state.people_calendars.colors();
        for (person, color) in state.people_calendars.list.people.iter().zip(person_colors) {
            if !person.selected {
                continue;
            }
            let mut person_events = state
                .people_calendars
                .week(&person.id)
                .map(|week| week.events.clone())
                .unwrap_or_default();
            person_events.retain(|event| calendar_filter::shows(self.filter.as_ref(), event));
            if one_grid {
                // Only the name tells whose meeting it is.
                for event in &mut person_events {
                    event.calendar_name = Some(person.name.clone());
                }
            }
            let color = theme::color(color);
            panels.push(Panel {
                person: Some(person.id.clone()),
                title: person.name.clone(),
                loading: state.people_calendars.loading(&person.id),
                color,
                days: week_days(&person_events, &dates, Local),
                colors: vec![color; person_events.len()],
                events: person_events,
            });
        }
        let people_shown = !panels.is_empty();
        let side_by_side = people_shown && !one_grid;
        let (days, events, colors) = if one_grid && people_shown {
            let (mut events, mut colors) = (events, colors);
            for mut panel in panels.drain(..) {
                events.append(&mut panel.events);
                colors.append(&mut panel.colors);
            }
            (week_days(&events, &dates, Local), events, colors)
        } else {
            (days, events, colors)
        };
        if own_shown || !side_by_side {
            panels.insert(
                0,
                Panel {
                    person: None,
                    title: tr("calendar.view.title"),
                    loading: false,
                    color: theme::accent_text(),
                    days: days.clone(),
                    events: events.clone(),
                    colors: colors.clone(),
                },
            );
        }
        let secondary_tz = state
            .calendar_prefs
            .show_secondary_time_zone
            .then_some(state.calendar_prefs.secondary_time_zone.as_deref())
            .flatten()
            .and_then(chatsvc::ical::resolve_tzid);
        // One strip for the whole week: it describes today, else the first day.
        let described = match dates.contains(&today) {
            true => today,
            false => dates.first().copied().unwrap_or(today),
        };
        let (zone_labels, secondary_hours, fractional_12h) = match secondary_tz {
            Some(tz) => {
                let hours = hours_in_zone(Local, &tz, described);
                let noon = hours[12].with_timezone(&Utc);
                let labels = (
                    chatsvc::ical::zone_short_name(tz, noon),
                    chatsvc::ical::computer_zone_short_name(noon),
                );
                let twelve_hour = format::twelve_hour_clock();
                let has_minutes = hours.iter().any(|time| time.minute() != 0);
                let texts = (hours.iter())
                    .map(|time| secondary_hour_label(time.hour(), time.minute(), twelve_hour))
                    .collect();
                (Some(labels), Some(texts), twelve_hour && has_minutes)
            }
            None => (None, None, false),
        };
        let gutter = gutter_width_for(secondary_tz.is_some(), fractional_12h);
        self.gutter.set(gutter);
        let panels_width = panels_min_width(panels.len(), dates.len(), gutter);
        let work_minutes = state.calendar_prefs.work_hours.minute_range();
        let show_week_numbers = state.calendar_prefs.show_week_numbers;
        let show_picker = !compact && !state.calendar_prefs.pane_hidden;
        let people_notice = (!show_picker)
            .then(|| people_notice(&self.calendar, &state.people_calendars))
            .flatten();
        let people_loading = (one_grid && !show_picker)
            .then(|| people_loading(&state.people_calendars))
            .flatten();
        // Width left for the header: window minus rail, island gaps and the pane.
        let header_width = window_width
            - app_ui_kit::layout::rail_space(window_width)
            - 2. * app_ui_kit::layout::ISLAND_GAP
            - if show_picker {
                calendar_picker::PICKER_WIDTH
            } else {
                0.
            };
        let title_width = {
            let title = span.title(start, &layout);
            let run = window.text_style().to_run(title.len());
            let line =
                (window.text_system()).shape_line(title.into(), theme::text_label(), &[run], None);
            f32::from(line.width)
        };
        let labels = header_labels(header_width, title_width);
        // Fewer or wider calendars shorten the sideways scroll only after this frame is laid
        // out. The hour labels were placed for the old offset, so draw them again.
        let drawn_offset = self.panel_offset();
        if drawn_offset != 0. {
            cx.on_next_frame(window, move |view, _, cx| {
                if view.panel_offset() != drawn_offset {
                    cx.notify();
                }
            });
        }
        h_flex()
            .debug_selector(|| "shell/islands/calendar".into())
            .key_context("Calendar")
            .track_focus(&self.focus_handle)
            .on_action(cx.listener(|view, _: &CalendarToToday, window, cx| {
                view.run_shortcut(window, cx, |view, _, cx| {
                    view.calendar
                        .update(cx, |state, cx| state.calendar_to_today(cx));
                });
            }))
            .on_action(cx.listener(|view, _: &CalendarPreviousPeriod, window, cx| {
                view.run_shortcut(window, cx, |view, _, cx| {
                    view.calendar
                        .update(cx, |state, cx| state.shift_calendar_week(-1, cx));
                });
            }))
            .on_action(cx.listener(|view, _: &CalendarNextPeriod, window, cx| {
                view.run_shortcut(window, cx, |view, _, cx| {
                    view.calendar
                        .update(cx, |state, cx| state.shift_calendar_week(1, cx));
                });
            }))
            .on_action(cx.listener(|view, _: &CalendarPreviousWeek, window, cx| {
                view.run_shortcut(window, cx, |view, _, cx| {
                    view.calendar
                        .update(cx, |state, cx| state.shift_calendar_by_weeks(-1, cx));
                });
            }))
            .on_action(cx.listener(|view, _: &CalendarNextWeek, window, cx| {
                view.run_shortcut(window, cx, |view, _, cx| {
                    view.calendar
                        .update(cx, |state, cx| state.shift_calendar_by_weeks(1, cx));
                });
            }))
            .on_action(cx.listener(|view, _: &CalendarPreviousMonth, window, cx| {
                view.run_shortcut(window, cx, |view, _, cx| {
                    view.calendar
                        .update(cx, |state, cx| state.shift_calendar_by_months(-1, cx));
                });
            }))
            .on_action(cx.listener(|view, _: &CalendarNextMonth, window, cx| {
                view.run_shortcut(window, cx, |view, _, cx| {
                    view.calendar
                        .update(cx, |state, cx| state.shift_calendar_by_months(1, cx));
                });
            }))
            .on_action(cx.listener(|view, _: &CalendarDayView, window, cx| {
                view.run_shortcut(window, cx, |view, _, cx| {
                    view.calendar.update(cx, |state, cx| {
                        state.set_calendar_span(CalendarSpan::Day, cx)
                    });
                });
            }))
            .on_action(cx.listener(|view, _: &CalendarWorkWeekView, window, cx| {
                view.run_shortcut(window, cx, |view, _, cx| {
                    view.calendar.update(cx, |state, cx| {
                        state.set_calendar_span(CalendarSpan::WorkWeek, cx)
                    });
                });
            }))
            .on_action(cx.listener(|view, _: &CalendarWeekView, window, cx| {
                view.run_shortcut(window, cx, |view, _, cx| {
                    view.calendar.update(cx, |state, cx| {
                        state.set_calendar_span(CalendarSpan::Week, cx)
                    });
                });
            }))
            .on_action(cx.listener(|view, _: &CalendarMonthView, window, cx| {
                view.run_shortcut(window, cx, |view, _, cx| {
                    view.calendar.update(cx, |state, cx| {
                        state.set_calendar_span(CalendarSpan::Month, cx)
                    });
                });
            }))
            .on_action(cx.listener(|view, _: &CalendarNewEvent, window, cx| {
                if !view.creates_meetings(cx) {
                    return;
                }
                view.run_shortcut(window, cx, |view, window, cx| {
                    let picked = view.take_slot_selection(cx);
                    open_new_meeting_with_selection(picked, view.state.clone(), window, cx);
                });
            }))
            .flex_1()
            .w_full()
            .min_w_0()
            .h_full()
            .rounded(px(10.))
            .bg(theme::surface())
            .overflow_hidden()
            .when(show_picker, |row| {
                row.child(calendar_picker::render(&self.state, &self.calendar, cx))
            })
            .child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .h_full()
                    .child(self.header(
                        start,
                        span,
                        &layout,
                        compact,
                        labels,
                        // Nothing to merge in the month, the agenda or without people.
                        (people_shown && shows_hour_grid(span)).then_some(merged),
                        cx,
                    ))
                    .children(load_notices(&self.calendar, &failures, loading))
                    .children(people_loading)
                    .children(people_notice)
                    .children(meeting_proposal_cards(
                        &crate::agent_api::account_store(self.state.read(cx), cx),
                        cx,
                    ))
                    .map(|calendar| {
                        if span == CalendarSpan::Month {
                            calendar.child(
                                month_grid(
                                    &self.calendar,
                                    start,
                                    &days,
                                    &events,
                                    &colors,
                                    today,
                                    layout.weekdays(),
                                    show_week_numbers,
                                    send_response,
                                )
                                // Focus left on the week grid must stay on a drawn element.
                                .track_focus(&self.grid_focus),
                            )
                        } else if span == CalendarSpan::Agenda {
                            let list = self.agenda.render(AgendaDraw {
                                calendar: &self.calendar,
                                state: &self.state,
                                days: &days,
                                events,
                                colors,
                                now,
                                send_response,
                            });
                            calendar.child(list.track_focus(&self.grid_focus))
                        } else {
                            let rows = v_flex()
                                .size_full()
                                .min_w_0()
                                .when(side_by_side, |rows| {
                                    rows.flex_none()
                                        .min_w(px(panels_width))
                                        .child(self.panel_titles(&panels, compact, gutter))
                                })
                                .child(self.day_headers(&panels, today, gutter, zone_labels))
                                .child(self.all_day_row(&panels, send_response, gutter, cx))
                                .child(self.grid(
                                    &panels,
                                    &layout,
                                    work_minutes,
                                    today,
                                    now,
                                    send_response,
                                    gutter,
                                    secondary_hours,
                                    cx,
                                ));
                            calendar.child(
                                h_flex()
                                    .id("calendar-panels")
                                    .debug_selector(|| CALENDAR_PANELS_TAG.into())
                                    .flex_1()
                                    .min_h_0()
                                    .w_full()
                                    .overflow_x_scroll()
                                    .restrict_scroll_to_axis()
                                    .track_scroll(&self.panel_scroll)
                                    // The hour labels move against the scroll to stay in place.
                                    .on_scroll_wheel(cx.listener(|_, _, _, cx| cx.notify()))
                                    .child(rows),
                            )
                        }
                    }),
            )
    }
}

/// As in Teams from 5 minutes before the start until the end.
pub(super) fn join_time_is_now(event: &CalendarEvent, now: DateTime<Utc>) -> bool {
    event.start - chrono::Duration::minutes(5) < now && now < event.end
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::time::Duration;

    use super::{
        CALENDAR_FILTER_TAG, CALENDAR_HEADER_TAG, CALENDAR_NEW_MEETING_TAG, CalendarFilter,
        CalendarView, FILTER_LABEL_WIDTH, FREE_STRIP, GUTTER_WIDTH, PANEL_DAY_WIDTH, SlotSelection,
        all_day_dates, confirm_delete, header_labels, menu_sections, shortened_form, source_label,
    };
    use crate::app_state::{AppState, Mode};
    use crate::call::week_grid::CalendarSpan;
    use crate::views::calendar_event_dialog::EVENT_TOOLTIP_TAG;
    use crate::views::new_meeting_dialog::NEW_MEETING_SEND_TAG;
    use chatsvc::outlook_cloud_settings::{ShortenEvents, ShortenScope};
    use chatsvc::{CalendarEvent, CalendarSource};
    use chrono::{Local, TimeZone as _};
    use gpui_kit::component::WindowExt as _;
    use gpui_kit::test::TestWindowExt as _;
    use gpui_kit::{
        AnyWindowHandle, AppContext as _, Entity, Modifiers, MouseButton, TestAppContext,
        VisualTestContext, WindowOptions, point, px, size,
    };
    use store::Store;

    fn open_calendar(cx: &mut TestAppContext) -> (AnyWindowHandle, Entity<CalendarView>) {
        cx.update(gpui_kit::init);
        let store = Arc::new(Store::open_in_memory().unwrap());
        let mode = Mode {
            demo: true,
            ..Default::default()
        };
        let opened = cx.update(|cx| {
            let state = cx.new(|_| AppState::new(store, mode));
            gpui_kit::open_window(WindowOptions::default(), cx, |_, cx| {
                cx.new(|cx| CalendarView::new(state, cx))
            })
            .unwrap()
        });
        cx.run_until_parked();
        opened
    }

    fn show_a_colleague_beside(view: &Entity<CalendarView>, cx: &mut TestAppContext) {
        let calendar = view.read_with(cx, |view, _| view.calendar.clone());
        calendar.update(cx, |state, cx| {
            state.open_calendar(cx);
            state.calendar_prefs.merge_people = false;
            let person = state.people_calendars.list.people[0].id.clone();
            state.toggle_person_calendar(&person, cx);
            assert!(state.people_calendars.list.people[0].selected);
        });
        cx.run_until_parked();
    }

    fn hide_own_calendar(view: &Entity<CalendarView>, hidden: bool, cx: &mut TestAppContext) {
        let calendar = view.read_with(cx, |view, _| view.calendar.clone());
        calendar.update(cx, |state, cx| {
            state.calendar_prefs.own_hidden = hidden;
            cx.notify();
        });
    }

    /// Picks the half hour in the middle of the visible hours of the first day shown.
    fn pick_block_in_sight(view: &Entity<CalendarView>, cx: &mut TestAppContext) -> SlotSelection {
        let picked = view.update(cx, |view, cx| {
            let date = view.calendar.read(cx).calendar_dates()[0];
            let picked = view.one_slot(date, view.scroll.bounds().center());
            view.slot_selection = Some(picked);
            cx.notify();
            picked
        });
        cx.run_until_parked();
        picked
    }

    fn take_block(view: &Entity<CalendarView>, cx: &mut TestAppContext) -> Option<SlotSelection> {
        cx.run_until_parked();
        let taken = view.update(cx, |view, cx| view.take_slot_selection(cx));
        view.read_with(cx, |view, _| assert_eq!(view.slot_selection, None));
        taken
    }

    #[gpui_kit::test]
    fn a_picked_filter_names_the_button_and_hides_events_until_all(cx: &mut TestAppContext) {
        const EVENT: &str = "calendar-event/Release review";
        let (window, view) = open_calendar(cx);
        let calendar = view.read_with(cx, |view, _| view.calendar.clone());
        calendar.update(cx, |state, cx| state.open_calendar(cx));
        cx.run_until_parked();
        let mut visual = VisualTestContext::from_window(window, cx);
        let button = visual.debug_bounds(CALENDAR_FILTER_TAG).unwrap();
        assert!(visual.debug_bounds(EVENT).is_some());

        visual.simulate_click(button.center(), Modifiers::default());
        visual.simulate_keystrokes("down down enter");
        visual.run_until_parked();
        assert_eq!(
            view.read_with(&visual, |view, _| view.filter.clone()),
            Some(CalendarFilter::Appointments)
        );
        let named = visual.debug_bounds(CALENDAR_FILTER_TAG).unwrap();
        assert!(named.size.width > button.size.width);
        assert!(visual.debug_bounds(EVENT).is_none());

        visual.simulate_click(named.center(), Modifiers::default());
        visual.simulate_keystrokes("down enter");
        visual.run_until_parked();
        assert_eq!(view.read_with(&visual, |view, _| view.filter.clone()), None);
        let cleared = visual.debug_bounds(CALENDAR_FILTER_TAG).unwrap();
        assert_eq!(cleared.size.width, button.size.width);
        assert!(visual.debug_bounds(EVENT).is_some());
    }

    #[gpui_kit::test]
    fn a_filter_hides_a_colleagues_events_too(cx: &mut TestAppContext) {
        let (window, view) = open_calendar(cx);
        show_a_colleague_beside(&view, cx);
        let calendar = view.read_with(cx, |view, _| view.calendar.clone());
        let tags = calendar.read_with(cx, |state, _| {
            let person = &state.people_calendars.list.people[0].id;
            let week = state.people_calendars.week(person).unwrap();
            let timed = week.events.iter().filter(|event| !event.all_day);
            timed
                .map(|event| &*format!("calendar-event/{}", event.subject).leak())
                .collect::<Vec<&'static str>>()
        });
        let mut visual = VisualTestContext::from_window(window, cx);
        assert!(!tags.is_empty());
        assert!(tags.iter().any(|tag| visual.debug_bounds(tag).is_some()));
        view.update(&mut visual, |view, cx| {
            view.pick_filter(Some(CalendarFilter::Category("None has it".into())), cx)
        });
        visual.run_until_parked();
        assert!(tags.iter().all(|tag| visual.debug_bounds(tag).is_none()));
    }

    #[gpui_kit::test]
    fn a_long_filter_name_stays_inside_the_header(cx: &mut TestAppContext) {
        let (window, view) = open_calendar(cx);
        let mut visual = VisualTestContext::from_window(window, cx);
        // Still writes the filter's name in a week with a long date, such as two months and years.
        visual.simulate_resize(size(px(1400.), px(640.)));
        visual.run_until_parked();
        let unnamed = visual.debug_bounds(CALENDAR_FILTER_TAG).unwrap();
        let name = "A category with a very long name ".repeat(4);
        view.update(&mut visual, |view, cx| {
            view.pick_filter(Some(CalendarFilter::Category(name)), cx)
        });
        visual.run_until_parked();
        let named = visual.debug_bounds(CALENDAR_FILTER_TAG).unwrap();
        let header = visual.debug_bounds(CALENDAR_HEADER_TAG).unwrap();
        let new_meeting = visual.debug_bounds(CALENDAR_NEW_MEETING_TAG).unwrap();
        assert!(named.size.width > unnamed.size.width, "the name shows");
        assert!(named.size.width < unnamed.size.width + px(FILTER_LABEL_WIDTH));
        assert!(new_meeting.right() <= header.right());
    }

    #[gpui_kit::test]
    fn the_new_meeting_button_uses_the_picked_block(cx: &mut TestAppContext) {
        let (window, view) = open_calendar(cx);
        let picked = pick_block_in_sight(&view, cx);
        assert_eq!(take_block(&view, cx), Some(picked));

        let picked = pick_block_in_sight(&view, cx);
        let mut visual = VisualTestContext::from_window(window, cx);
        let button = visual.debug_bounds(CALENDAR_NEW_MEETING_TAG).unwrap();
        visual.simulate_click(button.center(), Modifiers::default());
        assert_eq!(view.read_with(&visual, |view, _| view.slot_selection), None);
        assert!(visual.update(|window, cx| window.has_active_dialog(cx)));

        visual.simulate_input("Planning");
        let send = visual.debug_bounds(NEW_MEETING_SEND_TAG).unwrap();
        visual.simulate_click(send.center(), Modifiers::default());
        let state = view.read_with(&visual, |view, _| view.state.clone());
        let created = state.read_with(&visual, |state, _| state.demo_meetings.clone());
        let times = picked.form_times(Local);
        let at = |time| {
            let local = Local.from_local_datetime(&times.date.and_time(time));
            local.earliest().unwrap().to_utc()
        };
        assert_eq!(created.len(), 1);
        assert_eq!(
            (created[0].start, created[0].end),
            (at(times.start), at(times.end))
        );
    }

    #[gpui_kit::test]
    fn dragging_my_meeting_asks_for_the_new_time_and_escape_does_not(cx: &mut TestAppContext) {
        let (window, view) = open_calendar(cx);
        let calendar = view.read_with(cx, |view, _| view.calendar.clone());
        calendar.update(cx, |state, cx| state.open_calendar(cx));
        cx.run_until_parked();
        // Following the current time would leave the meeting out of sight late in the day.
        view.update(cx, |view, cx| {
            view.follow_now.note_manual_scroll();
            view.scroll
                .set_offset(point(px(0.), px(-9. * view.hour_height)));
            cx.notify();
        });
        cx.run_until_parked();
        let release_review = |cx: &mut VisualTestContext| {
            calendar.read_with(cx, |state, _| {
                let events = state.calendar_week.events.iter();
                events
                    .into_iter()
                    .find(|event| state.can_move_event(event) && event.subject == "Release review")
                    .cloned()
                    .unwrap()
            })
        };
        let mut visual = VisualTestContext::from_window(window, cx);
        let before = release_review(&mut visual);
        // A demo meeting that depends on the time of day can lie beside it.
        let block = visual
            .debug_bounds("calendar-event/Release review")
            .unwrap();
        let grab = point(block.left() + px(20.), block.top() + px(4.));
        let hour = view.read_with(&visual, |view, _| px(view.hour_height));
        let to = point(grab.x, grab.y + hour);
        let above = view.read_with(&visual, |view, _| view.scroll.bounds().top() - px(10.));
        // Where it is let go, whether Escape was pressed first, and whether it asks to send the
        // new time to the people invited.
        let cases = [
            (to, true, false),
            (point(px(2.), to.y), false, false),
            (point(to.x, above), false, false),
            (to, false, true),
        ];
        for (release, escape, asks) in cases {
            visual.simulate_mouse_down(grab, MouseButton::Left, Modifiers::default());
            visual.simulate_mouse_move(to, MouseButton::Left, Modifiers::default());
            assert!(view.read_with(&visual, |view, _| {
                view.event_drag.as_ref().is_some_and(|drag| drag.moved)
            }));
            if escape {
                visual.simulate_keystrokes("escape");
            }
            visual.simulate_mouse_up(release, MouseButton::Left, Modifiers::default());
            visual.run_until_parked();
            assert_eq!(release_review(&mut visual).start, before.start);
            assert_eq!(
                visual.update(|window, cx| window.has_active_dialog(cx)),
                asks
            );
        }
    }

    #[gpui_kit::test]
    fn a_meeting_of_a_series_can_be_cancelled_alone_or_with_the_series(cx: &mut TestAppContext) {
        use super::super::calendar_event_dialog::actions::DELETE_SERIES_ID;
        let (window, view) = open_calendar(cx);
        let calendar = view.read_with(cx, |view, _| view.calendar.clone());
        calendar.update(cx, |state, cx| state.open_calendar(cx));
        cx.run_until_parked();
        let mut meeting = calendar.read_with(cx, |state, _| {
            let mut events = state.calendar_week.events.iter();
            events
                .find(|event| event.subject == "Release review")
                .cloned()
                .unwrap()
        });
        let mut visual = VisualTestContext::from_window(window, cx);
        for series in [false, true] {
            meeting.series_master_id = series.then(|| "master".to_owned());
            visual.update(|window, cx| confirm_delete(calendar.clone(), &meeting, window, cx));
            visual.run_until_parked();
            visual.update(|window, cx| window.render_frame(cx));
            assert_eq!(visual.debug_bounds(DELETE_SERIES_ID).is_some(), series);
            visual.update(|window, cx| window.close_all_dialogs(cx));
            visual.run_until_parked();
        }
    }

    #[test]
    fn a_dragged_end_follows_the_clock_and_keeps_its_seconds() {
        use chrono::TimeZone as _;
        use chrono_tz::Europe::Rome;
        let at = |month, day, hour, minute, second| {
            let local = Rome.with_ymd_and_hms(2027, month, day, hour, minute, second);
            local.earliest().unwrap().to_utc()
        };
        let resized = |end, minutes| super::resized_end(&Rome, end, minutes);
        assert_eq!(
            resized(at(1, 15, 11, 0, 45), 30),
            Some(at(1, 15, 11, 30, 45))
        );
        // The clocks go forward at 2:00 and back at 3:00.
        assert_eq!(resized(at(3, 28, 3, 30, 0), -30), Some(at(3, 28, 3, 0, 0)));
        assert_eq!(resized(at(3, 28, 1, 30, 0), 120), Some(at(3, 28, 3, 30, 0)));
        assert_eq!(resized(at(3, 28, 1, 30, 0), 60), None);
        assert_eq!(
            resized(at(10, 31, 1, 30, 0), 120),
            Some(at(10, 31, 3, 30, 0))
        );
        // 2:30 comes twice; longer and shorter stay in the same one.
        for second in [chrono::Duration::zero(), chrono::Duration::hours(1)] {
            let half_past = at(10, 31, 2, 30, 0) + second;
            for minutes in [15, -15] {
                assert_eq!(
                    resized(half_past, minutes),
                    Some(half_past + chrono::Duration::minutes(minutes))
                );
            }
        }
    }

    #[gpui_kit::test]
    fn dragging_the_bottom_edge_asks_for_the_new_end_and_escape_does_not(cx: &mut TestAppContext) {
        let (window, view) = open_calendar(cx);
        let calendar = view.read_with(cx, |view, _| view.calendar.clone());
        calendar.update(cx, |state, cx| state.open_calendar(cx));
        cx.run_until_parked();
        view.update(cx, |view, cx| {
            view.follow_now.note_manual_scroll();
            view.scroll
                .set_offset(point(px(0.), px(-9. * view.hour_height)));
            cx.notify();
        });
        cx.run_until_parked();
        let mut visual = VisualTestContext::from_window(window, cx);
        let before = calendar.read_with(&visual, |state, _| {
            let events = state.calendar_week.events.iter();
            events
                .into_iter()
                .find(|event| state.can_move_event(event) && event.subject == "Release review")
                .cloned()
                .unwrap()
        });
        // A demo meeting that depends on the time of day can lie beside it.
        let block = visual
            .debug_bounds("calendar-event/Release review")
            .unwrap();
        let grab = point(block.left() + px(20.), block.bottom() - px(4.));
        let hour = view.read_with(&visual, |view, _| px(view.hour_height));
        let to = point(grab.x, grab.y + hour);
        for (escape, asks) in [(true, false), (false, true)] {
            visual.simulate_mouse_down(grab, MouseButton::Left, Modifiers::default());
            visual.simulate_mouse_move(to, MouseButton::Left, Modifiers::default());
            assert_eq!(
                view.read_with(&visual, |view, _| {
                    view.event_drag.as_ref().and_then(|drag| drag.new_times())
                }),
                Some((before.start, before.end + chrono::Duration::hours(1)))
            );
            if escape {
                visual.simulate_keystrokes("escape");
            }
            visual.simulate_mouse_up(to, MouseButton::Left, Modifiers::default());
            visual.run_until_parked();
            assert_eq!(
                visual.update(|window, cx| window.has_active_dialog(cx)),
                asks
            );
        }
    }

    #[gpui_kit::test]
    fn many_all_day_events_are_folded_until_the_row_is_opened(cx: &mut TestAppContext) {
        let (window, view) = open_calendar(cx);
        let calendar = view.read_with(cx, |view, _| view.calendar.clone());
        calendar.update(cx, |state, cx| state.open_calendar(cx));
        cx.run_until_parked();
        let mut visual = VisualTestContext::from_window(window, cx);
        let height = |cx: &mut VisualTestContext| {
            cx.update(|window, cx| window.draw(cx).clear(cx));
            let row = cx.debug_bounds("calendar-all-day-lines").unwrap();
            f32::from(row.size.height)
        };
        height(&mut visual);
        assert!(visual.debug_bounds("calendar-all-day-toggle").is_none());
        calendar.update(&mut visual, |state, cx| {
            let events = &mut state.calendar_week.events;
            let away = events
                .iter()
                .find(|event| event.subject == "Lena Brandt away");
            let away = away.unwrap().clone();
            events.extend((0..9).map(|index| CalendarEvent {
                object_id: format!("away-{index}"),
                ..away.clone()
            }));
            cx.notify();
        });
        visual.run_until_parked();
        let folded = height(&mut visual);
        let toggle = visual.debug_bounds("calendar-all-day-toggle").unwrap();
        visual.simulate_click(toggle.center(), Modifiers::default());
        let open = height(&mut visual);
        assert!(folded < 5. * super::ALL_DAY_HEIGHT, "{folded}");
        assert!(open > 9. * (super::ALL_DAY_HEIGHT - 4.), "{open}");
        let toggle = visual.debug_bounds("calendar-all-day-toggle").unwrap();
        visual.simulate_click(toggle.center(), Modifiers::default());
        assert_eq!(height(&mut visual), folded);
    }

    #[gpui_kit::test]
    fn dragging_my_all_day_event_moves_it_to_another_day(cx: &mut TestAppContext) {
        let (window, view) = open_calendar(cx);
        let calendar = view.read_with(cx, |view, _| view.calendar.clone());
        calendar.update(cx, |state, cx| state.open_calendar(cx));
        cx.run_until_parked();
        let mut visual = VisualTestContext::from_window(window, cx);
        visual.update(|window, cx| window.draw(cx).clear(cx));
        let find = |cx: &mut VisualTestContext| {
            calendar.read_with(cx, |state, _| {
                state
                    .calendar_week
                    .events
                    .iter()
                    .find(|event| {
                        state.can_move_event(event) && event.subject == "Lena Brandt away"
                    })
                    .cloned()
                    .unwrap()
            })
        };
        let before = find(&mut visual);
        let (from, from_end) = all_day_dates(&before, Local);
        let (grab, to, target, shift) = view.read_with(&visual, |view, _| {
            let columns = view.day_columns.borrow();
            let current = columns.iter().position(|(date, _)| *date == from).unwrap();
            let target = if current + 1 < columns.len() {
                current + 1
            } else {
                current - 1
            };
            let y = view.panel_scroll.bounds().top()
                + px(super::DAY_HEADER_HEIGHT + super::ALL_DAY_HEIGHT / 2.);
            (
                point(columns[current].1.center().x, y),
                point(columns[target].1.center().x, y),
                columns[target].0,
                (columns[target].0 - columns[current].0).num_days(),
            )
        });
        visual.simulate_mouse_down(grab, MouseButton::Left, Modifiers::default());
        visual.run_until_parked();
        visual.simulate_mouse_move(to, MouseButton::Left, Modifiers::default());
        view.read_with(&visual, |view, _| {
            let drag = view.all_day_drag.as_ref().unwrap();
            assert!(drag.moved);
            assert_eq!(drag.target, Some(target));
        });
        visual.simulate_mouse_up(to, MouseButton::Left, Modifiers::default());
        visual.run_until_parked();
        let after = find(&mut visual);
        let (moved_to, moved_end) = all_day_dates(&after, Local);
        assert_eq!(moved_to, from + chrono::Duration::days(shift));
        assert_eq!(moved_end, from_end + chrono::Duration::days(shift));
        assert!(after.all_day);
        assert!(view.read_with(&visual, |view, _| view.all_day_drag.is_none()));
    }

    #[gpui_kit::test]
    fn a_click_on_the_bottom_edge_opens_the_meeting(cx: &mut TestAppContext) {
        let (window, view) = open_calendar(cx);
        let calendar = view.read_with(cx, |view, _| view.calendar.clone());
        calendar.update(cx, |state, cx| state.open_calendar(cx));
        cx.run_until_parked();
        view.update(cx, |view, cx| {
            view.follow_now.note_manual_scroll();
            view.scroll
                .set_offset(point(px(0.), px(-9. * view.hour_height)));
            cx.notify();
        });
        cx.run_until_parked();
        let mut visual = VisualTestContext::from_window(window, cx);
        let meeting = calendar.read_with(&visual, |state, _| {
            let events = state.calendar_week.events.iter();
            events
                .into_iter()
                .find(|event| state.can_move_event(event) && event.subject == "Release review")
                .cloned()
                .unwrap()
        });
        let block = visual
            .debug_bounds("calendar-event/Release review")
            .unwrap();
        let edge = point(block.left() + px(20.), block.bottom() - px(4.));
        visual.simulate_click(edge, Modifiers::default());
        visual.run_until_parked();
        let opened = calendar.update(&mut visual, |state, _| {
            state.take_calendar_event_peek_request()
        });
        assert_eq!(opened.map(|event| event.object_id), Some(meeting.object_id));
    }

    #[gpui_kit::test]
    fn hovering_a_meeting_shows_its_tooltip_but_not_while_dragging(cx: &mut TestAppContext) {
        const EVENT: &str = "calendar-event/Release review";
        let (window, view) = open_calendar(cx);
        let calendar = view.read_with(cx, |view, _| view.calendar.clone());
        calendar.update(cx, |state, cx| state.open_calendar(cx));
        cx.run_until_parked();
        view.update(cx, |view, cx| {
            view.follow_now.note_manual_scroll();
            view.scroll
                .set_offset(point(px(0.), px(-9. * view.hour_height)));
            cx.notify();
        });
        cx.run_until_parked();
        let mut visual = VisualTestContext::from_window(window, cx);
        let settle = |visual: &mut VisualTestContext| {
            visual.executor().advance_clock(Duration::from_secs(1));
            visual.run_until_parked();
            visual.update(|window, cx| window.draw(cx).clear(cx));
        };
        let block = visual.debug_bounds(EVENT).unwrap();
        let grab = point(block.left() + px(20.), block.top() + px(4.));

        visual.simulate_mouse_move(grab, None, Modifiers::default());
        settle(&mut visual);
        assert!(visual.debug_bounds(EVENT_TOOLTIP_TAG).is_some(), "hover");

        visual.simulate_mouse_down(grab, MouseButton::Left, Modifiers::default());
        // Another day, where the dragged block is a new element that has seen no press.
        let other_day = view.read_with(&visual, |view, _| {
            let columns = view.day_columns.borrow();
            let other = columns.iter().find(|(_, column)| !column.contains(&grab));
            other.unwrap().1.left() + px(20.)
        });
        let to = point(other_day, grab.y);
        visual.simulate_mouse_move(to, MouseButton::Left, Modifiers::default());
        settle(&mut visual);
        visual.simulate_mouse_move(
            to + point(px(1.), px(0.)),
            MouseButton::Left,
            Modifiers::default(),
        );
        settle(&mut visual);
        assert!(view.read_with(&visual, |view, _| view.event_drag.is_some()));
        assert!(visual.debug_bounds(EVENT_TOOLTIP_TAG).is_none(), "drag");
    }

    #[gpui_kit::test]
    fn hovering_an_all_day_bar_or_a_month_chip_shows_its_tooltip(cx: &mut TestAppContext) {
        let (window, view) = open_calendar(cx);
        let calendar = view.read_with(cx, |view, _| view.calendar.clone());
        calendar.update(cx, |state, cx| state.open_calendar(cx));
        cx.run_until_parked();
        let tags = |all_day: bool, cx: &mut TestAppContext| {
            calendar.read_with(cx, |state, _| {
                let events = state.calendar_week.events.iter();
                events
                    .filter(|event| event.all_day == all_day)
                    .map(|event| &*format!("calendar-event/{}", event.subject).leak())
                    .collect::<Vec<&'static str>>()
            })
        };
        let hover = |tags: Vec<&'static str>, cx: &mut TestAppContext| {
            let mut visual = VisualTestContext::from_window(window, cx);
            let settle = |visual: &mut VisualTestContext| {
                visual.executor().advance_clock(Duration::from_secs(1));
                visual.run_until_parked();
                visual.update(|window, cx| window.draw(cx).clear(cx));
            };
            visual.simulate_mouse_move(point(px(1.), px(1.)), None, Modifiers::default());
            settle(&mut visual);
            assert!(visual.debug_bounds(EVENT_TOOLTIP_TAG).is_none());
            let drawn = tags.into_iter().find_map(|tag| visual.debug_bounds(tag));
            visual.simulate_mouse_move(drawn.unwrap().center(), None, Modifiers::default());
            settle(&mut visual);
            visual.debug_bounds(EVENT_TOOLTIP_TAG).is_some()
        };

        let bars = tags(true, cx);
        assert!(hover(bars, cx), "all-day bar");

        calendar.update(cx, |state, cx| {
            state.set_calendar_span(CalendarSpan::Month, cx)
        });
        cx.run_until_parked();
        let chips = tags(false, cx);
        assert!(hover(chips, cx), "month chip");
    }

    #[gpui_kit::test]
    fn a_strip_beside_the_meetings_stays_free_for_another_one(cx: &mut TestAppContext) {
        let (window, view) = open_calendar(cx);
        let calendar = view.read_with(cx, |view, _| view.calendar.clone());
        calendar.update(cx, |state, cx| state.open_calendar(cx));
        cx.run_until_parked();
        let tags = calendar.read_with(cx, |state, _| {
            let events = state.calendar_week.events.iter();
            events
                .map(|event| &*format!("calendar-event/{}", event.subject).leak())
                .collect::<Vec<&'static str>>()
        });
        let mut visual = VisualTestContext::from_window(window, cx);
        visual.update(|window, cx| window.draw(cx).clear(cx));
        let ends = view.read_with(&visual, |view, _| {
            let columns = view.day_columns.borrow();
            columns
                .iter()
                .map(|(_, column)| column.right())
                .collect::<Vec<_>>()
        });
        let drawn: Vec<_> = tags
            .into_iter()
            .filter_map(|tag| visual.debug_bounds(tag))
            .collect();
        assert!(!drawn.is_empty() && !ends.is_empty());
        for meeting in drawn {
            assert!(
                ends.iter().all(|end| {
                    let free = f32::from(*end - meeting.right());
                    !(-1. ..FREE_STRIP - 1.).contains(&free)
                }),
                "{meeting:?} {ends:?}"
            );
        }
    }

    #[gpui_kit::test]
    fn a_block_out_of_sight_is_not_used(cx: &mut TestAppContext) {
        let (window, view) = open_calendar(cx);

        let picked = pick_block_in_sight(&view, cx);
        let top = picked.start_minute as f32 / 60. * view.read_with(cx, |view, _| view.hour_height);
        // The block is at the middle, so one of the two ends of the day hides it.
        let hides_it = if picked.start_minute < 12 * 60 {
            -top - 200.
        } else {
            0.
        };
        view.update(cx, |view, cx| {
            view.follow_now.note_manual_scroll();
            view.scroll.set_offset(point(px(0.), px(hides_it)));
            cx.notify();
        });
        assert_eq!(take_block(&view, cx), None, "scrolled away");

        show_a_colleague_beside(&view, cx);
        let picked = pick_block_in_sight(&view, cx);
        assert_eq!(take_block(&view, cx), Some(picked), "beside a colleague");

        pick_block_in_sight(&view, cx);
        hide_own_calendar(&view, true, cx);
        assert_eq!(take_block(&view, cx), None, "own calendar hidden");
        hide_own_calendar(&view, false, cx);

        let mut visual = VisualTestContext::from_window(window, cx);
        visual.simulate_resize(size(px(800.), px(700.)));
        // The columns have their smallest width here, and the block is in the first one.
        let half_shown = PANEL_DAY_WIDTH / 2.;
        let behind_the_hours = PANEL_DAY_WIDTH + GUTTER_WIDTH / 2.;
        for (sideways, used) in [(half_shown, true), (behind_the_hours, false), (900., false)] {
            let picked = pick_block_in_sight(&view, &mut visual);
            view.update(&mut visual, |view, cx| {
                view.panel_scroll.set_offset(point(px(-sideways), px(0.)));
                cx.notify();
            });
            let expected = used.then_some(picked);
            assert_eq!(take_block(&view, &mut visual), expected, "{sideways}");
        }
    }

    #[test]
    fn only_a_turn_up_or_down_leaves_the_current_time() {
        let turn =
            |x: f32, y: f32| super::scrolls_time(gpui_kit::point(gpui_kit::px(x), gpui_kit::px(y)));
        assert!(turn(0., 3.) && turn(-2., -3.));
        assert!(!turn(4., 1.) && !turn(0., 0.));
    }

    #[test]
    fn another_outlook_calendar_shows_its_name_unless_the_default_has_the_meeting() {
        let mut event = CalendarEvent {
            source: CalendarSource::OutlookOther,
            sources: vec![CalendarSource::OutlookOther],
            calendar_name: Some("Holidays".into()),
            ..CalendarEvent::default()
        };
        assert_eq!(source_label(&event), "Holidays");
        // The group copy of a meeting in the default calendar.
        event.source = CalendarSource::Outlook;
        event.sources = vec![CalendarSource::Outlook, CalendarSource::OutlookOther];
        assert_eq!(source_label(&event), "");
        event.sources = vec![CalendarSource::Google, CalendarSource::Outlook];
        assert_eq!(source_label(&event), "Google+Outlook");
    }

    #[test]
    fn header_buttons_drop_their_text_as_the_header_narrows() {
        let wide = header_labels(1300., 100.);
        assert!(wide.primary && wide.secondary);
        let middle = header_labels(900., 100.);
        assert!(middle.primary && !middle.secondary);
        let long_date = header_labels(800., 260.);
        assert!(!long_date.primary && header_labels(800., 100.).primary);
        let narrow = header_labels(600., 100.);
        assert!(!narrow.primary && !narrow.secondary);
    }

    #[test]
    fn a_late_start_never_leaves_a_midnight_block_without_time() {
        let date = chrono::NaiveDate::from_ymd_opt(2026, 10, 14).unwrap();
        let time = |hour, minute| chrono::NaiveTime::from_hms_opt(hour, minute, 0).unwrap();
        let block = |start_minute, end_minute| SlotSelection {
            date,
            start_minute,
            end_minute,
        };
        let late = ShortenEvents {
            scope: ShortenScope::StartLate,
            short_minutes: 29,
            long_minutes: 10,
        };
        // 23:30-24:00 starting 29 minutes late would be 23:59-23:59 in the form.
        let kept = shortened_form(block(1410, 1440), late, chrono::Utc);
        assert_eq!((kept.start, kept.end), (time(23, 30), time(23, 59)));
        let shortened = shortened_form(block(780, 870), late, chrono::Utc);
        assert_eq!(
            (shortened.start, shortened.end),
            (time(13, 10), time(14, 30))
        );
        let early = ShortenEvents {
            scope: ShortenScope::EndEarly,
            ..late
        };
        let ended = shortened_form(block(1380, 1440), early, chrono::Utc);
        assert_eq!((ended.start, ended.end), (time(23, 0), time(23, 50)));
    }

    #[test]
    fn shortening_never_lengthens_a_block_across_the_skipped_hour() {
        // Rome goes from 02:00 to 03:00 on 28 March 2027.
        let date = chrono::NaiveDate::from_ymd_opt(2027, 3, 28).unwrap();
        let time = |hour, minute| chrono::NaiveTime::from_hms_opt(hour, minute, 0).unwrap();
        let early = ShortenEvents {
            scope: ShortenScope::EndEarly,
            short_minutes: 5,
            long_minutes: 15,
        };
        // 02:00-03:15 ends at 03:00 when shortened, where the skipped start lands too: the
        // block would get its length back from there, to 04:00.
        let picked = SlotSelection {
            date,
            start_minute: 120,
            end_minute: 195,
        };
        let form = shortened_form(picked, early, chrono_tz::Europe::Rome);
        assert_eq!((form.start, form.end), (time(3, 0), time(3, 15)));
    }

    #[gpui_kit::test]
    fn keyboard_shortcuts_switch_views_navigate_and_open_new_meeting(cx: &mut TestAppContext) {
        use crate::call::week_grid::CalendarSpan;

        cx.update(super::bind_keys);
        let (window, view) = open_calendar(cx);
        let mut visual = VisualTestContext::from_window(window, cx);
        let calendar = view.read_with(&visual, |view, _| view.calendar.clone());

        visual.update(|window, cx| {
            view.update(cx, |view, cx| view.focus(window, cx));
        });

        let press = |visual: &mut VisualTestContext, keys: &str| {
            visual.simulate_keystrokes(keys);
        };
        let span_and_start = |visual: &mut VisualTestContext| {
            calendar.read_with(visual, |state, _| {
                (state.calendar_week.span, state.calendar_start())
            })
        };

        press(&mut visual, "alt-shift-1");
        assert_eq!(span_and_start(&mut visual).0, CalendarSpan::Day);

        let day_start = span_and_start(&mut visual).1;
        press(&mut visual, "ctrl-alt-right");
        assert_eq!(
            span_and_start(&mut visual).1,
            day_start + chrono::Duration::days(1)
        );
        press(&mut visual, "ctrl-alt-left");
        assert_eq!(span_and_start(&mut visual).1, day_start);

        press(&mut visual, "alt-down");
        assert_eq!(
            span_and_start(&mut visual).1,
            day_start + chrono::Duration::weeks(1)
        );
        press(&mut visual, "alt-up");
        assert_eq!(span_and_start(&mut visual).1, day_start);

        press(&mut visual, "alt-pagedown");
        assert_ne!(span_and_start(&mut visual).1, day_start);
        press(&mut visual, "alt-shift-y");
        let today = chrono::Local::now().date_naive();
        assert_eq!(span_and_start(&mut visual).1, today);

        press(&mut visual, "alt-shift-2");
        assert_eq!(span_and_start(&mut visual).0, CalendarSpan::WorkWeek);
        press(&mut visual, "alt-shift-3");
        assert_eq!(span_and_start(&mut visual).0, CalendarSpan::Week);
        press(&mut visual, "alt-shift-4");
        assert_eq!(span_and_start(&mut visual).0, CalendarSpan::Month);

        let month_start = span_and_start(&mut visual).1;
        press(&mut visual, "alt-pagedown");
        assert_ne!(span_and_start(&mut visual).1, month_start);
        press(&mut visual, "alt-pageup");
        assert_eq!(span_and_start(&mut visual).1, month_start);

        press(&mut visual, "alt-n");
        assert!(visual.update(|window, cx| window.has_active_dialog(cx)));

        // While the dialog is open, calendar shortcuts do not run.
        press(&mut visual, "alt-shift-1");
        assert_eq!(span_and_start(&mut visual).0, CalendarSpan::Month);
    }

    #[test]
    fn only_a_meeting_with_other_people_is_cancelled() {
        let person = |name: &str, response| chatsvc::EventAttendee {
            name: name.into(),
            address: None,
            response,
            required: true,
        };
        let appointment = CalendarEvent {
            organizer_name: Some("Mara Lindqvist".into()),
            response: super::ResponseType::Organizer,
            ..Default::default()
        };
        let alone = CalendarEvent {
            attendees: vec![person("Mara Lindqvist", super::ResponseType::NotResponded)],
            ..appointment.clone()
        };
        let meeting = CalendarEvent {
            attendees: vec![person("Jonas Ortega", super::ResponseType::NotResponded)],
            ..appointment.clone()
        };
        assert!(!super::cancels_meeting(&appointment));
        assert!(!super::cancels_meeting(&alone));
        assert!(super::cancels_meeting(&meeting));
        assert!(super::cancels_meeting(&CalendarEvent {
            online: true,
            ..appointment.clone()
        }));
        let listed = |online, appointment| CalendarEvent {
            online,
            appointment: Some(appointment),
            ..alone.clone()
        };
        assert!(super::cancels_meeting(&listed(false, false)));
        assert!(!super::cancels_meeting(&listed(true, true)));
        assert!(!super::cancels_meeting(&CalendarEvent {
            cancelled: true,
            ..meeting.clone()
        }));
        assert!(!super::cancels_meeting(&CalendarEvent {
            response: super::ResponseType::Accepted,
            ..meeting
        }));
    }

    #[test]
    fn the_right_click_menu_offers_what_the_event_details_offer() {
        use super::MenuEntry::{self, *};

        let sections =
            |event: &CalendarEvent| -> Vec<Vec<MenuEntry>> { menu_sections(event, false, true) };
        let start = Local
            .with_ymd_and_hms(2026, 12, 14, 9, 0, 0)
            .unwrap()
            .to_utc();
        let organized = CalendarEvent {
            object_id: "meeting".into(),
            subject: "Standup".into(),
            start,
            end: start + chrono::Duration::minutes(30),
            online: true,
            join_url: Some("https://teams.microsoft.com/l/meetup-join/1".into()),
            thread_id: Some("19:meeting@thread.v2".into()),
            organizer_name: Some("Mara Lindqvist".into()),
            response: super::ResponseType::Organizer,
            source: chatsvc::CalendarSource::Outlook,
            ..Default::default()
        };
        assert_eq!(
            sections(&organized),
            [
                vec![Open, Duplicate],
                vec![Chat, Join, CopyJoinInfo],
                vec![Delete],
            ]
        );
        let invited = CalendarEvent {
            response: super::ResponseType::Accepted,
            ..organized.clone()
        };
        assert_eq!(
            sections(&invited),
            [
                vec![Open, Duplicate],
                vec![Chat, Join, CopyJoinInfo, Forward],
                vec![Delete],
                vec![Answer],
                vec![ShowAs, Categorize],
            ]
        );
        let cancelled = CalendarEvent {
            cancelled: true,
            ..invited.clone()
        };
        let shown = sections(&cancelled).concat();
        assert!(
            !shown.contains(&Join) && !shown.contains(&Forward) && !shown.contains(&Answer),
            "{shown:?}"
        );
        let read_only_app = menu_sections(&invited, true, true).concat();
        for change in [Duplicate, Delete, ShowAs, Categorize] {
            assert!(
                !read_only_app.contains(&change),
                "{change:?} in a read-only app"
            );
        }
        let subscribed = CalendarEvent {
            source: chatsvc::CalendarSource::Ics,
            ..invited
        };
        let shown = sections(&subscribed).concat();
        for change in [Duplicate, Delete, Answer, ShowAs, Categorize] {
            assert!(
                !shown.contains(&change),
                "{change:?} on a read-only calendar"
            );
        }
    }
}
