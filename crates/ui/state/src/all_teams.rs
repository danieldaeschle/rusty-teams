//! The page with all teams of the user.

use std::collections::HashSet;

use gpui_kit::{Context, Task};
use teams_core::{ActivityRange, ReceivedInvitation, TeamsAbout, TeamsActivity};

use crate::account_context::TeamsContext;
use crate::app_state::{AppEvent, AppState};
use crate::manage_team_tags::TeamPageTab;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum AllTeamsTab {
    #[default]
    Teams,
    Invites,
    Analytics,
}

#[derive(Debug, Default)]
pub enum TabLoad<T> {
    #[default]
    Loading,
    Loaded(T),
    Failed,
}

impl<T> TabLoad<T> {
    pub fn loaded(&self) -> Option<&T> {
        match self {
            TabLoad::Loaded(loaded) => Some(loaded),
            _ => None,
        }
    }
}

#[derive(Default)]
pub struct AllTeams {
    pub about: TeamsAbout,
    pub tab: AllTeamsTab,
    pub invites: TabLoad<Vec<ReceivedInvitation>>,
    /// Invites the user declined. They stay in the list and say so.
    pub declined: HashSet<String>,
    /// The invite whose teams to pick from are being read.
    pub accepting: Option<String>,
    pub(crate) removed: HashSet<String>,
    pub(crate) invites_read: Option<Task<()>>,
    pub range: ActivityRange,
    pub activity: TabLoad<TeamsActivity>,
    pub(crate) activity_read: Option<Task<()>>,
}

impl AppState {
    /// Teams leaves the page out for somebody who is only a guest in the organization.
    pub fn supports_all_teams(&self) -> bool {
        self.mode.context != TeamsContext::Personal
            && !(self.orgs.active_guest()).is_some_and(|org| !org.member)
    }

    pub fn open_all_teams(&mut self, cx: &mut Context<Self>) {
        if !self.supports_all_teams() {
            return;
        }
        self.close_pages();
        self.all_teams = Some(AllTeams {
            about: teams_core::teams_about(&self.store),
            ..Default::default()
        });
        cx.emit(AppEvent::Sidebar);
        cx.notify();
    }

    pub fn close_all_teams(&mut self, cx: &mut Context<Self>) {
        if self.all_teams.take().is_some() {
            cx.emit(AppEvent::Sidebar);
            cx.notify();
        }
    }

    /// The channels of a team, above the list it was picked from.
    pub fn open_team_channels(&mut self, team_id: &str, cx: &mut Context<Self>) {
        self.open_manage_team(team_id, cx);
        self.show_team_tab(TeamPageTab::Channels, cx);
    }

    /// The list of teams was read again, so what Teams tells about them can be new too.
    pub(crate) fn refresh_all_teams(&mut self) {
        if let Some(open) = self.all_teams.as_mut() {
            open.about = teams_core::teams_about(&self.store);
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use gpui_kit::{AppContext as _, TestAppContext};
    use store::Store;

    use crate::app_state::{AppState, Mode};

    #[gpui_kit::test]
    fn the_list_stays_open_below_the_page_of_a_team(cx: &mut TestAppContext) {
        cx.executor().allow_parking();
        let store = Arc::new(Store::open_in_memory().unwrap());
        crate::demo::seed(&store);
        let mode = Mode {
            demo: true,
            ..Default::default()
        };
        let app = cx.new(|_| AppState::new(store, mode));
        app.update(cx, |state, cx| {
            state.reload_sidebar(cx);
            state.open_all_teams(cx);
            let team = state.sidebar.teams[0].team.id.clone();
            state.open_team_channels(&team, cx);
            assert!(state.manage_team.is_some());
            state.close_manage_team(cx);
            assert!(state.all_teams.is_some());
            state.open_join_teams(cx);
            assert!(state.all_teams.is_none());
        });
    }
}
