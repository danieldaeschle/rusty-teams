use chrono::{DateTime, Duration, NaiveDate, NaiveDateTime, Offset, TimeZone, Utc};
use chrono_tz::Tz;

use super::join::teams_join_url;
use super::timezone::resolve_tzid;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct OccurrenceSlot {
    pub(super) instant: DateTime<Utc>,
    pub(super) wall_time: Option<(Tz, NaiveDateTime)>,
}

impl OccurrenceSlot {
    pub(super) fn absolute(instant: DateTime<Utc>) -> Self {
        Self {
            instant,
            wall_time: None,
        }
    }

    pub fn instant(self) -> DateTime<Utc> {
        self.instant
    }

    pub(super) fn is_targeted_by(self, exception: Self) -> bool {
        if let (Some((zone, at)), Some((exception_zone, local))) =
            (self.wall_time, exception.wall_time)
            && zone == exception_zone
        {
            return (at - local).num_seconds().abs() < 60;
        }
        (self.instant - exception.instant).num_seconds().abs() < 60
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedEvent {
    pub uid: String,
    pub href_hint: Option<String>,
    pub summary: String,
    pub start: DateTime<Utc>,
    /// The zone of a DTSTART given with a TZID, so a series repeats on that zone's wall clock.
    pub start_zone: Option<Tz>,
    /// Original DTSTART wall time, including a time skipped by a clock change.
    pub start_wall_time: Option<NaiveDateTime>,
    pub end: DateTime<Utc>,
    pub all_day: bool,
    pub cancelled: bool,
    pub transparent: bool,
    pub private: bool,
    pub description: Option<String>,
    pub location: Option<String>,
    pub join_url: Option<String>,
    pub organizer: Option<(String, Option<String>)>,
    pub attendees: Vec<ParsedAttendee>,
    pub reminders_minutes: Vec<u32>,
    pub rrule: Option<String>,
    pub rdates: Vec<OccurrenceSlot>,
    pub exdates: Vec<OccurrenceSlot>,
    pub recurrence_id: Option<OccurrenceSlot>,
    pub sequence: u32,
    pub status: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedAttendee {
    pub cn: Option<String>,
    pub mailto: String,
    /// The EMAIL parameter, for a value that is no mail address (RFC 7986 6.2).
    pub email: Option<String>,
    pub partstat: Option<String>,
    pub role: Option<String>,
}

/// Parse one or more VEVENT components from an iCalendar document.
pub fn parse_calendar(ics: &str) -> Vec<ParsedEvent> {
    let unfolded = unfold(ics);
    let mut events = Vec::new();
    let mut lines = unfolded.lines().peekable();
    while let Some(line) = lines.next() {
        if line.eq_ignore_ascii_case("BEGIN:VEVENT") {
            let mut body = Vec::new();
            for next in lines.by_ref() {
                if next.eq_ignore_ascii_case("END:VEVENT") {
                    break;
                }
                body.push(next.to_owned());
            }
            if let Some(event) = parse_vevent(&body) {
                events.push(event);
            }
        }
    }
    events
}

pub(super) fn unfold(ics: &str) -> String {
    let mut out = String::with_capacity(ics.len());
    let mut chars = ics.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch == '\r' {
            continue;
        }
        if ch == '\n' {
            if matches!(chars.peek(), Some(' ') | Some('\t')) {
                chars.next();
                continue;
            }
            out.push('\n');
            continue;
        }
        out.push(ch);
    }
    out
}

pub(super) fn parse_vevent(lines: &[String]) -> Option<ParsedEvent> {
    let mut uid = String::new();
    let mut summary = String::new();
    let mut description = None;
    let mut location = None;
    let mut url = None;
    let mut skype = None;
    let mut start = None;
    let mut start_zone = None;
    let mut start_wall_time = None;
    let mut end = None;
    let mut end_wall_time = None;
    let mut duration = None;
    let mut all_day = false;
    let mut cancelled = false;
    let mut transparent = false;
    let mut private = false;
    let mut organizer = None;
    let mut attendees = Vec::new();
    let mut reminders = Vec::new();
    let mut rrule = None;
    let mut rdates = Vec::new();
    let mut exdates = Vec::new();
    let mut recurrence_id = None;
    let mut sequence = 0u32;
    let mut status = None;
    let mut in_alarm = false;
    let mut alarm_trigger = None;

    for line in lines {
        let (name, params, value) = split_property(line);
        let name_upper = name.to_ascii_uppercase();
        if in_alarm {
            if name_upper == "END" && value.eq_ignore_ascii_case("VALARM") {
                if let Some(minutes) = alarm_trigger {
                    reminders.push(minutes);
                }
                alarm_trigger = None;
                in_alarm = false;
            } else if name_upper == "TRIGGER" {
                alarm_trigger = parse_trigger_minutes(&value);
            }
            continue;
        }
        match name_upper.as_str() {
            "BEGIN" if value.eq_ignore_ascii_case("VALARM") => in_alarm = true,
            "UID" => uid = unescape(&value),
            "SUMMARY" => summary = unescape(&value),
            "DESCRIPTION" => description = Some(unescape(&value)),
            "LOCATION" => location = Some(unescape(&value)),
            "URL" => url = Some(unescape(&value)),
            "X-MICROSOFT-SKYPETEAMSMEETINGURL" => skype = Some(unescape(&value)),
            "DTSTART" => {
                let (dt, day) = parse_date_value(&params, &value)?;
                start = Some(dt);
                all_day = day;
                start_zone = (!day && !value.ends_with('Z'))
                    .then(|| param(&params, "TZID").and_then(resolve_tzid))
                    .flatten();
                start_wall_time = start_zone.and_then(|_| parse_local_datetime(&value));
            }
            "DTEND" => {
                let (dt, day) = parse_date_value(&params, &value)?;
                // All-day DTEND is exclusive.
                end = Some(dt);
                end_wall_time = param(&params, "TZID")
                    .and_then(resolve_tzid)
                    .zip(parse_local_datetime(&value));
                if day {
                    all_day = true;
                }
            }
            "DURATION" => duration = parse_duration(&value),
            "STATUS" => {
                status = Some(value.clone());
                if value.eq_ignore_ascii_case("CANCELLED") {
                    cancelled = true;
                }
            }
            "TRANSP" => transparent = value.eq_ignore_ascii_case("TRANSPARENT"),
            "CLASS" => private = value.eq_ignore_ascii_case("PRIVATE"),
            "RRULE" => rrule = Some(value),
            "RDATE" => rdates.extend(parse_multi_dates(&params, &value)),
            "EXDATE" => exdates.extend(parse_multi_dates(&params, &value)),
            "RECURRENCE-ID" => {
                if let Some(slot) = parse_slot(&params, &value) {
                    recurrence_id = Some(slot);
                }
            }
            "SEQUENCE" => sequence = value.parse().unwrap_or(0),
            "ORGANIZER" => organizer = Some(parse_cal_address(&params, &value)),
            "ATTENDEE" => attendees.push(parse_attendee(&params, &value)),
            _ => {}
        }
    }

    let start = start?;
    if let Some(at) = end
        && at <= start
        && let Some((zone, local_end)) = end_wall_time
        && start_zone == Some(zone)
        && let Some(local_start) = start_wall_time
        && local_end > local_start
    {
        // A start moved forward across a DST gap can reach or pass its end.
        end = start.checked_add_signed(local_end - local_start).or(end);
    }
    let end = end
        .or_else(|| duration.and_then(|d| start.checked_add_signed(d)))
        .or_else(|| {
            start.checked_add_signed(if all_day {
                Duration::days(1)
            } else {
                Duration::hours(1)
            })
        })
        .unwrap_or(start)
        .max(start);
    let join = teams_join_url(
        skype.as_deref(),
        url.as_deref(),
        location.as_deref(),
        description.as_deref(),
    );
    Some(ParsedEvent {
        uid,
        href_hint: None,
        summary,
        start,
        start_zone,
        start_wall_time,
        end,
        all_day,
        cancelled,
        transparent,
        private,
        description,
        location: location.filter(|value| {
            !value.contains("teams.microsoft.com") && !value.contains("teams.live.com")
        }),
        join_url: join,
        organizer,
        attendees,
        reminders_minutes: reminders,
        rrule,
        rdates,
        exdates,
        recurrence_id,
        sequence,
        status,
    })
}

pub(super) fn split_property(line: &str) -> (String, Vec<(String, String)>, String) {
    let (segments, value) = property_segments(line);
    let mut segments = segments.into_iter();
    let name = segments.next().unwrap_or("").to_owned();
    let params = segments
        .filter_map(|part| part.split_once('='))
        .map(|(key, value)| (key.to_ascii_uppercase(), value.trim_matches('"').to_owned()))
        .collect();
    (name, params, value.to_owned())
}

/// The name and the parameters of a property as they are written, and its value.
pub(super) fn property_segments(line: &str) -> (Vec<&str>, &str) {
    // A quoted parameter value may hold `:` and `;` (`SENT-BY="mailto:a@b"`, `CN="Doe; Jane"`).
    // RFC 5545 3.1 lets a quoted value start only right after `=` or `,` and end only before
    // `;`, `:` or `,`, so any other `"` (`CN=O"Brien`) is a plain character.
    let bytes = line.as_bytes();
    let mut in_quotes = false;
    let mut segments = Vec::new();
    let mut segment_start = 0;
    for (index, &byte) in bytes.iter().enumerate() {
        match byte {
            b'"' if !in_quotes => {
                in_quotes = index > 0 && matches!(bytes[index - 1], b'=' | b',');
            }
            b'"' => {
                in_quotes = !matches!(bytes.get(index + 1), None | Some(b';' | b':' | b','));
            }
            b';' if !in_quotes => {
                segments.push(&line[segment_start..index]);
                segment_start = index + 1;
            }
            b':' if !in_quotes => {
                segments.push(&line[segment_start..index]);
                return (segments, &line[index + 1..]);
            }
            _ => {}
        }
    }
    // A quote that never closes is broken input: split as if it held no delimiters.
    let (left, value) = line.split_once(':').unwrap_or((line, ""));
    (left.split(';').collect(), value)
}

pub(super) fn param<'a>(params: &'a [(String, String)], key: &str) -> Option<&'a str> {
    params
        .iter()
        .find(|(k, _)| k.eq_ignore_ascii_case(key))
        .map(|(_, v)| v.as_str())
}

pub(super) fn parse_date_value(
    params: &[(String, String)],
    value: &str,
) -> Option<(DateTime<Utc>, bool)> {
    let value_param = param(params, "VALUE").unwrap_or("");
    let tzid = param(params, "TZID");
    if value_param.eq_ignore_ascii_case("DATE") || (value.len() == 8 && !value.contains('T')) {
        let date = NaiveDate::parse_from_str(value, "%Y%m%d").ok()?;
        let start = date.and_hms_opt(0, 0, 0)?;
        return Some((Utc.from_utc_datetime(&start), true));
    }
    let floating = !value.ends_with('Z') && tzid.is_none();
    let naive = if value.ends_with('Z') {
        NaiveDateTime::parse_from_str(value.trim_end_matches('Z'), "%Y%m%dT%H%M%S").ok()?
    } else {
        parse_local_datetime(value)?
    };
    if value.ends_with('Z') {
        return Some((Utc.from_utc_datetime(&naive), false));
    }
    if let Some(tzid) = tzid
        && let Some(tz) = resolve_tzid(tzid)
    {
        return Some((zoned_instant(tz, naive)?, false));
    }
    if floating {
        // Treat floating as local wall time interpreted via host offset later; store as UTC naive.
        return Some((Utc.from_utc_datetime(&naive), false));
    }
    Some((Utc.from_utc_datetime(&naive), false))
}

fn parse_local_datetime(value: &str) -> Option<NaiveDateTime> {
    NaiveDateTime::parse_from_str(value, "%Y%m%dT%H%M%S")
        .or_else(|_| NaiveDateTime::parse_from_str(value, "%Y%m%dT%H%M%S%.f"))
        .ok()
}

/// RFC 5545 3.3.5: a time in a DST gap (02:30 on a spring-forward day) is read with the
/// offset from before the gap; an ambiguous one takes the earlier instant.
pub(super) fn zoned_instant(tz: chrono_tz::Tz, naive: NaiveDateTime) -> Option<DateTime<Utc>> {
    if let Some(instant) = tz.from_local_datetime(&naive).earliest() {
        return Some(instant.with_timezone(&Utc));
    }
    let day_before = naive.checked_sub_signed(Duration::days(1))?;
    let before_gap = tz
        .from_local_datetime(&day_before)
        .earliest()?
        .offset()
        .fix();
    let utc = naive.checked_sub_signed(Duration::seconds(before_gap.local_minus_utc().into()))?;
    Some(Utc.from_utc_datetime(&utc))
}

fn parse_slot(params: &[(String, String)], value: &str) -> Option<OccurrenceSlot> {
    let (instant, all_day) = parse_date_value(params, value)?;
    let wall_time = if all_day || value.ends_with('Z') {
        None
    } else {
        param(params, "TZID")
            .and_then(resolve_tzid)
            .zip(parse_local_datetime(value))
    };
    Some(OccurrenceSlot { instant, wall_time })
}

fn parse_multi_dates(params: &[(String, String)], value: &str) -> Vec<OccurrenceSlot> {
    value
        .split(',')
        .filter_map(|part| parse_slot(params, part.trim()))
        .collect()
}

fn parse_duration(value: &str) -> Option<Duration> {
    // PTnHnMnS / PnD subset
    let mut rest = value.trim().trim_start_matches('+');
    let negative = rest.starts_with('-');
    if negative {
        rest = &rest[1..];
    }
    if !rest.starts_with('P') {
        return None;
    }
    rest = &rest[1..];
    let total = if let Some((date, time)) = rest.split_once('T') {
        parse_duration_date(date)?.checked_add(&parse_duration_time(time)?)?
    } else if rest.contains('T') {
        parse_duration_time(rest.trim_start_matches('T'))?
    } else {
        parse_duration_date(rest)?
    };
    Some(if negative { -total } else { total })
}

fn parse_duration_date(value: &str) -> Option<Duration> {
    if value.is_empty() {
        return Some(Duration::zero());
    }
    let mut num = String::new();
    let mut total = Duration::zero();
    for ch in value.chars() {
        if ch.is_ascii_digit() {
            num.push(ch);
            continue;
        }
        let n: i64 = num.parse().ok()?;
        num.clear();
        let part = match ch {
            'D' => Duration::try_days(n)?,
            'W' => Duration::try_weeks(n)?,
            _ => return None,
        };
        total = total.checked_add(&part)?;
    }
    Some(total)
}

fn parse_duration_time(value: &str) -> Option<Duration> {
    let mut num = String::new();
    let mut total = Duration::zero();
    for ch in value.chars() {
        if ch.is_ascii_digit() {
            num.push(ch);
            continue;
        }
        let n: i64 = num.parse().ok()?;
        num.clear();
        let part = match ch {
            'H' => Duration::try_hours(n)?,
            'M' => Duration::try_minutes(n)?,
            'S' => Duration::try_seconds(n)?,
            _ => return None,
        };
        total = total.checked_add(&part)?;
    }
    Some(total)
}

fn parse_trigger_minutes(value: &str) -> Option<u32> {
    let duration = parse_duration(value)?;
    u32::try_from(duration.num_minutes().unsigned_abs()).ok()
}

fn parse_cal_address(params: &[(String, String)], value: &str) -> (String, Option<String>) {
    let mailto = value
        .trim()
        .trim_start_matches("mailto:")
        .trim_start_matches("MAILTO:")
        .to_owned();
    let cn = param(params, "CN").map(str::to_owned);
    (cn.unwrap_or_else(|| mailto.clone()), Some(mailto))
}

pub(super) fn parse_attendee(params: &[(String, String)], value: &str) -> ParsedAttendee {
    let mailto = value
        .trim()
        .trim_start_matches("mailto:")
        .trim_start_matches("MAILTO:")
        .to_owned();
    ParsedAttendee {
        cn: param(params, "CN").map(str::to_owned),
        mailto,
        email: param(params, "EMAIL").map(str::to_owned),
        partstat: param(params, "PARTSTAT").map(str::to_owned),
        role: param(params, "ROLE").map(str::to_owned),
    }
}

fn unescape(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    let mut chars = value.chars();
    while let Some(ch) = chars.next() {
        if ch == '\\' {
            match chars.next() {
                Some('n') | Some('N') => out.push('\n'),
                Some(',') => out.push(','),
                Some(';') => out.push(';'),
                Some('\\') => out.push('\\'),
                Some(other) => out.push(other),
                None => out.push('\\'),
            }
        } else {
            out.push(ch);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn durations_too_large_for_a_date_are_ignored_instead_of_panicking() {
        for duration in [
            "DURATION:P99999999999W",
            "DURATION:PT9999999999999999H",
            "DURATION:PT9223372036854775807S1S",
            "DURATION:P100000000D",
            "DURATION:P99999999999DT99999999999H",
        ] {
            let ics = format!(
                "BEGIN:VEVENT\nUID:u\nSUMMARY:S\nDTSTART:20260101T090000Z\n{duration}\nBEGIN:VALARM\nTRIGGER:-P99999999999W\nEND:VALARM\nEND:VEVENT\n"
            );
            let events = parse_calendar(&ics);
            assert_eq!(events.len(), 1, "{duration}");
            assert!(events[0].end >= events[0].start, "{duration}");
        }
    }

    #[test]
    fn unfolds_and_parses_all_day_exclusive_end() {
        let ics = "BEGIN:VCALENDAR\r\nBEGIN:VEVENT\r\nUID:1\r\nSUMMARY:Holiday\r\nDTSTART;VALUE=DATE:20260101\r\nDTEND;VALUE=DATE:20260102\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n";
        let events = parse_calendar(ics);
        assert_eq!(events.len(), 1);
        assert!(events[0].all_day);
        assert_eq!(
            events[0].start,
            Utc.with_ymd_and_hms(2026, 1, 1, 0, 0, 0).unwrap()
        );
        assert_eq!(
            events[0].end,
            Utc.with_ymd_and_hms(2026, 1, 2, 0, 0, 0).unwrap()
        );
    }

    #[test]
    fn folds_long_summary() {
        let ics = "BEGIN:VEVENT\nUID:1\nSUMMARY:Hello\n  world\nDTSTART:20260101T100000Z\nDTEND:20260101T110000Z\nEND:VEVENT\n";
        let events = parse_calendar(ics);
        assert_eq!(events[0].summary, "Hello world");
    }

    #[test]
    fn groups_override_separately() {
        let ics = "BEGIN:VCALENDAR\nBEGIN:VEVENT\nUID:series\nSUMMARY:Master\nDTSTART:20260105T100000Z\nDTEND:20260105T110000Z\nRRULE:FREQ=WEEKLY\nEND:VEVENT\nBEGIN:VEVENT\nUID:series\nSUMMARY:Changed\nDTSTART:20260112T100000Z\nDTEND:20260112T110000Z\nRECURRENCE-ID:20260112T100000Z\nEND:VEVENT\nEND:VCALENDAR\n";
        let events = parse_calendar(ics);
        assert_eq!(events.len(), 2);
        assert!(events[0].rrule.is_some());
        assert!(events[1].recurrence_id.is_some());
    }

    #[test]
    fn a_quoted_parameter_may_hold_a_colon_or_semicolon() {
        let ics = "BEGIN:VEVENT\nUID:1\nSUMMARY:Review\nDTSTART:20260105T100000Z\nORGANIZER;CN=\"Doe; Jane\";SENT-BY=\"mailto:assistant@example.com\":mailto:jane@example.com\nATTENDEE;DELEGATED-FROM=\"mailto:boss@example.com\";PARTSTAT=ACCEPTED:mailto:sam@example.com\nEND:VEVENT\n";
        let event = &parse_calendar(ics)[0];
        assert_eq!(
            event.organizer,
            Some(("Doe; Jane".to_owned(), Some("jane@example.com".to_owned())))
        );
        assert_eq!(event.attendees[0].mailto, "sam@example.com");
        assert_eq!(event.attendees[0].partstat.as_deref(), Some("ACCEPTED"));
    }

    #[test]
    fn an_unclosed_quote_keeps_the_value() {
        let ics = "BEGIN:VEVENT\nUID:1\nSUMMARY:Review\nDTSTART:20260105T100000Z\nATTENDEE;CN=O\"Brien;PARTSTAT=ACCEPTED:mailto:o@example.com\nEND:VEVENT\n";
        let event = &parse_calendar(ics)[0];
        assert_eq!(event.attendees[0].mailto, "o@example.com");
        assert_eq!(event.attendees[0].partstat.as_deref(), Some("ACCEPTED"));
    }

    #[test]
    fn a_line_with_no_colon_outside_quotes_keeps_its_value() {
        let ics = "BEGIN:VEVENT\nUID:1\nSUMMARY;X-LABEL=O\"Brien:Review 12\" monitors\nDTSTART:20260105T100000Z\nEND:VEVENT\n";
        assert_eq!(parse_calendar(ics)[0].summary, "Review 12\" monitors");
    }

    #[test]
    fn an_unclosed_quote_keeps_the_closed_ones_before_it() {
        let ics = "BEGIN:VEVENT\nUID:1\nSUMMARY:Review\nDTSTART:20260105T100000Z\nATTENDEE;SENT-BY=\"mailto:a@b.com\";CN=O\"Brien;PARTSTAT=ACCEPTED:mailto:x@example.com\nEND:VEVENT\n";
        let attendee = &parse_calendar(ics)[0].attendees[0];
        assert_eq!(attendee.mailto, "x@example.com");
        assert_eq!(attendee.partstat.as_deref(), Some("ACCEPTED"));
    }

    #[test]
    fn a_stray_quote_before_a_quoted_value_keeps_the_whole_value() {
        let ics = "BEGIN:VEVENT\nUID:1\nSUMMARY;X-LABEL=O\"Brien:Review \"draft\": final\nDTSTART:20260105T100000Z\nEND:VEVENT\n";
        assert_eq!(parse_calendar(ics)[0].summary, "Review \"draft\": final");
    }

    #[test]
    fn a_start_in_the_spring_forward_gap_keeps_the_event() {
        // 02:30 does not exist in Berlin on 29 March 2026: read with the offset before the gap.
        let ics = "BEGIN:VEVENT\nUID:1\nSUMMARY:Early\nDTSTART;TZID=Europe/Berlin:20260329T023000\nDTEND;TZID=Europe/Berlin:20260329T040000\nEND:VEVENT\n";
        let events = parse_calendar(ics);
        assert_eq!(events.len(), 1);
        assert_eq!(
            events[0].start,
            Utc.with_ymd_and_hms(2026, 3, 29, 1, 30, 0).unwrap()
        );
        assert_eq!(
            events[0].end,
            Utc.with_ymd_and_hms(2026, 3, 29, 2, 0, 0).unwrap()
        );
    }

    #[test]
    fn an_end_inside_the_skipped_hour_never_comes_before_the_start() {
        let ics = "BEGIN:VEVENT\nUID:1\nSUMMARY:Gap\nDTSTART;TZID=Europe/Berlin:20260329T023000\nDTEND;TZID=Europe/Berlin:20260329T030000\nEND:VEVENT\n";
        let event = &parse_calendar(ics)[0];
        assert!(event.end >= event.start);
    }
}
