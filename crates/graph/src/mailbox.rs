//! Outlook mailbox working hours (`/me/mailboxSettings`), the setting Teams and
//! Outlook read for work days and hours.
//!
//! `MailboxSettings.Read` is not granted to the Teams client; `ReadWrite` is.

use chrono::{NaiveDateTime, NaiveTime, Weekday};
use serde_json::{Value, json};
use session::{Method, Scope};

use crate::client::Graph;
use crate::error::{Error, Result};
use crate::urls;

const MAILBOX_SCOPE: &str = "MailboxSettings.ReadWrite";
const TIME_FORMAT: &str = "%H:%M:%S%.f";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MailboxWorkingHours {
    pub days: Vec<Weekday>,
    pub start: NaiveTime,
    pub end: NaiveTime,
    /// Windows or IANA name as the mailbox stores it; written back unchanged.
    pub time_zone: Option<String>,
    /// Mailbox language (`en-CH`); Outlook derives the first day of week from it.
    pub locale: Option<String>,
}

/// An Outlook category: its name and color preset (`preset0`..`preset24`), `None` for no color.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OutlookCategory {
    pub name: String,
    pub preset: Option<u8>,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum AutomaticRepliesStatus {
    #[default]
    Disabled,
    AlwaysEnabled,
    Scheduled,
}

impl AutomaticRepliesStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Disabled => "disabled",
            Self::AlwaysEnabled => "alwaysEnabled",
            Self::Scheduled => "scheduled",
        }
    }

    pub fn from_str(value: &str) -> Option<Self> {
        if value.eq_ignore_ascii_case("disabled") {
            Some(Self::Disabled)
        } else if value.eq_ignore_ascii_case("alwaysEnabled") {
            Some(Self::AlwaysEnabled)
        } else if value.eq_ignore_ascii_case("scheduled") {
            Some(Self::Scheduled)
        } else {
            None
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum ExternalAudience {
    #[default]
    None,
    ContactsOnly,
    All,
}

impl ExternalAudience {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::None => "none",
            Self::ContactsOnly => "contactsOnly",
            Self::All => "all",
        }
    }

    pub fn from_str(value: &str) -> Option<Self> {
        if value.eq_ignore_ascii_case("none") {
            Some(Self::None)
        } else if value.eq_ignore_ascii_case("contactsOnly") {
            Some(Self::ContactsOnly)
        } else if value.eq_ignore_ascii_case("all") {
            Some(Self::All)
        } else {
            None
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MailboxDateTime {
    pub date_time: NaiveDateTime,
    pub time_zone: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AutomaticRepliesSetting {
    pub status: AutomaticRepliesStatus,
    pub external_audience: ExternalAudience,
    pub scheduled_start: Option<MailboxDateTime>,
    pub scheduled_end: Option<MailboxDateTime>,
    pub internal_reply_message: String,
    pub external_reply_message: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct MailboxSettings {
    pub working_hours: Option<MailboxWorkingHours>,
    pub automatic_replies: Option<AutomaticRepliesSetting>,
}

impl Graph {
    pub async fn master_categories(&self) -> Result<Vec<OutlookCategory>> {
        let body = self
            .get(&urls::master_categories(), &Scope::graph(MAILBOX_SCOPE))
            .await?;
        Ok(parse_master_categories(&body))
    }

    pub async fn mailbox_settings(&self) -> Result<MailboxSettings> {
        let url = urls::mailbox_settings();
        let body = self.get(&url, &Scope::graph(MAILBOX_SCOPE)).await?;
        Ok(MailboxSettings {
            working_hours: parse_working_hours(&body),
            automatic_replies: parse_automatic_replies(&body),
        })
    }

    pub async fn working_hours(&self) -> Result<MailboxWorkingHours> {
        let url = urls::mailbox_settings();
        let body = self.get(&url, &Scope::graph(MAILBOX_SCOPE)).await?;
        parse_working_hours(&body)
            .ok_or_else(|| Error::from(session::Error::api(200, &url, body.clone())))
    }

    pub async fn set_working_hours(&self, hours: &MailboxWorkingHours) -> Result<()> {
        self.patch_mailbox_settings(working_hours_body(hours)).await
    }

    pub async fn automatic_replies(&self) -> Result<AutomaticRepliesSetting> {
        let url = urls::mailbox_settings();
        let body = self.get(&url, &Scope::graph(MAILBOX_SCOPE)).await?;
        parse_automatic_replies(&body)
            .ok_or_else(|| Error::from(session::Error::api(200, &url, body.clone())))
    }

    pub async fn set_automatic_replies(&self, setting: &AutomaticRepliesSetting) -> Result<()> {
        self.patch_mailbox_settings(automatic_replies_body(setting))
            .await
    }

    async fn patch_mailbox_settings(&self, body: Value) -> Result<()> {
        self.session()
            .request(
                Method::Patch,
                &urls::mailbox_settings(),
                &Scope::graph(MAILBOX_SCOPE),
                Some(body),
            )
            .await?;
        Ok(())
    }
}

pub fn parse_master_categories(body: &Value) -> Vec<OutlookCategory> {
    body.get("value")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|category| {
            let name = category.get("displayName")?.as_str()?.to_owned();
            let preset = category
                .get("color")
                .and_then(Value::as_str)
                .and_then(|color| color.strip_prefix("preset"))
                .and_then(|number| number.parse().ok());
            Some(OutlookCategory { name, preset })
        })
        .collect()
}

pub fn parse_working_hours(body: &Value) -> Option<MailboxWorkingHours> {
    let hours = body.get("workingHours")?;
    let days = hours
        .get("daysOfWeek")?
        .as_array()?
        .iter()
        .filter_map(Value::as_str)
        .filter_map(|day| day.parse::<Weekday>().ok())
        .collect();
    let time = |key: &str| {
        let text = hours.get(key)?.as_str()?;
        NaiveTime::parse_from_str(text, TIME_FORMAT)
            .or_else(|_| NaiveTime::parse_from_str(text, "%H:%M"))
            .ok()
    };
    Some(MailboxWorkingHours {
        days,
        start: time("startTime")?,
        end: time("endTime")?,
        time_zone: hours
            .pointer("/timeZone/name")
            .and_then(Value::as_str)
            .map(str::to_owned),
        locale: body
            .pointer("/language/locale")
            .and_then(Value::as_str)
            .filter(|locale| !locale.is_empty())
            .map(str::to_owned),
    })
}

pub fn working_hours_body(hours: &MailboxWorkingHours) -> Value {
    let mut working = json!({
        "daysOfWeek": hours.days.iter().map(|day| day_name(*day)).collect::<Vec<_>>(),
        "startTime": graph_time(hours.start),
        "endTime": graph_time(hours.end),
    });
    if let Some(name) = &hours.time_zone {
        working["timeZone"] = json!({ "name": name });
    }
    json!({ "workingHours": working })
}

pub fn parse_automatic_replies(body: &Value) -> Option<AutomaticRepliesSetting> {
    let replies = body
        .get("automaticRepliesSetting")
        .filter(|value| value.is_object())?;
    let status = replies
        .get("status")
        .and_then(Value::as_str)
        .and_then(AutomaticRepliesStatus::from_str)
        .unwrap_or_default();
    let external_audience = replies
        .get("externalAudience")
        .and_then(Value::as_str)
        .and_then(ExternalAudience::from_str)
        .unwrap_or_default();
    let message = |key: &str| {
        replies
            .get(key)
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned()
    };
    Some(AutomaticRepliesSetting {
        status,
        external_audience,
        scheduled_start: replies
            .get("scheduledStartDateTime")
            .and_then(parse_mailbox_date_time),
        scheduled_end: replies
            .get("scheduledEndDateTime")
            .and_then(parse_mailbox_date_time),
        internal_reply_message: message("internalReplyMessage"),
        external_reply_message: message("externalReplyMessage"),
    })
}

pub fn automatic_replies_body(setting: &AutomaticRepliesSetting) -> Value {
    let mut replies = json!({
        "status": setting.status.as_str(),
        "externalAudience": setting.external_audience.as_str(),
        "internalReplyMessage": setting.internal_reply_message,
        "externalReplyMessage": setting.external_reply_message,
    });
    if setting.status == AutomaticRepliesStatus::Scheduled
        && let (Some(start), Some(end)) = (&setting.scheduled_start, &setting.scheduled_end)
    {
        replies["scheduledStartDateTime"] = mailbox_date_time_body(start);
        replies["scheduledEndDateTime"] = mailbox_date_time_body(end);
    }
    json!({ "automaticRepliesSetting": replies })
}

fn parse_mailbox_date_time(value: &Value) -> Option<MailboxDateTime> {
    let raw = value.get("dateTime")?.as_str()?.trim();
    let trimmed = raw.strip_suffix('Z').unwrap_or(raw);
    let date_time = NaiveDateTime::parse_from_str(trimmed, "%Y-%m-%dT%H:%M:%S%.f")
        .or_else(|_| NaiveDateTime::parse_from_str(trimmed, "%Y-%m-%dT%H:%M:%S"))
        .or_else(|_| NaiveDateTime::parse_from_str(trimmed, "%Y-%m-%dT%H:%M"))
        .ok()?;
    let time_zone = value
        .get("timeZone")
        .and_then(Value::as_str)
        .map(str::trim)
        .unwrap_or_default()
        .to_owned();
    Some(MailboxDateTime {
        date_time,
        time_zone,
    })
}

fn mailbox_date_time_body(value: &MailboxDateTime) -> Value {
    json!({
        "dateTime": format!("{}.0000000", value.date_time.format("%Y-%m-%dT%H:%M:%S")),
        "timeZone": value.time_zone,
    })
}

/// Graph writes seven fraction digits; working hours never carry fractions.
fn graph_time(time: NaiveTime) -> String {
    format!("{}.0000000", time.format("%H:%M:%S"))
}

fn day_name(day: Weekday) -> &'static str {
    match day {
        Weekday::Mon => "monday",
        Weekday::Tue => "tuesday",
        Weekday::Wed => "wednesday",
        Weekday::Thu => "thursday",
        Weekday::Fri => "friday",
        Weekday::Sat => "saturday",
        Weekday::Sun => "sunday",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn captured() -> Value {
        // Shape of GET /me/mailboxSettings as returned on 2026-11-15.
        json!({
            "timeFormat": "HH:mm",
            "dateFormat": "d MMM yyyy",
            "language": {"locale": "en-CH", "displayName": "English (Switzerland)"},
            "workingHours": {
                "daysOfWeek": ["monday", "tuesday", "wednesday", "thursday", "friday"],
                "startTime": "08:00:00.0000000",
                "endTime": "17:00:00.0000000",
                "timeZone": {"name": "W. Europe Standard Time"}
            }
        })
    }

    #[test]
    fn mailbox_working_hours_parse() {
        let hours = parse_working_hours(&captured()).unwrap();
        assert_eq!(
            hours.days,
            [
                Weekday::Mon,
                Weekday::Tue,
                Weekday::Wed,
                Weekday::Thu,
                Weekday::Fri
            ]
        );
        assert_eq!(hours.start, NaiveTime::from_hms_opt(8, 0, 0).unwrap());
        assert_eq!(hours.end, NaiveTime::from_hms_opt(17, 0, 0).unwrap());
        assert_eq!(hours.time_zone.as_deref(), Some("W. Europe Standard Time"));
        assert_eq!(hours.locale.as_deref(), Some("en-CH"));
    }

    #[test]
    fn mailbox_working_hours_body_round_trips() {
        let mut hours = parse_working_hours(&captured()).unwrap();
        hours.days.retain(|day| *day != Weekday::Fri);
        hours.start = NaiveTime::from_hms_opt(7, 30, 0).unwrap();
        let body = working_hours_body(&hours);
        assert_eq!(
            body["workingHours"]["daysOfWeek"],
            json!(["monday", "tuesday", "wednesday", "thursday"])
        );
        assert_eq!(body["workingHours"]["startTime"], "07:30:00.0000000");
        assert_eq!(
            body["workingHours"]["timeZone"]["name"],
            "W. Europe Standard Time"
        );
        let parsed = parse_working_hours(&body).unwrap();
        assert_eq!(
            (parsed.days, parsed.start, parsed.end),
            (hours.days, hours.start, hours.end)
        );
    }

    #[test]
    fn mailbox_without_working_hours_is_none() {
        assert!(parse_working_hours(&json!({"timeFormat": "HH:mm"})).is_none());
    }

    #[test]
    fn master_categories_keep_their_color_preset() {
        let body = json!({"value": [
            {"id": "1", "displayName": "Orange category", "color": "preset1"},
            {"id": "2", "displayName": "Travel", "color": "preset24"},
            {"id": "3", "displayName": "Plain", "color": "none"},
            {"id": "4", "color": "preset2"},
            {"id": "5", "displayName": "Odd", "color": "presetX"},
        ]});
        assert_eq!(
            parse_master_categories(&body),
            [
                OutlookCategory {
                    name: "Orange category".into(),
                    preset: Some(1)
                },
                OutlookCategory {
                    name: "Travel".into(),
                    preset: Some(24)
                },
                OutlookCategory {
                    name: "Plain".into(),
                    preset: None
                },
                OutlookCategory {
                    name: "Odd".into(),
                    preset: None
                },
            ]
        );
    }

    #[test]
    fn automatic_replies_parse_and_round_trip() {
        let body = json!({
            "automaticRepliesSetting": {
                "status": "scheduled",
                "externalAudience": "contactsOnly",
                "scheduledStartDateTime": {
                    "dateTime": "2026-12-20T08:00:00.0000000",
                    "timeZone": "W. Europe Standard Time"
                },
                "scheduledEndDateTime": {
                    "dateTime": "2026-12-24T17:30:00.0000000",
                    "timeZone": "W. Europe Standard Time"
                },
                "internalReplyMessage": "<p>Out of office</p>",
                "externalReplyMessage": "<p>Away</p>"
            }
        });
        let parsed = parse_automatic_replies(&body).unwrap();
        assert_eq!(parsed.status, AutomaticRepliesStatus::Scheduled);
        assert_eq!(parsed.external_audience, ExternalAudience::ContactsOnly);
        assert_eq!(
            parsed.scheduled_start.as_ref().unwrap().time_zone,
            "W. Europe Standard Time"
        );
        assert_eq!(parsed.internal_reply_message, "<p>Out of office</p>");
        assert_eq!(parsed.external_reply_message, "<p>Away</p>");

        let serialized = automatic_replies_body(&parsed);
        assert_eq!(serialized, body);
    }

    #[test]
    fn disabled_automatic_replies_omit_schedule_window() {
        let mut setting = AutomaticRepliesSetting {
            status: AutomaticRepliesStatus::Disabled,
            external_audience: ExternalAudience::None,
            scheduled_start: Some(MailboxDateTime {
                date_time: NaiveDateTime::parse_from_str(
                    "2026-01-01T09:00:00",
                    "%Y-%m-%dT%H:%M:%S",
                )
                .unwrap(),
                time_zone: "UTC".to_owned(),
            }),
            scheduled_end: Some(MailboxDateTime {
                date_time: NaiveDateTime::parse_from_str(
                    "2026-01-02T17:00:00",
                    "%Y-%m-%dT%H:%M:%S",
                )
                .unwrap(),
                time_zone: "UTC".to_owned(),
            }),
            internal_reply_message: "<p>Old</p>".to_owned(),
            external_reply_message: String::new(),
        };
        let disabled = automatic_replies_body(&setting);
        assert!(
            disabled["automaticRepliesSetting"]
                .get("scheduledStartDateTime")
                .is_none()
        );
        assert!(
            disabled["automaticRepliesSetting"]
                .get("scheduledEndDateTime")
                .is_none()
        );

        setting.status = AutomaticRepliesStatus::AlwaysEnabled;
        let always = automatic_replies_body(&setting);
        assert_eq!(always["automaticRepliesSetting"]["status"], "alwaysEnabled");
        assert!(
            always["automaticRepliesSetting"]
                .get("scheduledStartDateTime")
                .is_none()
        );
    }

    #[test]
    fn null_automatic_replies_is_none_and_missing_zone_keeps_empty() {
        assert!(parse_automatic_replies(&json!({ "automaticRepliesSetting": null })).is_none());
        let parsed = parse_automatic_replies(&json!({
            "automaticRepliesSetting": {
                "status": "scheduled",
                "scheduledStartDateTime": { "dateTime": "2026-12-20T08:00:00" }
            }
        }))
        .unwrap();
        assert_eq!(parsed.scheduled_start.unwrap().time_zone, "");
    }
}
