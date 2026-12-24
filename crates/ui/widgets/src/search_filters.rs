//! Filters of a message search: who wrote it and when.

use app_base::ui_locale::tr;
use chrono::{Datelike as _, Duration, NaiveDate};

const ORG_PREFIX: &str = "8:orgid:";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DateRange {
    Today,
    Yesterday,
    ThisWeek,
    ThisMonth,
}

impl DateRange {
    pub const ALL: [DateRange; 4] = [
        DateRange::Today,
        DateRange::Yesterday,
        DateRange::ThisWeek,
        DateRange::ThisMonth,
    ];

    pub fn label(self) -> String {
        tr(match self {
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
        }
    }

    pub fn contains(self, date: NaiveDate, today: NaiveDate) -> bool {
        let (first, last) = self.days(today);
        first <= date && date <= last
    }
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
}
