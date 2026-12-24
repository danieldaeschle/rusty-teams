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
    windows_to_iana(trimmed).and_then(|iana| iana.parse().ok())
}

fn windows_to_iana(name: &str) -> Option<&'static str> {
    Some(match name {
        "W. Europe Standard Time" => "Europe/Berlin",
        "Central European Standard Time" => "Europe/Warsaw",
        "Romance Standard Time" => "Europe/Paris",
        "GMT Standard Time" => "Europe/London",
        "Israel Standard Time" => "Asia/Jerusalem",
        "West Bank Standard Time" => "Asia/Hebron",
        "Egypt Standard Time" => "Africa/Cairo",
        "Morocco Standard Time" => "Africa/Casablanca",
        "Libya Standard Time" => "Africa/Tripoli",
        "Namibia Standard Time" => "Africa/Windhoek",
        "Sudan Standard Time" => "Africa/Khartoum",
        "Belarus Standard Time" => "Europe/Minsk",
        "Caucasus Standard Time" => "Asia/Yerevan",
        "Azerbaijan Standard Time" => "Asia/Baku",
        "Georgian Standard Time" => "Asia/Tbilisi",
        "Azores Standard Time" => "Atlantic/Azores",
        "UTC" | "Coordinated Universal Time" => "UTC",
        "UTC-11" => "Etc/GMT+11",
        "UTC-09" => "Etc/GMT+9",
        "UTC-08" => "Etc/GMT+8",
        "UTC-02" => "Etc/GMT+2",
        "UTC+12" => "Etc/GMT-12",
        "UTC+13" => "Etc/GMT-13",
        "Aleutian Standard Time" => "America/Adak",
        "Yukon Standard Time" => "America/Whitehorse",
        "Pacific Standard Time" => "America/Los_Angeles",
        "Mountain Standard Time" => "America/Denver",
        "Central Standard Time" => "America/Chicago",
        "Eastern Standard Time" => "America/New_York",
        "Cuba Standard Time" => "America/Havana",
        "Haiti Standard Time" => "America/Port-au-Prince",
        "Venezuela Standard Time" => "America/Caracas",
        "SA Western Standard Time" => "America/La_Paz",
        "SA Eastern Standard Time" => "America/Cayenne",
        "Paraguay Standard Time" => "America/Asuncion",
        "Montevideo Standard Time" => "America/Montevideo",
        "Easter Island Standard Time" => "Pacific/Easter",
        "Tokyo Standard Time" => "Asia/Tokyo",
        "China Standard Time" => "Asia/Shanghai",
        "Myanmar Standard Time" => "Asia/Yangon",
        "Ulaanbaatar Standard Time" => "Asia/Ulaanbaatar",
        "AUS Eastern Standard Time" => "Australia/Sydney",
        "Lord Howe Standard Time" => "Australia/Lord_Howe",
        "Bougainville Standard Time" => "Pacific/Bougainville",
        "Norfolk Standard Time" => "Pacific/Norfolk",
        "West Pacific Standard Time" => "Pacific/Port_Moresby",
        "New Zealand Standard Time" => "Pacific/Auckland",
        "Fiji Standard Time" => "Pacific/Fiji",
        "Chatham Islands Standard Time" => "Pacific/Chatham",
        "Tonga Standard Time" => "Pacific/Tongatapu",
        "Samoa Standard Time" => "Pacific/Apia",
        "Line Islands Standard Time" => "Pacific/Kiritimati",
        "Marquesas Standard Time" => "Pacific/Marquesas",
        "Russian Standard Time" => "Europe/Moscow",
        "India Standard Time" => "Asia/Kolkata",
        _ => return None,
    })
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
}
