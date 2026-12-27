//! "Create team": offered only where the organization lets the user create teams.

use std::sync::Arc;

use app_base::ui_locale::{tr, tr_with};
use gpui_kit::*;
use teams_core::{CreateTeamOutcome, MAX_TEAM_NAME_LENGTH, TeamPrivacy};

use crate::app_state::{AppEvent, AppState};
use crate::runtime;

/// Why Teams would refuse this name, `None` when it may be tried.
pub fn team_name_problem(raw: &str) -> Option<String> {
    let name = raw.trim();
    if name.chars().count() > MAX_TEAM_NAME_LENGTH {
        return Some(tr("team_dialog.name_length"));
    }
    let lower = name.to_lowercase();
    ["http://", "https://", "www."]
        .iter()
        .any(|link| lower.contains(link))
        .then(|| tr("team_dialog.name_link"))
}

pub fn can_create_team(raw: &str) -> bool {
    !raw.trim().is_empty() && team_name_problem(raw).is_none()
}

/// What to tell about a team that was not created. `None`: it was.
fn refusal_notice(outcome: Option<&CreateTeamOutcome>) -> Option<String> {
    let key = match outcome {
        Some(CreateTeamOutcome::Created { .. }) => return None,
        Some(CreateTeamOutcome::NotAllowed) => "team_dialog.not_allowed",
        Some(CreateTeamOutcome::NameRefused) => "team_dialog.name_refused",
        Some(CreateTeamOutcome::LimitReached) => "team_dialog.limit_reached",
        None => "team_dialog.failed",
    };
    Some(tr(key))
}

impl AppState {
    pub fn can_create_teams(&self) -> bool {
        !self.mode.read_only && (self.mode.demo || self.team_creation.is_some())
    }

    /// Asked again after a full sync until Teams answers: it may not before the sign-in.
    pub(crate) fn refresh_team_creation(&mut self, cx: &mut Context<Self>) {
        let Some(engine) = self.engine.clone().filter(|_| !self.team_creation_known) else {
            return;
        };
        let asked = engine.clone();
        let receiver = runtime::spawn(async move { asked.team_creation().await });
        cx.spawn(async move |this, cx| {
            let creation = match receiver.await {
                Ok(Ok(creation)) => creation,
                Ok(Err(error)) => {
                    log::debug!("create team: the settings of the organization not read: {error}");
                    return;
                }
                Err(_) => return,
            };
            this.update(cx, |state, cx| {
                // An answer for the organization that was open before.
                if !state
                    .engine
                    .as_ref()
                    .is_some_and(|current| Arc::ptr_eq(current, &engine))
                {
                    return;
                }
                state.team_creation = creation;
                state.team_creation_known = true;
                cx.emit(AppEvent::Sidebar);
            })
            .ok();
        })
        .detach();
    }

    /// The task gives the channel to open, or what to tell the user when there is no new team.
    /// Only the dialog that waits for it opens the channel: once it is closed, the user is
    /// somewhere else.
    pub fn create_team(
        &mut self,
        name: &str,
        description: &str,
        privacy: TeamPrivacy,
        cx: &mut Context<Self>,
    ) -> Task<Result<Option<String>, String>> {
        let failed = || Task::ready(Err(refusal_notice(None).unwrap_or_default()));
        let Some(engine) = self.chat_action_engine(cx) else {
            return failed();
        };
        let Some(engine) = engine else {
            let channel_id = crate::demo::create_team(&self.store, name.trim());
            self.reload_sidebar(cx);
            return Task::ready(Ok(Some(channel_id)));
        };
        let check_name = self
            .team_creation
            .is_some_and(|creation| creation.check_name);
        let place = self.place();
        let (name, description) = (name.trim().to_owned(), description.to_owned());
        let asked = name.clone();
        let receiver = runtime::spawn(async move {
            engine
                .create_team(&asked, &description, privacy, check_name)
                .await
        });
        cx.spawn(async move |this, cx| {
            let outcome = match receiver.await {
                Ok(Ok(outcome)) => Some(outcome),
                Ok(Err(error)) => {
                    app_base::diagnostics::record(format!("create team failed: {error}"));
                    None
                }
                Err(_) => None,
            };
            if let Some(refusal) = refusal_notice(outcome.as_ref()) {
                return Err(refusal);
            }
            let Some(CreateTeamOutcome::Created { team_thread_id, .. }) = outcome else {
                return Ok(None);
            };
            let shown = this.update(cx, |state, cx| {
                let stayed = state.place() == place;
                state
                    .list_created_team(&name, &team_thread_id, cx)
                    .then_some(team_thread_id)
                    .filter(|_| stayed)
            });
            Ok(shown.ok().flatten())
        })
    }

    /// Whether the new team is in the list already.
    fn list_created_team(
        &mut self,
        name: &str,
        team_thread_id: &str,
        cx: &mut Context<Self>,
    ) -> bool {
        self.reload_sidebar(cx);
        // The thread of a team is its General channel too.
        let listed = self.store.channel(team_thread_id).ok().flatten().is_some();
        if !listed {
            let notice = tr_with("team_dialog.created_soon", &[("team", name)]);
            self.raise_notice(notice, None, cx);
        }
        listed
    }
}

#[cfg(test)]
mod tests {
    use teams_core::{CreateTeamOutcome, MAX_TEAM_NAME_LENGTH};

    use super::{can_create_team, refusal_notice, team_name_problem};

    #[test]
    fn a_team_name_is_checked_before_teams_refuses_it() {
        assert!(can_create_team(" Q&A: Planning 2027 "));
        assert!(!can_create_team("  "));
        assert!(!can_create_team(&"a".repeat(MAX_TEAM_NAME_LENGTH + 1)));
        assert!(team_name_problem("See https://example.com").is_some());
        assert!(team_name_problem("WWW.example.com").is_some());
    }

    #[test]
    fn every_refusal_has_its_own_notice() {
        let created = CreateTeamOutcome::Created {
            team_thread_id: "19:team".into(),
            group_id: None,
        };
        assert_eq!(refusal_notice(Some(&created)), None);
        let notices = [
            Some(&CreateTeamOutcome::NotAllowed),
            Some(&CreateTeamOutcome::NameRefused),
            Some(&CreateTeamOutcome::LimitReached),
            None,
        ]
        .map(|outcome| refusal_notice(outcome).unwrap());
        let distinct: std::collections::HashSet<_> = notices.iter().collect();
        assert_eq!(distinct.len(), notices.len());
    }
}
