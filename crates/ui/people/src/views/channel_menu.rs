use gpui_kit::assets::IconName;
use gpui_kit::component::menu::{PopupMenu, PopupMenuItem};
use gpui_kit::*;
use store::{ChannelNotificationLevel, ChannelNotifications};

use super::app_hooks::pop_out_conversation;
use super::channel_admin_dialogs::{confirm_delete_channel, open_edit_channel_dialog};
use super::widgets::menu_icon;
use crate::app_state::AppState;
use crate::channel_menu::{ChannelMenuItem, MenuEntry, channel_menu_entries};
use crate::i18n::tr;

pub fn channel_menu(
    popup: PopupMenu,
    window: &mut Window,
    cx: &mut Context<PopupMenu>,
    state: Entity<AppState>,
    channel_id: &str,
    notifications: ChannelNotifications,
) -> PopupMenu {
    let menu_state = state.read(cx).channel_menu_state(channel_id);
    let mut popup = popup;
    for entry in channel_menu_entries(menu_state) {
        let item = match entry {
            MenuEntry::Separator => {
                popup = popup.separator();
                continue;
            }
            MenuEntry::Item(ChannelMenuItem::Notifications) => {
                popup = notifications_submenu(popup, window, cx, &state, channel_id, notifications);
                continue;
            }
            MenuEntry::Item(ChannelMenuItem::MoveTo) => {
                popup = move_to_submenu(popup, window, cx, &state, channel_id);
                continue;
            }
            MenuEntry::Item(item) => item,
        };
        if item == ChannelMenuItem::EditChannel
            && state.read(cx).editable_channel_layout(channel_id).is_some()
        {
            let (app, id) = (state.clone(), channel_id.to_owned());
            popup = popup.item(
                PopupMenuItem::new(tr("channel_dialog.layout"))
                    .icon(menu_icon(IconName::Pencil))
                    .on_click(move |_, window, cx| {
                        super::channel_admin_dialogs::open_layout_dialog(
                            app.clone(),
                            &id,
                            window,
                            cx,
                        )
                    }),
            );
        }
        let (action_state, action_id) = (state.clone(), channel_id.to_owned());
        popup = popup.item(
            PopupMenuItem::new(item.label())
                .icon(menu_icon(channel_menu_icon(item)))
                .disabled(menu_state.disables(item))
                .on_click(move |_, window, cx| {
                    match item {
                        ChannelMenuItem::PopOut => {
                            pop_out_conversation(&action_state, &action_id, cx);
                            return;
                        }
                        ChannelMenuItem::EditChannel => {
                            open_edit_channel_dialog(action_state.clone(), &action_id, window, cx);
                            return;
                        }
                        ChannelMenuItem::DeleteChannel => {
                            confirm_delete_channel(action_state.clone(), &action_id, window, cx);
                            return;
                        }
                        _ => {}
                    }
                    action_state.update(cx, |state, cx| match item {
                        ChannelMenuItem::Pin => state.set_channel_pinned(&action_id, true, cx),
                        ChannelMenuItem::Unpin => state.set_channel_pinned(&action_id, false, cx),
                        ChannelMenuItem::RemoveFromSection => state.move_chat(&action_id, None, cx),
                        ChannelMenuItem::Show => state.set_channel_shown(&action_id, true, cx),
                        ChannelMenuItem::Hide => state.set_channel_shown(&action_id, false, cx),
                        ChannelMenuItem::ManageChannel => {
                            state.manage_channel_in_browser(&action_id, cx)
                        }
                        ChannelMenuItem::CopyLink => state.copy_channel_link(&action_id, cx),
                        ChannelMenuItem::PopOut
                        | ChannelMenuItem::Notifications
                        | ChannelMenuItem::MoveTo
                        | ChannelMenuItem::EditChannel
                        | ChannelMenuItem::DeleteChannel => {}
                    });
                }),
        );
    }
    popup
}

/// Teams channel menu: Move to, then the user's chat sections, like the chat menu.
fn move_to_submenu(
    popup: PopupMenu,
    window: &mut Window,
    cx: &mut Context<PopupMenu>,
    state: &Entity<AppState>,
    channel_id: &str,
) -> PopupMenu {
    let folders = state.read(cx).channel_move_targets(channel_id);
    let (state, channel_id) = (state.clone(), channel_id.to_owned());
    popup.submenu_with_icon(
        Some(menu_icon(channel_menu_icon(ChannelMenuItem::MoveTo))),
        ChannelMenuItem::MoveTo.label(),
        window,
        cx,
        move |submenu, _, _| {
            folders.iter().fold(submenu, |submenu, (folder_id, name)| {
                let (state, channel_id, folder_id) =
                    (state.clone(), channel_id.clone(), folder_id.clone());
                submenu.item(PopupMenuItem::new(name.clone()).on_click(move |_, _, cx| {
                    state.update(cx, |state, cx| {
                        state.move_chat(&channel_id, Some(&folder_id), cx)
                    });
                }))
            })
        },
    )
}

fn channel_menu_icon(item: ChannelMenuItem) -> IconName {
    match item {
        ChannelMenuItem::PopOut => IconName::ExternalLink,
        ChannelMenuItem::Notifications => IconName::Bell,
        ChannelMenuItem::Pin => IconName::Pin,
        ChannelMenuItem::Unpin => IconName::PinOff,
        ChannelMenuItem::MoveTo => IconName::Folder,
        ChannelMenuItem::RemoveFromSection => IconName::FolderMinus,
        ChannelMenuItem::Show => IconName::Eye,
        ChannelMenuItem::Hide => IconName::EyeOff,
        ChannelMenuItem::EditChannel => IconName::Pencil,
        ChannelMenuItem::ManageChannel => IconName::Settings,
        ChannelMenuItem::CopyLink => IconName::Link,
        ChannelMenuItem::DeleteChannel => IconName::Trash,
    }
}

fn notifications_submenu(
    popup: PopupMenu,
    window: &mut Window,
    cx: &mut Context<PopupMenu>,
    state: &Entity<AppState>,
    channel_id: &str,
    notifications: ChannelNotifications,
) -> PopupMenu {
    let (state, channel_id) = (state.clone(), channel_id.to_owned());
    popup.submenu_with_icon(
        Some(menu_icon(IconName::Bell)),
        tr("sidebar.notifications"),
        window,
        cx,
        move |submenu, _, _| {
            let level_item = |label: String, level: ChannelNotificationLevel| {
                let (state, channel_id) = (state.clone(), channel_id.clone());
                PopupMenuItem::new(label)
                    .checked(notifications.level == level)
                    .on_click(move |_, _, cx| {
                        let changed = ChannelNotifications {
                            level,
                            include_replies: notifications.include_replies
                                && level != ChannelNotificationLevel::Off,
                        };
                        state.update(cx, |state, cx| {
                            state.set_channel_notifications(&channel_id, changed, cx)
                        });
                    })
            };
            let (replies_state, replies_id) = (state.clone(), channel_id.clone());
            submenu
                .item(level_item(
                    tr("sidebar.notify_banner_activity"),
                    ChannelNotificationLevel::BannerAndFeed,
                ))
                .item(level_item(
                    tr("sidebar.notify_activity_only"),
                    ChannelNotificationLevel::Feed,
                ))
                .item(level_item(
                    tr("sidebar.notify_off"),
                    ChannelNotificationLevel::Off,
                ))
                .separator()
                .item(
                    PopupMenuItem::new(tr("sidebar.include_thread_replies"))
                        .checked(notifications.include_replies)
                        .disabled(notifications.level == ChannelNotificationLevel::Off)
                        .on_click(move |_, _, cx| {
                            let changed = ChannelNotifications {
                                level: notifications.level,
                                include_replies: !notifications.include_replies,
                            };
                            replies_state.update(cx, |state, cx| {
                                state.set_channel_notifications(&replies_id, changed, cx)
                            });
                        }),
                )
        },
    )
}
