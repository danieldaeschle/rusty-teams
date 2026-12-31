use app_base::ui_locale::tr;
use gpui_kit::*;
use teams_core::{ChannelModerationSettings, ReplyRestriction, UserNewMessageRestriction};

use crate::app_state::AppState;
use crate::notice::short_error;
use crate::runtime;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ChannelSettingsLoad {
    Loading,
    Ready(ChannelModerationSettings),
    Failed(String),
}

#[derive(Debug, Clone)]
pub struct ManageChannel {
    pub channel_id: String,
    pub channel_name: String,
    pub team_name: String,
    pub can_moderate: bool,
    pub load: ChannelSettingsLoad,
    pub saving: bool,
    pub error: Option<String>,
}

impl AppState {
    pub fn open_manage_channel(&mut self, channel_id: &str, cx: &mut Context<Self>) {
        let Some((channel_name, team_name, can_moderate)) =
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
                        (
                            channel.name.clone(),
                            team.team.name.clone(),
                            !self.mode.read_only && (self.mode.demo || !archived),
                        )
                    })
            })
        else {
            self.manage_channel_in_browser(channel_id, cx);
            return;
        };

        self.close_pages();

        if self.mode.demo {
            let demo_settings = ChannelModerationSettings {
                user_new_message_restriction: UserNewMessageRestriction::Everyone,
                reply_restriction: ReplyRestriction::Everyone,
                allow_new_message_from_bots: true,
                allow_new_message_from_connectors: true,
            };
            self.manage_channel = Some(ManageChannel {
                channel_id: channel_id.to_owned(),
                channel_name,
                team_name,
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
                channel_id: channel_id.to_owned(),
                channel_name,
                team_name,
                can_moderate: false,
                load: ChannelSettingsLoad::Failed(tr("conversation.notice.not_connected")),
                saving: false,
                error: None,
            });
            cx.notify();
            return;
        };

        self.manage_channel = Some(ManageChannel {
            channel_id: channel_id.to_owned(),
            channel_name,
            team_name,
            can_moderate,
            load: ChannelSettingsLoad::Loading,
            saving: false,
            error: None,
        });
        cx.notify();

        let owned_id = channel_id.to_owned();
        let request_id = owned_id.clone();
        let epoch = self.org_visibility_epoch();
        let receiver = runtime::spawn(async move { engine.channel_details(&request_id).await });
        cx.spawn(async move |this, cx| {
            let result = receiver.await;
            this.update(cx, |state, cx| {
                if state.org_visibility_epoch() != epoch {
                    return;
                }
                let Some(open) = state
                    .manage_channel
                    .as_mut()
                    .filter(|open| open.channel_id == owned_id)
                else {
                    return;
                };
                open.load = match result {
                    Ok(Ok(details)) => {
                        ChannelSettingsLoad::Ready(details.moderation_settings.unwrap_or_default())
                    }
                    Ok(Err(error)) => ChannelSettingsLoad::Failed(short_error(&error)),
                    Err(_) => ChannelSettingsLoad::Failed(tr("channel_page.load_failed")),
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
            runtime::spawn(async move { engine.update_channel_moderation(&owned_id, &next).await });
        cx.spawn(async move |this, cx| {
            let result = receiver.await;
            this.update(cx, |state, cx| {
                if state.org_visibility_epoch() != epoch {
                    return;
                }
                let Some(open) = state
                    .manage_channel
                    .as_mut()
                    .filter(|open| open.channel_id == channel_id)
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
