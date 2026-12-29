//! People who ask to join a private team, and the answers of its owners.

use std::collections::HashMap;

use serde_json::{Value, json};
use session::{Method, Request};

use crate::error::{Error, Result};
use crate::language_settings::with_headers;
use crate::messages::ensure_success;
use crate::pins::CsaTransport;
use crate::team_admin::TeamAdmin;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JoinRequest {
    pub user_mri: String,
    /// Members of the team who asked for this person.
    pub sponsor_mris: Vec<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum JoinRefusal {
    TeamFull,
    /// The information barriers of the organization keep the person out.
    NotAllowed,
    AlreadyMember,
    /// Somebody else answered it, or the person took it back.
    Gone,
    Other,
}

impl JoinRefusal {
    fn from_code(code: &str) -> Self {
        match code {
            "MaximumTeamMembersLimitReached" => JoinRefusal::TeamFull,
            "IBPolicyViolation" => JoinRefusal::NotAllowed,
            "UserAlreadyExists" => JoinRefusal::AlreadyMember,
            "RequireStatusFailed" => JoinRefusal::Gone,
            _ => JoinRefusal::Other,
        }
    }
}

fn action(accept: bool) -> &'static str {
    if accept { "Accept" } else { "Reject" }
}

fn join_requests(body: &Value, group_id: &str) -> Vec<JoinRequest> {
    let listed = body["joinRequestsPerTeam"][group_id].as_array();
    listed
        .into_iter()
        .flatten()
        .filter_map(|request| {
            let sponsors = request["sponsorMris"].as_array();
            Some(JoinRequest {
                user_mri: request["userMri"].as_str()?.to_owned(),
                sponsor_mris: sponsors
                    .into_iter()
                    .flatten()
                    .filter_map(|mri| Some(mri.as_str()?.to_owned()))
                    .collect(),
            })
        })
        .collect()
}

fn refusals(body: &Value) -> HashMap<String, JoinRefusal> {
    let answers = body.as_array().or_else(|| body["value"].as_array());
    answers
        .into_iter()
        .flatten()
        .filter_map(|answer| {
            let code = answer["errorType"]
                .as_str()
                .filter(|code| !code.is_empty())?;
            Some((
                answer["value"].as_str()?.to_owned(),
                JoinRefusal::from_code(code),
            ))
        })
        .collect()
}

impl<T: CsaTransport> TeamAdmin<T> {
    pub async fn join_requests(&self, group_id: &str) -> Result<Vec<JoinRequest>> {
        let answer = self
            .post_to_teams("findJoinRequests", json!({"GroupIdList": [group_id]}))
            .await?;
        ensure_success(&answer)?;
        Ok(join_requests(&answer.body, group_id))
    }

    pub async fn answer_join_request(
        &self,
        group_id: &str,
        user_mri: &str,
        accept: bool,
    ) -> Result<Option<JoinRefusal>> {
        let answer = self
            .post_to_teams(
                "joinRequestAdminAction?silentAction=false",
                json!({"GroupId": group_id, "UserMri": user_mri, "ActionType": action(accept)}),
            )
            .await?;
        match answer.body["errorCode"].as_str().unwrap_or_default() {
            "" => ensure_success(&answer).map(|()| None),
            code => match JoinRefusal::from_code(code) {
                JoinRefusal::Other => Err(Error::UnexpectedAnswer(format!("join request: {code}"))),
                refusal => Ok(Some(refusal)),
            },
        }
    }

    /// Returns only the people Teams did not accept or deny.
    pub async fn answer_join_requests(
        &self,
        group_id: &str,
        user_mris: &[String],
        accept: bool,
    ) -> Result<HashMap<String, JoinRefusal>> {
        let answer = self
            .post_to_teams(
                "bulkJoinRequestAdminAction?silentAction=false",
                json!({"GroupId": group_id, "UserMris": user_mris, "ActionType": action(accept)}),
            )
            .await?;
        ensure_success(&answer)?;
        Ok(refusals(&answer.body))
    }

    async fn post_to_teams(&self, path: &str, body: Value) -> Result<session::ApiResponse> {
        self.middle_tier
            .send(with_headers(Request::with_body(
                Method::Post,
                format!(
                    "https://teams.cloud.microsoft/api/mt/{}/beta/teams/{path}",
                    self.region
                ),
                body,
            )))
            .await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn requests_of_the_team_are_read_with_who_asked_for_them() {
        let body = json!({"joinRequestsPerTeam": {
            "group": [
                {"userMri": "8:orgid:anna", "sponsorMris": ["8:orgid:mara"]},
                {"userMri": "8:orgid:tom"},
                {"sponsorMris": []},
            ],
            "other": [{"userMri": "8:orgid:eve"}],
        }});
        let request = |user: &str, sponsors: &[&str]| JoinRequest {
            user_mri: user.into(),
            sponsor_mris: sponsors.iter().map(|&mri| mri.into()).collect(),
        };
        assert_eq!(
            join_requests(&body, "group"),
            [
                request("8:orgid:anna", &["8:orgid:mara"]),
                request("8:orgid:tom", &[]),
            ]
        );
        assert!(join_requests(&Value::Null, "group").is_empty());
    }

    #[test]
    fn a_bulk_answer_names_only_the_people_it_refused() {
        let body = json!([
            {"value": "8:orgid:anna", "errorType": null},
            {"value": "8:orgid:tom", "errorType": "RequireStatusFailed"},
            {"value": "8:orgid:eve", "errorType": "SomethingNew"},
        ]);
        let expected = HashMap::from([
            ("8:orgid:tom".to_owned(), JoinRefusal::Gone),
            ("8:orgid:eve".to_owned(), JoinRefusal::Other),
        ]);
        assert_eq!(refusals(&body), expected);
    }
}
