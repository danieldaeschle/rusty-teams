use chrono::{DateTime, Local, NaiveDate, NaiveTime, TimeDelta, Utc};

/// RFC 3339, a date (local midnight), `24h` or `7d` (ago), `+7d` (from now).
pub fn parse(text: &str) -> Result<DateTime<Utc>, String> {
    at(text, Utc::now())
}

/// `30s`, `10m`, `2h`.
pub fn parse_span(text: &str) -> Result<std::time::Duration, String> {
    let wrong = || format!("{text:?} is no duration. Use 30s, 10m or 2h");
    let unit = text.chars().last().ok_or_else(wrong)?;
    let count: u64 = text[..text.len() - unit.len_utf8()]
        .parse()
        .map_err(|_| wrong())?;
    let seconds = match unit {
        's' => Some(1),
        'm' => Some(60),
        'h' => Some(60 * 60),
        _ => None,
    };
    seconds
        .and_then(|seconds| count.checked_mul(seconds))
        // An instant further away than this overflows on some systems.
        .filter(|seconds| *seconds > 0 && *seconds <= 366 * 24 * 60 * 60)
        .map(std::time::Duration::from_secs)
        .ok_or_else(wrong)
}

fn at(text: &str, now: DateTime<Utc>) -> Result<DateTime<Utc>, String> {
    let wrong = || {
        format!("{text:?} is no time. Use 2026-12-24T09:00:00+01:00, 2026-12-24, 24h, 7d or +7d")
    };
    if let Ok(time) = DateTime::parse_from_rfc3339(text) {
        return Ok(time.to_utc());
    }
    if let Ok(date) = text.parse::<NaiveDate>() {
        // A day whose midnight the clocks skip starts at the first minute there is.
        return (0..=3)
            .filter_map(|hour| NaiveTime::from_hms_opt(hour, 0, 0))
            .find_map(|time| date.and_time(time).and_local_timezone(Local).earliest())
            .map(|time| time.to_utc())
            .ok_or_else(wrong);
    }
    let (ahead, span) = match text.strip_prefix('+') {
        Some(span) => (true, span),
        None => (false, text),
    };
    let unit = span.chars().last().ok_or_else(wrong)?;
    let count: i64 = span[..span.len() - unit.len_utf8()]
        .parse()
        .ok()
        .filter(|count| *count >= 0)
        .ok_or_else(wrong)?;
    let span = match unit {
        'm' => TimeDelta::try_minutes(count),
        'h' => TimeDelta::try_hours(count),
        'd' => TimeDelta::try_days(count),
        _ => None,
    }
    .ok_or_else(wrong)?;
    if ahead {
        now.checked_add_signed(span)
    } else {
        now.checked_sub_signed(span)
    }
    .ok_or_else(wrong)
}

#[cfg(test)]
mod tests {
    use chrono::{Local, TimeZone as _, Utc};

    use super::{at, parse_span};

    #[test]
    fn reads_moments_days_and_spans() {
        let now = Utc.with_ymd_and_hms(2026, 12, 24, 12, 0, 0).unwrap();
        let time = |text: &str| at(text, now).unwrap();
        assert_eq!(
            time("2026-12-24T09:00:00+01:00"),
            Utc.with_ymd_and_hms(2026, 12, 24, 8, 0, 0).unwrap()
        );
        assert_eq!(
            time("2026-12-24"),
            Local.with_ymd_and_hms(2026, 12, 24, 0, 0, 0).unwrap()
        );
        assert_eq!(now - time("24h"), chrono::TimeDelta::hours(24));
        assert_eq!(now - time("90m"), chrono::TimeDelta::minutes(90));
        assert_eq!(time("+7d") - now, chrono::TimeDelta::days(7));
    }

    #[test]
    fn reads_durations() {
        assert_eq!(parse_span("10m").unwrap().as_secs(), 600);
        assert_eq!(parse_span("2h").unwrap().as_secs(), 7200);
        for text in ["", "10", "0s", "-1s", "7d", "999999999h"] {
            assert!(parse_span(text).is_err(), "{text:?}");
        }
    }

    #[test]
    fn refuses_everything_else() {
        for text in [
            "",
            "7",
            "d",
            "-7d",
            "7w",
            "+",
            "yesterday",
            "9999999999999d",
            "7ä",
        ] {
            assert!(at(text, Utc::now()).is_err(), "{text:?}");
        }
    }
}
