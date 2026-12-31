//! The people who ask to join a private team, on the page of the team.

use std::collections::{HashMap, HashSet};

use gpui_kit::*;
use teams_core::{JoinCandidate, JoinRefusal};

use crate::app_state::AppState;
use crate::manage_team::{ManageTeam, MembersLoad, TeamMember, can_change_team_members};
use crate::manage_team_tags::TeamPageTab;
use crate::page_news::PageNews;
use crate::runtime;

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum RequestsLoad {
    #[default]
    Loading,
    Loaded(Vec<JoinCandidate>),
    Failed,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum JoinAnswer {
    Accepted,
    Denied,
    Refused(JoinRefusal),
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TeamRequests {
    /// People have to ask before they are in this team.
    pub used: bool,
    pub load: RequestsLoad,
    /// By MRI. The rows stay with the answer until the tab is opened again, as in Teams.
    pub answers: HashMap<String, JoinAnswer>,
    pub on_the_way: HashSet<String>,
}

fn answer_to(mri: &str, accept: bool, refused: &HashMap<String, JoinRefusal>) -> JoinAnswer {
    match refused.get(mri) {
        Some(refusal) => JoinAnswer::Refused(*refusal),
        None if accept => JoinAnswer::Accepted,
        None => JoinAnswer::Denied,
    }
}

impl TeamRequests {
    pub fn matching(&self, query: &str) -> Vec<&JoinCandidate> {
        let RequestsLoad::Loaded(candidates) = &self.load else {
            return Vec::new();
        };
        let query = query.trim().to_lowercase();
        candidates
            .iter()
            .filter(|candidate| candidate.name.to_lowercase().contains(&query))
            .collect()
    }

    /// Who has no answer yet.
    pub fn open(&self) -> Vec<String> {
        self.matching("")
            .into_iter()
            .map(|candidate| candidate.user_mri.clone())
            .filter(|mri| !self.answers.contains_key(mri) && !self.on_the_way.contains(mri))
            .collect()
    }

    fn names(&self, asked: &[String]) -> Vec<(String, String)> {
        let asked: HashSet<&String> = asked.iter().collect();
        let people = self.matching("").into_iter();
        people
            .filter(|person| asked.contains(&person.user_mri))
            .map(|person| (person.user_mri.clone(), person.name.clone()))
            .collect()
    }

    fn take_answers(
        &mut self,
        asked: &[String],
        accept: bool,
        refused: &HashMap<String, JoinRefusal>,
    ) -> Vec<TeamMember> {
        let mut added = Vec::new();
        for mri in asked {
            self.on_the_way.remove(mri);
            let answer = answer_to(mri, accept, refused);
            self.answers.insert(mri.clone(), answer);
            if answer == JoinAnswer::Accepted
                && let RequestsLoad::Loaded(candidates) = &self.load
                && let Some(person) = candidates.iter().find(|person| person.user_mri == *mri)
            {
                added.push(TeamMember {
                    user_id: Some(person.user_id.clone()),
                    name: person.name.clone(),
                    email: None,
                    owner: false,
                    guest: false,
                });
            }
        }
        added
    }
}

impl ManageTeam {
    /// Only the owners of a private team have this tab.
    pub fn shows_requests(&self, my_user_id: Option<&str>) -> bool {
        self.requests.used
            && matches!(
                &self.members,
                MembersLoad::Loaded(members) if can_change_team_members(members, my_user_id)
            )
    }
}

impl AppState {
    /// `false` when the conversation is in none of the user's teams.
    pub fn open_join_requests(&mut self, conversation_id: &str, cx: &mut Context<Self>) -> bool {
        let team = self.sidebar.teams.iter().find(|team| {
            let mut channels = team.channels.iter();
            channels.any(|channel| channel.id == conversation_id)
        });
        let Some(team_id) = team.map(|team| team.team.id.clone()) else {
            return false;
        };
        self.open_manage_team(&team_id, cx);
        if let Some(open) = self.manage_team.as_mut() {
            open.requests.used = true;
        }
        self.show_team_tab(TeamPageTab::PendingRequests, cx);
        true
    }

    pub(crate) fn check_join_requests(&mut self, team_id: &str, cx: &mut Context<Self>) {
        if self.mode.demo {
            if let Some(open) = self.manage_team.as_mut() {
                open.requests.used = true;
            }
            return;
        }
        let Some(engine) = self.engine.clone() else {
            return;
        };
        let team_id = team_id.to_owned();
        let lookup = team_id.clone();
        let receiver =
            runtime::spawn(async move { engine.team_asks_before_joining(&lookup).await });
        let log = self.diagnostics.clone();
        cx.spawn(async move |this, cx| {
            let used = match receiver.await {
                Ok(Ok(used)) => used,
                Ok(Err(error)) => {
                    log.record(format!("manage team: visibility failed: {error}"));
                    return;
                }
                Err(_) => return,
            };
            this.update(cx, |state, cx| {
                let open = state.manage_team.as_mut();
                if let Some(open) = open.filter(|open| open.team_id == team_id) {
                    // An opened tab stays: its activity said that somebody asks.
                    open.requests.used = used || open.tab == TeamPageTab::PendingRequests;
                    state.changed(cx);
                }
            })
            .ok();
        })
        .detach();
    }

    pub(crate) fn load_join_requests(&mut self, cx: &mut Context<Self>) {
        let Some(open) = self.manage_team.as_mut() else {
            return;
        };
        if self.mode.demo {
            // Answers given in the demo stay while the page is open.
            if open.requests.load == RequestsLoad::Loading {
                open.requests.load = RequestsLoad::Loaded(crate::demo::join_candidates());
                self.changed(cx);
            }
            return;
        }
        open.requests.load = RequestsLoad::Loading;
        open.requests.answers.clear();
        let team_id = open.team_id.clone();
        let Some(engine) = self.engine.clone() else {
            open.requests.load = RequestsLoad::Failed;
            self.changed(cx);
            return;
        };
        self.changed(cx);
        let lookup = team_id.clone();
        let receiver = runtime::spawn(async move { engine.join_candidates(&lookup).await });
        let log = self.diagnostics.clone();
        cx.spawn(async move |this, cx| {
            let load = match receiver.await {
                Ok(Ok(candidates)) => RequestsLoad::Loaded(candidates),
                Ok(Err(error)) => {
                    log.record(format!("join requests: loading failed: {error}"));
                    RequestsLoad::Failed
                }
                Err(_) => RequestsLoad::Failed,
            };
            this.update(cx, |state, cx| {
                let open = state.manage_team.as_mut();
                if let Some(open) = open.filter(|open| open.team_id == team_id) {
                    open.requests.load = load;
                    state.changed(cx);
                }
            })
            .ok();
        })
        .detach();
    }

    pub fn answer_join_request(&mut self, user_mri: &str, accept: bool, cx: &mut Context<Self>) {
        self.answer_join_requests(vec![user_mri.to_owned()], false, accept, cx);
    }

    pub fn answer_all_join_requests(&mut self, accept: bool, cx: &mut Context<Self>) {
        let open = self.manage_team.as_ref();
        let asked = open.map(|open| open.requests.open()).unwrap_or_default();
        self.answer_join_requests(asked, true, accept, cx);
    }

    fn answer_join_requests(
        &mut self,
        asked: Vec<String>,
        bulk: bool,
        accept: bool,
        cx: &mut Context<Self>,
    ) {
        let Some(engine) = self.chat_action_engine(cx) else {
            return;
        };
        let Some(open) = self.manage_team.as_mut() else {
            return;
        };
        let asked: Vec<String> = asked
            .into_iter()
            .filter(|mri| open.requests.on_the_way.insert(mri.clone()))
            .collect();
        if asked.is_empty() {
            return;
        }
        let team_id = open.team_id.clone();
        // The list can be another one when the answer comes.
        let names = open.requests.names(&asked);
        let Some(engine) = engine else {
            self.finish_join_answers(&team_id, &asked, names, accept, &HashMap::new(), cx);
            return;
        };
        self.changed(cx);
        let (team, sent) = (team_id.clone(), asked.clone());
        let receiver = runtime::spawn(async move {
            match sent.as_slice() {
                [mri] if !bulk => {
                    let refusal = engine.answer_join_request(&team, mri, accept).await?;
                    Ok(refusal
                        .map(|refusal| (mri.clone(), refusal))
                        .into_iter()
                        .collect())
                }
                mris => engine.answer_join_requests(&team, mris, accept).await,
            }
        });
        let log = self.diagnostics.clone();
        cx.spawn(async move |this, cx| {
            let answer: Result<Result<_, teams_core::Error>, _> = receiver.await;
            let refused: HashMap<String, JoinRefusal> = match answer {
                Ok(Ok(refused)) => refused,
                failed => {
                    if let Ok(Err(error)) = failed {
                        log.record(format!("join requests: the answer failed: {error}"));
                    }
                    let failed = asked.iter();
                    failed
                        .map(|mri| (mri.clone(), JoinRefusal::Other))
                        .collect()
                }
            };
            this.update(cx, |state, cx| {
                state.finish_join_answers(&team_id, &asked, names, accept, &refused, cx)
            })
            .ok();
        })
        .detach();
    }

    fn finish_join_answers(
        &mut self,
        team_id: &str,
        asked: &[String],
        names: Vec<(String, String)>,
        accept: bool,
        refused: &HashMap<String, JoinRefusal>,
        cx: &mut Context<Self>,
    ) {
        let open = self.manage_team.as_mut();
        let Some(open) = open.filter(|open| open.team_id == team_id) else {
            return;
        };
        let added = open.requests.take_answers(asked, accept, refused);
        let answered = names
            .into_iter()
            .map(|(mri, name)| (name, answer_to(&mri, accept, refused)));
        let answered = PageNews::RequestsAnswered(answered.collect());
        self.show_added_members(team_id, added, cx);
        self.tell_page(answered, cx);
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use teams_core::{JoinCandidate, JoinRefusal};

    use super::{JoinAnswer, RequestsLoad, TeamRequests};

    fn candidate(name: &str) -> JoinCandidate {
        JoinCandidate {
            user_mri: format!("8:orgid:{name}"),
            user_id: name.into(),
            name: name.into(),
            job_title: None,
            location: None,
            sponsors: Vec::new(),
        }
    }

    #[test]
    fn answered_people_are_not_asked_about_again() {
        let mut requests = TeamRequests {
            load: RequestsLoad::Loaded(vec![candidate("Anna"), candidate("Tom")]),
            ..TeamRequests::default()
        };
        let all = requests.open();
        assert_eq!(all, ["8:orgid:Anna", "8:orgid:Tom"]);
        let refused = HashMap::from([(all[1].clone(), JoinRefusal::Gone)]);
        let added = requests.take_answers(&all, true, &refused);
        assert_eq!(added.len(), 1);
        assert_eq!(added[0].user_id.as_deref(), Some("Anna"));
        assert_eq!(
            requests.answers.get(&all[1]),
            Some(&JoinAnswer::Refused(JoinRefusal::Gone))
        );
        assert!(requests.open().is_empty());
        assert_eq!(
            requests.names(&all[1..]),
            [(all[1].clone(), "Tom".to_owned())]
        );
        assert_eq!(requests.matching(" an ").len(), 1);
    }
}
