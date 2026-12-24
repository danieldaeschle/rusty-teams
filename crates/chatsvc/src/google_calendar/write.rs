use chrono::Datelike;
use serde_json::{Value, json};

use crate::calendar::{Attendee, EventReminder, NewEvent, Repeat, Reply, ShowAs};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GoogleEventDraft {
    pub subject: String,
    pub start: chrono::DateTime<chrono::Utc>,
    pub end: chrono::DateTime<chrono::Utc>,
    pub local: Option<LocalTimes>,
    /// The event covers whole days, `start` and `end` are UTC midnights of its dates.
    pub all_day: bool,
    pub repeat_until: Option<chrono::NaiveDate>,
    pub attendees: Vec<Attendee>,
    pub optional_attendees: Vec<Attendee>,
    pub details: String,
    /// Place shown instead of the join link, which is in the description too.
    pub location: Option<String>,
    pub join_url: Option<String>,
    pub repeat: Repeat,
    /// Shows the time as free. Google has no other Show as states for an event.
    pub transparent: bool,
    pub private: bool,
    /// `None` keeps the reminders of the Google calendar.
    pub reminder: Option<EventReminder>,
    /// iCal UID of the copies in other calendars, for an event without a link to match them by.
    pub shared_uid: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LocalTimes {
    pub start: chrono::NaiveDateTime,
    pub end: chrono::NaiveDateTime,
    pub iana_zone: String,
}

/// Private extended property with the `shared_uid`. It stays on the organizer's copy: as the
/// event's `iCalUID`, the guests would get it from two organizers when Outlook invites them too.
pub(super) const SHARED_UID_PROPERTY: &str = "rustyTeamsSharedUid";
const TEAMS_HOST: &str = "teams.microsoft.com";
const LOCAL_TIME_FORMAT: &str = "%Y-%m-%dT%H:%M:%S";

impl From<&NewEvent> for GoogleEventDraft {
    fn from(event: &NewEvent) -> Self {
        GoogleEventDraft {
            subject: event.subject.clone(),
            start: event.start,
            end: event.end,
            local: event
                .options
                .picked_zone
                .clone()
                .or_else(|| iana_time_zone::get_timezone().ok())
                .filter(|_| !event.options.all_day)
                .and_then(|iana_zone| local_times(event, iana_zone)),
            all_day: event.options.all_day,
            repeat_until: event.options.repeat_until,
            optional_attendees: event.optional_attendees.clone(),
            attendees: event
                .attendees
                .iter()
                .chain(&event.rooms)
                .cloned()
                .collect(),
            details: event.details.clone(),
            location: event.location_line(),
            join_url: None,
            repeat: event.repeat,
            transparent: event.show_as == ShowAs::Free,
            private: event.options.private,
            reminder: event.options.reminder,
            shared_uid: None,
        }
    }
}

/// Times in the picked or the OS zone whose name Google gets (`chrono::Local` follows `TZ`); UTC if unknown.
fn local_times(event: &NewEvent, iana_zone: String) -> Option<LocalTimes> {
    // `/etc/localtime` can point into `zoneinfo/posix/` or `zoneinfo/right/`.
    let iana_zone = ["posix/", "right/"]
        .iter()
        .find_map(|prefix| iana_zone.strip_prefix(prefix))
        .map(str::to_owned)
        .unwrap_or(iana_zone);
    let Ok(zone) = iana_zone.parse::<chrono_tz::Tz>() else {
        log::warn!("unknown time zone {iana_zone:?}, the Google event goes out in UTC");
        return None;
    };
    Some(LocalTimes {
        start: event.start.with_timezone(&zone).naive_local(),
        end: event.end.with_timezone(&zone).naive_local(),
        iana_zone,
    })
}

pub fn rrule_for_repeat(repeat: Repeat, start: chrono::NaiveDateTime) -> Option<String> {
    match repeat {
        Repeat::Never => None,
        Repeat::Daily => Some("RRULE:FREQ=DAILY".to_owned()),
        Repeat::Weekdays => Some("RRULE:FREQ=WEEKLY;BYDAY=MO,TU,WE,TH,FR".to_owned()),
        Repeat::Weekly => {
            let day = match start.weekday() {
                chrono::Weekday::Mon => "MO",
                chrono::Weekday::Tue => "TU",
                chrono::Weekday::Wed => "WE",
                chrono::Weekday::Thu => "TH",
                chrono::Weekday::Fri => "FR",
                chrono::Weekday::Sat => "SA",
                chrono::Weekday::Sun => "SU",
            };
            Some(format!("RRULE:FREQ=WEEKLY;BYDAY={day}"))
        }
        Repeat::Monthly => Some(format!("RRULE:FREQ=MONTHLY;BYMONTHDAY={}", start.day())),
        Repeat::Yearly => Some("RRULE:FREQ=YEARLY".to_owned()),
    }
}

/// The `UNTIL` part that ends a series after its last day. With times it has to be in UTC: half a
/// day after the last start still is before the next one, also when the clocks change.
pub(crate) fn rrule_until(
    first_start: chrono::DateTime<chrono::Utc>,
    all_day: bool,
    until: Option<chrono::NaiveDate>,
) -> String {
    let Some(until) = until else {
        return String::new();
    };
    if all_day {
        return format!(";UNTIL={}", until.format("%Y%m%d"));
    }
    let last = until.and_time(first_start.time()) + chrono::Duration::hours(12);
    format!(";UNTIL={}Z", last.format("%Y%m%dT%H%M%S"))
}

pub fn google_event_body(draft: &GoogleEventDraft) -> Value {
    // Reading the event back takes the first Teams link of the location, then of the description.
    // A typed place with a link in it would be taken for the meeting, so it moves below the link.
    let (place, linked_place) = match draft.location.as_deref() {
        Some(place) if draft.join_url.is_some() && place.contains(TEAMS_HOST) => {
            (None, Some(place))
        }
        place => (place, None),
    };
    let join_url = draft.join_url.as_deref();
    let details = Some(draft.details.as_str()).filter(|details| !details.is_empty());
    let parts = if draft.location.is_some() {
        [join_url, linked_place, details]
    } else {
        [details, join_url, None]
    };
    let description = parts.into_iter().flatten().collect::<Vec<_>>().join("\n\n");
    let (start, end) = match &draft.local {
        _ if draft.all_day => (
            json!({"date": draft.start.date_naive().to_string()}),
            json!({"date": draft.end.date_naive().to_string()}),
        ),
        Some(local) => (
            json!({
                "dateTime": local.start.format(LOCAL_TIME_FORMAT).to_string(),
                "timeZone": local.iana_zone,
            }),
            json!({
                "dateTime": local.end.format(LOCAL_TIME_FORMAT).to_string(),
                "timeZone": local.iana_zone,
            }),
        ),
        None => (
            json!({
                "dateTime": draft.start.to_rfc3339_opts(chrono::SecondsFormat::Secs, true),
                "timeZone": "UTC",
            }),
            json!({
                "dateTime": draft.end.to_rfc3339_opts(chrono::SecondsFormat::Secs, true),
                "timeZone": "UTC",
            }),
        ),
    };
    let series_start = draft
        .local
        .as_ref()
        .map_or(draft.start.naive_utc(), |local| local.start);
    let guest = |attendee: &Attendee, optional: bool| {
        let mut guest = json!({"email": attendee.address, "displayName": attendee.name});
        if optional {
            guest["optional"] = json!(true);
        }
        guest
    };
    let guests: Vec<Value> = draft
        .attendees
        .iter()
        .map(|attendee| guest(attendee, false))
        .chain(
            draft
                .optional_attendees
                .iter()
                .map(|attendee| guest(attendee, true)),
        )
        .collect();
    let mut body = json!({
        "summary": draft.subject,
        "start": start,
        "end": end,
        "attendees": guests,
    });
    if let Some(location) = place.or(join_url) {
        body["location"] = json!(location);
    }
    if !description.is_empty() {
        body["description"] = json!(description);
    }
    if draft.transparent {
        body["transparency"] = json!("transparent");
    }
    if draft.private {
        body["visibility"] = json!("private");
    }
    if let Some(reminder) = draft.reminder {
        let overrides = match reminder {
            EventReminder::Off => json!([]),
            EventReminder::MinutesBefore(minutes) => {
                json!([{"method": "popup", "minutes": minutes}])
            }
        };
        body["reminders"] = json!({"useDefault": false, "overrides": overrides});
    }
    if let Some(uid) = &draft.shared_uid {
        body["extendedProperties"] = json!({"private": {SHARED_UID_PROPERTY: uid}});
    }
    if let Some(rrule) = rrule_for_repeat(draft.repeat, series_start) {
        let until = rrule_until(draft.start, draft.all_day, draft.repeat_until);
        body["recurrence"] = json!([rrule + &until]);
    }
    body
}

pub fn google_rsvp_status(reply: Reply) -> &'static str {
    match reply {
        Reply::Accept => "accepted",
        Reply::Tentative => "tentative",
        Reply::Decline => "declined",
    }
}

pub fn google_rsvp_query(send_updates: bool) -> String {
    format!("sendUpdates={}", if send_updates { "all" } else { "none" })
}

#[cfg(test)]
mod tests {
    use chrono::TimeZone;

    use super::*;

    fn draft(repeat: Repeat) -> GoogleEventDraft {
        GoogleEventDraft {
            subject: "Sync".into(),
            start: chrono::Utc.with_ymd_and_hms(2026, 11, 11, 9, 0, 0).unwrap(),
            end: chrono::Utc
                .with_ymd_and_hms(2026, 11, 11, 9, 30, 0)
                .unwrap(),
            local: None,
            all_day: false,
            repeat_until: None,
            optional_attendees: Vec::new(),
            attendees: vec![Attendee {
                name: "Mara".into(),
                address: "mara@example.com".into(),
            }],
            details: "Notes".into(),
            location: None,
            join_url: Some("https://teams.microsoft.com/l/meetup-join/x".into()),
            repeat,
            transparent: false,
            private: false,
            reminder: None,
            shared_uid: None,
        }
    }

    #[test]
    fn the_shared_uid_reads_back_and_is_not_sent_to_guests() {
        let mut body = google_event_body(&GoogleEventDraft {
            shared_uid: Some("outlook-uid".into()),
            ..draft(Repeat::Never)
        });
        assert!(body.get("iCalUID").is_none());
        body["id"] = json!("evt");
        body["iCalUID"] = json!("evt@google.com");
        let events =
            crate::google_calendar::parse_google_events(&json!({"items": [body]}), None, None);
        assert_eq!(events[0].ical_uid.as_deref(), Some("outlook-uid"));
        let plain = google_event_body(&draft(Repeat::Never));
        assert!(plain.get("extendedProperties").is_none());
    }

    #[test]
    fn a_series_ends_after_its_last_day() {
        let ending = |repeat, all_day| {
            let body = google_event_body(&GoogleEventDraft {
                all_day,
                repeat_until: chrono::NaiveDate::from_ymd_opt(2027, 1, 31),
                ..draft(repeat)
            });
            body["recurrence"][0].as_str().unwrap().to_owned()
        };
        assert_eq!(
            ending(Repeat::Daily, true),
            "RRULE:FREQ=DAILY;UNTIL=20270131"
        );
        assert_eq!(
            ending(Repeat::Monthly, false),
            "RRULE:FREQ=MONTHLY;BYMONTHDAY=11;UNTIL=20270131T210000Z"
        );
    }

    #[test]
    fn an_all_day_event_has_dates_and_no_times() {
        let day = |day| {
            chrono::Utc
                .with_ymd_and_hms(2026, 11, day, 0, 0, 0)
                .unwrap()
        };
        let body = google_event_body(&GoogleEventDraft {
            start: day(11),
            end: day(12),
            all_day: true,
            ..draft(Repeat::Weekly)
        });
        assert_eq!(body["start"], json!({"date": "2026-11-11"}));
        assert_eq!(body["end"], json!({"date": "2026-11-12"}));
        assert_eq!(body["recurrence"][0], "RRULE:FREQ=WEEKLY;BYDAY=WE");
    }

    #[test]
    fn private_reminder_and_optional_guests_are_sent_only_when_set() {
        let plain = google_event_body(&draft(Repeat::Never));
        assert!(plain.get("visibility").is_none());
        assert!(plain.get("reminders").is_none());
        assert!(plain["attendees"][0].get("optional").is_none());
        let body = google_event_body(&GoogleEventDraft {
            private: true,
            reminder: Some(EventReminder::MinutesBefore(30)),
            optional_attendees: vec![Attendee {
                name: "Jonas".into(),
                address: "jonas@example.com".into(),
            }],
            ..draft(Repeat::Never)
        });
        assert_eq!(body["visibility"], "private");
        assert_eq!(
            body["reminders"],
            json!({"useDefault": false, "overrides": [{"method": "popup", "minutes": 30}]})
        );
        assert_eq!(body["attendees"][1]["optional"], true);
        let silent = google_event_body(&GoogleEventDraft {
            reminder: Some(EventReminder::Off),
            ..draft(Repeat::Never)
        });
        assert_eq!(silent["reminders"]["overrides"], json!([]));
    }

    #[test]
    fn a_free_event_is_transparent() {
        assert!(
            google_event_body(&draft(Repeat::Never))
                .get("transparency")
                .is_none()
        );
        let free = GoogleEventDraft {
            transparent: true,
            ..draft(Repeat::Never)
        };
        assert_eq!(google_event_body(&free)["transparency"], "transparent");
    }

    #[test]
    fn a_weekly_series_repeats_in_the_local_zone_on_the_local_weekday() {
        let mut weekly = draft(Repeat::Weekly);
        let late_monday = chrono::NaiveDate::from_ymd_opt(2026, 6, 8)
            .unwrap()
            .and_hms_opt(0, 30, 0)
            .unwrap();
        weekly.local = Some(LocalTimes {
            start: late_monday,
            end: late_monday + chrono::Duration::minutes(30),
            iana_zone: "Europe/Berlin".into(),
        });
        let body = google_event_body(&weekly);
        assert_eq!(body["start"]["dateTime"], "2026-06-08T00:30:00");
        assert_eq!(body["start"]["timeZone"], "Europe/Berlin");
        assert_eq!(body["recurrence"][0], "RRULE:FREQ=WEEKLY;BYDAY=MO");
    }

    #[test]
    fn body_puts_join_link_in_location_and_description() {
        let body = google_event_body(&draft(Repeat::Never));
        assert_eq!(
            body["location"],
            "https://teams.microsoft.com/l/meetup-join/x"
        );
        assert!(
            body["description"]
                .as_str()
                .unwrap()
                .contains("teams.microsoft.com")
        );
        assert!(body.get("recurrence").is_none());
    }

    #[test]
    fn a_chosen_place_wins_over_the_join_link_as_location() {
        let body = google_event_body(&GoogleEventDraft {
            location: Some("Room 1".into()),
            ..draft(Repeat::Never)
        });
        assert_eq!(body["location"], "Room 1");
        assert!(
            body["description"]
                .as_str()
                .unwrap()
                .contains("teams.microsoft.com")
        );
    }

    #[test]
    fn the_event_reads_back_its_own_join_link_whatever_was_typed() {
        let other = "https://teams.microsoft.com/l/meetup-join/other";
        for (location, details) in [
            (None, format!("Before: {other}")),
            (Some("Room 1"), format!("Before: {other}")),
            (Some(other), "Notes".to_owned()),
        ] {
            let mut body = google_event_body(&GoogleEventDraft {
                location: location.map(str::to_owned),
                details: details.clone(),
                ..draft(Repeat::Never)
            });
            body["id"] = json!("evt");
            let events = crate::google_calendar::parse_google_events(
                &json!({"items": [body.clone()]}),
                None,
                None,
            );
            assert_eq!(
                events[0].join_url.as_deref(),
                Some("https://teams.microsoft.com/l/meetup-join/x")
            );
            let description = body["description"].as_str().unwrap();
            assert!(description.contains(&details));
            assert!(description.contains(other) || location != Some(other));
        }
    }

    #[test]
    fn weekdays_rrule_and_rsvp_query() {
        assert_eq!(
            rrule_for_repeat(
                Repeat::Weekdays,
                chrono::Utc
                    .with_ymd_and_hms(2026, 11, 11, 9, 0, 0)
                    .unwrap()
                    .naive_utc()
            )
            .as_deref(),
            Some("RRULE:FREQ=WEEKLY;BYDAY=MO,TU,WE,TH,FR")
        );
        assert_eq!(google_rsvp_status(Reply::Decline), "declined");
        assert_eq!(google_rsvp_query(true), "sendUpdates=all");
        assert_eq!(google_rsvp_query(false), "sendUpdates=none");
    }

    #[test]
    fn google_gets_wall_clock_times_in_the_zone_it_is_sent_with() {
        // Typed 11:00 on a computer in Pacific time; the Outlook mailbox is in Berlin.
        let start = chrono::Utc
            .with_ymd_and_hms(2026, 10, 14, 18, 0, 0)
            .unwrap();
        let event = NewEvent {
            subject: "Planning".into(),
            start,
            end: start + chrono::Duration::minutes(30),
            local_start: start.naive_utc() + chrono::Duration::hours(2),
            local_end: start.naive_utc() + chrono::Duration::minutes(150),
            time_zone_name: Some("W. Europe Standard Time".into()),
            day_shift: 0,
            attendees: Vec::new(),
            optional_attendees: Vec::new(),
            repeat: Repeat::Weekly,
            details: String::new(),
            show_as: ShowAs::Busy,
            rooms: Vec::new(),
            location: None,
            options: Default::default(),
        };
        let tokyo = NewEvent {
            options: crate::EventOptions {
                picked_zone: Some("Asia/Tokyo".into()),
                ..Default::default()
            },
            ..event.clone()
        };
        let picked = GoogleEventDraft::from(&tokyo).local.unwrap();
        assert_eq!(picked.iana_zone, "Asia/Tokyo");
        assert_eq!(picked.start.to_string(), "2026-10-15 03:00:00");
        let local = local_times(&event, "America/Los_Angeles".into()).unwrap();
        assert_eq!(local.start.to_string(), "2026-10-14 11:00:00");
        assert_eq!(local.end.to_string(), "2026-10-14 11:30:00");
        assert_eq!(local.iana_zone, "America/Los_Angeles");
        // The times always match the zone name, whatever `TZ` says.
        let new_york = local_times(&event, "America/New_York".into()).unwrap();
        assert_eq!(new_york.start.to_string(), "2026-10-14 14:00:00");
        assert!(local_times(&event, "Not/AZone".into()).is_none());
        let posix = local_times(&event, "posix/Europe/Berlin".into()).unwrap();
        assert_eq!(posix.start.to_string(), "2026-10-14 20:00:00");
        assert_eq!(posix.iana_zone, "Europe/Berlin");
    }
}
