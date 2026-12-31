use std::collections::{HashMap, HashSet};

use gpui_kit::*;
use teams_core::{TeamMemberChange, TeamMemberOutcome};

use crate::app_state::{AppEvent, AppState};
use crate::manage_team_channels::TeamChannelsPage;
use crate::manage_team_requests::TeamRequests;
use crate::manage_team_settings::TeamSettingsPage;
use crate::manage_team_tags::{TagPeople, TagsLoad, TeamPageTab};
use crate::runtime;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TeamMember {
    pub user_id: Option<String>,
    pub name: String,
    pub email: Option<String>,
    pub owner: bool,
    pub guest: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MembersLoad {
    Loading,
    Loaded(Vec<TeamMember>),
    Failed(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ManageTeam {
    pub team_id: String,
    pub team_name: String,
    pub members: MembersLoad,
    pub tab: TeamPageTab,
    pub tags: TagsLoad,
    /// Who is in a tag, for the tags that were opened.
    pub tag_people: HashMap<String, TagPeople>,
    pub open_tags: HashSet<String>,
    pub requests: TeamRequests,
    pub settings: TeamSettingsPage,
    pub channels: TeamChannelsPage,
    pub archived: bool,
}

#[derive(Debug, Default, PartialEq, Eq)]
pub struct MemberGroups<'a> {
    pub owners: Vec<&'a TeamMember>,
    pub others: Vec<&'a TeamMember>,
}

pub fn member_groups<'a>(members: &'a [TeamMember], query: &str) -> MemberGroups<'a> {
    let query = query.trim().to_lowercase();
    let mut matching: Vec<&TeamMember> = members
        .iter()
        .filter(|member| {
            query.is_empty()
                || member.name.to_lowercase().contains(&query)
                || member
                    .email
                    .as_deref()
                    .is_some_and(|email| email.to_lowercase().contains(&query))
        })
        .collect();
    matching.sort_by_cached_key(|member| store::name_sort_key(&member.name));
    let (owners, others) = matching.into_iter().partition(|member| member.owner);
    MemberGroups { owners, others }
}

fn team_member(member: graph::Member) -> TeamMember {
    TeamMember {
        name: member.name().to_owned(),
        owner: member.is_owner(),
        guest: member.is_guest(),
        user_id: member.user_id,
        email: member.email.filter(|email| !email.is_empty()),
    }
}

/// Only an owner changes roles and removes people.
pub fn can_change_team_members(members: &[TeamMember], my_user_id: Option<&str>) -> bool {
    my_user_id.is_some()
        && members
            .iter()
            .any(|member| member.owner && member.user_id.as_deref() == my_user_id)
}

/// The entry as it was before, to put it back when Teams refuses.
fn change_member(
    members: &mut Vec<TeamMember>,
    user_id: &str,
    change: TeamMemberChange,
) -> Option<TeamMember> {
    let index = members
        .iter()
        .position(|member| member.user_id.as_deref() == Some(user_id))?;
    let before = members[index].clone();
    match change {
        TeamMemberChange::MakeOwner => members[index].owner = true,
        TeamMemberChange::MakeMember => members[index].owner = false,
        TeamMemberChange::Remove => {
            members.remove(index);
        }
    }
    Some(before)
}

fn restore_member(members: &mut Vec<TeamMember>, before: TeamMember) {
    members.retain(|member| member.user_id != before.user_id);
    members.push(before);
}

impl AppState {
    pub fn change_team_member(
        &mut self,
        user_id: &str,
        change: TeamMemberChange,
        cx: &mut Context<Self>,
    ) {
        let Some(engine) = self.chat_action_engine(cx) else {
            return;
        };
        let Some(open) = self.manage_team.as_mut() else {
            return;
        };
        let MembersLoad::Loaded(members) = &mut open.members else {
            return;
        };
        let last_owner = change == TeamMemberChange::MakeMember
            && members.iter().filter(|member| member.owner).count() == 1;
        if last_owner {
            let notice = app_base::ui_locale::tr("state.team.last_owner");
            self.raise_notice(notice, None, cx);
            return;
        }
        let Some(before) = change_member(members, user_id, change) else {
            return;
        };
        let team_id = open.team_id.clone();
        self.changed(cx);
        let Some(engine) = engine else {
            return;
        };
        let (team, user_id) = (team_id.clone(), user_id.to_owned());
        let receiver =
            runtime::spawn(async move { engine.change_team_member(&team, &user_id, change).await });
        let log = self.diagnostics.clone();
        cx.spawn(async move |this, cx| {
            let notice = match receiver.await {
                Ok(Ok(TeamMemberOutcome::Changed)) => return,
                Ok(Ok(TeamMemberOutcome::LastOwner)) => "state.team.last_owner",
                Ok(Err(error)) => {
                    log.record(format!("manage team: change failed: {error}"));
                    "state.team.change_failed"
                }
                Err(_) => "state.team.change_failed",
            };
            this.update(cx, |state, cx| {
                if let Some(open) = state.manage_team.as_mut()
                    && open.team_id == team_id
                    && let MembersLoad::Loaded(members) = &mut open.members
                {
                    restore_member(members, before);
                }
                state.raise_notice(app_base::ui_locale::tr(notice), None, cx);
                state.changed(cx);
            })
            .ok();
        })
        .detach();
    }

    pub fn open_manage_team(&mut self, team_id: &str, cx: &mut Context<Self>) {
        let mut teams = self.sidebar.teams.iter();
        let Some(team) = teams.find(|team| team.team.id == team_id) else {
            return;
        };
        let team_name = team.team.name.clone();
        let archived = crate::team_admin::is_archived(team);
        self.quick_view = None;
        self.search_page = None;
        self.contacts.open = false;
        self.organization = None;
        self.document = None;
        self.app_page = None;
        self.join_teams = None;
        self.page_news.clear();
        self.manage_team = Some(ManageTeam {
            team_id: team_id.to_owned(),
            team_name,
            members: MembersLoad::Loading,
            tab: TeamPageTab::Members,
            tags: TagsLoad::Loading,
            tag_people: HashMap::new(),
            open_tags: HashSet::new(),
            requests: TeamRequests::default(),
            settings: TeamSettingsPage::default(),
            channels: TeamChannelsPage::default(),
            archived,
        });
        cx.emit(AppEvent::Sidebar);
        cx.notify();
        self.load_team_members(team_id, cx);
        self.check_join_requests(team_id, cx);
    }

    fn load_team_members(&mut self, team_id: &str, cx: &mut Context<Self>) {
        if self.mode.demo {
            self.finish_member_load(team_id, Ok(crate::demo::team_members()), cx);
            return;
        }
        let Some(engine) = self.engine.clone() else {
            self.finish_member_load(
                team_id,
                Err(app_base::ui_locale::tr("state.team.not_connected")),
                cx,
            );
            return;
        };
        let lookup = team_id.to_owned();
        let receiver = runtime::spawn(async move { engine.team_members(&lookup).await });
        let team_id = team_id.to_owned();
        cx.spawn(async move |this, cx| {
            let result = match receiver.await {
                Ok(Ok(members)) => Ok(members.into_iter().map(team_member).collect()),
                Ok(Err(error)) => Err(error.to_string()),
                Err(error) => Err(error.to_string()),
            };
            this.update(cx, |state, cx| {
                state.finish_member_load(&team_id, result, cx)
            })
            .ok();
        })
        .detach();
    }

    pub fn add_team_members(&mut self, added: Vec<TeamMember>, cx: &mut Context<Self>) {
        let Some(engine) = self.chat_action_engine(cx) else {
            return;
        };
        let Some(team_id) = self.manage_team.as_ref().map(|open| open.team_id.clone()) else {
            return;
        };
        let Some(engine) = engine else {
            self.show_added_members(&team_id, added, cx);
            return;
        };
        let user_ids: Vec<String> = added
            .iter()
            .filter_map(|member| member.user_id.clone())
            .collect();
        let team = team_id.clone();
        let receiver =
            runtime::spawn(async move { engine.add_team_members(&team, &user_ids).await });
        cx.spawn(async move |this, cx| {
            let answer = receiver.await;
            this.update(cx, |state, cx| match answer {
                Ok(Ok(0)) => state.show_added_members(&team_id, added, cx),
                Ok(Ok(refused)) => {
                    let count = refused.to_string();
                    let notice =
                        app_base::ui_locale::tr_with("state.team.not_added", &[("count", &count)]);
                    state.raise_notice(notice, None, cx);
                    state.load_team_members(&team_id, cx);
                }
                Ok(Err(error)) => {
                    state
                        .diagnostics
                        .record(format!("manage team: add failed: {error}"));
                    let notice = app_base::ui_locale::tr("state.team.change_failed");
                    state.raise_notice(notice, None, cx);
                }
                Err(_) => {}
            })
            .ok();
        })
        .detach();
    }

    /// Graph lists new members only after a while, so the page adds them itself.
    pub(crate) fn show_added_members(
        &mut self,
        team_id: &str,
        added: Vec<TeamMember>,
        cx: &mut Context<Self>,
    ) {
        if let Some(open) = self.manage_team.as_mut()
            && open.team_id == team_id
            && let MembersLoad::Loaded(members) = &mut open.members
        {
            for member in added {
                if !members.iter().any(|known| known.user_id == member.user_id) {
                    members.push(member);
                }
            }
        }
        self.changed(cx);
    }

    fn finish_member_load(
        &mut self,
        team_id: &str,
        result: Result<Vec<TeamMember>, String>,
        cx: &mut Context<Self>,
    ) {
        let Some(manage_team) = self
            .manage_team
            .as_mut()
            .filter(|open| open.team_id == team_id)
        else {
            return;
        };
        let mut user_ids = Vec::new();
        manage_team.members = match result {
            Ok(members) => {
                user_ids = members
                    .iter()
                    .filter_map(|member| member.user_id.clone())
                    .collect();
                MembersLoad::Loaded(members)
            }
            Err(error) => {
                self.diagnostics
                    .record(format!("manage team: members failed: {error}"));
                MembersLoad::Failed(app_base::ui_locale::tr("state.team.members_failed"))
            }
        };
        self.request_avatars(user_ids, cx);
        self.changed(cx);
    }

    pub fn close_manage_team(&mut self, cx: &mut Context<Self>) {
        if self.manage_team.take().is_some() {
            cx.emit(AppEvent::Sidebar);
            cx.notify();
        }
    }
}

#[cfg(test)]
mod tests {
    use teams_core::TeamMemberChange;

    use super::{
        MemberGroups, TeamMember, can_change_team_members, change_member, member_groups,
        restore_member, team_member,
    };

    fn member(name: &str, email: Option<&str>, owner: bool) -> TeamMember {
        TeamMember {
            user_id: Some(name.to_lowercase()),
            name: name.to_owned(),
            email: email.map(str::to_owned),
            owner,
            guest: false,
        }
    }

    #[test]
    fn owners_come_first_and_each_group_is_sorted_by_name() {
        let members = [
            member("tobias", None, false),
            member("Mara", None, true),
            member("Anna", None, false),
            member("Bert", None, true),
        ];
        let groups = member_groups(&members, "");
        let names = |group: &[&TeamMember]| {
            group
                .iter()
                .map(|member| member.name.clone())
                .collect::<Vec<_>>()
        };
        assert_eq!(names(&groups.owners), ["Bert", "Mara"]);
        assert_eq!(names(&groups.others), ["Anna", "tobias"]);
    }

    #[test]
    fn search_matches_name_or_email_ignoring_case() {
        let members = [
            member("Mara Lindqvist", Some("mara@example.com"), true),
            member("Jonas Ortega", Some("j.ortega@example.com"), false),
        ];
        assert_eq!(member_groups(&members, "LIND").owners.len(), 1);
        assert_eq!(member_groups(&members, "ortega@").others.len(), 1);
        assert_eq!(member_groups(&members, "nobody"), MemberGroups::default());
    }

    #[test]
    fn graph_roles_mark_owners() {
        let graph_member = |roles: &[&str]| graph::Member {
            id: None,
            user_id: Some("u".to_owned()),
            tenant_id: None,
            display_name: Some("Name".to_owned()),
            email: Some(String::new()),
            roles: roles.iter().map(|role| (*role).to_owned()).collect(),
        };
        assert!(team_member(graph_member(&["owner"])).owner);
        let guest = team_member(graph_member(&["guest"]));
        assert!(guest.guest && !guest.owner);
        assert_eq!(team_member(graph_member(&[])).email, None);
    }

    #[test]
    fn only_an_owner_changes_the_members() {
        let members = [member("Mara", None, true), member("Anna", None, false)];
        assert!(can_change_team_members(&members, Some("mara")));
        assert!(!can_change_team_members(&members, Some("anna")));
        assert!(!can_change_team_members(&members, None));
    }

    #[test]
    fn a_refused_change_puts_the_member_back() {
        let before = vec![member("Mara", None, true), member("Anna", None, false)];
        for change in [TeamMemberChange::MakeOwner, TeamMemberChange::Remove] {
            let mut members = before.clone();
            let entry = change_member(&mut members, "anna", change).unwrap();
            assert_ne!(members, before);
            restore_member(&mut members, entry);
            assert_eq!(members, before);
        }
        assert_eq!(
            change_member(&mut before.clone(), "nobody", TeamMemberChange::Remove),
            None
        );
    }
}
