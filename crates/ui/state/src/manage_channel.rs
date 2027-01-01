use std::sync::atomic::{AtomicU64, Ordering};

use app_base::ui_locale::tr;
use gpui_kit::*;
use teams_core::{
    ChannelManageSettings, ChannelModerationChoice, ChannelModerationSettings, ChannelModerator,
    ChannelPostPermission, GeneralChannelPosting, ModeratorUpdate,
};

use crate::app_state::AppState;
use crate::notice::short_error;
use crate::runtime;

static NEXT_GENERATION: AtomicU64 = AtomicU64::new(1);

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ChannelSettingsLoad {
    Loading,
    Ready(ChannelManageSettings),
    Failed(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ChannelModeratorsLoad {
    Loading,
    Ready(Vec<ChannelModerator>),
    Failed(String),
}

#[derive(Debug, Clone)]
pub struct ManageChannel {
    pub generation: u64,
    pub channel_id: String,
    pub channel_name: String,
    pub team_name: String,
    pub is_general: bool,
    pub can_moderate: bool,
    pub load: ChannelSettingsLoad,
    pub moderators: ChannelModeratorsLoad,
    pub saving: bool,
    pub error: Option<String>,
}

impl AppState {
    pub fn open_manage_channel(&mut self, channel_id: &str, cx: &mut Context<Self>) {
        if self
            .manage_channel
            .as_ref()
            .is_some_and(|open| open.channel_id == channel_id && open.saving)
        {
            return;
        }
        let Some((channel_name, team_name, is_general, can_moderate)) =
            self.sidebar.teams.iter().find_map(|team| {
                team.channels
                    .iter()
                    .find(|channel| channel.id == channel_id)
                    .map(|channel| {
                        let archived = matches!(
                            team.channel_access(&channel.id).post_lock,
                            Some(
                                store::ChannelLock::TeamArchived
                                    | store::ChannelLock::ChannelArchived
                            )
                        );
                        let is_general = channel.id == team.team.id
                            || channel.name.eq_ignore_ascii_case("General");
                        (
                            channel.name.clone(),
                            team.team.name.clone(),
                            is_general,
                            !self.mode.read_only && (self.mode.demo || !archived),
                        )
                    })
            })
        else {
            self.manage_channel_in_browser(channel_id, cx);
            return;
        };

        self.close_pages();

        let generation = NEXT_GENERATION.fetch_add(1, Ordering::Relaxed);
        let save_pending = self.manage_channel_saving.contains(channel_id);

        if self.mode.demo {
            let demo_settings = if is_general {
                ChannelManageSettings::General(GeneralChannelPosting::AnyonePost)
            } else {
                ChannelManageSettings::Standard(ChannelModerationSettings {
                    post_permissions: ChannelPostPermission::Everyone,
                    allow_replies: ChannelModerationChoice::Everyone,
                    allow_pin_posts: ChannelModerationChoice::Everyone,
                    allow_bots_post: true,
                    allow_connectors_post: true,
                })
            };
            let demo_moderators = vec![
                ChannelModerator {
                    user_id: "demo-owner".to_owned(),
                    name: "Alice Johnson".to_owned(),
                    owner: true,
                    moderator: false,
                    guest: false,
                },
                ChannelModerator {
                    user_id: "demo-mod".to_owned(),
                    name: "Bob Smith".to_owned(),
                    owner: false,
                    moderator: true,
                    guest: false,
                },
                ChannelModerator {
                    user_id: "demo-member".to_owned(),
                    name: "Carol Lee".to_owned(),
                    owner: false,
                    moderator: false,
                    guest: false,
                },
            ];
            self.manage_channel = Some(ManageChannel {
                generation,
                channel_id: channel_id.to_owned(),
                channel_name,
                team_name,
                is_general,
                can_moderate,
                load: ChannelSettingsLoad::Ready(demo_settings),
                moderators: ChannelModeratorsLoad::Ready(demo_moderators),
                saving: false,
                error: None,
            });
            cx.notify();
            return;
        }

        if save_pending {
            self.manage_channel = Some(ManageChannel {
                generation,
                channel_id: channel_id.to_owned(),
                channel_name,
                team_name,
                is_general,
                can_moderate,
                load: ChannelSettingsLoad::Loading,
                moderators: ChannelModeratorsLoad::Loading,
                saving: true,
                error: None,
            });
            cx.notify();
            return;
        }

        let Some(engine) = self.engine.clone() else {
            self.manage_channel = Some(ManageChannel {
                generation,
                channel_id: channel_id.to_owned(),
                channel_name,
                team_name,
                is_general,
                can_moderate: false,
                load: ChannelSettingsLoad::Failed(tr("conversation.notice.not_connected")),
                moderators: ChannelModeratorsLoad::Failed(tr("conversation.notice.not_connected")),
                saving: false,
                error: None,
            });
            cx.notify();
            return;
        };

        self.manage_channel = Some(ManageChannel {
            generation,
            channel_id: channel_id.to_owned(),
            channel_name,
            team_name,
            is_general,
            can_moderate,
            load: ChannelSettingsLoad::Loading,
            moderators: ChannelModeratorsLoad::Loading,
            saving: false,
            error: None,
        });
        cx.notify();

        let owned_id = channel_id.to_owned();
        let request_id = owned_id.clone();
        let epoch = self.org_visibility_epoch();
        let mods_engine = engine.clone();
        let mods_id = owned_id.clone();
        let receiver = runtime::spawn(async move { engine.channel_settings(&request_id).await });
        let mods_receiver =
            runtime::spawn(async move { mods_engine.channel_moderators(&mods_id).await });
        let mods_channel_id = owned_id.clone();
        cx.spawn(async move |this, cx| {
            let result = mods_receiver.await;
            this.update(cx, |state, cx| {
                if state.org_visibility_epoch() != epoch {
                    return;
                }
                let Some(open) = state.manage_channel.as_mut().filter(|open| {
                    open.channel_id == mods_channel_id && open.generation == generation
                }) else {
                    return;
                };
                open.moderators = match result {
                    Ok(Ok(list)) => ChannelModeratorsLoad::Ready(list),
                    Ok(Err(error)) => ChannelModeratorsLoad::Failed(short_error(&error)),
                    Err(_) => ChannelModeratorsLoad::Failed(tr("channel_page.load_failed")),
                };
                cx.notify();
            })
            .ok();
        })
        .detach();
        cx.spawn(async move |this, cx| {
            let result = receiver.await;
            this.update(cx, |state, cx| {
                if state.org_visibility_epoch() != epoch {
                    if state
                        .manage_channel
                        .as_ref()
                        .is_some_and(|open| open.generation == generation)
                    {
                        state.manage_channel = None;
                        cx.notify();
                    }
                    return;
                }
                let Some(open) = state
                    .manage_channel
                    .as_mut()
                    .filter(|open| open.channel_id == owned_id && open.generation == generation)
                else {
                    return;
                };
                match result {
                    Ok(Ok(snapshot)) => {
                        open.is_general = snapshot.is_general;
                        open.can_moderate = open.can_moderate && snapshot.can_manage;
                        open.load = ChannelSettingsLoad::Ready(snapshot.settings);
                    }
                    Ok(Err(error)) => {
                        open.load = ChannelSettingsLoad::Failed(short_error(&error));
                    }
                    Err(_) => {
                        open.load = ChannelSettingsLoad::Failed(tr("channel_page.load_failed"));
                    }
                };
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    pub fn close_manage_channel(&mut self, cx: &mut Context<Self>) {
        if self.manage_channel.take().is_some() {
            cx.notify();
        }
    }

    pub fn update_channel_moderation(
        &mut self,
        next: ChannelManageSettings,
        cx: &mut Context<Self>,
    ) {
        let Some(open) = self.manage_channel.as_mut() else {
            return;
        };
        if !open.can_moderate
            || open.saving
            || self.manage_channel_saving.contains(&open.channel_id)
        {
            return;
        }
        let ChannelSettingsLoad::Ready(previous) = open.load.clone() else {
            return;
        };
        if previous == next {
            return;
        }
        let channel_id = open.channel_id.clone();
        let generation = open.generation;
        open.load = ChannelSettingsLoad::Ready(next.clone());
        open.error = None;

        if self.mode.demo {
            cx.notify();
            return;
        }

        let Some(engine) = self.engine.clone() else {
            open.load = ChannelSettingsLoad::Ready(previous);
            open.error = Some(tr("conversation.notice.not_connected"));
            cx.notify();
            return;
        };

        open.saving = true;
        self.manage_channel_saving.insert(channel_id.clone());
        cx.notify();

        let epoch = self.org_visibility_epoch();
        let owned_id = channel_id.clone();
        let receiver = runtime::spawn(async move {
            match next {
                ChannelManageSettings::Standard(ref settings) => {
                    engine.update_channel_settings(&owned_id, settings).await
                }
                ChannelManageSettings::General(posting) => {
                    engine
                        .update_general_channel_posting(&owned_id, posting)
                        .await
                }
            }
        });
        cx.spawn(async move |this, cx| {
            let result = receiver.await;
            this.update(cx, |state, cx| {
                state.manage_channel_saving.remove(&channel_id);
                if state.org_visibility_epoch() != epoch {
                    if state
                        .manage_channel
                        .as_ref()
                        .is_some_and(|open| open.generation == generation)
                    {
                        state.manage_channel = None;
                        cx.notify();
                    }
                    return;
                }
                let reopened_same_channel = state.manage_channel.as_ref().is_some_and(|open| {
                    open.channel_id == channel_id && open.generation != generation
                });
                if reopened_same_channel {
                    if let Some(open) = state.manage_channel.as_mut() {
                        open.saving = false;
                    }
                    state.open_manage_channel(&channel_id, cx);
                    return;
                }
                let Some(open) = state
                    .manage_channel
                    .as_mut()
                    .filter(|open| open.channel_id == channel_id && open.generation == generation)
                else {
                    return;
                };
                open.saving = false;
                match result {
                    Ok(Ok(())) => {
                        open.error = None;
                    }
                    Ok(Err(error)) => {
                        open.load = ChannelSettingsLoad::Ready(previous);
                        open.error = Some(short_error(&error));
                    }
                    Err(_) => {
                        open.load = ChannelSettingsLoad::Ready(previous);
                        open.error = Some(tr("channel_page.save_failed"));
                    }
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    pub fn update_channel_moderators(
        &mut self,
        updates: Vec<ModeratorUpdate>,
        cx: &mut Context<Self>,
    ) {
        if updates.is_empty() {
            return;
        }
        let Some(open) = self.manage_channel.as_mut() else {
            return;
        };
        if !open.can_moderate
            || open.saving
            || self.manage_channel_saving.contains(&open.channel_id)
        {
            return;
        }
        let ChannelModeratorsLoad::Ready(list) = &mut open.moderators else {
            return;
        };
        let previous = list.clone();
        for update in &updates {
            if let Some(entry) = list.iter_mut().find(|m| m.user_id == update.user_id)
                && !entry.owner
                && !entry.guest
            {
                entry.moderator = update.is_moderator;
            }
        }
        let channel_id = open.channel_id.clone();
        let generation = open.generation;
        open.error = None;

        if self.mode.demo {
            cx.notify();
            return;
        }

        let has_add = updates.iter().any(|u| u.is_moderator);
        let has_remove = updates.iter().any(|u| !u.is_moderator);
        let failure_message = move || match (has_add, has_remove) {
            (true, false) => tr("channel_page.error_adding_moderators"),
            (false, true) => tr("channel_page.error_removing_moderators"),
            _ => tr("channel_page.error_adding_or_removing_moderators"),
        };

        let Some(engine) = self.engine.clone() else {
            open.moderators = ChannelModeratorsLoad::Ready(previous);
            open.error = Some(tr("conversation.notice.not_connected"));
            cx.notify();
            return;
        };

        open.saving = true;
        self.manage_channel_saving.insert(channel_id.clone());
        cx.notify();

        let epoch = self.org_visibility_epoch();
        let owned_id = channel_id.clone();
        let receiver =
            runtime::spawn(
                async move { engine.update_channel_moderators(&owned_id, &updates).await },
            );
        cx.spawn(async move |this, cx| {
            let result = receiver.await;
            this.update(cx, |state, cx| {
                state.manage_channel_saving.remove(&channel_id);
                if state.org_visibility_epoch() != epoch {
                    if state
                        .manage_channel
                        .as_ref()
                        .is_some_and(|open| open.generation == generation)
                    {
                        state.manage_channel = None;
                        cx.notify();
                    }
                    return;
                }
                let reopened_same_channel = state.manage_channel.as_ref().is_some_and(|open| {
                    open.channel_id == channel_id && open.generation != generation
                });
                if reopened_same_channel {
                    if let Some(open) = state.manage_channel.as_mut() {
                        open.saving = false;
                    }
                    state.open_manage_channel(&channel_id, cx);
                    return;
                }
                let Some(open) = state
                    .manage_channel
                    .as_mut()
                    .filter(|open| open.channel_id == channel_id && open.generation == generation)
                else {
                    return;
                };
                open.saving = false;
                match result {
                    Ok(Ok(())) => {
                        open.error = None;
                    }
                    Ok(Err(_)) | Err(_) => {
                        open.moderators = ChannelModeratorsLoad::Ready(previous);
                        open.error = Some(failure_message());
                    }
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use gpui_kit::AppContext as _;
    use store::{ChannelRecord, SidebarTeam, Store, TeamRecord};

    use super::{AppState, ChannelSettingsLoad};
    use crate::app_state::Mode;

    #[gpui_kit::test]
    fn localized_general_channel_opens_its_page_and_pending_save_blocks_reopen_edits(
        cx: &mut gpui_kit::TestAppContext,
    ) {
        let store = Arc::new(Store::open_in_memory().unwrap());
        let app = cx.new(|_| {
            let mut state = AppState::new(store, Mode::default());
            state.sidebar.teams.push(SidebarTeam {
                team: TeamRecord {
                    id: "19:general@thread.tacv2".to_owned(),
                    name: "Design".to_owned(),
                },
                channels: vec![
                    ChannelRecord {
                        id: "19:general@thread.tacv2".to_owned(),
                        team_id: "19:general@thread.tacv2".to_owned(),
                        name: "Général".to_owned(),
                        membership_type: None,
                        last_message_at: None,
                        unread: false,
                    },
                    ChannelRecord {
                        id: "19:other@thread.tacv2".to_owned(),
                        team_id: "19:general@thread.tacv2".to_owned(),
                        name: "Releases".to_owned(),
                        membership_type: None,
                        last_message_at: None,
                        unread: false,
                    },
                ],
                hidden: false,
                rights: Default::default(),
                hidden_channel_ids: Vec::new(),
                threaded_channel_ids: Vec::new(),
                notifications: Default::default(),
                mentions: Default::default(),
                access: Default::default(),
            });
            state
        });

        app.update(cx, |state, cx| {
            state.open_manage_channel("19:general@thread.tacv2", cx);
            assert!(state.manage_channel.as_ref().unwrap().is_general);

            state
                .manage_channel_saving
                .insert("19:other@thread.tacv2".to_owned());
            state.open_manage_channel("19:other@thread.tacv2", cx);
            let open = state.manage_channel.as_ref().unwrap();
            assert!(open.saving);
            assert_eq!(open.load, ChannelSettingsLoad::Loading);
        });
    }
}
