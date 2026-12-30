//! Filters of a message search: who wrote it and when.

use std::ops::Range;

use app_base::format::date_label;
use app_base::ui_locale::tr;
use chrono::{DateTime, Datelike as _, Days, Duration, Local, NaiveDate, NaiveTime, TimeZone, Utc};
use teams_core::substrate_search::{FileFilter, FileKind, MessageFilter};

const ORG_PREFIX: &str = "8:orgid:";
const MINUTES_PER_DAY: i64 = 24 * 60;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DateRange {
    Today,
    Yesterday,
    ThisWeek,
    ThisMonth,
    /// The first and the last day, as picked in the calendar.
    Between(NaiveDate, NaiveDate),
}

impl DateRange {
    /// Those with a name.
    pub const ALL: [DateRange; 4] = [
        DateRange::Today,
        DateRange::Yesterday,
        DateRange::ThisWeek,
        DateRange::ThisMonth,
    ];

    pub fn label(self) -> String {
        tr(match self {
            DateRange::Between(first, last) if first == last => {
                return date_label(first);
            }
            DateRange::Between(first, last) => {
                return format!("{} – {}", date_label(first), date_label(last));
            }
            DateRange::Today => "regional.today",
            DateRange::Yesterday => "regional.yesterday",
            DateRange::ThisWeek => "status.duration_this_week",
            DateRange::ThisMonth => "state.find.this_month",
        })
    }

    /// The first and the last day.
    pub fn days(self, today: NaiveDate) -> (NaiveDate, NaiveDate) {
        match self {
            DateRange::Today => (today, today),
            DateRange::Yesterday => {
                let yesterday = today.pred_opt().unwrap_or(today);
                (yesterday, yesterday)
            }
            DateRange::ThisWeek => {
                // Teams starts this week on Sunday, whatever the language.
                let days = i64::from(today.weekday().num_days_from_sunday());
                (today - Duration::days(days), today)
            }
            DateRange::ThisMonth => (today.with_day(1).unwrap_or(today), today),
            DateRange::Between(first, last) => (first, last),
        }
    }

    pub fn contains(self, date: NaiveDate, today: NaiveDate) -> bool {
        let (first, last) = self.days(today);
        first <= date && date <= last
    }

    /// From the start of the first day until the last one is over.
    pub fn times(self, today: NaiveDate) -> Range<DateTime<Utc>> {
        let (first, last) = self.days(today);
        start_of(&Local, first)..start_of(&Local, last + Days::new(1))
    }

    /// The same for the files Teams finds.
    pub fn file_filter(self, today: NaiveDate) -> FileFilter {
        let times = self.times(today);
        FileFilter::Modified {
            from: times.start,
            before: times.end,
        }
    }

    /// The same for Teams.
    pub fn server_filter(self, today: NaiveDate) -> MessageFilter {
        let times = self.times(today);
        MessageFilter::Sent {
            from: times.start,
            before: times.end,
        }
    }
}

pub fn file_kind_name(kind: FileKind) -> String {
    match kind {
        FileKind::Word => "Word".to_owned(),
        FileKind::Excel => "Excel".to_owned(),
        FileKind::PowerPoint => "PowerPoint".to_owned(),
        FileKind::Pdf => "PDF".to_owned(),
        FileKind::OneNote => "OneNote".to_owned(),
        FileKind::Images => tr("search_page.images"),
        FileKind::Text => tr("search_page.text_file"),
        FileKind::Loop => "Loop".to_owned(),
    }
}

/// The first moment of a day. The clock can skip midnight, and in Samoa it once skipped a day.
fn start_of(zone: &impl TimeZone, day: NaiveDate) -> DateTime<Utc> {
    let midnight = day.and_time(NaiveTime::MIN);
    let mut minutes = (0..=MINUTES_PER_DAY).map(|minute| midnight + Duration::minutes(minute));
    minutes
        .find_map(|time| zone.from_local_datetime(&time).earliest())
        .map_or_else(|| midnight.and_utc(), |start| start.to_utc())
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Sender {
    pub user_id: String,
    pub name: String,
}

/// The part after the last `:`, as the cache stores the sender of a message.
pub fn bare_user_id(user_id: &str) -> String {
    let id = user_id.rsplit(':').next().unwrap_or(user_id);
    id.to_ascii_lowercase()
}

pub fn same_user(first: &str, second: &str) -> bool {
    bare_user_id(first) == bare_user_id(second)
}

pub fn user_mri(user_id: &str) -> String {
    if user_id.contains(':') {
        user_id.to_owned()
    } else {
        format!("{ORG_PREFIX}{user_id}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_person_is_the_same_with_and_without_a_prefix() {
        assert!(same_user("8:orgid:ABC-1", "abc-1"));
        assert!(same_user("8:live:.cid.f00", ".cid.f00"));
        assert!(!same_user("8:orgid:abc-1", "abc-2"));
    }

    fn day(day: u32) -> NaiveDate {
        NaiveDate::from_ymd_opt(2026, 12, day).unwrap()
    }

    #[test]
    fn own_dates_are_whole_days() {
        let range = DateRange::Between(day(3), day(9));
        for (date, inside) in [(2, false), (3, true), (9, true), (10, false)] {
            assert_eq!(range.contains(day(date), day(24)), inside, "{date}");
        }
        let MessageFilter::Sent { from, before } = range.server_filter(day(24)) else {
            panic!("expected a time filter");
        };
        let local = |time: DateTime<Utc>| time.with_timezone(&Local).naive_local();
        assert_eq!(local(from), day(3).and_time(NaiveTime::MIN));
        assert_eq!(local(before), day(10).and_time(NaiveTime::MIN));
    }

    #[test]
    fn a_day_starts_when_its_first_minute_exists() {
        for (zone, date, start) in [
            // Midnight exists twice, then not, then the whole day is missing.
            (
                chrono_tz::America::Havana,
                "2024-11-03",
                "2024-11-03T04:00:00Z",
            ),
            (
                chrono_tz::America::Havana,
                "2024-03-10",
                "2024-03-10T05:00:00Z",
            ),
            (
                chrono_tz::America::Toronto,
                "1919-03-31",
                "1919-03-31T04:30:00Z",
            ),
            (
                chrono_tz::Pacific::Apia,
                "2011-12-29",
                "2011-12-29T10:00:00Z",
            ),
            (
                chrono_tz::Pacific::Apia,
                "2011-12-30",
                "2011-12-30T10:00:00Z",
            ),
        ] {
            let start: DateTime<Utc> = start.parse().unwrap();
            assert_eq!(start_of(&zone, date.parse().unwrap()), start, "{date}");
        }
    }

    #[test]
    fn one_day_shows_a_single_date() {
        let range = DateRange::Between(day(3), day(9)).label();
        assert_eq!(
            range,
            format!("{} – {}", date_label(day(3)), date_label(day(9)))
        );
        assert_eq!(
            DateRange::Between(day(3), day(3)).label(),
            date_label(day(3))
        );
    }
}
