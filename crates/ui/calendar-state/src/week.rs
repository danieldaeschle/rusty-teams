use std::collections::VecDeque;
use std::sync::Mutex;
use std::time::Instant;

use chatsvc::{
    Calendar, CalendarEvent, CalendarSource, EventAttendee, ResponseType, ShowAs, same_meeting,
};
use chrono::{DateTime, Duration, Local, NaiveDate, Utc, Weekday};
use gpui_kit::Context;

use crate::CalendarState;
use crate::call::agenda::demo_events;
use crate::call::calendar::{demo_anchor, same_source_event};
use crate::call::week_grid::{
    AGENDA_DAYS, CalendarSpan, WeekLayout, dates_range, first_of_month, local_midnight,
    month_shown, visible_dates, week_start,
};
use crate::google_calendar_sync::FailedCalendar;

const CACHE_KEEP_DAYS: i64 = 90;
const CACHE_KEEP_AHEAD_DAYS: i64 = 365;

const DEMO_ALLHANDS_BANNER: &str = concat!(
    "data:image/png;base64,",
    "iVBORw0KGgoAAAANSUhEUgAAAWgAAABgCAIAAAC/o39bAAAaSElEQVR42u3dd7cUVd7F8XkNhAs8q3PPa5mZJ40zgBIUE5gI",
    "CigKSJJ4gUvOmAEVs4KKYAQMGGYMOPN2fPqcOtVVfbu7zt676vS9rKdr7T9Yd7GQP/Sz7Av1+/6hNHtn53aV5rQ3ajbXbcpf",
    "njb7z2gb3P4r2ka3/25tU7L/aW1zsv/d0rlnpvzVbepft5rdtrV850G7Q2Z3RTvstijakWhTZ++YOntnsjmt7Uo2d7Rjt+9O",
    "bY/ZHe3tNZtnNm3emNv8aPsqS541e6C155I92NrzyR56obVpdx50u+tQaoenLUrviNnd0Y663RPtmNu9x6bfezzZfa2daK/6",
    "6Ksde+y11M5XVyabvuTZ6Q+095zbg9Ged3uotReSPdzai+2NPPJSai+PLE3vzMgys9pT79Weet9sbXsX3Na1drG9kUdfGXn0",
    "1WSPvdaxledTe31kVbIZq96Ysbq9N80eb+8tsyeivd1afcsnZs+09mmyrZ91bNvnrc146j2792esTe/CjHXtXTRb7zZz/Qdm",
    "T0f70G1DtI+SbbyUXmPPN6l929ib3o3GWHvfzdzyycxn2vvUbGu0z9y2mc3a9rnb9ta+6NiOL1O7Omtnetdm7TJrHvm5eeQX",
    "s6Pt/Wp2LNpNt+M3Z+35etaeb9z2tvZte/8xduMPIBxT/rJ+AHDEavjhmPr3HQOAw6kBwJGoERKO6opXQDimLzk9ADisGhAc",
    "IyteGQAcTg0AjliNsHA0dn8NwmHUCA+HVQOCw6qRGw6rRnA4ygsPgnAYNcLDUVlyGoSjQ41gcBg1MDisGsHhiNXww2HUCA9H",
    "ooYPjpQaAeEwamBwzNxyZQBwxGr44Zi1++sC4IjVCAuHUQODw6kRGA6rBgTHtIUHBgCHUwOAI1YjLBy1J98D4XBqBIajvuUK",
    "CMeMJ98dABxODQAOq0ZwOJqHfwbhMGrkh2PKn9cPAI7SwgMgHFP/vn0AcFQWnwbhMGqEhyNRwwdHSo2AcNSefBeEI1EjJBxW",
    "DQgOo0Z4OBI1fHDEaoSFo3n4JxAOp0ZOOIwa4eFoqQHCYdUIDodRA4PDqREYjuqKcyAc0xefHgAcVg0IjpEV5wYAR33zFRAO",
    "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",
    "5iiX/ssAAAAASUVORK5CYII=",
);

const DEMO_ALLHANDS_BUTTON: &str = concat!(
    "data:image/png;base64,",
    "iVBORw0KGgoAAAANSUhEUgAAALQAAAAwCAIAAAA3jserAAAB70lEQVR42u3dx27CQBRAUf4gvZIQfi+99957+baQXgnpfRUp",
    "OzLWvIwHTQyG7PAd3QUaLC/QkZ7LgtjXd5boz2L8BFQAR0X7vtShSkmdqUrpwKvLqvtQVWXqUR1JvVJ177FXn1X/ialGNaA6",
    "lQZNZ6raIavh85xGzutGLqRR06XXmFe9bvwqpwnVtapBNWlKe035NU7f+M3oMtJspkm6bZrLbf5O1axb0N1Li1J88SG+lNvy",
    "o6llRfckrZqeW9aeW+3WX/w2vBIbr9Km6S2xJbXptt/9dnQfqqRq1/SZ3JPAAQ5wgAMc4AAHOMABDnCAAxzgAAc4wAEOcIAD",
    "HOAABzjAAQ5wgAMc5YEj6ywbh94Jg8M9j4vDPcbGoXdcHLIfGoc+3sWh9zWObN6lcQR9a+PIfx5wgKMccQgFZ6wIiCJx2ETc",
    "sSL7zlgRIgE4DIuixkp4HPnHikBxxopFRHCU4VgBBziKxlHaWCkNR9BY+f1cygUpOMABjujhsIik/4MjaOW/IHVxlHZBCg5w",
    "gIOxsiKf3YdgjBVwgINb2UIXpEFjBRzgiBKO8I/Pg1YUHp+HuZWN9LsVcEQUB6/seWUPDnCAAxzgAAc4wAEOcIADHOAABzjA",
    "AQ5wgAMc4AAHOMABDnCAAxzgCMJBxL8mUBH9AAgrbCDajfn8AAAAAElFTkSuQmCC",
);

/// One calendar source that did not load for the visible range.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CalendarLoadFailure {
    pub source: CalendarSource,
    pub message: String,
    /// The user must sign in again. Retry would use the same rejected token.
    pub sign_in: bool,
}

/// Half a year ahead of the first day.
const MAX_AGENDA_STEPS: i64 = 6;
/// Below this many events the agenda may not fill a window.
const SHORT_AGENDA: usize = 20;

#[derive(Debug, Clone, Default)]
pub struct CalendarWeek {
    pub start: Option<NaiveDate>,
    pub span: CalendarSpan,
    pub events: Vec<CalendarEvent>,
    /// Unmerged source events retain calendar provenance for partial refreshes.
    pub(crate) source_events: Vec<CalendarEvent>,
    pub(crate) restored_events: Vec<CalendarEvent>,
    pub loading: bool,
    /// Sources that failed on the last load; cleared by the next load.
    pub failures: Vec<CalendarLoadFailure>,
    /// The calendar section is on screen (drives refresh on the poll interval).
    pub visible: bool,
    /// A load was asked for before the session existed; run it once it does.
    pending: bool,
    request: u64,
    pub(crate) range: Option<(DateTime<Utc>, DateTime<Utc>)>,
    pub(crate) from_cache: bool,
    /// An event opened from Activity: its card opens once the grid has it.
    peek_target: Option<PeekTarget>,
    /// The span the user had before an event from Activity forced the full week; it comes back
    /// when the user moves on.
    span_before_peek: Option<CalendarSpan>,
    /// First date, months moved and the start that gave: a month back retraces a month forward.
    month_step: Option<(NaiveDate, i32, NaiveDate)>,
    /// Steps of `AGENDA_DAYS` the agenda loaded beyond the first, while scrolling down.
    agenda_steps: i64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct PeekTarget {
    start: DateTime<Utc>,
    /// Texts of the Activity row that may hold the subject.
    subjects: Vec<String>,
    /// The last grid request when the target was set: events loaded before may be stale.
    after_request: u64,
}

impl PeekTarget {
    /// The one event starting then, or among several the one whose subject the row names.
    /// `complete` is false for cached events: a sole event there may not be the one asked for,
    /// so only a subject match counts until the server answers.
    fn find<'a>(
        &self,
        events: &'a [CalendarEvent],
        complete: impl Fn(&CalendarEvent) -> bool,
    ) -> Option<&'a CalendarEvent> {
        let starting: Vec<&CalendarEvent> = events
            .iter()
            // Activity carries milliseconds; a calendar time may be finer.
            .filter(|event| {
                event.start.timestamp_millis() == self.start.timestamp_millis() && !event.cancelled
            })
            .collect();
        if let [only] = starting[..]
            && complete(only)
        {
            return Some(only);
        }
        // Activity collapses the whitespace of its preview, so compare both sides the same way.
        // Two events with the same subject at the same time are ambiguous: open neither.
        let subjects: Vec<String> = self.subjects.iter().map(|s| subject_key(s)).collect();
        let mut named = starting
            .into_iter()
            .filter(|event| subjects.contains(&subject_key(&event.subject)));
        match (named.next(), named.next()) {
            (Some(event), None) => Some(event),
            _ => None,
        }
    }
}

/// A subject as Activity shows it: whitespace collapsed to single spaces.
fn subject_key(subject: &str) -> String {
    subject.split_whitespace().collect::<Vec<_>>().join(" ")
}

impl CalendarWeek {
    pub fn with_span(span: CalendarSpan) -> Self {
        CalendarWeek {
            span,
            ..CalendarWeek::default()
        }
    }

    pub(crate) fn drop_peek_target(&mut self) {
        self.peek_target = None;
    }

    /// True once when a skipped load should run now.
    pub(crate) fn take_pending(&mut self) -> bool {
        std::mem::take(&mut self.pending)
    }
}

fn shift_months(date: NaiveDate, steps: i32) -> NaiveDate {
    if steps >= 0 {
        date.checked_add_months(chrono::Months::new(steps.unsigned_abs()))
    } else {
        date.checked_sub_months(chrono::Months::new(steps.unsigned_abs()))
    }
    .unwrap_or(date)
}

impl CalendarState {
    /// Week layout from the calendar settings and the regional format's first day.
    pub fn calendar_layout(&self) -> WeekLayout {
        self.calendar_prefs
            .layout(app_base::format::regional_first_day())
    }

    pub fn calendar_start(&self) -> NaiveDate {
        self.calendar_week
            .start
            .unwrap_or_else(|| self.calendar_span_start(Local::now().date_naive()))
    }

    /// Start of the visible span's range that contains `date`.
    pub fn calendar_span_start(&self, date: NaiveDate) -> NaiveDate {
        self.calendar_week
            .span
            .start_for(date, &self.calendar_layout())
    }

    /// The dates the grid draws, in column order.
    pub fn calendar_dates(&self) -> Vec<NaiveDate> {
        let span = self.calendar_week.span;
        let start = self.calendar_start();
        if span == CalendarSpan::Agenda {
            let days = AGENDA_DAYS * (1 + self.calendar_week.agenda_steps);
            return start.iter_days().take(days as usize).collect();
        }
        visible_dates(span, start, &self.calendar_layout())
    }

    /// The dates marked in the small month: the agenda has no end, so only its first day.
    pub fn calendar_marked_dates(&self) -> Vec<NaiveDate> {
        match self.calendar_week.span {
            CalendarSpan::Agenda => vec![self.calendar_start()],
            _ => self.calendar_dates(),
        }
    }

    /// Loads the next days of the agenda, asked for when its list is scrolled near the end.
    pub fn extend_agenda(&mut self, cx: &mut Context<Self>) {
        let week = &mut self.calendar_week;
        if week.span != CalendarSpan::Agenda
            || week.loading
            || !week.failures.is_empty()
            || week.agenda_steps >= MAX_AGENDA_STEPS
        {
            return;
        }
        week.agenda_steps += 1;
        self.load_calendar_week(cx);
    }

    /// A list too short to scroll would never ask for more.
    fn fill_agenda(&mut self, cx: &mut Context<Self>) {
        if self.calendar_week.events.len() < SHORT_AGENDA {
            self.extend_agenda(cx);
        }
    }

    pub fn calendar_shows_today(&self) -> bool {
        self.calendar_dates().contains(&Local::now().date_naive())
    }

    pub fn open_calendar(&mut self, cx: &mut Context<Self>) {
        if !self.available(cx) {
            return;
        }
        self.calendar_week.visible = true;
        self.calendar_week.start = Some(self.calendar_start());
        self.request_calendar_scroll_to_now(cx);
        self.load_calendar_week(cx);
    }

    /// The user left the calendar section; stop refreshing its range.
    pub fn close_calendar(&mut self) {
        self.calendar_week.visible = false;
        // A card asked for from Activity must not pop up later over another tab.
        self.leave_peek();
    }

    /// The user moved on from the event opened from Activity: its card is no longer wanted and
    /// a span forced to show it goes back to the user's own.
    fn leave_peek(&mut self) {
        self.calendar_week.peek_target = None;
        if let Some(span) = self.calendar_week.span_before_peek.take() {
            self.calendar_week.span = span;
        }
    }

    /// A closed calendar does not reload, so what a poll found deleted goes from its copies here,
    /// also from those saved for the next time it opens.
    pub(crate) fn drop_deleted_events(&mut self, cx: &mut Context<Self>) {
        let Some(app) = self.app.upgrade() else {
            return;
        };
        let app = app.read(cx);
        let deleted = &app.grid_events.deleted;
        if deleted.is_empty() {
            return;
        }
        let listed = |copy: &CalendarEvent| {
            app.calendar_events
                .iter()
                .any(|event| same_meeting(event, copy))
        };
        // The copy in the other calendar is gone too, if the poll could read that calendar.
        let gone = |copy: &CalendarEvent| {
            deleted.iter().any(|event| {
                let other_copy =
                    app.grid_events.polled.contains(&copy.source) && same_meeting(event, copy);
                same_source_event(event, copy) || (other_copy && !listed(copy))
            })
        };
        let week = &mut self.calendar_week;
        week.source_events.retain(|event| !gone(event));
        week.restored_events.retain(|event| !gone(event));
        self.merge_copies_again();
        self.save_calendar_cache();
        self.report_grid(cx);
    }

    /// A meeting that lost the copy shown for it shows another one that is left.
    fn merge_copies_again(&mut self) {
        let home = store::load_calendar_accounts(&self.store).home;
        let week = &mut self.calendar_week;
        let mut events = merge_fresh_and_restored(
            &week.source_events,
            &week.restored_events,
            home_calendar(&home),
        );
        retain_peek_details(&week.events, &mut events);
        week.events = events;
    }

    /// Reload the visible range after an agenda poll while the calendar is on screen.
    pub(crate) fn refresh_visible_calendar(&mut self, cx: &mut Context<Self>) {
        // After a failed load the card waits for the user's Retry, not for a background
        // refresh that could open it minutes later.
        if !self.calendar_week.failures.is_empty() && !self.calendar_week.loading {
            self.calendar_week.peek_target = None;
        }
        if self.calendar_week.visible && self.calendar_week.start.is_some() {
            self.load_calendar_week(cx);
        }
    }

    /// Retry from the inline notice after a source failed.
    pub fn retry_calendar_week(&mut self, cx: &mut Context<Self>) {
        self.load_calendar_week(cx);
    }

    /// Run a grid load that was skipped because no session existed yet.
    pub(crate) fn run_pending_calendar_load(&mut self, cx: &mut Context<Self>) {
        if self.calendar_week.take_pending() {
            self.load_calendar_week(cx);
        }
    }

    pub fn shift_calendar_week(&mut self, steps: i32, cx: &mut Context<Self>) {
        self.leave_peek();
        let span = self.calendar_week.span;
        let layout = self.calendar_layout();
        self.calendar_week.start = Some(span.shifted(self.calendar_start(), steps, &layout));
        self.request_calendar_scroll_to_now(cx);
        self.load_calendar_week(cx);
    }

    /// Shifts by whole weeks regardless of whether Day, Work week or Week is open.
    pub fn shift_calendar_by_weeks(&mut self, steps: i32, cx: &mut Context<Self>) {
        self.leave_peek();
        let span = self.calendar_week.span;
        let layout = self.calendar_layout();
        let start = self.calendar_start();
        self.calendar_week.start = Some(match span {
            CalendarSpan::Month => span.shifted(start, steps, &layout),
            _ => start + chrono::Duration::weeks(i64::from(steps)),
        });
        self.request_calendar_scroll_to_now(cx);
        self.load_calendar_week(cx);
    }

    /// Shifts by whole months while keeping the active span's grid alignment.
    pub fn shift_calendar_by_months(&mut self, steps: i32, cx: &mut Context<Self>) {
        self.leave_peek();
        let span = self.calendar_week.span;
        let layout = self.calendar_layout();
        let start = self.calendar_start();
        let (first, months) = match self.calendar_week.month_step {
            Some((first, months, shown)) if shown == start => (first, months + steps),
            _ => (start, steps),
        };
        let moved = shift_months(first, months);
        let next = match span {
            CalendarSpan::Month => span.shifted(start, steps, &layout),
            CalendarSpan::WorkWeek | CalendarSpan::Week => {
                crate::call::week_grid::week_start(moved, layout.first_day)
            }
            CalendarSpan::Day | CalendarSpan::Agenda => moved,
        };
        self.calendar_week.start = Some(next);
        self.request_calendar_scroll_to_now(cx);
        // After the call above: it forgets the step, as for any other navigation.
        self.calendar_week.month_step =
            (span != CalendarSpan::Month).then_some((first, months, next));
        self.load_calendar_week(cx);
    }

    pub fn calendar_to_today(&mut self, cx: &mut Context<Self>) {
        self.leave_peek();
        self.calendar_week.start = None;
        self.open_calendar(cx);
    }

    /// Month the mini month shows: the user's own choice, else the visible range.
    pub fn calendar_mini_month_shown(&self) -> NaiveDate {
        self.calendar_mini_month.unwrap_or_else(|| {
            let dates = self.calendar_marked_dates();
            let middle = dates.get(dates.len() / 2).copied();
            first_of_month(middle.unwrap_or_else(|| self.calendar_start()))
        })
    }

    /// Whether its own arrows chose the month, and not the visible range.
    pub fn calendar_mini_month_chosen(&self) -> bool {
        self.calendar_mini_month.is_some()
    }

    pub fn move_calendar_mini_month(&mut self, steps: i32, cx: &mut Context<Self>) {
        let month = self.calendar_mini_month_shown();
        self.calendar_mini_month = Some(shift_months(month, steps));
        self.calendar_changed(cx);
    }

    pub fn toggle_calendar_group_expanded(&mut self, group: &str, cx: &mut Context<Self>) {
        if let Some(index) = self
            .calendar_expanded_groups
            .iter()
            .position(|existing| existing == group)
        {
            self.calendar_expanded_groups.remove(index);
        } else {
            self.calendar_expanded_groups.push(group.to_owned());
        }
        self.calendar_changed(cx);
    }

    pub fn request_calendar_scroll_to_now(&mut self, cx: &mut Context<Self>) {
        // Every navigation lands here: the mini month follows the grid again.
        self.calendar_mini_month = None;
        self.calendar_week.month_step = None;
        self.calendar_week.agenda_steps = 0;
        if self.calendar_week.span == CalendarSpan::Month {
            self.calendar_changed(cx);
            return;
        }
        self.calendar_scroll_to_now = self.calendar_scroll_to_now.wrapping_add(1);
        self.calendar_changed(cx);
    }

    /// Shows the week of an event in the calendar and opens its card once the week has loaded,
    /// as Teams does for a calendar item in Activity. Call before the calendar tab opens.
    pub fn show_calendar_event(
        &mut self,
        start: DateTime<Utc>,
        subjects: Vec<String>,
        cx: &mut Context<Self>,
    ) {
        self.leave_peek();
        let date = start.with_timezone(&Local).date_naive();
        // A work week has no weekend: an event on one opens the full week instead.
        if !visible_dates(
            self.calendar_week.span,
            self.calendar_span_start(date),
            &self.calendar_layout(),
        )
        .contains(&date)
        {
            let previous = std::mem::replace(&mut self.calendar_week.span, CalendarSpan::Week);
            self.calendar_week.span_before_peek.get_or_insert(previous);
        }
        self.calendar_week.start = Some(self.calendar_span_start(date));
        self.calendar_week.month_step = None;
        self.calendar_week.agenda_steps = 0;
        self.calendar_week.peek_target = Some(PeekTarget {
            start,
            subjects,
            after_request: self.calendar_week.request,
        });
        if self.calendar_week.visible {
            self.load_calendar_week(cx);
        }
    }

    fn open_peek_target(&mut self, cx: &mut Context<Self>) {
        let Some(target) = &self.calendar_week.peek_target else {
            return;
        };
        // Cached events, events of an earlier visit, and the kept events of a source that failed
        // may stand beside the event asked for without showing it; only the events of a source
        // that answered after the click are complete. Demo weeks load at once.
        let week = &self.calendar_week;
        let answered_since = self.mode.demo
            || (!week.from_cache && !week.loading && week.request > target.after_request);
        let complete = |event: &CalendarEvent| {
            answered_since
                && !week
                    .failures
                    .iter()
                    .any(|failure| failure.source == event.source)
        };
        if let Some(event) = target.find(&week.events, complete).cloned() {
            self.calendar_week.peek_target = None;
            self.request_calendar_event_peek(event, cx);
        }
    }

    /// Reminders and the meeting banner also look at the events of the grid.
    pub(crate) fn report_grid(&self, cx: &mut Context<Self>) {
        let week = &self.calendar_week;
        self.update_app(cx, |state, cx| {
            state.set_grid_events(&week.events, week.from_cache, cx)
        });
    }

    fn calendar_changed(&mut self, cx: &mut Context<Self>) {
        self.open_peek_target(cx);
        self.report_grid(cx);
        cx.notify();
    }

    /// Span chosen from the view menu; remembered as the last used span.
    pub fn set_calendar_span(&mut self, span: CalendarSpan, cx: &mut Context<Self>) {
        let anchor = self.date_in_view();
        self.calendar_week.peek_target = None;
        self.calendar_week.span_before_peek = None;
        self.calendar_week.span = span;
        self.calendar_week.agenda_steps = 0;
        self.calendar_week.start = Some(self.calendar_span_start(anchor));
        self.calendar_mini_month = None;
        if self.calendar_prefs.last_span != span {
            self.calendar_prefs.last_span = span;
            self.save_prefs();
        }
        if crate::call::calendar_now::shows_hour_grid(span) {
            self.request_calendar_scroll_to_now(cx);
        }
        self.load_calendar_week(cx);
    }

    /// The date that stays in view when the calendar switches to another span.
    fn date_in_view(&self) -> NaiveDate {
        let today = Local::now().date_naive();
        let start = self.calendar_start();
        // A month also draws some days of the months around it.
        let (first, shows_today) = if self.calendar_week.span == CalendarSpan::Month {
            let month = month_shown(start);
            (month, first_of_month(today) == month)
        } else {
            (start, self.calendar_shows_today())
        };
        if shows_today { today } else { first }
    }

    pub fn show_calendar_date(&mut self, date: NaiveDate, cx: &mut Context<Self>) {
        self.leave_peek();
        self.calendar_week.start = Some(self.calendar_span_start(date));
        self.request_calendar_scroll_to_now(cx);
        self.load_calendar_week(cx);
    }

    pub fn show_calendar_day(&mut self, date: NaiveDate, cx: &mut Context<Self>) {
        self.calendar_week.span_before_peek = None;
        self.calendar_week.span = CalendarSpan::Day;
        self.show_calendar_date(date, cx);
    }

    pub(crate) fn load_calendar_week(&mut self, cx: &mut Context<Self>) {
        if !self.available(cx) {
            return;
        }
        let start = self.calendar_start();
        let (from, to) = dates_range(&self.calendar_dates(), Local);
        if self.mode.demo {
            let mut events = demo_events(demo_anchor());
            // Demo meetings sit Monday to Friday of the week the grid shows.
            // The Monday inside the first shown week, whatever day the week starts on.
            let dates = self.calendar_dates();
            let anchor = if self.calendar_week.span == CalendarSpan::Agenda {
                // It starts with today: on a weekend the next meetings are after it.
                start + Duration::days(2)
            } else {
                dates.get(6).or(dates.last()).copied().unwrap_or(start)
            };
            let monday = week_start(anchor, Weekday::Mon);
            events.extend(demo_week(monday));
            events.extend(demo_other_calendars(
                &store::load_calendar_accounts(&self.store),
                monday,
            ));
            self.load_demo_people(monday);
            if let Some(app) = self.app.upgrade() {
                let state = app.read(cx);
                events.extend(state.demo_meetings.iter().cloned());
                state.apply_demo_edits(&mut events);
            }
            crate::demo::add_organizer_addresses(&mut events);
            events.retain(|event| event.end > from && event.start < to);
            events.sort_by_key(|event| (event.start, event.end));
            self.calendar_week.events = events;
            self.calendar_changed(cx);
            // The week is complete: an event from Activity that is not in it stays closed.
            self.calendar_week.peek_target = None;
            return;
        }
        // More days of the agenda: the events shown stay until the answer is there.
        let grown = self.calendar_week.span == CalendarSpan::Agenda
            && (self.calendar_week.range).is_some_and(|shown| shown.0 == from && shown.1 < to);
        if grown {
            self.calendar_week.range = Some((from, to));
        } else if self.calendar_week.range != Some((from, to)) {
            self.calendar_week.range = Some((from, to));
            let (sources, restored) = cached_source_events(&self.store, from, to);
            // The cache holds no answer under way: a failed reply leaves these copies.
            self.forget_grid_answers(&sources);
            self.forget_grid_answers(&restored);
            let accounts = store::load_calendar_accounts(&self.store);
            self.calendar_week.events =
                merge_fresh_and_restored(&sources, &restored, home_calendar(&accounts.home));
            self.calendar_week.source_events = sources;
            self.calendar_week.restored_events = restored;
            self.calendar_week.from_cache = true;
            self.calendar_week.failures.clear();
            self.calendar_changed(cx);
        }
        self.load_people_calendars((from, to), cx);
        // Grid load needs only the signed-in session, never the calling engine.
        let (engine, personal) = (self.engine(cx), self.personal_session(cx));
        if engine.is_none() && personal.is_none() {
            self.calendar_week.pending = true;
            return;
        }
        self.calendar_week.request += 1;
        let request = self.calendar_week.request;
        self.calendar_week.loading = true;
        self.calendar_changed(cx);
        let teams_account = self.account.clone();
        let store = self.store.clone();
        let log = self.diagnostics.clone();
        let receiver = crate::runtime::spawn(async move {
            let started = Instant::now();
            let accounts = store::load_calendar_accounts(&store);
            // The sources do not depend on each other, so fetch them together: a load takes
            // as long as the slowest source, not the sum. A fetch that refreshes account data
            // works on its own copy and merges only its own part back.
            let outlook = async {
                if !accounts.outlook_selected {
                    return None;
                }
                let result = match (&engine, &personal) {
                    (Some(engine), _) => {
                        let calendar = Calendar::new(engine.remote().session());
                        calendar.calendar_view(from, to).await
                    }
                    (None, personal) => {
                        let session = personal.as_ref()?;
                        chatsvc::personal::calendar_view(session, from, to).await
                    }
                };
                Some(
                    result
                        .map(|events| (events, Vec::new()))
                        .map_err(|error| error.to_string()),
                )
            };
            let google = async {
                if !accounts.has_google() {
                    return None;
                }
                let mut fetched_accounts = accounts.clone();
                let mut failed = Vec::new();
                let result = crate::google_calendar_sync::fetch_google_events(
                    &teams_account,
                    &store,
                    &mut fetched_accounts,
                    from,
                    to,
                    &mut failed,
                    &log,
                )
                .await;
                if result.is_ok() {
                    // Keep only refreshed tokens: a toggle made meanwhile must survive.
                    let merge_store = store.clone();
                    let _ = tokio::task::spawn_blocking(move || {
                        let _turn = store::keyring_lock();
                        store::merge_google_tokens(&merge_store, &fetched_accounts)
                    })
                    .await;
                }
                Some((result, failed))
            };
            let caldav = async {
                if !accounts.has_caldav() {
                    return None;
                }
                let mut fetched_accounts = accounts.clone();
                let result =
                    crate::caldav_sync::fetch_caldav_events(&mut fetched_accounts, from, to).await;
                if result.is_ok() {
                    let merge_store = store.clone();
                    let _ = tokio::task::spawn_blocking(move || {
                        let _turn = store::keyring_lock();
                        store::merge_caldav_metadata(&merge_store, &fetched_accounts)
                    })
                    .await;
                }
                Some(result)
            };
            let ics = async {
                if !accounts.has_ics() {
                    return None;
                }
                Some(crate::ics_sync::fetch_ics_events(&accounts, from, to).await)
            };
            // The mailbox's other calendars and the group calendars, read through Graph.
            // Refusals for lack of permission stay out of the failures.
            let other_outlook = async {
                let calendar = Calendar::new(engine.as_ref()?.remote().session());
                let (events, failure) = crate::outlook_calendar_sync::fetch_other_outlook_events(
                    &calendar, &store, from, to, &log,
                )
                .await;
                Some(Ok((events, failure.into_iter().collect())))
            };
            let (outlook, google, caldav, ics, other_outlook) =
                tokio::join!(outlook, google, caldav, ics, other_outlook);
            let (google, failed_google) = google.unzip();
            // The two store merges above hold the keyring turn, so they never interleave.
            // Results go in a fixed source order, whichever finished first.
            let mut combined = Vec::new();
            let mut failures = Vec::new();
            let no_sign_in = |_: &str| false;
            let own = match engine {
                Some(_) => CalendarSource::Outlook,
                None => CalendarSource::Personal,
            };
            let outlook_count = take_source(outlook, own, no_sign_in, &mut combined, &mut failures);
            let google_count = take_source(
                google,
                CalendarSource::Google,
                crate::google_calendar_sync::needs_sign_in,
                &mut combined,
                &mut failures,
            );
            for failure in &mut failures {
                if matches!(failure.source, CalendarSource::Google) {
                    failure.message = crate::google_calendar_sync::localize_error(&failure.message);
                }
            }
            let caldav_count = take_source(
                caldav,
                CalendarSource::CalDav,
                no_sign_in,
                &mut combined,
                &mut failures,
            );
            take_source(
                ics,
                CalendarSource::Ics,
                no_sign_in,
                &mut combined,
                &mut failures,
            );
            take_source(
                other_outlook,
                CalendarSource::OutlookOther,
                no_sign_in,
                &mut combined,
                &mut failures,
            );
            log.record(load_summary(
                from,
                to,
                outlook_count,
                google_count,
                caldav_count,
                started.elapsed().as_millis(),
                &failures,
            ));
            (
                combined,
                failures,
                failed_google.unwrap_or_default(),
                accounts.home,
            )
        });
        cx.spawn(async move |this, cx| {
            let loaded = receiver.await.unwrap_or_else(|_| {
                (
                    Vec::new(),
                    vec![CalendarLoadFailure {
                        source: CalendarSource::Outlook,
                        message: app_base::ui_locale::tr("calls.notice.calendar_load_failed"),
                        sign_in: false,
                    }],
                    Vec::new(),
                    store::CalendarAccounts::default().home,
                )
            });
            this.update(cx, |state, cx| {
                if state.calendar_week.request != request {
                    return;
                }
                state.calendar_week.loading = false;
                let (mut fresh, failures, failed_google, home) = loaded;
                let previous_sources = state.take_previous_events();
                retain_peek_details(&previous_sources, &mut fresh);
                let restored =
                    failed_source_events(&previous_sources, &fresh, &failures, &failed_google);
                let events = merge_fresh_and_restored(&fresh, &restored, home_calendar(&home));
                state.forget_grid_answers(&fresh);
                state.calendar_week.source_events = fresh;
                state.calendar_week.restored_events = restored;
                state.calendar_week.events = events;
                state.calendar_week.failures = failures;
                state.calendar_week.from_cache = false;
                state.save_calendar_cache();
                // The header date changes even when the events do not.
                state.calendar_changed(cx);
                // The server answered: an event from Activity that is not there stays closed.
                // After a failure the card waits for Retry.
                if state.calendar_week.failures.is_empty() {
                    state.calendar_week.peek_target = None;
                }
                state.fill_agenda(cx);
            })
            .ok();
        })
        .detach();
    }
}

#[derive(serde::Serialize, serde::Deserialize)]
struct CachedSourceEvent {
    #[serde(flatten)]
    event: CalendarEvent,
    // Legacy calendar rows are still readable as fresh, without a migration.
    #[serde(default)]
    restored: bool,
    /// The row's series master id is its own source's. Rows saved before may carry one that a
    /// merge lent from another event, which a series reply or forward would answer: read without.
    #[serde(default)]
    own_master: bool,
}

fn cached_source_events(
    store: &store::Store,
    from: DateTime<Utc>,
    to: DateTime<Utc>,
) -> (Vec<CalendarEvent>, Vec<CalendarEvent>) {
    let payloads = match store.cached_calendar_events(from, to) {
        Ok(payloads) => payloads,
        Err(error) => {
            log::warn!("calendar cache not read: {error}");
            return (Vec::new(), Vec::new());
        }
    };
    let mut fresh = Vec::new();
    let mut restored = Vec::new();
    for mut row in payloads
        .iter()
        .filter_map(|payload| serde_json::from_str::<CachedSourceEvent>(payload).ok())
    {
        if !row.own_master {
            row.event.series_master_id = None;
        }
        if row.restored {
            restored.push(row.event);
        } else {
            fresh.push(row.event);
        }
    }
    let count = fresh.len() + restored.len();
    if count < payloads.len() {
        log::warn!(
            "calendar cache: {} of {} events unreadable",
            payloads.len() - count,
            payloads.len()
        );
    }
    (fresh, restored)
}

#[cfg(test)]
pub(crate) fn cached_events(
    store: &store::Store,
    from: DateTime<Utc>,
    to: DateTime<Utc>,
) -> Vec<CalendarEvent> {
    let (fresh, restored) = cached_source_events(store, from, to);
    fresh.into_iter().chain(restored).collect()
}

impl CalendarState {
    /// The events of the last load, without those of a calendar that was turned off since. Own
    /// calendars that are only hidden keep theirs.
    fn take_previous_events(&mut self) -> Vec<CalendarEvent> {
        let mut events = std::mem::take(&mut self.calendar_week.source_events);
        events.append(&mut self.calendar_week.restored_events);
        let accounts = store::load_calendar_accounts(&self.store);
        events.retain(|event| !is_unticked(&accounts, event));
        events
    }

    pub(crate) fn save_calendar_cache(&self) {
        let Some((from, to)) = self.calendar_week.range else {
            return;
        };
        if self.mode.demo {
            return;
        }
        let store = self.store.clone();
        // A copy with a reply under way is saved with the answer from before it.
        let confirmed = |events: &[CalendarEvent]| -> Vec<CalendarEvent> {
            events
                .iter()
                .map(|event| CalendarEvent {
                    response: self.confirmed_answer(event).unwrap_or(event.response),
                    ..event.clone()
                })
                .collect()
        };
        let events = confirmed(&self.calendar_week.source_events);
        let restored = confirmed(&self.calendar_week.restored_events);
        let writer = self.cache_writer.clone();
        writer.queue(CacheSave {
            from,
            to,
            events,
            restored,
        });
        drop(crate::runtime::spawn(async move {
            writer.write_next(&store);
        }));
    }

    pub(crate) fn forget_calendar_cache(&mut self) {
        if let Err(error) = self.cache_writer.clear(&self.store) {
            log::warn!("calendar cache not cleared: {error}");
        }
    }
}

struct CacheSave {
    from: DateTime<Utc>,
    to: DateTime<Utc>,
    events: Vec<CalendarEvent>,
    restored: Vec<CalendarEvent>,
}

/// Writes the saves of the cache in the order they were made, whichever task runs first.
#[derive(Default)]
pub(crate) struct CacheWriter {
    waiting: Mutex<VecDeque<CacheSave>>,
    writing: Mutex<()>,
}

impl CacheWriter {
    fn queue(&self, save: CacheSave) {
        self.waiting.lock().unwrap().push_back(save);
    }

    pub(crate) fn write_next(&self, store: &store::Store) {
        let _writing = self.writing.lock().unwrap();
        let next = self.waiting.lock().unwrap().pop_front();
        if let Some(save) = next {
            save_cached_events(store, save.from, save.to, &save.events, &save.restored);
        }
    }

    /// Empties the cache; saves made before do not come back.
    fn clear(&self, store: &store::Store) -> store::Result<()> {
        self.waiting.lock().unwrap().clear();
        let _writing = self.writing.lock().unwrap();
        store.clear_calendar_events()
    }
}

fn save_cached_events(
    store: &store::Store,
    from: DateTime<Utc>,
    to: DateTime<Utc>,
    events: &[CalendarEvent],
    restored: &[CalendarEvent],
) {
    let rows: Vec<store::CachedCalendarEvent> = events
        .iter()
        .map(|event| (event, false))
        .chain(restored.iter().map(|event| (event, true)))
        .filter_map(|(event, restored)| {
            Some(store::CachedCalendarEvent {
                key: cache_key(event),
                start: event.start,
                end: event.end,
                payload: serde_json::to_string(&CachedSourceEvent {
                    event: event.clone(),
                    restored,
                    own_master: true,
                })
                .ok()?,
            })
        })
        .collect();
    let now = Utc::now();
    let keep = (
        now - Duration::days(CACHE_KEEP_DAYS),
        now + Duration::days(CACHE_KEEP_AHEAD_DAYS),
    );
    if let Err(error) = store.replace_calendar_events(from, to, &rows, keep) {
        log::warn!("calendar cache not saved: {error}");
    }
}

fn cache_key(event: &CalendarEvent) -> String {
    format!(
        "{}:{}:{}:{}@{}",
        event.source.label(),
        event.account_id.as_deref().unwrap_or_default(),
        event.calendar_id.as_deref().unwrap_or_default(),
        event.object_id,
        event.start.timestamp()
    )
}

/// Whether the box of the account's calendar that holds the event is off now.
fn is_unticked(accounts: &store::CalendarAccounts, event: &CalendarEvent) -> bool {
    let (Some(account), Some(calendar)) = (&event.account_id, &event.calendar_id) else {
        return false;
    };
    let ticked = match event.source {
        CalendarSource::Google => accounts.google_account(account).and_then(|account| {
            let mut calendars = account.calendars.iter();
            calendars
                .find(|it| it.id == *calendar)
                .map(|it| it.selected)
        }),
        CalendarSource::CalDav => accounts.caldav_account(account).and_then(|account| {
            let mut calendars = account.calendars.iter();
            calendars
                .find(|it| it.id == *calendar)
                .map(|it| it.selected)
        }),
        _ => None,
    };
    ticked == Some(false)
}

/// A source that failed keeps its previous events on screen instead of blanking the week.
/// When the round already returned some events for that source (partial calendar failure),
/// previous events are left out so successful calendars are not duplicated. For Google the
/// calendars that failed are known, so exactly their previous events stay.
fn failed_source_events(
    previous: &[CalendarEvent],
    events: &[CalendarEvent],
    failures: &[CalendarLoadFailure],
    failed_google: &[FailedCalendar],
) -> Vec<CalendarEvent> {
    let calendar_failed = |event: &CalendarEvent| {
        failed_google.iter().any(|(account, calendar)| {
            event.account_id.as_ref() == Some(account)
                && event.calendar_id.as_ref() == Some(calendar)
        })
    };
    previous
        .iter()
        .filter(|event| {
            failures.iter().any(|failure| {
                event.source == failure.source
                    && if failure.source == CalendarSource::Google && !failed_google.is_empty() {
                        calendar_failed(event)
                    } else {
                        !events.iter().any(|fresh| fresh.source == failure.source)
                    }
            })
        })
        .filter(|old| !events.iter().any(|fresh| same_source_event(fresh, old)))
        .cloned()
        .collect()
}

fn merge_fresh_and_restored(
    fresh: &[CalendarEvent],
    restored: &[CalendarEvent],
    home: Option<chatsvc::HomeCalendar<'_>>,
) -> Vec<CalendarEvent> {
    let mut events = chatsvc::merge_calendar_events(fresh.to_vec(), home);
    let restored = chatsvc::merge_calendar_events(restored.to_vec(), home);
    // Against the fresh copies too: a merged meeting keeps one copy's iCal UID, and a kept copy
    // may carry another's.
    let restored: Vec<_> = restored
        .into_iter()
        .filter(|old| {
            !events
                .iter()
                .chain(fresh)
                .any(|current| chatsvc::same_meeting(current, old))
        })
        .collect();
    events.extend(restored);
    events.sort_by_key(|event| (event.start, event.end));
    events
}

#[cfg(test)]
fn keep_failed_sources(
    previous: &[CalendarEvent],
    events: Vec<CalendarEvent>,
    failures: &[CalendarLoadFailure],
    failed_google: &[FailedCalendar],
) -> Vec<CalendarEvent> {
    let restored = failed_source_events(previous, &events, failures, failed_google);
    merge_fresh_and_restored(&events, &restored, None)
}

/// One source's fetch result: events plus partial failures, or the error that stopped it.
type SourceFetch = Option<Result<(Vec<CalendarEvent>, Vec<String>), String>>;

/// Adds one source's events and failures; returns its event count when it loaded.
fn take_source(
    fetched: SourceFetch,
    source: CalendarSource,
    needs_sign_in: fn(&str) -> bool,
    events: &mut Vec<CalendarEvent>,
    failures: &mut Vec<CalendarLoadFailure>,
) -> Option<usize> {
    let failure = |message: String| CalendarLoadFailure {
        source,
        sign_in: needs_sign_in(&message),
        message,
    };
    match fetched? {
        Ok((found, partial)) => {
            let count = found.len();
            events.extend(found);
            failures.extend(partial.into_iter().map(failure));
            Some(count)
        }
        Err(message) => {
            failures.push(failure(message));
            None
        }
    }
}

/// One diagnostics line per grid load, so an empty week can be traced to its cause.
pub(crate) fn load_summary(
    from: chrono::DateTime<chrono::Utc>,
    to: chrono::DateTime<chrono::Utc>,
    outlook: Option<usize>,
    google: Option<usize>,
    caldav: Option<usize>,
    elapsed_ms: u128,
    failures: &[CalendarLoadFailure],
) -> String {
    let count = |value: Option<usize>| value.map_or_else(|| "-".to_owned(), |n| n.to_string());
    let mut line = format!(
        "calendar grid: {}..{} outlook={} google={} caldav={} in {elapsed_ms} ms",
        from.format("%Y-%m-%dT%H:%MZ"),
        to.format("%Y-%m-%dT%H:%MZ"),
        count(outlook),
        count(google),
        count(caldav),
    );
    for failure in failures {
        line.push_str(&format!(
            "; {} failed: {}",
            failure.source.label(),
            failure.message.chars().take(160).collect::<String>()
        ));
    }
    line
}

fn home_calendar(home: &store::CalendarRef) -> Option<chatsvc::HomeCalendar<'_>> {
    use store::CalendarProvider;
    let source = match home.provider {
        CalendarProvider::Outlook => CalendarSource::Outlook,
        CalendarProvider::Google => CalendarSource::Google,
        CalendarProvider::CalDav => CalendarSource::CalDav,
    };
    Some(chatsvc::HomeCalendar {
        source,
        account_id: home.account_id.as_str(),
        calendar_id: home.calendar_id.as_str(),
    })
}

/// Only Outlook lists its events without the details that opening the card reads. What another
/// calendar leaves out was removed there. `previous` holds the events of each source, not the
/// merged ones: a merged Outlook event can show details of its Google copy.
fn retain_peek_details(previous: &[CalendarEvent], events: &mut [CalendarEvent]) {
    for event in events.iter_mut().filter(|event| event.source.is_outlook()) {
        let Some(old) = previous
            .iter()
            .find(|candidate| same_source_event(candidate, event))
        else {
            continue;
        };
        if event.body_preview.is_none() {
            event.body_preview = old.body_preview.clone();
        }
        if event.body_html.is_none() {
            event.body_html = old.body_html.clone();
        }
        if event.attendees.is_empty() {
            event.attendees = old.attendees.clone();
        }
        if event.location.is_none() {
            event.location = old.location.clone();
        }
        if event.response_counts.is_none() {
            event.response_counts = old.response_counts;
        }
        if event.series_master_id.is_none() {
            event.series_master_id = old.series_master_id.clone();
        }
        if event.reminders.is_empty() {
            event.reminders = old.reminders.clone();
        }
        if event.reminder.is_none() {
            event.reminder = old.reminder;
        }
        if event.allow_time_proposals.is_none() {
            event.allow_time_proposals = old.allow_time_proposals;
        }
        if event.sensitivity_label.is_none() {
            event.sensitivity_label = old.sensitivity_label;
        }
        if event.appointment.is_none() {
            event.appointment = old.appointment;
        }
        if event.source_link.is_none() {
            event.source_link = old.source_link.clone();
        }
        if event.web_link.is_none() {
            event.web_link = old.web_link.clone();
        }
        if event.calendar_name.is_none() {
            event.calendar_name = old.calendar_name.clone();
        }
        if old.series {
            event.series = true;
        }
    }
}

/// Demo: all-day events of the other calendars that are on, in the week of `monday`.
fn demo_other_calendars(
    accounts: &store::CalendarAccounts,
    monday: NaiveDate,
) -> Vec<CalendarEvent> {
    let entries: [(&str, &str, i64, i64); 5] = [
        ("demo-holidays", "Winter holiday", 2, 1),
        ("demo-birthdays", "Lena Brandt's birthday", 4, 1),
        ("demo-group-vacation", "Jonas Ortega: vacation", 0, 2),
        ("demo-group-design", "Design review week", 1, 3),
        ("demo-group-marketing", "Campaign launch", 3, 1),
    ];
    entries
        .iter()
        .filter_map(|(calendar_id, subject, day, days)| {
            let calendar = accounts.outlook_calendars.iter().find(|calendar| {
                calendar.id == *calendar_id && calendar.selected && !calendar.no_access
            })?;
            let start = (monday + Duration::days(*day))
                .and_time(chrono::NaiveTime::MIN)
                .and_utc();
            Some(CalendarEvent {
                object_id: format!("{calendar_id}-{day}"),
                subject: (*subject).to_owned(),
                start,
                end: start + Duration::days(*days),
                all_day: true,
                show_as: ShowAs::Free,
                source: CalendarSource::OutlookOther,
                sources: vec![CalendarSource::OutlookOther],
                account_id: Some(if calendar.group { "group" } else { "mailbox" }.to_owned()),
                calendar_id: Some(calendar.id.clone()),
                calendar_name: Some(calendar.name.clone()),
                ..CalendarEvent::default()
            })
        })
        .collect()
}

fn demo_show_as(subject: &str, response: ResponseType) -> ShowAs {
    match response {
        _ if subject.starts_with("Following: ") || subject.starts_with("Canceled: ") => {
            ShowAs::Free
        }
        ResponseType::Tentative | ResponseType::NotResponded => ShowAs::Tentative,
        _ => ShowAs::Busy,
    }
}

fn demo_week(monday: NaiveDate) -> Vec<CalendarEvent> {
    let slots: [(&str, &str, i64, i64, i64, ResponseType); 9] = [
        (
            "Team standup",
            "Mara Lindqvist",
            0,
            9 * 60 + 30,
            15,
            ResponseType::Accepted,
        ),
        (
            "Release review",
            "Jonas Ortega",
            0,
            11 * 60,
            60,
            ResponseType::Organizer,
        ),
        (
            "Customer sync",
            "Priya Nair",
            0,
            11 * 60 + 30,
            60,
            ResponseType::NotResponded,
        ),
        (
            "Team standup",
            "Mara Lindqvist",
            1,
            9 * 60 + 30,
            15,
            ResponseType::Accepted,
        ),
        (
            "Architecture deep dive",
            "Lena Brandt",
            2,
            14 * 60,
            90,
            ResponseType::Tentative,
        ),
        (
            "Q4 all-hands",
            "Jonas Ortega",
            3,
            10 * 60,
            30,
            ResponseType::Accepted,
        ),
        (
            "Following: Design office hours",
            "Lena Brandt",
            3,
            13 * 60,
            60,
            ResponseType::Tentative,
        ),
        (
            "Sprint retro",
            "Mara Lindqvist",
            4,
            15 * 60,
            60,
            ResponseType::Accepted,
        ),
        (
            "Canceled: Vendor check-in",
            "Priya Nair",
            2,
            11 * 60,
            30,
            ResponseType::NotResponded,
        ),
    ];
    slots
        .iter()
        .enumerate()
        .map(|(index, (subject, organizer, day, minute, length, response))| {
            let start =
                local_midnight(monday + Duration::days(*day), Local) + Duration::minutes(*minute);
            CalendarEvent {
                object_id: format!("demo-week-{index}"),
                subject: (*subject).to_owned(),
                start,
                end: start + Duration::minutes(*length),
                all_day: false,
                cancelled: subject.starts_with("Canceled: "),
                online: true,
                join_url: Some(format!(
                    "https://teams.microsoft.com/l/meetup-join/19%3ameeting_demoweek{index}%40thread.v2/0?context=%7b%22Tid%22%3a%22demo-tenant%22%2c%22Oid%22%3a%22demo-me%22%7d"
                )),
                thread_id: None,
                organizer_name: Some((*organizer).to_owned()),
                organizer_address: None,
                ical_uid: None,
                show_as: demo_show_as(subject, *response),
                dial_in: None,
                response: *response,
                categories: demo_categories(subject),
                reminder: Some(chatsvc::EventReminder::MinutesBefore(15)),
                allow_time_proposals: Some(true),
                ..Default::default()
            }
        })
        .map(|mut event| {
            if event.subject == "Q4 all-hands" {
                with_demo_details(&mut event);
            }
            if event.subject == "Release review" {
                event.attendees = with_people(&DEMO_REVIEWERS);
                // Every week, so there is always a next one to plan.
                event.series = true;
            }
            if event.cancelled {
                event.location = Some("Microsoft Teams meeting".to_owned());
                event.thread_id = Some("19:meeting_demovendor@thread.v2".to_owned());
                event.response_counts = Some(chatsvc::AttendeeResponseCounts {
                    not_responded: 4,
                    ..Default::default()
                });
            }
            event
        })
        .chain(demo_all_day(monday))
        .collect()
}

const DEMO_REVIEWERS: [&str; 4] = [
    "Mara Lindqvist",
    "Priya Nair",
    "Lea Schneider",
    "Lena Brandt",
];

fn with_people(names: &[&str]) -> Vec<EventAttendee> {
    let accepted = |name: &&str| EventAttendee {
        name: (*name).to_owned(),
        address: None,
        response: ResponseType::Accepted,
        required: true,
    };
    names.iter().map(accepted).collect()
}

fn demo_categories(subject: &str) -> Vec<String> {
    let name = match subject {
        "Release review" => "Blue category",
        "Customer sync" => "Green category",
        "Sprint retro" => "Purple category",
        _ => return Vec::new(),
    };
    vec![name.to_owned()]
}

/// The demo's categories as the mailbox would list them.
pub(crate) fn demo_outlook_categories() -> Vec<graph::OutlookCategory> {
    let mut categories: Vec<_> = demo_category_presets()
        .into_iter()
        .map(|(name, preset)| graph::OutlookCategory {
            name,
            preset: Some(preset),
        })
        .collect();
    categories.sort_by(|one, other| one.name.cmp(&other.name));
    categories
}

/// The demo's categories with their Outlook color presets.
pub fn demo_category_presets() -> std::collections::HashMap<String, u8> {
    [
        ("Blue category", 7),
        ("Green category", 4),
        ("Purple category", 8),
    ]
    .into_iter()
    .map(|(name, preset)| (name.to_owned(), preset))
    .collect()
}

/// All-day events for the demo: one runs Thursday to the next Monday, so it crosses into the
/// next week row of the month view; one is a single day.
fn demo_all_day(monday: NaiveDate) -> Vec<CalendarEvent> {
    let all_day = |id: &str, subject: &str, first: i64, days: i64, show_as: ShowAs| CalendarEvent {
        object_id: format!("demo-week-{id}"),
        subject: subject.to_owned(),
        start: (monday + Duration::days(first))
            .and_time(chrono::NaiveTime::MIN)
            .and_utc(),
        end: (monday + Duration::days(first + days))
            .and_time(chrono::NaiveTime::MIN)
            .and_utc(),
        all_day: true,
        show_as,
        // Own entries: no Accept or Decline offered on them.
        response: ResponseType::Organizer,
        ..Default::default()
    };
    vec![
        all_day("offsite", "Team offsite", 3, 5, ShowAs::WorkingElsewhere),
        all_day("away", "Lena Brandt away", 1, 1, ShowAs::OutOfOffice),
    ]
}

/// One demo meeting with the roster and description a real invite has, for the details view.
fn with_demo_details(event: &mut CalendarEvent) {
    event.sensitivity_label = Some(crate::call::demo::DEMO_SENSITIVITY_LABEL);
    let attendee = |name: &str, response: ResponseType, required: bool| EventAttendee {
        name: name.to_owned(),
        address: None,
        response,
        required,
    };
    event.attendees = vec![
        attendee("Jonas Ortega", ResponseType::Organizer, true),
        attendee(crate::demo::DEMO_USER_NAME, ResponseType::Accepted, true),
        attendee("Mara Lindqvist", ResponseType::Accepted, true),
        attendee("Priya Nair", ResponseType::Accepted, true),
        attendee("Lea Schneider", ResponseType::NotResponded, true),
        attendee("Lena Brandt", ResponseType::NotResponded, false),
    ];
    event.location = Some("Microsoft Teams meeting".to_owned());
    event.body_html = Some(format!(
        "<p>Q4 all-hands follow-up and the hiring plan.</p>\
         <p><img src=\"{banner}\" alt=\"Q4 all-hands banner\" width=\"360\" height=\"96\"></p>\
         <p>Use the button below to join the all-hands session.</p>\
         <p><a href=\"https://teams.microsoft.com/meet/1234567890123?p=demoDemoDemoDemoDemoDemoDemoDemo\"><img src=\"{click}\" alt=\"Click here\" width=\"180\" height=\"48\"></a></p>\
         <p>________________________________________________________________________________</p>\
         <p><b>Microsoft Teams meeting</b></p>\
         <p><span style=\"font-size:24px\">Join: <a href=\"https://teams.microsoft.com/meet/1234567890123?p=demoDemoDemoDemoDemoDemoDemoDemo\">https://teams.microsoft.com/meet/1234567890123?p=demoDemoDemoDemoDemoDemoDemoDemo</a></span></p>\
         <p>Meeting ID: 123 456 789 0<br>Passcode: demo</p>",
        banner = DEMO_ALLHANDS_BANNER,
        click = DEMO_ALLHANDS_BUTTON,
    ));
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use chatsvc::{CalendarEvent, CalendarSource};
    use chrono::{TimeZone, Utc};
    use gpui_kit::TestAppContext;
    use store::Store;

    use super::{
        CalendarLoadFailure, cached_events, dates_range, keep_failed_sources, load_summary,
        save_cached_events, take_source, with_demo_details,
    };
    use crate::app_state::Mode;
    use crate::test_support::calendar_with;

    fn event(id: &str, source: CalendarSource, hour: u32) -> CalendarEvent {
        let start = Utc.with_ymd_and_hms(2026, 11, 16, hour, 0, 0).unwrap();
        CalendarEvent {
            object_id: id.into(),
            subject: id.into(),
            start,
            end: start + chrono::Duration::minutes(30),
            source,
            ..Default::default()
        }
    }

    #[gpui_kit::test]
    fn a_month_back_returns_to_where_a_month_forward_left(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let store = Arc::new(Store::open_in_memory().unwrap());
        let mode = Mode {
            demo: true,
            ..Mode::default()
        };
        let (_app_state, app) = calendar_with(store, mode, cx);
        use crate::call::week_grid::CalendarSpan;
        let date = |month, day| chrono::NaiveDate::from_ymd_opt(2026, month, day).unwrap();
        cx.update(|cx| {
            app.update(cx, |state, cx| {
                for (span, from) in [
                    (CalendarSpan::Week, date(3, 9)),
                    (CalendarSpan::WorkWeek, date(3, 30)),
                    (CalendarSpan::Day, date(1, 31)),
                ] {
                    state.set_calendar_span(span, cx);
                    state.show_calendar_date(from, cx);
                    let from = state.calendar_start();
                    state.shift_calendar_by_months(1, cx);
                    state.shift_calendar_by_months(1, cx);
                    state.shift_calendar_by_months(-1, cx);
                    state.shift_calendar_by_months(-1, cx);
                    assert_eq!(state.calendar_start(), from, "{span:?}");
                }
                let month_before = |day: chrono::NaiveDate| {
                    day.checked_sub_months(chrono::Months::new(1)).unwrap()
                };
                state.set_calendar_span(CalendarSpan::Week, cx);
                state.show_calendar_date(date(3, 9), cx);
                state.shift_calendar_by_months(1, cx);
                state.show_calendar_date(date(4, 6), cx);
                let expected = state.calendar_span_start(month_before(state.calendar_start()));
                state.shift_calendar_by_months(-1, cx);
                assert_eq!(state.calendar_start(), expected, "after a picked date");
                state.show_calendar_date(date(3, 9), cx);
                state.shift_calendar_by_months(1, cx);
                state.set_calendar_span(CalendarSpan::Day, cx);
                let expected = month_before(state.calendar_start());
                state.shift_calendar_by_months(-1, cx);
                assert_eq!(state.calendar_start(), expected, "after another view");
            })
        });
    }

    #[gpui_kit::test]
    fn the_shown_range_stays_when_a_setting_or_the_view_changes(cx: &mut TestAppContext) {
        use crate::call::week_grid::{CalendarSpan, month_shown};
        cx.update(gpui_kit::init);
        let store = Arc::new(Store::open_in_memory().unwrap());
        let mode = Mode {
            demo: true,
            ..Mode::default()
        };
        let (_app_state, app) = calendar_with(store, mode, cx);
        let march = |day| chrono::NaiveDate::from_ymd_opt(2026, 3, day).unwrap();
        cx.update(|cx| {
            app.update(cx, |state, cx| {
                state.set_calendar_span(CalendarSpan::Month, cx);
                state.show_calendar_date(march(15), cx);
                state.update_calendar_prefs(|_| (), cx);
                assert_eq!(month_shown(state.calendar_start()), march(1));
                state.set_calendar_span(CalendarSpan::Month, cx);
                assert_eq!(month_shown(state.calendar_start()), march(1));
                state.set_calendar_span(CalendarSpan::Day, cx);
                assert_eq!(state.calendar_start(), march(1));
            })
        });
    }

    /// The order of a click in Activity: the event is chosen while the calendar is closed,
    /// then the calendar tab opens.
    #[gpui_kit::test]
    fn an_event_from_activity_opens_its_week_and_its_card(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let store = Arc::new(Store::open_in_memory().unwrap());
        let mode = Mode {
            demo: true,
            ..Mode::default()
        };
        let (_app_state, app) = calendar_with(store, mode, cx);
        cx.update(|cx| {
            app.update(cx, |state, cx| {
                state.shift_calendar_week(3, cx);
                let wanted = state
                    .calendar_week
                    .events
                    .iter()
                    .find(|event| !event.cancelled)
                    .cloned()
                    .expect("a demo event");
                state.calendar_to_today(cx);
                state.close_calendar();
                assert!(state.take_calendar_event_peek_request().is_none());
                state.show_calendar_event(wanted.start, vec![wanted.subject.clone()], cx);
                state.open_calendar(cx);
                assert_eq!(
                    state.take_calendar_event_peek_request(),
                    Some(wanted.clone())
                );
                let date = wanted.start.with_timezone(&chrono::Local).date_naive();
                assert!(state.calendar_dates().contains(&date));
            })
        });
    }

    #[gpui_kit::test]
    fn an_event_from_activity_opens_from_the_cached_week_before_the_session(
        cx: &mut TestAppContext,
    ) {
        cx.update(gpui_kit::init);
        let store = Arc::new(Store::open_in_memory().unwrap());
        let (_app_state, app) = calendar_with(store.clone(), Mode::default(), cx);
        cx.update(|cx| {
            app.update(cx, |state, cx| {
                let date = chrono::Local::now().date_naive() + chrono::Duration::days(21);
                let start = state.calendar_span_start(date);
                state.calendar_week.start = Some(start);
                let (from, to) = dates_range(&state.calendar_dates(), chrono::Local);
                state.calendar_week.start = None;
                let mut cached = event("review", CalendarSource::Outlook, 9);
                cached.start = from + chrono::Duration::hours(30);
                cached.end = cached.start + chrono::Duration::minutes(30);
                save_cached_events(&store, from, to, std::slice::from_ref(&cached), &[]);
                state.show_calendar_event(cached.start, vec![cached.subject.clone()], cx);
                state.open_calendar(cx);
                assert!(state.calendar_week.from_cache);
                assert_eq!(state.take_calendar_event_peek_request(), Some(cached));
            })
        });
    }

    #[test]
    fn an_activity_time_in_milliseconds_finds_a_finer_calendar_time() {
        let mut event = event("Review", CalendarSource::Outlook, 9);
        event.start += chrono::Duration::nanoseconds(1_234_567);
        let start =
            chrono::DateTime::from_timestamp_millis(event.start.timestamp_millis()).unwrap();
        let target = super::PeekTarget {
            start,
            subjects: Vec::new(),
            after_request: 0,
        };
        assert_eq!(
            target.find(std::slice::from_ref(&event), |_| true),
            Some(&event)
        );
    }

    #[test]
    fn a_cached_week_opens_only_the_event_the_activity_names() {
        let other = event("Standup", CalendarSource::Outlook, 9);
        let target = super::PeekTarget {
            start: other.start,
            subjects: vec!["Review".into()],
            after_request: 0,
        };
        // The cache may miss the new event: its lone neighbour is no match yet.
        assert_eq!(target.find(std::slice::from_ref(&other), |_| false), None);
        // The server's week is complete: the one event starting then is it.
        assert_eq!(
            target.find(std::slice::from_ref(&other), |_| true),
            Some(&other)
        );
    }

    #[test]
    fn an_activity_subject_matches_the_event_whatever_its_spacing() {
        let review = event("Design  review ", CalendarSource::Outlook, 9);
        let standup = event("Standup", CalendarSource::Outlook, 9);
        let events = [review.clone(), standup];
        // Activity collapses the preview's whitespace; the calendar keeps the original.
        let target = super::PeekTarget {
            start: review.start,
            subjects: vec!["Design review".into()],
            after_request: 0,
        };
        assert_eq!(target.find(&events, |_| true), Some(&review));
        // A cached week trusts only the subject.
        assert_eq!(
            target.find(std::slice::from_ref(&review), |_| false),
            Some(&review)
        );
        // Two events with the same subject at the same time: neither is the one asked for.
        let twin = event("Design review", CalendarSource::Google, 9);
        let events = [review, twin];
        assert_eq!(target.find(&events, |_| true), None);
    }

    #[gpui_kit::test]
    fn a_new_meeting_dialog_drops_the_card_waiting_from_activity(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let store = Arc::new(Store::open_in_memory().unwrap());
        let (app_state, app) = calendar_with(store, Mode::default(), cx);
        let start = chrono::Utc::now() + chrono::Duration::days(14);
        cx.update(|cx| {
            app.update(cx, |state, cx| {
                state.show_calendar_event(start, vec!["Later".into()], cx);
                state.open_calendar(cx);
            });
        });
        app_state.update(cx, |state, cx| state.drop_calendar_event_peek_target(cx));
        cx.run_until_parked();
        cx.update(|cx| {
            app.update(cx, |state, cx| {
                let mut late = event("Later", CalendarSource::Outlook, 9);
                late.start = start;
                state.calendar_week.events = vec![late];
                state.calendar_changed(cx);
                assert!(state.take_calendar_event_peek_request().is_none());
            })
        });
    }

    #[gpui_kit::test]
    fn a_weekend_event_from_activity_opens_a_week_that_shows_it(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let store = Arc::new(Store::open_in_memory().unwrap());
        let (_app_state, app) = calendar_with(store, Mode::default(), cx);
        cx.update(|cx| {
            app.update(cx, |state, cx| {
                state.calendar_week.span = super::CalendarSpan::WorkWeek;
                let mut date = chrono::Local::now().date_naive() + chrono::Duration::days(7);
                while chrono::Datelike::weekday(&date) != chrono::Weekday::Sat {
                    date += chrono::Duration::days(1);
                }
                let start = date
                    .and_hms_opt(10, 0, 0)
                    .unwrap()
                    .and_local_timezone(chrono::Local)
                    .unwrap()
                    .with_timezone(&chrono::Utc);
                state.show_calendar_event(start, vec!["Offsite".into()], cx);
                assert!(state.calendar_dates().contains(&date));
            })
        });
    }

    #[gpui_kit::test]
    fn a_failed_load_keeps_the_card_asked_for_from_activity(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let store = Arc::new(Store::open_in_memory().unwrap());
        let (_app_state, app) = calendar_with(store, Mode::default(), cx);
        cx.update(|cx| {
            app.update(cx, |state, cx| {
                let start = chrono::Utc::now() + chrono::Duration::days(14);
                // The Activity row's text is not the event subject: only the lone-event rule
                // finds it.
                state.show_calendar_event(start, vec!["Invited you".into()], cx);
                state.open_calendar(cx);
                let mut late = event("Later", CalendarSource::Outlook, 9);
                late.start = start;
                // A week shown from an earlier visit is no answer to the click.
                state.calendar_week.from_cache = false;
                state.calendar_week.events = vec![late.clone()];
                state.calendar_changed(cx);
                assert!(state.take_calendar_event_peek_request().is_none());
                // The load fails.
                state.calendar_week.request += 1;
                state.calendar_week.failures = vec![CalendarLoadFailure {
                    source: CalendarSource::Outlook,
                    message: "offline".into(),
                    sign_in: false,
                }];
                state.calendar_changed(cx);
                assert!(state.take_calendar_event_peek_request().is_none());
                // Retry answers with the week: its card opens.
                state.calendar_week.request += 1;
                state.calendar_week.failures.clear();
                state.calendar_changed(cx);
                assert_eq!(state.take_calendar_event_peek_request(), Some(late));
            })
        });
    }

    #[gpui_kit::test]
    fn a_card_the_user_opens_wins_over_one_waiting_from_activity(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let store = Arc::new(Store::open_in_memory().unwrap());
        let (_app_state, app) = calendar_with(store, Mode::default(), cx);
        cx.update(|cx| {
            app.update(cx, |state, cx| {
                let start = chrono::Utc::now() + chrono::Duration::days(14);
                state.show_calendar_event(start, vec!["Later".into()], cx);
                state.open_calendar(cx);
                let own = event("Standup", CalendarSource::Outlook, 9);
                state.request_calendar_event_peek(own.clone(), cx);
                assert_eq!(state.take_calendar_event_peek_request(), Some(own));
                let mut late = event("Later", CalendarSource::Outlook, 9);
                late.start = start;
                state.calendar_week.events = vec![late];
                state.calendar_changed(cx);
                assert!(state.take_calendar_event_peek_request().is_none());
            })
        });
    }

    #[gpui_kit::test]
    fn a_partly_failed_week_opens_only_the_event_the_activity_names(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let store = Arc::new(Store::open_in_memory().unwrap());
        let (_app_state, app) = calendar_with(store, Mode::default(), cx);
        cx.update(|cx| {
            app.update(cx, |state, cx| {
                let start = chrono::Utc::now() + chrono::Duration::days(14);
                state.show_calendar_event(start, vec!["New review".into()], cx);
                state.open_calendar(cx);
                state.calendar_week.from_cache = false;
                state.calendar_week.failures = vec![CalendarLoadFailure {
                    source: CalendarSource::Outlook,
                    message: "offline".into(),
                    sign_in: false,
                }];
                // The failed source kept its older events: a lone one at that time is no match.
                let mut kept = event("Standup", CalendarSource::Outlook, 9);
                kept.start = start;
                state.calendar_week.events = vec![kept];
                state.calendar_changed(cx);
                assert!(state.take_calendar_event_peek_request().is_none());
                // A background refresh while a load still runs keeps the card.
                state.calendar_week.loading = true;
                state.refresh_visible_calendar(cx);
                assert!(state.calendar_week.peek_target.is_some());
                // A background refresh after the failed load gives the card up.
                state.calendar_week.loading = false;
                state.refresh_visible_calendar(cx);
                let mut wanted = event("New review", CalendarSource::Outlook, 9);
                wanted.start = start;
                state.calendar_week.failures.clear();
                state.calendar_week.events = vec![wanted];
                state.calendar_changed(cx);
                assert!(state.take_calendar_event_peek_request().is_none());
            })
        });
    }

    #[test]
    fn a_failed_source_leaves_the_lone_event_rule_to_the_sources_that_answered() {
        let outlook = event("Standup", CalendarSource::Outlook, 9);
        let target = super::PeekTarget {
            start: outlook.start,
            subjects: vec!["Review".into()],
            after_request: 0,
        };
        let failed = [CalendarSource::Google];
        let answered = |event: &CalendarEvent| !failed.contains(&event.source);
        assert_eq!(
            target.find(std::slice::from_ref(&outlook), answered),
            Some(&outlook)
        );
        let mut google = outlook.clone();
        google.source = CalendarSource::Google;
        assert_eq!(target.find(std::slice::from_ref(&google), answered), None);
    }

    #[gpui_kit::test]
    fn the_work_week_comes_back_after_a_weekend_event_from_activity(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let store = Arc::new(Store::open_in_memory().unwrap());
        let (_app_state, app) = calendar_with(store, Mode::default(), cx);
        cx.update(|cx| {
            app.update(cx, |state, cx| {
                state.calendar_week.span = super::CalendarSpan::WorkWeek;
                let mut date = chrono::Local::now().date_naive() + chrono::Duration::days(7);
                while chrono::Datelike::weekday(&date) != chrono::Weekday::Sun {
                    date += chrono::Duration::days(1);
                }
                let start = date
                    .and_hms_opt(10, 0, 0)
                    .unwrap()
                    .and_local_timezone(chrono::Local)
                    .unwrap()
                    .with_timezone(&chrono::Utc);
                state.show_calendar_event(start, vec!["Offsite".into()], cx);
                assert_eq!(state.calendar_week.span, super::CalendarSpan::Week);
                state.shift_calendar_week(1, cx);
                assert_eq!(state.calendar_week.span, super::CalendarSpan::WorkWeek);
                state.show_calendar_event(start, vec!["Offsite".into()], cx);
                state.close_calendar();
                assert_eq!(state.calendar_week.span, super::CalendarSpan::WorkWeek);
                // A span the user picks meanwhile is theirs to keep.
                state.show_calendar_event(start, vec!["Offsite".into()], cx);
                state.set_calendar_span(super::CalendarSpan::Day, cx);
                state.close_calendar();
                assert_eq!(state.calendar_week.span, super::CalendarSpan::Day);
            })
        });
    }

    #[gpui_kit::test]
    fn leaving_the_calendar_drops_the_card_asked_for_from_activity(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let store = Arc::new(Store::open_in_memory().unwrap());
        let (_app_state, app) = calendar_with(store, Mode::default(), cx);
        cx.update(|cx| {
            app.update(cx, |state, cx| {
                let start = chrono::Utc::now() + chrono::Duration::days(14);
                state.show_calendar_event(start, vec!["Later".into()], cx);
                state.open_calendar(cx);
                state.close_calendar();
                let mut late = event("Later", CalendarSource::Outlook, 9);
                late.start = start;
                state.calendar_week.events = vec![late];
                state.calendar_changed(cx);
                assert!(state.take_calendar_event_peek_request().is_none());
            })
        });
    }

    #[gpui_kit::test]
    fn a_load_before_the_session_runs_once_the_session_is_there(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let store = Arc::new(Store::open_in_memory().unwrap());
        let (_app_state, app) = calendar_with(store, Mode::default(), cx);
        cx.update(|cx| {
            app.update(cx, |state, cx| {
                state.open_calendar(cx);
                assert!(state.calendar_week.visible);
                assert!(state.calendar_week.take_pending());
                assert!(!state.calendar_week.take_pending());
            })
        });
    }

    #[gpui_kit::test]
    fn the_calendar_opens_with_the_cached_week_before_the_session(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let store = Arc::new(Store::open_in_memory().unwrap());
        let (_app_state, app) = calendar_with(store.clone(), Mode::default(), cx);
        cx.update(|cx| {
            app.update(cx, |state, cx| {
                let (from, to) = dates_range(&state.calendar_dates(), chrono::Local);
                let mut cached = event("standup", CalendarSource::Outlook, 9);
                cached.start = from + chrono::Duration::hours(9);
                cached.end = cached.start + chrono::Duration::minutes(15);
                save_cached_events(&store, from, to, std::slice::from_ref(&cached), &[]);
                state.open_calendar(cx);
                assert_eq!(state.calendar_week.events, vec![cached]);
                assert!(state.calendar_week.from_cache);
            })
        });
    }

    #[test]
    fn a_saved_range_replaces_what_was_cached_for_it() {
        let store = Store::open_in_memory().unwrap();
        let from = Utc.with_ymd_and_hms(2026, 11, 16, 0, 0, 0).unwrap();
        let to = from + chrono::Duration::days(7);
        let outlook = event("outlook", CalendarSource::Outlook, 9);
        let google = event("google", CalendarSource::Google, 10);
        save_cached_events(&store, from, to, &[outlook, google.clone()], &[]);
        save_cached_events(&store, from, to, std::slice::from_ref(&google), &[]);
        assert_eq!(cached_events(&store, from, to), vec![google]);
    }

    #[test]
    fn cache_saves_are_written_in_the_order_they_were_made() {
        let store = Store::open_in_memory().unwrap();
        let from = Utc.with_ymd_and_hms(2026, 11, 16, 0, 0, 0).unwrap();
        let to = from + chrono::Duration::days(7);
        let save = |hour| super::CacheSave {
            from,
            to,
            events: vec![event("outlook", CalendarSource::Outlook, hour)],
            restored: Vec::new(),
        };
        let writer = super::CacheWriter::default();
        writer.queue(save(9));
        writer.queue(save(10));
        writer.write_next(&store);
        writer.write_next(&store);
        assert_eq!(cached_events(&store, from, to), save(10).events);

        writer.queue(save(11));
        writer.clear(&store).unwrap();
        writer.write_next(&store);
        assert!(cached_events(&store, from, to).is_empty());
    }

    #[gpui_kit::test]
    fn a_guest_org_neither_opens_nor_loads_the_calendar(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let store = Arc::new(Store::open_in_memory().unwrap());
        let (app_state, app) = calendar_with(store, Mode::default(), cx);
        cx.update(|cx| {
            app_state.update(cx, |state, _| {
                let guest = "11111111-2222-3333-4444-555555555555";
                state.orgs.active = Some(guest.into());
                state.orgs.list.push(app_base::orgs::Org {
                    id: guest.into(),
                    name: "Contoso".into(),
                    guest: true,
                    member: false,
                });
            });
            app.update(cx, |state, cx| {
                state.open_calendar(cx);
                state.retry_calendar_week(cx);
                assert!(!state.calendar_week.visible);
                assert!(!state.calendar_week.take_pending());
            })
        });
    }

    #[gpui_kit::test]
    fn a_poll_reloads_the_grid_only_while_the_calendar_is_shown(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let store = Arc::new(Store::open_in_memory().unwrap());
        let (_app_state, app) = calendar_with(store, Mode::default(), cx);
        cx.update(|cx| {
            app.update(cx, |state, cx| {
                state.open_calendar(cx);
                state.calendar_week.take_pending();
                state.close_calendar();
                state.refresh_visible_calendar(cx);
                assert!(!state.calendar_week.take_pending());
                state.open_calendar(cx);
                state.calendar_week.take_pending();
                state.refresh_visible_calendar(cx);
                assert!(state.calendar_week.take_pending());
            })
        });
    }

    #[gpui_kit::test]
    fn navigating_asks_the_grid_to_align_again(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let store = Arc::new(Store::open_in_memory().unwrap());
        let (_app_state, app) = calendar_with(store, Mode::default(), cx);
        cx.update(|cx| {
            app.update(cx, |state, cx| {
                state.open_calendar(cx);
                let opened = state.calendar_scroll_to_now;
                state.shift_calendar_week(1, cx);
                assert_ne!(state.calendar_scroll_to_now, opened);
                let shifted = state.calendar_scroll_to_now;
                state.show_calendar_date(chrono::Local::now().date_naive(), cx);
                assert_ne!(state.calendar_scroll_to_now, shifted);
            })
        });
    }

    #[test]
    fn the_demo_event_body_has_a_banner_and_a_linked_click_image() {
        let mut event = CalendarEvent::default();
        with_demo_details(&mut event);
        let html = event.body_html.unwrap();
        let images: Vec<(Option<String>, Option<String>)> = teams_core::calendar_body_parts(&html)
            .into_iter()
            .filter_map(|part| match part {
                teams_core::CalendarBodyPart::Image { link, alt, .. } => Some((link, alt)),
                teams_core::CalendarBodyPart::Content(_) => None,
            })
            .collect();
        assert_eq!(images.len(), 2);
        assert_eq!(images[0].1.as_deref(), Some("Q4 all-hands banner"));
        assert_eq!(
            images[1].0.as_deref(),
            Some(
                "https://teams.microsoft.com/meet/1234567890123?p=demoDemoDemoDemoDemoDemoDemoDemo"
            )
        );
        assert_eq!(images[1].1.as_deref(), Some("Click here"));
    }

    #[gpui_kit::test]
    fn demo_week_fills_the_visible_work_week(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let store = Arc::new(Store::open_in_memory().unwrap());
        let mode = Mode {
            demo: true,
            ..Mode::default()
        };
        let (_app_state, app) = calendar_with(store, mode, cx);
        cx.update(|cx| {
            app.update(cx, |state, cx| {
                state.open_calendar(cx);
                let dates = state.calendar_dates();
                let days = crate::call::week_grid::week_days(
                    &state.calendar_week.events,
                    &dates,
                    chrono::Local,
                );
                let blocks: usize = days.iter().map(|day| day.blocks.len()).sum();
                assert!(
                    blocks >= 8,
                    "dates {dates:?}, events {}, blocks {blocks}",
                    state.calendar_week.events.len()
                );
            })
        });
    }

    #[test]
    fn a_failed_source_keeps_its_previous_events() {
        let previous = vec![
            event("outlook-old", CalendarSource::Outlook, 9),
            event("google-old", CalendarSource::Google, 10),
        ];
        let fresh = vec![event("google-new", CalendarSource::Google, 8)];
        let failures = [CalendarLoadFailure {
            source: CalendarSource::Outlook,
            message: "HTTP 503".into(),
            sign_in: false,
        }];
        let ids: Vec<_> = keep_failed_sources(&previous, fresh.clone(), &failures, &[])
            .into_iter()
            .map(|event| event.object_id)
            .collect();
        assert_eq!(ids, ["google-new", "outlook-old"]);
        let ids: Vec<_> = keep_failed_sources(&previous, fresh, &[], &[])
            .into_iter()
            .map(|event| event.object_id)
            .collect();
        assert_eq!(ids, ["google-new"]);
    }

    #[test]
    fn a_partial_source_failure_does_not_duplicate_fresh_events() {
        let previous = vec![
            event("caldav-old-a", CalendarSource::CalDav, 9),
            event("caldav-old-b", CalendarSource::CalDav, 10),
        ];
        let fresh = vec![event("caldav-new", CalendarSource::CalDav, 8)];
        let failures = [CalendarLoadFailure {
            source: CalendarSource::CalDav,
            message: "CalDAV Work: timeout".into(),
            sign_in: false,
        }];
        let ids: Vec<_> = keep_failed_sources(&previous, fresh, &failures, &[])
            .into_iter()
            .map(|event| event.object_id)
            .collect();
        assert_eq!(ids, ["caldav-new"]);
    }

    #[test]
    fn only_the_meetings_of_a_calendar_that_is_off_are_dropped() {
        let calendar = |id: &str, selected| store::CalDavCalendarInfo {
            id: id.into(),
            summary: id.into(),
            selected,
            writable: true,
            color: None,
        };
        let accounts = store::CalendarAccounts {
            caldav_accounts: vec![store::CalDavAccount {
                id: "account".into(),
                url: "https://example.com".into(),
                username: "dana".into(),
                display_name: String::new(),
                calendars: vec![calendar("on", true), calendar("off", false)],
                user_addresses: Vec::new(),
                schedule_outbox: None,
            }],
            ..store::CalendarAccounts::default()
        };
        let unticked = |account: &str, calendar: &str, source| {
            let event = CalendarEvent {
                account_id: Some(account.into()),
                calendar_id: Some(calendar.into()),
                ..event("id", source, 9)
            };
            super::is_unticked(&accounts, &event)
        };
        assert!(unticked("account", "off", CalendarSource::CalDav));
        assert!(!unticked("account", "on", CalendarSource::CalDav));
        assert!(!unticked("account", "new", CalendarSource::CalDav));
        assert!(!unticked("other", "off", CalendarSource::CalDav));
        assert!(!unticked("account", "off", CalendarSource::Outlook));
    }

    #[gpui_kit::test]
    fn hidden_own_calendars_keep_their_events_for_a_failed_load(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let store = Arc::new(Store::open_in_memory().unwrap());
        let calendar = |id: &str, selected| store::GoogleCalendarInfo {
            id: id.into(),
            summary: id.into(),
            selected,
            primary: false,
        };
        let mut accounts = store::load_calendar_accounts(&store);
        accounts.google_accounts = vec![store::GoogleAccount {
            id: "account".into(),
            email: String::new(),
            calendars: vec![calendar("on", true), calendar("off", false)],
            tokens: Default::default(),
        }];
        store::save_calendar_accounts(&store, &accounts).unwrap();
        let (_app, state) = calendar_with(store, Mode::default(), cx);
        let in_calendar = |calendar: &str| CalendarEvent {
            account_id: Some("account".into()),
            calendar_id: Some(calendar.into()),
            ..event(calendar, CalendarSource::Google, 9)
        };
        let kept = state.update(cx, |state, cx| {
            state.calendar_week.source_events = vec![in_calendar("on")];
            state.calendar_week.restored_events = vec![in_calendar("off")];
            state.hide_own_calendars(cx);
            assert!(!state.own_calendars_shown());
            state.take_previous_events()
        });
        let kept: Vec<_> = kept.iter().map(|event| event.object_id.as_str()).collect();
        assert_eq!(kept, ["on"]);
    }

    #[test]
    fn a_failed_google_calendar_keeps_only_its_own_events() {
        let in_calendar = |id: &str, calendar: &str, hour| CalendarEvent {
            account_id: Some("account".into()),
            calendar_id: Some(calendar.into()),
            ..event(id, CalendarSource::Google, hour)
        };
        let previous = vec![
            in_calendar("deleted", "loaded", 9),
            in_calendar("kept", "failed", 10),
        ];
        let failures = [CalendarLoadFailure {
            source: CalendarSource::Google,
            message: "HTTP 503".into(),
            sign_in: false,
        }];
        let failed = [("account".to_owned(), "failed".to_owned())];
        let ids = |fresh| -> Vec<String> {
            keep_failed_sources(&previous, fresh, &failures, &failed)
                .into_iter()
                .map(|event| event.object_id)
                .collect()
        };
        assert_eq!(ids(Vec::new()), ["kept"]);
        assert_eq!(ids(vec![in_calendar("new", "loaded", 8)]), ["new", "kept"]);
    }

    #[test]
    fn failed_google_contributor_stays_available_after_a_deduplicated_refresh() {
        let copy = |id: &str, account: &str| CalendarEvent {
            account_id: Some(account.into()),
            calendar_id: Some("calendar".into()),
            ical_uid: Some("shared-meeting".into()),
            ..event(id, CalendarSource::Google, 9)
        };
        let a = copy("a", "account-a");
        let b = copy("b", "account-b");
        let previous = vec![a.clone(), b.clone()];
        let home = chatsvc::HomeCalendar {
            source: CalendarSource::Google,
            account_id: "account-b",
            calendar_id: "calendar",
        };
        let merged = chatsvc::merge_calendar_events(previous.clone(), Some(home));
        assert_eq!(merged[0].object_id, "b");
        let failure = CalendarLoadFailure {
            source: CalendarSource::Google,
            message: "HTTP 503".into(),
            sign_in: false,
        };
        let failed = [("account-a".to_owned(), "calendar".to_owned())];
        let restored = super::failed_source_events(&previous, &[], &[failure.clone()], &failed);
        assert_eq!(restored, [a.clone()]);
        let visible = super::merge_fresh_and_restored(&[b.clone()], &restored, Some(home));
        assert_eq!(visible.len(), 1);
        assert_eq!(visible[0].object_id, "b");
        // Even when the failed calendar was the configured home, the fresh copy wins.
        let failed_home = chatsvc::HomeCalendar {
            account_id: "account-a",
            ..home
        };
        let visible = super::merge_fresh_and_restored(&[b], &restored, Some(failed_home));
        assert_eq!(visible[0].object_id, "b");
        let visible = super::merge_fresh_and_restored(&[], &restored, Some(home));
        assert_eq!(visible, [a]);
    }

    #[test]
    fn a_row_cached_before_keeps_no_series_master() {
        let store = Store::open_in_memory().unwrap();
        let from = Utc.with_ymd_and_hms(2026, 11, 16, 0, 0, 0).unwrap();
        let to = from + chrono::Duration::days(7);
        let saved = CalendarEvent {
            series_master_id: Some("master".into()),
            ..event("saved", CalendarSource::Outlook, 9)
        };
        save_cached_events(&store, from, to, std::slice::from_ref(&saved), &[]);
        assert_eq!(cached_events(&store, from, to), vec![saved.clone()]);
        // Saved before rows said their master is their own: a merge may have lent it.
        let legacy = CalendarEvent {
            object_id: "legacy".into(),
            ..saved
        };
        let row = store::CachedCalendarEvent {
            key: super::cache_key(&legacy),
            start: legacy.start,
            end: legacy.end,
            payload: serde_json::to_string(&legacy).unwrap(),
        };
        let keep = (
            from - chrono::Duration::days(400),
            to + chrono::Duration::days(400),
        );
        store
            .replace_calendar_events(from, to, &[row], keep)
            .unwrap();
        let read = cached_events(&store, from, to);
        assert_eq!(read[0].object_id, "legacy");
        assert_eq!(read[0].series_master_id, None);
    }

    #[test]
    fn a_kept_copy_matches_a_merged_meeting_by_any_of_its_uids() {
        let join = Some("https://teams.microsoft.com/l/meetup-join/x".to_owned());
        let copy =
            |id: &str, source, calendar: &str, uid: &str, join: Option<String>| CalendarEvent {
                calendar_id: Some(calendar.into()),
                ical_uid: Some(uid.into()),
                join_url: join,
                ..event(id, source, 9)
            };
        let fresh = [
            copy(
                "g1",
                CalendarSource::Google,
                "work",
                "google-uid",
                join.clone(),
            ),
            copy(
                "o1",
                CalendarSource::Outlook,
                "outlook",
                "outlook-uid",
                join,
            ),
        ];
        // Another Google calendar failed: its copy of the meeting has no join link.
        let kept = [copy(
            "g2",
            CalendarSource::Google,
            "team",
            "google-uid",
            None,
        )];
        let merged = super::merge_fresh_and_restored(&fresh, &kept, None);
        assert_eq!(merged.len(), 1);
        assert_eq!(merged[0].object_id, "o1");
    }

    #[test]
    fn cached_week_preserves_distinct_calendar_copies() {
        let store = Store::open_in_memory().unwrap();
        let event_a = CalendarEvent {
            account_id: Some("account".into()),
            calendar_id: Some("calendar-a".into()),
            ical_uid: Some("shared-meeting".into()),
            ..event("event", CalendarSource::Google, 9)
        };
        let event_b = CalendarEvent {
            calendar_id: Some("calendar-b".into()),
            ..event_a.clone()
        };
        let from = event_a.start - chrono::Duration::hours(1);
        let to = event_a.end + chrono::Duration::hours(1);
        save_cached_events(&store, from, to, &[event_b.clone()], &[event_a.clone()]);
        let (fresh, restored) = super::cached_source_events(&store, from, to);
        assert_eq!(fresh, [event_b.clone()]);
        assert_eq!(restored, [event_a]);
        let home = chatsvc::HomeCalendar {
            source: CalendarSource::Google,
            account_id: "account",
            calendar_id: "calendar-a",
        };
        assert_eq!(
            super::merge_fresh_and_restored(&fresh, &restored, Some(home)),
            [event_b]
        );
    }

    #[test]
    fn the_load_summary_names_counts_and_failures() {
        let from = Utc.with_ymd_and_hms(2026, 11, 15, 23, 0, 0).unwrap();
        let to = Utc.with_ymd_and_hms(2026, 11, 20, 23, 0, 0).unwrap();
        let failures = [CalendarLoadFailure {
            source: CalendarSource::Google,
            message: "client_secret is missing".into(),
            sign_in: false,
        }];
        assert_eq!(
            load_summary(from, to, Some(3), None, None, 412, &failures),
            "calendar grid: 2026-11-15T23:00Z..2026-11-20T23:00Z outlook=3 google=- caldav=- in 412 ms; \
             Google failed: client_secret is missing"
        );
    }

    #[test]
    fn only_outlook_events_keep_details_that_a_reload_leaves_out() {
        use CalendarSource::{CalDav, Google, Ics, Outlook, OutlookOther};
        for source in [Outlook, Google, CalDav, Ics, OutlookOther] {
            for new_location in [None, Some("Room 2".to_owned())] {
                let fresh = CalendarEvent {
                    location: new_location,
                    ..event("meeting", source, 9)
                };
                let mut previous = fresh.clone();
                with_demo_details(&mut previous);
                previous.body_preview = Some("Agenda".into());
                previous.response_counts = Some(chatsvc::AttendeeResponseCounts::default());
                previous.reminders = vec![10];
                previous.series = true;
                previous.series_master_id = Some("series".into());

                let mut reloaded = [fresh.clone()];
                super::retain_peek_details(std::slice::from_ref(&previous), &mut reloaded);
                let expected = if source == Outlook {
                    CalendarEvent {
                        location: fresh.location.or(previous.location.clone()),
                        ..previous
                    }
                } else {
                    fresh
                };
                assert_eq!(reloaded, [expected], "{source:?}");
            }
        }
    }

    #[test]
    fn sources_add_events_and_failures_in_source_order() {
        let mut events = Vec::new();
        let mut failures = Vec::new();
        let sign_in = |message: &str| message.starts_with("token");
        let no_sign_in = |_: &str| false;
        let outlook = take_source(
            Some(Ok((
                vec![event("outlook", CalendarSource::Outlook, 9)],
                Vec::new(),
            ))),
            CalendarSource::Outlook,
            no_sign_in,
            &mut events,
            &mut failures,
        );
        let google = take_source(
            Some(Ok((
                vec![event("google", CalendarSource::Google, 10)],
                vec!["token expired".into()],
            ))),
            CalendarSource::Google,
            sign_in,
            &mut events,
            &mut failures,
        );
        let caldav = take_source(
            Some(Err("server down".into())),
            CalendarSource::CalDav,
            no_sign_in,
            &mut events,
            &mut failures,
        );
        let ics = take_source(
            None,
            CalendarSource::Ics,
            no_sign_in,
            &mut events,
            &mut failures,
        );

        assert_eq!(
            (outlook, google, caldav, ics),
            (Some(1), Some(1), None, None)
        );
        let ids: Vec<&str> = events
            .iter()
            .map(|event| event.object_id.as_str())
            .collect();
        assert_eq!(ids, ["outlook", "google"]);
        assert_eq!(
            failures,
            [
                CalendarLoadFailure {
                    source: CalendarSource::Google,
                    message: "token expired".into(),
                    sign_in: true,
                },
                CalendarLoadFailure {
                    source: CalendarSource::CalDav,
                    message: "server down".into(),
                    sign_in: false,
                },
            ]
        );
    }
}
