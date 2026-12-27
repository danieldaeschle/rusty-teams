//! The six weeks a month view shows.

use chrono::{Datelike as _, Duration, NaiveDate, Weekday};

pub const MONTH_GRID_DAYS: i64 = 42;

pub fn week_start(date: NaiveDate, first_day: Weekday) -> NaiveDate {
    let back = (7 + date.weekday().num_days_from_monday() - first_day.num_days_from_monday()) % 7;
    date - Duration::days(i64::from(back))
}

pub fn first_of_month(date: NaiveDate) -> NaiveDate {
    date.with_day(1).unwrap_or(date)
}

pub fn month_grid_start(date: NaiveDate, first_day: Weekday) -> NaiveDate {
    week_start(first_of_month(date), first_day)
}

/// Week number for the week containing `date`: ISO 8601 when the week starts on Monday;
/// otherwise the week that holds 1 January is week 1 (Outlook's "Starts on Jan 1").
pub fn week_number(date: NaiveDate, first_day: Weekday) -> u32 {
    let start = week_start(date, first_day);
    if first_day == Weekday::Mon {
        return start.iso_week().week();
    }
    let end = start + Duration::days(6);
    let jan1 = NaiveDate::from_ymd_opt(end.year(), 1, 1).unwrap_or(end);
    let week_one = week_start(jan1, first_day);
    ((start - week_one).num_days() / 7 + 1) as u32
}

#[cfg(test)]
mod tests {
    use super::*;

    fn day(year: i32, month: u32, d: u32) -> NaiveDate {
        NaiveDate::from_ymd_opt(year, month, d).unwrap()
    }

    #[test]
    fn monday_start_uses_iso_8601_week_numbers() {
        // 2026-01-01 is Thursday: ISO week 1 starts Monday 2025-12-29.
        assert_eq!(week_number(day(2025, 12, 28), Weekday::Mon), 52);
        assert_eq!(week_number(day(2025, 12, 29), Weekday::Mon), 1);
        assert_eq!(week_number(day(2026, 1, 4), Weekday::Mon), 1);
        // 2026 has 53 ISO weeks; week 53 starts Monday 2026-12-28.
        assert_eq!(week_number(day(2026, 12, 28), Weekday::Mon), 53);
        assert_eq!(week_number(day(2027, 1, 3), Weekday::Mon), 53);
        assert_eq!(week_number(day(2027, 1, 4), Weekday::Mon), 1);
    }

    #[test]
    fn non_monday_start_uses_week_holding_jan_1_as_week_1() {
        // Sunday start: 2026-01-01 is Thursday, so week 1 starts Sunday 2025-12-28.
        assert_eq!(week_number(day(2025, 12, 27), Weekday::Sun), 52);
        assert_eq!(week_number(day(2025, 12, 28), Weekday::Sun), 1);
        assert_eq!(week_number(day(2026, 1, 3), Weekday::Sun), 1);
        // 2027-01-01 is Friday, so week 1 of 2027 starts Sunday 2026-12-27.
        assert_eq!(week_number(day(2026, 12, 26), Weekday::Sun), 52);
        assert_eq!(week_number(day(2026, 12, 27), Weekday::Sun), 1);
        // 2022 had 53 weeks when starting on Sunday (2022-01-01 Sat -> 2021-12-26; 2023-01-01 Sun).
        assert_eq!(week_number(day(2022, 12, 25), Weekday::Sun), 53);
        assert_eq!(week_number(day(2023, 1, 1), Weekday::Sun), 1);
        // Saturday start: 2026-01-01 is Thursday, so week 1 starts Saturday 2025-12-27.
        assert_eq!(week_number(day(2025, 12, 26), Weekday::Sat), 52);
        assert_eq!(week_number(day(2025, 12, 27), Weekday::Sat), 1);
    }
}
