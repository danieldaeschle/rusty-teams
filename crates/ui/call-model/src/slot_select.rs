//! Picking a time block on the calendar's hour grid by dragging over empty slots.
//!
//! The grid snaps to its time scale (15, 30 or 60 minutes); a selection stays in one
//! day because the meeting form has a single date. See ADR 0023.

use app_base::format::clock_label;
use chrono::{Duration, NaiveDate, NaiveTime, TimeZone};

use crate::week_grid::MINUTES_PER_DAY;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SlotSelection {
    pub date: NaiveDate,
    /// Minutes after midnight on the grid's wall clock, snapped to the grid step.
    pub start_minute: i64,
    /// Exclusive end; at most a whole day (24:00).
    pub end_minute: i64,
}

/// What the meeting form gets from a picked block, in the zone's wall clock.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FormTimes {
    pub date: NaiveDate,
    pub start: NaiveTime,
    pub end: NaiveTime,
}

impl FormTimes {
    /// "10:00 - 11:30" on the regional clock.
    pub fn label(&self) -> String {
        format!("{} - {}", clock_label(&self.start), clock_label(&self.end))
    }
}

impl SlotSelection {
    /// The block from where the press started to where the pointer is now.
    pub fn between(date: NaiveDate, anchor: i64, current: i64, step: i64) -> Self {
        let (start_minute, end_minute) = span_between(anchor, current, step);
        SlotSelection {
            date,
            start_minute,
            end_minute,
        }
    }

    /// A meeting of `length` minutes from `minute`, cut at the end of the day.
    pub fn starting_at(date: NaiveDate, minute: i64, length: i64) -> Self {
        SlotSelection {
            date,
            start_minute: minute,
            end_minute: (minute + length.max(1)).min(MINUTES_PER_DAY),
        }
    }

    pub fn contains(&self, date: NaiveDate, minute: i64) -> bool {
        self.date == date && (self.start_minute..self.end_minute).contains(&minute)
    }

    /// Whether the block still belongs on a grid showing `dates` at `step` minutes;
    /// a block from another range or another time scale is dropped.
    pub fn fits(&self, dates: &[NaiveDate], step: i64) -> bool {
        let step = step.max(1);
        dates.contains(&self.date)
            && self.start_minute % step == 0
            && (self.end_minute - self.start_minute) % step == 0
    }

    /// Date, start and end for the meeting form.
    ///
    /// The rows are the wall clock on every date (`week_grid::week_days`), so a block's
    /// minutes are its times. On the day the clock goes forward, a time in the skipped
    /// hour does not exist in `zone`: it moves to when the clock resumes, and a block
    /// that would be left without time keeps its length from there. A block that runs to
    /// midnight ends at 23:59, since the form keeps start and end on one date. Where the
    /// switch skips the rest of the evening, the day ends at the last minute before it.
    pub fn form_times<Tz: TimeZone + Copy>(&self, zone: Tz) -> FormTimes {
        let day_end = day_end(self.date, zone);
        let length = (self.end_minute - self.start_minute).max(1);
        let mut start = existing_minute(self.date, self.start_minute, day_end, zone);
        let mut end = existing_minute(self.date, self.end_minute, day_end, zone);
        if end <= start {
            end = (start + length).min(day_end);
        }
        if start >= day_end {
            start = (day_end - length).max(0);
        }
        let time = |minute: i64| {
            let minute = minute.clamp(0, MINUTES_PER_DAY - 1);
            NaiveTime::from_hms_opt((minute / 60) as u32, (minute % 60) as u32, 0)
                .unwrap_or_default()
        };
        FormTimes {
            date: self.date,
            start: time(start),
            end: time(if end >= day_end { day_end - 1 } else { end }),
        }
    }
}

/// `minute` on `date`, or the minute the clock resumes when a daylight saving switch skips
/// it: never later, so a shortened end does not pass the end that was picked. `day_end` when
/// the clock resumes on the next date.
fn existing_minute<Tz: TimeZone>(date: NaiveDate, minute: i64, day_end: i64, zone: Tz) -> i64 {
    (minute..day_end)
        .find(|&later| exists(date, later, &zone))
        .unwrap_or(day_end)
}

/// The minute after the last one `date` has in `zone`: midnight, except when a switch skips the
/// end of the evening. A date the switch skips whole has none and counts as a full day.
fn day_end<Tz: TimeZone>(date: NaiveDate, zone: Tz) -> i64 {
    (0..MINUTES_PER_DAY)
        .rev()
        .find(|&minute| exists(date, minute, &zone))
        .map_or(MINUTES_PER_DAY, |last| last + 1)
}

fn exists<Tz: TimeZone>(date: NaiveDate, minute: i64, zone: &Tz) -> bool {
    zone.from_local_datetime(&(date.and_time(NaiveTime::MIN) + Duration::minutes(minute)))
        .earliest()
        .is_some()
}

/// The grid step a pixel offset inside a day column falls in, as its starting minute.
pub fn minute_at(y: f32, hour_height: f32, step: i64) -> i64 {
    let step = step.max(1);
    if hour_height <= 0. {
        return 0;
    }
    let minute = (y / hour_height * 60.).floor() as i64;
    (minute.div_euclid(step) * step).clamp(0, MINUTES_PER_DAY - step)
}

/// Where a dragged meeting lands: on the day under the pointer, whole grid steps of vertical travel
/// away from `origin` (a meeting off the grid keeps its offset) and never past midnight. `None`
/// without a day under the pointer.
pub fn drop_slot(
    column: Option<NaiveDate>,
    origin: i64,
    duration: i64,
    travel: f32,
    hour_height: f32,
    step: i64,
) -> Option<(NaiveDate, i64)> {
    let step = step.max(1);
    let steps = whole_steps(travel, hour_height, step);
    let earliest = -(origin / step);
    let latest = ((MINUTES_PER_DAY - 1 - duration - origin) / step).max(0);
    Some((column?, origin + steps.clamp(earliest, latest) * step))
}

/// Steps like `drop_slot`; at least one step long and never past midnight.
pub fn resized_duration(
    origin: i64,
    duration: i64,
    travel: f32,
    hour_height: f32,
    step: i64,
) -> i64 {
    let step = step.max(1);
    let earliest = -((duration - step).max(0) / step);
    let latest = ((MINUTES_PER_DAY - 1 - duration - origin) / step).max(0);
    duration + whole_steps(travel, hour_height, step).clamp(earliest, latest) * step
}

fn whole_steps(travel: f32, hour_height: f32, step: i64) -> i64 {
    (travel / hour_height * 60. / step as f32).round() as i64
}

/// Both grid steps and everything between them, whichever way the pointer moved.
fn span_between(anchor: i64, current: i64, step: i64) -> (i64, i64) {
    let step = step.max(1);
    (
        anchor.min(current),
        (anchor.max(current) + step).min(MINUTES_PER_DAY),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    const HOUR: f32 = 48.;

    fn day() -> NaiveDate {
        NaiveDate::from_ymd_opt(2026, 11, 24).unwrap()
    }

    fn time(hour: u32, minute: u32) -> NaiveTime {
        NaiveTime::from_hms_opt(hour, minute, 0).unwrap()
    }

    #[test]
    fn a_press_snaps_to_the_grid_step_it_lands_in() {
        // 10:40 on a 48px-per-hour grid.
        let y = 10. * HOUR + 40. / 60. * HOUR;
        assert_eq!(minute_at(y, HOUR, 15), 10 * 60 + 30);
        assert_eq!(minute_at(y, HOUR, 30), 10 * 60 + 30);
        assert_eq!(minute_at(y, HOUR, 60), 10 * 60);
    }

    #[test]
    fn presses_outside_the_column_stay_within_the_day() {
        assert_eq!(minute_at(-20., HOUR, 30), 0);
        assert_eq!(minute_at(25. * HOUR, HOUR, 30), 23 * 60 + 30);
        assert_eq!(minute_at(25. * HOUR, HOUR, 15), 23 * 60 + 45);
    }

    #[test]
    fn a_grid_without_height_or_step_does_not_panic() {
        assert_eq!(minute_at(300., 0., 30), 0);
        assert_eq!(minute_at(10. * HOUR, HOUR, 0), 600);
        assert_eq!(span_between(600, 600, 0), (600, 601));
    }

    #[test]
    fn dragging_down_or_up_selects_the_same_block() {
        let down = SlotSelection::between(day(), 600, 630, 30);
        let up = SlotSelection::between(day(), 630, 600, 30);
        assert_eq!(down, up);
        assert_eq!((down.start_minute, down.end_minute), (600, 660));
    }

    #[test]
    fn a_click_selects_one_step() {
        assert_eq!(span_between(600, 600, 15), (600, 615));
        assert_eq!(span_between(600, 600, 60), (600, 660));
    }

    #[test]
    fn an_hour_and_a_half_gives_the_form_its_times() {
        let selection = SlotSelection::between(day(), 600, 660, 30);
        let form = selection.form_times(chrono::Utc);
        assert_eq!(
            form,
            FormTimes {
                date: day(),
                start: time(10, 0),
                end: time(11, 30),
            }
        );
        assert_eq!(form.label(), "10:00 - 11:30");
        app_base::format::set_date_locale(Some("en-US"));
        assert_eq!(form.label(), "10:00 AM - 11:30 AM");
        app_base::format::set_date_locale(Some("ko-KR"));
        assert_eq!(form.label(), "오전 10:00 - 오전 11:30");
        app_base::format::set_date_locale(None);
    }

    #[test]
    fn a_block_to_midnight_ends_at_23_59_in_the_form_and_the_label() {
        let selection = SlotSelection::between(day(), 23 * 60, 23 * 60 + 30, 30);
        assert_eq!(selection.end_minute, MINUTES_PER_DAY);
        let form = selection.form_times(chrono::Utc);
        assert_eq!(form.end, time(23, 59));
        assert_eq!(form.label(), "23:00 - 23:59");
    }

    #[test]
    fn across_a_dst_switch_a_row_gives_its_own_time() {
        // Winter today, a summer date shown: the 10:00 row holds the 10:00 meetings
        // (`week_grid::week_days`), so a block dragged in it is a 10:00 meeting.
        let rome = chrono_tz::Europe::Rome;
        let summer = NaiveDate::from_ymd_opt(2027, 4, 5).unwrap();
        let meeting = chatsvc::CalendarEvent {
            start: summer
                .and_time(time(10, 0))
                .and_local_timezone(rome)
                .unwrap()
                .to_utc(),
            end: summer
                .and_time(time(11, 0))
                .and_local_timezone(rome)
                .unwrap()
                .to_utc(),
            ..Default::default()
        };
        let block = crate::week_grid::week_days(&[meeting], &[summer], rome)[0].blocks[0];
        let selection = SlotSelection::between(summer, block.start_minute, block.start_minute, 30);
        let form = selection.form_times(rome);
        assert_eq!(
            (form.date, form.start, form.end),
            (summer, time(10, 0), time(10, 30))
        );
    }

    #[test]
    fn a_block_in_the_hour_a_switch_skips_starts_when_the_clock_resumes() {
        // Rome goes from 02:00 to 03:00 on 28 March 2027: 02:00 to 02:59 do not exist.
        let rome = chrono_tz::Europe::Rome;
        let switch = NaiveDate::from_ymd_opt(2027, 3, 28).unwrap();
        let form = |start: i64, end: i64| {
            let form = SlotSelection::between(switch, start, end - 30, 30).form_times(rome);
            (form.start, form.end)
        };
        // Inside the skipped hour: it starts at 03:00 and keeps its half hour.
        assert_eq!(form(120, 150), (time(3, 0), time(3, 30)));
        // Ending inside it: it ends at 03:00.
        assert_eq!(form(90, 150), (time(1, 30), time(3, 0)));
        // From inside it to later: only the start moves.
        assert_eq!(form(150, 240), (time(3, 0), time(4, 0)));
        assert_eq!(form(600, 660), (time(10, 0), time(11, 0)));
        // An end ten minutes early, as Outlook's shortening makes it, inside the skipped hour:
        // it ends when the clock resumes, the end that was picked, and never after.
        let shortened = SlotSelection {
            date: switch,
            start_minute: 90,
            end_minute: 170,
        }
        .form_times(rome);
        assert_eq!((shortened.start, shortened.end), (time(1, 30), time(3, 0)));
        // A day without a switch keeps every time.
        let day = NaiveDate::from_ymd_opt(2027, 3, 21).unwrap();
        let plain = SlotSelection::between(day, 120, 120, 30).form_times(rome);
        assert_eq!((plain.start, plain.end), (time(2, 0), time(2, 30)));
    }

    #[test]
    fn a_block_in_an_evening_a_switch_skips_ends_before_it() {
        // Nuuk goes from 23:00 on 28 March 2026 to midnight: 23:00 to 23:59 do not exist.
        let nuuk = chrono_tz::America::Nuuk;
        let switch = NaiveDate::from_ymd_opt(2026, 3, 28).unwrap();
        let form = |start: i64, end: i64| {
            let form = SlotSelection::between(switch, start, end - 30, 30).form_times(nuuk);
            (form.start, form.end)
        };
        assert_eq!(form(23 * 60, 23 * 60 + 30), (time(22, 30), time(22, 59)));
        assert_eq!(form(22 * 60, 23 * 60 + 30), (time(22, 0), time(22, 59)));
        assert_eq!(form(22 * 60, 22 * 60 + 30), (time(22, 0), time(22, 30)));
    }

    #[test]
    fn a_double_click_meeting_has_the_default_length_from_its_slot() {
        // 13:45 on a 15-minute grid, inside or outside a picked block alike.
        let meeting = SlotSelection::starting_at(day(), 13 * 60 + 45, 30);
        let form = meeting.form_times(chrono::Utc);
        assert_eq!((form.start, form.end), (time(13, 45), time(14, 15)));
        // On an hour grid the meeting is still half an hour.
        let hourly = SlotSelection::starting_at(day(), 13 * 60, 30);
        assert_eq!(hourly.form_times(chrono::Utc).end, time(13, 30));
        // At the end of the day it stops at midnight, which the form shows as 23:59.
        let late = SlotSelection::starting_at(day(), 23 * 60 + 45, 30);
        assert_eq!(late.end_minute, MINUTES_PER_DAY);
        assert_eq!(late.form_times(chrono::Utc).end, time(23, 59));
    }

    #[test]
    fn a_dragged_meeting_moves_by_whole_steps_of_pointer_travel() {
        let next = day().succ_opt().unwrap();
        let at = |hours: f32| hours * HOUR;
        // column, origin, duration, travel, expected; half-hour steps.
        let cases = [
            // A meeting off the grid keeps its offset.
            (Some(day()), 615, 30, at(0.5), Some((day(), 645))),
            (Some(day()), 615, 30, at(-1.), Some((day(), 555))),
            // A jiggle across a step line does not move it.
            (Some(day()), 600, 30, 5., Some((day(), 600))),
            (Some(day()), 600, 30, -5., Some((day(), 600))),
            (Some(day()), 1380, 30, at(3.), Some((day(), 1380))),
            (Some(day()), 1335, 30, at(3.), Some((day(), 1395))),
            (Some(day()), 45, 30, at(-3.), Some((day(), 15))),
            (Some(next), 615, 30, 3., Some((next, 615))),
            (None, 615, 30, at(1.), None),
        ];
        for (column, origin, duration, travel, expected) in cases {
            let landed = drop_slot(column, origin, duration, travel, HOUR, 30);
            assert_eq!(landed, expected, "{origin} + {travel}px");
        }
    }

    #[test]
    fn a_dragged_end_stays_between_one_step_and_midnight() {
        let at = |hours: f32| hours * HOUR;
        // origin, duration, travel, expected; half-hour steps.
        let cases = [
            (600, 60, at(1.), 120),
            (600, 60, 5., 60),
            // A meeting off the grid keeps its offset.
            (600, 45, at(0.5), 75),
            (600, 60, at(-3.), 30),
            (600, 45, at(-3.), 45),
            // Shorter than a step: it can grow, not shrink.
            (600, 15, at(-1.), 15),
            (1320, 60, at(3.), 90),
            (1410, 0, 0., 0),
            (600, 0, 5., 0),
        ];
        for (origin, duration, travel, expected) in cases {
            let length = resized_duration(origin, duration, travel, HOUR, 30);
            assert_eq!(length, expected, "{origin} + {duration} + {travel}px");
        }
    }

    #[test]
    fn contains_checks_day_and_minute() {
        let selection = SlotSelection::between(day(), 600, 660, 30);
        assert!(selection.contains(day(), 600));
        assert!(selection.contains(day(), 689));
        assert!(!selection.contains(day(), 690));
        assert!(!selection.contains(day().succ_opt().unwrap(), 620));
    }

    #[test]
    fn a_block_leaves_with_its_range_or_its_time_scale() {
        let selection = SlotSelection::between(day(), 615, 615, 15);
        let shown = [day()];
        assert!(selection.fits(&shown, 15));
        assert!(!selection.fits(&shown, 30));
        assert!(!selection.fits(&[day().succ_opt().unwrap()], 15));
        // A half-hour block still lines up on a 15-minute grid.
        assert!(SlotSelection::between(day(), 600, 630, 30).fits(&shown, 15));
    }
}
