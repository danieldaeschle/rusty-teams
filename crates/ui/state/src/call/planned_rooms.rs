//! The breakout rooms the organizer sets up from the calendar, before the meeting.

use std::collections::HashMap;

use calling::breakout_rooms::{InvitedPerson, MeetingEvent, can_get_room};
use calling::{MeetingOptions, MeetingRooms, MeetingTarget, RoomPerson, RoomsRequest};
use chatsvc::{CalendarEvent, UserProfile};
use chrono::{DateTime, Utc};
use tokio::sync::oneshot;

use crate::app_state::AppState;
use crate::runtime;

const ACCOUNT_PREFIX: &str = "8:orgid:";
/// The meeting of a channel has other people than the invited ones, and its thread ends otherwise.
const MEETING_THREAD: &str = "19:meeting_";

/// Who is invited to a meeting, for its rooms.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct InvitedPeople {
    /// Without the people who run the meeting: they go to every room.
    pub assignable: Vec<(RoomPerson, String)>,
    /// Who the organizer can choose to manage the rooms.
    pub presenters: Vec<(RoomPerson, String)>,
    names: HashMap<String, String>,
}

impl InvitedPeople {
    pub fn new(
        invited: &[InvitedPerson],
        profiles: &[UserProfile],
        options: &MeetingOptions,
        organizer_id: &str,
    ) -> Self {
        let organizer = format!("{ACCOUNT_PREFIX}{organizer_id}");
        let runs = |mri: &str| {
            let mut co_organizers = options.current_co_organizers.iter();
            co_organizers.any(|person| person.mri == mri)
        };
        let presents = |mri: &str| match options.presenters.as_str() {
            "Everyone" | "EveryoneInCompany" => true,
            "OrganizerOnly" => false,
            _ => (options.specified_presenters.iter()).any(|person| person.mri == mri),
        };
        let mut people = InvitedPeople::default();
        for person in invited {
            let Some((mri, name)) = known(person, profiles) else {
                continue;
            };
            if mri == organizer || !can_get_room(&mri) || people.names.contains_key(&mri) {
                continue;
            }
            people.names.insert(mri.clone(), name.clone());
            let room_person = RoomPerson {
                mri: mri.clone(),
                upn: Some(person.email.clone()),
            };
            if mri.starts_with(ACCOUNT_PREFIX) && (runs(&mri) || presents(&mri)) {
                people.presenters.push((room_person.clone(), name.clone()));
            }
            if !runs(&mri) {
                people.assignable.push((room_person, name));
            }
        }
        people
    }

    /// The presenters, and the managers from before who present no more.
    pub fn manager_choices(&self, managers: &[RoomPerson]) -> Vec<(RoomPerson, Option<String>)> {
        let others = managers.iter().filter(|manager| {
            let mut presenters = self.presenters.iter();
            presenters.all(|(person, _)| person.mri != manager.mri)
        });
        let others = others.map(|manager| {
            let name = self.name(&manager.mri).or(manager.upn.as_deref());
            (manager.clone(), name.map(str::to_owned))
        });
        let presenters = self.presenters.iter().cloned();
        let presenters = presenters.map(|(person, name)| (person, Some(name)));
        presenters.chain(others).collect()
    }

    pub fn name(&self, mri: &str) -> Option<&str> {
        self.names.get(mri).map(String::as_str)
    }
}

/// The Teams id and the name of somebody invited. Teams leaves out who has no id.
fn known(person: &InvitedPerson, profiles: &[UserProfile]) -> Option<(String, String)> {
    let same = |address: &Option<String>| {
        (address.as_ref()).is_some_and(|address| address.eq_ignore_ascii_case(&person.email))
    };
    let id = person.mri.as_deref().map(user_id);
    let profile = profiles.iter().find(|profile| {
        id == Some(profile.user_id.as_str())
            || same(&profile.email)
            || same(&profile.user_principal_name)
    });
    let mri = match (&person.mri, profile) {
        (Some(mri), _) => mri.clone(),
        (None, Some(profile)) if profile.user_id.contains(':') => profile.user_id.clone(),
        (None, Some(profile)) => format!("{ACCOUNT_PREFIX}{}", profile.user_id),
        (None, None) => return None,
    };
    let name = profile.and_then(|profile| profile.display_name.clone());
    Some((mri, name.unwrap_or_else(|| person.email.clone())))
}

fn user_id(mri: &str) -> &str {
    mri.strip_prefix(ACCOUNT_PREFIX).unwrap_or(mri)
}

/// The meeting whose rooms the user may set up now: an own one with invited people that is not
/// over yet.
pub fn planned_rooms_target(event: &CalendarEvent, now: DateTime<Utc>) -> Option<MeetingTarget> {
    if !event.is_meeting() || (event.end <= now && !event.series) {
        return None;
    }
    super::schedule::options_target(event)
        .filter(|target| target.thread_id.starts_with(MEETING_THREAD))
}

fn event_of(event: &CalendarEvent) -> MeetingEvent {
    let uid = event.ical_uid.clone().filter(|uid| !uid.is_empty());
    uid.map_or_else(
        || MeetingEvent::Id(event.object_id.clone()),
        MeetingEvent::ICalUid,
    )
}

impl AppState {
    /// Like Teams, the rooms of a running meeting are managed inside it.
    pub fn is_meeting_running(&self, thread_id: &str) -> bool {
        self.running_meeting(thread_id).is_some() || self.is_in_meeting_of(thread_id)
    }

    /// `rooms` is what the demo changes; Teams has its own.
    pub fn event_rooms(
        &self,
        target: MeetingTarget,
        request: RoomsRequest,
        rooms: Option<MeetingRooms>,
    ) -> oneshot::Receiver<Result<MeetingRooms, String>> {
        let (sender, receiver) = oneshot::channel();
        if self.mode.demo {
            let mut rooms = rooms.unwrap_or_default();
            super::demo::demo_rooms(&mut rooms, request);
            let _ = sender.send(Ok(rooms));
            return receiver;
        }
        let Some(launcher) = self.call_launcher.clone() else {
            let _ = sender.send(Err(app_base::ui_locale::tr("calls.notice.not_connected")));
            return receiver;
        };
        runtime::spawn(async move {
            let _ = sender.send(launcher.event_rooms(&target, &request).await);
        });
        receiver
    }

    pub fn event_invited_people(
        &self,
        target: MeetingTarget,
        event: &CalendarEvent,
    ) -> oneshot::Receiver<Result<InvitedPeople, String>> {
        let (sender, receiver) = oneshot::channel();
        if self.mode.demo {
            let _ = sender.send(Ok(demo_invited(event)));
            return receiver;
        }
        let Some(launcher) = self.call_launcher.clone() else {
            let _ = sender.send(Err(app_base::ui_locale::tr("calls.notice.not_connected")));
            return receiver;
        };
        let event = event_of(event);
        runtime::spawn(async move {
            let _ = sender.send(launcher.invited_people(&target, &event).await);
        });
        receiver
    }
}

fn demo_invited(event: &CalendarEvent) -> InvitedPeople {
    let others = event.attendees.iter();
    let others = others.filter(|person| !event.is_organizer(person));
    let (invited, profiles): (Vec<_>, Vec<_>) = others
        .map(|person| {
            let first = person.name.split(' ').next().unwrap_or_default();
            let user_id = format!("demo-{}", first.to_lowercase());
            let email = format!("{}@example.com", first.to_lowercase());
            let invited = InvitedPerson {
                email: email.clone(),
                mri: Some(format!("{ACCOUNT_PREFIX}{user_id}")),
            };
            let profile = serde_json::json!([
                {"objectId": user_id, "displayName": person.name, "email": email}
            ]);
            (
                invited,
                chatsvc::user_profiles::parse_user_profiles(&profile),
            )
        })
        .unzip();
    InvitedPeople::new(
        &invited,
        &profiles.concat(),
        &super::demo::demo_options(),
        "demo-me",
    )
}

#[cfg(test)]
mod tests {
    use chatsvc::ResponseType;
    use chrono::Duration;

    use super::*;

    fn invited(email: &str, mri: Option<&str>) -> InvitedPerson {
        InvitedPerson {
            email: email.into(),
            mri: mri.map(str::to_owned),
        }
    }

    fn options(presenters: &str) -> MeetingOptions {
        let person = |id: &str| serde_json::json!({"mri": format!("8:orgid:{id}")});
        MeetingOptions::from_response(&serde_json::json!({"options": [
            {"name": "AutoAdmittedUsers", "currentValue": "Everyone"},
            {"name": "PresenterOption", "currentValue": presenters},
            {"name": "AllowMeetingChat", "currentValue": "Enabled"},
            {"name": "CoOrganizers", "isLocked": true, "selectedPeople": [person("cora")]},
            {"name": "SpecifiedPresenters", "selectedPeople": [person("ana")]},
        ]}))
        .unwrap()
    }

    fn names(people: &[(RoomPerson, String)]) -> Vec<&str> {
        people.iter().map(|(_, name)| name.as_str()).collect()
    }

    #[test]
    fn everybody_invited_gets_a_room_but_who_runs_the_meeting() {
        let list = [
            invited("me@example.com", Some("8:orgid:me")),
            invited("cora@example.com", Some("8:orgid:cora")),
            invited("bo@example.com", Some("8:orgid:bo")),
            invited("bo.old@example.com", Some("8:orgid:bo")),
            invited("Ana@example.com", None),
            invited("nobody@example.com", None),
            invited("live@example.com", Some("8:live:somebody")),
        ];
        let profiles = chatsvc::user_profiles::parse_user_profiles(&serde_json::json!([
            {"objectId": "ana", "displayName": "Ana Costa", "email": "ana@example.com"},
            {"objectId": "cora", "displayName": "Cora Lind", "email": "cora@example.com"},
        ]));
        let people = InvitedPeople::new(&list, &profiles, &options("Everyone"), "me");
        assert_eq!(names(&people.assignable), ["bo@example.com", "Ana Costa"]);
        assert_eq!(
            people.assignable[1].0,
            RoomPerson {
                mri: "8:orgid:ana".into(),
                upn: Some("Ana@example.com".into()),
            }
        );
        assert_eq!(people.name("8:orgid:cora"), Some("Cora Lind"));
        assert_eq!(
            names(&people.presenters),
            ["Cora Lind", "bo@example.com", "Ana Costa"]
        );
        let left = RoomPerson {
            mri: "8:orgid:left".into(),
            upn: Some("left@example.com".into()),
        };
        let choices = people.manager_choices(&[people.presenters[1].0.clone(), left]);
        assert_eq!(choices.len(), 4);
        assert_eq!(choices[3].1.as_deref(), Some("left@example.com"));
        let presenters = |option| {
            let people = InvitedPeople::new(&list, &profiles, &options(option), "me");
            names(&people.presenters).join(", ")
        };
        assert_eq!(presenters("OrganizerOnly"), "Cora Lind");
        assert_eq!(presenters("SpecifiedPeople"), "Cora Lind, Ana Costa");
    }

    #[test]
    fn rooms_are_set_up_for_an_own_meeting_that_is_not_over() {
        let now = Utc::now();
        let own = CalendarEvent {
            online: true,
            response: ResponseType::Organizer,
            join_url: Some(super::super::agenda::demo_join_url("one")),
            start: now + Duration::hours(1),
            end: now + Duration::hours(2),
            ..CalendarEvent::default()
        };
        let target = |event: &CalendarEvent| planned_rooms_target(event, now);
        assert_eq!(target(&own).unwrap().thread_id, "19:meeting_one@thread.v2");
        let change = |change: fn(&mut CalendarEvent)| {
            let mut event = own.clone();
            change(&mut event);
            event
        };
        assert!(target(&change(|event| event.response = ResponseType::Accepted)).is_none());
        assert!(target(&change(|event| event.cancelled = true)).is_none());
        assert!(target(&change(|event| event.appointment = Some(true))).is_none());
        let over = change(|event| event.end = event.start - Duration::hours(3));
        assert!(target(&over).is_none());
        let series = CalendarEvent {
            series: true,
            ..over
        };
        assert!(target(&series).is_some());
        let channel = change(|event| {
            let url = event.join_url.take().unwrap_or_default();
            event.join_url = Some(url.replace("meeting_one%40thread.v2", "one%40thread.tacv2"));
        });
        assert!(target(&channel).is_none());
    }

    #[test]
    fn a_meeting_is_named_by_its_ical_id() {
        let mut event = CalendarEvent {
            object_id: "object".into(),
            ical_uid: Some("uid".into()),
            ..CalendarEvent::default()
        };
        assert_eq!(event_of(&event), MeetingEvent::ICalUid("uid".into()));
        event.ical_uid = Some(String::new());
        assert_eq!(event_of(&event), MeetingEvent::Id("object".into()));
    }
}
