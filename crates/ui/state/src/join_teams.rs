//! "Join a team": public teams to join and the code field.

use std::collections::HashMap;

use gpui_kit::*;
use teams_core::JoinableTeam;

use crate::app_state::{AppEvent, AppState, Selection};
use crate::page_news::PageNews;
use crate::runtime;

/// Teams searches from the third letter on.
pub const MIN_QUERY_LENGTH: usize = 3;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum JoinStep {
    Joining,
    Joined,
    Failed,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TeamsLoad {
    Loading,
    Loaded(Vec<JoinableTeam>),
    Failed,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JoinTeams {
    /// Empty while the suggested teams show.
    pub query: String,
    pub teams: TeamsLoad,
    pub steps: HashMap<String, JoinStep>,
    pub code: Option<JoinStep>,
}

impl JoinTeams {
    fn team_name(&self, group_id: &str) -> Option<String> {
        let TeamsLoad::Loaded(teams) = &self.teams else {
            return None;
        };
        let team = teams.iter().find(|team| team.group_id == group_id)?;
        Some(team.name.clone())
    }
}

/// What a typed text searches for. A short one keeps the suggested teams.
pub fn search_query(text: &str) -> &str {
    let text = text.trim();
    if text.chars().count() < MIN_QUERY_LENGTH {
        ""
    } else {
        text
    }
}

fn not_joined(teams: Vec<JoinableTeam>, joined: &[String]) -> Vec<JoinableTeam> {
    teams
        .into_iter()
        .filter(|team| !joined.contains(&team.group_id))
        .collect()
}

impl AppState {
    pub fn open_join_teams(&mut self, cx: &mut Context<Self>) {
        self.quick_view = None;
        self.search_page = None;
        self.contacts.open = false;
        self.organization = None;
        self.all_teams = None;
        self.document = None;
        self.app_page = None;
        self.manage_team = None;
        self.page_news.clear();
        self.join_teams = Some(JoinTeams {
            query: String::new(),
            teams: TeamsLoad::Loading,
            steps: HashMap::new(),
            code: None,
        });
        cx.emit(AppEvent::Sidebar);
        cx.notify();
        self.load_joinable_teams(cx);
    }

    pub fn close_join_teams(&mut self, cx: &mut Context<Self>) {
        if self.join_teams.take().is_some() {
            cx.emit(AppEvent::Sidebar);
            cx.notify();
        }
    }

    pub fn search_joinable_teams(&mut self, text: &str, cx: &mut Context<Self>) {
        let Some(open) = self.join_teams.as_mut() else {
            return;
        };
        let query = search_query(text);
        if open.query == query {
            return;
        }
        open.query = query.to_owned();
        open.teams = TeamsLoad::Loading;
        cx.notify();
        self.load_joinable_teams(cx);
    }

    fn load_joinable_teams(&mut self, cx: &mut Context<Self>) {
        let Some(query) = self.join_teams.as_ref().map(|open| open.query.clone()) else {
            return;
        };
        let Some(engine) = self.engine.clone() else {
            let teams = if self.mode.demo {
                TeamsLoad::Loaded(crate::demo::joinable_teams(&query))
            } else {
                TeamsLoad::Failed
            };
            self.show_joinable_teams(&query, teams, cx);
            return;
        };
        let asked = query.clone();
        let receiver = runtime::spawn(async move {
            engine
                .joinable_teams((!asked.is_empty()).then_some(asked.as_str()))
                .await
        });
        let log = self.diagnostics.clone();
        cx.spawn(async move |this, cx| {
            let teams = match receiver.await {
                Ok(Ok(teams)) => TeamsLoad::Loaded(teams),
                Ok(Err(error)) => {
                    log.record(format!("join team: list failed: {error}"));
                    TeamsLoad::Failed
                }
                Err(_) => TeamsLoad::Failed,
            };
            this.update(cx, |state, cx| state.show_joinable_teams(&query, teams, cx))
                .ok();
        })
        .detach();
    }

    fn show_joinable_teams(&mut self, query: &str, teams: TeamsLoad, cx: &mut Context<Self>) {
        let joined: Vec<String> = self
            .sidebar
            .teams
            .iter()
            .map(|entry| entry.team.id.clone())
            .collect();
        // An answer to an older search is late.
        let Some(open) = self.join_teams.as_mut().filter(|open| open.query == query) else {
            return;
        };
        open.teams = match teams {
            TeamsLoad::Loaded(teams) => TeamsLoad::Loaded(not_joined(teams, &joined)),
            other => other,
        };
        cx.notify();
    }

    pub fn join_public_team(&mut self, group_id: &str, cx: &mut Context<Self>) {
        let Some(engine) = self.chat_action_engine(cx) else {
            return;
        };
        let group_id = group_id.to_owned();
        // The list can be another one when the answer comes.
        let open = self.join_teams.as_ref();
        let name = open.and_then(|open| open.team_name(&group_id));
        let name = name.unwrap_or_default();
        let Some(engine) = engine else {
            self.set_join_step(group_id, name, JoinStep::Joined, cx);
            return;
        };
        self.set_join_step(group_id.clone(), name.clone(), JoinStep::Joining, cx);
        let joined = group_id.clone();
        let receiver = runtime::spawn(async move { engine.join_team(&joined).await });
        let log = self.diagnostics.clone();
        cx.spawn(async move |this, cx| {
            let step = match receiver.await {
                Ok(Ok(())) => JoinStep::Joined,
                Ok(Err(error)) => {
                    log.record(format!("join team failed: {error}"));
                    JoinStep::Failed
                }
                Err(_) => JoinStep::Failed,
            };
            this.update(cx, |state, cx| {
                state.set_join_step(group_id, name, step, cx);
                state.reload_sidebar(cx);
            })
            .ok();
        })
        .detach();
    }

    fn set_join_step(
        &mut self,
        group_id: String,
        name: String,
        step: JoinStep,
        cx: &mut Context<Self>,
    ) {
        if let Some(open) = self.join_teams.as_mut() {
            open.steps.insert(group_id, step);
            self.tell_page(PageNews::JoiningTeam(name, step), cx);
        }
        cx.notify();
    }

    pub fn join_team_with_code(&mut self, code: &str, cx: &mut Context<Self>) {
        let code = code.trim().to_owned();
        if code.is_empty() {
            return;
        }
        let Some(engine) = self.chat_action_engine(cx) else {
            return;
        };
        let Some(engine) = engine else {
            self.set_code_step(JoinStep::Failed, cx);
            return;
        };
        self.set_code_step(JoinStep::Joining, cx);
        let receiver = runtime::spawn(async move { engine.join_team_by_code(&code).await });
        cx.spawn(async move |this, cx| {
            let answer = receiver.await;
            this.update(cx, |state, cx| match answer {
                Ok(Ok(Some(team_thread_id))) => {
                    state.set_code_step(JoinStep::Joined, cx);
                    state.reload_sidebar(cx);
                    let listed = state
                        .store
                        .channel(&team_thread_id)
                        .ok()
                        .flatten()
                        .is_some();
                    if listed && state.join_teams.is_some() {
                        state.select(Selection::Channel(team_thread_id), cx);
                    }
                }
                Ok(Ok(None)) => state.set_code_step(JoinStep::Failed, cx),
                Ok(Err(error)) => {
                    state
                        .diagnostics
                        .record(format!("join team by code failed: {error}"));
                    state.set_code_step(JoinStep::Failed, cx);
                }
                Err(_) => state.set_code_step(JoinStep::Failed, cx),
            })
            .ok();
        })
        .detach();
    }

    fn set_code_step(&mut self, step: JoinStep, cx: &mut Context<Self>) {
        if let Some(open) = self.join_teams.as_mut() {
            open.code = Some(step);
            self.tell_page(PageNews::JoiningWithCode(step), cx);
        }
        cx.notify();
    }
}

#[cfg(test)]
mod tests {
    use teams_core::JoinableTeam;

    use super::{not_joined, search_query};

    #[test]
    fn a_search_starts_with_the_third_letter() {
        assert_eq!(search_query(" ab "), "");
        assert_eq!(search_query(" abc "), "abc");
        assert_eq!(search_query("\u{e4}\u{f6}\u{fc}"), "\u{e4}\u{f6}\u{fc}");
    }

    #[test]
    fn teams_the_user_is_in_are_left_out() {
        let team = |group_id: &str| JoinableTeam {
            group_id: group_id.to_owned(),
            name: group_id.to_owned(),
            description: String::new(),
        };
        let left = not_joined(vec![team("a"), team("b")], &["a".to_owned()]);
        assert_eq!(left, [team("b")]);
    }
}
