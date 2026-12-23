//! Who sits in the office shown for a person: their own team, or the team they belong to.

use std::sync::Arc;

use gpui_kit::Context;
use teams_core::OrgPerson;

use crate::app_state::{AppEvent, AppState};
use crate::data::{Presence, PresenceKind, presence_kind_of};
use crate::demo_profiles;
use crate::profile_state::ProfileCache;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OrgRoom {
    pub head: OrgPerson,
    /// The head's own manager, behind the door.
    pub above: Option<OrgPerson>,
    pub team: Vec<OrgPerson>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OrgOffice {
    Loading,
    /// The profile of this person could not be loaded.
    Failed(String),
    /// The directory names neither a manager nor a team.
    Alone,
    Room(OrgRoom),
}

impl OrgRoom {
    pub fn holds(&self, user_id: &str) -> bool {
        self.head.id == user_id || self.team.iter().any(|person| person.id == user_id)
    }

    fn people(&self) -> impl Iterator<Item = &OrgPerson> {
        std::iter::once(&self.head)
            .chain(&self.above)
            .chain(&self.team)
    }
}

/// Desks keep their place while people come and go, so the order is by name, not by presence.
/// `me` sits first.
fn seated(mut team: Vec<OrgPerson>, me: Option<&str>) -> Vec<OrgPerson> {
    team.sort_by_cached_key(|person| {
        (
            Some(person.id.as_str()) != me,
            person
                .display_name
                .as_deref()
                .unwrap_or_default()
                .to_lowercase(),
        )
    });
    team
}

pub fn org_office(focus: &str, profiles: &ProfileCache, me: Option<&str>) -> OrgOffice {
    let entry = profiles.get(focus);
    let Some(own) = entry.and_then(|entry| entry.profile.as_deref()) else {
        return match entry {
            Some(entry) if entry.failed && !entry.fetching => OrgOffice::Failed(focus.to_owned()),
            _ => OrgOffice::Loading,
        };
    };
    let as_person = |profile: &teams_core::PersonProfile| OrgPerson {
        id: profile.user_id.clone(),
        display_name: profile.display_name.clone(),
        job_title: profile.job_title.clone(),
    };
    if !own.direct_reports.is_empty() {
        return OrgOffice::Room(OrgRoom {
            head: as_person(own),
            above: own.manager.clone(),
            team: seated(own.direct_reports.clone(), me),
        });
    }
    let Some(manager) = own.manager.clone() else {
        return OrgOffice::Alone;
    };
    let entry = profiles.get(&manager.id);
    let (above, mut team) = match entry.and_then(|entry| entry.profile.as_deref()) {
        Some(profile) => (profile.manager.clone(), profile.direct_reports.clone()),
        // The manager is known by name, which is enough for a room of two.
        None if entry.is_some_and(|entry| entry.failed && !entry.fetching) => (None, Vec::new()),
        None => return OrgOffice::Loading,
    };
    if !team.iter().any(|person| person.id == focus) {
        team.push(as_person(own));
    }
    OrgOffice::Room(OrgRoom {
        head: manager,
        above,
        team: seated(team, me),
    })
}

impl AppState {
    pub fn open_org_office(&mut self, user_id: &str, cx: &mut Context<Self>) {
        cx.emit(AppEvent::OrgOffice(Some(user_id.to_owned())));
        cx.notify();
    }

    pub fn org_office_of(&self, focus: &str) -> OrgOffice {
        let me = self.directory.me.as_ref().map(|me| me.user_id.as_str());
        org_office(focus, &self.profiles, me)
    }

    /// Asks for whatever the office of `focus` still lacks. Safe to call on every change:
    /// nothing is asked twice, and a failed profile waits for a retry by hand.
    pub fn load_org_office(&mut self, focus: &str, cx: &mut Context<Self>) {
        self.load_missing_profile(focus, cx);
        let manager = self
            .profiles
            .get(focus)
            .and_then(|entry| entry.profile.as_ref())
            .filter(|profile| profile.direct_reports.is_empty())
            .and_then(|profile| Some(profile.manager.as_ref()?.id.clone()));
        if let Some(manager) = manager {
            self.load_missing_profile(&manager, cx);
        }
        let OrgOffice::Room(room) = self.org_office_of(focus) else {
            return;
        };
        let people: Vec<String> = room.people().map(|person| person.id.clone()).collect();
        self.request_presence(people, cx);
        self.request_report_counts(room.team.into_iter().map(|person| person.id), cx);
    }

    fn load_missing_profile(&mut self, user_id: &str, cx: &mut Context<Self>) {
        let untouched = self
            .profiles
            .get(user_id)
            .is_none_or(|entry| entry.profile.is_none() && !entry.fetching && !entry.failed);
        if untouched {
            self.request_profile(user_id, false, cx);
        }
    }

    fn request_report_counts(
        &mut self,
        user_ids: impl Iterator<Item = String>,
        cx: &mut Context<Self>,
    ) {
        let wanted: Vec<String> = user_ids
            .filter(|user_id| {
                let entry = self.profiles.entry(user_id.clone()).or_default();
                entry.profile.is_none() && !std::mem::replace(&mut entry.reports_asked, true)
            })
            .collect();
        if wanted.is_empty() {
            return;
        }
        if self.mode.demo {
            for user_id in wanted {
                let count = demo_profiles::profile(&user_id).map(|it| it.direct_reports.len());
                let crowd = demo_profiles::support_profile(&user_id).map(Arc::new);
                let entry = self.profiles.entry(user_id).or_default();
                entry.reports = count;
                entry.profile = crowd;
            }
            self.changed(cx);
            return;
        }
        let Some(engine) = self.engine.clone() else {
            return;
        };
        let ids = wanted.clone();
        let answer = crate::runtime::spawn(async move { engine.direct_report_counts(&ids).await });
        cx.spawn(async move |this, cx| {
            // Without the counts a team is still found by opening the person.
            let Ok(Ok(counts)) = answer.await else {
                return;
            };
            this.update(cx, |state, cx| {
                for (user_id, count) in wanted.into_iter().zip(counts) {
                    state.profiles.entry(user_id).or_default().reports = count;
                }
                state.changed(cx);
            })
            .ok();
        })
        .detach();
    }

    /// How many people report to this person, 0 while unknown.
    pub fn team_size(&self, user_id: &str) -> usize {
        self.profiles.get(user_id).map_or(0, |entry| {
            entry
                .profile
                .as_ref()
                .map(|profile| profile.direct_reports.len())
                .or(entry.reports)
                .unwrap_or(0)
        })
    }

    /// The live presence, or what the profile said while there is none.
    pub fn person_presence(&self, user_id: &str) -> Presence {
        let presence = self.directory.presence_of(user_id);
        let availability = || {
            let profile = self.profiles.get(user_id)?.profile.as_ref()?;
            profile.availability
        };
        match presence {
            Presence::Live(kind) if kind != PresenceKind::Unknown => presence,
            _ => availability().map_or(presence, |availability| {
                Presence::Live(presence_kind_of(availability))
            }),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::demo::{DEMO_USER_ID, PRIYA_ID};
    use crate::profile_state::ProfileEntry;

    fn cache(ids: &[&str]) -> ProfileCache {
        ids.iter()
            .map(|id| {
                let entry = ProfileEntry {
                    profile: demo_profiles::profile(id).map(Arc::new),
                    ..Default::default()
                };
                (id.to_string(), entry)
            })
            .collect()
    }

    fn failed(user_id: &str) -> (String, ProfileEntry) {
        let entry = ProfileEntry {
            failed: true,
            ..Default::default()
        };
        (user_id.to_owned(), entry)
    }

    fn room(office: OrgOffice) -> OrgRoom {
        match office {
            OrgOffice::Room(room) => room,
            other => panic!("no room: {other:?}"),
        }
    }

    #[test]
    fn a_manager_heads_the_room_of_the_own_team_and_i_sit_first() {
        let room = room(org_office(
            PRIYA_ID,
            &cache(&[PRIYA_ID]),
            Some(DEMO_USER_ID),
        ));
        assert_eq!(room.head.id, PRIYA_ID);
        assert_eq!(room.above.unwrap().id, demo_profiles::HENRIK_ID);
        let names: Vec<_> = room
            .team
            .iter()
            .filter_map(|person| person.display_name.as_deref())
            .collect();
        assert_eq!(
            names,
            ["Dana Demo", "Jonas Ortega", "Sofia Marin", "Tobias Klein"]
        );
    }

    #[test]
    fn someone_without_a_team_sits_in_the_room_of_their_manager() {
        assert_eq!(
            org_office(DEMO_USER_ID, &cache(&[DEMO_USER_ID]), None),
            OrgOffice::Loading
        );
        let profiles = cache(&[DEMO_USER_ID, PRIYA_ID]);
        let room = room(org_office(DEMO_USER_ID, &profiles, None));
        assert_eq!(room.head.id, PRIYA_ID);
        assert!(room.holds(DEMO_USER_ID));
    }

    #[test]
    fn failures_leave_a_room_of_two_or_a_retry() {
        let mut profiles = cache(&[DEMO_USER_ID]);
        profiles.extend([failed(PRIYA_ID)]);
        let room = room(org_office(DEMO_USER_ID, &profiles, None));
        assert_eq!((room.head.id.as_str(), room.team.len()), (PRIYA_ID, 1));
        assert_eq!(
            org_office(PRIYA_ID, &profiles, None),
            OrgOffice::Failed(PRIYA_ID.to_owned())
        );
    }

    #[test]
    fn a_person_without_manager_and_team_is_alone() {
        let mut profile = demo_profiles::profile(DEMO_USER_ID).unwrap();
        profile.manager = None;
        let mut profiles = ProfileCache::new();
        profiles.entry("solo".to_owned()).or_default().profile = Some(Arc::new(profile));
        assert_eq!(org_office("solo", &profiles, None), OrgOffice::Alone);
    }
}
