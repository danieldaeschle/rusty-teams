use std::collections::{HashMap, HashSet};

use chatsvc::{JoinRefusal, UserProfile};

use crate::engine::SyncEngine;
use crate::error::Result;
use crate::remote::Remote as _;

const PERSON_PREFIX: &str = "8:orgid:";

/// Somebody who asks to join a team.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JoinCandidate {
    pub user_mri: String,
    pub user_id: String,
    pub name: String,
    pub job_title: Option<String>,
    pub location: Option<String>,
    /// Members of the team who asked for this person.
    pub sponsors: Vec<String>,
}

pub(crate) fn user_id(mri: &str) -> &str {
    mri.strip_prefix(PERSON_PREFIX).unwrap_or(mri)
}

/// Like Teams, leaves out people whose name is not known.
fn candidates(
    requests: Vec<chatsvc::JoinRequest>,
    profiles: Vec<UserProfile>,
) -> Vec<JoinCandidate> {
    let profiles: HashMap<String, UserProfile> = profiles
        .into_iter()
        .map(|profile| (profile.user_id.clone(), profile))
        .collect();
    let name = |mri: &str| profiles.get(user_id(mri))?.display_name.clone();
    requests
        .into_iter()
        .filter_map(|request| {
            let profile = profiles.get(user_id(&request.user_mri))?;
            Some(JoinCandidate {
                user_id: profile.user_id.clone(),
                name: profile.display_name.clone()?,
                job_title: profile.job_title.clone(),
                location: profile.location.clone(),
                sponsors: request
                    .sponsor_mris
                    .iter()
                    .filter_map(|mri| name(mri))
                    .collect(),
                user_mri: request.user_mri,
            })
        })
        .collect()
}

impl SyncEngine {
    /// Whether people have to ask before they are in: only teams that are not public.
    pub async fn team_asks_before_joining(&self, team_id: &str) -> Result<bool> {
        let visibility = self.remote.team_visibility(team_id).await?;
        Ok(visibility.is_some_and(|visibility| {
            visibility.eq_ignore_ascii_case("private")
                || visibility.eq_ignore_ascii_case("hiddenMembership")
        }))
    }

    pub async fn join_candidates(&self, team_id: &str) -> Result<Vec<JoinCandidate>> {
        let requests = self.folder_source()?.join_requests(team_id).await?;
        let people: HashSet<String> = requests
            .iter()
            .flat_map(|request| request.sponsor_mris.iter().chain([&request.user_mri]))
            .map(|mri| user_id(mri).to_owned())
            .collect();
        if people.is_empty() {
            return Ok(Vec::new());
        }
        let people: Vec<String> = people.into_iter().collect();
        let profiles = self.remote.people_profiles(&people).await?;
        Ok(candidates(requests, profiles))
    }

    pub async fn answer_join_request(
        &self,
        team_id: &str,
        user_mri: &str,
        accept: bool,
    ) -> Result<Option<JoinRefusal>> {
        self.folder_source()?
            .answer_join_request(team_id, user_mri, accept)
            .await
    }

    /// Returns only the people Teams did not accept or deny.
    pub async fn answer_join_requests(
        &self,
        team_id: &str,
        user_mris: &[String],
        accept: bool,
    ) -> Result<HashMap<String, JoinRefusal>> {
        self.folder_source()?
            .answer_join_requests(team_id, user_mris, accept)
            .await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn people_without_a_name_are_left_out() {
        let request = |user: &str, sponsors: &[&str]| chatsvc::JoinRequest {
            user_mri: user.into(),
            sponsor_mris: sponsors.iter().map(|&mri| mri.into()).collect(),
        };
        let profile = |id: &str, name: Option<&str>| UserProfile {
            user_id: id.into(),
            display_name: name.map(Into::into),
            email: None,
            user_principal_name: None,
            job_title: Some("Tester".into()),
            location: None,
            department: None,
            tenant_name: None,
        };
        let shown = candidates(
            vec![
                request("8:orgid:anna", &["8:orgid:mara", "8:orgid:gone"]),
                request("8:orgid:nameless", &[]),
                request("8:orgid:gone", &[]),
            ],
            vec![
                profile("anna", Some("Anna")),
                profile("mara", Some("Mara")),
                profile("nameless", None),
            ],
        );
        assert_eq!(shown.len(), 1);
        assert_eq!(
            (shown[0].name.as_str(), shown[0].user_id.as_str()),
            ("Anna", "anna")
        );
        assert_eq!(shown[0].sponsors, ["Mara"]);
    }
}
