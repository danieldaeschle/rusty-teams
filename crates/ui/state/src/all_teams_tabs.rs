//! The other tabs of the page with all teams: invites for a team to somebody's shared channel, and
//! how much the teams are used.

use std::future::Future;

use app_base::ui_locale::tr;
use gpui_kit::{Context, Task};
use teams_core::{ActivityRange, InvitationState, ReceivedInvitation, TeamsActivity};

use crate::all_teams::{AllTeams, AllTeamsTab, TabLoad};
use crate::app_state::AppState;
use crate::channel_share::OwnTeam;
use crate::runtime;

/// What the user can do about an invite, in the order of Teams.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InviteGroup {
    NeedsAction,
    OwnerApproval,
}

impl InviteGroup {
    pub const ALL: [InviteGroup; 2] = [InviteGroup::NeedsAction, InviteGroup::OwnerApproval];

    pub fn of(invite: &ReceivedInvitation) -> InviteGroup {
        match invite.state {
            InvitationState::Sent | InvitationState::Validating | InvitationState::Revoked => {
                InviteGroup::NeedsAction
            }
            _ => InviteGroup::OwnerApproval,
        }
    }
}

impl AllTeams {
    fn invite_mut(&mut self, id: &str) -> Option<&mut ReceivedInvitation> {
        let TabLoad::Loaded(invites) = &mut self.invites else {
            return None;
        };
        invites.iter_mut().find(|invite| invite.id == id)
    }
}

impl AppState {
    /// Teams has no invites for somebody of another organization.
    pub fn shows_channel_invites(&self) -> bool {
        self.supports_all_teams() && self.orgs.active_guest().is_none()
    }

    pub fn show_all_teams_tab(&mut self, tab: AllTeamsTab, cx: &mut Context<Self>) {
        let allowed = tab != AllTeamsTab::Invites || self.shows_channel_invites();
        let Some(open) = self.all_teams.as_mut().filter(|_| allowed) else {
            return;
        };
        open.tab = tab;
        match tab {
            AllTeamsTab::Teams => {}
            AllTeamsTab::Invites => self.load_channel_invites(cx),
            AllTeamsTab::Analytics => self.load_teams_activity(cx),
        }
        self.changed(cx);
    }

    /// The invites on screen stay until the answer is there.
    pub fn load_channel_invites(&mut self, cx: &mut Context<Self>) {
        let (engine, demo) = (self.engine.clone(), self.mode.demo);
        let Some(open) = self.all_teams.as_mut() else {
            return;
        };
        if demo {
            // Answers given in the demo stay while the page is open.
            if open.invites.loaded().is_none() {
                open.invites = TabLoad::Loaded(crate::demo::channel_invites());
            }
            return self.changed(cx);
        }
        let Some(engine) = engine else {
            open.invites = TabLoad::Failed;
            return self.changed(cx);
        };
        if open.invites.loaded().is_none() {
            open.invites = TabLoad::Loading;
        }
        let read = async move { engine.channel_invitations().await };
        let task = self.load_tab("channel invites", read, AppState::put_invites, cx);
        if let Some(open) = self.all_teams.as_mut() {
            open.invites_read = Some(task);
        }
        self.changed(cx);
    }

    pub fn show_activity_of(&mut self, range: ActivityRange, cx: &mut Context<Self>) {
        if let Some(open) = self.all_teams.as_mut() {
            open.range = range;
            open.activity = TabLoad::Loading;
            self.load_teams_activity(cx);
        }
    }

    pub fn load_teams_activity(&mut self, cx: &mut Context<Self>) {
        let (engine, demo) = (self.engine.clone(), self.mode.demo);
        let Some(open) = self.all_teams.as_mut() else {
            return;
        };
        let range = open.range;
        if demo {
            open.activity = TabLoad::Loaded(crate::demo::teams_activity(range));
            return self.changed(cx);
        }
        let Some(engine) = engine else {
            open.activity = TabLoad::Failed;
            return self.changed(cx);
        };
        if open.activity.loaded().is_none() {
            open.activity = TabLoad::Loading;
        }
        let read = async move { engine.teams_activity(range).await };
        let task = self.load_tab("team activity", read, AppState::put_activity, cx);
        if let Some(open) = self.all_teams.as_mut() {
            open.activity_read = Some(task);
        }
        self.changed(cx);
    }

    fn put_invites(&mut self, load: TabLoad<Vec<ReceivedInvitation>>, cx: &mut Context<Self>) {
        let invites = load.loaded().into_iter().flatten();
        let people = invites.map(|invite| invite.inviter_id.clone()).collect();
        if let Some(open) = self.all_teams.as_mut() {
            // What was read before is better than an error page.
            if load.loaded().is_some() || open.invites.loaded().is_none() {
                open.invites = load;
            }
            self.request_avatars(people, cx);
        }
    }

    fn put_activity(&mut self, load: TabLoad<TeamsActivity>, _: &mut Context<Self>) {
        if let Some(open) = self.all_teams.as_mut()
            && (load.loaded().is_some() || open.activity.loaded().is_none())
        {
            open.activity = load;
        }
    }

    /// The page holds the task, so an answer never reaches a page that was closed since.
    fn load_tab<T: Send + 'static>(
        &self,
        what: &'static str,
        read: impl Future<Output = teams_core::Result<T>> + Send + 'static,
        put: fn(&mut AppState, TabLoad<T>, &mut Context<AppState>),
        cx: &mut Context<Self>,
    ) -> Task<()> {
        let (receiver, log) = (runtime::spawn(read), self.diagnostics.clone());
        cx.spawn(async move |this, cx| {
            let load = match receiver.await {
                Ok(Ok(loaded)) => TabLoad::Loaded(loaded),
                Ok(Err(error)) => {
                    log.record(format!("{what}: loading failed: {error}"));
                    TabLoad::Failed
                }
                Err(_) => TabLoad::Failed,
            };
            this.update(cx, |state, cx| {
                put(state, load, cx);
                state.changed(cx);
            })
            .ok();
        })
    }

    pub fn can_answer_invites(&self) -> bool {
        !self.mode.read_only
    }

    /// Before the teams to pick from are read. `false` when that runs already.
    pub fn start_accepting(&mut self, id: &str, cx: &mut Context<Self>) -> bool {
        let open = self.all_teams.as_mut();
        let Some(open) = open.filter(|open| open.accepting.is_none()) else {
            return false;
        };
        open.accepting = Some(id.to_owned());
        self.changed(cx);
        true
    }

    /// The teams are there. `false` when the page was closed or the invite answered meanwhile.
    pub fn may_pick_team(&mut self, id: &str, cx: &mut Context<Self>) -> bool {
        let Some(open) = self.all_teams.as_mut() else {
            return false;
        };
        if open.accepting.as_deref() != Some(id) {
            return false;
        }
        open.accepting = None;
        let declined = open.declined.contains(id);
        let waits = (open.invite_mut(id)).is_some_and(|it| it.state == InvitationState::Sent);
        self.changed(cx);
        waits && !declined
    }

    /// `false` when Teams did not take the team.
    pub fn accept_channel_invite(
        &mut self,
        id: &str,
        team: &OwnTeam,
        cx: &mut Context<Self>,
    ) -> Task<bool> {
        let Some(engine) = self.chat_action_engine(cx) else {
            return Task::ready(false);
        };
        let Some(engine) = engine else {
            self.invite_accepted(id, &team.name, cx);
            return Task::ready(true);
        };
        let (id, team) = (id.to_owned(), team.clone());
        let (invite, thread_id) = (id.clone(), team.thread_id.clone());
        let write =
            runtime::spawn(
                async move { (engine.accept_channel_invitation(&invite, &thread_id)).await },
            );
        let log = self.diagnostics.clone();
        cx.spawn(async move |this, cx| {
            let done = match write.await {
                Ok(Ok(())) => true,
                Ok(Err(error)) => {
                    log.record(format!("channel invites: accepting failed: {error}"));
                    false
                }
                Err(_) => false,
            };
            if done {
                this.update(cx, |state, cx| state.invite_accepted(&id, &team.name, cx))
                    .ok();
            }
            done
        })
    }

    /// Reading the invites again can fail, so the row moves on before that.
    fn invite_accepted(&mut self, id: &str, team_name: &str, cx: &mut Context<Self>) {
        let open = self.all_teams.as_mut();
        if let Some(invite) = open.and_then(|open| open.invite_mut(id)) {
            invite.state = InvitationState::Pending;
            invite.team_name = Some(team_name.to_owned());
        }
        self.load_channel_invites(cx);
    }

    /// The row says so right away, as in Teams.
    pub fn decline_channel_invite(&mut self, id: &str, cx: &mut Context<Self>) {
        let Some(engine) = self.chat_action_engine(cx) else {
            return;
        };
        if let Some(open) = self.all_teams.as_mut() {
            open.declined.insert(id.to_owned());
        }
        self.changed(cx);
        if let Some(engine) = engine {
            let declined = id.to_owned();
            let write = async move { engine.decline_channel_invitation(&declined).await };
            self.write_invite(id, write, cx);
        }
    }

    /// Clears one that the owner of the channel said no to.
    pub fn remove_channel_invite(&mut self, id: &str, cx: &mut Context<Self>) {
        let Some(engine) = self.chat_action_engine(cx) else {
            return;
        };
        if let Some(open) = self.all_teams.as_mut() {
            open.removed.insert(id.to_owned());
        }
        self.changed(cx);
        if let Some(engine) = engine {
            let removed = id.to_owned();
            let write = async move { engine.remove_channel_invitation(&removed).await };
            self.write_invite(id, write, cx);
        }
    }

    /// Brings the invite back when Teams did not take the answer.
    fn write_invite(
        &self,
        id: &str,
        write: impl Future<Output = teams_core::Result<()>> + Send + 'static,
        cx: &mut Context<Self>,
    ) {
        let (receiver, log) = (runtime::spawn(write), self.diagnostics.clone());
        let id = id.to_owned();
        cx.spawn(async move |this, cx| {
            match receiver.await {
                Ok(Ok(())) => return,
                Ok(Err(error)) => log.record(format!("channel invites: answer failed: {error}")),
                Err(_) => {}
            }
            this.update(cx, |state, cx| {
                if let Some(open) = state.all_teams.as_mut() {
                    open.declined.remove(&id);
                    open.removed.remove(&id);
                }
                state.raise_notice(tr("all_teams.invite_failed"), None, cx);
                state.changed(cx);
            })
            .ok();
        })
        .detach();
    }
}

impl AllTeams {
    pub fn invites_in(&self, group: InviteGroup) -> Vec<&ReceivedInvitation> {
        let invites = self.invites.loaded().into_iter().flatten();
        invites
            .filter(|invite| InviteGroup::of(invite) == group && !self.removed.contains(&invite.id))
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use gpui_kit::{AppContext as _, TestAppContext};
    use store::Store;

    use super::*;
    use crate::app_state::{Mode, test_engine};

    #[gpui_kit::test]
    async fn an_accepted_invite_is_not_asked_again_when_reading_fails(cx: &mut TestAppContext) {
        cx.executor().allow_parking();
        let store = Arc::new(Store::open_in_memory().unwrap());
        let app = cx.new(|_| AppState::new(store.clone(), Mode::default()));
        let (id, read) = app.update(cx, |state, cx| {
            state.open_all_teams(cx);
            state.engine = Some(test_engine(store));
            let invites = crate::demo::channel_invites();
            let asked = (invites.iter()).find(|it| it.state == InvitationState::Sent);
            let id = asked.unwrap().id.clone();
            state.all_teams.as_mut().unwrap().invites = TabLoad::Loaded(invites);
            state.invite_accepted(&id, "Platform", cx);
            let open = state.all_teams.as_mut().unwrap();
            (id, open.invites_read.take().unwrap())
        });
        read.await;
        app.update(cx, |state, _| {
            let invite = state.all_teams.as_mut().unwrap().invite_mut(&id).unwrap();
            assert_eq!(InviteGroup::of(invite), InviteGroup::OwnerApproval);
            assert_eq!(invite.team_name.as_deref(), Some("Platform"));
        });
    }

    #[gpui_kit::test]
    fn an_answered_invite_moves_on(cx: &mut TestAppContext) {
        let store = Arc::new(Store::open_in_memory().unwrap());
        crate::demo::seed(&store);
        let mode = Mode {
            demo: true,
            ..Default::default()
        };
        let app = cx.new(|_| AppState::new(store, mode));
        app.update(cx, |state, cx| {
            state.open_all_teams(cx);
            state.show_all_teams_tab(AllTeamsTab::Invites, cx);
            let ids = |state: &AppState, group| -> Vec<String> {
                let open = state.all_teams.as_ref().unwrap();
                let invites = open.invites_in(group).into_iter();
                invites.map(|invite| invite.id.clone()).collect()
            };
            let (asked, waiting) = (
                ids(state, InviteGroup::NeedsAction),
                ids(state, InviteGroup::OwnerApproval),
            );
            let team = OwnTeam {
                group_id: "group".into(),
                thread_id: "thread".into(),
                name: "Platform".into(),
            };
            assert!(state.start_accepting(&asked[0], cx));
            assert!(!state.start_accepting(&asked[0], cx), "a second click");
            assert!(state.may_pick_team(&asked[0], cx));
            let _ = state.accept_channel_invite(&asked[0], &team, cx);
            assert_eq!(ids(state, InviteGroup::NeedsAction), asked[1..]);
            assert!(ids(state, InviteGroup::OwnerApproval).contains(&asked[0]));
            state.decline_channel_invite(&asked[1], cx);
            let open = state.all_teams.as_ref().unwrap();
            assert!(open.declined.contains(&asked[1]), "the row stays");
            assert!(state.start_accepting(&asked[1], cx));
            assert!(!state.may_pick_team(&asked[1], cx), "declined meanwhile");
            state.remove_channel_invite(&waiting[0], cx);
            assert!(!ids(state, InviteGroup::OwnerApproval).contains(&waiting[0]));
        });
    }
}
