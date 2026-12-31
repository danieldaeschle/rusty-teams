use std::sync::atomic::{AtomicU64, Ordering};

use app_base::ui_locale::tr;
use gpui_kit::*;
use teams_core::{ChannelModerationChoice, ChannelModerationSettings, ChannelPostPermission};

use crate::app_state::AppState;
use crate::notice::short_error;
use crate::runtime;

static NEXT_GENERATION: AtomicU64 = AtomicU64::new(1);

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ChannelSettingsLoad {
    Loading,
    Ready(ChannelModerationSettings),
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

        if is_general {
            self.manage_channel_in_browser(channel_id, cx);
            return;
        }

        self.close_pages();

        let generation = NEXT_GENERATION.fetch_add(1, Ordering::Relaxed);
        let is_general = channel_name.eq_ignore_ascii_case("General");

        if self.mode.demo {
            let demo_settings = ChannelModerationSettings {
                post_permissions: ChannelPostPermission::Everyone,
                allow_replies: ChannelModerationChoice::Everyone,
                allow_pin_posts: ChannelModerationChoice::Everyone,
                allow_bots_post: true,
                allow_connectors_post: true,
            };
            self.manage_channel = Some(ManageChannel {
                generation,
                channel_id: channel_id.to_owned(),
                channel_name,
                team_name,
                is_general,
                can_moderate,
                load: ChannelSettingsLoad::Ready(demo_settings),
                saving: false,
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
            saving: false,
            error: None,
        });
        cx.notify();

        let owned_id = channel_id.to_owned();
        let request_id = owned_id.clone();
        let epoch = self.org_visibility_epoch();
        let receiver = runtime::spawn(async move { engine.channel_settings(&request_id).await });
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
        next: ChannelModerationSettings,
        cx: &mut Context<Self>,
    ) {
        let Some(open) = self.manage_channel.as_mut() else {
            return;
        };
        if !open.can_moderate || open.saving {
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
        cx.notify();

        let epoch = self.org_visibility_epoch();
        let owned_id = channel_id.clone();
        let receiver =
            runtime::spawn(async move { engine.update_channel_settings(&owned_id, &next).await });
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
}
