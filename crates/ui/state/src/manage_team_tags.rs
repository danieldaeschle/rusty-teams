//! The tags on the page of a team: who is in them, and creating, renaming and deleting them.

use std::collections::{HashMap, HashSet};

use gpui_kit::*;
use teams_core::{TagChange, TagOutcome, TagPolicy, TeamTag, TeamTagSettings, TeamTags};

use crate::app_state::{AppEvent, AppState};
use crate::manage_team::{ManageTeam, MembersLoad, can_change_team_members};
use crate::runtime;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TeamPageTab {
    Members,
    Channels,
    Settings,
    Tags,
    PendingRequests,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TagsLoad {
    Loading,
    Loaded {
        policy: TagPolicy,
        team: TeamTags,
    },
    /// The organization turned tags off.
    Off,
    Failed,
}

/// One of the switches about tags in the settings of a team.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TagSetting {
    MembersManage,
    Automatic,
}

impl TagSetting {
    pub fn read(self, settings: &TeamTagSettings) -> bool {
        match self {
            TagSetting::MembersManage => !settings.only_owners_can_update,
            TagSetting::Automatic => settings.enable_automatic_tags == Some(true),
        }
    }

    fn write(self, settings: &mut TeamTagSettings, on: bool) {
        match self {
            TagSetting::MembersManage => settings.only_owners_can_update = !on,
            TagSetting::Automatic => settings.enable_automatic_tags = Some(on),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TagPeople {
    Loading,
    /// User ids, with the name Teams gave for those the team page does not know.
    Loaded(Vec<(String, Option<String>)>),
    Failed,
}

/// What is on its way. A dropped task ends, so a newer load takes the place of an older one.
#[derive(Default)]
pub struct TagLoads {
    list: Option<Task<()>>,
    people: HashMap<String, Task<()>>,
    changes: usize,
    settings: Option<Task<()>>,
}

impl ManageTeam {
    /// Returns the tags whose people have to be read again.
    fn take_tags(&mut self, loaded: TagsLoad) -> Vec<String> {
        // What is shown is better than nothing.
        if loaded == TagsLoad::Failed && matches!(self.tags, TagsLoad::Loaded { .. }) {
            return Vec::new();
        }
        self.tags = loaded;
        let listed: HashSet<String> = self
            .sorted_tags("")
            .iter()
            .map(|tag| tag.tag_id.clone())
            .collect();
        self.open_tags.retain(|tag_id| listed.contains(tag_id));
        self.tag_people.retain(|tag_id, _| listed.contains(tag_id));
        let known = self.tag_people.keys();
        let again: HashSet<&String> = known.chain(&self.open_tags).collect();
        again.into_iter().cloned().collect()
    }

    fn take_people(&mut self, tag_id: &str, people: TagPeople) {
        // Gone when the tag was deleted meanwhile.
        if let Some(shown) = self.tag_people.get_mut(tag_id)
            && (people != TagPeople::Failed || *shown == TagPeople::Loading)
        {
            *shown = people;
        }
    }

    pub fn tag_settings(&self) -> Option<&TeamTagSettings> {
        match &self.tags {
            TagsLoad::Loaded { team, .. } => team.settings.as_ref(),
            _ => None,
        }
    }

    fn show_tag_settings(&mut self, settings: TeamTagSettings) {
        if let TagsLoad::Loaded { team, .. } = &mut self.tags {
            team.settings = Some(settings);
        }
    }

    pub fn may_change_tags(&self, my_user_id: Option<&str>) -> bool {
        let (TagsLoad::Loaded { policy, team }, MembersLoad::Loaded(members)) =
            (&self.tags, &self.members)
        else {
            return false;
        };
        let me = members
            .iter()
            .find(|member| my_user_id.is_some() && member.user_id.as_deref() == my_user_id);
        me.is_some_and(|me| !me.guest)
            && policy.may_manage(can_change_team_members(members, my_user_id), team)
    }

    /// The tags in the order they are shown.
    pub fn sorted_tags(&self, query: &str) -> Vec<&TeamTag> {
        let TagsLoad::Loaded { team, .. } = &self.tags else {
            return Vec::new();
        };
        let query = query.trim().to_lowercase();
        let mut tags: Vec<&TeamTag> = team
            .tags
            .iter()
            .filter(|tag| tag.tag_name.to_lowercase().contains(&query))
            .collect();
        tags.sort_by_cached_key(|tag| store::name_sort_key(&tag.tag_name));
        tags
    }

    /// What Teams just did. `answered` is the tag as Teams tells it, if it does.
    fn apply_tag_change(&mut self, change: &TagChange, answered: Option<TeamTag>) {
        let TagsLoad::Loaded { team, .. } = &mut self.tags else {
            return;
        };
        let count = |people: usize| u32::try_from(people).ok();
        let known = |tag_id: &str, tags: &mut Vec<TeamTag>| {
            tags.iter().position(|tag| tag.tag_id == tag_id)
        };
        match change {
            TagChange::Create { people, .. } => {
                let Some(mut tag) = answered else { return };
                tag.member_count = tag.member_count.or(count(people.len()));
                team.tags.retain(|known| known.tag_id != tag.tag_id);
                self.tag_people.insert(
                    tag.tag_id.clone(),
                    TagPeople::Loaded(people.iter().map(|id| (id.clone(), None)).collect()),
                );
                team.tags.push(tag);
            }
            TagChange::Rename { tag_id, name, .. } => {
                if let Some(index) = known(tag_id, &mut team.tags) {
                    let tag = &mut team.tags[index];
                    tag.tag_name = name.clone();
                    tag.version = answered.and_then(|tag| tag.version);
                }
            }
            TagChange::Delete { tag_id } => {
                team.tags.retain(|tag| tag.tag_id != *tag_id);
                self.tag_people.remove(tag_id);
            }
            TagChange::AddPeople { tag_id, people, .. }
            | TagChange::RemovePeople { tag_id, people } => {
                let adds = matches!(change, TagChange::AddPeople { .. });
                let Some(index) = known(tag_id, &mut team.tags) else {
                    return;
                };
                let tag = &mut team.tags[index];
                tag.version = answered.as_ref().and_then(|tag| tag.version);
                tag.member_count = answered.and_then(|tag| tag.member_count);
                if let Some(TagPeople::Loaded(listed)) = self.tag_people.get_mut(tag_id) {
                    listed.retain(|(user_id, _)| !people.contains(user_id));
                    if adds {
                        listed.extend(people.iter().map(|id| (id.clone(), None)));
                    }
                    tag.member_count = count(listed.len());
                }
                // Teams drops a tag with nobody in it.
                if tag.member_count == Some(0) {
                    team.tags.remove(index);
                    self.tag_people.remove(tag_id);
                }
            }
        }
    }
}

fn refused(outcome: &TagOutcome) -> Option<&'static str> {
    match outcome {
        TagOutcome::Done(_) => None,
        TagOutcome::NameTaken => Some("state.tags.name_taken"),
        TagOutcome::NotAllowed => Some("state.tags.not_allowed"),
        TagOutcome::LimitReached => Some("state.tags.limit_reached"),
        TagOutcome::Outdated => Some("state.tags.outdated"),
    }
}

impl AppState {
    pub fn open_manage_tags(&mut self, team_id: &str, cx: &mut Context<Self>) {
        self.open_manage_team(team_id, cx);
        self.show_team_tab(TeamPageTab::Tags, cx);
    }

    pub fn show_team_tab(&mut self, tab: TeamPageTab, cx: &mut Context<Self>) {
        let Some(open) = self.manage_team.as_mut().filter(|open| open.tab != tab) else {
            return;
        };
        open.tab = tab;
        self.changed(cx);
        match tab {
            TeamPageTab::Members => {}
            TeamPageTab::Channels => self.load_team_channels(cx),
            TeamPageTab::Settings => {
                self.load_team_settings(cx);
                self.load_team_tags(cx);
            }
            TeamPageTab::Tags => self.load_team_tags(cx),
            TeamPageTab::PendingRequests => self.load_join_requests(cx),
        }
    }

    /// Shows or hides who is in a tag.
    pub fn toggle_tag(&mut self, tag_id: &str, cx: &mut Context<Self>) {
        let Some(open) = self.manage_team.as_mut() else {
            return;
        };
        if !open.open_tags.remove(tag_id) {
            open.open_tags.insert(tag_id.to_owned());
            self.load_tag_people(tag_id, cx);
        }
        self.changed(cx);
    }

    /// A change is on its way to Teams.
    pub fn changing_tags(&self) -> bool {
        self.tag_loads.changes > 0
    }

    /// Who is in the tag is being read again, so the people shown may be old.
    pub fn reading_tag(&self, tag_id: &str) -> bool {
        self.tag_loads.list.is_some() || self.tag_loads.people.contains_key(tag_id)
    }

    /// Replaces a load that is still running, whose answer may be older than the last change.
    fn load_team_tags(&mut self, cx: &mut Context<Self>) {
        let Some(open) = self.manage_team.as_mut() else {
            return;
        };
        let team_id = open.team_id.clone();
        if self.mode.demo {
            // Changes made in the demo stay while the page is open.
            if open.tags == TagsLoad::Loading {
                let mut team = TeamTags::default();
                team.tags = crate::demo::team_tags();
                team.settings = Some(TeamTagSettings::for_demo());
                let policy = TagPolicy::for_members();
                open.tags = TagsLoad::Loaded { policy, team };
                self.changed(cx);
            }
            return;
        }
        let Some(engine) = self.engine.clone() else {
            open.tags = TagsLoad::Failed;
            self.changed(cx);
            return;
        };
        let lookup = team_id.clone();
        let receiver = runtime::spawn(async move { engine.tags_to_manage(&lookup).await });
        let log = self.diagnostics.clone();
        self.tag_loads.list = Some(cx.spawn(async move |this, cx| {
            let loaded = match receiver.await {
                Ok(Ok((policy, _))) if !policy.enabled() => TagsLoad::Off,
                Ok(Ok((policy, team))) => TagsLoad::Loaded { policy, team },
                Ok(Err(error)) => {
                    log.record(format!("manage tags: loading failed: {error}"));
                    TagsLoad::Failed
                }
                Err(_) => TagsLoad::Failed,
            };
            this.update(cx, |state, cx| {
                state.tag_loads.list = None;
                let open = state.manage_team.as_mut();
                let Some(open) = open.filter(|open| open.team_id == team_id) else {
                    return;
                };
                let again = open.take_tags(loaded);
                state.changed(cx);
                for tag_id in again {
                    state.fetch_tag_people(&tag_id, cx);
                }
            })
            .ok();
        }));
    }

    pub fn load_tag_people(&mut self, tag_id: &str, cx: &mut Context<Self>) {
        let known = self.manage_team.as_ref().is_some_and(|open| {
            matches!(
                open.tag_people.get(tag_id),
                Some(TagPeople::Loading | TagPeople::Loaded(_))
            )
        });
        if !known {
            self.fetch_tag_people(tag_id, cx);
        }
    }

    /// The people shown stay until the answer is here.
    fn fetch_tag_people(&mut self, tag_id: &str, cx: &mut Context<Self>) {
        let Some(open) = self.manage_team.as_mut() else {
            return;
        };
        let (team_id, tag_id) = (open.team_id.clone(), tag_id.to_owned());
        if self.mode.demo {
            let people = crate::demo::tag_people(&tag_id).into_iter();
            let people = TagPeople::Loaded(people.map(|id| (id, None)).collect());
            open.tag_people.insert(tag_id, people);
            self.changed(cx);
            return;
        }
        let Some(engine) = self.engine.clone() else {
            return;
        };
        open.tag_people
            .entry(tag_id.clone())
            .and_modify(|people| {
                if *people == TagPeople::Failed {
                    *people = TagPeople::Loading;
                }
            })
            .or_insert(TagPeople::Loading);
        self.changed(cx);
        let (team, tag) = (team_id.clone(), tag_id.clone());
        let receiver = runtime::spawn(async move { engine.tag_members(&team, &tag).await });
        let asked = tag_id.clone();
        let log = self.diagnostics.clone();
        let load = cx.spawn(async move |this, cx| {
            let people = match receiver.await {
                Ok(Ok(people)) => TagPeople::Loaded(
                    people
                        .into_iter()
                        .map(|person| (person.user_id, person.name))
                        .collect(),
                ),
                Ok(Err(error)) => {
                    log.record(format!("manage tags: people failed: {error}"));
                    TagPeople::Failed
                }
                Err(_) => TagPeople::Failed,
            };
            this.update(cx, |state, cx| {
                state.tag_loads.people.remove(&tag_id);
                let open = state.manage_team.as_mut();
                if let Some(open) = open.filter(|open| open.team_id == team_id) {
                    open.take_people(&tag_id, people);
                    state.changed(cx);
                }
            })
            .ok();
        });
        self.tag_loads.people.insert(asked, load);
    }

    pub fn change_tag(&mut self, change: TagChange, cx: &mut Context<Self>) {
        let Some(engine) = self.chat_action_engine(cx) else {
            return;
        };
        let Some(open) = self.manage_team.as_mut() else {
            return;
        };
        let Some(engine) = engine else {
            let created = match &change {
                TagChange::Create { name, .. } => Some(TeamTag {
                    tag_id: format!("demo-{name}"),
                    tag_name: name.clone(),
                    member_count: None,
                    version: Some(1),
                }),
                _ => None,
            };
            open.apply_tag_change(&change, created);
            self.changed(cx);
            return;
        };
        let team_id = open.team_id.clone();
        self.tag_loads.changes += 1;
        self.changed(cx);
        let (team, sent) = (team_id.clone(), change.clone());
        let receiver = runtime::spawn(async move { engine.change_tag(&team, &sent).await });
        let log = self.diagnostics.clone();
        cx.spawn(async move |this, cx| {
            let answer = match receiver.await {
                Ok(Ok(outcome)) => Some(outcome),
                Ok(Err(error)) => {
                    log.record(format!("manage tags: change failed: {error}"));
                    None
                }
                Err(_) => None,
            };
            this.update(cx, |state, cx| {
                state.tag_loads.changes -= 1;
                let notice = match &answer {
                    Some(outcome) => refused(outcome),
                    None => Some("state.team.change_failed"),
                };
                if let Some(notice) = notice {
                    state.raise_notice(app_base::ui_locale::tr(notice), None, cx);
                }
                state.changed(cx);
                let open = state.manage_team.as_mut();
                let Some(open) = open.filter(|open| open.team_id == team_id) else {
                    return;
                };
                let read_again = match answer {
                    Some(TagOutcome::Done(tag)) => {
                        // Without its version a later rename would be refused.
                        let unclear = tag.as_ref().is_none_or(|tag| tag.version.is_none())
                            && !matches!(change, TagChange::Delete { .. });
                        open.apply_tag_change(&change, tag);
                        unclear || state.tag_loads.list.is_some()
                    }
                    Some(TagOutcome::Outdated) => true,
                    // Whether Teams did it is not known.
                    None => true,
                    Some(_) => false,
                };
                if read_again {
                    state.load_team_tags(cx);
                } else if let TagChange::AddPeople { tag_id, .. }
                | TagChange::RemovePeople { tag_id, .. } = &change
                    && state.tag_loads.people.contains_key(tag_id)
                {
                    // The running answer may be from before the change.
                    state.fetch_tag_people(tag_id, cx);
                }
            })
            .ok();
        })
        .detach();
    }

    pub fn changing_tag_settings(&self) -> bool {
        self.tag_loads.settings.is_some()
    }

    pub fn change_tag_setting(&mut self, setting: TagSetting, on: bool, cx: &mut Context<Self>) {
        let Some(engine) = self.chat_action_engine(cx) else {
            return;
        };
        let changing = self.changing_tag_settings();
        let Some(open) = self.manage_team.as_mut().filter(|_| !changing) else {
            return;
        };
        let Some(before) = open.tag_settings().cloned() else {
            return;
        };
        let mut wanted = before.clone();
        setting.write(&mut wanted, on);
        open.show_tag_settings(wanted.clone());
        let team_id = open.team_id.clone();
        self.changed(cx);
        let Some(engine) = engine else {
            return;
        };
        let team = team_id.clone();
        let receiver =
            runtime::spawn(async move { engine.change_tag_settings(&team, &wanted).await });
        let log = self.diagnostics.clone();
        self.tag_loads.settings = Some(cx.spawn(async move |this, cx| {
            let answer = match receiver.await {
                Ok(Ok(settings)) => Some(settings),
                Ok(Err(error)) => {
                    log.record(format!("manage tags: settings failed: {error}"));
                    None
                }
                Err(_) => None,
            };
            this.update(cx, |state, cx| {
                state.tag_loads.settings = None;
                if answer.is_none() {
                    let notice = app_base::ui_locale::tr("state.team.change_failed");
                    state.raise_notice(notice, None, cx);
                }
                state.changed(cx);
                let open = state.manage_team.as_mut();
                if let Some(open) = open.filter(|open| open.team_id == team_id) {
                    open.show_tag_settings(answer.unwrap_or(before));
                    // Automatic tags come and go, and a refused change was for an old version.
                    state.load_team_tags(cx);
                }
            })
            .ok();
        }));
    }

    /// Asked again after a full sync until Teams answers: it may not before the sign-in.
    pub(crate) fn refresh_tag_policy(&mut self, cx: &mut Context<Self>) {
        let Some(engine) = self.engine.clone().filter(|_| self.tag_policy.is_none()) else {
            return;
        };
        let asked = engine.clone();
        let receiver = runtime::spawn(async move { asked.tag_policy().await });
        cx.spawn(async move |this, cx| {
            let Ok(Ok(policy)) = receiver.await else {
                return;
            };
            this.update(cx, |state, cx| {
                // Not an answer for the organization that was open before.
                if state.is_open_engine(&engine) {
                    state.tag_policy = Some(policy);
                    cx.emit(AppEvent::Sidebar);
                }
            })
            .ok();
        })
        .detach();
    }

    /// Whether the menu of a team offers its tags. Yes until Teams says that they are off.
    pub fn offers_tags(&self) -> bool {
        self.tag_policy.as_ref().is_none_or(TagPolicy::enabled)
    }
}

#[cfg(test)]
mod tests {
    use std::collections::{HashMap, HashSet};

    use teams_core::{TagChange, TagPolicy, TeamTag, TeamTags};

    use super::{TagPeople, TagsLoad, TeamPageTab};
    use crate::manage_team::{ManageTeam, MembersLoad, TeamMember};

    fn tag(id: &str, count: u32) -> TeamTag {
        TeamTag {
            tag_id: id.into(),
            tag_name: id.into(),
            member_count: Some(count),
            version: Some(1),
        }
    }

    fn page() -> ManageTeam {
        let mut team = TeamTags::default();
        team.tags = vec![tag("release", 1), tag("Design", 2)];
        let member = |id: &str, owner, guest| TeamMember {
            user_id: Some(id.into()),
            name: id.into(),
            email: None,
            owner,
            guest,
        };
        ManageTeam {
            team_id: "team".into(),
            team_name: "Team".into(),
            members: MembersLoad::Loaded(vec![
                member("mara", true, false),
                member("anna", false, false),
                member("guest", false, true),
            ]),
            tab: TeamPageTab::Tags,
            tags: TagsLoad::Loaded {
                policy: TagPolicy::for_members(),
                team,
            },
            tag_people: HashMap::from([(
                "Design".to_owned(),
                TagPeople::Loaded(vec![("mara".into(), None), ("anna".into(), None)]),
            )]),
            open_tags: HashSet::from(["Design".to_owned()]),
            requests: Default::default(),
            settings: Default::default(),
            channels: Default::default(),
            archived: false,
        }
    }

    fn shown(page: &ManageTeam) -> Vec<(String, Option<u32>)> {
        page.sorted_tags("")
            .iter()
            .map(|tag| (tag.tag_name.clone(), tag.member_count))
            .collect()
    }

    #[test]
    fn guests_and_strangers_cannot_change_tags() {
        let page = page();
        assert!(page.may_change_tags(Some("mara")));
        assert!(page.may_change_tags(Some("anna")));
        assert!(!page.may_change_tags(Some("guest")));
        assert!(!page.may_change_tags(Some("nobody")));
        assert!(!page.may_change_tags(None));
    }

    #[test]
    fn tags_are_sorted_and_found_by_name() {
        let page = page();
        assert_eq!(
            shown(&page),
            [("Design".into(), Some(2)), ("release".into(), Some(1))]
        );
        assert_eq!(page.sorted_tags("REL").len(), 1);
    }

    #[test]
    fn a_change_shows_at_once_and_an_empty_tag_goes() {
        let mut page = page();
        page.apply_tag_change(
            &TagChange::Create {
                name: "Ops".into(),
                people: vec!["anna".into()],
            },
            Some(TeamTag {
                member_count: None,
                ..tag("Ops", 0)
            }),
        );
        page.apply_tag_change(
            &TagChange::RemovePeople {
                tag_id: "Design".into(),
                people: vec!["mara".into()],
            },
            Some(tag("Design", 1)),
        );
        page.apply_tag_change(
            &TagChange::Delete {
                tag_id: "release".into(),
            },
            None,
        );
        assert_eq!(
            shown(&page),
            [("Design".into(), Some(1)), ("Ops".into(), Some(1))]
        );
        page.apply_tag_change(
            &TagChange::RemovePeople {
                tag_id: "Design".into(),
                people: vec!["anna".into()],
            },
            None,
        );
        assert_eq!(shown(&page), [("Ops".into(), Some(1))]);
    }

    #[test]
    fn a_new_name_keeps_the_version_teams_answers() {
        let mut page = page();
        let change = TagChange::Rename {
            tag_id: "Design".into(),
            version: 1,
            name: "UX".into(),
        };
        page.apply_tag_change(
            &change,
            Some(TeamTag {
                version: Some(2),
                ..tag("Design", 2)
            }),
        );
        let tags = page.sorted_tags("ux");
        assert_eq!(tags[0].version, Some(2));
    }

    #[test]
    fn a_failed_reload_keeps_what_is_shown() {
        let mut page = page();
        let before = page.clone();
        assert!(page.take_tags(TagsLoad::Failed).is_empty());
        page.take_people("Design", TagPeople::Failed);
        assert_eq!(page, before);
        page.tag_people.insert("Design".into(), TagPeople::Loading);
        page.take_people("Design", TagPeople::Failed);
        assert_eq!(page.tag_people["Design"], TagPeople::Failed);
    }

    #[test]
    fn a_reload_reads_the_people_of_open_tags_again() {
        let mut page = page();
        page.tag_people.clear();
        let loaded = page.tags.clone();
        assert_eq!(page.take_tags(loaded), ["Design"]);
        let TagsLoad::Loaded { policy, .. } = page.tags.clone() else {
            unreachable!();
        };
        let gone = TagsLoad::Loaded {
            policy,
            team: TeamTags::default(),
        };
        assert!(page.take_tags(gone).is_empty());
        assert!(page.open_tags.is_empty());
        page.take_people("Design", TagPeople::Loaded(Vec::new()));
        assert!(page.tag_people.is_empty());
    }
}
