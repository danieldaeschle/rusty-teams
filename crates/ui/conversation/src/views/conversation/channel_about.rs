//! The sections only a channel has in its details pane: people, description, options and updates.

use gpui_kit::assets::IconName;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::menu::DropdownMenu as _;
use gpui_kit::component::tooltip::Tooltip;
use gpui_kit::component::{h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::ConversationView;
use super::channel_details::section_title;
use crate::channel_menu::ChannelMenuItem;
use crate::chat_members::MemberRow;
use crate::data::Directory;
use crate::find_in_chat::find_in_channel;
use crate::format;
use crate::i18n::tr;
use crate::team_admin::ChannelKind;
use crate::theme;
use crate::views::avatar::person_avatar;
use crate::views::channel_admin_dialogs::open_edit_channel_dialog;
use crate::views::channel_menu::notification_levels;
use crate::views::profile_card::opens_profile;

pub const CHANNEL_DETAILS_DESCRIPTION_TAG: &str = "shell/islands/main/channel-details/description";
pub const CHANNEL_DETAILS_OPTIONS_TAG: &str = "shell/islands/main/channel-details/options";
pub const CHANNEL_DETAILS_UPDATES_TAG: &str = "shell/islands/main/channel-details/updates";
const PERSON_SIZE: f32 = 32.;
/// One row of the pane, beside the button that adds people.
pub(super) const SHOWN_FACES: usize = 6;
/// Teams reads six and shows three before See all.
const READ_UPDATES: usize = 30;
const COLLAPSED_UPDATES: usize = 3;

fn section(tag: &'static str, title: String) -> Div {
    v_flex()
        .w_full()
        .gap(px(4.))
        .debug_selector(move || tag.into())
        .child(section_title(title))
}

fn option_button(id: &'static str, icon: IconName, label: String) -> Button {
    Button::new(id).ghost().icon(icon).label(label)
}

impl ConversationView {
    /// Faces in one row, as Teams shows the people of a channel, with the button that adds some.
    pub(super) fn channel_faces(
        &self,
        channel_id: &str,
        people: &[MemberRow],
        directory: &Directory,
        cx: &App,
    ) -> Div {
        let state = self.app.read(cx);
        let team_id = state.channel_team_id(channel_id).filter(|team_id| {
            state.team_rights(team_id).owner
                && !matches!(
                    state.channel_kind(channel_id),
                    ChannelKind::Private | ChannelKind::Shared
                )
        });
        h_flex()
            .w_full()
            .py(px(4.))
            .gap(px(6.))
            .when_some(team_id, |row, team_id| {
                let app = self.app.clone();
                row.child(
                    Button::new("channel-details-add-people")
                        .ghost()
                        .icon(IconName::UserPlus)
                        .size(px(PERSON_SIZE))
                        .rounded_full()
                        .tooltip(tr("conversation.details.add_people"))
                        .on_click(move |_, _, cx| {
                            app.update(cx, |state, cx| state.open_manage_team(&team_id, cx));
                        }),
                )
            })
            .children(
                people
                    .iter()
                    .take(SHOWN_FACES)
                    .enumerate()
                    .map(|(index, person)| {
                        let name = SharedString::from(person.name.clone());
                        let user_id = person.user_id.as_deref();
                        opens_profile(
                            div()
                                .id(("channel-details-face", index))
                                .flex_none()
                                .tooltip(move |window, cx| {
                                    Tooltip::new(name.clone()).build(window, cx)
                                }),
                            user_id,
                        )
                        .child(person_avatar(
                            directory,
                            user_id,
                            &person.name,
                            PERSON_SIZE,
                        ))
                    }),
            )
    }

    pub(super) fn channel_description_section(&self, channel_id: &str, cx: &App) -> Option<Div> {
        let state = self.app.read(cx);
        let text = state.channel_about(channel_id)?.description.clone()?;
        let can_edit = state.channel_admin(channel_id).can_edit;
        if text.is_empty() && !can_edit {
            return None;
        }
        let edit = can_edit.then(|| {
            let (app, channel_id) = (self.app.clone(), channel_id.to_owned());
            Button::new("channel-details-edit-description")
                .ghost()
                .label(tr(if text.is_empty() {
                    "conversation.details.add_description"
                } else {
                    "conversation.details.edit_description"
                }))
                .on_click(move |_, window, cx| {
                    open_edit_channel_dialog(app.clone(), &channel_id, window, cx)
                })
        });
        Some(
            section(
                CHANNEL_DETAILS_DESCRIPTION_TAG,
                tr("conversation.details.description"),
            )
            .when(!text.is_empty(), |section| {
                section.child(
                    div()
                        .w_full()
                        .text_size(theme::text_label())
                        .text_color(theme::text())
                        .child(text),
                )
            })
            .children(edit),
        )
    }

    pub(super) fn channel_options_section(&self, channel_id: &str, cx: &Context<Self>) -> Div {
        let notifications = self.app.read(cx).channel_notifications(channel_id);
        let (manage_app, manage_id) = (self.app.clone(), channel_id.to_owned());
        section(
            CHANNEL_DETAILS_OPTIONS_TAG,
            tr("conversation.details.options"),
        )
        .items_start()
        .child(
            option_button("channel-details-find", IconName::Search, find_in_channel())
                .on_click(cx.listener(|this, _, window, cx| this.open_find_in(None, window, cx))),
        )
        .child(
            option_button(
                "channel-details-manage",
                IconName::Settings,
                ChannelMenuItem::ManageChannel.label(),
            )
            .on_click(move |_, _, cx| {
                manage_app.update(cx, |state, cx| {
                    state.manage_channel_in_browser(&manage_id, cx)
                });
            }),
        )
        .when_some(notifications, |section, notifications| {
            let (app, channel_id) = (self.app.clone(), channel_id.to_owned());
            section.child(
                option_button(
                    "channel-details-notifications",
                    IconName::Bell,
                    ChannelMenuItem::Notifications.label(),
                )
                .dropdown_menu(move |menu, _, _| {
                    notification_levels(menu, &app, &channel_id, notifications)
                }),
            )
        })
    }

    pub(super) fn channel_updates_section(
        &self,
        channel_id: &str,
        cx: &Context<Self>,
    ) -> Option<Div> {
        let updates = self.app.read(cx).channel_updates(channel_id, READ_UPDATES);
        if updates.is_empty() {
            return None;
        }
        let shown = if self.details_updates_expanded {
            updates.len()
        } else {
            COLLAPSED_UPDATES
        };
        let today = chrono::Local::now().date_naive();
        let more = updates.len() > shown;
        Some(
            section(
                CHANNEL_DETAILS_UPDATES_TAG,
                tr("conversation.details.updates"),
            )
            .children(updates.into_iter().take(shown).map(|update| {
                let zone = app_base::format::Zone::Local;
                v_flex()
                    .w_full()
                    .py(px(4.))
                    .child(
                        div()
                            .text_size(theme::text_label())
                            .text_color(theme::text())
                            .child(update.text),
                    )
                    .child(
                        div()
                            .text_size(theme::text_small())
                            .text_color(theme::text_muted())
                            .child(format::list_time_label(update.created_at, today, zone)),
                    )
            }))
            .when(more, |section| {
                section.child(
                    Button::new("channel-details-see-all-updates")
                        .ghost()
                        .label(tr("conversation.details.see_all"))
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.details_updates_expanded = true;
                            cx.notify();
                        })),
                )
            }),
        )
    }

    /// Asked again each time the pane opens or shows another channel.
    pub(super) fn load_channel_about(&self, cx: &mut Context<Self>) {
        if let Some(channel_id) = self.details_channel_id() {
            self.app
                .update(cx, |state, cx| state.load_channel_about(&channel_id, cx));
        }
    }
}
