use chrono::{DateTime, Duration, NaiveDate, NaiveTime, TimeZone, Utc};

use super::CalendarEvent;
use crate::ical::resolve_tzid;

/// The date that `midnight`, the start or the end of an all-day `event`, stands for.
///
/// Google, iCalendar and Graph dates are read as midnight UTC. The Teams calendar sends the
/// midnight of the zone the event was written in: 11:00 UTC is Monday in American Samoa
/// (UTC-11) and already Tuesday in Auckland (UTC+13), so a zone where it is midnight decides.
pub fn all_day_date(
    event: &CalendarEvent,
    midnight: DateTime<Utc>,
    computer_zone: &impl TimeZone,
) -> NaiveDate {
    let event_zone = || event.time_zone.as_deref().and_then(resolve_tzid);
    date_at_midnight(midnight, &Utc)
        .or_else(|| date_at_midnight(midnight, &event_zone()?))
        .or_else(|| date_at_midnight(midnight, computer_zone))
        .unwrap_or_else(|| nearest_utc_date(midnight))
}

fn date_at_midnight(time: DateTime<Utc>, zone: &impl TimeZone) -> Option<NaiveDate> {
    let local = time.with_timezone(zone).naive_local();
    (local.time() == NaiveTime::MIN).then(|| local.date())
}

/// Right for the midnights of every zone from UTC-11 to UTC+12.
fn nearest_utc_date(midnight: DateTime<Utc>) -> NaiveDate {
    (midnight + Duration::hours(12)).date_naive()
}

#[cfg(test)]
mod tests {
    use chrono_tz::Tz;

    use super::*;

    fn christmas() -> NaiveDate {
        NaiveDate::from_ymd_opt(2026, 12, 25).unwrap()
    }

    fn midnight_in(zone: Tz) -> DateTime<Utc> {
        zone.from_local_datetime(&christmas().and_time(NaiveTime::MIN))
            .unwrap()
            .to_utc()
    }

    fn written_in(zone: Option<&str>) -> CalendarEvent {
        CalendarEvent {
            all_day: true,
            time_zone: zone.map(str::to_owned),
            ..Default::default()
        }
    }

    #[test]
    fn a_midnight_utc_is_its_own_date_on_every_computer() {
        for computer in [Tz::Pacific__Pago_Pago, Tz::UTC, Tz::Pacific__Kiritimati] {
            for written in [None, Some("New Zealand Standard Time"), Some("UTC")] {
                let date = all_day_date(&written_in(written), midnight_in(Tz::UTC), &computer);
                assert_eq!(date, christmas(), "{computer} {written:?}");
            }
        }
    }

    #[test]
    fn the_zone_of_the_event_decides_before_the_zone_of_the_computer() {
        for (written, zone) in [
            ("New Zealand Standard Time", Tz::Pacific__Auckland),
            ("Line Islands Standard Time", Tz::Pacific__Kiritimati),
            ("Pacific/Pago_Pago", Tz::Pacific__Pago_Pago),
            ("Pacific/Honolulu", Tz::Pacific__Honolulu),
        ] {
            for computer in [
                Tz::Pacific__Pago_Pago,
                Tz::Europe__Berlin,
                Tz::Pacific__Auckland,
            ] {
                let date = all_day_date(&written_in(Some(written)), midnight_in(zone), &computer);
                assert_eq!(date, christmas(), "{written} on a computer in {computer}");
            }
        }
    }

    #[test]
    fn without_a_known_zone_the_computers_zone_or_the_nearest_date_decides() {
        for written in [None, Some("UTC"), Some("Customized Time Zone")] {
            let date = |zone, computer: Tz| {
                all_day_date(&written_in(written), midnight_in(zone), &computer)
            };
            assert_eq!(
                date(Tz::Pacific__Auckland, Tz::Pacific__Auckland),
                christmas()
            );
            for zone in [
                Tz::Pacific__Pago_Pago,
                Tz::America__Los_Angeles,
                Tz::Asia__Tokyo,
                Tz::Pacific__Fiji,
            ] {
                assert_eq!(date(zone, Tz::Europe__Berlin), christmas(), "{zone}");
            }
        }
    }

    #[test]
    fn a_day_whose_midnight_the_clocks_skip_keeps_its_date() {
        let cairo = Tz::Africa__Cairo;
        let day = NaiveDate::from_ymd_opt(2026, 4, 24).unwrap();
        let first_moment = cairo
            .from_local_datetime(&day.and_hms_opt(1, 0, 0).unwrap())
            .unwrap()
            .to_utc();
        let event = written_in(Some("Egypt Standard Time"));
        assert_eq!(all_day_date(&event, first_moment, &cairo), day);
    }
}
