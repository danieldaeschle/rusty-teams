use std::cmp::Reverse;

use chatsvc::{CalendarEvent, ResponseType, ShowAs};

pub use crate::calendar_prefs::WeekendWorkWeek;
pub use app_base::month_grid::{MONTH_GRID_DAYS, first_of_month, month_grid_start, week_start};
use chrono::{
    DateTime, Datelike, Duration, Months, NaiveDate, NaiveTime, Offset, TimeZone, Utc, Weekday,
};

pub const MINUTES_PER_DAY: i64 = 24 * 60;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WeekBlock {
    pub event_index: usize,
    pub start_minute: i64,
    pub end_minute: i64,
    pub lane: usize,
    pub lanes: usize,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WeekDay {
    pub date: NaiveDate,
    pub all_day: Vec<usize>,
    pub blocks: Vec<WeekBlock>,
}

/// How weeks are laid out: first day, work days, and what Work week shows on a day off.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WeekLayout {
    pub first_day: Weekday,
    pub work_days: Vec<Weekday>,
    pub weekend: WeekendWorkWeek,
}

impl Default for WeekLayout {
    fn default() -> Self {
        WeekLayout {
            first_day: Weekday::Mon,
            work_days: vec![
                Weekday::Mon,
                Weekday::Tue,
                Weekday::Wed,
                Weekday::Thu,
                Weekday::Fri,
            ],
            weekend: WeekendWorkWeek::NextWeek,
        }
    }
}

impl WeekLayout {
    pub fn is_work_day(&self, day: Weekday) -> bool {
        self.work_days.contains(&day)
    }

    /// Work days, or Monday to Friday when none are set (an empty work week shows nothing).
    fn effective_work_days(&self) -> Vec<Weekday> {
        if self.work_days.is_empty() {
            WeekLayout::default().work_days
        } else {
            self.work_days.clone()
        }
    }

    /// The seven weekdays in order from the first day.
    pub fn weekdays(&self) -> [Weekday; 7] {
        let mut day = self.first_day;
        std::array::from_fn(|_| {
            let current = day;
            day = day.succ();
            current
        })
    }
}

/// The days the agenda loads at a time.
pub const AGENDA_DAYS: i64 = 28;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CalendarSpan {
    Day,
    #[default]
    WorkWeek,
    Week,
    Month,
    /// The events from a day on as one list.
    Agenda,
}

impl CalendarSpan {
    pub const ALL: [CalendarSpan; 5] = [
        CalendarSpan::Day,
        CalendarSpan::WorkWeek,
        CalendarSpan::Week,
        CalendarSpan::Month,
        CalendarSpan::Agenda,
    ];

    /// Locale key of the span's name (`calendar.view.span_*`).
    pub fn label_key(self) -> &'static str {
        match self {
            CalendarSpan::Day => "calendar.view.span_day",
            CalendarSpan::WorkWeek => "calendar.view.span_work_week",
            CalendarSpan::Week => "calendar.view.span_week",
            CalendarSpan::Month => "calendar.view.span_month",
            CalendarSpan::Agenda => "calendar.view.span_agenda",
        }
    }

    pub fn label(self) -> String {
        app_base::ui_locale::tr(self.label_key())
    }

    /// First date of the range that contains `date`.
    pub fn start_for(self, date: NaiveDate, layout: &WeekLayout) -> NaiveDate {
        match self {
            CalendarSpan::Day | CalendarSpan::Agenda => date,
            CalendarSpan::WorkWeek => work_week_for(date, layout),
            CalendarSpan::Week => week_start(date, layout.first_day),
            CalendarSpan::Month => month_grid_start(date, layout.first_day),
        }
    }

    /// Start of the range that keeps today, or most of the `shown` dates, once `layout` has changed.
    pub fn realigned(
        self,
        start: NaiveDate,
        shown: &[NaiveDate],
        today: NaiveDate,
        layout: &WeekLayout,
    ) -> NaiveDate {
        match self {
            CalendarSpan::Day | CalendarSpan::Agenda => start,
            CalendarSpan::WorkWeek | CalendarSpan::Week => {
                let drawn_from = |start| visible_dates(self, start, layout);
                if shown.contains(&today) && drawn_from(start).contains(&today) {
                    return self.start_for(today, layout);
                }
                let kept_dates = |week: &NaiveDate| {
                    let dates = drawn_from(*week);
                    let shown_dates = dates.iter().filter(|date| shown.contains(date)).count();
                    let days_apart = (*week - start).num_days().abs();
                    (shown_dates, Reverse(days_apart))
                };
                let week = week_start(start, layout.first_day);
                let weeks = [week, week + Duration::weeks(1)];
                weeks.into_iter().max_by_key(kept_dates).unwrap_or(week)
            }
            CalendarSpan::Month => month_grid_start(month_shown(start), layout.first_day),
        }
    }

    pub fn shifted(self, start: NaiveDate, steps: i32, layout: &WeekLayout) -> NaiveDate {
        match self {
            CalendarSpan::Day => start + Duration::days(i64::from(steps)),
            CalendarSpan::WorkWeek | CalendarSpan::Week | CalendarSpan::Agenda => {
                start + Duration::weeks(i64::from(steps))
            }
            CalendarSpan::Month => {
                let month = month_shown(start);
                let moved = if steps >= 0 {
                    month.checked_add_months(Months::new(steps.unsigned_abs()))
                } else {
                    month.checked_sub_months(Months::new(steps.unsigned_abs()))
                };
                month_grid_start(moved.unwrap_or(month), layout.first_day)
            }
        }
    }

    pub fn title(self, start: NaiveDate, layout: &WeekLayout) -> String {
        match self {
            CalendarSpan::Month => app_base::format::month_year_label(month_shown(start)),
            CalendarSpan::Agenda => app_base::format::month_year_label(start),
            _ => {
                let dates = visible_dates(self, start, layout);
                let first = dates.first().copied().unwrap_or(start);
                let last = dates.last().copied().unwrap_or(start);
                app_base::format::calendar_range_label(first, last)
            }
        }
    }
}

/// The dates a span draws, in column order. Work week keeps only work days.
pub fn visible_dates(span: CalendarSpan, start: NaiveDate, layout: &WeekLayout) -> Vec<NaiveDate> {
    let run = |days: i64| (0..days).map(|day| start + Duration::days(day)).collect();
    match span {
        CalendarSpan::Day => vec![start],
        CalendarSpan::Week => run(7),
        CalendarSpan::Month => run(MONTH_GRID_DAYS),
        CalendarSpan::Agenda => run(AGENDA_DAYS),
        CalendarSpan::WorkWeek => {
            let work_days = layout.effective_work_days();
            (0..7)
                .map(|day| start + Duration::days(day))
                .filter(|date| work_days.contains(&date.weekday()))
                .collect()
        }
    }
}

/// The grid starts up to six days before the 1st, so a week in is always inside the shown month.
pub fn month_shown(grid_start: NaiveDate) -> NaiveDate {
    first_of_month(grid_start + Duration::weeks(1))
}

/// Start of the week Work week shows for `today`.
///
/// On a day off with no work day left in this week, Outlook and Teams show the
/// coming week; `WeekendWorkWeek::ThisWeek` keeps the current one.
pub fn work_week_for(today: NaiveDate, layout: &WeekLayout) -> NaiveDate {
    let week = week_start(today, layout.first_day);
    let work_days = layout.effective_work_days();
    let work_left = (0..7)
        .map(|day| week + Duration::days(day))
        .any(|date| date >= today && work_days.contains(&date.weekday()));
    match layout.weekend {
        WeekendWorkWeek::NextWeek if !work_left => week + Duration::weeks(1),
        _ => week,
    }
}

/// When `date` starts in `zone`, with the offset of that date (a time zone with daylight
/// saving time has two). A daylight saving switch at midnight skips or repeats it: the day
/// then starts when the clock jumps past midnight, or at the first midnight.
pub fn local_midnight<Tz: TimeZone + Copy>(date: NaiveDate, zone: Tz) -> DateTime<Utc> {
    let midnight = date.and_time(NaiveTime::MIN);
    if let Some(start) = zone.from_local_datetime(&midnight).earliest() {
        return start.with_timezone(&Utc);
    }
    // The clock jumps at the instant that would have been midnight by the offset before the
    // switch, however long the skipped stretch; a day before, that offset still holds.
    let before = zone
        .offset_from_utc_datetime(&(midnight - Duration::days(1)))
        .fix();
    (midnight - Duration::seconds(before.local_minus_utc().into())).and_utc()
}

/// UTC range from the first date's midnight to the midnight after the last date.
pub fn dates_range<Tz: TimeZone + Copy>(
    dates: &[NaiveDate],
    zone: Tz,
) -> (DateTime<Utc>, DateTime<Utc>) {
    let first = dates.first().copied().unwrap_or_default();
    let last = dates.last().copied().unwrap_or(first);
    (
        local_midnight(first, zone),
        local_midnight(last + Duration::days(1), zone),
    )
}

pub fn week_range<Tz: TimeZone + Copy>(
    start: NaiveDate,
    days: i64,
    zone: Tz,
) -> (DateTime<Utc>, DateTime<Utc>) {
    (
        local_midnight(start, zone),
        local_midnight(start + Duration::days(days), zone),
    )
}

/// Minutes from `date`'s midnight to `time` on the wall clock of `zone`, within the day.
fn wall_minute<Tz: TimeZone + Copy>(time: DateTime<Utc>, date: NaiveDate, zone: Tz) -> i64 {
    (time.with_timezone(&zone).naive_local() - date.and_time(NaiveTime::MIN))
        .num_minutes()
        .clamp(0, MINUTES_PER_DAY)
}

/// Position of a Google calendar in the calendar list; Outlook is 0.
pub fn google_calendar_index(
    accounts: &store::CalendarAccounts,
    account_id: &str,
    calendar_id: &str,
) -> Option<usize> {
    accounts
        .google_accounts
        .iter()
        .flat_map(|account| {
            account
                .calendars
                .iter()
                .map(move |calendar| (account.id.as_str(), calendar.id.as_str()))
        })
        .position(|(account, calendar)| account == account_id && calendar == calendar_id)
        .map(|position| position + 1)
}

/// Colour position of another Outlook calendar: after every Google, CalDAV and ICS calendar,
/// so adding these does not change the colours a user already knows.
pub fn outlook_calendar_index(
    accounts: &store::CalendarAccounts,
    calendar_id: &str,
    group: bool,
) -> Option<usize> {
    let offset = 1
        + accounts
            .google_accounts
            .iter()
            .map(|account| account.calendars.len())
            .sum::<usize>()
        + accounts
            .caldav_accounts
            .iter()
            .map(|account| account.calendars.len())
            .sum::<usize>()
        + accounts.ics_subscriptions.len();
    accounts
        .outlook_calendars
        .iter()
        .position(|calendar| calendar.id == calendar_id && calendar.group == group)
        .map(|position| position + offset)
}

/// Calendar list position that colours an event (merged events keep Outlook's colour).
pub fn calendar_index(event: &CalendarEvent, accounts: &store::CalendarAccounts) -> usize {
    match event.source {
        chatsvc::CalendarSource::Outlook | chatsvc::CalendarSource::Personal => 0,
        chatsvc::CalendarSource::Google => event
            .account_id
            .as_deref()
            .zip(event.calendar_id.as_deref())
            .and_then(|(account, calendar)| google_calendar_index(accounts, account, calendar))
            .unwrap_or(1),
        chatsvc::CalendarSource::CalDav => {
            let google_len = accounts
                .google_accounts
                .iter()
                .map(|account| account.calendars.len())
                .sum::<usize>();
            event
                .account_id
                .as_deref()
                .zip(event.calendar_id.as_deref())
                .and_then(|(account_id, calendar_id)| {
                    accounts
                        .caldav_accounts
                        .iter()
                        .flat_map(|account| {
                            account
                                .calendars
                                .iter()
                                .map(move |calendar| (account.id.as_str(), calendar.id.as_str()))
                        })
                        .position(|(account, calendar)| {
                            account == account_id && calendar == calendar_id
                        })
                        .map(|position| position + 1 + google_len)
                })
                .unwrap_or(1 + google_len)
        }
        chatsvc::CalendarSource::OutlookOther => event
            .calendar_id
            .as_deref()
            .and_then(|calendar| {
                let group = event.account_id.as_deref() == Some("group");
                outlook_calendar_index(accounts, calendar, group)
            })
            .unwrap_or(0),
        chatsvc::CalendarSource::Ics => {
            let offset = 1
                + accounts
                    .google_accounts
                    .iter()
                    .map(|account| account.calendars.len())
                    .sum::<usize>()
                + accounts
                    .caldav_accounts
                    .iter()
                    .map(|account| account.calendars.len())
                    .sum::<usize>();
            event
                .account_id
                .as_deref()
                .and_then(|id| {
                    accounts
                        .ics_subscriptions
                        .iter()
                        .position(|subscription| subscription.id == id)
                        .map(|position| position + offset)
                })
                .unwrap_or(offset)
        }
    }
}

pub fn shown_in_calendar(event: &CalendarEvent) -> bool {
    event.response != ResponseType::Declined
}

/// True all-day events, plus timed blocks that cover whole local days
/// (Google holidays/week markers as 00:00→00:00, or multi-day 00:00→23:59).
pub fn is_effective_all_day<Tz: TimeZone + Copy>(event: &CalendarEvent, zone: Tz) -> bool {
    if event.all_day {
        return true;
    }
    let start = event.start.with_timezone(&zone);
    let end = event.end.with_timezone(&zone);
    if start.time() != NaiveTime::MIN || end <= start {
        return false;
    }
    if end.time() == NaiveTime::MIN {
        return true;
    }
    // Multi-day blocks that run from midnight through end-of-day (e.g. 23:59).
    end.date_naive() > start.date_naive()
        && end.time() >= NaiveTime::from_hms_opt(23, 59, 0).unwrap()
}

/// A timed event of 24 hours or more. The week and month grids draw it as one bar across its
/// days in the all-day row, as Teams does, instead of a block per day. It keeps its times:
/// unlike [`is_effective_all_day`], the event dialog and the agenda still show them.
/// The length is elapsed time, so a 09:00 → 09:00 meeting across a daylight saving change
/// (23 or 25 hours) is a bar only in autumn.
fn lasts_a_day_or_longer(event: &CalendarEvent) -> bool {
    event.end - event.start >= Duration::hours(24)
}

/// The start time a month view bar shows when it is a timed event and this part of the bar
/// begins on the day the event starts. `None` for all-day events and for the parts that
/// continue it on later rows, which would otherwise repeat a start time that is not theirs.
pub fn bar_start_time<Tz: TimeZone + Copy>(
    event: &CalendarEvent,
    first_day: NaiveDate,
    zone: Tz,
) -> Option<DateTime<Tz>> {
    let start = event.start.with_timezone(&zone);
    (!is_effective_all_day(event, zone) && start.date_naive() == first_day).then_some(start)
}

pub fn all_day_dates<Tz: TimeZone + Copy>(
    event: &CalendarEvent,
    zone: Tz,
) -> (NaiveDate, NaiveDate) {
    let (start, end) = if event.all_day {
        let date = |midnight| chatsvc::all_day_date(event, midnight, &zone);
        (date(event.start), date(event.end))
    } else {
        let end = event.end.with_timezone(&zone);
        let end_day = end.date_naive();
        (
            event.start.with_timezone(&zone).date_naive(),
            if end.time() == NaiveTime::MIN {
                end_day
            } else {
                end_day + Duration::days(1)
            },
        )
    };
    (start, end.max(start + Duration::days(1)))
}

/// The minutes from `start` to `end` on the wall clock of `date`, which lasts from `day_start` to
/// `day_end` in `zone`. `None` when they are on other dates.
pub fn wall_span<Tz: TimeZone + Copy>(
    (start, end): (DateTime<Utc>, DateTime<Utc>),
    date: NaiveDate,
    (day_start, day_end): (DateTime<Utc>, DateTime<Utc>),
    zone: Tz,
) -> Option<(i64, i64)> {
    if end <= day_start || start >= day_end {
        return None;
    }
    // Strictly before: where a switch skips midnight, the day starts at 01:00, and a
    // meeting at that instant sits in the 01:00 row.
    let start_minute = if start < day_start {
        0
    } else {
        wall_minute(start, date, zone)
    };
    let end_minute = if end >= day_end {
        MINUTES_PER_DAY
    } else {
        wall_minute(end, date, zone)
    };
    // On the day the clock goes back, a meeting across the repeated hour can end
    // at an earlier wall-clock time than it starts: it keeps its real length.
    if end_minute > start_minute {
        return Some((start_minute, end_minute));
    }
    let length = (end.min(day_end) - start.max(day_start)).num_minutes();
    Some((start_minute, (start_minute + length).min(MINUTES_PER_DAY)))
}

/// The shown days with their all-day events and timed blocks. A block sits at its own time
/// on the wall clock of `zone`, also on a date on the other side of a daylight saving switch
/// and on the day of the switch, so it lines up with the hour labels.
pub fn week_days<Tz: TimeZone + Copy>(
    events: &[CalendarEvent],
    dates: &[NaiveDate],
    zone: Tz,
) -> Vec<WeekDay> {
    dates
        .iter()
        .map(|&date| {
            let day = week_range(date, 1, zone);
            let mut all_day = Vec::new();
            let mut spans = Vec::new();
            for (index, event) in events.iter().enumerate() {
                if !shown_in_calendar(event) {
                    continue;
                }
                if event.all_day {
                    let (first, end) = all_day_dates(event, zone);
                    if first <= date && date < end {
                        all_day.push(index);
                    }
                    continue;
                }
                let Some((start_minute, end_minute)) =
                    wall_span((event.start, event.end), date, day, zone)
                else {
                    continue;
                };
                if is_effective_all_day(event, zone) || lasts_a_day_or_longer(event) {
                    all_day.push(index);
                    continue;
                }
                spans.push((index, start_minute, end_minute.max(start_minute + 1)));
            }
            WeekDay {
                date,
                all_day,
                blocks: lay_out(spans),
            }
        })
        .collect()
}

fn lay_out(mut spans: Vec<(usize, i64, i64)>) -> Vec<WeekBlock> {
    spans.sort_by_key(|&(index, start, end)| (start, std::cmp::Reverse(end), index));
    let mut blocks: Vec<WeekBlock> = Vec::with_capacity(spans.len());
    let mut cluster_start = 0;
    let mut cluster_end = i64::MIN;
    let mut lane_ends: Vec<i64> = Vec::new();
    for (index, start, end) in spans {
        if start >= cluster_end {
            close_cluster(&mut blocks[cluster_start..], lane_ends.len());
            cluster_start = blocks.len();
            lane_ends.clear();
        }
        let lane = match lane_ends.iter().position(|&lane_end| lane_end <= start) {
            Some(free) => {
                lane_ends[free] = end;
                free
            }
            None => {
                lane_ends.push(end);
                lane_ends.len() - 1
            }
        };
        cluster_end = cluster_end.max(end);
        blocks.push(WeekBlock {
            event_index: index,
            start_minute: start,
            end_minute: end,
            lane,
            lanes: 1,
        });
    }
    close_cluster(&mut blocks[cluster_start..], lane_ends.len());
    blocks
}

fn close_cluster(blocks: &mut [WeekBlock], lanes: usize) {
    for block in blocks {
        block.lanes = lanes.max(1);
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EventLook {
    Busy,
    Free,
    Tentative,
    OutOfOffice,
}

pub fn event_look(event: &CalendarEvent) -> EventLook {
    match event.show_as {
        ShowAs::Free => EventLook::Free,
        ShowAs::Tentative => EventLook::Tentative,
        ShowAs::OutOfOffice => EventLook::OutOfOffice,
        ShowAs::Busy | ShowAs::WorkingElsewhere => EventLook::Busy,
    }
}

pub fn hour_label(hour: u32, twelve_hour: bool) -> String {
    if !twelve_hour {
        return format!("{hour:02}:00");
    }
    if let Some(label) = app_base::format::unit_hour_label(hour) {
        return label;
    }
    match hour {
        0 => "12 AM".to_owned(),
        12 => "12 PM".to_owned(),
        hour if hour < 12 => format!("{hour} AM"),
        hour => format!("{} PM", hour - 12),
    }
}

/// The label of an hour row in another time zone, which can be some minutes past the hour.
pub fn secondary_hour_label(hour: u32, minute: u32, twelve_hour: bool) -> String {
    if minute == 0 {
        return hour_label(hour, twelve_hour);
    }
    let time = NaiveTime::from_hms_opt(hour, minute, 0).unwrap_or_default();
    app_base::format::clock_label(&time)
}

/// What the clock in `zone` shows at each full hour of `date` in `local`.
pub fn hours_in_zone<Zone: TimeZone>(
    local: impl TimeZone + Copy,
    zone: &Zone,
    date: NaiveDate,
) -> Vec<DateTime<Zone>> {
    let moment = |hour: u32| {
        let wall = date.and_hms_opt(hour, 0, 0)?;
        let moment = local.from_local_datetime(&wall).earliest()?;
        Some(moment.with_timezone(&Utc))
    };
    let mut before = local_midnight(date, local) - Duration::hours(1);
    (0..24)
        .map(|hour| {
            // The hour that is skipped when the clocks go forward.
            before = moment(hour).unwrap_or(before + Duration::hours(1));
            before.with_timezone(zone)
        })
        .collect()
}

/// One all-day event, or timed event of a day or longer, drawn as a single bar across the days
/// of a row, as Outlook does.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AllDayBar {
    pub event_index: usize,
    /// First and last column of the row the bar covers.
    pub first: usize,
    pub last: usize,
    /// The line the bar sits on; bars on one line never overlap.
    pub lane: usize,
}

/// Lays the all-day row's events of one row of days (a week) out as bars: an event listed on
/// neighbouring days becomes one bar, and each bar takes the lowest free line. Bars that
/// start earlier, and among those the longer ones, take the top lines.
pub fn all_day_bars(days: &[WeekDay]) -> Vec<AllDayBar> {
    let mut bars = Vec::new();
    for (column, day) in days.iter().enumerate() {
        for &event_index in &day.all_day {
            let continues = column > 0 && days[column - 1].all_day.contains(&event_index);
            if continues {
                continue;
            }
            let last = (column..days.len())
                .take_while(|&next| days[next].all_day.contains(&event_index))
                .last()
                .unwrap_or(column);
            bars.push(AllDayBar {
                event_index,
                first: column,
                last,
                lane: 0,
            });
        }
    }
    bars.sort_by_key(|bar| (bar.first, std::cmp::Reverse(bar.last), bar.event_index));
    let mut lanes: Vec<Vec<(usize, usize)>> = Vec::new();
    for bar in &mut bars {
        let free = |taken: &Vec<(usize, usize)>| {
            taken
                .iter()
                .all(|&(first, last)| last < bar.first || first > bar.last)
        };
        let lane = match lanes.iter().position(free) {
            Some(lane) => lane,
            None => {
                lanes.push(Vec::new());
                lanes.len() - 1
            }
        };
        lanes[lane].push((bar.first, bar.last));
        bar.lane = lane;
    }
    bars
}

/// The lowest line on which nothing covers the columns `first..=last`. `moving` is the event that
/// is dragged there and leaves its own line.
pub fn free_all_day_lane(bars: &[AllDayBar], first: usize, last: usize, moving: usize) -> usize {
    (0..)
        .find(|lane| {
            !bars.iter().any(|bar| {
                bar.lane == *lane
                    && bar.event_index != moving
                    && bar.first <= last
                    && bar.last >= first
            })
        })
        .unwrap_or(0)
}

/// How many lines the bars of a row use.
pub fn all_day_lanes(bars: &[AllDayBar]) -> usize {
    bars.iter().map(|bar| bar.lane + 1).max().unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use chrono::{FixedOffset, TimeZone};

    use super::*;

    #[test]
    fn a_dragged_bar_takes_a_line_that_is_free_on_its_new_days() {
        let bar = |event_index, first, last, lane| AllDayBar {
            event_index,
            first,
            last,
            lane,
        };
        let bars = [
            bar(0, 0, 1, 0),
            bar(1, 2, 2, 0),
            bar(2, 3, 4, 0),
            bar(3, 4, 4, 1),
        ];
        assert_eq!(free_all_day_lane(&bars, 2, 3, 2), 1);
        assert_eq!(free_all_day_lane(&bars, 3, 4, 2), 0);
        assert_eq!(free_all_day_lane(&bars, 1, 4, 9), 2);
    }

    fn event(start_hour: u32, start_minute: u32, minutes: i64) -> CalendarEvent {
        let start = Utc
            .with_ymd_and_hms(2026, 11, 9, start_hour, start_minute, 0)
            .unwrap();
        CalendarEvent {
            object_id: format!("{start_hour}:{start_minute}"),
            subject: "Sync".into(),
            start,
            end: start + Duration::minutes(minutes),
            all_day: false,
            cancelled: false,
            online: true,
            join_url: None,
            thread_id: None,
            organizer_name: None,
            organizer_address: None,
            ical_uid: None,
            show_as: Default::default(),
            dial_in: None,
            response: ResponseType::Accepted,
            ..Default::default()
        }
    }

    fn utc() -> FixedOffset {
        FixedOffset::east_opt(0).unwrap()
    }

    fn run(start: NaiveDate, days: i64) -> Vec<NaiveDate> {
        (0..days).map(|day| start + Duration::days(day)).collect()
    }

    fn nov(day: u32) -> NaiveDate {
        NaiveDate::from_ymd_opt(2026, 11, day).unwrap()
    }

    /// A today that no test shows.
    const LONG_AGO: NaiveDate = NaiveDate::MIN;

    fn layout() -> WeekLayout {
        WeekLayout::default()
    }

    fn sunday_first() -> WeekLayout {
        WeekLayout {
            first_day: Weekday::Sun,
            ..WeekLayout::default()
        }
    }

    #[test]
    fn a_new_first_day_of_week_keeps_the_shown_range() {
        let starting = |first_day| WeekLayout {
            first_day,
            weekend: WeekendWorkWeek::ThisWeek,
            ..WeekLayout::default()
        };
        let layouts = [Weekday::Mon, Weekday::Sat, Weekday::Sun].map(starting);
        let days = run(nov(1), 60);
        for before in &layouts {
            for after in &layouts {
                for day in &days {
                    assert_range_stays(*day, before, after);
                }
            }
        }
    }

    #[test]
    fn new_work_days_and_first_day_keep_most_of_the_shown_work_days() {
        use Weekday::{Fri, Mon, Sat, Sun, Thu, Tue, Wed};
        let work_weeks = [
            vec![Mon, Tue, Wed, Thu, Fri],
            vec![Sun, Mon, Tue, Wed, Thu],
            vec![Wed, Sat, Sun],
            vec![Sat, Sun],
            vec![Wed],
        ];
        let layouts: Vec<_> = work_weeks
            .iter()
            .flat_map(|work_days| {
                [Mon, Sat, Sun].map(|first_day| WeekLayout {
                    first_day,
                    work_days: work_days.clone(),
                    ..WeekLayout::default()
                })
            })
            .collect();
        for before in &layouts {
            for after in &layouts {
                assert_work_days_stay(nov(10), before, after);
            }
        }
    }

    /// No week around the shown one would keep more of its work days.
    fn assert_work_days_stay(day: NaiveDate, before: &WeekLayout, after: &WeekLayout) {
        let span = CalendarSpan::WorkWeek;
        let start = week_start(day, before.first_day);
        let shown = visible_dates(span, start, before);
        let kept_from = |start: NaiveDate| {
            let dates = visible_dates(span, start, after);
            dates.iter().filter(|date| shown.contains(date)).count()
        };
        let moved = span.realigned(start, &shown, LONG_AGO, after);
        let most = (-1..=2)
            .map(|weeks| kept_from(week_start(start, after.first_day) + Duration::weeks(weeks)))
            .max();
        assert_eq!(Some(kept_from(moved)), most, "{shown:?} moved to {moved}");
    }

    #[test]
    fn a_new_work_week_moves_only_to_keep_a_shown_day() {
        use Weekday::{Fri, Mon, Sat, Sun, Thu, Tue, Wed};
        let week = |first_day, work_days: &[Weekday]| WeekLayout {
            first_day,
            work_days: work_days.to_vec(),
            ..WeekLayout::default()
        };
        let office = [Mon, Tue, Wed, Thu, Fri];
        let with_sunday = [Mon, Tue, Wed, Thu, Fri, Sun];
        for (before, after, today, expected) in [
            // No shown day is left, so the week stays.
            (
                week(Mon, &[Wed]),
                week(Mon, &[Mon, Tue, Thu, Fri]),
                LONG_AGO,
                nov(9),
            ),
            // Today was not on the screen, so it does not count.
            (week(Mon, &office), week(Sat, &with_sunday), nov(15), nov(7)),
            // Today was on the screen, and alone it counts more than the other days.
            (
                week(Mon, &[Fri, Sat, Sun]),
                week(Sat, &[Fri, Sat, Sun]),
                nov(13),
                nov(7),
            ),
        ] {
            let span = CalendarSpan::WorkWeek;
            let shown = visible_dates(span, nov(9), &before);
            let moved = span.realigned(nov(9), &shown, today, &after);
            assert_eq!(moved, expected, "{before:?} to {after:?}");
        }
    }

    fn assert_range_stays(day: NaiveDate, before: &WeekLayout, after: &WeekLayout) {
        let month = CalendarSpan::Month.start_for(day, before);
        assert_eq!(
            CalendarSpan::Month.realigned(month, &[], day, after),
            CalendarSpan::Month.start_for(day, after)
        );
        for span in [CalendarSpan::Week, CalendarSpan::WorkWeek] {
            let start = span.start_for(day, before);
            let shown = visible_dates(span, start, before);
            let moved = span.realigned(start, &shown, LONG_AGO, after);
            assert_eq!(moved.weekday(), after.first_day);
            assert!((moved - start).num_days().abs() <= 3, "{span:?} {day}");
        }
    }

    #[test]
    fn month_view_steps_whole_months_from_a_monday_grid() {
        let layout = layout();
        let start = CalendarSpan::Month.start_for(nov(18), &layout);
        assert_eq!(start, NaiveDate::from_ymd_opt(2026, 10, 26).unwrap());
        assert_eq!(month_shown(start), nov(1));
        let next = CalendarSpan::Month.shifted(start, 1, &layout);
        assert_eq!(next, nov(30));
        let back = CalendarSpan::Month.shifted(start, -11, &layout);
        assert_eq!(
            month_shown(back),
            NaiveDate::from_ymd_opt(2025, 12, 1).unwrap()
        );
        assert_eq!(
            CalendarSpan::Week.shifted(nov(2), -1, &layout),
            nov(2) - Duration::weeks(1)
        );
    }

    #[test]
    fn a_sunday_first_week_and_month_start_on_sunday() {
        let layout = sunday_first();
        assert_eq!(CalendarSpan::Week.start_for(nov(18), &layout), nov(15));
        assert_eq!(
            visible_dates(CalendarSpan::Week, nov(15), &layout),
            run(nov(15), 7)
        );
        assert_eq!(
            CalendarSpan::Month.start_for(nov(18), &layout),
            NaiveDate::from_ymd_opt(2026, 11, 1).unwrap()
        );
        assert_eq!(layout.weekdays()[0], Weekday::Sun);
        assert_eq!(layout.weekdays()[6], Weekday::Sat);
    }

    #[test]
    fn a_saturday_first_week_starts_on_saturday() {
        let layout = WeekLayout {
            first_day: Weekday::Sat,
            ..WeekLayout::default()
        };
        assert_eq!(CalendarSpan::Week.start_for(nov(18), &layout), nov(14));
        assert_eq!(week_start(nov(14), Weekday::Sat), nov(14));
    }

    #[test]
    fn work_week_shows_only_the_work_days_even_with_gaps() {
        let layout = WeekLayout {
            work_days: vec![Weekday::Mon, Weekday::Tue, Weekday::Thu],
            ..WeekLayout::default()
        };
        let start = CalendarSpan::WorkWeek.start_for(nov(18), &layout);
        assert_eq!(
            visible_dates(CalendarSpan::WorkWeek, start, &layout),
            [nov(16), nov(17), nov(19)]
        );
    }

    #[test]
    fn on_sunday_work_week_shows_next_or_this_week() {
        let next = layout();
        assert_eq!(CalendarSpan::WorkWeek.start_for(nov(15), &next), nov(16));
        let this = WeekLayout {
            weekend: WeekendWorkWeek::ThisWeek,
            ..WeekLayout::default()
        };
        assert_eq!(CalendarSpan::WorkWeek.start_for(nov(15), &this), nov(9));
        // Sunday-first weeks still have work days ahead on Sunday.
        assert_eq!(
            CalendarSpan::WorkWeek.start_for(nov(15), &sunday_first()),
            nov(15)
        );
        assert_eq!(
            visible_dates(CalendarSpan::WorkWeek, nov(15), &sunday_first()),
            run(nov(16), 5)
        );
    }

    #[test]
    fn the_week_starts_on_monday() {
        let sunday = nov(15);
        assert_eq!(week_start(sunday, Weekday::Mon), nov(9));
        assert_eq!(
            week_start(week_start(sunday, Weekday::Mon), Weekday::Mon),
            nov(9)
        );
        assert_eq!(work_week_for(sunday, &layout()), nov(16));
        assert_eq!(work_week_for(nov(13), &layout()), nov(9));
    }

    #[test]
    fn overlapping_meetings_share_the_column_in_lanes() {
        let events = vec![
            event(9, 0, 60),
            event(9, 30, 60),
            event(10, 0, 30),
            event(13, 0, 30),
        ];
        let monday = NaiveDate::from_ymd_opt(2026, 11, 9).unwrap();
        let days = week_days(&events, &run(monday, 5), utc());
        assert_eq!(days.len(), 5);
        let lanes: Vec<(usize, usize, usize)> = days[0]
            .blocks
            .iter()
            .map(|block| (block.event_index, block.lane, block.lanes))
            .collect();
        assert_eq!(lanes, [(0, 0, 2), (1, 1, 2), (2, 0, 2), (3, 0, 1)]);
        assert_eq!(days[0].blocks[0].start_minute, 9 * 60);
        assert!(days[1].blocks.is_empty());
    }

    #[test]
    fn declined_and_other_days_are_left_out_and_all_day_is_separate() {
        let mut declined = event(9, 0, 30);
        declined.response = ResponseType::Declined;
        let mut all_day = event(0, 0, 24 * 60);
        all_day.all_day = true;
        let late = event(23, 30, 60);
        let monday = NaiveDate::from_ymd_opt(2026, 11, 9).unwrap();
        let days = week_days(&[declined, all_day, late], &run(monday, 2), utc());
        assert!(days[0].blocks.iter().all(|block| block.event_index != 0));
        assert_eq!(days[0].all_day, [1]);
        assert_eq!(days[0].blocks[0].end_minute, MINUTES_PER_DAY);
        assert_eq!(
            (days[1].blocks[0].start_minute, days[1].blocks[0].end_minute),
            (0, 30)
        );
    }

    fn row(all_day: &[&[usize]]) -> Vec<WeekDay> {
        let monday = NaiveDate::from_ymd_opt(2026, 12, 21).unwrap();
        all_day
            .iter()
            .enumerate()
            .map(|(column, events)| WeekDay {
                date: monday + chrono::Duration::days(column as i64),
                all_day: events.to_vec(),
                blocks: Vec::new(),
            })
            .collect()
    }

    #[test]
    fn an_event_on_neighbouring_days_is_one_bar() {
        // Holidays from Thursday to the end of the week, as in Outlook's month view.
        let bars = all_day_bars(&row(&[&[], &[], &[], &[0], &[0], &[0], &[0]]));
        assert_eq!(
            bars,
            [AllDayBar {
                event_index: 0,
                first: 3,
                last: 6,
                lane: 0
            }]
        );
        assert_eq!(all_day_lanes(&bars), 1);
    }

    #[test]
    fn overlapping_bars_take_separate_lines_and_reuse_free_ones() {
        // 0 spans Thu..Sun; 1 is Friday only; 2 is Monday only.
        let bars = all_day_bars(&row(&[&[2], &[], &[], &[0], &[0, 1], &[0], &[0]]));
        let lane_of = |index| {
            bars.iter()
                .find(|bar| bar.event_index == index)
                .unwrap()
                .lane
        };
        assert_eq!(lane_of(0), 0);
        assert_eq!(lane_of(1), 1);
        assert_eq!(lane_of(2), 0);
        assert_eq!(all_day_lanes(&bars), 2);
    }

    #[test]
    fn the_longer_bar_keeps_the_top_line_when_two_start_together() {
        let bars = all_day_bars(&row(&[&[1, 0], &[0], &[0]]));
        let lane_of = |index| {
            bars.iter()
                .find(|bar| bar.event_index == index)
                .unwrap()
                .lane
        };
        assert_eq!(lane_of(0), 0);
        assert_eq!(lane_of(1), 1);
    }

    #[test]
    fn a_row_without_all_day_events_has_no_bars() {
        let bars = all_day_bars(&row(&[&[], &[]]));
        assert!(bars.is_empty());
        assert_eq!(all_day_lanes(&bars), 0);
    }

    #[test]
    fn an_event_from_the_previous_week_starts_at_the_first_column_on_the_top_line() {
        // 0 continues from last week to Tuesday; 1 starts Monday and lasts all week.
        let bars = all_day_bars(&row(&[&[1, 0], &[1, 0], &[1], &[1], &[1], &[1], &[1]]));
        let bar_of = |index| bars.iter().find(|bar| bar.event_index == index).unwrap();
        assert_eq!((bar_of(1).first, bar_of(1).last, bar_of(1).lane), (0, 6, 0));
        assert_eq!((bar_of(0).first, bar_of(0).last, bar_of(0).lane), (0, 1, 1));
    }

    #[test]
    fn an_event_with_a_gap_in_the_row_is_two_bars() {
        let bars = all_day_bars(&row(&[&[0], &[], &[0], &[0]]));
        let spans: Vec<_> = bars
            .iter()
            .map(|bar| (bar.first, bar.last, bar.lane))
            .collect();
        assert_eq!(spans, [(0, 0, 0), (2, 3, 0)]);
    }

    #[test]
    fn midnight_to_midnight_timed_events_sit_in_the_all_day_row() {
        // Google holidays / week markers often arrive as dateTime 00:00→00:00.
        let holiday = event(0, 0, 24 * 60);
        let meeting = event(9, 30, 60);
        let monday = NaiveDate::from_ymd_opt(2026, 11, 9).unwrap();
        assert!(is_effective_all_day(&holiday, utc()));
        assert!(!is_effective_all_day(&meeting, utc()));
        let days = week_days(&[holiday, meeting], &run(monday, 1), utc());
        assert_eq!(days[0].all_day, [0]);
        assert_eq!(days[0].blocks.len(), 1);
        assert_eq!(days[0].blocks[0].event_index, 1);
    }

    #[test]
    fn multi_day_midnight_to_end_of_day_is_all_day() {
        // e.g. KubeCon as 00:00 Mon → 23:59 Thu.
        let conference = event(0, 0, 4 * 24 * 60 - 1);
        assert!(is_effective_all_day(&conference, utc()));
        let monday = NaiveDate::from_ymd_opt(2026, 11, 9).unwrap();
        let days = week_days(&[conference], &run(monday, 5), utc());
        assert!(days.iter().all(|day| day.blocks.is_empty()));
        assert_eq!(days[0].all_day, [0]);
        assert_eq!(days[3].all_day, [0]);
    }

    #[test]
    fn a_timed_event_of_a_day_or_longer_is_one_bar_across_its_days() {
        // Monday 14:00 → Wednesday 10:00, not all-day.
        let trip = event(14, 0, 44 * 60);
        let days = week_days(std::slice::from_ref(&trip), &run(nov(9), 5), utc());
        let covered: Vec<_> = days.iter().map(|day| day.all_day.len()).collect();
        assert_eq!(covered, [1, 1, 1, 0, 0]);
        assert!(days.iter().all(|day| day.blocks.is_empty()));
        let bars = all_day_bars(&days);
        let spans: Vec<_> = bars.iter().map(|bar| (bar.first, bar.last)).collect();
        assert_eq!(spans, [(0, 2)]);
        // It keeps its times: only its place in the grid changes.
        assert!(!is_effective_all_day(&trip, utc()));
    }

    #[test]
    fn a_long_timed_event_is_placed_on_the_local_days_it_touches() {
        // 20:00 UTC Monday → 20:00 UTC Tuesday is 22:00 → 22:00 in UTC+2.
        let trip = event(20, 0, 24 * 60);
        let plus_two = FixedOffset::east_opt(2 * 3600).unwrap();
        let days = week_days(std::slice::from_ref(&trip), &run(nov(9), 3), plus_two);
        let covered: Vec<_> = days.iter().map(|day| day.all_day.len()).collect();
        assert_eq!(covered, [1, 1, 0]);
        // In UTC-5 it is 15:00 Monday → 15:00 Tuesday: the same two days.
        let minus_five = FixedOffset::west_opt(5 * 3600).unwrap();
        let days = week_days(std::slice::from_ref(&trip), &run(nov(9), 3), minus_five);
        let covered: Vec<_> = days.iter().map(|day| day.all_day.len()).collect();
        assert_eq!(covered, [1, 1, 0]);
    }

    #[test]
    fn a_long_timed_event_shown_from_its_middle_starts_at_the_first_column() {
        // Monday 14:00 → Thursday 10:00, shown from Tuesday.
        let trip = event(14, 0, 68 * 60);
        let days = week_days(std::slice::from_ref(&trip), &run(nov(10), 4), utc());
        let bars = all_day_bars(&days);
        let spans: Vec<_> = bars.iter().map(|bar| (bar.first, bar.last)).collect();
        assert_eq!(spans, [(0, 2)]);
        // Only the part that begins on the start day shows the start time.
        assert_eq!(bar_start_time(&trip, nov(10), utc()), None);
        assert_eq!(
            bar_start_time(&trip, nov(9), utc()).map(|start| start.time()),
            NaiveTime::from_hms_opt(14, 0, 0)
        );
    }

    #[test]
    fn a_bar_shows_the_start_time_of_its_own_season() {
        let rome = chrono_tz::Europe::Rome;
        // 13:00 and 22:30 UTC on 9 November are 14:00 and 23:30 in winter time. In summer time
        // the later one would already be on the 10th.
        let shown =
            |event: &CalendarEvent, day| bar_start_time(event, day, rome).map(|start| start.time());
        let trip = event(13, 0, 44 * 60);
        assert_eq!(shown(&trip, nov(9)), NaiveTime::from_hms_opt(14, 0, 0));
        let late = event(22, 30, 44 * 60);
        assert_eq!(shown(&late, nov(9)), NaiveTime::from_hms_opt(23, 30, 0));
        assert_eq!(shown(&late, nov(10)), None);
        // The same UTC time in July is an hour later on the wall clock.
        let mut summer = trip.clone();
        summer.start = Utc.with_ymd_and_hms(2026, 7, 6, 13, 0, 0).unwrap();
        summer.end = summer.start + Duration::hours(44);
        let day = NaiveDate::from_ymd_opt(2026, 7, 6).unwrap();
        assert_eq!(shown(&summer, day), NaiveTime::from_hms_opt(15, 0, 0));
    }

    #[test]
    fn a_day_long_event_across_a_switch_counts_elapsed_hours() {
        let rome = chrono_tz::Europe::Rome;
        // 09:00 → 09:00 the next day in Rome, over the night the clock changes.
        let nine_to_nine = |first: NaiveDate| {
            let nine = |day: NaiveDate| {
                rome.from_local_datetime(&day.and_hms_opt(9, 0, 0).unwrap())
                    .unwrap()
                    .to_utc()
            };
            let mut event = event(0, 0, 0);
            event.start = nine(first);
            event.end = nine(first + Duration::days(1));
            event
        };
        // Spring: 23 hours, a block on each day.
        let first = NaiveDate::from_ymd_opt(2027, 3, 27).unwrap();
        let days = week_days(&[nine_to_nine(first)], &run(first, 2), rome);
        assert!(days.iter().all(|day| day.all_day.is_empty()));
        assert!(days.iter().all(|day| day.blocks.len() == 1));
        // Autumn: 25 hours, one bar with its start time on the first day.
        let first = NaiveDate::from_ymd_opt(2026, 10, 24).unwrap();
        let event = nine_to_nine(first);
        let days = week_days(std::slice::from_ref(&event), &run(first, 2), rome);
        assert!(days.iter().all(|day| day.all_day == [0]));
        assert!(days.iter().all(|day| day.blocks.is_empty()));
        assert_eq!(
            bar_start_time(&event, first, rome).map(|start| start.time()),
            NaiveTime::from_hms_opt(9, 0, 0)
        );
    }

    #[test]
    fn a_declined_long_timed_event_is_left_out() {
        let mut trip = event(14, 0, 44 * 60);
        trip.response = ResponseType::Declined;
        let days = week_days(std::slice::from_ref(&trip), &run(nov(9), 3), utc());
        assert!(
            days.iter()
                .all(|day| day.all_day.is_empty() && day.blocks.is_empty())
        );
    }

    #[test]
    fn an_all_day_bar_shows_no_start_time() {
        let mut holiday = event(0, 0, 24 * 60);
        holiday.all_day = true;
        let conference = event(0, 0, 3 * 24 * 60 - 1);
        assert_eq!(bar_start_time(&holiday, nov(9), utc()), None);
        assert_eq!(bar_start_time(&conference, nov(9), utc()), None);
    }

    #[test]
    fn a_timed_event_shorter_than_a_day_keeps_a_block_per_day() {
        let overnight = event(22, 0, 4 * 60);
        let almost_a_day = event(9, 0, 24 * 60 - 1);
        let days = week_days(&[overnight, almost_a_day], &run(nov(9), 2), utc());
        assert!(days.iter().all(|day| day.all_day.is_empty()));
        let blocks: Vec<Vec<_>> = days
            .iter()
            .map(|day| day.blocks.iter().map(|block| block.event_index).collect())
            .collect();
        assert_eq!(blocks, [vec![1, 0], vec![1, 0]]);
    }

    #[test]
    fn a_timed_event_of_exactly_a_day_is_a_bar() {
        let day_long = event(9, 0, 24 * 60);
        let days = week_days(std::slice::from_ref(&day_long), &run(nov(9), 3), utc());
        let covered: Vec<_> = days.iter().map(|day| day.all_day.len()).collect();
        assert_eq!(covered, [1, 1, 0]);
    }

    #[test]
    fn a_one_day_all_day_event_covers_one_day_in_any_time_zone() {
        let mut holiday = event(0, 0, 24 * 60);
        holiday.all_day = true;
        let sunday = NaiveDate::from_ymd_opt(2026, 11, 8).unwrap();
        for hours in [-5, 0, 1, 14] {
            let offset = FixedOffset::east_opt(hours * 3600).unwrap();
            let days = week_days(std::slice::from_ref(&holiday), &run(sunday, 3), offset);
            let covered: Vec<_> = days.iter().map(|day| day.all_day.len()).collect();
            assert_eq!(covered, [0, 1, 0], "UTC{hours:+}");
        }
    }

    #[test]
    fn an_all_day_event_sent_at_local_midnight_keeps_its_day() {
        let warsaw = FixedOffset::east_opt(2 * 3600).unwrap();
        let mut holiday = event(0, 0, 24 * 60);
        holiday.start -= Duration::hours(2);
        holiday.end -= Duration::hours(2);
        holiday.all_day = true;
        assert_eq!(all_day_dates(&holiday, warsaw), (nov(9), nov(10)));
    }

    #[test]
    fn a_new_zealand_all_day_event_keeps_its_day() {
        let auckland = chrono_tz::Pacific::Auckland;
        let berlin = chrono_tz::Europe::Berlin;
        let mut holiday = event(0, 0, 24 * 60);
        holiday.start -= Duration::hours(13);
        holiday.end -= Duration::hours(13);
        holiday.all_day = true;
        assert_eq!(all_day_dates(&holiday, auckland), (nov(9), nov(10)));
        holiday.time_zone = Some("New Zealand Standard Time".into());
        assert_eq!(all_day_dates(&holiday, berlin), (nov(9), nov(10)));
    }

    #[test]
    fn a_multi_day_all_day_event_covers_each_of_its_days_once() {
        let mut trip = event(0, 0, 3 * 24 * 60);
        trip.all_day = true;
        let warsaw = FixedOffset::east_opt(3600).unwrap();
        let days = week_days(&[trip], &run(nov(8), 5), warsaw);
        let covered: Vec<_> = days.iter().map(|day| day.all_day.len()).collect();
        assert_eq!(covered, [0, 1, 1, 1, 0]);
    }

    #[test]
    fn a_block_ending_at_23_59_covers_its_last_day() {
        let conference = event(0, 0, 3 * 24 * 60 - 1);
        assert_eq!(all_day_dates(&conference, utc()), (nov(9), nov(12)));
    }

    #[test]
    fn spans_start_and_step_like_teams() {
        let layout = layout();
        let (wednesday, monday) = (nov(11), nov(9));
        assert_eq!(CalendarSpan::Day.start_for(wednesday, &layout), wednesday);
        assert_eq!(CalendarSpan::WorkWeek.start_for(wednesday, &layout), monday);
        assert_eq!(CalendarSpan::Week.start_for(wednesday, &layout), monday);
        assert_eq!(CalendarSpan::Week.start_for(nov(15), &layout), monday);
        assert_eq!(
            CalendarSpan::Day.shifted(wednesday, 1, &layout),
            wednesday + Duration::days(1)
        );
        assert_eq!(visible_dates(CalendarSpan::Week, monday, &layout).len(), 7);
        assert_eq!(
            visible_dates(CalendarSpan::WorkWeek, monday, &layout).len(),
            5
        );
        assert_eq!(
            dates_range(&run(monday, 5), utc()),
            (
                local_midnight(monday, utc()),
                local_midnight(nov(14), utc())
            )
        );
    }

    #[test]
    fn events_take_the_colour_index_of_their_calendar() {
        use store::{CalendarAccounts, GoogleAccount, GoogleCalendarInfo, GoogleTokenSet};
        let calendar = |id: &str| GoogleCalendarInfo {
            id: id.into(),
            summary: id.into(),
            selected: true,
            primary: false,
        };
        let accounts = CalendarAccounts {
            google_accounts: vec![
                GoogleAccount {
                    id: "a".into(),
                    email: "a@example.com".into(),
                    calendars: vec![calendar("primary"), calendar("family")],
                    tokens: GoogleTokenSet::default(),
                },
                GoogleAccount {
                    id: "b".into(),
                    email: "b@example.com".into(),
                    calendars: vec![calendar("work")],
                    tokens: GoogleTokenSet::default(),
                },
            ],
            ..CalendarAccounts::default()
        };
        let mut google = event(9, 0, 30);
        google.source = chatsvc::CalendarSource::Google;
        google.account_id = Some("b".into());
        google.calendar_id = Some("work".into());
        assert_eq!(calendar_index(&google, &accounts), 3);
        google.account_id = Some("a".into());
        google.calendar_id = Some("family".into());
        assert_eq!(calendar_index(&google, &accounts), 2);
        assert_eq!(calendar_index(&event(9, 0, 30), &accounts), 0);

        // Other Outlook calendars come after Google, CalDAV and ICS: those keep their colours.
        let mut accounts = accounts;
        accounts.outlook_calendars = vec![
            store::OutlookCalendarInfo::new("holidays", "Holidays", false),
            store::OutlookCalendarInfo::new("team", "Team", true),
        ];
        let mut group = event(9, 0, 30);
        group.source = chatsvc::CalendarSource::OutlookOther;
        group.account_id = Some("group".into());
        group.calendar_id = Some("team".into());
        assert_eq!(calendar_index(&group, &accounts), 5);
        group.account_id = Some("mailbox".into());
        group.calendar_id = Some("holidays".into());
        assert_eq!(calendar_index(&group, &accounts), 4);
        assert_eq!(calendar_index(&google, &accounts), 2);
    }

    #[test]
    fn labels_read_like_teams() {
        assert_eq!(hour_label(0, true), "12 AM");
        assert_eq!(hour_label(13, true), "1 PM");
        assert_eq!(hour_label(13, false), "13:00");
        assert_eq!(hour_label(7, false), "07:00");
        app_base::format::set_date_locale(Some("ko-KR"));
        assert_eq!(hour_label(0, true), "오전 12시");
        assert_eq!(hour_label(13, true), "오후 1시");
        assert_eq!(hour_label(13, false), "13:00");
        app_base::format::set_date_locale(None);
    }

    #[test]
    fn show_as_picks_the_event_look() {
        let mut following = event(9, 0, 30);
        following.show_as = ShowAs::Free;
        following.response = ResponseType::Tentative;
        let mut tentative = event(9, 0, 30);
        tentative.show_as = ShowAs::Tentative;
        let mut away = event(9, 0, 30);
        away.show_as = ShowAs::OutOfOffice;
        assert_eq!(event_look(&following), EventLook::Free);
        assert_eq!(event_look(&tentative), EventLook::Tentative);
        let mut elsewhere = event(9, 0, 30);
        elsewhere.show_as = ShowAs::WorkingElsewhere;
        assert_eq!(event_look(&away), EventLook::OutOfOffice);
        assert_eq!(event_look(&elsewhere), EventLook::Busy);
        assert_eq!(event_look(&event(9, 0, 30)), EventLook::Busy);
    }

    /// A meeting from `start` to `end` on the wall clock of `zone` on `date`.
    fn meeting_in<Tz: TimeZone + Copy>(
        zone: Tz,
        date: NaiveDate,
        start: (u32, u32),
        end: (u32, u32),
    ) -> CalendarEvent {
        let at = |(hour, minute): (u32, u32)| {
            zone.from_local_datetime(&date.and_hms_opt(hour, minute, 0).unwrap())
                .earliest()
                .unwrap()
                .to_utc()
        };
        CalendarEvent {
            start: at(start),
            end: at(end),
            ..event(0, 0, 0)
        }
    }

    fn date(year: i32, month: u32, day: u32) -> NaiveDate {
        NaiveDate::from_ymd_opt(year, month, day).unwrap()
    }

    fn block_minutes(days: &[WeekDay]) -> Vec<(i64, i64)> {
        days.iter()
            .flat_map(|day| &day.blocks)
            .map(|block| (block.start_minute, block.end_minute))
            .collect()
    }

    #[test]
    fn a_meeting_sits_at_its_own_time_on_either_side_of_a_daylight_saving_switch() {
        // Rome switches to summer time on 28 March 2027 and back on 31 October.
        let rome = chrono_tz::Europe::Rome;
        let dates = [
            date(2027, 3, 26),
            date(2027, 3, 28),
            date(2027, 4, 5),
            date(2027, 10, 31),
            date(2027, 12, 6),
        ];
        for date in dates {
            let meeting = meeting_in(rome, date, (10, 0), (11, 0));
            let days = week_days(&[meeting], &[date], rome);
            assert_eq!(block_minutes(&days), [(600, 660)], "{date}");
        }
        // The hour the switch skips is not a row of its own: 01:30 to 03:30 is one hour
        // long but covers the rows from 01:30 to 03:30.
        let switch = date(2027, 3, 28);
        let across = meeting_in(rome, switch, (1, 30), (3, 30));
        assert_eq!(across.end - across.start, Duration::hours(1));
        let days = week_days(&[across], &[switch], rome);
        assert_eq!(block_minutes(&days), [(90, 210)]);
        // The week loaded around the switch starts and ends at the local midnights.
        assert_eq!(
            dates_range(&run(date(2027, 3, 22), 7), rome),
            (
                Utc.with_ymd_and_hms(2027, 3, 21, 23, 0, 0).unwrap(),
                Utc.with_ymd_and_hms(2027, 3, 28, 22, 0, 0).unwrap(),
            )
        );
    }

    #[test]
    fn a_meeting_across_the_repeated_hour_keeps_its_real_length() {
        // Rome goes back from 03:00 to 02:00 on 31 October 2027. From 02:45 summer time
        // to 02:15 winter time is half an hour that ends at an earlier wall-clock time.
        let rome = chrono_tz::Europe::Rome;
        let switch = date(2027, 10, 31);
        let across = CalendarEvent {
            start: Utc.with_ymd_and_hms(2027, 10, 31, 0, 45, 0).unwrap(),
            end: Utc.with_ymd_and_hms(2027, 10, 31, 1, 15, 0).unwrap(),
            ..event(0, 0, 0)
        };
        let days = week_days(&[across], &[switch], rome);
        assert_eq!(block_minutes(&days), [(165, 195)]);
    }

    #[test]
    fn a_whole_days_block_across_a_switch_is_all_day_in_the_zone() {
        // Midnight on 24 March (winter time) to 23:59 on 28 March (summer time).
        let rome = chrono_tz::Europe::Rome;
        let block = CalendarEvent {
            start: Utc.with_ymd_and_hms(2027, 3, 23, 23, 0, 0).unwrap(),
            end: Utc.with_ymd_and_hms(2027, 3, 28, 21, 59, 0).unwrap(),
            ..event(0, 0, 0)
        };
        assert!(is_effective_all_day(&block, rome));
        assert_eq!(
            all_day_dates(&block, rome),
            (date(2027, 3, 24), date(2027, 3, 29))
        );
        // With the start's offset for both ends, the end reads 22:59.
        assert!(!is_effective_all_day(
            &block,
            FixedOffset::east_opt(3600).unwrap()
        ));
    }

    #[test]
    fn a_day_whose_midnight_a_switch_skips_starts_when_the_clock_resumes() {
        // Santiago moves its clocks from 00:00 to 01:00 on 6 September 2026.
        let santiago = chrono_tz::America::Santiago;
        let day = date(2026, 9, 6);
        assert_eq!(
            local_midnight(day, santiago),
            Utc.with_ymd_and_hms(2026, 9, 6, 4, 0, 0).unwrap()
        );
        let meetings = [
            meeting_in(santiago, day, (1, 0), (1, 30)),
            meeting_in(santiago, day, (9, 0), (9, 30)),
        ];
        let days = week_days(&meetings, &[day], santiago);
        assert_eq!(block_minutes(&days), [(60, 90), (540, 570)]);
    }

    #[test]
    fn a_day_a_switch_skips_whole_starts_and_ends_when_the_clock_jumps() {
        // Samoa went from 29 to 31 December 2011: the 30th never began there.
        let apia = chrono_tz::Pacific::Apia;
        let jump = Utc.with_ymd_and_hms(2011, 12, 30, 10, 0, 0).unwrap();
        assert_eq!(local_midnight(date(2011, 12, 30), apia), jump);
        assert_eq!(local_midnight(date(2011, 12, 31), apia), jump);
    }

    #[test]
    fn the_hours_of_another_zone_follow_the_clock_of_the_day() {
        use chrono::Timelike as _;
        use chrono_tz::{Asia, Europe, UTC};
        let labels = |zone: chrono_tz::Tz, date: NaiveDate| -> Vec<String> {
            (hours_in_zone(Europe::Rome, &zone, date).iter())
                .map(|time| secondary_hour_label(time.hour(), time.minute(), false))
                .collect()
        };
        let winter = labels(UTC, date(2027, 1, 15));
        assert_eq!((&*winter[0], &*winter[10]), ("23:00", "09:00"));
        // The clocks go forward at 2:00: 10:00 in Rome is 8:00 UTC from then on.
        let change = labels(UTC, date(2027, 3, 28));
        assert_eq!((&*change[1], &*change[3]), ("00:00", "01:00"));
        assert_eq!(change[10], "08:00");
        assert_eq!(change.len(), 24);
        let back = labels(UTC, date(2027, 10, 31));
        assert_eq!((&*back[2], &*back[10]), ("00:00", "09:00"));
        assert_eq!(labels(Asia::Kolkata, date(2027, 1, 15))[9], "13:30");
    }
}
