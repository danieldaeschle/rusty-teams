//! Who sits in the office shown for a person: their own team, or the team they belong to.

use std::sync::Arc;

use gpui_kit::Context;
use teams_core::{OrgPerson, PersonProfile, ReportCount, ReportsExtent};

use crate::app_state::{AppEvent, AppState};
use crate::data::{Presence, PresenceKind, presence_kind_of};
use crate::demo_profiles;
use crate::profile_state::{Load, ProfileCache};

/// Team sizes asked for at a time.
const COUNT_GROUP: usize = 20;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OrgRoom {
    pub head: OrgPerson,
    /// The head's own manager, behind the door.
    pub above: Option<OrgPerson>,
    pub team: Vec<OrgPerson>,
    /// The team goes on, only its first people are here.
    pub more: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OrgOffice {
    Loading,
    /// Who sits here could not be loaded.
    Failed,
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
    let own = match known(focus, profiles) {
        Ok(own) => own,
        Err(office) => return office,
    };
    if !own.direct_reports.is_empty() {
        return OrgOffice::Room(OrgRoom {
            head: as_person(own),
            above: own.manager.clone(),
            team: seated(own.direct_reports.clone(), me),
            more: own.reports_extent != ReportsExtent::All,
        });
    }
    let Some(manager) = &own.manager else {
        return OrgOffice::Alone;
    };
    let boss = match known(&manager.id, profiles) {
        Ok(boss) => boss,
        Err(office) => return office,
    };
    let mut team = boss.direct_reports.clone();
    if !team.iter().any(|person| person.id == focus) {
        team.push(as_person(own));
    }
    OrgOffice::Room(OrgRoom {
        head: manager.clone(),
        above: boss.manager.clone(),
        team: seated(team, me),
        more: boss.reports_extent != ReportsExtent::All,
    })
}

fn as_person(profile: &PersonProfile) -> OrgPerson {
    OrgPerson {
        id: profile.user_id.clone(),
        display_name: profile.display_name.clone(),
        job_title: profile.job_title.clone(),
    }
}

/// The profile once it says who is on the team, else what to show instead.
fn known<'a>(user_id: &str, profiles: &'a ProfileCache) -> Result<&'a PersonProfile, OrgOffice> {
    let Some(entry) = profiles.get(user_id) else {
        return Err(OrgOffice::Loading);
    };
    let failed = match entry.profile.as_deref() {
        Some(profile) if profile.reports_extent != ReportsExtent::Unknown => return Ok(profile),
        Some(_) => entry.team == Load::Failed,
        None => entry.failed && !entry.fetching,
    };
    Err(if failed {
        OrgOffice::Failed
    } else {
        OrgOffice::Loading
    })
}

/// "100+" when only the first people were counted.
pub fn count_label(count: usize, more: bool) -> String {
    format!("{count}{}", if more { "+" } else { "" })
}

impl AppState {
    pub fn open_org_office(&mut self, user_id: &str, cx: &mut Context<Self>) {
        self.org_office_request = Some(user_id.to_owned());
        cx.emit(AppEvent::OrgOffice(true));
        cx.notify();
    }

    /// Kept until a main window takes it: the office can be asked for while there is none.
    pub fn take_org_office_request(&mut self) -> Option<String> {
        self.org_office_request.take()
    }

    pub fn org_office_of(&self, focus: &str) -> OrgOffice {
        let me = self.directory.me.as_ref().map(|me| me.user_id.as_str());
        org_office(focus, &self.profiles, me)
    }

    /// Forgets what failed around `focus`, so that walking in asks for it again.
    pub fn retry_org_office(&mut self, focus: &str, cx: &mut Context<Self>) {
        let manager = self.manager_of(focus);
        let team = match self.org_office_of(focus) {
            OrgOffice::Room(room) => room.team.into_iter().map(|person| person.id).collect(),
            _ => Vec::new(),
        };
        for user_id in std::iter::once(focus.to_owned()).chain(manager).chain(team) {
            let Some(entry) = self.profiles.get_mut(&user_id) else {
                continue;
            };
            entry.failed = false;
            if entry.team == Load::Failed {
                entry.team = Load::Idle;
            }
            if entry.count == Load::Failed {
                entry.count = Load::Idle;
            }
        }
        self.load_org_office(focus, cx);
    }

    fn manager_of(&self, user_id: &str) -> Option<String> {
        let profile = self.profiles.get(user_id)?.profile.as_ref()?;
        Some(profile.manager.as_ref()?.id.clone())
    }

    /// Asks for whatever the office of `focus` still lacks. Safe to call on every change:
    /// nothing is asked twice, and what failed waits for `retry_org_office`.
    pub fn load_org_office(&mut self, focus: &str, cx: &mut Context<Self>) {
        self.load_missing_team(focus, cx);
        let has_no_team =
            known(focus, &self.profiles).is_ok_and(|profile| profile.direct_reports.is_empty());
        if has_no_team && let Some(manager) = self.manager_of(focus) {
            self.load_missing_team(&manager, cx);
        }
        let OrgOffice::Room(room) = self.org_office_of(focus) else {
            return;
        };
        let people: Vec<String> = room.people().map(|person| person.id.clone()).collect();
        self.request_presence(people, cx);
        self.request_report_counts(room.team.into_iter().map(|person| person.id), cx);
    }

    fn load_missing_team(&mut self, user_id: &str, cx: &mut Context<Self>) {
        if !self.profiles.get(user_id).is_some_and(|entry| entry.failed) {
            // Skips what is fresh. An older profile stays on screen until the new one is here.
            self.request_profile(user_id, false, cx);
        }
        let entry = self.profiles.entry(user_id.to_owned()).or_default();
        let Some(profile) = &entry.profile else {
            return;
        };
        let complete = matches!(
            profile.reports_extent,
            ReportsExtent::All | ReportsExtent::Withheld
        );
        if (complete && !entry.team_outdated) || entry.fetching || entry.team != Load::Idle {
            return;
        }
        let Some(engine) = self.engine.clone() else {
            return;
        };
        entry.team = Load::Fetching;
        let user_id = user_id.to_owned();
        let asked = user_id.clone();
        let answer = crate::runtime::spawn(async move { engine.direct_reports(&asked).await });
        cx.spawn(async move |this, cx| {
            let team = answer.await.ok().and_then(Result::ok);
            this.update(cx, |state, cx| state.finish_team(&user_id, team, cx))
                .ok();
        })
        .detach();
    }

    /// `team` is `None` after a failure, and `Some(None)` for a list that is withheld.
    fn finish_team(
        &mut self,
        user_id: &str,
        team: Option<Option<Vec<OrgPerson>>>,
        cx: &mut Context<Self>,
    ) {
        let entry = self.profiles.entry(user_id.to_owned()).or_default();
        if let (Some(None), Some(profile)) = (&team, entry.profile.as_mut())
            && profile.reports_extent == ReportsExtent::Unknown
        {
            Arc::make_mut(profile).reports_extent = ReportsExtent::Withheld;
        }
        let (Some(Some(team)), Some(profile)) = (team, entry.profile.as_mut()) else {
            entry.team = Load::Failed;
            self.changed(cx);
            return;
        };
        entry.team = Load::Idle;
        entry.team_outdated = false;
        let people = team.iter().map(|person| person.id.clone()).collect();
        let profile = Arc::make_mut(profile);
        profile.direct_reports = team;
        profile.reports_extent = ReportsExtent::All;
        self.request_avatars(people, cx);
        self.changed(cx);
    }

    fn request_report_counts(
        &mut self,
        user_ids: impl Iterator<Item = String>,
        cx: &mut Context<Self>,
    ) {
        let wanted: Vec<String> = user_ids
            .filter(|user_id| {
                let entry = self.profiles.entry(user_id.clone()).or_default();
                entry.profile.is_none() && entry.reports.is_none() && entry.count == Load::Idle
            })
            .collect();
        if wanted.is_empty() {
            return;
        }
        if !self.mode.demo && self.engine.is_none() {
            return;
        }
        for user_id in &wanted {
            self.profiles.entry(user_id.clone()).or_default().count = Load::Fetching;
        }
        if self.mode.demo {
            for user_id in wanted {
                let count = demo_profiles::profile(&user_id).map(|profile| ReportCount {
                    count: profile.direct_reports.len(),
                    more: false,
                });
                let crowd = demo_profiles::support_profile(&user_id).map(Arc::new);
                let entry = self.profiles.entry(user_id).or_default();
                entry.reports = count;
                entry.count = if count.is_some() {
                    Load::Idle
                } else {
                    Load::Failed
                };
                entry.profile = crowd;
            }
            self.changed(cx);
            return;
        }
        let Some(engine) = self.engine.clone() else {
            return;
        };
        cx.spawn(async move |this, cx| {
            // One group after the other, so a large team does not hold up the chats. Without a
            // count a team is still found by opening the person.
            for group in wanted.chunks(COUNT_GROUP) {
                let (engine, ids) = (engine.clone(), group.to_vec());
                let answer =
                    crate::runtime::spawn(async move { engine.direct_report_counts(&ids).await });
                let counts = match answer.await {
                    Ok(Ok(counts)) => counts,
                    _ => vec![None; group.len()],
                };
                let shown = this.update(cx, |state, cx| {
                    for (user_id, count) in group.iter().zip(counts) {
                        let entry = state.profiles.entry(user_id.clone()).or_default();
                        entry.count = match count {
                            Some(_) => Load::Idle,
                            None => Load::Failed,
                        };
                        entry.reports = count;
                    }
                    state.changed(cx);
                });
                if shown.is_err() {
                    return;
                }
            }
        })
        .detach();
    }

    /// How many people report to this person. `None` for nobody and while unknown.
    pub fn team_size(&self, user_id: &str) -> Option<ReportCount> {
        let entry = self.profiles.get(user_id)?;
        let size = match &entry.profile {
            Some(profile) => ReportCount {
                count: profile.direct_reports.len(),
                more: profile.reports_extent != ReportsExtent::All,
            },
            None => entry.reports?,
        };
        (size.count > 0).then_some(size)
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
    fn a_failure_is_never_shown_as_a_small_team() {
        let mut profiles = cache(&[DEMO_USER_ID]);
        profiles.extend([failed(PRIYA_ID)]);
        assert_eq!(org_office(DEMO_USER_ID, &profiles, None), OrgOffice::Failed);
        assert_eq!(org_office(PRIYA_ID, &profiles, None), OrgOffice::Failed);

        let mut priya = demo_profiles::profile(PRIYA_ID).unwrap();
        priya.direct_reports.clear();
        priya.reports_extent = ReportsExtent::Unknown;
        let entry = profiles.get_mut(PRIYA_ID).unwrap();
        entry.failed = false;
        entry.profile = Some(Arc::new(priya));
        assert_eq!(org_office(PRIYA_ID, &profiles, None), OrgOffice::Loading);
        profiles.get_mut(PRIYA_ID).unwrap().team = Load::Failed;
        assert_eq!(org_office(PRIYA_ID, &profiles, None), OrgOffice::Failed);
    }

    #[test]
    fn a_first_page_is_marked_as_part_of_the_team() {
        let mut profiles = cache(&[PRIYA_ID]);
        let profile = profiles
            .get_mut(PRIYA_ID)
            .unwrap()
            .profile
            .as_mut()
            .unwrap();
        Arc::make_mut(profile).reports_extent = ReportsExtent::FirstPage;
        let room = room(org_office(PRIYA_ID, &profiles, None));
        assert!(room.more);
        assert_eq!(count_label(room.team.len(), room.more), "4+");
    }

    #[test]
    fn a_withheld_team_is_not_counted_as_complete() {
        let mut profiles = cache(&[DEMO_USER_ID, PRIYA_ID]);
        let priya = profiles.get_mut(PRIYA_ID).unwrap();
        let profile = Arc::make_mut(priya.profile.as_mut().unwrap());
        profile.direct_reports.clear();
        profile.reports_extent = ReportsExtent::Withheld;
        let room = room(org_office(DEMO_USER_ID, &profiles, None));
        assert_eq!(count_label(room.team.len(), room.more), "1+");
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
