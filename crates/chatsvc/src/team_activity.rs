//! How much the teams of the user are used, as in the analytics of Teams.

use chrono::NaiveDate;
use serde_json::Value;
use session::Request;

use crate::error::{Error, Result};
use crate::language_settings::with_headers;
use crate::messages::ensure_success;
use crate::pins::CsaTransport;
use crate::team_admin::TeamAdmin;

const PAGE_SIZE: usize = 40;
/// Against an answer that always names a next page.
const MAX_PAGES: usize = 50;
/// Teams goes on with this one.
const HARMLESS_ERROR: i64 = 2;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ActivityRange {
    #[default]
    Week,
    Month,
    Quarter,
}

impl ActivityRange {
    pub const ALL: [ActivityRange; 3] = [
        ActivityRange::Week,
        ActivityRange::Month,
        ActivityRange::Quarter,
    ];

    fn name(self) -> &'static str {
        match self {
            ActivityRange::Week => "last-seven-days",
            ActivityRange::Month => "last-thirty-days",
            ActivityRange::Quarter => "last-ninety-days",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TeamKind {
    Public,
    Private,
    WholeOrganization,
}

/// A number is missing when Teams does not tell it.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct TeamActivity {
    pub group_id: String,
    pub name: String,
    pub kind: Option<TeamKind>,
    pub active_users: Option<u64>,
    /// Active users of each day, the oldest first.
    pub daily_users: Vec<u64>,
    pub active_guests: Option<u64>,
    pub posts: Option<u64>,
    pub replies: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct TeamsActivity {
    pub start: Option<NaiveDate>,
    pub end: Option<NaiveDate>,
    pub teams: Vec<TeamActivity>,
    /// Why the teams after these are missing.
    pub cut_off: Option<String>,
}

fn day(value: &Value) -> Option<NaiveDate> {
    value.as_str()?.get(..10)?.parse().ok()
}

fn number(value: &Value) -> Option<u64> {
    let whole = value.as_u64();
    whole.or_else(|| Some(value.as_f64()?.round().max(0.) as u64))
}

fn team_activity(team: &Value) -> Option<TeamActivity> {
    let metrics = &team["metrics"];
    let value = |name: &str| number(&metrics[name]["value"]);
    let series = metrics["activeUsers"]["timeSeries"].as_array();
    let mut days: Vec<(&str, u64)> = (series.into_iter().flatten())
        .map(|point| {
            let users = number(&point["value"]).unwrap_or_default();
            (point["date"].as_str().unwrap_or_default(), users)
        })
        .collect();
    days.sort_by_key(|(date, _)| *date);
    Some(TeamActivity {
        group_id: team["id"].as_str()?.to_owned(),
        name: team["displayName"].as_str().unwrap_or_default().to_owned(),
        kind: match team["privacy"].as_i64() {
            Some(0) => Some(TeamKind::Public),
            Some(1) => Some(TeamKind::Private),
            Some(2) => Some(TeamKind::WholeOrganization),
            _ => None,
        },
        active_users: value("activeUsers"),
        daily_users: days.into_iter().map(|(_, users)| users).collect(),
        active_guests: value("guests"),
        posts: value("postMessages"),
        replies: value("replyMessages"),
    })
}

impl<T: CsaTransport> TeamAdmin<T> {
    pub async fn teams_activity(&self, range: ActivityRange) -> Result<TeamsActivity> {
        let mut activity = TeamsActivity::default();
        let mut cursor = String::new();
        for _ in 0..MAX_PAGES {
            let url = format!(
                "https://teams.cloud.microsoft/api/mt/{}/beta/analytics/me/teams/summary-timeseries\
                 ?metric=all&timeperiod={}&includeTimeseries=activeUsers&pagesize={PAGE_SIZE}&nextCursor={}",
                self.region,
                range.name(),
                cursor
            );
            let body = match self.activity_page(url).await {
                Ok(body) => body,
                Err(error) if !cursor.is_empty() => {
                    activity.cut_off = Some(error.to_string());
                    break;
                }
                Err(error) => return Err(error),
            };
            activity.start = activity.start.or_else(|| day(&body["startDate"]));
            activity.end = activity.end.or_else(|| day(&body["endDate"]));
            let teams = body["teams"].as_array().into_iter().flatten();
            activity.teams.extend(teams.filter_map(team_activity));
            match body["paging"]["nextCursor"].as_str() {
                Some(next) if !next.is_empty() && next != cursor => cursor = next.to_owned(),
                _ => break,
            }
        }
        Ok(activity)
    }

    async fn activity_page(&self, url: String) -> Result<Value> {
        let mut request = with_headers(Request::get(url));
        request
            .headers
            .push(("x-ms-client-caller".to_owned(), "tca-ct".to_owned()));
        let answer = self.middle_tier.send(request).await?;
        ensure_success(&answer)?;
        match answer.body["errorCode"].as_i64().unwrap_or_default() {
            0 | HARMLESS_ERROR => Ok(answer.body),
            code => Err(Error::UnexpectedAnswer(format!("team activity: {code}"))),
        }
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn the_days_are_in_order_and_what_is_missing_stays_unknown() {
        let team = team_activity(&json!({
            "id": "group",
            "displayName": "Platform",
            "privacy": 2,
            "metrics": {
                "activeUsers": {"value": 5, "timeSeries": [
                    {"date": "2026-10-02", "value": 3}, {"date": "2026-10-01", "value": 4.0},
                ]},
                "guests": {"value": null},
                "postMessages": {"value": 7.0},
            },
        }))
        .unwrap();
        assert_eq!(team.kind, Some(TeamKind::WholeOrganization));
        assert_eq!(team.daily_users, [4, 3]);
        assert_eq!((team.active_users, team.posts), (Some(5), Some(7)));
        assert_eq!((team.active_guests, team.replies), (None, None));
        assert_eq!(
            day(&json!("2026-10-02T00:00:00Z")),
            NaiveDate::from_ymd_opt(2026, 10, 2)
        );
        assert!(team_activity(&json!({"displayName": "no id"})).is_none());
    }
}
