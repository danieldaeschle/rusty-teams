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
