//! How a series repeats, and what Graph and iCalendar call it.

use chrono::{Datelike, NaiveDate, Weekday, WeekdaySet};
use serde_json::{Value, json};

const RELATIVE_WEEKS: [&str; 5] = ["first", "second", "third", "fourth", "last"];
const LAST_WEEK: usize = RELATIVE_WEEKS.len() - 1;

/// Which day of its month a monthly or yearly series falls on. Both come from the first meeting.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MonthDay {
    /// "On day 20"
    Date,
    /// "On the third Sunday"
    Weekday,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Repeat {
    #[default]
    Never,
    Daily {
        every: u32,
    },
    Weekly {
        every: u32,
        /// Days of the calendar of the user, the one of the first meeting among them.
        days: WeekdaySet,
        /// Decides which days belong to one week when some weeks are left out.
        week_start: Weekday,
    },
    Monthly {
        every: u32,
        on: MonthDay,
    },
    Yearly {
        on: MonthDay,
    },
}

/// Index into first to fourth and last. The fifth Sunday of a month is the last one, and not every
/// month has a fifth.
pub fn week_of_month(date: NaiveDate) -> usize {
    (date.day0() as usize / 7).min(LAST_WEEK)
}

/// iCalendar leaves out the months without a 31st. Outlook takes their last day then, so the rule
/// asks for the last of the days there are.
fn month_day_rule(day: u32) -> String {
    const EVERY_MONTH_HAS: u32 = 28;
    if day <= EVERY_MONTH_HAS {
        return format!("BYMONTHDAY={day}");
    }
    let days: Vec<String> = (EVERY_MONTH_HAS..=day).map(|day| day.to_string()).collect();
    format!("BYMONTHDAY={};BYSETPOS=-1", days.join(","))
}

fn shift_weekday(day: Weekday, days: i64) -> Weekday {
    let index = (i64::from(day.num_days_from_monday()) + days).rem_euclid(7);
    Weekday::try_from(index as u8).unwrap_or(day)
}

fn day_name(weekday: Weekday) -> &'static str {
    match weekday {
        Weekday::Mon => "monday",
        Weekday::Tue => "tuesday",
        Weekday::Wed => "wednesday",
        Weekday::Thu => "thursday",
        Weekday::Fri => "friday",
        Weekday::Sat => "saturday",
        Weekday::Sun => "sunday",
    }
}

fn day_code(weekday: Weekday) -> &'static str {
    match weekday {
        Weekday::Mon => "MO",
        Weekday::Tue => "TU",
        Weekday::Wed => "WE",
        Weekday::Thu => "TH",
        Weekday::Fri => "FR",
        Weekday::Sat => "SA",
        Weekday::Sun => "SU",
    }
}

impl Repeat {
    pub fn weekly_on(days: impl IntoIterator<Item = Weekday>) -> Repeat {
        Repeat::Weekly {
            every: 1,
            days: days.into_iter().collect(),
            week_start: Weekday::Mon,
        }
    }

    /// The same series in a zone where its dates are `days` later.
    pub(crate) fn shifted(self, shift: i64) -> Repeat {
        match self {
            Repeat::Weekly {
                every,
                days,
                week_start,
            } => Repeat::Weekly {
                every,
                days: days
                    .iter(Weekday::Mon)
                    .map(|day| shift_weekday(day, shift))
                    .collect(),
                week_start: shift_weekday(week_start, shift),
            },
            other => other,
        }
    }

    /// Graph `recurrencePattern` of a series with its first meeting on `start`.
    pub(crate) fn graph_pattern(self, start: NaiveDate) -> Option<Value> {
        let week = RELATIVE_WEEKS[week_of_month(start)];
        let weekday = day_name(start.weekday());
        Some(match self {
            Repeat::Never => return None,
            Repeat::Daily { every } => json!({"type": "daily", "interval": every}),
            Repeat::Weekly {
                every,
                days,
                week_start,
            } => json!({
                "type": "weekly",
                "interval": every,
                "daysOfWeek": days.iter(Weekday::Mon).map(day_name).collect::<Vec<_>>(),
                "firstDayOfWeek": day_name(week_start),
            }),
            Repeat::Monthly {
                every,
                on: MonthDay::Date,
            } => json!({"type": "absoluteMonthly", "interval": every, "dayOfMonth": start.day()}),
            Repeat::Monthly {
                every,
                on: MonthDay::Weekday,
            } => json!({
                "type": "relativeMonthly",
                "interval": every,
                "daysOfWeek": [weekday],
                "index": week,
            }),
            Repeat::Yearly { on: MonthDay::Date } => json!({
                "type": "absoluteYearly",
                "interval": 1,
                "dayOfMonth": start.day(),
                "month": start.month(),
            }),
            Repeat::Yearly {
                on: MonthDay::Weekday,
            } => json!({
                "type": "relativeYearly",
                "interval": 1,
                "daysOfWeek": [weekday],
                "index": week,
                "month": start.month(),
            }),
        })
    }

    /// iCalendar rule without the end, for a series with its first meeting on `start`.
    pub(crate) fn rrule(self, start: NaiveDate) -> Option<String> {
        let interval = |every: u32| match every {
            0 | 1 => String::new(),
            every => format!(";INTERVAL={every}"),
        };
        let week = match week_of_month(start) {
            LAST_WEEK => "-1".to_owned(),
            week => (week + 1).to_string(),
        };
        let nth_weekday = format!("{week}{}", day_code(start.weekday()));
        Some(match self {
            Repeat::Never => return None,
            Repeat::Daily { every } => format!("FREQ=DAILY{}", interval(every)),
            Repeat::Weekly {
                every,
                days,
                week_start,
            } => {
                let days: Vec<&str> = days.iter(Weekday::Mon).map(day_code).collect();
                let week_start = match every {
                    0 | 1 => String::new(),
                    _ => format!(";WKST={}", day_code(week_start)),
                };
                format!(
                    "FREQ=WEEKLY{}{week_start};BYDAY={}",
                    interval(every),
                    days.join(",")
                )
            }
            Repeat::Monthly {
                every,
                on: MonthDay::Date,
            } => format!(
                "FREQ=MONTHLY{};{}",
                interval(every),
                month_day_rule(start.day())
            ),
            Repeat::Monthly {
                every,
                on: MonthDay::Weekday,
            } => format!("FREQ=MONTHLY{};BYDAY={nth_weekday}", interval(every)),
            Repeat::Yearly { on: MonthDay::Date } if (start.month(), start.day()) == (2, 29) => {
                format!("FREQ=YEARLY;BYMONTH=2;{}", month_day_rule(start.day()))
            }
            Repeat::Yearly { on: MonthDay::Date } => "FREQ=YEARLY".to_owned(),
            Repeat::Yearly {
                on: MonthDay::Weekday,
            } => format!("FREQ=YEARLY;BYMONTH={};BYDAY={nth_weekday}", start.month()),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn date(year: i32, month: u32, day: u32) -> NaiveDate {
        NaiveDate::from_ymd_opt(year, month, day).unwrap()
    }

    fn every_second_week() -> Repeat {
        Repeat::Weekly {
            every: 2,
            days: [Weekday::Sun, Weekday::Wed].into_iter().collect(),
            week_start: Weekday::Sun,
        }
    }

    #[test]
    fn every_second_week_names_its_days_and_where_the_week_starts() {
        let start = date(2026, 12, 20);
        assert_eq!(
            every_second_week().graph_pattern(start).unwrap(),
            json!({
                "type": "weekly",
                "interval": 2,
                "daysOfWeek": ["wednesday", "sunday"],
                "firstDayOfWeek": "sunday",
            })
        );
        assert_eq!(
            every_second_week().rrule(start).unwrap(),
            "FREQ=WEEKLY;INTERVAL=2;WKST=SU;BYDAY=WE,SU"
        );
    }

    #[test]
    fn a_shifted_week_moves_its_days_and_its_start() {
        assert_eq!(
            every_second_week()
                .shifted(1)
                .rrule(date(2026, 12, 21))
                .unwrap(),
            "FREQ=WEEKLY;INTERVAL=2;WKST=MO;BYDAY=MO,TH"
        );
    }

    #[test]
    fn a_month_repeats_on_the_date_or_on_the_weekday() {
        let third_sunday = date(2026, 12, 20);
        let monthly = |on| Repeat::Monthly { every: 3, on };
        assert_eq!(
            monthly(MonthDay::Weekday)
                .graph_pattern(third_sunday)
                .unwrap(),
            json!({
                "type": "relativeMonthly",
                "interval": 3,
                "daysOfWeek": ["sunday"],
                "index": "third",
            })
        );
        assert_eq!(
            monthly(MonthDay::Weekday).rrule(third_sunday).unwrap(),
            "FREQ=MONTHLY;INTERVAL=3;BYDAY=3SU"
        );
        assert_eq!(
            monthly(MonthDay::Date).rrule(third_sunday).unwrap(),
            "FREQ=MONTHLY;INTERVAL=3;BYMONTHDAY=20"
        );
    }

    #[test]
    fn a_day_not_every_month_has_falls_on_the_last_one() {
        let monthly = Repeat::Monthly {
            every: 1,
            on: MonthDay::Date,
        };
        assert_eq!(
            monthly.rrule(date(2027, 1, 31)).unwrap(),
            "FREQ=MONTHLY;BYMONTHDAY=28,29,30,31;BYSETPOS=-1"
        );
        assert_eq!(
            monthly.rrule(date(2027, 1, 28)).unwrap(),
            "FREQ=MONTHLY;BYMONTHDAY=28"
        );
        let yearly = Repeat::Yearly { on: MonthDay::Date };
        assert_eq!(
            yearly.rrule(date(2028, 2, 29)).unwrap(),
            "FREQ=YEARLY;BYMONTH=2;BYMONTHDAY=28,29;BYSETPOS=-1"
        );
        assert_eq!(yearly.rrule(date(2026, 12, 31)).unwrap(), "FREQ=YEARLY");
    }

    #[test]
    fn the_fifth_weekday_of_a_month_is_the_last() {
        let fifth_thursday = date(2026, 12, 31);
        let yearly = Repeat::Yearly {
            on: MonthDay::Weekday,
        };
        assert_eq!(
            yearly.graph_pattern(fifth_thursday).unwrap(),
            json!({
                "type": "relativeYearly",
                "interval": 1,
                "daysOfWeek": ["thursday"],
                "index": "last",
                "month": 12,
            })
        );
        assert_eq!(
            yearly.rrule(fifth_thursday).unwrap(),
            "FREQ=YEARLY;BYMONTH=12;BYDAY=-1TH"
        );
        assert_eq!(week_of_month(date(2026, 12, 28)), 3);
    }
}
