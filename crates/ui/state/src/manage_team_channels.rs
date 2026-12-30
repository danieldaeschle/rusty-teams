//! The channels on the page of a team, with the deleted ones and bringing them back.

use std::collections::HashSet;

use gpui_kit::*;
use store::{ChannelLock, ChannelRecord, SidebarTeam};
use teams_core::DeletedChannel;

use crate::app_state::AppState;
use crate::manage_team::ManageTeam;
use crate::runtime;

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum DeletedLoad {
    #[default]
    Loading,
    Loaded(Vec<DeletedChannel>),
    Failed,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TeamChannelsPage {
    pub deleted: DeletedLoad,
    /// Channels other teams share with this one.
    pub from_other_teams: HashSet<String>,
    pub restoring: HashSet<String>,
    /// How many were brought back here: a list read before that is old.
    restored: usize,
}

#[derive(Debug, Default)]
pub struct TeamChannelGroups<'a> {
    pub active: Vec<&'a ChannelRecord>,
    pub from_other_teams: Vec<&'a ChannelRecord>,
    pub deleted: Vec<&'a DeletedChannel>,
    pub archived: Vec<&'a ChannelRecord>,
}

impl TeamChannelsPage {
    pub fn groups<'a>(&'a self, team: &'a SidebarTeam, query: &str) -> TeamChannelGroups<'a> {
        let query = query.trim().to_lowercase();
        let named = |name: &str| name.to_lowercase().contains(&query);
        let mut groups = TeamChannelGroups::default();
        for channel in team.channels.iter().filter(|channel| named(&channel.name)) {
            let lock = team.channel_access(&channel.id).post_lock;
            let group = if self.from_other_teams.contains(&channel.id) {
                &mut groups.from_other_teams
            } else if lock == Some(ChannelLock::ChannelArchived) {
                &mut groups.archived
            } else {
                &mut groups.active
            };
            group.push(channel);
        }
        if let DeletedLoad::Loaded(deleted) = &self.deleted {
            groups.deleted = deleted.iter().filter(|gone| named(&gone.name)).collect();
        }
        groups
    }
}

impl AppState {
    pub(crate) fn load_team_channels(&mut self, cx: &mut Context<Self>) {
        let demo = self.mode.demo;
        let Some(open) = self.manage_team.as_mut() else {
            return;
        };
        let team_id = open.team_id.clone();
        let incoming = self.store.incoming_channels(&team_id).unwrap_or_default();
        open.channels.from_other_teams = incoming
            .into_iter()
            .map(|(channel, _)| channel.id)
            .collect();
        let Some(engine) = self.engine.clone().filter(|_| !demo) else {
            if open.channels.deleted == DeletedLoad::Loading {
                open.channels.deleted = if demo {
                    DeletedLoad::Loaded(vec![DeletedChannel {
                        id: "demo-deleted-channel".to_owned(),
                        name: "Hackathon".to_owned(),
                        channel_type: "Standard".to_owned(),
                        deleted_at: Some(chrono::Utc::now() - chrono::Duration::days(3)),
                        substrate_group_id: None,
                    }])
                } else {
                    DeletedLoad::Failed
                };
            }
            self.changed(cx);
            return;
        };
        let restored = open.channels.restored;
        let lookup = team_id.clone();
        let receiver = runtime::spawn(async move { engine.deleted_channels(&lookup).await });
        let log = self.diagnostics.clone();
        cx.spawn(async move |this, cx| {
            let load = match receiver.await {
                Ok(Ok(mut channels)) => {
                    channels.sort_by_key(|channel| std::cmp::Reverse(channel.deleted_at));
                    DeletedLoad::Loaded(channels)
                }
                Ok(Err(error)) => {
                    log.record(format!("manage team: deleted channels failed: {error}"));
                    DeletedLoad::Failed
                }
                Err(_) => DeletedLoad::Failed,
            };
            this.update(cx, |state, cx| {
                let current = |open: &&mut ManageTeam| {
                    open.team_id == team_id && open.channels.restored == restored
                };
                if let Some(open) = state.manage_team.as_mut().filter(current) {
                    open.channels.deleted = load;
                    state.changed(cx);
                }
            })
            .ok();
        })
        .detach();
    }

    pub fn open_channel_of_team(&mut self, channel_id: &str, cx: &mut Context<Self>) {
        let Some(open) = &self.manage_team else {
            return;
        };
        let team_id = open.team_id.clone();
        self.close_manage_team(cx);
        self.select_channel_in_team(channel_id, &team_id, cx);
    }

    pub fn restore_channel(&mut self, channel_id: &str, cx: &mut Context<Self>) {
        let Some(engine) = self.chat_action_engine(cx) else {
            return;
        };
        let Some(open) = self.manage_team.as_mut() else {
            return;
        };
        let DeletedLoad::Loaded(deleted) = &open.channels.deleted else {
            return;
        };
        let Some(channel) = deleted.iter().find(|gone| gone.id == channel_id).cloned() else {
            return;
        };
        if !open.channels.restoring.insert(channel.id.clone()) {
            return;
        }
        let team_id = open.team_id.clone();
        self.changed(cx);
        let Some(engine) = engine else {
            self.finish_restore(&team_id, &channel, true, cx);
            return;
        };
        let (team, sent) = (team_id.clone(), channel.clone());
        let receiver = runtime::spawn(async move { engine.restore_channel(&team, &sent).await });
        let log = self.diagnostics.clone();
        cx.spawn(async move |this, cx| {
            let answer = receiver.await;
            if let Ok(Err(error)) = &answer {
                log.record(format!("manage team: restoring a channel failed: {error}"));
            }
            let restored = matches!(answer, Ok(Ok(())));
            this.update(cx, |state, cx| {
                state.finish_restore(&team_id, &channel, restored, cx)
            })
            .ok();
        })
        .detach();
    }

    fn finish_restore(
        &mut self,
        team_id: &str,
        channel: &DeletedChannel,
        restored: bool,
        cx: &mut Context<Self>,
    ) {
        let open = self.manage_team.as_mut();
        if let Some(open) = open.filter(|open| open.team_id == team_id) {
            open.channels.restoring.remove(&channel.id);
            if let DeletedLoad::Loaded(deleted) = &mut open.channels.deleted
                && restored
            {
                open.channels.restored += 1;
                deleted.retain(|gone| gone.id != channel.id);
            }
        }
        let notice = if restored {
            app_base::ui_locale::tr("state.team_admin.restored")
        } else {
            let name = [("name", channel.name.as_str())];
            app_base::ui_locale::tr_with("state.team_admin.restore_failed", &name)
        };
        self.raise_notice(notice, None, cx);
        self.changed(cx);
    }
}
