use std::path::Path;

use gpui_kit::assets::IconName;
use gpui_kit::component::WindowExt as _;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::dialog::DialogFooter;
use gpui_kit::component::menu::{PopupMenu, PopupMenuItem};
use gpui_kit::*;
use teams_core::{ChatNotificationMode, DesktopNotifications, chat_link, is_notes_chat};

use super::chat_pop_out;
use super::proposal_card::duration_label;
use super::widgets::menu_icon;
use crate::agent_api;
use crate::app_state::{AppState, chat_title};
use crate::chat_actions::TITLE_LIMIT;
use crate::downloads;
use crate::i18n::{tr, tr_with};
use crate::notice::truncated;
use crate::presence_follow::{notify_when_available, turn_off_notifications};
use crate::theme;

const GROUP_KIND: &str = "group";

#[derive(Clone)]
pub(crate) struct ChatMenuTarget {
    pub id: String,
    pub title: String,
    pub folder_id: Option<String>,
    pub unread: bool,
    pub muted: bool,
    pub is_group: bool,
    pub member_count: usize,
}

impl ChatMenuTarget {
    pub(crate) fn for_chat(state: &AppState, chat_id: &str) -> Option<Self> {
        let chat = state.sidebar.chats.iter().find(|chat| chat.id == chat_id)?;
        Some(ChatMenuTarget {
            id: chat.id.clone(),
            title: chat_title(chat),
            folder_id: state
                .directory
                .folder_of(chat_id)
                .map(|folder| folder.id.clone()),
            unread: chat.unread,
            muted: chat.muted,
            is_group: chat.kind == GROUP_KIND,
            member_count: chat.members.len(),
        })
    }
}

#[derive(Clone)]
pub(crate) struct MenuContext {
    pub state: Entity<AppState>,
    pub folders: Vec<(String, String)>,
}

impl MenuContext {
    pub(crate) fn new(state: &Entity<AppState>, cx: &App) -> Self {
        MenuContext {
            state: state.clone(),
            folders: state.read(cx).directory.move_targets(),
        }
    }
}

pub(crate) fn chat_menu(
    popup: PopupMenu,
    window: &mut Window,
    cx: &mut Context<PopupMenu>,
    context: &MenuContext,
    target: &ChatMenuTarget,
) -> PopupMenu {
    let mut popup = popup;
    let read_state = context.state.clone();
    let read_id = target.id.clone();
    let unread = target.unread;
    let mute_state = context.state.clone();
    let mute_id = target.id.clone();
    let muted = target.muted;
    let hide_state = context.state.clone();
    let hide_id = target.id.clone();
    let notes = is_notes_chat(&target.id);
    popup = popup.item(
        PopupMenuItem::new(if unread {
            tr("chat_menu.mark_read")
        } else {
            tr("chat_menu.mark_unread")
        })
        .icon(menu_icon(if unread {
            IconName::MailOpen
        } else {
            IconName::Mail
        }))
        .on_click(move |_, _, cx| {
            read_state.update(cx, |state, cx| {
                if unread {
                    state.mark_chat_read(&read_id, cx);
                } else {
                    state.mark_chat_unread(&read_id, cx);
                }
            });
        }),
    );
    let current = target.folder_id.clone();
    let folders: Vec<(String, String)> = context
        .folders
        .iter()
        .filter(|(folder_id, _)| current.as_ref() != Some(folder_id))
        .cloned()
        .collect();
    if !folders.is_empty() {
        let move_state = context.state.clone();
        let move_id = target.id.clone();
        popup = popup.submenu_with_icon(
            Some(menu_icon(IconName::Folder)),
            tr("chat_menu.move_to_section"),
            window,
            cx,
            move |submenu, _, _| {
                folders.iter().fold(submenu, |submenu, (folder_id, name)| {
                    let (state, chat_id, folder_id) =
                        (move_state.clone(), move_id.clone(), folder_id.clone());
                    submenu.item(PopupMenuItem::new(name.clone()).on_click(move |_, _, cx| {
                        state.update(cx, |state, cx| {
                            state.move_chat(&chat_id, Some(&folder_id), cx)
                        });
                    }))
                })
            },
        );
    }
    if current.is_some() {
        let remove_state = context.state.clone();
        let remove_id = target.id.clone();
        popup = popup.item(
            PopupMenuItem::new(tr("chat_menu.remove_from_section"))
                .icon(menu_icon(IconName::FolderMinus))
                .on_click(move |_, _, cx| {
                    remove_state.update(cx, |state, cx| state.move_chat(&remove_id, None, cx));
                }),
        );
    }
    let hide_item = PopupMenuItem::new(tr("chat_menu.hide"))
        .icon(menu_icon(IconName::EyeOff))
        .on_click(move |_, _, cx| {
            hide_state.update(cx, |state, cx| state.hide_chat(&hide_id, cx));
        });
    if notes {
        return popup
            .item(pop_out_item(context, target))
            .separator()
            .item(hide_item);
    }
    popup = popup.item(
        PopupMenuItem::new(if muted {
            tr("chat_menu.unmute")
        } else {
            tr("chat_menu.mute")
        })
        .icon(menu_icon(if muted {
            IconName::Bell
        } else {
            IconName::BellOff
        }))
        .on_click(move |_, _, cx| {
            mute_state.update(cx, |state, cx| state.set_chat_muted(&mute_id, !muted, cx));
        }),
    );
    popup = chat_notifications_submenu(popup, window, cx, context, target);
    popup = agent_writing_submenu(popup, window, cx, &target.id);
    let partner = (!target.is_group)
        .then(|| context.state.read(cx).one_on_one_partner(&target.id))
        .flatten();
    if let Some(partner) = partner {
        let follow_state = context.state.clone();
        let follow = !context
            .state
            .read(cx)
            .is_presence_followed(&partner.user_id);
        popup = popup.item(
            PopupMenuItem::new(if follow {
                notify_when_available()
            } else {
                turn_off_notifications()
            })
            .icon(menu_icon(if follow {
                IconName::BellRing
            } else {
                IconName::BellOff
            }))
            .on_click(move |_, _, cx| {
                follow_state.update(cx, |state, cx| {
                    state.set_presence_followed(&partner.user_id, &partner.name, follow, cx)
                });
            }),
        );
    }
    let (link_state, link_id) = (context.state.clone(), target.id.clone());
    popup = popup
        .item(
            PopupMenuItem::new(tr("common.copy_link"))
                .icon(menu_icon(IconName::Link))
                .on_click(move |_, _, cx| {
                    cx.write_to_clipboard(ClipboardItem::new_string(chat_link(&link_id)));
                    link_state.update(cx, |state, cx| {
                        state.raise_notice(tr("shell.link_copied"), None, cx)
                    });
                }),
        )
        .item(save_chat_item(context, target))
        .item(pop_out_item(context, target))
        .separator()
        .item(hide_item);
    if !target.is_group {
        let remove_state = context.state.clone();
        let remove_id = target.id.clone();
        popup = popup.item(
            PopupMenuItem::new(tr("chat_menu.remove_history"))
                .icon(menu_icon(IconName::Trash))
                .on_click(move |_, window, cx| {
                    confirm_remove_history(&remove_state, &remove_id, window, cx);
                }),
        );
    }
    if target.is_group {
        let leave_state = context.state.clone();
        let leave_id = target.id.clone();
        let title = target.title.clone();
        let member_count = target.member_count;
        popup = popup.item(
            PopupMenuItem::element(|_, _| {
                div()
                    .text_color(theme::red_soft())
                    .child(tr("chat_menu.leave"))
            })
            .icon(menu_icon(IconName::LogOut).text_color(theme::red_soft()))
            .on_click(move |_, window, cx| {
                confirm_leave(&leave_state, &leave_id, &title, member_count, window, cx);
            }),
        );
    }
    popup
}

fn pop_out_item(context: &MenuContext, target: &ChatMenuTarget) -> PopupMenuItem {
    let (state, chat_id) = (context.state.clone(), target.id.clone());
    PopupMenuItem::new(chat_pop_out::pop_out_chat_label())
        .icon(menu_icon(IconName::ExternalLink))
        .on_click(move |_, _, cx| chat_pop_out::pop_out_chat(&state, &chat_id, cx))
}

/// "Save chat...": asks where to save when the setting is on, then exports the whole chat into
/// `<directory>/<chat title>`, like the file downloads do.
fn save_chat_item(context: &MenuContext, target: &ChatMenuTarget) -> PopupMenuItem {
    let (state, chat_id, title) = (
        context.state.clone(),
        target.id.clone(),
        target.title.clone(),
    );
    PopupMenuItem::new(tr("chat_menu.save_chat"))
        .icon(menu_icon(IconName::Download))
        .on_click(move |_, _, cx| {
            let (demo, ask) = {
                let state = state.read(cx);
                (state.mode.demo, downloads::load_ask_where(&state.store))
            };
            let directory = if demo {
                downloads::demo_directory()
            } else {
                downloads::downloads_directory()
            };
            let name = downloads::free_name(
                &directory,
                &state::chat_export::chat_export_folder_name(&title),
            );
            if !ask {
                state.update(cx, |state, cx| {
                    state.start_chat_export(&chat_id, &title, directory, cx)
                });
                return;
            }
            let receiver = cx.prompt_for_new_path(&directory, Some(&name));
            let app = state.clone();
            let (chat_id, title) = (chat_id.clone(), title.clone());
            cx.spawn(async move |cx| {
                if let Ok(Ok(Some(target))) = receiver.await {
                    let directory = target
                        .parent()
                        .map(Path::to_path_buf)
                        .unwrap_or_else(downloads::downloads_directory);
                    cx.update(|cx| {
                        app.update(cx, |state, cx| {
                            state.start_chat_export(&chat_id, &title, directory, cx)
                        });
                    });
                }
            })
            .detach();
        })
}

const CHAT_NOTIFICATION_MODES: [(&str, ChatNotificationMode); 2] = [
    (
        "chat_menu.all_new_messages",
        ChatNotificationMode::AllNewMessages,
    ),
    ("chat_menu.mute", ChatNotificationMode::Mute),
];

const DESKTOP_NOTIFICATIONS: [(&str, DesktopNotifications); 2] = [
    (
        "chat_menu.desktop_match",
        DesktopNotifications::MatchAllChats,
    ),
    ("chat_menu.desktop_off", DesktopNotifications::Off),
];

const AGENT_WRITING_CHOICES: [(u32, fn() -> chrono::DateTime<chrono::Utc>); 3] = [
    (15, || chrono::Utc::now() + chrono::Duration::minutes(15)),
    (60, || chrono::Utc::now() + chrono::Duration::minutes(60)),
    (240, || chrono::Utc::now() + chrono::Duration::minutes(240)),
];

fn end_of_today() -> chrono::DateTime<chrono::Utc> {
    let tomorrow = chrono::Local::now().date_naive() + chrono::Duration::days(1);
    tomorrow
        .and_hms_opt(0, 0, 0)
        .and_then(|midnight| midnight.and_local_timezone(chrono::Local).earliest())
        .map(|midnight| midnight.with_timezone(&chrono::Utc))
        .unwrap_or_else(|| chrono::Utc::now() + chrono::Duration::hours(8))
}

fn agent_writing_submenu(
    popup: PopupMenu,
    window: &mut Window,
    cx: &mut Context<PopupMenu>,
    chat_id: &str,
) -> PopupMenu {
    let chat_id = chat_id.to_owned();
    let running = agent_api::free_writing(&chat_id, cx);
    popup.submenu_with_icon(
        Some(menu_icon(IconName::Bot)),
        tr("chat_menu.let_agents_write"),
        window,
        cx,
        move |submenu, _, _| {
            let grant = |until: fn() -> chrono::DateTime<chrono::Utc>| {
                let chat_id = chat_id.clone();
                move |_: &ClickEvent, _: &mut Window, cx: &mut App| {
                    agent_api::let_agents_write(&chat_id, until(), cx)
                }
            };
            let submenu = AGENT_WRITING_CHOICES
                .iter()
                .fold(
                    submenu.label(tr("chat_menu.let_agents_write_hint")),
                    |submenu, (minutes, until)| {
                        submenu.item(
                            PopupMenuItem::new(duration_label(*minutes)).on_click(grant(*until)),
                        )
                    },
                )
                .item(
                    PopupMenuItem::new(tr("chat_menu.until_end_of_day"))
                        .on_click(grant(end_of_today)),
                );
            let Some(running) = &running else {
                return submenu;
            };
            let until = running.until.with_timezone(&chrono::Local);
            let until = crate::format::clock_label(&until);
            let chat_id = chat_id.clone();
            submenu.separator().item(
                PopupMenuItem::new(tr_with(
                    "chat_menu.stop_agents_writing",
                    &[("time", &until)],
                ))
                .on_click(move |_, _, cx| agent_api::stop_free_writing(&chat_id, cx)),
            )
        },
    )
}

fn chat_notifications_submenu(
    popup: PopupMenu,
    window: &mut Window,
    cx: &mut Context<PopupMenu>,
    context: &MenuContext,
    target: &ChatMenuTarget,
) -> PopupMenu {
    let state = context.state.clone();
    let chat_id = target.id.clone();
    let mode = if target.muted {
        ChatNotificationMode::Mute
    } else {
        ChatNotificationMode::AllNewMessages
    };
    let desktop = state.read(cx).chat_desktop_notifications(&chat_id);
    popup.submenu_with_icon(
        Some(menu_icon(IconName::Bell)),
        tr("chat_menu.manage_notifications"),
        window,
        cx,
        move |submenu, _, _| {
            let choose = |chosen_mode: ChatNotificationMode,
                          chosen_desktop: DesktopNotifications| {
                let (state, chat_id) = (state.clone(), chat_id.clone());
                move |_: &ClickEvent, _: &mut Window, cx: &mut App| {
                    state.update(cx, |state, cx| {
                        state.set_chat_notifications(&chat_id, chosen_mode, chosen_desktop, cx)
                    });
                }
            };
            let submenu = submenu.label(tr("chat_menu.notification_mode"));
            let submenu =
                CHAT_NOTIFICATION_MODES
                    .iter()
                    .fold(submenu, |submenu, (label, value)| {
                        submenu.item(
                            PopupMenuItem::new(tr(label))
                                .checked(*value == mode)
                                .on_click(choose(*value, desktop)),
                        )
                    });
            let submenu = submenu
                .separator()
                .label(tr("chat_menu.desktop_preference"));
            DESKTOP_NOTIFICATIONS
                .iter()
                .fold(submenu, |submenu, (label, value)| {
                    submenu.item(
                        PopupMenuItem::new(tr(label))
                            .checked(*value == desktop)
                            .on_click(choose(mode, *value)),
                    )
                })
        },
    )
}

pub(crate) fn leave_description(member_count: usize) -> String {
    match member_count {
        0 | 1 => tr("chat_menu.leave_many"),
        2 => tr("chat_menu.leave_one"),
        count => tr_with("chat_menu.leave_n", &[("count", &(count - 1).to_string())]),
    }
}

fn confirm_remove_history(
    state: &Entity<AppState>,
    chat_id: &str,
    window: &mut Window,
    cx: &mut App,
) {
    let state = state.clone();
    let chat_id = chat_id.to_owned();
    window.open_alert_dialog(cx, move |alert, _, _| {
        let state = state.clone();
        let chat_id = chat_id.clone();
        let cancel = Button::new("remove-history-cancel")
            .label(tr("common.cancel"))
            .on_click(|_, window, cx| window.close_dialog(cx));
        let remove = Button::new("remove-history-confirm")
            .label(tr("common.remove"))
            .primary()
            .on_click(move |_, window, cx| {
                state.update(cx, |state, cx| state.remove_chat_history(&chat_id, cx));
                window.close_dialog(cx);
            });
        alert
            .title(tr("chat_menu.remove_history_title"))
            .description(tr("chat_menu.remove_history_text"))
            .footer(DialogFooter::new().child(cancel).child(remove))
            .on_ok(|_, _, _| false)
    });
}

pub(crate) fn confirm_leave(
    state: &Entity<AppState>,
    chat_id: &str,
    title: &str,
    member_count: usize,
    window: &mut Window,
    cx: &mut App,
) {
    let state = state.clone();
    let chat_id = chat_id.to_owned();
    let heading = tr_with(
        "chat_menu.leave_title",
        &[("title", &truncated(title, TITLE_LIMIT))],
    );
    let description = leave_description(member_count);
    window.open_alert_dialog(cx, move |alert, _, _| {
        let state = state.clone();
        let chat_id = chat_id.clone();
        let cancel = Button::new("leave-cancel")
            .label(tr("common.cancel"))
            .on_click(|_, window, cx| window.close_dialog(cx));
        let leave = Button::new("leave-confirm")
            .label(tr("common.leave"))
            .danger()
            .on_click(move |_, window, cx| {
                state.update(cx, |state, cx| state.leave_chat(&chat_id, cx));
                window.close_dialog(cx);
            });
        alert
            .title(heading.clone())
            .description(description.clone())
            .footer(DialogFooter::new().child(cancel).child(leave))
            .on_ok(|_, _, _| false)
    });
}

#[cfg(test)]
mod tests {
    use super::leave_description;

    #[test]
    fn leave_text_counts_the_other_members() {
        assert_eq!(
            leave_description(4),
            "The 3 other members see that you left. You can only come back if someone adds you."
        );
        assert!(leave_description(2).starts_with("The other member sees"));
        assert!(leave_description(0).starts_with("The other members see"));
    }
}
