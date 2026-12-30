//! What `/notifications` opens: the notification choices of the chat or channel menu as a dialog.

use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::checkbox::Checkbox;
use gpui_kit::component::dialog::{Dialog, DialogFooter};
use gpui_kit::component::radio::Radio;
use gpui_kit::component::{Disableable as _, WindowExt as _, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use store::{ChannelNotificationLevel, ChannelNotifications};
use teams_core::{ChatNotificationMode, DesktopNotifications};

use super::chat_menu::{CHAT_NOTIFICATION_MODES, ChatMenuTarget, DESKTOP_NOTIFICATIONS};
use crate::app_state::AppState;
use crate::i18n::tr;
use crate::theme;

const DIALOG_WIDTH: f32 = 440.;
const SECTION_GAP: f32 = 20.;
const OPTION_GAP: f32 = 10.;
pub const NOTIFICATIONS_DIALOG_TAG: &str = "notifications-dialog";

pub const CHANNEL_LEVELS: [(&str, ChannelNotificationLevel); 3] = [
    (
        "sidebar.notify_banner_activity",
        ChannelNotificationLevel::BannerAndFeed,
    ),
    (
        "sidebar.notify_activity_only",
        ChannelNotificationLevel::Feed,
    ),
    ("sidebar.notify_off", ChannelNotificationLevel::Off),
];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Choice {
    Chat(ChatNotificationMode, DesktopNotifications),
    Channel(ChannelNotifications),
}

struct NotificationsForm {
    app: Entity<AppState>,
    conversation_id: String,
    name: String,
    saved: Choice,
    choice: Choice,
}

impl NotificationsForm {
    fn for_conversation(app: &Entity<AppState>, conversation_id: &str, cx: &App) -> Option<Self> {
        let state = app.read(cx);
        let (name, choice) = match ChatMenuTarget::for_chat(state, conversation_id) {
            Some(chat) => {
                let mode = if chat.muted {
                    ChatNotificationMode::Mute
                } else {
                    ChatNotificationMode::AllNewMessages
                };
                let desktop = state.chat_desktop_notifications(conversation_id);
                (chat.title, Choice::Chat(mode, desktop))
            }
            None => (
                state.channel_name(conversation_id)?,
                Choice::Channel(state.channel_notifications(conversation_id)?),
            ),
        };
        Some(NotificationsForm {
            app: app.clone(),
            conversation_id: conversation_id.to_owned(),
            name,
            saved: choice,
            choice,
        })
    }

    fn save(&self, cx: &mut App) {
        let conversation_id = &self.conversation_id;
        self.app.update(cx, |state, cx| match self.choice {
            Choice::Chat(mode, desktop) => {
                state.set_chat_notifications(conversation_id, mode, desktop, cx)
            }
            Choice::Channel(notifications) => {
                state.set_channel_notifications(conversation_id, notifications, cx)
            }
        });
    }

    fn option(&self, label: &'static str, choice: Choice, cx: &mut Context<Self>) -> Radio {
        Radio::new(label)
            .debug_selector(move || label.into())
            .label(tr(label))
            .checked(self.choice == choice)
            .on_click(cx.listener(move |form, _, _, cx| {
                form.choice = choice;
                cx.notify();
            }))
    }

    fn sections(&self, cx: &mut Context<Self>) -> Div {
        let form = v_flex().gap(px(SECTION_GAP));
        match self.choice {
            Choice::Chat(mode, desktop) => {
                let modes = CHAT_NOTIFICATION_MODES
                    .map(|(label, value)| self.option(label, Choice::Chat(value, desktop), cx));
                let desktops = DESKTOP_NOTIFICATIONS
                    .map(|(label, value)| self.option(label, Choice::Chat(mode, value), cx));
                form.child(section("chat_menu.notification_mode").children(modes))
                    .child(section("chat_menu.desktop_preference").children(desktops))
            }
            Choice::Channel(notifications) => {
                let levels = CHANNEL_LEVELS.map(|(label, level)| {
                    let changed = notifications.with_level(level);
                    self.option(label, Choice::Channel(changed), cx)
                });
                let off = notifications.level == ChannelNotificationLevel::Off;
                form.child(options().children(levels)).child(
                    Checkbox::new("notifications-dialog-replies")
                        .label(tr("sidebar.include_thread_replies"))
                        .checked(notifications.include_replies)
                        .disabled(off)
                        .on_click(cx.listener(move |form, checked: &bool, _, cx| {
                            form.choice = Choice::Channel(ChannelNotifications {
                                include_replies: *checked,
                                ..notifications
                            });
                            cx.notify();
                        })),
                )
            }
        }
    }
}

fn options() -> Div {
    v_flex().gap(px(OPTION_GAP))
}

fn section(title: &str) -> Div {
    options().child(
        div()
            .text_size(theme::text_small())
            .text_color(theme::text_muted())
            .child(tr(title)),
    )
}

impl Render for NotificationsForm {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        v_flex()
            .debug_selector(|| NOTIFICATIONS_DIALOG_TAG.into())
            .gap(px(SECTION_GAP))
            .when(!self.name.is_empty(), |form| {
                form.child(div().truncate().child(self.name.clone()))
            })
            .child(self.sections(cx))
    }
}

pub fn open_notifications(
    app: &Entity<AppState>,
    conversation_id: &str,
    window: &mut Window,
    cx: &mut App,
) {
    let Some(form) = NotificationsForm::for_conversation(app, conversation_id, cx) else {
        return;
    };
    let title = match form.choice {
        Choice::Chat(..) => "composer.slash.desc_notifications_chat",
        Choice::Channel(_) => "sidebar.notify_title",
    };
    let form = cx.new(|_| form);
    window.open_dialog(cx, move |dialog: Dialog, _, cx| {
        let unchanged = form.read(cx).choice == form.read(cx).saved;
        let save_form = form.clone();
        let footer = DialogFooter::new()
            .child(
                Button::new("notifications-dialog-cancel")
                    .label(tr("common.cancel"))
                    .on_click(|_, window, cx| window.close_dialog(cx)),
            )
            .child(
                Button::new("notifications-dialog-save")
                    .debug_selector(|| "notifications-dialog-save".into())
                    .primary()
                    .label(tr("common.save"))
                    .disabled(unchanged)
                    .on_click(move |_, window, cx| {
                        save_form.update(cx, |form, cx| form.save(cx));
                        window.close_dialog(cx);
                    }),
            );
        dialog
            .title(tr(title))
            .w(px(DIALOG_WIDTH))
            .child(form.clone())
            .on_ok(|_, _, _| false)
            .footer(footer)
    });
}
