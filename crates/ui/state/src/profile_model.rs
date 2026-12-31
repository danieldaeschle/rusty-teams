use std::time::{Duration, Instant};

use app_base::format::{Zone, clock_label};
use app_base::ui_locale::tr_with;
use app_call_model::agenda::day_heading;
use chrono::{DateTime, Utc};
use teams_core::{
    PersonProfile, PresenceStatus, StatusMention, WorkLocation, local_time, next_available,
};

pub const PROFILE_MAX_AGE: Duration = Duration::from_secs(10 * 60);

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ContactKind {
    Email,
    Chat,
    WorkPhone,
    MobilePhone,
    Office,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ContactRow {
    pub kind: ContactKind,
    pub value: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StatusBox {
    pub text: String,
    pub out_of_office: bool,
    pub mentions: Vec<StatusMention>,
}

pub fn status_line(availability: &str, local_time: Option<&str>) -> String {
    match (availability.is_empty(), local_time) {
        (false, Some(time)) => app_base::ui_locale::tr_with(
            "state.profile.status_local_time",
            &[("availability", availability), ("time", time)],
        ),
        (false, None) => availability.to_owned(),
        (true, Some(time)) => {
            app_base::ui_locale::tr_with("state.profile.local_time", &[("time", time)])
        }
        (true, None) => String::new(),
    }
}

pub fn local_time_label(profile: &PersonProfile, now: DateTime<Utc>) -> Option<String> {
    let zone = profile.calendar.time_zone.as_deref()?;
    Some(app_base::format::clock_label(&local_time(zone, now)?))
}

/// In the time of the person, as the local time beside it.
pub fn work_hours_label(profile: &PersonProfile) -> Option<String> {
    let hours = profile.calendar.working_hours.as_ref()?;
    let range = format!(
        "{} – {}",
        clock_label(&hours.start),
        clock_label(&hours.end)
    );
    let range = tr_with("state.profile.local_time", &[("time", &range)]);
    Some(tr_with("state.profile.work_hours", &[("time", &range)]))
}

/// In the time of the user. Nothing while the person is out of office: their calendar can be empty.
pub fn next_available_label(
    profile: &PersonProfile,
    now: DateTime<Utc>,
    zone: impl Into<Zone>,
) -> Option<String> {
    if profile.out_of_office.is_some() {
        return None;
    }
    let zone = zone.into();
    let time = zone.at(next_available(&profile.calendar, now)?);
    let (day, today) = (time.date_naive(), zone.at(now).date_naive());
    let when = if day == today {
        clock_label(&time)
    } else {
        format!("{}, {}", day_heading(day, today), clock_label(&time))
    };
    Some(tr_with("state.profile.next_available", &[("time", &when)]))
}

pub fn work_location_label(location: WorkLocation) -> String {
    crate::own_status::work_location_label(Some(location))
}

pub fn status_box(profile: &PersonProfile) -> Option<StatusBox> {
    if let Some(text) = &profile.out_of_office {
        let text = match text.trim() {
            "" => app_base::ui_locale::tr("state.presence.out_of_office"),
            text => text.to_owned(),
        };
        return Some(StatusBox {
            text,
            out_of_office: true,
            mentions: Vec::new(),
        });
    }
    profile.status_message.clone().map(|text| StatusBox {
        text,
        out_of_office: false,
        mentions: profile.status_mentions.clone(),
    })
}

/// Overlays the signed-in user's live `PresenceStatus` onto a cached profile so
/// active status messages, out-of-office notes, and work location edits appear at once.
pub fn overlay_own_status(profile: &PersonProfile, status: &PresenceStatus) -> PersonProfile {
    overlay_own_status_at(profile, status, chrono::Utc::now())
}

pub fn overlay_own_status_at(
    profile: &PersonProfile,
    status: &PresenceStatus,
    now: chrono::DateTime<chrono::Utc>,
) -> PersonProfile {
    let note = status
        .note
        .as_ref()
        .filter(|note| note.expires_at.is_none_or(|expires| expires > now));
    PersonProfile {
        status_message: note.map(|note| note.text.clone()),
        status_mentions: note.map(|note| note.mentions.clone()).unwrap_or_default(),
        out_of_office: status
            .out_of_office
            .then(|| status.out_of_office_note.clone().unwrap_or_default()),
        work_location: status.work_location,
        ..profile.clone()
    }
}

pub fn contact_rows(profile: &PersonProfile) -> Vec<ContactRow> {
    let present = |value: &Option<String>| {
        let value = value.as_deref().map(str::trim)?;
        (!value.is_empty()).then(|| value.to_owned())
    };
    let mut rows = Vec::new();
    let mut push = |kind: ContactKind, value: Option<String>| {
        if let Some(value) = value {
            rows.push(ContactRow { kind, value });
        }
    };
    push(ContactKind::Email, present(&profile.email));
    push(ContactKind::Chat, present(&profile.user_principal_name));
    for phone in &profile.work_phones {
        push(ContactKind::WorkPhone, present(&Some(phone.clone())));
    }
    push(ContactKind::MobilePhone, present(&profile.mobile_phone));
    push(ContactKind::Office, present(&profile.office_location));
    rows
}

pub fn has_organization(profile: &PersonProfile) -> bool {
    profile.manager.is_some() || !profile.direct_reports.is_empty()
}

pub fn mailto_url(email: &str) -> String {
    format!("mailto:{email}")
}

pub fn is_stale(fetched_at: Instant, now: Instant) -> bool {
    now.duration_since(fetched_at) >= PROFILE_MAX_AGE
}

#[cfg(test)]
mod tests {
    use chrono::TimeZone;
    use teams_core::{OrgPerson, WorkLocationKind, WorkLocationSource};

    use super::*;

    fn profile() -> PersonProfile {
        PersonProfile {
            user_id: "u".into(),
            display_name: Some("Ada".into()),
            job_title: None,
            department: None,
            company: None,
            office_location: None,
            email: None,
            user_principal_name: None,
            work_phones: Vec::new(),
            mobile_phone: None,
            manager: None,
            direct_reports: Vec::new(),
            calendar: Default::default(),
            availability: None,
            status_message: None,
            status_mentions: Vec::new(),
            out_of_office: None,
            work_location: None,
        }
    }

    #[test]
    fn status_line_joins_availability_and_local_time() {
        assert_eq!(
            status_line("Available", Some("14:35")),
            "Available - 14:35 local time"
        );
        assert_eq!(status_line("Busy", None), "Busy");
        assert_eq!(status_line("", Some("09:05")), "09:05 local time");
        assert_eq!(status_line("", None), "");
    }

    #[test]
    fn local_time_needs_a_known_zone() {
        let now = Utc.with_ymd_and_hms(2026, 10, 9, 12, 0, 0).unwrap();
        let mut person = profile();
        assert_eq!(local_time_label(&person, now), None);
        person.calendar.time_zone = Some("W. Europe Standard Time".into());
        assert_eq!(local_time_label(&person, now).as_deref(), Some("14:00"));
        person.calendar.time_zone = Some("Unknown Zone".into());
        assert_eq!(local_time_label(&person, now), None);
    }

    #[test]
    fn the_card_says_when_somebody_works_and_can_be_reached_again() {
        let mut person = profile();
        let now = Utc.with_ymd_and_hms(2026, 10, 9, 16, 0, 0).unwrap();
        let utc = chrono::FixedOffset::east_opt(0).unwrap();
        assert_eq!(work_hours_label(&person), None);
        assert_eq!(next_available_label(&person, now, utc), None);
        let hour = |hour| chrono::NaiveTime::from_hms_opt(hour, 0, 0).unwrap();
        person.calendar.working_hours = Some(teams_core::MailboxWorkingHours {
            days: vec![chrono::Weekday::Fri, chrono::Weekday::Sat],
            start: hour(9),
            end: hour(20),
            time_zone: Some("UTC".into()),
            locale: None,
        });
        assert_eq!(
            work_hours_label(&person).as_deref(),
            Some("Work hours: 09:00 – 20:00 local time")
        );
        let until = |day, hour| {
            let end = Utc.with_ymd_and_hms(2026, 10, day, hour, 0, 0).unwrap();
            Some(vec![(now, end)])
        };
        person.calendar.busy = until(9, 18);
        let label = |person: &PersonProfile| next_available_label(person, now, utc);
        assert_eq!(label(&person).as_deref(), Some("Next available: 18:00"));
        person.calendar.busy = until(9, 21);
        assert_eq!(
            label(&person).as_deref(),
            Some("Next available: Tomorrow, 09:00")
        );
        person.calendar.busy = until(11, 0);
        assert!(label(&person).unwrap().contains("Fri"));
        person.out_of_office = Some(String::new());
        assert_eq!(label(&person), None);
    }

    #[test]
    fn work_location_labels_follow_the_source() {
        let at = |kind, source| work_location_label(WorkLocation { kind, source });
        assert_eq!(
            at(WorkLocationKind::Office, WorkLocationSource::Set),
            "In the office"
        );
        assert_eq!(
            at(WorkLocationKind::Office, WorkLocationSource::Scheduled),
            "Planned in the office"
        );
        assert_eq!(
            at(WorkLocationKind::Office, WorkLocationSource::Verified),
            "Checked in to the office"
        );
        assert_eq!(
            at(WorkLocationKind::Remote, WorkLocationSource::Set),
            "Working remotely"
        );
        assert_eq!(
            at(WorkLocationKind::Remote, WorkLocationSource::Scheduled),
            "Planned to work remotely"
        );
    }

    #[test]
    fn out_of_office_replaces_the_status_message() {
        let mut person = profile();
        person.status_message = Some("Focus".into());
        assert_eq!(
            status_box(&person),
            Some(StatusBox {
                text: "Focus".into(),
                out_of_office: false,
                mentions: Vec::new(),
            })
        );
        person.out_of_office = Some("Back Monday".into());
        assert_eq!(
            status_box(&person),
            Some(StatusBox {
                text: "Back Monday".into(),
                out_of_office: true,
                mentions: Vec::new(),
            })
        );
        person.out_of_office = Some(" ".into());
        assert_eq!(status_box(&person).unwrap().text, "Out of office");
    }

    #[test]
    fn overlay_own_status_applies_note_and_out_of_office() {
        use teams_core::{StatusNote, WorkLocationKind, WorkLocationSource};

        let base = profile();
        let status = PresenceStatus {
            availability: "Available".into(),
            forced: None,
            note: Some(StatusNote {
                text: "Focusing".into(),
                expires_at: None,
                show_when_messaged: false,
                mentions: Vec::new(),
            }),
            out_of_office: true,
            out_of_office_note: Some("Back Monday".into()),
            work_location: Some(WorkLocation {
                kind: WorkLocationKind::Remote,
                source: WorkLocationSource::Set,
            }),
            ..PresenceStatus::default()
        };
        let merged = overlay_own_status(&base, &status);
        assert_eq!(merged.status_message.as_deref(), Some("Focusing"));
        assert_eq!(merged.out_of_office.as_deref(), Some("Back Monday"));
        assert_eq!(merged.work_location, status.work_location);
        assert_eq!(status_box(&merged).unwrap().text, "Back Monday");
        assert!(status_box(&merged).unwrap().out_of_office);

        let cleared = PresenceStatus {
            out_of_office: false,
            out_of_office_note: None,
            ..status
        };
        let merged = overlay_own_status(&base, &cleared);
        assert_eq!(status_box(&merged).unwrap().text, "Focusing");
        assert!(!status_box(&merged).unwrap().out_of_office);

        let now = chrono::Utc.with_ymd_and_hms(2026, 7, 1, 12, 0, 0).unwrap();
        let expired = PresenceStatus {
            note: Some(StatusNote {
                text: "Old note".into(),
                expires_at: Some(now - chrono::Duration::seconds(1)),
                show_when_messaged: false,
                mentions: Vec::new(),
            }),
            ..cleared
        };
        let merged = overlay_own_status_at(&base, &expired, now);
        assert_eq!(merged.status_message, None);
    }

    #[test]
    fn contact_rows_hide_empty_fields() {
        let mut person = profile();
        person.email = Some("ada@example.com".into());
        person.work_phones = vec!["+49 1".into(), " ".into()];
        person.mobile_phone = Some(String::new());
        person.office_location = Some("Berlin".into());
        let kinds: Vec<ContactKind> = contact_rows(&person)
            .into_iter()
            .map(|row| row.kind)
            .collect();
        assert_eq!(
            kinds,
            vec![
                ContactKind::Email,
                ContactKind::WorkPhone,
                ContactKind::Office
            ]
        );
        assert!(contact_rows(&profile()).is_empty());
    }

    #[test]
    fn the_chat_address_follows_the_email() {
        let mut person = profile();
        person.email = Some("ada@example.com".into());
        person.user_principal_name = Some("1001@corp.example.com".into());
        person.mobile_phone = Some("+49 2".into());
        let row = |kind, value: &str| ContactRow {
            kind,
            value: value.into(),
        };
        assert_eq!(
            contact_rows(&person),
            [
                row(ContactKind::Email, "ada@example.com"),
                row(ContactKind::Chat, "1001@corp.example.com"),
                row(ContactKind::MobilePhone, "+49 2"),
            ]
        );
    }

    #[test]
    fn organization_needs_a_manager_or_reports() {
        let mut person = profile();
        assert!(!has_organization(&person));
        person.direct_reports.push(OrgPerson::default());
        assert!(has_organization(&person));
    }

    #[test]
    fn profiles_go_stale_after_ten_minutes() {
        let start = Instant::now();
        assert!(!is_stale(start, start + Duration::from_secs(599)));
        assert!(is_stale(start, start + Duration::from_secs(600)));
    }
}
