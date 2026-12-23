use chrono::{DateTime, Duration, SecondsFormat, Utc};
use serde::Deserialize;
use serde_json::{Value, json};
use session::{ApiResponse, Method, Request, Scope};

use crate::client::Graph;
use crate::error::Result;
use crate::page::Page;
use crate::urls;

const PROFILE_SCOPE: &str = "User.ReadBasic.All";
const SCHEDULE_SCOPE: &str = "Calendars.Read.Shared";

#[derive(Debug, Clone, Default, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase", default)]
pub struct UserProfile {
    pub id: String,
    pub display_name: Option<String>,
    pub job_title: Option<String>,
    pub department: Option<String>,
    pub company_name: Option<String>,
    pub office_location: Option<String>,
    pub mail: Option<String>,
    pub user_principal_name: Option<String>,
    pub business_phones: Vec<String>,
    pub mobile_phone: Option<String>,
}

#[derive(Debug, Clone, Default, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase", default)]
pub struct OrgPerson {
    pub id: String,
    pub display_name: Option<String>,
    pub job_title: Option<String>,
}

/// How much of a team the listed direct reports are.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum ReportsExtent {
    #[default]
    All,
    /// The first page of a longer list.
    FirstPage,
    /// The request failed, so an empty list does not mean an empty team.
    Unknown,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ReportCount {
    pub count: usize,
    /// There are more people than were counted.
    pub more: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProfileDetails {
    pub user: UserProfile,
    pub manager: Option<OrgPerson>,
    pub direct_reports: Vec<OrgPerson>,
    pub reports_extent: ReportsExtent,
}

impl Graph {
    pub async fn user_profile(&self, user_id: &str) -> Result<ProfileDetails> {
        let requests = [
            Request::get(urls::user_profile(user_id)),
            Request::get(urls::user_manager(user_id)),
            Request::get(urls::user_direct_reports(user_id)),
        ];
        let mut answers = self
            .session()
            .batch(&requests, &Scope::graph(PROFILE_SCOPE))
            .await?
            .into_iter();
        let (Some(profile), Some(manager), Some(reports)) =
            (answers.next(), answers.next(), answers.next())
        else {
            return Err(session::Error::api(0, &requests[0].url, Value::Null).into());
        };
        parse_profile_details(&requests[0].url, profile, manager, reports)
    }

    /// Everyone who reports to this person, however many pages that takes.
    pub async fn direct_reports(&self, user_id: &str) -> Result<Vec<OrgPerson>> {
        let request = Request::get(urls::user_direct_reports(user_id));
        let scope = Scope::graph(PROFILE_SCOPE);
        let answer = self
            .session()
            .batch(std::slice::from_ref(&request), &scope)
            .await?
            .pop();
        let Some(answer) = answer else {
            return Err(session::Error::api(0, &request.url, Value::Null).into());
        };
        if is_withheld(answer.status) {
            return Ok(Vec::new());
        }
        if !answer.is_success() {
            return Err(session::Error::api(answer.status, &request.url, answer.body).into());
        }
        let mut page: Page<OrgPerson> = Page::parse(answer.body, scope)?;
        let mut reports = std::mem::take(&mut page.items);
        while let Some(mut next) = self.next_page(&page).await? {
            reports.append(&mut next.items);
            page = next;
        }
        Ok(reports)
    }

    /// How many people report to each user, in the order asked. `None` where there is no answer.
    pub async fn direct_report_counts(
        &self,
        user_ids: &[String],
    ) -> Result<Vec<Option<ReportCount>>> {
        let requests: Vec<Request> = user_ids
            .iter()
            .map(|user_id| Request::get(urls::user_direct_report_ids(user_id)))
            .collect();
        let answers = self
            .session()
            .batch(&requests, &Scope::graph(PROFILE_SCOPE))
            .await?;
        Ok(answers.into_iter().map(count_reports).collect())
    }

    pub async fn user_mail(&self, user_id: &str) -> Result<Option<String>> {
        let body = self
            .get(&urls::user_mail(user_id), &Scope::graph(PROFILE_SCOPE))
            .await?;
        Ok(parse_mail(&body))
    }

    pub async fn time_zone_name(&self, mail: &str) -> Result<Option<String>> {
        let body = schedule_body(mail, Utc::now());
        let answer = self
            .session()
            .send(
                Request::with_body(Method::Post, urls::get_schedule(), body),
                &Scope::graph(SCHEDULE_SCOPE),
            )
            .await?;
        Ok(parse_time_zone_name(&answer.body))
    }
}

fn parse_profile_details(
    url: &str,
    profile: ApiResponse,
    manager: ApiResponse,
    reports: ApiResponse,
) -> Result<ProfileDetails> {
    if !profile.is_success() {
        return Err(session::Error::api(profile.status, url, profile.body).into());
    }
    let manager = manager
        .is_success()
        .then(|| serde_json::from_value(manager.body).ok())
        .flatten();
    let (direct_reports, reports_extent) = first_reports(reports);
    Ok(ProfileDetails {
        user: serde_json::from_value(profile.body)?,
        manager,
        direct_reports,
        reports_extent,
    })
}

/// The directory has no list for this person or keeps it to itself. Asking again does not help.
fn is_withheld(status: u16) -> bool {
    matches!(status, 403 | 404)
}

fn first_reports(answer: ApiResponse) -> (Vec<OrgPerson>, ReportsExtent) {
    if is_withheld(answer.status) {
        return (Vec::new(), ReportsExtent::All);
    }
    if !answer.is_success() {
        return (Vec::new(), ReportsExtent::Unknown);
    }
    match Page::<OrgPerson>::parse(answer.body, Scope::graph(PROFILE_SCOPE)) {
        Ok(page) if page.next_link.is_some() => (page.items, ReportsExtent::FirstPage),
        Ok(page) => (page.items, ReportsExtent::All),
        Err(_) => (Vec::new(), ReportsExtent::Unknown),
    }
}

fn count_reports(answer: ApiResponse) -> Option<ReportCount> {
    let (people, extent) = first_reports(answer);
    (extent != ReportsExtent::Unknown).then(|| ReportCount {
        count: people.len(),
        more: extent == ReportsExtent::FirstPage,
    })
}

fn schedule_body(mail: &str, now: DateTime<Utc>) -> Value {
    let stamp = |moment: DateTime<Utc>| {
        json!({
            "dateTime": moment.to_rfc3339_opts(SecondsFormat::Secs, true).trim_end_matches('Z'),
            "timeZone": "UTC",
        })
    };
    json!({
        "schedules": [mail],
        "startTime": stamp(now),
        "endTime": stamp(now + Duration::hours(1)),
        "availabilityViewInterval": 60,
    })
}

fn parse_mail(body: &Value) -> Option<String> {
    ["mail", "userPrincipalName"]
        .iter()
        .filter_map(|key| body.get(key)?.as_str())
        .map(str::trim)
        .find(|address| !address.is_empty())
        .map(str::to_owned)
}

fn parse_time_zone_name(body: &Value) -> Option<String> {
    let name = body
        .pointer("/value/0/workingHours/timeZone/name")?
        .as_str()?
        .trim();
    (!name.is_empty()).then(|| name.to_owned())
}

#[cfg(test)]
mod tests {
    use chrono::TimeZone;

    use super::*;

    fn answer(status: u16, body: Value) -> ApiResponse {
        ApiResponse {
            status,
            body,
            retry_after: None,
        }
    }

    fn now() -> DateTime<Utc> {
        Utc.with_ymd_and_hms(2026, 10, 9, 12, 0, 0).unwrap()
    }

    #[test]
    fn the_mail_falls_back_to_the_user_principal_name() {
        assert_eq!(
            parse_mail(&json!({"mail": null, "userPrincipalName": "bea@example.invalid"})),
            Some("bea@example.invalid".to_owned())
        );
        assert_eq!(
            parse_mail(
                &json!({"mail": "a@example.invalid", "userPrincipalName": "b@example.invalid"})
            ),
            Some("a@example.invalid".to_owned())
        );
        assert_eq!(parse_mail(&json!({"mail": " "})), None);
    }

    #[test]
    fn profile_details_parse_fields_manager_and_reports() {
        let profile = json!({
            "id": "u1",
            "displayName": "Ada Lovelace",
            "jobTitle": "Engineer",
            "department": null,
            "mail": "ada@example.com",
            "businessPhones": ["+49 1"],
            "mobilePhone": null
        });
        let manager = json!({"id": "m1", "displayName": "Grace", "jobTitle": "Lead"});
        let reports = json!({"value": [{"@odata.type": "#microsoft.graph.user", "id": "r1", "displayName": "Bob"}]});
        let details = parse_profile_details(
            "u",
            answer(200, profile),
            answer(200, manager),
            answer(200, reports),
        )
        .unwrap();
        assert_eq!(details.user.display_name.as_deref(), Some("Ada Lovelace"));
        assert_eq!(details.user.department, None);
        assert_eq!(details.user.business_phones, vec!["+49 1"]);
        assert_eq!(details.manager.unwrap().id, "m1");
        assert_eq!(
            details.direct_reports[0].display_name.as_deref(),
            Some("Bob")
        );
    }

    #[test]
    fn missing_manager_and_failed_reports_do_not_fail_the_profile() {
        let details = parse_profile_details(
            "u",
            answer(200, json!({"id": "u1"})),
            answer(404, json!({})),
            answer(503, json!({})),
        )
        .unwrap();
        assert!(details.manager.is_none());
        assert!(details.direct_reports.is_empty());
        assert_eq!(details.reports_extent, ReportsExtent::Unknown);
    }

    #[test]
    fn a_long_team_a_refusal_and_a_failure_are_told_apart() {
        let long = json!({
            "value": [{"id": "r1"}, {"id": "r2"}],
            "@odata.nextLink": "https://graph.microsoft.com/v1.0/next-page",
        });
        let (people, extent) = first_reports(answer(200, long.clone()));
        assert_eq!((people.len(), extent), (2, ReportsExtent::FirstPage));
        assert_eq!(
            count_reports(answer(200, long)),
            Some(ReportCount {
                count: 2,
                more: true
            })
        );
        assert_eq!(first_reports(answer(403, json!({}))).1, ReportsExtent::All);
        assert_eq!(count_reports(answer(429, json!({}))), None);
    }

    #[test]
    fn a_failed_profile_is_an_error() {
        let failed = parse_profile_details(
            "u",
            answer(404, json!({})),
            answer(200, json!({"id": "m"})),
            answer(503, json!({})),
        );
        assert!(failed.is_err());
    }

    #[test]
    fn schedule_body_asks_one_hour_in_utc() {
        let body = schedule_body("ada@example.com", now());
        assert_eq!(body["schedules"], json!(["ada@example.com"]));
        assert_eq!(
            body["startTime"],
            json!({"dateTime": "2026-10-09T12:00:00", "timeZone": "UTC"})
        );
        assert_eq!(body["endTime"]["dateTime"], "2026-10-09T13:00:00");
    }

    #[test]
    fn time_zone_comes_from_working_hours() {
        let body =
            json!({"value": [{"workingHours": {"timeZone": {"name": "W. Europe Standard Time"}}}]});
        assert_eq!(
            parse_time_zone_name(&body).as_deref(),
            Some("W. Europe Standard Time")
        );
        assert_eq!(parse_time_zone_name(&json!({"value": [{}]})), None);
    }
}
