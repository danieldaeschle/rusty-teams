use chatsvc::{NameAnswers, PresenceService, PresenceStatus, StatusMention, WorkLocation};
use graph::{Graph, PersonCalendar, ProfileDetails};

pub use graph::OrgPerson;

use crate::engine::SyncEngine;
use crate::error::Result;
use crate::presence::Availability;
use crate::remote::Remote;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PersonProfile {
    pub user_id: String,
    pub display_name: Option<String>,
    pub job_title: Option<String>,
    pub department: Option<String>,
    pub company: Option<String>,
    pub office_location: Option<String>,
    pub email: Option<String>,
    /// Only when it is not the same address as `email`.
    pub user_principal_name: Option<String>,
    pub work_phones: Vec<String>,
    pub mobile_phone: Option<String>,
    pub manager: Option<OrgPerson>,
    pub direct_reports: Vec<OrgPerson>,
    pub calendar: PersonCalendar,
    pub availability: Option<Availability>,
    pub status_message: Option<String>,
    pub status_mentions: Vec<StatusMention>,
    pub out_of_office: Option<String>,
    pub work_location: Option<WorkLocation>,
}

impl PersonProfile {
    pub fn from_remote(
        details: ProfileDetails,
        calendar: PersonCalendar,
        presence: Option<PresenceStatus>,
    ) -> Self {
        let ProfileDetails {
            user,
            manager,
            direct_reports,
        } = details;
        let user_principal_name =
            distinct_principal_name(user.mail.as_deref(), user.user_principal_name.as_deref());
        let email = user.mail.or(user.user_principal_name);
        PersonProfile {
            user_id: user.id,
            display_name: user.display_name,
            job_title: user.job_title,
            department: user.department,
            company: user.company_name,
            office_location: user.office_location,
            email,
            user_principal_name,
            work_phones: user.business_phones,
            mobile_phone: user.mobile_phone,
            manager,
            direct_reports,
            calendar,
            availability: presence
                .as_ref()
                .map(|detail| Availability::from_service(&detail.availability)),
            status_message: presence
                .as_ref()
                .and_then(|detail| detail.note.as_ref().map(|note| note.text.clone())),
            status_mentions: presence
                .as_ref()
                .and_then(|detail| detail.note.as_ref().map(|note| note.mentions.clone()))
                .unwrap_or_default(),
            work_location: presence.as_ref().and_then(|detail| detail.work_location),
            out_of_office: presence.and_then(|detail| {
                detail
                    .out_of_office
                    .then(|| detail.out_of_office_note.unwrap_or_default())
            }),
        }
    }
}

fn distinct_principal_name(mail: Option<&str>, principal_name: Option<&str>) -> Option<String> {
    let (mail, principal_name) = (mail?.trim(), principal_name?.trim());
    // A guest's name in this directory is generated (`ada_other.example#EXT#@tenant…`), not an
    // address anyone uses.
    let generated = principal_name.contains("#EXT#");
    (!generated && !principal_name.eq_ignore_ascii_case(mail)).then(|| principal_name.to_owned())
}

pub(crate) async fn load_profile(graph: &Graph, user_id: &str) -> Result<PersonProfile> {
    let details = match graph.user_profile(user_id).await {
        Ok(details) => details,
        // People from other organizations are not in this directory. Like Teams, their card
        // still shows what presence knows: availability, status note and out of office.
        Err(graph::Error::Session(session::Error::Api { status: 404, .. })) => ProfileDetails {
            user: graph::UserProfile {
                id: user_id.to_owned(),
                ..Default::default()
            },
            manager: None,
            direct_reports: Vec::new(),
        },
        Err(error) => return Err(error.into()),
    };
    let mail = details
        .user
        .mail
        .clone()
        .or_else(|| details.user.user_principal_name.clone());
    let calendar = async {
        match mail {
            Some(mail) => graph.person_calendar(&mail).await.unwrap_or_default(),
            None => PersonCalendar::default(),
        }
    };
    let presence_service = PresenceService::new(graph.session());
    let (calendar, presence) = tokio::join!(calendar, presence_service.status(user_id));
    Ok(PersonProfile::from_remote(details, calendar, presence.ok()))
}

impl<R: Remote> SyncEngine<R> {
    pub async fn person_profile(&self, user_id: &str) -> Result<PersonProfile> {
        self.remote.person_profile(user_id).await
    }

    pub async fn name_details(&self, user_id: &str) -> Result<NameAnswers> {
        self.remote.name_details(user_id).await
    }

    pub async fn save_pronouns(&self, my_id: &str, pronouns: &str) -> Result<()> {
        self.remote.save_pronouns(my_id, pronouns).await
    }

    pub async fn save_recorded_name(&self, recording: Option<&[u8]>) -> Result<()> {
        self.remote.save_recorded_name(recording).await
    }
}

#[cfg(test)]
mod tests {
    use chatsvc::StatusNote;
    use graph::UserProfile;

    use super::*;

    fn details(user: UserProfile) -> ProfileDetails {
        ProfileDetails {
            user,
            manager: None,
            direct_reports: Vec::new(),
        }
    }

    #[test]
    fn the_user_principal_name_stands_in_for_a_missing_mail() {
        let user = UserProfile {
            id: "u".into(),
            user_principal_name: Some("ada@example.com".into()),
            ..Default::default()
        };
        let profile = PersonProfile::from_remote(details(user), PersonCalendar::default(), None);
        assert_eq!(profile.email.as_deref(), Some("ada@example.com"));
        assert_eq!(profile.user_principal_name, None);
        assert_eq!(profile.availability, None);
    }

    #[test]
    fn a_different_user_principal_name_is_kept_beside_the_mail() {
        let user_principal_name = |mail: &str, principal_name: &str| {
            let user = UserProfile {
                mail: Some(mail.into()),
                user_principal_name: Some(principal_name.into()),
                ..Default::default()
            };
            let profile =
                PersonProfile::from_remote(details(user), PersonCalendar::default(), None);
            assert_eq!(profile.email.as_deref(), Some(mail));
            profile.user_principal_name
        };
        assert_eq!(
            user_principal_name("ada@example.com", "1001@corp.example.com").as_deref(),
            Some("1001@corp.example.com")
        );
        assert_eq!(
            user_principal_name("Ada@Example.com", "ada@example.com"),
            None
        );
        assert_eq!(
            user_principal_name(
                "ada@other.example",
                "ada_other.example#EXT#@example.onmicrosoft.com"
            ),
            None
        );
    }

    #[test]
    fn presence_fills_availability_note_and_out_of_office() {
        let presence = PresenceStatus {
            availability: "DoNotDisturb".into(),
            note: Some(StatusNote {
                text: "Focus".into(),
                show_when_messaged: false,
                expires_at: None,
                mentions: Vec::new(),
            }),
            out_of_office: true,
            out_of_office_note: Some("Away until Monday".into()),
            ..PresenceStatus::default()
        };
        let profile = PersonProfile::from_remote(
            details(UserProfile::default()),
            PersonCalendar {
                time_zone: Some("UTC".into()),
                ..Default::default()
            },
            Some(presence),
        );
        assert_eq!(profile.availability, Some(Availability::DoNotDisturb));
        assert_eq!(profile.status_message.as_deref(), Some("Focus"));
        assert_eq!(profile.out_of_office.as_deref(), Some("Away until Monday"));
        assert_eq!(profile.calendar.time_zone.as_deref(), Some("UTC"));
    }
}
