use chrono::{NaiveDateTime, Offset as _, TimeZone as _, Utc};
use chrono_tz::Tz;

/// Resolve a TZID to chrono-tz, including common Windows zone names from Outlook iMIP.
pub fn resolve_tzid(tzid: &str) -> Option<Tz> {
    let trimmed = tzid.trim().trim_matches('"');
    if trimmed.is_empty() {
        return None;
    }
    if let Ok(tz) = trimmed.parse::<Tz>() {
        return Some(tz);
    }
    windows_to_iana(trimmed)
        .and_then(|iana| iana.parse().ok())
        .or_else(|| zone_at_the_end(trimmed))
}

/// The zone of a path such as `/freeassociation.sourceforge.net/Europe/Berlin`: RFC 5545 3.2.19
/// starts a globally unique id with a slash, and programs put the usual name at its end.
fn zone_at_the_end(path: &str) -> Option<Tz> {
    let mut rest = path.strip_prefix('/')?;
    while let Some((_, name)) = rest.split_once('/') {
        if let Ok(tz) = name.parse() {
            return Some(tz);
        }
        rest = name;
    }
    None
}

/// Windows zone names, as Outlook writes them, and the place CLDR gives for each.
const WINDOWS_ZONES: &[(&str, &str)] = &[
    ("W. Europe Standard Time", "Europe/Berlin"),
    ("Central European Standard Time", "Europe/Warsaw"),
    ("Romance Standard Time", "Europe/Paris"),
    ("GMT Standard Time", "Europe/London"),
    ("Israel Standard Time", "Asia/Jerusalem"),
    ("West Bank Standard Time", "Asia/Hebron"),
    ("Egypt Standard Time", "Africa/Cairo"),
    ("Morocco Standard Time", "Africa/Casablanca"),
    ("Libya Standard Time", "Africa/Tripoli"),
    ("Namibia Standard Time", "Africa/Windhoek"),
    ("Sudan Standard Time", "Africa/Khartoum"),
    ("Belarus Standard Time", "Europe/Minsk"),
    ("Caucasus Standard Time", "Asia/Yerevan"),
    ("Azerbaijan Standard Time", "Asia/Baku"),
    ("Georgian Standard Time", "Asia/Tbilisi"),
    ("Azores Standard Time", "Atlantic/Azores"),
    ("UTC", "UTC"),
    ("Coordinated Universal Time", "UTC"),
    ("UTC-11", "Etc/GMT+11"),
    ("UTC-09", "Etc/GMT+9"),
    ("UTC-08", "Etc/GMT+8"),
    ("UTC-02", "Etc/GMT+2"),
    ("UTC+12", "Etc/GMT-12"),
    ("UTC+13", "Etc/GMT-13"),
    ("Aleutian Standard Time", "America/Adak"),
    ("Yukon Standard Time", "America/Whitehorse"),
    ("Pacific Standard Time", "America/Los_Angeles"),
    ("Mountain Standard Time", "America/Denver"),
    ("Central Standard Time", "America/Chicago"),
    ("Eastern Standard Time", "America/New_York"),
    ("Cuba Standard Time", "America/Havana"),
    ("Haiti Standard Time", "America/Port-au-Prince"),
    ("Venezuela Standard Time", "America/Caracas"),
    ("SA Western Standard Time", "America/La_Paz"),
    ("SA Eastern Standard Time", "America/Cayenne"),
    ("Paraguay Standard Time", "America/Asuncion"),
    ("Montevideo Standard Time", "America/Montevideo"),
    ("Easter Island Standard Time", "Pacific/Easter"),
    ("Tokyo Standard Time", "Asia/Tokyo"),
    ("China Standard Time", "Asia/Shanghai"),
    ("Myanmar Standard Time", "Asia/Yangon"),
    ("Ulaanbaatar Standard Time", "Asia/Ulaanbaatar"),
    ("AUS Eastern Standard Time", "Australia/Sydney"),
    ("Lord Howe Standard Time", "Australia/Lord_Howe"),
    ("Bougainville Standard Time", "Pacific/Bougainville"),
    ("Norfolk Standard Time", "Pacific/Norfolk"),
    ("West Pacific Standard Time", "Pacific/Port_Moresby"),
    ("New Zealand Standard Time", "Pacific/Auckland"),
    ("Fiji Standard Time", "Pacific/Fiji"),
    ("Chatham Islands Standard Time", "Pacific/Chatham"),
    ("Tonga Standard Time", "Pacific/Tongatapu"),
    ("Samoa Standard Time", "Pacific/Apia"),
    ("Line Islands Standard Time", "Pacific/Kiritimati"),
    ("Marquesas Standard Time", "Pacific/Marquesas"),
    ("Russian Standard Time", "Europe/Moscow"),
    ("India Standard Time", "Asia/Kolkata"),
    ("Dateline Standard Time", "Etc/GMT+12"),
    ("Hawaiian Standard Time", "Pacific/Honolulu"),
    ("Alaskan Standard Time", "America/Anchorage"),
    ("Pacific Standard Time (Mexico)", "America/Tijuana"),
    ("US Mountain Standard Time", "America/Phoenix"),
    ("Mountain Standard Time (Mexico)", "America/Mazatlan"),
    ("Central America Standard Time", "America/Guatemala"),
    ("Central Standard Time (Mexico)", "America/Mexico_City"),
    ("Canada Central Standard Time", "America/Regina"),
    ("SA Pacific Standard Time", "America/Bogota"),
    ("Eastern Standard Time (Mexico)", "America/Cancun"),
    ("US Eastern Standard Time", "America/Indiana/Indianapolis"),
    ("Atlantic Standard Time", "America/Halifax"),
    ("Central Brazilian Standard Time", "America/Cuiaba"),
    ("Pacific SA Standard Time", "America/Santiago"),
    ("Newfoundland Standard Time", "America/St_Johns"),
    ("E. South America Standard Time", "America/Sao_Paulo"),
    ("Argentina Standard Time", "America/Argentina/Buenos_Aires"),
    ("Greenland Standard Time", "America/Nuuk"),
    ("Cape Verde Standard Time", "Atlantic/Cape_Verde"),
    ("Greenwich Standard Time", "Atlantic/Reykjavik"),
    ("Central Europe Standard Time", "Europe/Budapest"),
    ("W. Central Africa Standard Time", "Africa/Lagos"),
    ("GTB Standard Time", "Europe/Bucharest"),
    ("Middle East Standard Time", "Asia/Beirut"),
    ("E. Europe Standard Time", "Europe/Chisinau"),
    ("Syria Standard Time", "Asia/Damascus"),
    ("South Africa Standard Time", "Africa/Johannesburg"),
    ("FLE Standard Time", "Europe/Kiev"),
    ("Jordan Standard Time", "Asia/Amman"),
    ("Arabic Standard Time", "Asia/Baghdad"),
    ("Turkey Standard Time", "Europe/Istanbul"),
    ("Arab Standard Time", "Asia/Riyadh"),
    ("E. Africa Standard Time", "Africa/Nairobi"),
    ("Iran Standard Time", "Asia/Tehran"),
    ("Arabian Standard Time", "Asia/Dubai"),
    ("Mauritius Standard Time", "Indian/Mauritius"),
    ("Afghanistan Standard Time", "Asia/Kabul"),
    ("West Asia Standard Time", "Asia/Tashkent"),
    ("Ekaterinburg Standard Time", "Asia/Yekaterinburg"),
    ("Pakistan Standard Time", "Asia/Karachi"),
    ("Sri Lanka Standard Time", "Asia/Colombo"),
    ("Nepal Standard Time", "Asia/Kathmandu"),
    ("Central Asia Standard Time", "Asia/Bishkek"),
    ("Bangladesh Standard Time", "Asia/Dhaka"),
    ("SE Asia Standard Time", "Asia/Bangkok"),
    ("N. Central Asia Standard Time", "Asia/Novosibirsk"),
    ("North Asia Standard Time", "Asia/Krasnoyarsk"),
    ("North Asia East Standard Time", "Asia/Irkutsk"),
    ("Singapore Standard Time", "Asia/Singapore"),
    ("W. Australia Standard Time", "Australia/Perth"),
    ("Taipei Standard Time", "Asia/Taipei"),
    ("Korea Standard Time", "Asia/Seoul"),
    ("Yakutsk Standard Time", "Asia/Yakutsk"),
    ("Cen. Australia Standard Time", "Australia/Adelaide"),
    ("AUS Central Standard Time", "Australia/Darwin"),
    ("E. Australia Standard Time", "Australia/Brisbane"),
    ("Tasmania Standard Time", "Australia/Hobart"),
    ("Vladivostok Standard Time", "Asia/Vladivostok"),
];

fn windows_to_iana(name: &str) -> Option<&'static str> {
    WINDOWS_ZONES
        .iter()
        .find(|(windows, _)| *windows == name)
        .map(|(_, iana)| *iana)
}

/// A zone a meeting can be written in.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TimeZoneChoice {
    /// The Windows name, which the calendar service takes.
    pub name: &'static str,
    pub zone: Tz,
}

impl TimeZoneChoice {
    /// Like the list in Teams, with one place: "(UTC+01:00) Berlin".
    pub fn label(&self) -> String {
        zone_label(self.zone)
    }

    /// The label with the offset the zone has at `moment`, in summer another one than in the list.
    pub fn label_at(&self, moment: NaiveDateTime) -> String {
        let offset = self.zone.offset_from_local_datetime(&moment).earliest();
        let seconds = offset.map_or_else(
            || standard_offset(self.zone),
            |offset| offset.fix().local_minus_utc(),
        );
        label_with_offset(self.zone, seconds)
    }
}

/// The zones from west to east, each place once.
pub fn time_zone_choices() -> Vec<TimeZoneChoice> {
    let mut choices: Vec<TimeZoneChoice> = WINDOWS_ZONES
        .iter()
        .filter(|(name, _)| *name != "Coordinated Universal Time")
        .filter_map(|(name, iana)| {
            Some(TimeZoneChoice {
                name,
                zone: iana.parse().ok()?,
            })
        })
        .collect();
    choices.sort_by_key(|choice| (standard_offset(choice.zone), choice.zone.name()));
    choices
}

/// The label of the zone the computer is set to.
pub fn computer_zone_label() -> Option<String> {
    let name = iana_time_zone::get_timezone().ok()?;
    resolve_tzid(&name).map(zone_label)
}

/// Short abbreviation for a zone at `moment` (e.g. "EST", "CEST", "JST", or "-03").
pub fn zone_short_name(zone: Tz, moment: chrono::DateTime<Utc>) -> String {
    let short = moment.with_timezone(&zone).format("%Z").to_string();
    if !short.is_empty() {
        return short;
    }
    let seconds = moment.with_timezone(&zone).offset().fix().local_minus_utc();
    let minutes = seconds / 60;
    let sign = if minutes < 0 { '-' } else { '+' };
    let (hours, rest) = (minutes.abs() / 60, minutes.abs() % 60);
    if rest == 0 {
        format!("UTC{sign}{hours}")
    } else {
        format!("UTC{sign}{hours}:{rest:02}")
    }
}

/// Short abbreviation for the computer's current time zone at `moment`.
pub fn computer_zone_short_name(moment: chrono::DateTime<Utc>) -> String {
    if let Ok(name) = iana_time_zone::get_timezone()
        && let Some(tz) = resolve_tzid(&name)
    {
        return zone_short_name(tz, moment);
    }
    let local = moment.with_timezone(&chrono::Local);
    let short = local.format("%Z").to_string();
    if !short.is_empty() {
        short
    } else {
        local.format("%:z").to_string()
    }
}

/// Seconds east of UTC without daylight saving time.
fn standard_offset(zone: Tz) -> i32 {
    [1, 7]
        .into_iter()
        .filter_map(|month| Utc.with_ymd_and_hms(2026, month, 1, 0, 0, 0).single())
        .map(|moment| {
            let offset = zone.offset_from_utc_datetime(&moment.naive_utc());
            offset.fix().local_minus_utc()
        })
        .min()
        .unwrap_or_default()
}

fn zone_label(zone: Tz) -> String {
    label_with_offset(zone, standard_offset(zone))
}

fn label_with_offset(zone: Tz, seconds: i32) -> String {
    let place = zone.name().rsplit('/').next().unwrap_or_default();
    let minutes = seconds / 60;
    let sign = if minutes < 0 { '-' } else { '+' };
    let (hours, rest) = (minutes.abs() / 60, minutes.abs() % 60);
    let offset = format!("(UTC{sign}{hours:02}:{rest:02})");
    if place == "UTC" || place.starts_with("GMT") {
        return offset;
    }
    format!("{offset} {}", place.replace('_', " "))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn maps_windows_w_europe() {
        assert_eq!(
            resolve_tzid("W. Europe Standard Time"),
            Some(chrono_tz::Europe::Berlin)
        );
    }

    #[test]
    fn every_zone_of_the_table_is_known_and_listed_from_west_to_east() {
        for (name, iana) in WINDOWS_ZONES {
            assert!(resolve_tzid(name).is_some(), "{name}: {iana}");
        }
        let labels: Vec<String> = time_zone_choices()
            .iter()
            .map(TimeZoneChoice::label)
            .collect();
        let place = |label: &str| {
            labels
                .iter()
                .position(|listed| listed == label)
                .expect(label)
        };
        assert!(place("(UTC-08:00) Los Angeles") < place("(UTC-05:00) New York"));
        assert!(place("(UTC+01:00) Berlin") < place("(UTC+05:45) Kathmandu"));
        assert!(place("(UTC+05:45) Kathmandu") < place("(UTC+12:00) Auckland"));
        let mut once = labels.clone();
        once.sort();
        once.dedup();
        assert_eq!(once.len(), labels.len());
    }

    #[test]
    fn a_label_beside_a_date_has_the_offset_of_that_day() {
        let berlin = TimeZoneChoice {
            name: "W. Europe Standard Time",
            zone: chrono_tz::Europe::Berlin,
        };
        let label = |month| {
            let day = chrono::NaiveDate::from_ymd_opt(2026, month, 15).unwrap();
            berlin.label_at(day.and_hms_opt(14, 0, 0).unwrap())
        };
        assert_eq!(label(1), "(UTC+01:00) Berlin");
        assert_eq!(label(7), "(UTC+02:00) Berlin");
    }

    #[test]
    fn a_path_ends_with_its_zone() {
        for (tzid, zone) in [
            (
                "/freeassociation.sourceforge.net/Europe/Berlin",
                "Europe/Berlin",
            ),
            (
                "/mozilla.org/20050126_1/America/Argentina/Buenos_Aires",
                "America/Argentina/Buenos_Aires",
            ),
        ] {
            assert_eq!(resolve_tzid(tzid).map(|tz| tz.name()), Some(zone));
        }
        for unknown in [
            "/example.org/Customized Time Zone",
            "Customized Time Zone",
            "(UTC+01:00) Amsterdam, Berlin, Bern, Rome, Stockholm, Vienna",
        ] {
            assert_eq!(resolve_tzid(unknown), None);
        }
    }

    #[test]
    fn parses_iana() {
        assert_eq!(
            resolve_tzid("Europe/Zurich"),
            Some(chrono_tz::Europe::Zurich)
        );
    }

    #[test]
    fn maps_israel_and_additional_windows_zones() {
        assert_eq!(
            resolve_tzid("Israel Standard Time"),
            Some(chrono_tz::Asia::Jerusalem)
        );
        assert_eq!(
            resolve_tzid("Egypt Standard Time"),
            Some(chrono_tz::Africa::Cairo)
        );
        assert_eq!(
            resolve_tzid("Fiji Standard Time"),
            Some(chrono_tz::Pacific::Fiji)
        );
        assert_eq!(resolve_tzid("UTC+12"), Some(chrono_tz::Etc::GMTMinus12));
        assert_eq!(resolve_tzid("UTC-08"), Some(chrono_tz::Etc::GMTPlus8));
    }

    #[test]
    fn the_short_name_follows_daylight_saving_time() {
        let winter = Utc.with_ymd_and_hms(2026, 1, 15, 12, 0, 0).unwrap();
        let summer = Utc.with_ymd_and_hms(2026, 7, 15, 12, 0, 0).unwrap();
        assert_eq!(zone_short_name(chrono_tz::Europe::Berlin, winter), "CET");
        assert_eq!(zone_short_name(chrono_tz::Europe::Berlin, summer), "CEST");
        assert_eq!(zone_short_name(chrono_tz::Asia::Tokyo, winter), "JST");
    }
}
