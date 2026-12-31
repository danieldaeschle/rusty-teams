use gpui_kit::assets::IconName;
use gpui_kit::component::menu::{PopupMenu, PopupMenuItem};
use gpui_kit::*;
use store::{ChannelNotificationLevel, ChannelNotifications};
use teams_core::ChannelArchiving;

use super::app_hooks::pop_out_conversation;
use super::channel_admin_dialogs::{
    confirm_archive_channel, confirm_delete_channel, confirm_leave_channel,
    open_edit_channel_dialog,
};
use super::channel_email_dialog::open_channel_email;
use super::channel_share_dialog::{SharePeople, open_share_with_own_team, open_share_with_people};
use super::notifications_dialog::CHANNEL_LEVELS;
use super::widgets::menu_icon;
use super::workflows_dialog::open_workflows;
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
            MenuEntry::Item(ChannelMenuItem::CopyLinkAndEmail) => {
                popup = copy_submenu(popup, window, cx, &state, channel_id);
                continue;
            }
            MenuEntry::Item(ChannelMenuItem::ShareChannel) => {
                popup = share_submenu(popup, window, cx, &state, channel_id);
                continue;
            }
            MenuEntry::Item(item) => item,
        };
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
                        ChannelMenuItem::Workflows => {
                            open_workflows(&action_state, &action_id, window, cx);
                            return;
                        }
                        ChannelMenuItem::LeaveChannel => {
                            confirm_leave_channel(action_state.clone(), &action_id, window, cx);
                            return;
                        }
                        ChannelMenuItem::ArchiveChannel => {
                            confirm_archive_channel(action_state.clone(), &action_id, window, cx);
                            return;
                        }
                        ChannelMenuItem::DeleteChannel => {
                            confirm_delete_channel(action_state.clone(), &action_id, window, cx);
                            return;
                        }
                        _ => {}
                    }
                    action_state.update(cx, |state, cx| match item {
                        ChannelMenuItem::RestoreChannel => {
                            state.archive_channel(&action_id, ChannelArchiving::Restore, cx);
                        }
                        ChannelMenuItem::Pin => state.set_channel_pinned(&action_id, true, cx),
                        ChannelMenuItem::Unpin => state.set_channel_pinned(&action_id, false, cx),
                        ChannelMenuItem::RemoveFromSection => state.move_chat(&action_id, None, cx),
                        ChannelMenuItem::Show => state.set_channel_shown(&action_id, true, cx),
                        ChannelMenuItem::Hide => state.set_channel_shown(&action_id, false, cx),
                        ChannelMenuItem::ManageChannel => {
                            state.manage_channel_in_browser(&action_id, cx)
                        }
                        ChannelMenuItem::PopOut
                        | ChannelMenuItem::Notifications
                        | ChannelMenuItem::MoveTo
                        | ChannelMenuItem::CopyLinkAndEmail
                        | ChannelMenuItem::CopyLink
                        | ChannelMenuItem::EditChannel
                        | ChannelMenuItem::ShareChannel
                        | ChannelMenuItem::Workflows
                        | ChannelMenuItem::LeaveChannel
                        | ChannelMenuItem::ArchiveChannel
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

fn share_submenu(
    popup: PopupMenu,
    window: &mut Window,
    cx: &mut Context<PopupMenu>,
    state: &Entity<AppState>,
    channel_id: &str,
) -> PopupMenu {
    let (state, channel_id) = (state.clone(), channel_id.to_owned());
    popup.submenu_with_icon(
        Some(menu_icon(channel_menu_icon(ChannelMenuItem::ShareChannel))),
        ChannelMenuItem::ShareChannel.label(),
        window,
        cx,
        move |submenu, _, _| {
            let with_people = |label: &str, kind| {
                let (state, channel_id) = (state.clone(), channel_id.clone());
                PopupMenuItem::new(tr(label)).on_click(move |_, window, cx| {
                    open_share_with_people(&state, &channel_id, kind, window, cx);
                })
            };
            let (state, channel_id) = (state.clone(), channel_id.clone());
            submenu
                .item(with_people("channel_share.people", SharePeople::Members))
                .item(with_people("channel_share.team", SharePeople::TeamOwners))
                .item(PopupMenuItem::new(tr("channel_share.own_team")).on_click(
                    move |_, window, cx| {
                        open_share_with_own_team(&state, &channel_id, window, cx);
                    },
                ))
        },
    )
}

fn copy_submenu(
    popup: PopupMenu,
    window: &mut Window,
    cx: &mut Context<PopupMenu>,
    state: &Entity<AppState>,
    channel_id: &str,
) -> PopupMenu {
    let has_email = state.read(cx).channel_has_email(channel_id);
    let (state, channel_id) = (state.clone(), channel_id.to_owned());
    popup.submenu_with_icon(
        Some(menu_icon(channel_menu_icon(
            ChannelMenuItem::CopyLinkAndEmail,
        ))),
        ChannelMenuItem::CopyLinkAndEmail.label(),
        window,
        cx,
        move |submenu, _, _| {
            let (link_state, link_id) = (state.clone(), channel_id.clone());
            let submenu = submenu.item(
                PopupMenuItem::new(ChannelMenuItem::CopyLink.label()).on_click(move |_, _, cx| {
                    link_state.update(cx, |state, cx| state.copy_channel_link(&link_id, cx));
                }),
            );
            if !has_email {
                return submenu;
            }
            let (state, channel_id) = (state.clone(), channel_id.clone());
            submenu.item(PopupMenuItem::new(tr("channel_email.get")).on_click(
                move |_, window, cx| {
                    open_channel_email(&state, &channel_id, window, cx);
                },
            ))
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
        ChannelMenuItem::CopyLinkAndEmail | ChannelMenuItem::CopyLink => IconName::Link,
        ChannelMenuItem::ShareChannel => IconName::Share,
        ChannelMenuItem::Workflows => IconName::Zap,
        ChannelMenuItem::LeaveChannel => IconName::LogOut,
        ChannelMenuItem::ArchiveChannel => IconName::Archive,
        ChannelMenuItem::RestoreChannel => IconName::ArchiveRestore,
        ChannelMenuItem::DeleteChannel => IconName::Trash,
    }
}

pub fn notifications_submenu(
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
        move |submenu, _, _| notification_levels(submenu, &state, &channel_id, notifications),
    )
}

/// How much a channel tells the user, as the entries of a menu.
pub fn notification_levels(
    menu: PopupMenu,
    state: &Entity<AppState>,
    channel_id: &str,
    notifications: ChannelNotifications,
) -> PopupMenu {
    let channel_id = channel_id.to_owned();
    let level_item = |label: String, level: ChannelNotificationLevel| {
        let (state, channel_id) = (state.clone(), channel_id.clone());
        PopupMenuItem::new(label)
            .checked(notifications.level == level)
            .on_click(move |_, _, cx| {
                let changed = notifications.with_level(level);
                state.update(cx, |state, cx| {
                    state.set_channel_notifications(&channel_id, changed, cx)
                });
            })
    };
    let (replies_state, replies_id) = (state.clone(), channel_id.clone());
    CHANNEL_LEVELS
        .iter()
        .fold(menu, |menu, (label, level)| {
            menu.item(level_item(tr(label), *level))
        })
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
}
