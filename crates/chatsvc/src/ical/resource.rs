//! Changes to an event that is already on the server. Everything the change is not about stays as
//! the other calendar programs wrote it.

use chrono::{DateTime, Duration, Utc};

use super::expand::{ExpansionBudget, expand_events, has_unreadable_rule};
use super::parse::{
    OccurrenceSlot, ParsedAttendee, ParsedEvent, param, parse_attendee, parse_calendar,
    parse_date_value, parse_vevent, property_segments, split_property, unfold, zoned_instant,
};
use super::timezone::resolve_tzid;
use super::write::format_utc;
use crate::error::{Error, Result};

/// Longest line before it is folded, in bytes (RFC 5545 3.1).
const LINE_BYTES: usize = 75;

enum Part {
    Line(String),
    /// The lines of a VEVENT with its BEGIN and END.
    Event(Vec<String>),
}

fn read_parts(ics: &str) -> Vec<Part> {
    let mut parts = Vec::new();
    let unfolded = unfold(ics);
    let mut lines = unfolded.lines();
    while let Some(line) = lines.next() {
        if !line.eq_ignore_ascii_case("BEGIN:VEVENT") {
            parts.push(Part::Line(line.to_owned()));
            continue;
        }
        let mut event = vec![line.to_owned()];
        for line in lines.by_ref() {
            event.push(line.to_owned());
            if line.eq_ignore_ascii_case("END:VEVENT") {
                break;
            }
        }
        parts.push(Part::Event(event));
    }
    parts
}

fn write_parts(parts: &[Part]) -> String {
    let mut out = String::new();
    for part in parts {
        let lines = match part {
            Part::Line(line) => std::slice::from_ref(line),
            Part::Event(lines) => lines,
        };
        for line in lines {
            push_folded(&mut out, line);
        }
    }
    out
}

fn push_folded(out: &mut String, line: &str) {
    let mut used = 0;
    for ch in line.chars() {
        if used + ch.len_utf8() > LINE_BYTES {
            out.push_str("\r\n ");
            used = 1;
        }
        out.push(ch);
        used += ch.len_utf8();
    }
    out.push_str("\r\n");
}

fn parse_event(lines: &[String]) -> Option<ParsedEvent> {
    parse_vevent(lines.get(1..lines.len() - 1)?)
}

fn repeats(event: &ParsedEvent) -> bool {
    event.rrule.is_some() || !event.rdates.is_empty()
}

/// Whether the file holds a series or changed occurrences of one.
pub fn holds_series(ics: &str) -> bool {
    parse_calendar(ics)
        .iter()
        .any(|event| repeats(event) || event.recurrence_id.is_some())
}

fn changed_on_server() -> Error {
    Error::UnexpectedAnswer("CalDAV event changed on the server; reload and try again".into())
}

/// Where an occurrence is in the file of its series.
struct Found {
    /// The event with the rule. A user invited to single occurrences gets none.
    master: Option<usize>,
    changed_copy: Option<usize>,
}

/// How a date property names its moment.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Form {
    Date,
    /// A time without a zone.
    Floating,
    /// A UTC time or one in a zone.
    Fixed,
}

fn form(params: &[(String, String)], value: &str) -> Form {
    if value.len() == 8 {
        Form::Date
    } else if value.ends_with('Z') || param(params, "TZID").is_some() {
        Form::Fixed
    } else {
        Form::Floating
    }
}

/// The largest offset of any zone from UTC.
const ANY_OFFSET: Duration = Duration::hours(14);

/// Finds the occurrence whose original start is `at`, the time the server expanded the series to.
/// An error when the series has none there, or when that time cannot be compared with the file:
/// picking the wrong one would answer or delete another meeting.
fn find_occurrence(parts: &[Part], at: DateTime<Utc>) -> Result<Found> {
    let slot = OccurrenceSlot::absolute(at);
    let mut found = Found {
        master: None,
        changed_copy: None,
    };
    let mut start_form = None;
    let mut copies = Vec::new();
    for (index, part) in parts.iter().enumerate() {
        let Part::Event(lines) = part else { continue };
        let Some(event) = parse_event(lines) else {
            continue;
        };
        for line in own_properties(lines).into_iter().map(|own| &lines[own]) {
            let (name, params, value) = split_property(line);
            let name = name.to_ascii_uppercase();
            // The change would reach all the later occurrences too (RFC 5545 3.8.4.4).
            let later_too = param(&params, "RANGE").is_some();
            if later_too && event.recurrence_id.is_some_and(|id| id.instant() <= at) {
                return Err(Error::UnreadableSeries);
            }
            let is_time = ["DTSTART", "DTEND", "RECURRENCE-ID", "RDATE", "EXDATE"];
            if !is_time.contains(&name.as_str()) {
                continue;
            }
            let form = form(&params, &value);
            let zone = param(&params, "TZID").filter(|_| !value.ends_with('Z'));
            if form == Form::Fixed && zone.is_some_and(|zone| resolve_tzid(zone).is_none()) {
                return Err(Error::UnreadableSeries);
            }
            match (name.as_str(), event.recurrence_id) {
                ("DTSTART", None) if repeats(&event) => start_form = Some(form),
                ("RECURRENCE-ID", Some(id)) => copies.push((form, id)),
                _ => {}
            }
        }
        if event
            .recurrence_id
            .is_some_and(|id| slot.is_targeted_by(id))
        {
            found.changed_copy = Some(index);
        } else if event.recurrence_id.is_none() && repeats(&event) {
            found.master = Some(index);
        }
    }
    let series = found.master.and_then(|master| match &parts[master] {
        Part::Event(lines) => parse_event(lines),
        Part::Line(_) => None,
    });
    // RFC 5545 3.8.4.4 wants the RECURRENCE-ID in the form of DTSTART. One in another form may
    // name this occurrence without matching it, and a second copy would be written beside it.
    let other_form = |form: Form| start_form.is_some_and(|start| start != form);
    for (form, id) in copies.iter().filter(|(form, _)| other_form(*form)) {
        let may_be_meant = if *form == Form::Date {
            let days = at.date_naive() - id.instant().date_naive();
            days.num_days().abs() <= 1
        } else {
            (at - id.instant()).abs() <= ANY_OFFSET && !slot.is_targeted_by(*id)
        };
        if may_be_meant {
            return Err(Error::UnreadableSeries);
        }
    }
    let floats = start_form == Some(Form::Floating)
        || copies.iter().any(|(form, id)| {
            *form == Form::Floating && (start_form.is_none() || slot.is_targeted_by(*id))
        });
    if floats {
        // The server reads a time without a zone in one the file does not name. Only an
        // occurrence alone within the largest offset of any zone is surely the one meant.
        let near = series.map(|series| starts_near(series, at, ANY_OFFSET));
        return if near.is_some_and(|near| near == [at]) {
            Ok(found)
        } else {
            Err(Error::UnreadableSeries)
        };
    }
    // Where the clocks skip an hour, two local times are one moment, and one may be excluded.
    let excluded_twin = series
        .as_ref()
        .is_some_and(|series| series.exdates.iter().any(|ex| slot.is_targeted_by(*ex)));
    let unreadable_rule = series.as_ref().is_some_and(has_unreadable_rule);
    let is_occurrence = found.changed_copy.is_some()
        || series.is_some_and(|series| !starts_near(series, at, Duration::zero()).is_empty());
    if is_occurrence && excluded_twin && found.changed_copy.is_none() {
        Err(Error::UnreadableSeries)
    } else if is_occurrence {
        Ok(found)
    } else if unreadable_rule {
        Err(Error::UnreadableSeries)
    } else {
        Err(changed_on_server())
    }
}

/// The starts of `series` at most `distance` away from `at`.
fn starts_near(series: ParsedEvent, at: DateTime<Utc>, distance: Duration) -> Vec<DateTime<Utc>> {
    expand_events(
        vec![series],
        at - distance,
        at + distance + Duration::seconds(1),
        &mut ExpansionBudget::default(),
    )
    .into_iter()
    .map(|event| event.start)
    .filter(|start| (*start - at).abs() <= distance)
    .collect()
}

/// Takes one occurrence out of the series: an EXDATE at `occurrence`, its original start, and no
/// changed copy of it, which would stay in the calendar (RFC 6638 3.2.2.1). Bumps SEQUENCE and
/// leaves the other events untouched.
pub fn exclude_occurrence_from_ics(ics: &str, occurrence: DateTime<Utc>) -> Result<String> {
    let mut parts = read_parts(ics);
    let found = find_occurrence(&parts, occurrence)?;
    let copy_id = found.changed_copy.and_then(|copy| match &parts[copy] {
        Part::Event(lines) => own_properties(lines).into_iter().find_map(|own| {
            let (name, _, _) = split_property(&lines[own]);
            name.eq_ignore_ascii_case("RECURRENCE-ID")
                .then(|| lines[own][name.len()..].to_owned())
        }),
        Part::Line(_) => None,
    });
    let Some(Part::Event(master)) = found.master.map(|master| &mut parts[master]) else {
        return Err(Error::UnexpectedAnswer(
            "CalDAV series master with RRULE/RDATE not found".into(),
        ));
    };
    add_exdate(master, occurrence, copy_id)?;
    if let Some(copy) = found.changed_copy {
        parts.remove(copy);
    }
    Ok(write_parts(&parts))
}

/// `copy_id` is the RECURRENCE-ID of the changed copy, without its name.
fn add_exdate(
    master: &mut Vec<String>,
    occurrence: DateTime<Utc>,
    copy_id: Option<String>,
) -> Result<()> {
    let series = parse_event(master).ok_or_else(changed_on_server)?;
    let slot = OccurrenceSlot::absolute(occurrence);
    let excluded = series.exdates.iter().any(|ex| slot.is_targeted_by(*ex));
    let own = own_properties(master);
    let named = |name: &str| {
        own.iter().copied().find(|at| {
            let (found, _, _) = split_property(&master[*at]);
            found.eq_ignore_ascii_case(name)
        })
    };
    // As the changed copy names it, or in the form of DTSTART: sabre/dav compares the texts, and
    // would not see otherwise that the copy it misses was deleted here.
    let start = named("DTSTART").ok_or_else(changed_on_server)?;
    let date = match copy_id {
        Some(id) => id,
        None => moved(&master[start], occurrence, series.start_wall_time)?,
    };
    let exdate = format!("EXDATE{date}");
    let sequence = format!("SEQUENCE:{}", series.sequence.saturating_add(1));
    let sequence_at = named("SEQUENCE");
    if !excluded {
        master.insert(start + 1, exdate);
    }
    match sequence_at {
        Some(at) => master[at + usize::from(!excluded && at > start)] = sequence,
        None => master.insert(1, sequence),
    }
    Ok(())
}

/// Whether the attendee is the user, who goes by the `own` addresses. Some servers write a
/// principal there and the mail address into EMAIL.
pub fn is_own_attendee(attendee: &ParsedAttendee, own: &[String]) -> bool {
    [Some(&attendee.mailto), attendee.email.as_ref()]
        .into_iter()
        .flatten()
        .any(|address| {
            own.iter()
                .any(|own| bare_address(own).eq_ignore_ascii_case(bare_address(address)))
        })
}

fn bare_address(address: &str) -> &str {
    let address = address.trim();
    match address.get(..7) {
        Some(scheme) if scheme.eq_ignore_ascii_case("mailto:") => &address[7..],
        _ => address,
    }
}

/// What an answer is for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AnswerFor {
    /// An event that does not repeat.
    Event,
    /// The occurrence of a series with this original start.
    Occurrence(DateTime<Utc>),
    /// A series with its changed copies, except those cancelled or over by `now`: the organizer
    /// would get a reply about a past meeting.
    Series { now: DateTime<Utc> },
}

/// Saves the user's answer. One for an occurrence goes into its changed copy, or into a new one,
/// and the series keeps its own (RFC 6638 3.2.2.1). One for the series goes into the series and
/// every changed copy still ahead: a copy has an answer of its own, which would stay otherwise, and
/// the server tells the organizer about each component that changed (RFC 6638 3.2.2.3).
pub fn set_partstat(
    ics: &str,
    answer_for: AnswerFor,
    own_addresses: &[String],
    partstat: &str,
) -> Result<String> {
    let mut parts = read_parts(ics);
    let mut answered = false;
    if let AnswerFor::Occurrence(occurrence) = answer_for {
        let found = find_occurrence(&parts, occurrence)?;
        let at = match (found.changed_copy, found.master) {
            (Some(copy), _) => copy,
            (None, Some(master)) => {
                let Part::Event(lines) = &parts[master] else {
                    return Err(changed_on_server());
                };
                let copy = occurrence_copy(lines, occurrence)?;
                parts.insert(master + 1, Part::Event(copy));
                master + 1
            }
            (None, None) => return Err(changed_on_server()),
        };
        if let Part::Event(lines) = &mut parts[at] {
            answered = answer(lines, own_addresses, partstat);
        }
    } else {
        // Without a date the answer would reach meetings the user did not choose.
        if answer_for == AnswerFor::Event && holds_series(ics) {
            return Err(changed_on_server());
        }
        for part in &mut parts {
            let Part::Event(lines) = part else { continue };
            if let AnswerFor::Series { now } = answer_for
                && is_done_copy(lines, now)
            {
                continue;
            }
            answered |= answer(lines, own_addresses, partstat);
        }
    }
    if !answered {
        return Err(Error::UnexpectedAnswer(
            "CalDAV event does not invite this account".into(),
        ));
    }
    Ok(write_parts(&parts))
}

/// Whether the event is a changed copy that is cancelled or surely over.
fn is_done_copy(lines: &[String], now: DateTime<Utc>) -> bool {
    let Some(event) = parse_event(lines).filter(|event| event.recurrence_id.is_some()) else {
        return false;
    };
    if event.cancelled {
        return true;
    }
    let mut latest_end = event.end;
    for at in own_properties(lines) {
        let (name, params, value) = split_property(&lines[at]);
        if name.eq_ignore_ascii_case("RECURRENCE-ID") && param(&params, "RANGE").is_some() {
            // It stands for the later meetings too.
            return false;
        }
        let in_known_zone =
            value.ends_with('Z') || param(&params, "TZID").and_then(resolve_tzid).is_some();
        if name.eq_ignore_ascii_case("DTSTART") && !in_known_zone {
            // Read as UTC, while it ends later in the west.
            latest_end = event.end + ANY_OFFSET;
        }
    }
    latest_end <= now
}

/// Sets the answer of the user's own ATTENDEE. False when the event does not invite them.
fn answer(lines: &mut [String], own_addresses: &[String], partstat: &str) -> bool {
    let mut answered = false;
    for at in own_properties(lines) {
        let (name, params, value) = split_property(&lines[at]);
        if !name.eq_ignore_ascii_case("ATTENDEE")
            || !is_own_attendee(&parse_attendee(&params, &value), own_addresses)
        {
            continue;
        }
        let (segments, value) = property_segments(&lines[at]);
        let is_answer = |segment: &str| {
            segment
                .split_once('=')
                .is_some_and(|(key, _)| key.eq_ignore_ascii_case("PARTSTAT"))
        };
        let answer = format!("PARTSTAT={partstat}");
        let mut kept: Vec<&str> = segments
            .into_iter()
            .filter(|segment| !is_answer(segment))
            .collect();
        kept.push(&answer);
        lines[at] = format!("{}:{value}", kept.join(";"));
        answered = true;
    }
    answered
}

/// Where the event's own properties are, without those of its alarms.
fn own_properties(lines: &[String]) -> Vec<usize> {
    let mut depth = 0;
    let mut own = Vec::new();
    for (at, line) in lines.iter().enumerate() {
        let name = line.split_once(':').map_or("", |(name, _)| name);
        if name.eq_ignore_ascii_case("BEGIN") {
            depth += 1;
        } else if name.eq_ignore_ascii_case("END") {
            depth -= 1;
        } else if depth == 1 {
            own.push(at);
        }
    }
    own
}

/// The occurrence of the series `master` that starts at `occurrence`, as an event of its own.
fn occurrence_copy(master: &[String], occurrence: DateTime<Utc>) -> Result<Vec<String>> {
    let series = parse_event(master).ok_or_else(changed_on_server)?;
    let length = series.end - series.start;
    let own = own_properties(master);
    let mut copy = Vec::with_capacity(master.len());
    for (at, line) in master.iter().enumerate() {
        if !own.contains(&at) {
            copy.push(line.clone());
            continue;
        }
        let (name, _, _) = split_property(line);
        match name.to_ascii_uppercase().as_str() {
            "RRULE" | "RDATE" | "EXDATE" | "EXRULE" => {}
            // RFC 5545 3.8.4.4: the same value type as DTSTART, and local time when that is.
            "DTSTART" => {
                let start = moved(line, occurrence, series.start_wall_time)?;
                copy.push(format!("RECURRENCE-ID{start}"));
                copy.push(format!("DTSTART{start}"));
            }
            // The second pass of an hour the clocks repeat has no local time of its own.
            "DTEND" => copy.push(match moved(line, occurrence + length, None) {
                Ok(end) => format!("DTEND{end}"),
                Err(_) => format!("DURATION:PT{}S", length.num_seconds()),
            }),
            _ => copy.push(line.clone()),
        }
    }
    Ok(copy)
}

/// The parameters and value of the date property `line`, with `moment` for its value. An error
/// when the line's form cannot name that moment.
fn moved(
    line: &str,
    moment: DateTime<Utc>,
    start_wall_time: Option<chrono::NaiveDateTime>,
) -> Result<String> {
    let (name, params, value) = split_property(line);
    let text = like(&params, &value, moment, start_wall_time);
    if parse_date_value(&params, &text).is_none_or(|(read, _)| read != moment) {
        return Err(Error::UnreadableSeries);
    }
    Ok(format!(
        "{}{text}",
        &line[name.len()..line.len() - value.len()]
    ))
}

/// `moment` written the way `value` is: a date, a UTC time, or a local time in its zone.
fn like(
    params: &[(String, String)],
    value: &str,
    moment: DateTime<Utc>,
    start_wall_time: Option<chrono::NaiveDateTime>,
) -> String {
    if value.len() == 8 {
        return moment.format("%Y%m%d").to_string();
    }
    if value.ends_with('Z') {
        return format_utc(moment);
    }
    let local = match param(params, "TZID").and_then(resolve_tzid) {
        Some(zone) => {
            let shown = moment.with_timezone(&zone).naive_local();
            // A time the clocks skip stays the one the series names.
            start_wall_time
                .map(|start| shown.date().and_time(start.time()))
                .filter(|named| zoned_instant(zone, *named) == Some(moment))
                .unwrap_or(shown)
        }
        None => moment.naive_utc(),
    };
    local.format("%Y%m%dT%H%M%S").to_string()
}

#[cfg(test)]
mod tests {
    use chrono::TimeZone as _;

    use super::*;

    #[test]
    fn exclude_occurrence_keeps_a_zoned_exdate_and_adds_its_own_line() {
        let ics = "BEGIN:VCALENDAR\r\nBEGIN:VEVENT\r\nUID:series\r\nDTSTART;TZID=Europe/Berlin:20260105T100000\r\nRRULE:FREQ=WEEKLY\r\nEXDATE;TZID=Europe/Berlin:20260105T100000\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n";
        let patched =
            exclude_occurrence_from_ics(ics, Utc.with_ymd_and_hms(2026, 1, 12, 9, 0, 0).unwrap())
                .unwrap();
        assert!(patched.contains("EXDATE;TZID=Europe/Berlin:20260105T100000\r\n"));
        assert!(patched.contains("EXDATE;TZID=Europe/Berlin:20260112T100000\r\n"));
    }

    #[test]
    fn exclude_occurrence_of_an_all_day_series_uses_a_date() {
        let ics = "BEGIN:VCALENDAR\r\nBEGIN:VEVENT\r\nUID:series\r\nDTSTART;VALUE=DATE:20260105\r\nRRULE:FREQ=WEEKLY\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n";
        let patched =
            exclude_occurrence_from_ics(ics, Utc.with_ymd_and_hms(2026, 1, 12, 0, 0, 0).unwrap())
                .unwrap();
        assert!(patched.contains("EXDATE;VALUE=DATE:20260112\r\n"));
    }

    #[test]
    fn exclude_occurrence_adds_exdate_and_keeps_rrule() {
        let ics = "BEGIN:VCALENDAR\r\nBEGIN:VEVENT\r\nUID:series\r\nSEQUENCE:2\r\nDTSTART:20260105T090000Z\r\nDTEND:20260105T100000Z\r\nRRULE:FREQ=WEEKLY\r\nSUMMARY:Standup\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n";
        let patched =
            exclude_occurrence_from_ics(ics, Utc.with_ymd_and_hms(2026, 1, 12, 9, 0, 0).unwrap())
                .unwrap();
        assert!(patched.contains("RRULE:FREQ=WEEKLY"));
        assert!(patched.contains("EXDATE:20260112T090000Z"));
        assert!(patched.contains("SEQUENCE:3"));
    }

    fn utc(month: u32, day: u32, hour: u32, minute: u32) -> DateTime<Utc> {
        Utc.with_ymd_and_hms(2026, month, day, hour, minute, 0)
            .unwrap()
    }

    fn me() -> Vec<String> {
        vec![
            "/principals/ann/".to_owned(),
            "mailto:ann@example.invalid".to_owned(),
            "mailto:ann.lee@example.invalid".to_owned(),
        ]
    }

    /// The start and the user's answer of every occurrence in the year.
    fn answers(ics: &str) -> Vec<(DateTime<Utc>, String)> {
        let (from, to) = (utc(1, 1, 0, 0), utc(12, 31, 0, 0));
        expand_events(parse_calendar(ics), from, to, &mut Default::default())
            .into_iter()
            .map(|event| {
                let own = event
                    .attendees
                    .iter()
                    .find(|attendee| is_own_attendee(attendee, &me()));
                let partstat = own.and_then(|own| own.partstat.clone());
                (event.start, partstat.unwrap_or_default())
            })
            .collect()
    }

    fn answered(starts_and_answers: &[(DateTime<Utc>, &str)]) -> Vec<(DateTime<Utc>, String)> {
        starts_and_answers
            .iter()
            .map(|(start, answer)| (*start, (*answer).to_owned()))
            .collect()
    }

    /// Mondays at 10:00 in Berlin, across the night the clocks go forward (29 March). The second
    /// one was moved to Tuesday.
    const SERIES: &str = "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nBEGIN:VEVENT\r\nUID:series\r\nSEQUENCE:2\r\nSUMMARY:Standup\r\n\
        DTSTART;TZID=Europe/Berlin:20260316T100000\r\nDTEND;TZID=Europe/Berlin:20260316T103000\r\n\
        RRULE:FREQ=WEEKLY;COUNT=4\r\n\
        ORGANIZER:mailto:joann@example.invalid\r\n\
        ATTENDEE;PARTSTAT=ACCEPTED:mailto:joann@example.invalid\r\n\
        ATTENDEE;PARTSTAT=NEEDS-ACTION:mailto:ann@example.invalid\r\n\
        BEGIN:VALARM\r\nACTION:EMAIL\r\nATTENDEE:mailto:ann@example.invalid\r\nTRIGGER:-PT15M\r\nEND:VALARM\r\n\
        END:VEVENT\r\n\
        BEGIN:VEVENT\r\nUID:series\r\nSEQUENCE:2\r\nSUMMARY:Standup\r\n\
        RECURRENCE-ID;TZID=Europe/Berlin:20260323T100000\r\n\
        DTSTART;TZID=Europe/Berlin:20260324T140000\r\nDTEND;TZID=Europe/Berlin:20260324T143000\r\n\
        ATTENDEE;PARTSTAT=ACCEPTED:mailto:joann@example.invalid\r\n\
        ATTENDEE;PARTSTAT=NEEDS-ACTION:mailto:ann@example.invalid\r\n\
        END:VEVENT\r\nEND:VCALENDAR\r\n";

    #[test]
    fn an_answer_to_one_occurrence_leaves_the_others_open() {
        let declined = set_partstat(
            SERIES,
            AnswerFor::Occurrence(utc(3, 30, 8, 0)),
            &me(),
            "DECLINED",
        )
        .unwrap();
        assert_eq!(
            answers(&declined),
            answered(&[
                (utc(3, 16, 9, 0), "NEEDS-ACTION"),
                (utc(3, 24, 13, 0), "NEEDS-ACTION"),
                (utc(3, 30, 8, 0), "DECLINED"),
                (utc(4, 6, 8, 0), "NEEDS-ACTION"),
            ])
        );
        // RFC 5545 3.8.4.4: local time, as the DTSTART of the series.
        assert!(declined.contains(
            "RECURRENCE-ID;TZID=Europe/Berlin:20260330T100000\r\n\
             DTSTART;TZID=Europe/Berlin:20260330T100000\r\n\
             DTEND;TZID=Europe/Berlin:20260330T103000\r\n"
        ));
        // Everything that was there is still there, in its order.
        let mut lines = declined.lines();
        for line in SERIES.lines() {
            assert!(lines.any(|kept| kept == line), "{line}");
        }

        // A second answer changes the copy the first one wrote.
        let accepted = set_partstat(
            &declined,
            AnswerFor::Occurrence(utc(3, 30, 8, 0)),
            &me(),
            "ACCEPTED",
        )
        .unwrap();
        assert_eq!(accepted.matches("BEGIN:VEVENT").count(), 3);
        assert_eq!(answers(&accepted)[2].1, "ACCEPTED");
    }

    #[test]
    fn an_answer_to_a_moved_occurrence_changes_only_that_one() {
        let accepted = set_partstat(
            SERIES,
            AnswerFor::Occurrence(utc(3, 23, 9, 0)),
            &me(),
            "ACCEPTED",
        )
        .unwrap();
        assert_eq!(accepted.matches("BEGIN:VEVENT").count(), 2);
        assert_eq!(
            answers(&accepted),
            answered(&[
                (utc(3, 16, 9, 0), "NEEDS-ACTION"),
                (utc(3, 24, 13, 0), "ACCEPTED"),
                (utc(3, 30, 8, 0), "NEEDS-ACTION"),
                (utc(4, 6, 8, 0), "NEEDS-ACTION"),
            ])
        );
    }

    #[test]
    fn a_time_without_an_occurrence_writes_no_meeting() {
        // Where the moved one is now, and past the last of four.
        for no_slot in [utc(3, 24, 13, 0), utc(4, 13, 8, 0)] {
            assert!(
                set_partstat(SERIES, AnswerFor::Occurrence(no_slot), &me(), "ACCEPTED").is_err()
            );
        }
    }

    #[test]
    fn one_day_of_an_all_day_series_is_answered_by_its_date() {
        let ics = "BEGIN:VCALENDAR\r\nBEGIN:VEVENT\r\nUID:days\r\n\
            DTSTART;VALUE=DATE:20260105\r\nDTEND;VALUE=DATE:20260107\r\nRRULE:FREQ=WEEKLY;UNTIL=20260119\r\n\
            ATTENDEE;PARTSTAT=NEEDS-ACTION:mailto:ann@example.invalid\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n";
        let accepted = set_partstat(
            ics,
            AnswerFor::Occurrence(utc(1, 12, 0, 0)),
            &me(),
            "ACCEPTED",
        )
        .unwrap();
        assert!(accepted.contains(
            "RECURRENCE-ID;VALUE=DATE:20260112\r\n\
             DTSTART;VALUE=DATE:20260112\r\nDTEND;VALUE=DATE:20260114\r\n"
        ));
        assert_eq!(
            answers(&accepted),
            answered(&[
                (utc(1, 5, 0, 0), "NEEDS-ACTION"),
                (utc(1, 12, 0, 0), "ACCEPTED"),
                (utc(1, 19, 0, 0), "NEEDS-ACTION"),
            ])
        );
    }

    #[test]
    fn an_occurrence_in_the_hour_the_clocks_skip_keeps_the_time_of_its_series() {
        let ics = "BEGIN:VCALENDAR\r\nBEGIN:VEVENT\r\nUID:night\r\n\
            DTSTART;TZID=Europe/Berlin:20260328T023000\r\nDURATION:PT1H\r\nRRULE:FREQ=DAILY;COUNT=3\r\n\
            ATTENDEE;PARTSTAT=NEEDS-ACTION:mailto:ann@example.invalid\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n";
        let accepted = set_partstat(
            ics,
            AnswerFor::Occurrence(utc(3, 29, 1, 30)),
            &me(),
            "ACCEPTED",
        )
        .unwrap();
        assert!(accepted.contains("RECURRENCE-ID;TZID=Europe/Berlin:20260329T023000\r\n"));
        assert_eq!(
            answers(&accepted),
            answered(&[
                (utc(3, 28, 1, 30), "NEEDS-ACTION"),
                (utc(3, 29, 1, 30), "ACCEPTED"),
                (utc(3, 30, 0, 30), "NEEDS-ACTION"),
            ])
        );
    }

    /// RFC 5545 3.1 folds long lines, so the address is often on the second one.
    #[test]
    fn a_folded_attendee_is_answered_and_nobody_else() {
        let ics = "BEGIN:VCALENDAR\r\nBEGIN:VEVENT\r\nUID:one\r\nDTSTART:20260105T090000Z\r\n\
            ATTENDEE;PARTSTAT=NEEDS-ACTION:mailto:joann.lee@example.invalid\r\n\
            ATTENDEE;CN=\"Lee: Ann\";CUTYPE=INDIVIDUAL;ROLE=REQ-PARTICIPANT;PARTSTAT=NEED\r\n S-ACTION;RSVP=TRUE:mailto:ann.lee@exam\r\n ple.invalid\r\n\
            END:VEVENT\r\nEND:VCALENDAR\r\n";
        let accepted = set_partstat(ics, AnswerFor::Event, &me(), "ACCEPTED").unwrap();
        let attendees: Vec<_> = parse_calendar(&accepted)[0]
            .attendees
            .iter()
            .map(|attendee| (attendee.cn.clone(), attendee.partstat.clone().unwrap()))
            .collect();
        assert_eq!(
            attendees,
            [
                (None, "NEEDS-ACTION".to_owned()),
                (Some("Lee: Ann".to_owned()), "ACCEPTED".to_owned()),
            ]
        );
        assert!(accepted.lines().all(|line| line.len() <= LINE_BYTES));
    }

    #[test]
    fn an_attendee_written_as_a_principal_is_the_user() {
        for own in [
            "ATTENDEE;PARTSTAT=NEEDS-ACTION:/principals/ann/",
            "ATTENDEE;EMAIL=ann@example.invalid;PARTSTAT=NEEDS-ACTION:/123/principal/",
        ] {
            let ics = format!(
                "BEGIN:VCALENDAR\r\nBEGIN:VEVENT\r\nUID:one\r\nDTSTART:20260105T090000Z\r\n\
                 ATTENDEE;EMAIL=joann@example.invalid;PARTSTAT=TENTATIVE:/124/principal/\r\n\
                 {own}\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n"
            );
            assert_eq!(answers(&ics)[0].1, "NEEDS-ACTION");
            let accepted = set_partstat(&ics, AnswerFor::Event, &me(), "ACCEPTED").unwrap();
            assert_eq!(answers(&accepted)[0].1, "ACCEPTED");
            assert!(accepted.contains("PARTSTAT=TENTATIVE:/124/principal/"));
        }
    }

    #[test]
    fn an_answer_that_changes_nothing_is_an_error() {
        let ics = "BEGIN:VCALENDAR\r\nBEGIN:VEVENT\r\nUID:one\r\nDTSTART:20260105T090000Z\r\n\
            ATTENDEE:mailto:joann@example.invalid\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n";
        assert!(set_partstat(ics, AnswerFor::Event, &me(), "ACCEPTED").is_err());
    }

    #[test]
    fn a_deleted_occurrence_goes_also_when_it_was_changed() {
        let moved_deleted = exclude_occurrence_from_ics(SERIES, utc(3, 23, 9, 0)).unwrap();
        let starts = |ics: &str| -> Vec<_> { answers(ics).into_iter().map(|(at, _)| at).collect() };
        let others = [utc(3, 16, 9, 0), utc(3, 30, 8, 0), utc(4, 6, 8, 0)];
        assert_eq!(starts(&moved_deleted), others);

        let declined = set_partstat(
            SERIES,
            AnswerFor::Occurrence(utc(3, 30, 8, 0)),
            &me(),
            "DECLINED",
        )
        .unwrap();
        let deleted = exclude_occurrence_from_ics(&declined, utc(3, 30, 8, 0)).unwrap();
        let others = [utc(3, 16, 9, 0), utc(3, 24, 13, 0), utc(4, 6, 8, 0)];
        assert_eq!(starts(&deleted), others);
    }

    #[test]
    fn an_excluded_date_does_not_land_inside_a_folded_rule() {
        let ics = "BEGIN:VCALENDAR\r\nBEGIN:VEVENT\r\nUID:series\r\nDTSTART:20260105T090000Z\r\n\
            RRULE:FREQ=WEEKLY;COUNT=\r\n 3\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n";
        let deleted = exclude_occurrence_from_ics(ics, utc(1, 12, 9, 0)).unwrap();
        let starts: Vec<_> = answers(&deleted).into_iter().map(|(at, _)| at).collect();
        assert_eq!(starts, [utc(1, 5, 9, 0), utc(1, 19, 9, 0)]);
    }

    /// Mondays at 10:00, as the file has them, and the time the server says for the second one.
    fn weekly(start: &str, rule: &str) -> String {
        format!(
            "BEGIN:VCALENDAR\r\nBEGIN:VEVENT\r\nUID:week\r\nDTSTART{start}\r\nDURATION:PT30M\r\n\
             RRULE:{rule}\r\nATTENDEE;PARTSTAT=NEEDS-ACTION:mailto:ann@example.invalid\r\n\
             END:VEVENT\r\nEND:VCALENDAR\r\n"
        )
    }

    #[test]
    fn an_occurrence_the_server_lists_is_answered_and_deleted_whatever_ends_the_series() {
        let berlin = ";TZID=Europe/Berlin:20260105T100000";
        let path = ";TZID=/freeassociation.sourceforge.net/Europe/Berlin:20260105T100000";
        for (start, rule, at) in [
            (berlin, "FREQ=WEEKLY;UNTIL=20261231", utc(1, 12, 9, 0)),
            (
                berlin,
                "FREQ=WEEKLY;UNTIL=20261231T100000",
                utc(1, 12, 9, 0),
            ),
            (
                ":20260105T100000Z",
                "FREQ=WEEKLY;UNTIL=20261231",
                utc(1, 12, 10, 0),
            ),
            (path, "FREQ=WEEKLY", utc(1, 12, 9, 0)),
            // The start is a Monday and the rule names Thursdays.
            (berlin, "FREQ=WEEKLY;BYDAY=TH", utc(1, 5, 9, 0)),
        ] {
            let ics = weekly(start, rule);
            let declined =
                set_partstat(&ics, AnswerFor::Occurrence(at), &me(), "DECLINED").unwrap();
            let only: Vec<_> = answers(&declined)
                .into_iter()
                .filter(|(_, answer)| answer == "DECLINED")
                .collect();
            assert_eq!(only, answered(&[(at, "DECLINED")]), "{start} {rule}");
            for file in [&ics, &declined] {
                let deleted = exclude_occurrence_from_ics(file, at).unwrap();
                assert!(answers(&deleted).iter().all(|(start, _)| *start != at));
            }
        }
    }

    #[test]
    fn a_series_in_an_unknown_zone_is_neither_answered_nor_deleted_by_date() {
        // 10:00 and 11:00 in a zone an hour east of UTC: read as UTC, the server's 10:00 would be
        // the first of them, and it means the second.
        for zone in [
            "\"(UTC+01:00) Amsterdam, Berlin, Bern, Rome, Stockholm, Vienna\"",
            "Customized Time Zone",
        ] {
            let ics = weekly(
                &format!(";TZID={zone}:20260105T100000"),
                "FREQ=WEEKLY;BYHOUR=10,11",
            );
            let moved = ics.replace(
                "END:VCALENDAR",
                &format!(
                    "BEGIN:VEVENT\r\nUID:week\r\nRECURRENCE-ID;TZID={zone}:20260112T110000\r\n\
                     DTSTART;TZID={zone}:20260113T110000\r\n\
                     ATTENDEE;PARTSTAT=NEEDS-ACTION:mailto:ann@example.invalid\r\n\
                     END:VEVENT\r\nEND:VCALENDAR"
                ),
            );
            for (file, at) in [(&ics, utc(1, 12, 10, 0)), (&moved, utc(1, 12, 10, 0))] {
                let one = AnswerFor::Occurrence(at);
                assert!(matches!(
                    set_partstat(file, one, &me(), "ACCEPTED"),
                    Err(Error::UnreadableSeries)
                ));
                assert!(matches!(
                    exclude_occurrence_from_ics(file, at),
                    Err(Error::UnreadableSeries)
                ));
                // The whole series needs no date.
                let all = set_partstat(
                    file,
                    AnswerFor::Series {
                        now: utc(1, 1, 0, 0),
                    },
                    &me(),
                    "ACCEPTED",
                )
                .unwrap();
                assert!(!all.contains("NEEDS-ACTION"));
            }
        }
    }

    #[test]
    fn a_time_without_a_zone_counts_only_when_no_other_occurrence_can_be_meant() {
        let accept = |rule: &str, at| {
            let ics = weekly(":20260105T100000", rule);
            set_partstat(&ics, AnswerFor::Occurrence(at), &me(), "ACCEPTED")
        };
        // The server reads it as UTC.
        let accepted = accept("FREQ=WEEKLY", utc(1, 12, 10, 0)).unwrap();
        assert!(accepted.contains("RECURRENCE-ID:20260112T100000\r\n"));
        // It reads it in the zone of the calendar.
        for rule in ["FREQ=WEEKLY", "FREQ=WEEKLY;BYHOUR=9,10"] {
            assert!(matches!(
                accept(rule, utc(1, 12, 9, 0)),
                Err(Error::UnreadableSeries)
            ));
        }
    }

    #[test]
    fn the_whole_series_is_answered_with_its_changed_occurrences() {
        let declined = AnswerFor::Occurrence(utc(3, 30, 8, 0));
        let declined = set_partstat(SERIES, declined, &me(), "DECLINED").unwrap();
        let accepted = set_partstat(
            &declined,
            AnswerFor::Series {
                now: utc(1, 1, 0, 0),
            },
            &me(),
            "ACCEPTED",
        )
        .unwrap();
        assert!(answers(&accepted).iter().all(|(_, own)| own == "ACCEPTED"));
        assert_eq!(answers(&accepted).len(), 4);
        // The alarm's own line is no invitation.
        assert!(accepted.contains("\r\nATTENDEE:mailto:ann@example.invalid\r\n"));
    }

    #[test]
    fn a_changed_copy_named_in_another_form_than_the_series_is_left_alone() {
        // The copy of 23 March, without a zone or as a date.
        for id in [":20260323T100000", ";VALUE=DATE:20260323"] {
            let file = SERIES.replace(";TZID=Europe/Berlin:20260323T100000", id);
            let accept = |at| set_partstat(&file, AnswerFor::Occurrence(at), &me(), "ACCEPTED");
            let meant = utc(3, 23, 9, 0);
            assert!(
                matches!(accept(meant), Err(Error::UnreadableSeries)),
                "{id}"
            );
            assert!(
                matches!(
                    exclude_occurrence_from_ics(&file, meant),
                    Err(Error::UnreadableSeries)
                ),
                "{id}"
            );
            // A week later no one can take it for that copy.
            assert!(accept(utc(3, 30, 8, 0)).is_ok(), "{id}");
            assert!(exclude_occurrence_from_ics(&file, utc(3, 30, 8, 0)).is_ok());
        }
    }

    #[test]
    fn the_answer_to_a_series_leaves_past_and_cancelled_copies_alone() {
        let answer_at = |file: &str, now| {
            let all = set_partstat(file, AnswerFor::Series { now }, &me(), "ACCEPTED").unwrap();
            let own: Vec<_> = parse_calendar(&all)
                .iter()
                .map(|event| event.attendees[1].partstat.clone().unwrap())
                .collect();
            own
        };
        // The copy ends on 24 March at 14:30 in Berlin.
        assert_eq!(answer_at(SERIES, utc(3, 24, 13, 29)), ["ACCEPTED"; 2]);
        let only_series = ["ACCEPTED", "NEEDS-ACTION"];
        assert_eq!(answer_at(SERIES, utc(3, 24, 13, 30)), only_series);
        let cancelled = SERIES.replace("RECURRENCE-ID", "STATUS:CANCELLED\r\nRECURRENCE-ID");
        assert_eq!(answer_at(&cancelled, utc(3, 1, 0, 0)), only_series);
        // It changes the later meetings too.
        let range = SERIES.replace("RECURRENCE-ID", "RECURRENCE-ID;RANGE=THISANDFUTURE");
        assert_eq!(answer_at(&range, utc(6, 1, 0, 0)), ["ACCEPTED"; 2]);
        let cancelled = range.replace("RECURRENCE-ID", "STATUS:CANCELLED\r\nRECURRENCE-ID");
        assert_eq!(answer_at(&cancelled, utc(3, 1, 0, 0)), only_series);
        // Without a zone it ends at 14:30 wherever the user is.
        let (series, copy) = SERIES.split_once("RECURRENCE-ID").unwrap();
        let copy = copy.replace(";TZID=Europe/Berlin", "");
        let floating = format!("{series}RECURRENCE-ID{copy}");
        assert_eq!(answer_at(&floating, utc(3, 24, 15, 0)), ["ACCEPTED"; 2]);
        assert_eq!(answer_at(&floating, utc(3, 25, 5, 0)), only_series);
    }

    #[test]
    fn a_later_meeting_of_a_rule_that_cannot_be_read_says_so() {
        let accept = |rule: &str, at| {
            let ics = weekly(":20260105T100000Z", rule);
            let deleted = exclude_occurrence_from_ics(&ics, at).map(drop);
            let answered =
                set_partstat(&ics, AnswerFor::Occurrence(at), &me(), "ACCEPTED").map(drop);
            [answered, deleted]
        };
        for result in accept("FREQ=WEEKLY;BYDAY=XX", utc(1, 12, 10, 0)) {
            assert!(matches!(result, Err(Error::UnreadableSeries)));
        }
        for rule in ["FREQ=WEEKLY;BYDAY=XX", "FREQ=WEEKLY;UNTIL=20251231T100000Z"] {
            for result in accept(rule, utc(1, 5, 10, 0)) {
                assert!(result.is_ok(), "{rule}");
            }
        }
        // That series has ended before it, which is no matter of reading.
        for result in accept("FREQ=WEEKLY;UNTIL=20251231T100000Z", utc(1, 12, 10, 0)) {
            assert!(matches!(result, Err(Error::UnexpectedAnswer(_))));
        }
    }

    #[test]
    fn a_time_that_is_also_an_excluded_one_is_left_alone() {
        // On 29 March the clocks skip 02:30, which is then the same moment as 03:30.
        let twice = weekly(
            ";TZID=Europe/Berlin:20260328T023000",
            "FREQ=DAILY;BYHOUR=2,3;COUNT=6\r\nEXDATE;TZID=Europe/Berlin:20260329T023000",
        );
        let at = utc(3, 29, 1, 30);
        let answered = set_partstat(&twice, AnswerFor::Occurrence(at), &me(), "DECLINED");
        assert!(matches!(answered, Err(Error::UnreadableSeries)));
        let deleted = exclude_occurrence_from_ics(&twice, at);
        assert!(matches!(deleted, Err(Error::UnreadableSeries)));
        assert!(exclude_occurrence_from_ics(&twice, utc(3, 30, 0, 30)).is_ok());
    }

    #[test]
    fn an_answer_without_a_date_is_refused_for_a_series() {
        assert!(holds_series(SERIES));
        assert!(set_partstat(SERIES, AnswerFor::Event, &me(), "ACCEPTED").is_err());
    }

    #[test]
    fn deleting_what_the_series_does_not_have_is_an_error() {
        for no_slot in [utc(3, 24, 13, 0), utc(4, 13, 8, 0)] {
            assert!(exclude_occurrence_from_ics(SERIES, no_slot).is_err());
        }
    }

    #[test]
    fn a_deleted_occurrence_is_excluded_in_the_form_of_the_changed_copy() {
        let deleted = exclude_occurrence_from_ics(SERIES, utc(3, 23, 9, 0)).unwrap();
        assert!(SERIES.contains("RECURRENCE-ID;TZID=Europe/Berlin:20260323T100000\r\n"));
        assert!(deleted.contains("EXDATE;TZID=Europe/Berlin:20260323T100000\r\n"));
        assert!(deleted.contains("SEQUENCE:3\r\n"));
        assert!(!deleted.contains("RECURRENCE-ID"));

        let in_utc = SERIES.replace(";TZID=Europe/Berlin:20260323T100000", ":20260323T090000Z");
        let deleted = exclude_occurrence_from_ics(&in_utc, utc(3, 23, 9, 0)).unwrap();
        assert!(deleted.contains("EXDATE:20260323T090000Z\r\n"));
        assert_eq!(answers(&deleted).len(), 3);
    }

    #[test]
    fn an_occurrence_changed_together_with_the_later_ones_is_left_alone() {
        for id in [
            ";RANGE=THISANDFUTURE;TZID=Europe/Berlin:20260323T100000",
            ";RANGE=THISANDFUTURE:20260323T090000Z",
        ] {
            let range = SERIES.replace(";TZID=Europe/Berlin:20260323T100000", id);
            let accept = |at| set_partstat(&range, AnswerFor::Occurrence(at), &me(), "ACCEPTED");
            assert!(accept(utc(3, 16, 9, 0)).is_ok());
            for at in [utc(3, 23, 9, 0), utc(3, 30, 8, 0)] {
                assert!(matches!(accept(at), Err(Error::UnreadableSeries)));
                assert!(exclude_occurrence_from_ics(&range, at).is_err());
            }
        }
    }

    #[test]
    fn a_meeting_into_the_hour_the_clocks_repeat_keeps_its_length() {
        let ics = "BEGIN:VCALENDAR\r\nBEGIN:VEVENT\r\nUID:night\r\n\
            DTSTART;TZID=Europe/Berlin:20261024T023000\r\nDTEND;TZID=Europe/Berlin:20261024T030000\r\n\
            RRULE:FREQ=DAILY;COUNT=3\r\n\
            ATTENDEE;PARTSTAT=NEEDS-ACTION:mailto:ann@example.invalid\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n";
        let night = utc(10, 25, 0, 30);
        let accepted = set_partstat(ics, AnswerFor::Occurrence(night), &me(), "ACCEPTED").unwrap();
        let copy = parse_calendar(&accepted).remove(1);
        assert_eq!((copy.start, copy.end), (night, utc(10, 25, 1, 0)));
    }
}
