//! Outlook cloud (roaming) settings that change how new meetings are made: "Shorten duration for
//! all events", read from `outlook.office.com/ows/v1/OutlookCloudSettings`, the service the
//! Outlook calendar inside Teams web reads them from. Graph `mailboxSettings` does not carry them.

use serde_json::Value;
use session::{Request, Scope, Session};

use crate::error::{Error, Result};

const OUTLOOK: &str = "https://outlook.office.com";
const SETTINGS_URL: &str = "https://outlook.office.com/ows/v1/OutlookCloudSettings/settings/";

const SHOULD_END_EARLY: &str = "Should_Event_End_Early";
const SHORTEN_SCOPE: &str = "shorten_event_scope";
const SHORT_EVENTS_BY: &str = "End_Short_meetings_by";
const LONG_EVENTS_BY: &str = "End_long_meetings_by";

/// Events shorter than this are short; Outlook names the options "less than one hour" and
/// "one hour or longer".
const LONG_EVENT_MINUTES: i64 = 60;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ShortenScope {
    #[default]
    None,
    EndEarly,
    StartLate,
}

/// How much Outlook takes off a new event, and from which end.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ShortenEvents {
    pub scope: ShortenScope,
    pub short_minutes: i64,
    pub long_minutes: i64,
}

impl Default for ShortenEvents {
    /// Off, with Exchange's default minutes (5 and 10).
    fn default() -> Self {
        ShortenEvents {
            scope: ShortenScope::None,
            short_minutes: 5,
            long_minutes: 10,
        }
    }
}

impl ShortenEvents {
    /// `start..end` in minutes, shortened as Outlook shortens a new event: by the short minutes
    /// under an hour, by the long minutes from an hour up, at the end or at the start. An event
    /// that would not keep any time stays as it is. Minutes, not wall times, so a block that
    /// ends at midnight still counts its whole length.
    pub fn apply(&self, start: i64, end: i64) -> (i64, i64) {
        let length = end - start;
        let minutes = if length < LONG_EVENT_MINUTES {
            self.short_minutes
        } else {
            self.long_minutes
        };
        if minutes <= 0 || minutes >= length {
            return (start, end);
        }
        match self.scope {
            ShortenScope::None => (start, end),
            ShortenScope::EndEarly => (start, end - minutes),
            ShortenScope::StartLate => (start + minutes, end),
        }
    }
}

fn shorten_events_url() -> String {
    format!(
        "{SETTINGS_URL}?settingname={SHOULD_END_EARLY},{SHORTEN_SCOPE},{SHORT_EVENTS_BY},{LONG_EVENTS_BY}"
    )
}

/// The answer is a list of `{name, value, type, source, ...}`; `value` is always a string.
/// A setting the mailbox does not have is left out. Without `shorten_event_scope`, the older
/// `Should_Event_End_Early` switch means end early, as Outlook reads it.
pub fn parse_shorten_events(body: &Value) -> Option<ShortenEvents> {
    let items = body.as_array()?;
    let value = |name: &str| {
        items
            .iter()
            .find(|item| {
                item.get("name")
                    .and_then(Value::as_str)
                    .is_some_and(|found| found.eq_ignore_ascii_case(name))
            })
            .and_then(|item| item.get("value"))
            .map(|value| match value {
                Value::String(text) => text.clone(),
                other => other.to_string(),
            })
    };
    let minutes = |name: &str, fallback: i64| {
        value(name)
            .and_then(|text| text.trim().parse::<i64>().ok())
            .filter(|minutes| *minutes >= 0)
            .unwrap_or(fallback)
    };
    let defaults = ShortenEvents::default();
    let scope = match value(SHORTEN_SCOPE)
        .map(|text| text.to_ascii_lowercase())
        .as_deref()
    {
        Some("end_early") => ShortenScope::EndEarly,
        Some("start_late") => ShortenScope::StartLate,
        Some(_) => ShortenScope::None,
        None if value(SHOULD_END_EARLY).is_some_and(|flag| flag.eq_ignore_ascii_case("true")) => {
            ShortenScope::EndEarly
        }
        None => ShortenScope::None,
    };
    Some(ShortenEvents {
        scope,
        short_minutes: minutes(SHORT_EVENTS_BY, defaults.short_minutes),
        long_minutes: minutes(LONG_EVENTS_BY, defaults.long_minutes),
    })
}

pub async fn read_shorten_events(session: &Session) -> Result<ShortenEvents> {
    let url = shorten_events_url();
    let answer = session
        .send(Request::get(url.clone()), &Scope::new(OUTLOOK, ".default"))
        .await?;
    // Only the status reaches the diagnostics: the answer is the service's text.
    if !(200..300).contains(&answer.status) {
        return Err(Error::UnexpectedAnswer(format!(
            "Outlook cloud settings: HTTP {}",
            answer.status
        )));
    }
    parse_shorten_events(&answer.body).ok_or_else(|| {
        Error::UnexpectedAnswer("Outlook cloud settings: the answer is not a list".to_owned())
    })
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn time(hour: i64, minute: i64) -> i64 {
        hour * 60 + minute
    }

    fn item(name: &str, value: &str, kind: &str) -> Value {
        json!({"name": name, "value": value, "type": kind, "source": "UserOverride",
               "scope": "someone@example.com", "parentSetting": "", "itemClass": "RoamingSetting"})
    }

    #[test]
    fn reads_end_early_and_its_minutes() {
        let body = json!([
            item("End_Short_meetings_by", "5", "Int"),
            item("shorten_event_scope", "End_Early", "String"),
            item("End_long_meetings_by", "10", "Int"),
        ]);
        assert_eq!(
            parse_shorten_events(&body),
            Some(ShortenEvents {
                scope: ShortenScope::EndEarly,
                short_minutes: 5,
                long_minutes: 10,
            })
        );
    }

    #[test]
    fn tenant_default_none_is_off() {
        let body = json!([
            item("shorten_event_scope", "None", "String"),
            item("End_long_meetings_by", "15", "Int"),
        ]);
        let settings = parse_shorten_events(&body).unwrap();
        assert_eq!(settings.scope, ShortenScope::None);
        assert_eq!((settings.short_minutes, settings.long_minutes), (5, 15));
    }

    #[test]
    fn the_older_switch_means_end_early_when_the_scope_is_missing() {
        let body = json!([item("Should_Event_End_Early", "true", "Bool")]);
        assert_eq!(
            parse_shorten_events(&body).unwrap().scope,
            ShortenScope::EndEarly
        );
        assert_eq!(
            parse_shorten_events(&json!([])),
            Some(ShortenEvents::default())
        );
        assert_eq!(parse_shorten_events(&json!({"error": "x"})), None);
    }

    #[test]
    fn end_early_takes_the_long_minutes_from_an_hour_up() {
        let settings = ShortenEvents {
            scope: ShortenScope::EndEarly,
            short_minutes: 5,
            long_minutes: 10,
        };
        // The issue's example: 13:00-14:30 becomes 13:00-14:20.
        assert_eq!(
            settings.apply(time(13, 0), time(14, 30)),
            (time(13, 0), time(14, 20))
        );
        assert_eq!(
            settings.apply(time(9, 0), time(10, 0)),
            (time(9, 0), time(9, 50))
        );
        assert_eq!(
            settings.apply(time(9, 0), time(9, 30)),
            (time(9, 0), time(9, 25))
        );
    }

    #[test]
    fn a_block_to_midnight_is_a_long_event() {
        let settings = ShortenEvents {
            scope: ShortenScope::EndEarly,
            ..ShortenEvents::default()
        };
        assert_eq!(
            settings.apply(time(23, 0), time(24, 0)),
            (time(23, 0), time(23, 50))
        );
    }

    #[test]
    fn a_scope_of_none_wins_over_the_older_switch() {
        let body = json!([
            item("Should_Event_End_Early", "true", "Bool"),
            item("shorten_event_scope", "none", "String"),
            item("End_Short_meetings_by", "soon", "Int"),
        ]);
        let mut numbers = body.clone();
        numbers[2]["value"] = json!(15);
        assert_eq!(parse_shorten_events(&numbers).unwrap().short_minutes, 15);
        assert_eq!(parse_shorten_events(&body), Some(ShortenEvents::default()));
    }

    #[test]
    fn start_late_moves_the_start() {
        let settings = ShortenEvents {
            scope: ShortenScope::StartLate,
            short_minutes: 5,
            long_minutes: 10,
        };
        assert_eq!(
            settings.apply(time(13, 0), time(14, 30)),
            (time(13, 10), time(14, 30))
        );
    }

    #[test]
    fn off_or_too_short_keeps_the_times() {
        let off = ShortenEvents::default();
        assert_eq!(
            off.apply(time(13, 0), time(14, 30)),
            (time(13, 0), time(14, 30))
        );
        let early = ShortenEvents {
            scope: ShortenScope::EndEarly,
            short_minutes: 15,
            long_minutes: 10,
        };
        assert_eq!(
            early.apply(time(9, 0), time(9, 15)),
            (time(9, 0), time(9, 15))
        );
    }

    #[test]
    fn asks_for_the_four_settings() {
        assert_eq!(
            shorten_events_url(),
            "https://outlook.office.com/ows/v1/OutlookCloudSettings/settings/?settingname=Should_Event_End_Early,shorten_event_scope,End_Short_meetings_by,End_long_meetings_by"
        );
    }
}
