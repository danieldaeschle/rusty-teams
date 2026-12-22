use chatsvc::{CalendarEvent, ResponseType, ShowAs};

pub use crate::calendar_prefs::WeekendWorkWeek;
use chrono::{
    DateTime, Datelike, Duration, FixedOffset, Months, NaiveDate, NaiveTime, TimeZone, Utc, Weekday,
};

pub const MINUTES_PER_DAY: i64 = 24 * 60;
pub const MONTH_GRID_DAYS: i64 = 42;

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

pub fn week_start(date: NaiveDate, first_day: Weekday) -> NaiveDate {
    let back = (7 + date.weekday().num_days_from_monday() - first_day.num_days_from_monday()) % 7;
    date - Duration::days(i64::from(back))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CalendarSpan {
    Day,
    #[default]
    WorkWeek,
    Week,
    Month,
}

impl CalendarSpan {
    pub const ALL: [CalendarSpan; 4] = [
        CalendarSpan::Day,
        CalendarSpan::WorkWeek,
        CalendarSpan::Week,
        CalendarSpan::Month,
    ];

    /// Locale key of the span's name (`calendar.view.span_*`).
    pub fn label_key(self) -> &'static str {
        match self {
            CalendarSpan::Day => "calendar.view.span_day",
            CalendarSpan::WorkWeek => "calendar.view.span_work_week",
            CalendarSpan::Week => "calendar.view.span_week",
            CalendarSpan::Month => "calendar.view.span_month",
        }
    }

    pub fn label(self) -> String {
        app_base::ui_locale::tr(self.label_key())
    }

    /// First date of the range that contains `date`.
    pub fn start_for(self, date: NaiveDate, layout: &WeekLayout) -> NaiveDate {
        match self {
            CalendarSpan::Day => date,
            CalendarSpan::WorkWeek => work_week_for(date, layout),
            CalendarSpan::Week => week_start(date, layout.first_day),
            CalendarSpan::Month => month_grid_start(date, layout.first_day),
        }
    }

    pub fn shifted(self, start: NaiveDate, steps: i32, layout: &WeekLayout) -> NaiveDate {
        match self {
            CalendarSpan::Day => start + Duration::days(i64::from(steps)),
            CalendarSpan::WorkWeek | CalendarSpan::Week => {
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
        CalendarSpan::WorkWeek => {
            let work_days = layout.effective_work_days();
            (0..7)
                .map(|day| start + Duration::days(day))
                .filter(|date| work_days.contains(&date.weekday()))
                .collect()
        }
    }
}

pub fn first_of_month(date: NaiveDate) -> NaiveDate {
    date.with_day(1).unwrap_or(date)
}

pub fn month_grid_start(date: NaiveDate, first_day: Weekday) -> NaiveDate {
    week_start(first_of_month(date), first_day)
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

pub fn local_midnight(date: NaiveDate, offset: FixedOffset) -> DateTime<Utc> {
    date.and_hms_opt(0, 0, 0)
        .and_then(|local| local.and_local_timezone(offset).single())
        .map(|local| local.with_timezone(&Utc))
        .unwrap_or_else(|| date.and_hms_opt(0, 0, 0).unwrap_or_default().and_utc())
}

/// UTC range from the first date's midnight to the midnight after the last date.
pub fn dates_range(dates: &[NaiveDate], offset: FixedOffset) -> (DateTime<Utc>, DateTime<Utc>) {
    let first = dates.first().copied().unwrap_or_default();
    let last = dates.last().copied().unwrap_or(first);
    (
        local_midnight(first, offset),
        local_midnight(last + Duration::days(1), offset),
    )
}

pub fn week_range(
    start: NaiveDate,
    days: i64,
    offset: FixedOffset,
) -> (DateTime<Utc>, DateTime<Utc>) {
    (
        local_midnight(start, offset),
        local_midnight(start + Duration::days(days), offset),
    )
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
        chatsvc::CalendarSource::Outlook => 0,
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
pub fn is_effective_all_day(event: &CalendarEvent, offset: FixedOffset) -> bool {
    if event.all_day {
        return true;
    }
    let start = event.start.with_timezone(&offset);
    let end = event.end.with_timezone(&offset);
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
/// begins on the day the event starts. `None` for all-day events and for the parts that continue it on later
/// rows, which would otherwise repeat a start time that is not theirs.
/// The day is checked with the grid's `offset`, as [`week_days`] places the bar. The time shown
/// is the one in `zone` at the event's start, so it is right across a daylight saving change.
pub fn bar_start_time<Tz: TimeZone>(
    event: &CalendarEvent,
    first_day: NaiveDate,
    offset: FixedOffset,
    zone: &Tz,
) -> Option<DateTime<FixedOffset>> {
    let grid_day = event.start.with_timezone(&offset).date_naive();
    (!is_effective_all_day(event, offset) && grid_day == first_day)
        .then(|| event.start.with_timezone(zone).fixed_offset())
}

pub fn all_day_dates(event: &CalendarEvent, offset: FixedOffset) -> (NaiveDate, NaiveDate) {
    let (start, end) = if event.all_day {
        let nearest_midnight = |time: DateTime<Utc>| (time + Duration::hours(12)).date_naive();
        (nearest_midnight(event.start), nearest_midnight(event.end))
    } else {
        let end = event.end.with_timezone(&offset);
        let end_day = end.date_naive();
        (
            event.start.with_timezone(&offset).date_naive(),
            if end.time() == NaiveTime::MIN {
                end_day
            } else {
                end_day + Duration::days(1)
            },
        )
    };
    (start, end.max(start + Duration::days(1)))
}

pub fn week_days(
    events: &[CalendarEvent],
    dates: &[NaiveDate],
    offset: FixedOffset,
) -> Vec<WeekDay> {
    dates
        .iter()
        .map(|&date| {
            let (day_start, day_end) = week_range(date, 1, offset);
            let mut all_day = Vec::new();
            let mut spans = Vec::new();
            for (index, event) in events.iter().enumerate() {
                if !shown_in_calendar(event) {
                    continue;
                }
                if event.all_day {
                    let (first, end) = all_day_dates(event, offset);
                    if first <= date && date < end {
                        all_day.push(index);
                    }
                    continue;
                }
                if event.end <= day_start || event.start >= day_end {
                    continue;
                }
                if is_effective_all_day(event, offset) || lasts_a_day_or_longer(event) {
                    all_day.push(index);
                    continue;
                }
                let start_minute = (event.start.max(day_start) - day_start).num_minutes();
                let end_minute = (event.end.min(day_end) - day_start).num_minutes();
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

/// How many lines the bars of a row use.
pub fn all_day_lanes(bars: &[AllDayBar]) -> usize {
    bars.iter().map(|bar| bar.lane + 1).max().unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;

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
        assert_eq!(bar_start_time(&trip, nov(10), utc(), &Utc), None);
        assert_eq!(
            bar_start_time(&trip, nov(9), utc(), &Utc).map(|start| start.time()),
            NaiveTime::from_hms_opt(14, 0, 0)
        );
    }

    #[test]
    fn a_bar_shows_the_start_time_of_its_own_season() {
        // The grid is laid out in summer time (UTC+2), the meeting is in winter time (UTC+1).
        let summer = FixedOffset::east_opt(2 * 3600).unwrap();
        let winter = FixedOffset::east_opt(3600).unwrap();
        let shown = |event: &CalendarEvent, day| {
            bar_start_time(event, day, summer, &winter).map(|start| start.time())
        };
        let trip = event(13, 0, 44 * 60);
        assert_eq!(shown(&trip, nov(9)), NaiveTime::from_hms_opt(14, 0, 0));
        // 23:30 in winter time is on the next day in the grid; the time is on that bar.
        let late = event(22, 30, 44 * 60);
        assert_eq!(shown(&late, nov(9)), None);
        assert_eq!(shown(&late, nov(10)), NaiveTime::from_hms_opt(23, 30, 0));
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
        assert_eq!(bar_start_time(&holiday, nov(9), utc(), &Utc), None);
        assert_eq!(bar_start_time(&conference, nov(9), utc(), &Utc), None);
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
}
