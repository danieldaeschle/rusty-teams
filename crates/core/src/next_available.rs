//! When somebody can be reached next: inside their working hours and outside their appointments.

use chatsvc::ical::resolve_tzid;
use chrono::{DateTime, Duration, Utc};
use graph::PersonCalendar;

use crate::send_suggestion::working_times;

/// `None` while the person can be reached, and when it is not known or not within the days the
/// calendar was asked for.
pub fn next_available(calendar: &PersonCalendar, now: DateTime<Utc>) -> Option<DateTime<Utc>> {
    let (hours, busy) = (calendar.working_hours.as_ref()?, calendar.busy.as_ref()?);
    let zone = resolve_tzid(hours.time_zone.as_deref()?)?;
    let free = working_times(hours, &zone, now).find_map(|(start, end)| {
        let free = busy.iter().fold(start.max(now), |free, (from, until)| {
            if *from <= free {
                free.max(*until)
            } else {
                free
            }
        });
        (free < end).then_some(free)
    })?;
    let known_until = now + Duration::days(PersonCalendar::DAYS_AHEAD);
    (free > now && free < known_until).then_some(free)
}

#[cfg(test)]
mod tests {
    use chrono::NaiveTime;
    use chrono::Weekday::{Fri, Mon, Thu, Tue, Wed};
    use graph::MailboxWorkingHours;

    use super::*;

    fn at(text: &str) -> DateTime<Utc> {
        text.parse().unwrap()
    }

    /// Berlin, 8 to 17 o'clock, which is 6 to 15 in UTC.
    fn calendar(busy: &[(&str, &str)]) -> PersonCalendar {
        PersonCalendar {
            time_zone: None,
            working_hours: Some(MailboxWorkingHours {
                days: vec![Mon, Tue, Wed, Thu, Fri],
                start: NaiveTime::from_hms_opt(8, 0, 0).unwrap(),
                end: NaiveTime::from_hms_opt(17, 0, 0).unwrap(),
                time_zone: Some("W. Europe Standard Time".to_owned()),
                locale: None,
            }),
            busy: Some(busy.iter().map(|(from, to)| (at(from), at(to))).collect()),
        }
    }

    // Friday, October 9, 2026.
    const NOON: &str = "2026-10-09T10:00:00Z";

    #[test]
    fn somebody_free_at_work_has_no_next_time() {
        let later = calendar(&[("2026-10-09T11:00:00Z", "2026-10-09T12:00:00Z")]);
        assert_eq!(next_available(&later, at(NOON)), None);
    }

    #[test]
    fn appointments_in_a_row_and_inside_each_other_are_skipped() {
        let meetings = calendar(&[
            ("2026-10-09T09:00:00Z", "2026-10-09T12:00:00Z"),
            ("2026-10-09T09:30:00Z", "2026-10-09T10:30:00Z"),
            ("2026-10-09T12:00:00Z", "2026-10-09T12:30:00Z"),
            ("2026-10-09T13:00:00Z", "2026-10-09T14:00:00Z"),
        ]);
        let free = next_available(&meetings, at(NOON));
        assert_eq!(free, Some(at("2026-10-09T12:30:00Z")));
    }

    #[test]
    fn after_work_the_next_working_day_counts() {
        let evening = at("2026-10-09T18:00:00Z");
        let monday = next_available(&calendar(&[]), evening);
        assert_eq!(monday, Some(at("2026-10-12T06:00:00Z")));
        let meeting = calendar(&[("2026-10-12T06:00:00Z", "2026-10-12T07:00:00Z")]);
        let monday = next_available(&meeting, evening);
        assert_eq!(monday, Some(at("2026-10-12T07:00:00Z")));
    }

    #[test]
    fn an_absence_longer_than_the_known_days_or_a_hidden_calendar_gives_nothing() {
        let away = calendar(&[("2026-10-08T22:00:00Z", "2026-10-30T22:00:00Z")]);
        assert_eq!(next_available(&away, at(NOON)), None);
        let mut hidden = calendar(&[]);
        hidden.busy = None;
        assert_eq!(next_available(&hidden, at("2026-10-09T18:00:00Z")), None);
    }
}
