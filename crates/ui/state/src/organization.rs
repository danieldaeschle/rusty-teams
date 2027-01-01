//! The Organization view: a person placed in the reporting hierarchy of the org.

use std::collections::HashSet;

use gpui_kit::Context;
use teams_core::{OrgPerson, PersonProfile};

use crate::account_context::TeamsContext;
use crate::app_state::{AppEvent, AppState};
use crate::data::{Presence, presence_kind_of};
use crate::profile_state::ProfileCache;

/// The open Organization page and the person whose placement it shows.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OrganizationView {
    pub focus_user_id: String,
}

impl AppState {
    /// Whether the account's org has reporting lines to show. Teams Free has none.
    pub fn supports_organization(&self) -> bool {
        self.mode.context != TeamsContext::Personal
    }

    pub fn open_organization(&mut self, user_id: &str, cx: &mut Context<Self>) {
        if !self.supports_organization() {
            return;
        }
        if let Some(pending) = &self.prejoin {
            self.cancel_prejoin(pending.id, cx);
        }
        self.new_chat = false;
        self.quick_view = None;
        self.manage_team = None;
        self.manage_channel = None;
        self.join_teams = None;
        self.all_teams = None;
        self.document = None;
        self.search_page = None;
        self.contacts.open = false;
        self.organization = Some(OrganizationView {
            focus_user_id: user_id.to_owned(),
        });
        self.request_profile(user_id, false, cx);
        self.request_avatars(vec![user_id.to_owned()], cx);
        cx.emit(AppEvent::Organization);
        cx.notify();
    }

    pub fn close_organization(&mut self, cx: &mut Context<Self>) {
        if self.organization.take().is_some() {
            cx.emit(AppEvent::Organization);
            cx.notify();
        }
    }
}

/// The managers above `focus`, from the topmost one down to the direct manager. Stops at the
/// first profile that is not loaded yet, so the chain grows as the view fetches it.
pub fn manager_chain(profiles: &ProfileCache, focus: &str) -> Vec<OrgPerson> {
    let mut chain = Vec::new();
    let mut seen = HashSet::from([focus.to_owned()]);
    let mut current = focus.to_owned();
    loop {
        let Some(profile) = profiles
            .get(&current)
            .and_then(|entry| entry.profile.as_deref())
        else {
            break;
        };
        let Some(manager) = profile.manager.as_ref() else {
            break;
        };
        if !seen.insert(manager.id.clone()) {
            break;
        }
        current = manager.id.clone();
        chain.push(manager.clone());
    }
    chain.reverse();
    chain
}

/// A person card of the chart: a manager, the person in focus, or a direct report.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OrgCard {
    pub user_id: String,
    pub name: String,
    pub job_title: Option<String>,
    pub department: Option<String>,
    pub office_location: Option<String>,
    pub presence: Presence,
    pub is_you: bool,
    /// Direct reports count when the person's profile is loaded.
    pub direct_reports: Option<usize>,
    /// Loading this person's profile failed; the card comes from the manager's or parent's list.
    pub failed: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FocusState {
    Loading,
    Failed { user_id: String },
    Ready(OrgCard),
}

/// Everything the Organization view draws, taken from the profile cache once.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OrgChart {
    pub focus_id: String,
    pub focus: FocusState,
    /// The managers above the focus, from the topmost one down to the direct manager.
    pub managers: Vec<OrgCard>,
    /// The direct reports of the focus, sorted by name.
    pub reports: Vec<OrgCard>,
}

fn non_empty(value: Option<String>) -> Option<String> {
    value.filter(|text| !text.trim().is_empty())
}

fn presence_for(state: &AppState, user_id: &str, profile: Option<&PersonProfile>) -> Presence {
    let directory = state.directory.presence_of(user_id);
    match (directory, profile.and_then(|profile| profile.availability)) {
        (Presence::Live(kind), _) if kind != crate::data::PresenceKind::Unknown => directory,
        (_, Some(availability)) => {
            let kind = presence_kind_of(availability);
            let out_of_office = profile
                .and_then(|profile| profile.out_of_office.as_deref())
                .is_some();
            Presence::Live(kind.with_out_of_office(out_of_office))
        }
        _ => directory,
    }
}

fn is_you(state: &AppState, user_id: &str) -> bool {
    state
        .directory
        .me
        .as_ref()
        .is_some_and(|me| me.user_id == user_id)
}

fn card_for(state: &AppState, user_id: &str, fallback: Option<&OrgPerson>) -> OrgCard {
    let profile = state
        .profiles
        .get(user_id)
        .and_then(|entry| entry.profile.as_deref());
    let name = non_empty(
        profile
            .and_then(|profile| profile.display_name.clone())
            .or_else(|| fallback.and_then(|person| person.display_name.clone())),
    )
    .unwrap_or_else(|| app_base::ui_locale::tr("profile_card.unknown_person"));
    let job_title = non_empty(
        profile
            .and_then(|profile| profile.job_title.clone())
            .or_else(|| fallback.and_then(|person| person.job_title.clone())),
    );
    let department = non_empty(
        profile
            .and_then(|profile| profile.department.clone())
            .or_else(|| fallback.and_then(|person| person.department.clone())),
    );
    let office_location = non_empty(
        profile
            .and_then(|profile| profile.office_location.clone())
            .or_else(|| fallback.and_then(|person| person.office_location.clone())),
    );
    OrgCard {
        user_id: user_id.to_owned(),
        name,
        job_title,
        department,
        office_location,
        presence: presence_for(state, user_id, profile),
        is_you: is_you(state, user_id),
        direct_reports: profile.map(|profile| profile.direct_reports.len()),
        failed: state
            .profiles
            .get(user_id)
            .is_some_and(|entry| entry.failed && entry.profile.is_none()),
    }
}

fn sorted_reports(reports: &[OrgPerson]) -> Vec<OrgPerson> {
    let mut sorted = reports.to_vec();
    sorted.sort_by_key(|person| {
        person
            .display_name
            .as_deref()
            .unwrap_or_default()
            .to_lowercase()
    });
    sorted
}

/// The chart of the open Organization view, or `None` when the view is closed.
pub fn org_chart(state: &AppState) -> Option<OrgChart> {
    let focus_id = state.organization.as_ref()?.focus_user_id.clone();
    let entry = state.profiles.get(&focus_id);
    let Some(profile) = entry.and_then(|entry| entry.profile.as_deref()) else {
        let focus = if entry.is_some_and(|entry| entry.failed) {
            FocusState::Failed {
                user_id: focus_id.clone(),
            }
        } else {
            FocusState::Loading
        };
        return Some(OrgChart {
            focus_id,
            focus,
            managers: Vec::new(),
            reports: Vec::new(),
        });
    };
    let focus = FocusState::Ready(card_for(state, &focus_id, None));
    let managers = manager_chain(&state.profiles, &focus_id)
        .iter()
        .map(|person| card_for(state, &person.id, Some(person)))
        .collect();
    let reports = sorted_reports(&profile.direct_reports)
        .iter()
        .map(|person| card_for(state, &person.id, Some(person)))
        .collect();
    Some(OrgChart {
        focus_id,
        focus,
        managers,
        reports,
    })
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use gpui_kit::{AppContext as _, TestAppContext};
    use teams_core::PersonProfile;

    use super::*;
    use crate::app_state::Mode;
    use crate::profile_state::ProfileEntry;

    fn person(id: &str, name: &str) -> OrgPerson {
        OrgPerson {
            id: id.to_owned(),
            display_name: Some(name.to_owned()),
            job_title: None,
            department: None,
            office_location: None,
        }
    }

    fn person_in(id: &str, name: &str, department: &str) -> OrgPerson {
        OrgPerson {
            department: Some(department.to_owned()),
            ..person(id, name)
        }
    }

    fn profile(id: &str, manager: Option<OrgPerson>, reports: Vec<OrgPerson>) -> ProfileEntry {
        let mut entry = ProfileEntry::default();
        entry.profile = Some(Arc::new(PersonProfile {
            user_id: id.to_owned(),
            display_name: None,
            job_title: None,
            department: None,
            company: None,
            office_location: None,
            email: None,
            user_principal_name: None,
            work_phones: Vec::new(),
            mobile_phone: None,
            manager,
            direct_reports: reports,
            calendar: Default::default(),
            availability: None,
            status_message: None,
            status_mentions: Vec::new(),
            out_of_office: None,
            work_location: None,
        }));
        entry
    }

    fn state_with(focus: &str, profiles: Vec<(&str, ProfileEntry)>) -> AppState {
        let store = Arc::new(store::Store::open_in_memory().unwrap());
        let mut state = AppState::new(store, Default::default());
        state.organization = Some(OrganizationView {
            focus_user_id: focus.to_owned(),
        });
        for (id, entry) in profiles {
            state.profiles.insert(id.to_owned(), entry);
        }
        state
    }

    fn names(cards: &[OrgCard]) -> Vec<&str> {
        cards.iter().map(|card| card.name.as_str()).collect()
    }

    #[test]
    fn manager_chain_goes_from_the_top_down_to_the_direct_manager() {
        let mut profiles = ProfileCache::new();
        profiles.insert(
            "me".into(),
            profile("me", Some(person("lead", "Lead")), Vec::new()),
        );
        profiles.insert(
            "lead".into(),
            profile("lead", Some(person("vp", "VP")), vec![person("me", "Me")]),
        );
        profiles.insert(
            "vp".into(),
            profile("vp", None, vec![person("lead", "Lead")]),
        );
        let ids: Vec<String> = manager_chain(&profiles, "me")
            .into_iter()
            .map(|person| person.id)
            .collect();
        assert_eq!(ids, ["vp", "lead"]);
    }

    #[test]
    fn manager_chain_stops_at_a_profile_not_loaded_yet() {
        let mut profiles = ProfileCache::new();
        profiles.insert(
            "me".into(),
            profile("me", Some(person("lead", "Lead")), Vec::new()),
        );
        let chain = manager_chain(&profiles, "me");
        assert_eq!(chain.len(), 1);
        assert_eq!(chain[0].id, "lead");
    }

    #[test]
    fn manager_chain_ignores_a_loop() {
        let mut profiles = ProfileCache::new();
        profiles.insert("a".into(), profile("a", Some(person("b", "B")), Vec::new()));
        profiles.insert("b".into(), profile("b", Some(person("a", "A")), Vec::new()));
        let ids: Vec<String> = manager_chain(&profiles, "a")
            .into_iter()
            .map(|person| person.id)
            .collect();
        assert_eq!(ids, ["b"]);
    }

    #[test]
    fn chart_puts_managers_above_the_focus_in_order() {
        let state = state_with(
            "me",
            vec![
                (
                    "me",
                    profile("me", Some(person("lead", "Lead")), Vec::new()),
                ),
                (
                    "lead",
                    profile("lead", Some(person("vp", "VP")), vec![person("me", "Me")]),
                ),
                ("vp", profile("vp", None, vec![person("lead", "Lead")])),
            ],
        );
        let chart = org_chart(&state).unwrap();
        assert_eq!(names(&chart.managers), ["VP", "Lead"]);
        assert!(matches!(&chart.focus, FocusState::Ready(card) if card.user_id == "me"));
    }

    #[test]
    fn chart_lists_direct_reports_sorted_with_fallback_department_and_counts() {
        let state = state_with(
            "me",
            vec![
                (
                    "me",
                    profile(
                        "me",
                        None,
                        vec![
                            person_in("zoe", "Zoe", "Product"),
                            person_in("ann", "Ann", "Engineering"),
                        ],
                    ),
                ),
                (
                    "ann",
                    profile("ann", Some(person("me", "Me")), vec![person("bob", "Bob")]),
                ),
            ],
        );
        let chart = org_chart(&state).unwrap();
        assert_eq!(names(&chart.reports), ["Ann", "Zoe"]);
        assert_eq!(chart.reports[0].department.as_deref(), Some("Engineering"));
        assert_eq!(chart.reports[0].direct_reports, Some(1));
        assert_eq!(chart.reports[1].department.as_deref(), Some("Product"));
        assert_eq!(chart.reports[1].direct_reports, None);
        let FocusState::Ready(focus) = &chart.focus else {
            panic!("focus loaded");
        };
        assert_eq!(focus.direct_reports, Some(2));
    }

    #[test]
    fn chart_marks_a_failed_or_loading_focus() {
        let state = state_with("me", Vec::new());
        assert!(matches!(
            org_chart(&state).unwrap().focus,
            FocusState::Loading
        ));

        let mut failed = ProfileEntry::default();
        failed.failed = true;
        let state = state_with("me", vec![("me", failed)]);
        assert!(matches!(
            org_chart(&state).unwrap().focus,
            FocusState::Failed { ref user_id } if user_id == "me"
        ));
    }

    #[gpui_kit::test]
    fn personal_account_has_no_organization_view(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let store = Arc::new(store::Store::open_in_memory().unwrap());
        let app = cx.new(|_| {
            AppState::new(
                store,
                Mode {
                    context: TeamsContext::Personal,
                    ..Default::default()
                },
            )
        });
        app.update(cx, |state, cx| state.open_organization("me", cx));
        app.read_with(cx, |state, _| {
            assert!(state.organization.is_none());
            assert!(!state.supports_organization());
        });
    }
}
