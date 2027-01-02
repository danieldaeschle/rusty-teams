use std::sync::Once;
use std::time::{Duration as Elapsed, Instant};

use chrono::{DateTime, Duration, NaiveDate, NaiveDateTime, Offset, TimeZone, Utc};
use rrule::{RRuleError, RRuleSet, Tz, ValidationError};

use super::parse::{OccurrenceSlot, ParsedEvent, zoned_instant};

/// Occurrences one series may step through from its DTSTART. The rrule crate walks every
/// occurrence before the window, so `FREQ=SECONDLY` from 1970 would take minutes per load. An
/// hourly series of 110 years and one every minute for almost two years still fit.
const MAX_SERIES_STEPS: usize = 1_000_000;

/// Time that expanding all series of one calendar or feed may take together. Counting occurrences
/// is not enough: a rule that matches no date, such as February 30, searches long without one.
pub struct ExpansionBudget {
    time_left: Elapsed,
}

impl Default for ExpansionBudget {
    fn default() -> Self {
        Self {
            time_left: Elapsed::from_secs(1),
        }
    }
}

impl ExpansionBudget {
    fn is_spent(&self) -> bool {
        self.time_left.is_zero()
    }
}

/// Expand masters with RRULE into the window; apply EXDATE and RECURRENCE-ID overrides.
/// All calls for one calendar share one `budget`.
pub fn expand_events(
    events: Vec<ParsedEvent>,
    window_start: DateTime<Utc>,
    window_end: DateTime<Utc>,
    budget: &mut ExpansionBudget,
) -> Vec<ParsedEvent> {
    let mut overrides: Vec<ParsedEvent> = Vec::new();
    let mut masters: Vec<ParsedEvent> = Vec::new();
    for event in events {
        if event.recurrence_id.is_some() {
            overrides.push(event);
        } else if event.rrule.is_some() || !event.rdates.is_empty() {
            masters.push(event);
        } else if event.start < window_end && event.end > window_start {
            masters.push(event);
        }
    }

    let mut out = Vec::new();
    for master in masters {
        if master.rrule.is_none() && master.rdates.is_empty() {
            out.push(master);
            continue;
        }
        let duration = master.end - master.start;
        let occurrences = occurrence_starts(&master, &overrides, window_start, window_end, budget);
        for start in occurrences {
            let mut occurrence = master.clone();
            occurrence.start = start;
            occurrence.end = start.checked_add_signed(duration).unwrap_or(start);
            occurrence.rrule = None;
            occurrence.rdates.clear();
            occurrence.exdates.clear();
            out.push(occurrence);
        }
    }
    for over in overrides {
        if over.start < window_end && over.end > window_start && !over.cancelled {
            out.push(over);
        }
    }
    out.sort_by_key(|event| (event.start, event.end, event.uid.clone()));
    out
}

fn occurrence_starts(
    master: &ParsedEvent,
    overrides: &[ParsedEvent],
    window_start: DateTime<Utc>,
    window_end: DateTime<Utc>,
    budget: &mut ExpansionBudget,
) -> Vec<DateTime<Utc>> {
    let included = |slot: &OccurrenceSlot| {
        !master.exdates.iter().any(|ex| slot.is_targeted_by(*ex))
            && !overrides.iter().any(|over| {
                over.uid == master.uid
                    && over.recurrence_id.is_some_and(|id| slot.is_targeted_by(id))
            })
    };
    // A series keeps an occurrence that began before the window and still runs in it, as an event
    // without a rule does. All-day dates are midnights in UTC: west of it, the first day of a
    // window has begun before the window.
    let duration = master.end - master.start;
    let in_window = |start: DateTime<Utc>| {
        start < window_end
            && (start >= window_start
                || start
                    .checked_add_signed(duration)
                    .is_some_and(|end| end > window_start))
    };
    let first_start = window_start
        .checked_sub_signed(duration)
        .unwrap_or(window_start);

    let mut starts = if let Some(rrule) = &master.rrule {
        let slots = match master.start_zone {
            Some(zone) => zoned_rule_starts(master, zone, rrule, first_start, window_end, budget),
            None => utc_rule_starts(
                master.start,
                &with_utc_until(rrule, master.all_day),
                first_start,
                window_end,
                budget,
            )
            .into_iter()
            .map(OccurrenceSlot::absolute)
            .collect(),
        };
        let mut starts: Vec<_> = slots
            .into_iter()
            .filter(|slot| in_window(slot.instant))
            .filter(included)
            .map(|slot| slot.instant)
            .collect();
        starts.sort_unstable();
        starts.dedup();
        // Over the cap, the occurrences from before the window go first.
        let before_window = starts.partition_point(|start| *start < window_start);
        let over_cap = starts.len().saturating_sub(usize::from(MAX_OCCURRENCES));
        starts.drain(..before_window.min(over_cap));
        starts.truncate(usize::from(MAX_OCCURRENCES));
        starts
    } else {
        let slot = OccurrenceSlot {
            instant: master.start,
            wall_time: master.start_zone.zip(master.start_wall_time),
        };
        (master.start < window_end && master.end > window_start && included(&slot))
            .then_some(slot.instant)
            .into_iter()
            .collect()
    };
    starts.extend(
        master
            .rdates
            .iter()
            .filter(|slot| in_window(slot.instant))
            .filter(|slot| included(slot))
            .map(|slot| slot.instant),
    );
    starts.sort_unstable();
    starts.dedup();
    starts
}

/// The rule with its UNTIL as a UTC time, the only form rrule takes beside a UTC DTSTART. All-day
/// dates are midnights in UTC.
fn with_utc_until(rrule: &str, all_day: bool) -> String {
    rrule
        .split(';')
        .map(|part| match until(part, None) {
            Some((key, _)) if all_day && part.len() == key.len() + 1 + "20260101".len() => {
                format!("{part}T000000Z")
            }
            Some((key, instant)) => format!("{key}={}", instant.format("%Y%m%dT%H%M%SZ")),
            None => part.to_owned(),
        })
        .collect::<Vec<_>>()
        .join(";")
}

/// Starts of a series without a zone, expanded in UTC.
fn utc_rule_starts(
    start: DateTime<Utc>,
    rrule: &str,
    window_start: DateTime<Utc>,
    window_end: DateTime<Utc>,
    budget: &mut ExpansionBudget,
) -> Vec<DateTime<Utc>> {
    rule_dates(
        start,
        rrule,
        window_start,
        window_end,
        MAX_OCCURRENCES * 4,
        budget,
    )
}

/// Most occurrences of one series in a window.
const MAX_OCCURRENCES: u16 = 512;

fn parse_rule(start: DateTime<Utc>, rrule: &str) -> Result<RRuleSet, RRuleError> {
    format!("DTSTART:{}\nRRULE:{rrule}", start.format("%Y%m%dT%H%M%SZ")).parse()
}

/// A series cut off before its start still has its first meeting, and no other.
fn ends_before_start(error: &RRuleError) -> bool {
    matches!(
        error,
        RRuleError::ValidationError(ValidationError::UntilBeforeStart { .. })
    )
}

/// Whether the series has a rule that gives no dates here, so that only its start is known.
pub(super) fn has_unreadable_rule(series: &ParsedEvent) -> bool {
    series.rrule.as_ref().is_some_and(|rrule| {
        parse_rule(series.start, &with_utc_until(rrule, series.all_day))
            .is_err_and(|error| !ends_before_start(&error))
    })
}

/// Up to `limit` dates of `DTSTART:start` + `rrule` in `[window_start, window_end)`, in UTC. The
/// start is the first one and counts toward COUNT (RFC 5545 3.3.10), also when the rule does not
/// name it: 3.8.5.3 leaves the dates of such a series open, and sabre/dav counts it too.
fn rule_dates(
    start: DateTime<Utc>,
    rrule: &str,
    window_start: DateTime<Utc>,
    window_end: DateTime<Utc>,
    limit: u16,
    budget: &mut ExpansionBudget,
) -> Vec<DateTime<Utc>> {
    if budget.is_spent() {
        return Vec::new();
    }
    let set = match parse_rule(start, rrule) {
        Ok(set) => set,
        Err(error) => {
            if !ends_before_start(&error) {
                // Every load of the calendar comes here again.
                static LOGGED: Once = Once::new();
                LOGGED.call_once(|| {
                    log::warn!("only the first date of a recurring event is shown: {error}");
                });
            }
            let in_window = window_start <= start && start < window_end;
            return in_window.then_some(start).into_iter().collect();
        }
    };
    let began = Instant::now();
    // rrule's bounds are inclusive and the window is half-open, so the upper bound is the last
    // nanosecond before its end (a whole second earlier would drop a date in a fractional end).
    let after = Tz::UTC.from_utc_datetime(&window_start.naive_utc());
    let before = Tz::UTC.from_utc_datetime(&(window_end - Duration::nanoseconds(1)).naive_utc());
    // rrule steps through every occurrence before the window even with after(): walk it here
    // so a series stops after MAX_SERIES_STEPS and a calendar after its time.
    let mut dates = Vec::new();
    let start = Tz::UTC.from_utc_datetime(&start.naive_utc());
    let mut by_rule = set.limit().into_iter().peekable();
    let start_alone = by_rule
        .peek()
        .is_none_or(|first| *first != start)
        .then_some(start);
    let others = match (start_alone, count(rrule)) {
        (Some(_), Some(count)) => count.saturating_sub(1),
        _ => usize::MAX,
    };
    let all = start_alone.into_iter().chain(by_rule.take(others));
    for (steps, date) in all.enumerate() {
        if date > before || dates.len() == usize::from(limit) {
            break;
        }
        if steps == MAX_SERIES_STEPS || began.elapsed() >= budget.time_left {
            log::warn!("a recurring event stopped expanding after {steps} occurrences");
            break;
        }
        if date >= after {
            dates.push(Utc.from_utc_datetime(&date.naive_utc()));
        }
    }
    budget.time_left = budget.time_left.saturating_sub(began.elapsed());
    dates
}

/// Starts of a series with a DTSTART zone, which repeats on that zone's wall clock across DST
/// changes. rrule expands the local times as if they were UTC, so a time the clocks repeat or
/// skip never drops an occurrence; each local time then becomes an instant in the zone.
fn zoned_rule_starts(
    master: &ParsedEvent,
    zone: chrono_tz::Tz,
    rrule: &str,
    window_start: DateTime<Utc>,
    window_end: DateTime<Utc>,
    budget: &mut ExpansionBudget,
) -> Vec<OccurrenceSlot> {
    let local_start = master
        .start_wall_time
        .unwrap_or_else(|| master.start.with_timezone(&zone).naive_local());
    // UNTIL is an instant. Its wall-clock time is only a loose bound (the clocks may be turned
    // back before it), so the expansion runs a day past it and the instant is checked below.
    let mut last = None;
    let rrule = rrule
        .split(';')
        .map(|part| match until(part, Some(zone)) {
            Some((key, instant)) => {
                last = Some(instant);
                let loose = instant.with_timezone(&zone).naive_local() + Duration::days(1);
                format!("{key}={}", loose.format("%Y%m%dT%H%M%SZ"))
            }
            None => part.to_owned(),
        })
        .collect::<Vec<_>>()
        .join(";");
    // The window is in instants and the expansion in local times. An occurrence at instant `t`
    // sits at `t` plus the zone's offset there, or the offset of the day before when its time
    // is skipped, so the local window spans the window shifted by the smallest and largest
    // offsets in effect from a day before it to its end; that also covers a zone moving across
    // the date line. Only the occurrences whose instant falls inside the window are kept, and
    // only then is the cap applied, so the margin cannot use it up.
    if budget.is_spent() {
        return Vec::new();
    }
    let began = Instant::now();
    let (earliest, latest) = offset_range(zone, window_start - Duration::days(1), window_end);
    budget.time_left = budget.time_left.saturating_sub(began.elapsed());
    rule_dates(
        Utc.from_utc_datetime(&local_start),
        &rrule,
        window_start + earliest,
        window_end + latest + Duration::seconds(1),
        MAX_OCCURRENCES * 4,
        budget,
    )
    .into_iter()
    .filter_map(|local| {
        let local = local.naive_utc();
        Some(OccurrenceSlot {
            instant: zoned_instant(zone, local)?,
            wall_time: Some((zone, local)),
        })
    })
    .filter(|slot| slot.instant >= window_start && slot.instant < window_end)
    .filter(|slot| slot.instant == master.start || last.is_none_or(|last| slot.instant <= last))
    .collect()
}

/// Most offset samples taken across a window; a longer window is sampled more sparsely.
const MAX_OFFSET_SAMPLES: i32 = 10_000;

/// The smallest and largest offsets of `zone` from `from` to `to`, sampled hourly (more
/// sparsely past `MAX_OFFSET_SAMPLES` hours) and at both ends, so any offset in effect for an
/// hour or more is seen.
fn offset_range(
    zone: chrono_tz::Tz,
    from: DateTime<Utc>,
    to: DateTime<Utc>,
) -> (Duration, Duration) {
    let offset = |instant: DateTime<Utc>| {
        let offset = zone.offset_from_utc_datetime(&instant.naive_utc()).fix();
        Duration::seconds(offset.local_minus_utc().into())
    };
    let step = ((to - from) / MAX_OFFSET_SAMPLES).max(Duration::hours(1));
    let (mut earliest, mut latest) = (offset(to), offset(to));
    let mut at = from;
    while at < to {
        let here = offset(at);
        earliest = earliest.min(here);
        latest = latest.max(here);
        at += step;
    }
    (earliest, latest)
}

/// An `UNTIL=` rule part as its key and last instant; `None` for any other part. RFC 5545 3.3.10
/// wants a UTC time beside a start with a time, but some programs write a date, which then counts
/// to its end, or a local time.
fn until(part: &str, zone: Option<chrono_tz::Tz>) -> Option<(&str, DateTime<Utc>)> {
    let (key, value) = part.split_once('=')?;
    if !key.eq_ignore_ascii_case("UNTIL") {
        return None;
    }
    if let Ok(instant) = NaiveDateTime::parse_from_str(value, "%Y%m%dT%H%M%SZ") {
        return Some((key, Utc.from_utc_datetime(&instant)));
    }
    let local = NaiveDateTime::parse_from_str(value, "%Y%m%dT%H%M%S")
        .ok()
        .or_else(|| {
            let day = NaiveDate::parse_from_str(value, "%Y%m%d").ok()?;
            day.and_hms_opt(23, 59, 59)
        })?;
    let instant = match zone {
        Some(zone) => zoned_instant(zone, local)?,
        None => Utc.from_utc_datetime(&local),
    };
    Some((key, instant))
}

/// The `COUNT=` of a rule.
fn count(rrule: &str) -> Option<usize> {
    rrule.split(';').find_map(|part| {
        let (key, value) = part.split_once('=')?;
        key.eq_ignore_ascii_case("COUNT")
            .then(|| value.parse().ok())?
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ical::parse_calendar;

    fn expand_events(
        events: Vec<ParsedEvent>,
        window_start: DateTime<Utc>,
        window_end: DateTime<Utc>,
    ) -> Vec<ParsedEvent> {
        super::expand_events(
            events,
            window_start,
            window_end,
            &mut ExpansionBudget::default(),
        )
    }

    fn occurrence_starts(
        master: &ParsedEvent,
        overrides: &[ParsedEvent],
        window_start: DateTime<Utc>,
        window_end: DateTime<Utc>,
    ) -> Vec<DateTime<Utc>> {
        super::occurrence_starts(
            master,
            overrides,
            window_start,
            window_end,
            &mut ExpansionBudget::default(),
        )
    }

    #[test]
    fn series_that_starts_in_a_dst_gap_keeps_its_wall_clock_time() {
        let ics = concat!(
            "BEGIN:VEVENT\nUID:gap-series\n",
            "DTSTART;TZID=Europe/Berlin:20260329T023000\n",
            "DTEND;TZID=Europe/Berlin:20260329T040000\n",
            "RRULE:FREQ=WEEKLY;COUNT=3\n",
            "EXDATE;TZID=Europe/Berlin:20260329T023000,20260405T023000\n",
            "END:VEVENT\n",
        );
        let events = expand_events(
            parse_calendar(ics),
            Utc.with_ymd_and_hms(2026, 3, 29, 0, 0, 0).unwrap(),
            Utc.with_ymd_and_hms(2026, 4, 17, 0, 0, 0).unwrap(),
        );
        assert_eq!(events.len(), 1);
        assert_eq!(
            events[0].start,
            Utc.with_ymd_and_hms(2026, 4, 12, 0, 30, 0).unwrap()
        );
    }

    #[test]
    fn skipping_a_gap_occurrence_does_not_remove_the_real_occurrence_at_the_same_instant() {
        let series = concat!(
            "BEGIN:VEVENT\nUID:hourly\n",
            "DTSTART;TZID=Europe/Berlin:20260329T013000\n",
            "DTEND;TZID=Europe/Berlin:20260329T014500\n",
            "RRULE:FREQ=HOURLY;COUNT=4\n",
        );
        let exdate = format!("{series}EXDATE;TZID=Europe/Berlin:20260329T023000\nEND:VEVENT\n");
        let override_cancelled = format!(
            "{series}END:VEVENT\nBEGIN:VEVENT\nUID:hourly\nRECURRENCE-ID;TZID=Europe/Berlin:20260329T023000\nDTSTART:20260329T013000Z\nSTATUS:CANCELLED\nEND:VEVENT\n",
        );
        for ics in [exdate, override_cancelled] {
            let events = expand_events(
                parse_calendar(&ics),
                Utc.with_ymd_and_hms(2026, 3, 29, 0, 0, 0).unwrap(),
                Utc.with_ymd_and_hms(2026, 3, 29, 4, 0, 0).unwrap(),
            );
            assert_eq!(events.len(), 3);
            assert_eq!(
                events[1].start,
                Utc.with_ymd_and_hms(2026, 3, 29, 1, 30, 0).unwrap()
            );
        }
    }

    #[test]
    fn a_local_exdate_does_not_remove_the_second_instant_in_a_dst_fold() {
        let ics = concat!(
            "BEGIN:VEVENT\nUID:fold\n",
            "DTSTART;TZID=Europe/Berlin:20261025T023000\n",
            "DTEND;TZID=Europe/Berlin:20261025T024500\n",
            "RDATE:20261025T013000Z\n",
            "EXDATE;TZID=Europe/Berlin:20261025T023000\n",
            "END:VEVENT\n",
        );
        let events = expand_events(
            parse_calendar(ics),
            Utc.with_ymd_and_hms(2026, 10, 25, 0, 0, 0).unwrap(),
            Utc.with_ymd_and_hms(2026, 10, 26, 0, 0, 0).unwrap(),
        );
        assert_eq!(events.len(), 1);
        assert_eq!(
            events[0].start,
            Utc.with_ymd_and_hms(2026, 10, 25, 1, 30, 0).unwrap()
        );
    }

    #[test]
    fn a_series_whose_gap_shift_passes_its_end_keeps_its_duration() {
        let ics = concat!(
            "BEGIN:VEVENT\nUID:gap-duration\n",
            "DTSTART;TZID=Europe/Berlin:20260329T023000\n",
            "DTEND;TZID=Europe/Berlin:20260329T030000\n",
            "RRULE:FREQ=WEEKLY;COUNT=2\n",
            "END:VEVENT\n",
        );
        let events = expand_events(
            parse_calendar(ics),
            Utc.with_ymd_and_hms(2026, 3, 29, 0, 0, 0).unwrap(),
            Utc.with_ymd_and_hms(2026, 4, 6, 0, 0, 0).unwrap(),
        );
        assert_eq!(events.len(), 2);
        assert_eq!(events[1].end - events[1].start, Duration::minutes(30));
    }

    fn master_weekly() -> ParsedEvent {
        ParsedEvent {
            uid: "series".into(),
            href_hint: None,
            summary: "Standup".into(),
            start: Utc.with_ymd_and_hms(2025, 12, 1, 9, 0, 0).unwrap(),
            start_zone: None,
            start_wall_time: None,
            end: Utc.with_ymd_and_hms(2025, 12, 1, 9, 30, 0).unwrap(),
            all_day: false,
            cancelled: false,
            transparent: false,
            private: false,
            description: None,
            location: None,
            join_url: None,
            organizer: None,
            attendees: Vec::new(),
            reminders_minutes: Vec::new(),
            rrule: Some("FREQ=WEEKLY;BYDAY=MO".into()),
            rdates: Vec::new(),
            exdates: vec![OccurrenceSlot::absolute(
                Utc.with_ymd_and_hms(2026, 1, 12, 9, 0, 0).unwrap(),
            )],
            recurrence_id: None,
            sequence: 0,
            status: None,
        }
    }

    #[test]
    fn expands_series_older_than_window_and_honours_exdate() {
        let window_start = Utc.with_ymd_and_hms(2026, 1, 5, 0, 0, 0).unwrap();
        let window_end = Utc.with_ymd_and_hms(2026, 1, 19, 0, 0, 0).unwrap();
        let expanded = expand_events(vec![master_weekly()], window_start, window_end);
        let starts: Vec<_> = expanded.iter().map(|e| e.start).collect();
        assert!(starts.contains(&Utc.with_ymd_and_hms(2026, 1, 5, 9, 0, 0).unwrap()));
        assert!(!starts.contains(&Utc.with_ymd_and_hms(2026, 1, 12, 9, 0, 0).unwrap()));
    }

    #[test]
    fn override_replaces_occurrence() {
        let mut master = master_weekly();
        master.rrule = Some("FREQ=WEEKLY;COUNT=3".into());
        master.start = Utc.with_ymd_and_hms(2026, 1, 5, 9, 0, 0).unwrap();
        master.end = Utc.with_ymd_and_hms(2026, 1, 5, 9, 30, 0).unwrap();
        let over = ParsedEvent {
            uid: "series".into(),
            summary: "Moved".into(),
            start: Utc.with_ymd_and_hms(2026, 1, 12, 10, 0, 0).unwrap(),
            end: Utc.with_ymd_and_hms(2026, 1, 12, 10, 30, 0).unwrap(),
            recurrence_id: Some(OccurrenceSlot::absolute(
                Utc.with_ymd_and_hms(2026, 1, 12, 9, 0, 0).unwrap(),
            )),
            rrule: None,
            ..master.clone()
        };
        let window_start = Utc.with_ymd_and_hms(2026, 1, 5, 0, 0, 0).unwrap();
        let window_end = Utc.with_ymd_and_hms(2026, 1, 20, 0, 0, 0).unwrap();
        let expanded = expand_events(vec![master, over], window_start, window_end);
        assert!(expanded.iter().any(|e| e.summary == "Moved"));
        assert!(!expanded.iter().any(|e| {
            e.summary == "Standup" && e.start == Utc.with_ymd_and_hms(2026, 1, 12, 9, 0, 0).unwrap()
        }));
    }

    #[test]
    fn a_zoned_series_keeps_its_local_time_after_the_clocks_change() {
        // 10:00 in Berlin every Monday: 08:00 UTC in summer, 09:00 UTC in winter.
        let ics = "BEGIN:VCALENDAR\r\nBEGIN:VEVENT\r\nUID:weekly\r\nSUMMARY:Standup\r\nDTSTART;TZID=Europe/Berlin:20261019T100000\r\nDTEND;TZID=Europe/Berlin:20261019T103000\r\nRRULE:FREQ=WEEKLY;BYDAY=MO\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n";
        let window_start = Utc.with_ymd_and_hms(2026, 10, 19, 0, 0, 0).unwrap();
        let window_end = Utc.with_ymd_and_hms(2026, 11, 3, 0, 0, 0).unwrap();
        let starts: Vec<_> = expand_events(parse_calendar(ics), window_start, window_end)
            .iter()
            .map(|event| event.start)
            .collect();
        assert_eq!(
            starts,
            vec![
                Utc.with_ymd_and_hms(2026, 10, 19, 8, 0, 0).unwrap(),
                Utc.with_ymd_and_hms(2026, 10, 26, 9, 0, 0).unwrap(),
                Utc.with_ymd_and_hms(2026, 11, 2, 9, 0, 0).unwrap(),
            ]
        );
    }

    #[test]
    fn a_zoned_series_repeats_on_its_local_weekday() {
        // 00:30 on Mondays in Berlin is 23:30 UTC on Sundays.
        let ics = "BEGIN:VEVENT\nUID:late\nSUMMARY:Night shift\nDTSTART;TZID=Europe/Berlin:20261207T003000\nDTEND;TZID=Europe/Berlin:20261207T013000\nRRULE:FREQ=WEEKLY;BYDAY=MO\nEND:VEVENT\n";
        let window_start = Utc.with_ymd_and_hms(2026, 12, 6, 0, 0, 0).unwrap();
        let window_end = Utc.with_ymd_and_hms(2026, 12, 15, 0, 0, 0).unwrap();
        let starts: Vec<_> = expand_events(parse_calendar(ics), window_start, window_end)
            .iter()
            .map(|event| event.start)
            .collect();
        assert_eq!(
            starts,
            vec![
                Utc.with_ymd_and_hms(2026, 12, 6, 23, 30, 0).unwrap(),
                Utc.with_ymd_and_hms(2026, 12, 13, 23, 30, 0).unwrap(),
            ]
        );
    }

    #[test]
    fn a_zoned_series_starting_in_the_repeated_hour_still_expands() {
        // 02:30 happens twice in Berlin on 25 October 2026.
        let ics = "BEGIN:VEVENT\nUID:daily\nSUMMARY:Backup\nDTSTART;TZID=Europe/Berlin:20261025T023000\nDTEND;TZID=Europe/Berlin:20261025T030000\nRRULE:FREQ=DAILY;COUNT=3\nEND:VEVENT\n";
        let window_start = Utc.with_ymd_and_hms(2026, 10, 24, 0, 0, 0).unwrap();
        let window_end = Utc.with_ymd_and_hms(2026, 11, 1, 0, 0, 0).unwrap();
        let expanded = expand_events(parse_calendar(ics), window_start, window_end);
        assert_eq!(expanded.len(), 3);
    }

    #[test]
    fn a_zoned_series_keeps_a_day_whose_local_time_repeats() {
        // In the Azores the clocks go back at local midnight on 25 October 2026, so 00:30
        // happens twice that day; the daily series still has that occurrence, the first one.
        let ics = "BEGIN:VEVENT\nUID:daily\nSUMMARY:Night\nDTSTART;TZID=Atlantic/Azores:20261024T003000\nDTEND;TZID=Atlantic/Azores:20261024T010000\nRRULE:FREQ=DAILY;COUNT=3\nEND:VEVENT\n";
        let window_start = Utc.with_ymd_and_hms(2026, 10, 23, 0, 0, 0).unwrap();
        let window_end = Utc.with_ymd_and_hms(2026, 10, 30, 0, 0, 0).unwrap();
        let starts: Vec<_> = expand_events(parse_calendar(ics), window_start, window_end)
            .iter()
            .map(|event| event.start)
            .collect();
        assert_eq!(
            starts,
            vec![
                Utc.with_ymd_and_hms(2026, 10, 24, 0, 30, 0).unwrap(),
                Utc.with_ymd_and_hms(2026, 10, 25, 0, 30, 0).unwrap(),
                Utc.with_ymd_and_hms(2026, 10, 26, 1, 30, 0).unwrap(),
            ]
        );
    }

    #[test]
    fn a_zoned_series_ends_at_its_utc_until() {
        // UNTIL is an instant: 09:00Z on 2 November is 10:00 in Berlin, the last start.
        let ics = "BEGIN:VEVENT\nUID:weekly\nSUMMARY:Standup\nDTSTART;TZID=Europe/Berlin:20261019T100000\nDTEND;TZID=Europe/Berlin:20261019T103000\nRRULE:FREQ=WEEKLY;UNTIL=20261102T090000Z\nEND:VEVENT\n";
        let window_start = Utc.with_ymd_and_hms(2026, 10, 19, 0, 0, 0).unwrap();
        let window_end = Utc.with_ymd_and_hms(2026, 12, 1, 0, 0, 0).unwrap();
        let expanded = expand_events(parse_calendar(ics), window_start, window_end);
        assert_eq!(expanded.len(), 3);
        assert_eq!(
            expanded.last().unwrap().start,
            Utc.with_ymd_and_hms(2026, 11, 2, 9, 0, 0).unwrap()
        );
    }

    fn utc(y: i32, mo: u32, d: u32, h: u32, mi: u32) -> DateTime<Utc> {
        Utc.with_ymd_and_hms(y, mo, d, h, mi, 0).unwrap()
    }

    #[test]
    fn a_zoned_series_keeps_a_day_before_its_until_when_the_clocks_go_back() {
        // 02:30 on 25 Oct is 00:30Z (CEST), before UNTIL 01:00Z, though 01:00Z is 02:00 CET.
        let ics = "BEGIN:VEVENT\nUID:u\nSUMMARY:S\nDTSTART;TZID=Europe/Berlin:20261024T023000\nDTEND;TZID=Europe/Berlin:20261024T030000\nRRULE:FREQ=DAILY;UNTIL=20261025T010000Z\nEND:VEVENT\n";
        let master = &parse_calendar(ics)[0];
        let starts =
            occurrence_starts(master, &[], utc(2026, 10, 20, 0, 0), utc(2026, 11, 1, 0, 0));
        assert_eq!(
            starts,
            vec![utc(2026, 10, 24, 0, 30), utc(2026, 10, 25, 0, 30)]
        );
    }

    #[test]
    fn a_frequent_zoned_series_fills_the_window() {
        let ics = "BEGIN:VEVENT\nUID:u\nSUMMARY:S\nDTSTART;TZID=Europe/Berlin:20260101T000000\nDTEND;TZID=Europe/Berlin:20260101T000100\nRRULE:FREQ=MINUTELY\nEND:VEVENT\n";
        let master = &parse_calendar(ics)[0];
        let starts = occurrence_starts(
            master,
            &[],
            utc(2026, 6, 10, 12, 0),
            utc(2026, 6, 10, 13, 0),
        );
        assert_eq!(starts.len(), 60);
        assert_eq!(starts[0], utc(2026, 6, 10, 12, 0));
    }

    #[test]
    fn a_frequent_zoned_series_counts_each_instant_once_across_the_skipped_hour() {
        let ics = "BEGIN:VEVENT\nUID:u\nSUMMARY:S\nDTSTART;TZID=Europe/Berlin:20260101T000000\nDTEND;TZID=Europe/Berlin:20260101T000100\nRRULE:FREQ=MINUTELY\nEND:VEVENT\n";
        let master = &parse_calendar(ics)[0];
        // 00:00Z to 09:00Z on 29 March: 540 distinct minutes, more than the cap.
        let starts = occurrence_starts(master, &[], utc(2026, 3, 29, 0, 0), utc(2026, 3, 29, 9, 0));
        assert_eq!(starts.len(), 512);
        assert!(starts.windows(2).all(|pair| pair[0] < pair[1]));
        assert_eq!(starts[511], utc(2026, 3, 29, 8, 31));
    }

    #[test]
    fn a_zoned_series_keeps_its_day_when_the_zone_skips_it_across_the_date_line() {
        // Samoa skipped Friday 30 December 2011; its 10:00 is read with the offset from
        // before the jump (-10:00), so it lands at 20:00Z inside the window.
        let ics = "BEGIN:VEVENT\nUID:u\nSUMMARY:S\nDTSTART;TZID=Pacific/Apia:20111223T100000\nDTEND;TZID=Pacific/Apia:20111223T110000\nRRULE:FREQ=WEEKLY;BYDAY=FR\nEND:VEVENT\n";
        let master = &parse_calendar(ics)[0];
        let starts = occurrence_starts(
            master,
            &[],
            utc(2011, 12, 30, 18, 0),
            utc(2011, 12, 31, 0, 0),
        );
        assert_eq!(starts, vec![utc(2011, 12, 30, 20, 0)]);
    }

    #[test]
    fn a_series_without_a_zone_stays_inside_the_half_open_window() {
        let ics = "BEGIN:VEVENT\nUID:u\nSUMMARY:S\nDTSTART:20260101T090000Z\nDTEND:20260101T093000Z\nRRULE:FREQ=DAILY\nEND:VEVENT\n";
        let master = &parse_calendar(ics)[0];
        // The window ends exactly at the 6 January occurrence and starts when the 2 January one
        // is over, so neither belongs to it.
        let starts = occurrence_starts(master, &[], utc(2026, 1, 2, 9, 30), utc(2026, 1, 6, 9, 0));
        assert_eq!(
            starts,
            vec![
                utc(2026, 1, 3, 9, 0),
                utc(2026, 1, 4, 9, 0),
                utc(2026, 1, 5, 9, 0)
            ]
        );
    }

    #[test]
    fn an_occurrence_that_runs_into_the_window_is_kept() {
        // Sunday 22:00 to Monday 06:00 in Berlin; the window is the week from Monday 00:00 there.
        let night = "BEGIN:VEVENT\nUID:u\nSUMMARY:S\nDTSTART;TZID=Europe/Berlin:20260104T220000\nDTEND;TZID=Europe/Berlin:20260105T060000\nRRULE:FREQ=WEEKLY\nEND:VEVENT\n";
        let in_utc = "BEGIN:VEVENT\nUID:u\nSUMMARY:S\nDTSTART:20260104T210000Z\nDTEND:20260105T050000Z\nRRULE:FREQ=WEEKLY\nEND:VEVENT\n";
        let (from, to) = (utc(2026, 1, 18, 23, 0), utc(2026, 1, 25, 23, 0));
        for ics in [night, in_utc] {
            let events = expand_events(parse_calendar(ics), from, to);
            let times: Vec<_> = events
                .iter()
                .map(|event| (event.start, event.end))
                .collect();
            assert_eq!(
                times,
                vec![
                    (utc(2026, 1, 18, 21, 0), utc(2026, 1, 19, 5, 0)),
                    (utc(2026, 1, 25, 21, 0), utc(2026, 1, 26, 5, 0)),
                ]
            );
        }
    }

    #[test]
    fn occurrences_from_before_the_window_do_not_use_up_the_cap() {
        // Every hour for 30 days: 719 of them still run when the week starts.
        let long = "BEGIN:VEVENT\nUID:u\nSUMMARY:S\nDTSTART:20260101T000000Z\nDTEND:20260131T000000Z\nRRULE:FREQ=HOURLY\nEND:VEVENT\n";
        let (from, to) = (utc(2026, 6, 1, 0, 0), utc(2026, 6, 8, 0, 0));
        let starts = occurrence_starts(&parse_calendar(long)[0], &[], from, to);
        assert_eq!(starts.len(), 512);
        assert_eq!(starts.iter().filter(|start| **start >= from).count(), 168);

        let short = "BEGIN:VEVENT\nUID:u\nSUMMARY:S\nDTSTART:20260601T000000Z\nDTEND:20260601T000100Z\nRRULE:FREQ=MINUTELY\nEND:VEVENT\n";
        let (from, to) = (utc(2026, 6, 10, 12, 0), utc(2026, 6, 11, 0, 0));
        let starts = occurrence_starts(&parse_calendar(short)[0], &[], from, to);
        assert_eq!(starts.len(), 512);
        assert_eq!(starts[0], from);
    }

    #[test]
    fn an_extra_date_that_runs_into_the_window_is_kept() {
        let ics = "BEGIN:VEVENT\nUID:u\nSUMMARY:S\nDTSTART:20260104T210000Z\nDTEND:20260105T050000Z\nRDATE:20260110T210000Z,20260111T210000Z\nEND:VEVENT\n";
        let events = expand_events(
            parse_calendar(ics),
            utc(2026, 1, 12, 0, 0),
            utc(2026, 1, 13, 0, 0),
        );
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].start, utc(2026, 1, 11, 21, 0));
    }

    #[test]
    fn a_start_outside_its_rule_that_runs_into_the_window_is_kept() {
        // Sunday night to Monday morning; the rule names Wednesdays.
        for start in [
            "DTSTART;TZID=Europe/Berlin:20260104T220000\nDTEND;TZID=Europe/Berlin:20260105T060000",
            "DTSTART:20260104T210000Z\nDTEND:20260105T050000Z",
        ] {
            let ics = format!(
                "BEGIN:VEVENT\nUID:u\n{start}\nRRULE:FREQ=WEEKLY;BYDAY=WE;COUNT=2\nEND:VEVENT\n"
            );
            let starts = |from, to| -> Vec<_> {
                let events = expand_events(parse_calendar(&ics), from, to);
                events.into_iter().map(|event| event.start).collect()
            };
            assert_eq!(
                starts(utc(2026, 1, 5, 0, 0), utc(2026, 1, 12, 0, 0)),
                [utc(2026, 1, 4, 21, 0), utc(2026, 1, 7, 21, 0)]
            );
            // It has ended by then, and it counted as one of the two.
            assert!(starts(utc(2026, 1, 12, 0, 0), utc(2026, 1, 19, 0, 0)).is_empty());
        }
    }

    #[test]
    fn an_all_day_series_shows_on_its_day_west_of_utc() {
        // Every Monday; the window is one day in New York, which starts at 05:00 UTC.
        let ics = "BEGIN:VEVENT\nUID:u\nSUMMARY:S\nDTSTART;VALUE=DATE:20260105\nDTEND;VALUE=DATE:20260106\nRRULE:FREQ=WEEKLY\nEND:VEVENT\n";
        let day = |day| {
            expand_events(
                parse_calendar(ics),
                utc(2026, 1, day, 5, 0),
                utc(2026, 1, day + 1, 5, 0),
            )
        };
        assert_eq!(day(19).len(), 1);
        assert_eq!(day(19)[0].start, utc(2026, 1, 19, 0, 0));
        assert!(day(20).is_empty());
    }

    #[test]
    fn a_skipped_occurrence_that_would_run_into_the_window_stays_out() {
        let ics = "BEGIN:VEVENT\nUID:u\nSUMMARY:S\nDTSTART:20260104T210000Z\nDTEND:20260105T050000Z\nRRULE:FREQ=WEEKLY\nEXDATE:20260118T210000Z\nEND:VEVENT\n";
        let events = expand_events(
            parse_calendar(ics),
            utc(2026, 1, 19, 0, 0),
            utc(2026, 1, 20, 0, 0),
        );
        assert!(events.is_empty());
    }

    #[test]
    fn a_series_keeps_a_start_just_before_a_fractional_window_end() {
        let ics = "BEGIN:VEVENT\nUID:u\nSUMMARY:S\nDTSTART:20260101T090000Z\nDTEND:20260101T093000Z\nRRULE:FREQ=DAILY\nEND:VEVENT\n";
        let master = &parse_calendar(ics)[0];
        let end = utc(2026, 1, 6, 9, 0) + Duration::milliseconds(500);
        let starts = occurrence_starts(master, &[], utc(2026, 1, 5, 12, 0), end);
        assert_eq!(starts, vec![utc(2026, 1, 6, 9, 0)]);
    }

    #[test]
    fn a_zoned_series_follows_an_offset_that_starts_and_ends_inside_the_window() {
        // Casablanca moves from +01 to +00 on 15 February 2026 and back on 22 March; the window
        // starts and ends on +01, so the +00 weeks lie only inside it.
        let ics = "BEGIN:VEVENT\nUID:u\nSUMMARY:S\nDTSTART;TZID=Africa/Casablanca:20260201T120000\nDTEND;TZID=Africa/Casablanca:20260201T130000\nRRULE:FREQ=DAILY\nEND:VEVENT\n";
        let master = &parse_calendar(ics)[0];
        let starts = occurrence_starts(master, &[], utc(2026, 2, 14, 0, 0), utc(2026, 3, 25, 0, 0));
        assert_eq!(starts.len(), 39);
        assert_eq!(starts[0], utc(2026, 2, 14, 11, 0));
        assert_eq!(starts[1], utc(2026, 2, 15, 12, 0));
        assert_eq!(starts[35], utc(2026, 3, 21, 12, 0));
        assert_eq!(starts[36], utc(2026, 3, 22, 11, 0));
    }

    fn series(rrule: &str, start_year: i32) -> ParsedEvent {
        let start = Utc.with_ymd_and_hms(start_year, 1, 1, 0, 0, 0).unwrap();
        ParsedEvent {
            rrule: Some(rrule.into()),
            start,
            end: start + chrono::Duration::seconds(1),
            exdates: Vec::new(),
            ..master_weekly()
        }
    }

    #[test]
    fn a_series_that_would_step_for_hours_before_the_window_is_cut_off() {
        let window_start = Utc.with_ymd_and_hms(2026, 1, 5, 0, 0, 0).unwrap();
        let window_end = Utc.with_ymd_and_hms(2026, 1, 19, 0, 0, 0).unwrap();
        let flood = vec![series("FREQ=SECONDLY", 1970)];
        let mut budget = ExpansionBudget {
            time_left: Elapsed::MAX,
        };
        assert!(super::expand_events(flood, window_start, window_end, &mut budget).is_empty());
    }

    #[test]
    fn rules_that_match_no_date_use_up_the_time_of_the_calendar() {
        let window_start = Utc.with_ymd_and_hms(2026, 1, 5, 0, 0, 0).unwrap();
        let window_end = Utc.with_ymd_and_hms(2026, 1, 19, 0, 0, 0).unwrap();
        let mut budget = ExpansionBudget {
            time_left: Elapsed::from_millis(20),
        };
        let february_30 = "FREQ=HOURLY;BYMONTH=2;BYMONTHDAY=30";
        // One call per event, as for the resources of a CalDAV calendar.
        for _ in 0..10_000 {
            if budget.is_spent() {
                break;
            }
            let flood = vec![series(february_30, 1970)];
            assert!(super::expand_events(flood, window_start, window_end, &mut budget).is_empty());
        }
        assert!(budget.is_spent());
        let weekly = vec![master_weekly()];
        assert!(super::expand_events(weekly, window_start, window_end, &mut budget).is_empty());
    }

    fn starts_in_2026(ics: &str) -> Vec<DateTime<Utc>> {
        let (from, to) = (utc(2026, 1, 1, 0, 0), utc(2027, 1, 1, 0, 0));
        let events = expand_events(parse_calendar(ics), from, to);
        events.into_iter().map(|event| event.start).collect()
    }

    #[test]
    fn a_timed_series_may_end_on_a_date_or_at_a_local_time() {
        // 1 October is still summer time in Berlin.
        for (start, until, hour) in [
            ("DTSTART;TZID=Europe/Berlin:20260917T100000", "20261001", 8),
            (
                "DTSTART;TZID=Europe/Berlin:20260917T100000",
                "20261001T100000",
                8,
            ),
            ("DTSTART:20260917T100000Z", "20261001", 10),
            ("DTSTART:20260917T100000Z", "20261001T100000", 10),
        ] {
            let ics = format!(
                "BEGIN:VEVENT\nUID:u\n{start}\nRRULE:FREQ=WEEKLY;UNTIL={until}\nEND:VEVENT\n"
            );
            assert_eq!(
                starts_in_2026(&ics),
                [
                    utc(2026, 9, 17, hour, 0),
                    utc(2026, 9, 24, hour, 0),
                    utc(2026, 10, 1, hour, 0)
                ],
                "{start} {until}"
            );
        }
    }

    #[test]
    fn the_start_is_the_first_meeting_also_when_its_rule_does_not_name_it() {
        // 8 January is a Thursday, and its rule names Mondays.
        let ics = |rule: &str| {
            format!(
                "BEGIN:VEVENT\nUID:u\nDTSTART;TZID=Europe/Berlin:20260108T100000\nRRULE:{rule}\nEND:VEVENT\n"
            )
        };
        let at_nine = |day| utc(2026, 1, day, 9, 0);
        assert_eq!(
            starts_in_2026(&ics("FREQ=WEEKLY;BYDAY=MO;COUNT=3")),
            [at_nine(8), at_nine(12), at_nine(19)]
        );
        assert_eq!(
            starts_in_2026(&ics("FREQ=WEEKLY;BYDAY=TH;COUNT=2")),
            [at_nine(8), at_nine(15)]
        );
        // A series cut off before its start.
        assert_eq!(
            starts_in_2026(&ics("FREQ=WEEKLY;UNTIL=20251231T000000Z")),
            [at_nine(8)]
        );
    }

    #[test]
    fn an_all_day_date_until_keeps_the_last_day() {
        let ics = concat!(
            "BEGIN:VEVENT\nUID:all-day-until\n",
            "DTSTART;VALUE=DATE:20260101\n",
            "DTEND;VALUE=DATE:20260102\n",
            "RRULE:FREQ=DAILY;UNTIL=20260103\n",
            "END:VEVENT\n",
        );
        let starts: Vec<_> = expand_events(
            parse_calendar(ics),
            utc(2026, 1, 1, 0, 0),
            utc(2026, 1, 5, 0, 0),
        )
        .iter()
        .map(|event| event.start)
        .collect();

        assert_eq!(
            starts,
            vec![
                utc(2026, 1, 1, 0, 0),
                utc(2026, 1, 2, 0, 0),
                utc(2026, 1, 3, 0, 0),
            ]
        );
    }

    #[test]
    fn long_running_real_series_still_reach_the_window() {
        let window_start = Utc.with_ymd_and_hms(2026, 1, 5, 0, 0, 0).unwrap();
        let window_end = Utc.with_ymd_and_hms(2026, 1, 6, 0, 0, 0).unwrap();
        for (rrule, start_year, expected) in [("FREQ=DAILY", 1970, 1), ("FREQ=HOURLY", 2016, 24)] {
            let expanded = expand_events(vec![series(rrule, start_year)], window_start, window_end);
            assert_eq!(expanded.len(), expected, "{rrule}");
            assert_eq!(expanded[0].start, window_start);
        }
    }
}
