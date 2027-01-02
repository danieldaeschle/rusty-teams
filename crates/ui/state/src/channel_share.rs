//! Sharing a shared channel from the channel menu: with people, with the team of somebody else, or
//! with a team of the user.

use app_base::ui_locale::{tr, tr_with};
use gpui_kit::*;
use teams_core::{ChannelShare, ShareProblem, ShareRefusal};

use crate::app_state::AppState;

/// A team of the user that a channel can be shared with.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OwnTeam {
    pub group_id: String,
    pub thread_id: String,
    pub name: String,
}

/// What Teams says about somebody the channel was not shared with.
pub fn refusal_text(problem: ShareProblem, name: &str) -> String {
    match problem {
        ShareProblem::OtherOrg => tr("channel_share.other_org"),
        ShareProblem::ExternalPolicy => tr("channel_share.external_policy"),
        ShareProblem::TooManyInvites => {
            tr_with("channel_share.too_many_invites", &[("name", name)])
        }
        ShareProblem::Guest => tr("channel_share.guest"),
        ShareProblem::Unknown => tr("channel_share.failed"),
    }
}

impl AppState {
    /// The owners of a shared channel share it, not those of the team it is in.
    pub fn can_share_channel(&self, channel_id: &str) -> bool {
        let lock = self.channel_access(channel_id).post_lock;
        let archived = matches!(
            lock,
            Some(store::ChannelLock::TeamArchived | store::ChannelLock::ChannelArchived)
        );
        !self.mode.read_only
            && (self.mode.demo || self.engine.is_some())
            && !archived
            && teams_core::teams_about(&self.store)
                .values()
                .any(|team| (team.owned_shared_channels.iter()).any(|id| id == channel_id))
    }

    /// The teams the user owns that do not see the channel yet.
    pub fn load_own_teams_to_share_with(&self, channel_id: &str, cx: &App) -> Task<Vec<OwnTeam>> {
        let about = teams_core::teams_about(&self.store);
        let mut own: Vec<OwnTeam> = (self.sidebar.teams.iter())
            .filter(|entry| entry.rights.owner)
            .filter(|entry| (about.get(&entry.team.id)).is_none_or(|team| !team.archived))
            .filter_map(|entry| {
                Some(OwnTeam {
                    thread_id: self.store.team_thread_id(&entry.team.id).ok().flatten()?,
                    group_id: entry.team.id.clone(),
                    name: entry.team.name.clone(),
                })
            })
            .collect();
        own.sort_by_cached_key(|team| team.name.to_lowercase());
        let Some(engine) = self.engine.clone().filter(|_| !self.mode.demo) else {
            return Task::ready(own);
        };
        let (channel_id, log) = (channel_id.to_owned(), self.diagnostics.clone());
        let read =
            crate::runtime::spawn(async move { engine.teams_sharing_channel(&channel_id).await });
        cx.background_spawn(async move {
            match read.await {
                Ok(Ok(sharing)) => own.retain(|team| !sharing.contains(&team.thread_id)),
                // Teams refuses a team that has the channel already.
                Ok(Err(error)) => log.record(format!("teams of a shared channel: {error}")),
                Err(_) => {}
            }
            own
        })
    }

    /// The people it did not work for, or nothing when all of it failed.
    pub fn share_channel(
        &self,
        channel_id: &str,
        with: ChannelShare,
        cx: &App,
    ) -> Task<Option<Vec<ShareRefusal>>> {
        if self.mode.demo {
            return Task::ready(Some(Vec::new()));
        }
        let Some(engine) = self.engine.clone() else {
            return Task::ready(None);
        };
        let (channel_id, log) = (channel_id.to_owned(), self.diagnostics.clone());
        let write =
            crate::runtime::spawn(async move { engine.share_channel(&channel_id, &with).await });
        cx.background_spawn(async move {
            match write.await {
                Ok(Ok(refused)) => Some(refused),
                Ok(Err(error)) => {
                    log.record(format!("share a channel: {error}"));
                    None
                }
                Err(_) => None,
            }
        })
    }
}
