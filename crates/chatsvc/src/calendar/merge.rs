use chrono::{Local, TimeZone};

use crate::calendar::{CalendarEvent, CalendarSource, all_day_date};

/// Identity of the home calendar used when Outlook is not among merge contributors.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HomeCalendar<'a> {
    pub source: CalendarSource,
    pub account_id: &'a str,
    pub calendar_id: &'a str,
}

/// Collapse duplicate meetings that share an iCal UID or the same Teams join URL.
///
/// Preference when both sides contribute: Outlook wins; else the home calendar's copy; else keep
/// the first.
pub fn merge_calendar_events(
    events: Vec<CalendarEvent>,
    home: Option<HomeCalendar<'_>>,
) -> Vec<CalendarEvent> {
    merge_events_in_zone(events, home, &Local)
}

fn merge_events_in_zone(
    events: Vec<CalendarEvent>,
    home: Option<HomeCalendar<'_>>,
    computer_zone: &impl TimeZone,
) -> Vec<CalendarEvent> {
    let mut merged: Vec<CalendarEvent> = Vec::new();
    // The iCal UIDs of every copy each meeting merged: the kept copy carries its own as its
    // identity, and a later copy may still match by another's.
    let mut uids: Vec<Vec<String>> = Vec::new();
    for event in events {
        let found = merged.iter().zip(&uids).position(|(candidate, seen)| {
            same_meeting_by(
                candidate,
                seen.iter().map(String::as_str),
                &event,
                computer_zone,
            )
        });
        if let Some(index) = found {
            if let Some(uid) = own_uid(&event).filter(|uid| !uids[index].contains(uid)) {
                uids[index].push(uid);
            }
            let existing = &mut merged[index];
            if !existing.sources.contains(&event.source) {
                existing.sources.push(event.source);
            }
            if existing.join_url.is_none() {
                existing.join_url = event.join_url.clone();
                existing.online = existing.online || event.online;
            }
            if existing.thread_id.is_none() {
                existing.thread_id = event.thread_id.clone();
            }
            if existing.location.is_none() {
                existing.location = event.location.clone();
            }
            if existing.body_preview.is_none() {
                existing.body_preview = event.body_preview.clone();
            }
            if existing.body_html.is_none() {
                existing.body_html = event.body_html.clone();
            }
            if existing.response_counts.is_none() {
                existing.response_counts = event.response_counts;
            }
            if existing.appointment.is_none() {
                existing.appointment = event.appointment;
            }
            if existing.attendees.is_empty() {
                existing.attendees = event.attendees.clone();
            }
            if existing.reminders.is_empty() {
                existing.reminders = event.reminders.clone();
            }
            if existing.source_link.is_none() {
                existing.source_link = event.source_link.clone();
            }
            if existing.web_link.is_none() {
                existing.web_link = event.web_link.clone();
            }
            if existing.calendar_name.is_none() {
                existing.calendar_name = event.calendar_name.clone();
            }
            if event.series {
                existing.series = true;
            }
            // A series master id names an event of its own source and calendar, and only a copy
            // of the same event lends it: two meetings can share a join link and a start.
            if existing.series_master_id.is_none() && same_event(existing, &event) {
                existing.series_master_id = event.series_master_id.clone();
            }
            if existing.event_type.is_none() {
                existing.event_type = event.event_type.clone();
            }
            if event.is_series_master {
                existing.is_series_master = true;
            }
            if existing.last_modified.is_none() {
                existing.last_modified = event.last_modified;
            }
            if existing.time_zone.is_none() {
                existing.time_zone = event.time_zone.clone();
            }
            if existing.sensitivity.is_none() {
                existing.sensitivity = event.sensitivity.clone();
            }
            existing.sensitivity_label = existing.sensitivity_label.or(event.sensitivity_label);
            if prefers_incoming(existing, &event, home) {
                take_identity(existing, &event);
            }
            continue;
        }
        uids.push(own_uid(&event).into_iter().collect());
        merged.push(event);
    }
    merged.sort_by_key(|event| (event.start, event.end));
    merged
}

fn prefers_incoming(
    existing: &CalendarEvent,
    incoming: &CalendarEvent,
    home: Option<HomeCalendar<'_>>,
) -> bool {
    if incoming.source.is_outlook() && !existing.source.is_outlook() {
        return true;
    }
    if existing.source.is_outlook() {
        return false;
    }
    if let Some(home) = home {
        let incoming_home = matches_home(incoming, home);
        let existing_home = matches_home(existing, home);
        if incoming_home && !existing_home {
            return true;
        }
    }
    false
}

fn matches_home(event: &CalendarEvent, home: HomeCalendar<'_>) -> bool {
    if event.source != home.source {
        return false;
    }
    if home.source.is_outlook() {
        return true;
    }
    event.account_id.as_deref() == Some(home.account_id)
        && event.calendar_id.as_deref() == Some(home.calendar_id)
}

/// Copies of one event in one calendar: the same id there, or the same iCal UID.
fn same_event(a: &CalendarEvent, b: &CalendarEvent) -> bool {
    let same_calendar =
        a.source == b.source && a.account_id == b.account_id && a.calendar_id == b.calendar_id;
    let same_uid = a
        .ical_uid
        .as_deref()
        .is_some_and(|uid| !uid.is_empty() && b.ical_uid.as_deref() == Some(uid));
    same_calendar && (a.object_id == b.object_id || same_uid)
}

fn take_identity(existing: &mut CalendarEvent, incoming: &CalendarEvent) {
    existing.object_id = incoming.object_id.clone();
    existing.source = incoming.source;
    existing.account_id = incoming.account_id.clone();
    existing.calendar_id = incoming.calendar_id.clone();
    // A series master id names an event of the source that issued it; the iCal UID says which
    // copies of that calendar are this event and may lend it one.
    existing.series_master_id = incoming.series_master_id.clone();
    existing.ical_uid = incoming.ical_uid.clone();
    existing.response = incoming.response;
    existing.show_as = incoming.show_as;
}

pub fn same_meeting(left: &CalendarEvent, right: &CalendarEvent) -> bool {
    same_meeting_by(left, left.ical_uid.as_deref().into_iter(), right, &Local)
}

fn own_uid(event: &CalendarEvent) -> Option<String> {
    event.ical_uid.clone().filter(|uid| !uid.is_empty())
}

/// `same_meeting`, with `uids` as the iCal UIDs `left` goes by.
fn same_meeting_by<'a>(
    left: &CalendarEvent,
    mut uids: impl Iterator<Item = &'a str>,
    right: &CalendarEvent,
    computer_zone: &impl TimeZone,
) -> bool {
    // Two all-day events can start at the same moment on different dates, one in Auckland and one
    // in Samoa.
    let same_time = if left.all_day && right.all_day {
        same_all_day_date(left, right, computer_zone)
    } else {
        left.start == right.start
    };
    if !same_time {
        return false;
    }
    let other_source = left.source != right.source;
    if let Some(b) = right.ical_uid.as_deref().filter(|b| !b.is_empty())
        && uids.any(|a| a == b || (other_source && series_uid(a) == series_uid(b)))
    {
        return true;
    }
    match (
        left.join_url.as_deref().map(normalize_join_url),
        right.join_url.as_deref().map(normalize_join_url),
    ) {
        (Some(a), Some(b)) if !a.is_empty() && a == b => true,
        _ => false,
    }
}

fn same_all_day_date(
    left: &CalendarEvent,
    right: &CalendarEvent,
    computer_zone: &impl TimeZone,
) -> bool {
    let first_day = |event: &CalendarEvent| all_day_date(event, event.start, computer_zone);
    first_day(left) == first_day(right)
}

/// Exchange writes the date of an occurrence into its UID, other calendars give every occurrence
/// the UID of the series. This is the UID without the date ([MS-OXOCAL], global and clean global object id).
fn series_uid(uid: &str) -> String {
    const EXCHANGE_PREFIX: &str = "040000008200E00074C5B7101A82E008";
    const DATE_DIGITS: usize = 8;
    let mut uid = uid.to_owned();
    let date = EXCHANGE_PREFIX.len()..EXCHANGE_PREFIX.len() + DATE_DIGITS;
    if uid.is_ascii() && uid.len() >= date.end {
        uid.make_ascii_uppercase();
        if uid.starts_with(EXCHANGE_PREFIX) {
            uid.replace_range(date, "00000000");
        }
    }
    uid
}

pub fn normalize_join_url(url: &str) -> String {
    let trimmed = url.trim().trim_end_matches('/');
    let without_query = trimmed.split('?').next().unwrap_or(trimmed);
    without_query.to_ascii_lowercase()
}

#[cfg(test)]
mod tests {
    use chrono::{Duration, NaiveDate, NaiveTime};
    use chrono_tz::Tz;

    use super::*;

    fn event(
        id: &str,
        source: CalendarSource,
        ical: Option<&str>,
        join: Option<&str>,
    ) -> CalendarEvent {
        CalendarEvent {
            object_id: id.into(),
            subject: "Sync".into(),
            start: chrono::Utc
                .with_ymd_and_hms(2026, 11, 11, 10, 0, 0)
                .unwrap(),
            end: chrono::Utc
                .with_ymd_and_hms(2026, 11, 11, 10, 30, 0)
                .unwrap(),
            ical_uid: ical.map(str::to_owned),
            join_url: join.map(str::to_owned),
            online: join.is_some(),
            source,
            sources: vec![source],
            account_id: match source {
                CalendarSource::Google => Some("g1".into()),
                CalendarSource::CalDav => Some("c1".into()),
                _ => None,
            },
            calendar_id: match source {
                CalendarSource::Google => Some("primary".into()),
                CalendarSource::CalDav => Some("/cal/".into()),
                _ => None,
            },
            ..Default::default()
        }
    }

    #[test]
    fn merges_on_ical_uid_and_prefers_outlook() {
        let merged = merge_calendar_events(
            vec![
                event("o1", CalendarSource::Outlook, Some("uid"), None),
                event(
                    "g1",
                    CalendarSource::Google,
                    Some("uid"),
                    Some("https://teams.microsoft.com/l/meetup-join/x"),
                ),
            ],
            None,
        );
        assert_eq!(merged.len(), 1);
        assert_eq!(merged[0].sources.len(), 2);
        assert_eq!(merged[0].object_id, "o1");
        assert!(merged[0].join_url.is_some());
    }

    #[test]
    fn the_preferred_copy_brings_its_own_series_master() {
        let mut google = event("g1", CalendarSource::Google, Some("uid"), None);
        google.series_master_id = Some("google-master".into());
        let outlook = event("o1", CalendarSource::Outlook, Some("uid"), None);
        let mut with_master = outlook.clone();
        with_master.series_master_id = Some("outlook-master".into());
        let merged = merge_calendar_events(vec![google.clone(), with_master], None);
        assert_eq!(merged[0].object_id, "o1");
        assert_eq!(
            merged[0].series_master_id.as_deref(),
            Some("outlook-master")
        );
        let merged = merge_calendar_events(vec![google.clone(), outlook.clone()], None);
        assert_eq!(merged[0].series_master_id, None);
        // Kept first, the Outlook copy does not take the Google master either.
        let merged = merge_calendar_events(vec![outlook, google], None);
        assert_eq!(merged[0].object_id, "o1");
        assert_eq!(merged[0].series_master_id, None);
    }

    #[test]
    fn a_meeting_that_shares_only_a_join_link_lends_no_series_master() {
        let join = Some("https://teams.microsoft.com/l/meetup-join/x");
        let kept = event("o1", CalendarSource::Outlook, Some("uid-1"), join);
        let mut other = event("o2", CalendarSource::Outlook, Some("uid-2"), join);
        other.series_master_id = Some("other-master".into());
        let merged = merge_calendar_events(vec![kept.clone(), other], None);
        assert_eq!(merged.len(), 1);
        assert_eq!(merged[0].series_master_id, None);
        // A copy of the same event does.
        let mut copy = event("o1-copy", CalendarSource::Outlook, Some("uid-1"), join);
        copy.series_master_id = Some("master".into());
        let merged = merge_calendar_events(vec![kept, copy], None);
        assert_eq!(merged[0].series_master_id.as_deref(), Some("master"));
    }

    #[test]
    fn the_preferred_copy_brings_its_own_ical_uid() {
        let join = Some("https://teams.microsoft.com/l/meetup-join/x");
        let google = event("g1", CalendarSource::Google, Some("google-uid"), join);
        let outlook = event("o1", CalendarSource::Outlook, Some("outlook-uid"), join);
        // An Outlook entry with the Google copy's UID is another event: it lends no master.
        let mut other = event("o2", CalendarSource::Outlook, Some("google-uid"), join);
        other.series_master_id = Some("other-master".into());
        let merged = merge_calendar_events(vec![google, outlook, other], None);
        assert_eq!(merged.len(), 1);
        assert_eq!(merged[0].object_id, "o1");
        assert_eq!(merged[0].ical_uid.as_deref(), Some("outlook-uid"));
        assert_eq!(merged[0].series_master_id, None);
    }

    #[test]
    fn a_later_copy_still_matches_by_a_replaced_uid() {
        let join = Some("https://teams.microsoft.com/l/meetup-join/x");
        let google = event("g1", CalendarSource::Google, Some("google-uid"), join);
        let outlook = event("o1", CalendarSource::Outlook, Some("outlook-uid"), join);
        let google_again = event("g2", CalendarSource::Google, Some("google-uid"), None);
        let merged = merge_calendar_events(vec![google, outlook, google_again], None);
        assert_eq!(merged.len(), 1);
        assert_eq!(merged[0].ical_uid.as_deref(), Some("outlook-uid"));
    }

    #[test]
    fn prefers_home_when_outlook_absent() {
        let home = HomeCalendar {
            source: CalendarSource::CalDav,
            account_id: "c1",
            calendar_id: "/cal/",
        };
        let google_first = event("g1", CalendarSource::Google, Some("uid"), None);
        let caldav = event("c1", CalendarSource::CalDav, Some("uid"), None);
        let merged = merge_calendar_events(vec![google_first, caldav], Some(home));
        assert_eq!(merged.len(), 1);
        assert_eq!(merged[0].source, CalendarSource::CalDav);
        assert_eq!(merged[0].object_id, "c1");
    }

    #[test]
    fn occurrences_of_one_series_stay_separate() {
        let join = Some("https://teams.microsoft.com/l/meetup-join/x");
        let mut next_day = event("o2", CalendarSource::Outlook, Some("uid"), join);
        next_day.start += chrono::Duration::days(1);
        next_day.end += chrono::Duration::days(1);
        let merged = merge_calendar_events(
            vec![
                event("o1", CalendarSource::Outlook, Some("uid"), join),
                next_day,
            ],
            None,
        );
        assert_eq!(merged.len(), 2);
    }

    #[test]
    fn merges_on_normalized_join_url() {
        let merged = merge_calendar_events(
            vec![
                event(
                    "o1",
                    CalendarSource::Outlook,
                    None,
                    Some("https://teams.microsoft.com/l/meetup-join/X?x=1"),
                ),
                event(
                    "g1",
                    CalendarSource::Google,
                    None,
                    Some("https://teams.microsoft.com/l/meetup-join/x/"),
                ),
            ],
            None,
        );
        assert_eq!(merged.len(), 1);
    }

    #[test]
    fn an_exchange_occurrence_merges_with_the_series_uid_of_another_calendar() {
        let uid = |date: &str| format!("040000008200E00074C5B7101A82E008{date}A1B2C3");
        let (series, occurrence) = (uid("00000000"), uid("07EA0B0B"));
        let outlook = event("o1", CalendarSource::Outlook, Some(&occurrence), None);
        let google = event("g1", CalendarSource::Google, Some(&series), None);
        let merged = merge_calendar_events(vec![outlook.clone(), google], None);
        assert_eq!(merged.len(), 1);
        // Two occurrences in Outlook are two events, also when one was moved to the other's time.
        let moved = event("o2", CalendarSource::Outlook, Some(&uid("07EA0B0C")), None);
        assert_eq!(merge_calendar_events(vec![outlook, moved], None).len(), 2);
    }

    #[test]
    fn does_not_merge_on_title_and_time_alone() {
        let a = event("a", CalendarSource::Outlook, Some("a"), None);
        let mut b = event("b", CalendarSource::Google, Some("b"), None);
        b.subject = a.subject.clone();
        assert_eq!(merge_calendar_events(vec![a, b], None).len(), 2);
    }

    fn march(day: u32) -> NaiveDate {
        NaiveDate::from_ymd_opt(2026, 3, day).unwrap()
    }

    /// As the Teams calendar sends it: from midnight to midnight of the zone it was written in.
    fn outlook_all_day(first: NaiveDate, days: i64, zone: Tz) -> CalendarEvent {
        let midnight = |date: NaiveDate| {
            zone.from_local_datetime(&date.and_time(NaiveTime::MIN))
                .unwrap()
                .to_utc()
                .to_rfc3339()
        };
        let body = serde_json::json!({"value": [{
            "objectId": format!("outlook-{first}"),
            "startTime": midnight(first),
            "endTime": midnight(first + Duration::days(days)),
            "isAllDayEvent": true,
            "iCalUid": "series",
        }]});
        crate::parse_calendar_events(&body).remove(0)
    }

    fn google_all_day(first: NaiveDate, days: i64) -> CalendarEvent {
        let body = serde_json::json!({"items": [{
            "id": format!("google-{first}"),
            "iCalUID": "series",
            "start": {"date": first.to_string()},
            "end": {"date": (first + Duration::days(days)).to_string()},
            "location": format!("Room {first}"),
        }]});
        crate::google_calendar::parse_google_events(&body, None, None).remove(0)
    }

    fn ics_all_day(first: NaiveDate, days: i64) -> CalendarEvent {
        let date = |date: NaiveDate| date.format("%Y%m%d");
        let file = format!(
            "BEGIN:VCALENDAR\r\nBEGIN:VEVENT\r\nUID:series\r\nDTSTART;VALUE=DATE:{}\r\n\
             DTEND;VALUE=DATE:{}\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n",
            date(first),
            date(first + Duration::days(days)),
        );
        let parsed = crate::ical::parse_calendar(&file).remove(0);
        CalendarEvent {
            object_id: format!("ics-{first}"),
            start: parsed.start,
            end: parsed.end,
            all_day: parsed.all_day,
            ical_uid: Some(parsed.uid),
            source: CalendarSource::Ics,
            sources: vec![CalendarSource::Ics],
            ..Default::default()
        }
    }

    /// Each merged event as its id, the date in its location and the number of its calendars.
    fn summary(merged: &[CalendarEvent]) -> Vec<(String, String, usize)> {
        merged
            .iter()
            .map(|event| {
                let location = event.location.clone().unwrap_or_default();
                (event.object_id.clone(), location, event.sources.len())
            })
            .collect()
    }

    fn outlook_with_details_of_its_day(
        days: &[u32],
        calendars: usize,
    ) -> Vec<(String, String, usize)> {
        days.iter()
            .map(|&day| {
                let date = march(day);
                (format!("outlook-{date}"), format!("Room {date}"), calendars)
            })
            .collect()
    }

    #[test]
    fn a_day_only_google_has_stays_beside_a_california_outlook_series() {
        let zone = Tz::America__Los_Angeles;
        let events = vec![
            outlook_all_day(march(16), 1, zone),
            outlook_all_day(march(17), 1, zone),
            google_all_day(march(16), 1),
            google_all_day(march(17), 1),
            google_all_day(march(18), 1),
        ];
        let merged = merge_events_in_zone(events, None, &zone);
        let mut expected = outlook_with_details_of_its_day(&[16, 17], 2);
        expected.push(("google-2026-03-18".into(), "Room 2026-03-18".into(), 1));
        let mut found = summary(&merged);
        found.sort_by_key(|(_, location, _)| location.clone());
        assert_eq!(found, expected);
    }

    #[test]
    fn a_daily_all_day_series_merges_day_by_day_in_every_zone() {
        // The clocks change on March 8 in America and on March 29 in Europe.
        let days = [7, 8, 9, 10, 28, 29, 30, 31];
        for zone in [
            Tz::Pacific__Pago_Pago,
            Tz::Pacific__Honolulu,
            Tz::America__Los_Angeles,
            Tz::America__St_Johns,
            Tz::UTC,
            Tz::Europe__Berlin,
            Tz::Asia__Kolkata,
            Tz::Asia__Tokyo,
            Tz::Pacific__Auckland,
            Tz::Pacific__Chatham,
            Tz::Pacific__Kiritimati,
        ] {
            // Either the event names its zone or the computer is in it.
            for (named, computer) in [(true, Tz::Europe__Berlin), (false, zone)] {
                let outlook = days.map(|day| {
                    let mut event = outlook_all_day(march(day), 1, zone);
                    event.time_zone = named.then(|| zone.name().to_owned());
                    event
                });
                let google = days.map(|day| google_all_day(march(day), 1));
                let ics = days.map(|day| ics_all_day(march(day), 1));
                let expected = outlook_with_details_of_its_day(&days, 3);
                for order in [
                    [&outlook, &google, &ics],
                    [&google, &ics, &outlook],
                    [&ics, &outlook, &google],
                ] {
                    for backwards in [false, true] {
                        let mut events: Vec<_> = order.into_iter().flatten().cloned().collect();
                        if backwards {
                            events.reverse();
                        }
                        let merged = merge_events_in_zone(events, None, &computer);
                        assert_eq!(summary(&merged), expected, "{zone}, named: {named}");
                    }
                }
            }
        }
    }

    /// The same event as Graph sends it for another Outlook calendar.
    fn other_outlook_all_day(first: NaiveDate, zone: Tz, computer: Tz) -> CalendarEvent {
        let own = outlook_all_day(first, 1, zone);
        let utc = |time: chrono::DateTime<chrono::Utc>| {
            serde_json::json!({
                "dateTime": time.format("%Y-%m-%dT%H:%M:%S").to_string(),
                "timeZone": "UTC",
            })
        };
        let body = serde_json::json!({"value": [{
            "id": format!("other-{first}"),
            "iCalUId": "series",
            "isAllDay": true,
            "originalStartTimeZone": zone.name(),
            "start": utc(own.start),
            "end": utc(own.end),
            "location": {"displayName": format!("Room {first}")},
        }]});
        crate::parse_graph_events(&body, &computer).remove(0)
    }

    #[test]
    fn a_far_away_all_day_series_in_two_outlook_calendars_is_one_bar_a_day() {
        let days = [16, 17];
        for zone in [
            Tz::America__Los_Angeles,
            Tz::Asia__Tokyo,
            Tz::Pacific__Auckland,
        ] {
            for computer in [
                Tz::Asia__Kolkata,
                Tz::America__Los_Angeles,
                Tz::Pacific__Auckland,
            ] {
                let own = days.map(|day| CalendarEvent {
                    time_zone: Some(zone.name().to_owned()),
                    ..outlook_all_day(march(day), 1, zone)
                });
                let other = days.map(|day| other_outlook_all_day(march(day), zone, computer));
                for order in [[&own, &other], [&other, &own]] {
                    let events = order.into_iter().flatten().cloned().collect();
                    let merged = merge_events_in_zone(events, None, &computer);
                    let bars: Vec<_> = merged
                        .iter()
                        .map(|event| {
                            let date = all_day_date(event, event.start, &computer);
                            (date, event.location.clone(), event.sources.len())
                        })
                        .collect();
                    let expected =
                        days.map(|day| (march(day), Some(format!("Room {}", march(day))), 2));
                    assert_eq!(bars, expected, "{zone} seen in {computer}");
                }
            }
        }
    }

    #[test]
    fn a_daily_all_day_meeting_keeps_the_short_day_of_the_clock_change() {
        let zone = Tz::Europe__Berlin;
        let events: Vec<_> = [28, 29, 30, 31]
            .map(|day| {
                let mut event = outlook_all_day(march(day), 1, zone);
                event.ical_uid = Some(format!("uid-{day}"));
                event.join_url = Some("https://teams.microsoft.com/l/meetup-join/x".into());
                event
            })
            .into();
        assert_eq!(merge_events_in_zone(events, None, &zone).len(), 4);
    }

    #[test]
    fn all_day_events_of_different_dates_stay_apart_when_they_start_together() {
        let written = |day, zone: Tz, name: &str| CalendarEvent {
            time_zone: Some(name.to_owned()),
            ..outlook_all_day(NaiveDate::from_ymd_opt(2026, 12, day).unwrap(), 1, zone)
        };
        let samoa = written(24, Tz::Pacific__Pago_Pago, "Pacific/Pago_Pago");
        let auckland = written(25, Tz::Pacific__Auckland, "New Zealand Standard Time");
        assert_eq!(samoa.start, auckland.start);
        assert!(!same_meeting(&samoa, &auckland));
        assert!(same_meeting(&samoa, &samoa.clone()));
        let timed = |event: &CalendarEvent| CalendarEvent {
            all_day: false,
            ..event.clone()
        };
        assert!(same_meeting(&timed(&samoa), &timed(&auckland)));
    }

    #[test]
    fn all_day_events_over_several_days_merge_by_their_first_day() {
        let zone = Tz::America__Los_Angeles;
        let events = vec![
            outlook_all_day(march(7), 3, zone),
            outlook_all_day(march(10), 3, zone),
            google_all_day(march(7), 3),
            google_all_day(march(10), 3),
            ics_all_day(march(7), 3),
            ics_all_day(march(10), 3),
        ];
        let merged = merge_events_in_zone(events, None, &zone);
        assert_eq!(
            summary(&merged),
            outlook_with_details_of_its_day(&[7, 10], 3)
        );
    }

    #[test]
    fn exchange_all_day_occurrences_merge_with_their_own_day_of_the_series() {
        let zone = Tz::America__Los_Angeles;
        let uid = |date: &str| format!("040000008200E00074C5B7101A82E008{date}A1B2C3");
        let days = [16, 17, 18];
        let outlook = days.map(|day| {
            let mut event = outlook_all_day(march(day), 1, zone);
            event.ical_uid = Some(uid(&format!("07EA03{day:02X}")));
            event
        });
        let google = days.map(|day| {
            let mut event = google_all_day(march(day), 1);
            event.ical_uid = Some(uid("00000000"));
            event
        });
        let events = outlook.into_iter().chain(google).collect();
        let merged = merge_events_in_zone(events, None, &zone);
        assert_eq!(summary(&merged), outlook_with_details_of_its_day(&days, 2));
    }
}
