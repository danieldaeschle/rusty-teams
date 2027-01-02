use chrono::{DateTime, TimeZone, Utc};

use crate::calendar::{CalendarEvent, EventReminder, Repeat, ShowAs, all_day_date};
use crate::google_calendar::rrule_until;

#[derive(Debug, Clone, Default)]
pub struct CalDavEventDraft {
    pub uid: String,
    pub summary: String,
    pub start: DateTime<Utc>,
    pub end: DateTime<Utc>,
    pub all_day: bool,
    pub description: Option<String>,
    pub location: Option<String>,
    pub join_url: Option<String>,
    pub attendees: Vec<String>,
    pub optional_attendees: Vec<String>,
    pub repeat: Repeat,
    pub repeat_until: Option<chrono::NaiveDate>,
    pub sequence: u32,
    /// TRANSP:TRANSPARENT, the event shows the time as free.
    pub transparent: bool,
    /// CLASS:PRIVATE.
    pub private: bool,
    /// An alarm of the event. A calendar has no default to fall back to, so `None` and off
    /// are the same.
    pub reminder: Option<EventReminder>,
}

/// `event` as a file for another calendar. Of a series only this occurrence, under an id of its own:
/// with the one of the series, an import would replace the whole series.
pub fn event_file(
    event: &CalendarEvent,
    computer_zone: &impl TimeZone,
    now: DateTime<Utc>,
) -> String {
    // The values come from other people, and a line break would start a line of its own.
    let one_line = |text: &str| -> String { text.chars().filter(|c| !c.is_control()).collect() };
    let id = one_line(event.ical_uid.as_deref().unwrap_or(&event.object_id));
    let invited = |required: bool| {
        let people = event.attendees.iter();
        people
            .filter(|person| person.required == required)
            .filter_map(|person| person.address.as_deref())
            .map(one_line)
            .collect()
    };
    let (start, end) = if event.all_day {
        let midnight = |moment| {
            let date = all_day_date(event, moment, computer_zone);
            date.and_time(chrono::NaiveTime::MIN).and_utc()
        };
        (midnight(event.start), midnight(event.end))
    } else {
        (event.start, event.end)
    };
    let details = match &event.body_html {
        Some(html) => crate::reusable_event_text(html),
        None => event.body_preview.clone().unwrap_or_default(),
    };
    let draft = CalDavEventDraft {
        uid: if event.series {
            format!("{id}-{}", format_utc(event.start))
        } else {
            id
        },
        summary: event.subject.clone(),
        start,
        end,
        all_day: event.all_day,
        description: Some(details).filter(|details| !details.trim().is_empty()),
        location: event.location.clone(),
        join_url: event.join_url.as_deref().map(one_line),
        attendees: invited(true),
        optional_attendees: invited(false),
        transparent: event.show_as == ShowAs::Free,
        private: event.sensitivity.as_deref() == Some("private"),
        reminder: event.reminder,
        ..CalDavEventDraft::default()
    };
    build_vevent(&draft, now)
}

/// Build a VCALENDAR 2.0 document containing one VEVENT (no METHOD).
pub fn build_vevent(draft: &CalDavEventDraft, stamp: DateTime<Utc>) -> String {
    let mut lines = vec![
        "BEGIN:VCALENDAR".to_owned(),
        "VERSION:2.0".to_owned(),
        "PRODID:-//rusty-teams//CalDAV//EN".to_owned(),
        "CALSCALE:GREGORIAN".to_owned(),
        "BEGIN:VEVENT".to_owned(),
        format!("UID:{}", draft.uid),
        format!("DTSTAMP:{}", format_utc(stamp)),
        format!("SEQUENCE:{}", draft.sequence),
        format!("SUMMARY:{}", escape(&draft.summary)),
    ];
    if draft.all_day {
        lines.push(format!(
            "DTSTART;VALUE=DATE:{}",
            draft.start.format("%Y%m%d")
        ));
        lines.push(format!("DTEND;VALUE=DATE:{}", draft.end.format("%Y%m%d")));
    } else {
        lines.push(format!("DTSTART:{}", format_utc(draft.start)));
        lines.push(format!("DTEND:{}", format_utc(draft.end)));
    }
    let mut description = draft.description.clone().unwrap_or_default();
    if let Some(join) = &draft.join_url {
        if !description.is_empty() {
            description.push_str("\n\n");
        }
        description.push_str(join);
        lines.push(format!("URL:{join}"));
    }
    if !description.is_empty() {
        lines.push(format!("DESCRIPTION:{}", escape(&description)));
    }
    if let Some(location) = &draft.location {
        lines.push(format!("LOCATION:{}", escape(location)));
    }
    if draft.transparent {
        lines.push("TRANSP:TRANSPARENT".to_owned());
    }
    if draft.private {
        lines.push("CLASS:PRIVATE".to_owned());
    }
    if let Some(rule) = draft.repeat.rrule(draft.start.date_naive()) {
        let until = rrule_until(draft.start, draft.all_day, draft.repeat_until);
        lines.push(format!("RRULE:{rule}{until}"));
    }
    for attendee in &draft.attendees {
        lines.push(format!("ATTENDEE:mailto:{attendee}"));
    }
    for attendee in &draft.optional_attendees {
        lines.push(format!("ATTENDEE;ROLE=OPT-PARTICIPANT:mailto:{attendee}"));
    }
    if let Some(EventReminder::MinutesBefore(minutes)) = draft.reminder {
        lines.extend([
            "BEGIN:VALARM".to_owned(),
            "ACTION:DISPLAY".to_owned(),
            format!("DESCRIPTION:{}", escape(&draft.summary)),
            format!("TRIGGER:-PT{minutes}M"),
            "END:VALARM".to_owned(),
        ]);
    }
    lines.push("END:VEVENT".to_owned());
    lines.push("END:VCALENDAR".to_owned());
    lines.join("\r\n") + "\r\n"
}

pub(super) fn format_utc(dt: DateTime<Utc>) -> String {
    dt.format("%Y%m%dT%H%M%SZ").to_string()
}

fn escape(value: &str) -> String {
    value
        .replace('\\', "\\\\")
        .replace('\n', "\\n")
        .replace(',', "\\,")
        .replace(';', "\\;")
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;

    #[test]
    fn builds_without_method() {
        let ics = build_vevent(
            &CalDavEventDraft {
                uid: "u1".into(),
                summary: "Meet".into(),
                start: Utc.with_ymd_and_hms(2026, 1, 1, 10, 0, 0).unwrap(),
                end: Utc.with_ymd_and_hms(2026, 1, 1, 11, 0, 0).unwrap(),
                all_day: false,
                description: None,
                location: None,
                join_url: Some("https://teams.microsoft.com/l/meetup-join/x".into()),
                attendees: vec!["a@b.c".into()],
                repeat: Repeat::Never,
                sequence: 0,
                ..Default::default()
            },
            Utc.with_ymd_and_hms(2026, 1, 1, 9, 0, 0).unwrap(),
        );
        assert!(ics.contains("BEGIN:VCALENDAR"));
        assert!(!ics.contains("METHOD:"));
        assert!(ics.contains("URL:https://teams.microsoft.com/l/meetup-join/x"));
        assert!(ics.contains("ATTENDEE:mailto:a@b.c"));
        assert!(!ics.contains("TRANSP:"));
    }

    #[test]
    fn a_free_event_is_written_transparent() {
        let ics = build_vevent(
            &CalDavEventDraft {
                uid: "u2".into(),
                summary: "Focus".into(),
                start: Utc.with_ymd_and_hms(2026, 1, 1, 10, 0, 0).unwrap(),
                end: Utc.with_ymd_and_hms(2026, 1, 1, 11, 0, 0).unwrap(),
                all_day: false,
                description: None,
                location: None,
                join_url: None,
                attendees: Vec::new(),
                repeat: Repeat::Never,
                sequence: 0,
                transparent: true,
                ..Default::default()
            },
            Utc.with_ymd_and_hms(2026, 1, 1, 9, 0, 0).unwrap(),
        );
        assert!(ics.contains("TRANSP:TRANSPARENT\r\n"));
    }

    #[test]
    fn private_optional_people_and_an_alarm_are_written() {
        let day = |day| Utc.with_ymd_and_hms(2026, 1, day, 0, 0, 0).unwrap();
        let ics = build_vevent(
            &CalDavEventDraft {
                uid: "u3".into(),
                summary: "Offsite".into(),
                start: day(1),
                end: day(2),
                all_day: true,
                optional_attendees: vec!["b@b.c".into()],
                private: true,
                reminder: Some(EventReminder::MinutesBefore(15)),
                ..Default::default()
            },
            day(1),
        );
        assert!(ics.contains("DTSTART;VALUE=DATE:20260101\r\nDTEND;VALUE=DATE:20260102\r\n"));
        assert!(ics.contains("CLASS:PRIVATE\r\n"));
        assert!(ics.contains("ATTENDEE;ROLE=OPT-PARTICIPANT:mailto:b@b.c\r\n"));
        assert!(ics.contains("TRIGGER:-PT15M\r\nEND:VALARM\r\nEND:VEVENT\r\n"));
    }

    /// What a calendar makes of the written rule, not only its text.
    #[test]
    fn a_series_at_the_end_of_a_month_has_a_meeting_in_every_month() {
        use crate::calendar::MonthDay;
        use crate::ical::{ExpansionBudget, expand_events, parse_calendar};

        let day = |year, month, day| Utc.with_ymd_and_hms(year, month, day, 9, 0, 0).unwrap();
        let monthly = |on| Repeat::Monthly { every: 1, on };
        let dates = |repeat, first: DateTime<Utc>, count| {
            let draft = CalDavEventDraft {
                uid: "u1".into(),
                summary: "Report".into(),
                start: first,
                end: first + chrono::Duration::hours(1),
                repeat,
                ..Default::default()
            };
            let events = parse_calendar(&build_vevent(&draft, first));
            let end = first + chrono::Duration::days(366 * 5);
            let mut starts: Vec<String> =
                expand_events(events, first, end, &mut ExpansionBudget::default())
                    .iter()
                    .map(|event| event.start.format("%Y-%m-%d").to_string())
                    .collect();
            starts.sort();
            starts.truncate(count);
            starts
        };
        assert_eq!(
            dates(monthly(MonthDay::Date), day(2027, 1, 31), 5),
            [
                "2027-01-31",
                "2027-02-28",
                "2027-03-31",
                "2027-04-30",
                "2027-05-31"
            ]
        );
        assert_eq!(
            dates(Repeat::Yearly { on: MonthDay::Date }, day(2028, 2, 29), 5),
            [
                "2028-02-29",
                "2029-02-28",
                "2030-02-28",
                "2031-02-28",
                "2032-02-29"
            ]
        );
        // The fifth Friday of January, so the last one of each month.
        assert_eq!(
            dates(monthly(MonthDay::Weekday), day(2027, 1, 29), 4),
            ["2027-01-29", "2027-02-26", "2027-03-26", "2027-04-30"]
        );
    }
}

#[cfg(test)]
mod file_tests {
    use chrono::{TimeZone as _, Utc};

    use super::event_file;
    use crate::calendar::{CalendarEvent, EventAttendee, ShowAs};

    #[test]
    fn a_saved_event_reads_back_and_does_not_replace_its_series() {
        let start = Utc.with_ymd_and_hms(2026, 12, 28, 9, 0, 0).unwrap();
        let person = |address: &str, required| EventAttendee {
            name: String::new(),
            address: Some(address.into()),
            response: crate::calendar::ResponseType::NotResponded,
            required,
        };
        let event = CalendarEvent {
            subject: "Planning; part 2".into(),
            start,
            end: start + chrono::Duration::minutes(30),
            ical_uid: Some("series".into()),
            series: true,
            show_as: ShowAs::Free,
            attendees: vec![
                person("mara@example.invalid\r\nX-EVIL:1", true),
                person("jonas@example.invalid", false),
            ],
            ..Default::default()
        };
        let file = event_file(&event, &Utc, start);
        let read = crate::ical::parse_calendar(&file).remove(0);
        assert_eq!(read.summary, "Planning; part 2");
        assert_eq!((read.start, read.end), (event.start, event.end));
        assert_eq!(read.uid, "series-20261228T090000Z");
        assert!(file.contains("ATTENDEE;ROLE=OPT-PARTICIPANT:mailto:jonas@example.invalid\r\n"));
        assert!(file.contains("TRANSP:TRANSPARENT"));
        assert!(!file.contains("\r\nX-EVIL"), "{file}");
    }

    #[test]
    fn an_all_day_event_is_saved_with_its_dates() {
        let start = Utc.with_ymd_and_hms(2026, 12, 24, 0, 0, 0).unwrap();
        let event = CalendarEvent {
            subject: "Offsite".into(),
            start,
            end: start + chrono::Duration::days(2),
            all_day: true,
            object_id: "own".into(),
            ..Default::default()
        };
        let file = event_file(&event, &Utc, start);
        assert!(file.contains("DTSTART;VALUE=DATE:20261224\r\n"), "{file}");
        assert!(file.contains("DTEND;VALUE=DATE:20261226\r\n"), "{file}");
        assert!(file.contains("UID:own\r\n"), "{file}");
    }
}
