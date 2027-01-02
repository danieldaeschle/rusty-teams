use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use chrono::{DateTime, NaiveTime, Utc, Weekday};
use teams_core::{
    Availability, MailboxWorkingHours, NameDetails, NameRules, OrgPerson, PersonCalendar,
    PersonProfile, WorkLocation, WorkLocationKind, WorkLocationSource,
};

use crate::demo::{DEMO_USER_ID, JONAS_ID, LEA_ID, MARA_ID, PRIYA_ID, TOBIAS_ID};

const DELAY_VARIABLE: &str = "TEAMS_DEMO_PROFILE_DELAY_MS";
const DEFAULT_DELAY: Duration = Duration::from_millis(500);
const HENRIK_ID: &str = "demo-henrik";
const SOFIA_ID: &str = "demo-sofia";
const OMAR_ID: &str = "demo-omar";
const LONG_STATUS: &str = "Heads down on the Q4 roadmap review until Thursday. Please use the Product channel for anything that can wait and call my mobile only for production incidents. Back to normal office hours next week, and I will answer open threads then.";
const OUT_OF_OFFICE: &str = "I am out of office until 20 October with limited access to email. For urgent customer matters please contact Tobias Klein.";

static TOBIAS_FAILED_ONCE: AtomicBool = AtomicBool::new(false);

fn person(id: &str, name: &str, title: &str) -> OrgPerson {
    OrgPerson {
        id: id.to_owned(),
        display_name: Some(name.to_owned()),
        job_title: Some(title.to_owned()),
        department: None,
        office_location: None,
    }
}

fn person_in(id: &str, name: &str, title: &str, department: &str) -> OrgPerson {
    OrgPerson {
        department: Some(department.to_owned()),
        ..person(id, name, title)
    }
}

/// Works from 8 to 17 o'clock on weekdays. `in_meeting` until the next half hour that is at least
/// 30 minutes away.
fn calendar(zone: &str, in_meeting: bool) -> PersonCalendar {
    let time = |hour| NaiveTime::from_hms_opt(hour, 0, 0).expect("a full hour of the day");
    let now = Utc::now();
    let step = 30 * 60;
    let end = DateTime::from_timestamp((now.timestamp() / step + 2) * step, 0).unwrap_or(now);
    PersonCalendar {
        time_zone: Some(zone.to_owned()),
        working_hours: Some(MailboxWorkingHours {
            days: vec![
                Weekday::Mon,
                Weekday::Tue,
                Weekday::Wed,
                Weekday::Thu,
                Weekday::Fri,
            ],
            start: time(8),
            end: time(17),
            time_zone: Some(zone.to_owned()),
            locale: None,
        }),
        busy: Some(if in_meeting {
            vec![(now, end)]
        } else {
            Vec::new()
        }),
    }
}

fn base(id: &str, name: &str, title: &str, department: &str) -> PersonProfile {
    let address = name.to_lowercase().replace(' ', ".");
    PersonProfile {
        user_id: id.to_owned(),
        display_name: Some(name.to_owned()),
        job_title: Some(title.to_owned()),
        department: Some(department.to_owned()),
        company: Some("Example Corp".to_owned()),
        office_location: Some("Berlin, Building A".to_owned()),
        email: Some(format!("{address}@example.com")),
        user_principal_name: None,
        work_phones: vec!["+49 30 5550 1000".to_owned()],
        mobile_phone: Some("+49 151 5550 2000".to_owned()),
        manager: None,
        direct_reports: Vec::new(),
        calendar: calendar("W. Europe Standard Time", false),
        availability: Some(Availability::Available),
        status_message: None,
        status_mentions: Vec::new(),
        out_of_office: None,
        work_location: None,
    }
}

fn henrik() -> OrgPerson {
    person_in(HENRIK_ID, "Henrik Vogt", "VP Engineering", "Engineering")
}

fn priya() -> OrgPerson {
    person_in(PRIYA_ID, "Priya Nair", "Engineering Manager", "Engineering")
}

pub fn profile(user_id: &str) -> Option<PersonProfile> {
    Some(match user_id {
        MARA_ID => PersonProfile {
            manager: Some(henrik()),
            calendar: calendar("W. Europe Standard Time", true),
            availability: Some(Availability::Busy),
            status_message: Some(LONG_STATUS.to_owned()),
            work_location: Some(WorkLocation {
                kind: WorkLocationKind::Office,
                source: WorkLocationSource::Set,
            }),
            ..base(MARA_ID, "Mara Lindqvist", "Product Owner", "Product")
        },
        JONAS_ID => PersonProfile {
            manager: Some(priya()),
            user_principal_name: Some("1001@corp.example.com".to_owned()),
            work_phones: Vec::new(),
            ..base(JONAS_ID, "Jonas Ortega", "Backend Engineer", "Engineering")
        },
        PRIYA_ID => PersonProfile {
            manager: Some(henrik()),
            direct_reports: vec![
                person_in(JONAS_ID, "Jonas Ortega", "Backend Engineer", "Engineering"),
                person_in(
                    TOBIAS_ID,
                    "Tobias Klein",
                    "Support Engineer",
                    "Customer Success",
                ),
                person_in(
                    DEMO_USER_ID,
                    "Dana Demo",
                    "Software Engineer",
                    "Engineering",
                ),
                person_in(SOFIA_ID, "Sofia Marin", "QA Engineer", "Engineering"),
            ],
            availability: Some(Availability::DoNotDisturb),
            status_message: Some("In the planning meeting, ask Jonas Ortega".to_owned()),
            status_mentions: vec![teams_core::StatusMention {
                user_id: JONAS_ID.to_owned(),
                name: "Jonas Ortega".to_owned(),
                at: 29,
            }],
            calendar: calendar("Pacific Standard Time", true),
            ..base(PRIYA_ID, "Priya Nair", "Engineering Manager", "Engineering")
        },
        LEA_ID => PersonProfile {
            manager: Some(person_in(
                OMAR_ID,
                "Omar Haddad",
                "Head of Customer Success",
                "Customer Success",
            )),
            availability: Some(Availability::Offline),
            out_of_office: Some(OUT_OF_OFFICE.to_owned()),
            calendar: calendar("GMT Standard Time", false),
            mobile_phone: None,
            ..base(
                LEA_ID,
                "Lea Schneider",
                "Customer Success Manager",
                "Customer Success",
            )
        },
        TOBIAS_ID => PersonProfile {
            manager: Some(priya()),
            availability: Some(Availability::Away),
            work_location: Some(WorkLocation {
                kind: WorkLocationKind::Remote,
                source: WorkLocationSource::Set,
            }),
            calendar: calendar("AUS Eastern Standard Time", false),
            office_location: None,
            ..base(
                TOBIAS_ID,
                "Tobias Klein",
                "Support Engineer",
                "Customer Success",
            )
        },
        DEMO_USER_ID => PersonProfile {
            manager: Some(priya()),
            ..base(
                DEMO_USER_ID,
                "Dana Demo",
                "Software Engineer",
                "Engineering",
            )
        },
        HENRIK_ID => PersonProfile {
            direct_reports: vec![
                priya(),
                person_in(MARA_ID, "Mara Lindqvist", "Product Owner", "Product"),
            ],
            ..base(HENRIK_ID, "Henrik Vogt", "VP Engineering", "Engineering")
        },
        SOFIA_ID => PersonProfile {
            manager: Some(priya()),
            ..base(SOFIA_ID, "Sofia Marin", "QA Engineer", "Engineering")
        },
        OMAR_ID => PersonProfile {
            direct_reports: vec![person_in(
                LEA_ID,
                "Lea Schneider",
                "Customer Success Manager",
                "Customer Success",
            )],
            ..base(
                OMAR_ID,
                "Omar Haddad",
                "Head of Customer Success",
                "Customer Success",
            )
        },
        _ => return None,
    })
}

pub fn name_details(user_id: &str) -> NameDetails {
    let pronouns = match user_id {
        MARA_ID | PRIYA_ID => Some("She/Her"),
        JONAS_ID => Some("He/Him"),
        _ => None,
    };
    let recording = include_bytes!("../../conversation/assets/demo-voice.m4a");
    NameDetails {
        pronouns: pronouns.map(str::to_owned),
        recording: (user_id == MARA_ID).then(|| recording.as_slice().into()),
        allowed: NameRules {
            pronouns: true,
            recording: true,
        },
    }
}

pub async fn load(user_id: String) -> Result<PersonProfile, String> {
    tokio::time::sleep(delay()).await;
    if user_id == TOBIAS_ID && !TOBIAS_FAILED_ONCE.swap(true, Ordering::SeqCst) {
        return Err("demo failure".to_owned());
    }
    profile(&user_id).ok_or_else(|| "unknown demo person".to_owned())
}

fn delay() -> Duration {
    std::env::var(DELAY_VARIABLE)
        .ok()
        .and_then(|value| value.parse().ok())
        .map_or(DEFAULT_DELAY, Duration::from_millis)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_demo_person_has_a_profile() {
        let ids = [MARA_ID, JONAS_ID, PRIYA_ID, LEA_ID, TOBIAS_ID, DEMO_USER_ID];
        for id in ids {
            let profile = profile(id).expect("demo profile");
            assert_eq!(profile.user_id, id);
        }
    }

    #[test]
    fn one_person_is_out_of_office_and_one_has_a_long_message() {
        assert!(profile(LEA_ID).unwrap().out_of_office.is_some());
        assert!(profile(MARA_ID).unwrap().status_message.unwrap().len() > 200);
    }
}
