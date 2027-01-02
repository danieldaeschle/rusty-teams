//! What just happened on the page of a team or on "Join a team", for screen readers.

use std::time::Duration;

use gpui_kit::*;

use crate::app_state::AppState;
use crate::join_teams::JoinStep;
use crate::manage_team_requests::JoinAnswer;

/// Long enough to be said. After it, coming back to the page doesn't say it again.
const KEPT: Duration = Duration::from_secs(5);

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PageNews {
    /// The people of one answer by name, and what came of it.
    RequestsAnswered(Vec<(String, JoinAnswer)>),
    /// The new code of the team, `None` when it was removed.
    TeamCode(Option<String>),
    JoiningTeam(String, JoinStep),
    JoiningWithCode(JoinStep),
}

#[derive(Debug, Default)]
pub struct RecentNews {
    /// The number tells two equal pieces of news apart.
    newest: u64,
    kept: Vec<(u64, PageNews)>,
}

impl RecentNews {
    pub fn iter(&self) -> impl Iterator<Item = &(u64, PageNews)> {
        self.kept.iter()
    }

    /// For a page that opens now: the news is about another one.
    pub(crate) fn clear(&mut self) {
        self.kept.clear();
    }
}

impl AppState {
    pub(crate) fn tell_page(&mut self, news: PageNews, cx: &mut Context<Self>) {
        self.page_news.newest += 1;
        let number = self.page_news.newest;
        self.page_news.kept.push((number, news));
        cx.notify();
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(KEPT).await;
            this.update(cx, |state, cx| {
                state.page_news.kept.retain(|(kept, _)| *kept != number);
                cx.notify();
            })
            .ok();
        })
        .detach();
    }
}
