use chatsvc::ChatSettingChange;
use gpui_kit::assets::IconName;
use gpui_kit::component::menu::{PopupMenu, PopupMenuItem};
use gpui_kit::*;

use super::channel_menu::notifications_submenu;
use super::widgets::menu_icon;
use crate::activity::{Entry, Kind};
use crate::activity_center::ActivityCenter;
use crate::app_state::AppState;
use crate::channel_menu::MenuEntry;
use crate::i18n::tr;
use crate::settings_section::SettingsSection;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ActivityMenuItem {
    CallBack,
    Chat,
    MarkRead,
    MarkUnread,
    Delete,
    ChannelNotifications,
    NotificationSettings,
    NoReactions,
    NoTeamMentions,
}

impl ActivityMenuItem {
    fn label(self) -> String {
        tr(match self {
            ActivityMenuItem::CallBack => "activity.call_back",
            ActivityMenuItem::Chat => "activity.chat",
            ActivityMenuItem::MarkRead => "activity.mark_read",
            ActivityMenuItem::MarkUnread => "activity.mark_unread",
            ActivityMenuItem::Delete => "activity.delete",
            ActivityMenuItem::ChannelNotifications => "sidebar.notifications",
            ActivityMenuItem::NotificationSettings => "activity.notification_settings",
            ActivityMenuItem::NoReactions => "activity.no_reactions",
            ActivityMenuItem::NoTeamMentions => "activity.no_team_mentions",
        })
    }

    fn icon(self) -> IconName {
        match self {
            ActivityMenuItem::CallBack => IconName::Phone,
            ActivityMenuItem::Chat => IconName::MessageCircle,
            ActivityMenuItem::MarkRead => IconName::MailOpen,
            ActivityMenuItem::MarkUnread => IconName::Mail,
            ActivityMenuItem::Delete => IconName::Trash,
            ActivityMenuItem::ChannelNotifications => IconName::Bell,
            ActivityMenuItem::NotificationSettings => IconName::Settings,
            ActivityMenuItem::NoReactions | ActivityMenuItem::NoTeamMentions => IconName::BellOff,
        }
    }
}

/// The items Teams gives each kind of activity (`getSupportedActions` in its worker script).
fn activity_menu_entries(entry: &Entry, known_channel: bool) -> Vec<MenuEntry<ActivityMenuItem>> {
    use ActivityMenuItem::*;
    let mut items = Vec::new();
    if entry.activity_type.eq_ignore_ascii_case("call") {
        let known_caller = entry
            .latest_actor()
            .is_some_and(|actor| actor.user_id.is_some());
        if entry.kind == Kind::MissedCall && known_caller {
            items.extend([CallBack, Chat]);
        }
        items.push(Delete);
        return items.into_iter().map(MenuEntry::Item).collect();
    }
    items.extend([if entry.read { MarkUnread } else { MarkRead }, Delete]);
    let subtype = |name: &str| entry.subtype.eq_ignore_ascii_case(name);
    let settings: &[ActivityMenuItem] = match entry.activity_type.as_str() {
        "reaction" | "reactionInChat" => &[NotificationSettings, NoReactions],
        "mention" if subtype("channel") || subtype("team") => {
            &[NotificationSettings, NoTeamMentions]
        }
        "follow"
            if known_channel
                && (subtype("channelNewMessage") || subtype("channelReplyMessage")) =>
        {
            &[ChannelNotifications]
        }
        "msGraph" | "thirdParty" => &[NotificationSettings],
        _ => &[],
    };
    let mut entries: Vec<_> = items.into_iter().map(MenuEntry::Item).collect();
    if !settings.is_empty() {
        entries.push(MenuEntry::Separator);
        entries.extend(settings.iter().copied().map(MenuEntry::Item));
    }
    entries
}

pub(super) fn activity_menu(
    popup: PopupMenu,
    app: &Entity<AppState>,
    activity: &Entity<ActivityCenter>,
    entry: &Entry,
    window: &mut Window,
    cx: &mut Context<PopupMenu>,
) -> PopupMenu {
    let read_only = app.read(cx).mode.read_only;
    let channel = app.read(cx).channel_notifications(&entry.conversation_id);
    let mut popup = popup;
    for menu_entry in activity_menu_entries(entry, channel.is_some()) {
        let item = match menu_entry {
            MenuEntry::Separator => {
                popup = popup.separator();
                continue;
            }
            MenuEntry::Item(ActivityMenuItem::ChannelNotifications) => {
                popup = notifications_submenu(
                    popup,
                    window,
                    cx,
                    app,
                    &entry.conversation_id,
                    channel.unwrap_or_default(),
                );
                continue;
            }
            MenuEntry::Item(item) => item,
        };
        let (app, activity) = (app.clone(), activity.clone());
        let id = entry.id.clone();
        let caller = entry.latest_actor().and_then(|actor| actor.user_id.clone());
        popup = popup.item(
            PopupMenuItem::new(item.label())
                .icon(menu_icon(item.icon()))
                .disabled(read_only && item != ActivityMenuItem::NotificationSettings)
                .on_click(move |_, _, cx| run(item, &app, &activity, &id, caller.as_deref(), cx)),
        );
    }
    popup
}

fn run(
    item: ActivityMenuItem,
    app: &Entity<AppState>,
    activity: &Entity<ActivityCenter>,
    id: &str,
    caller: Option<&str>,
    cx: &mut App,
) {
    match item {
        ActivityMenuItem::MarkRead => {
            activity.update(cx, |activity, cx| activity.mark_read(id, cx))
        }
        ActivityMenuItem::MarkUnread => {
            activity.update(cx, |activity, cx| activity.mark_unread(id, cx))
        }
        ActivityMenuItem::Delete => activity.update(cx, |activity, cx| activity.remove(id, cx)),
        _ => app.update(cx, |state, cx| match (item, caller) {
            (ActivityMenuItem::CallBack, Some(user_id)) => state.call_person_back(user_id, cx),
            (ActivityMenuItem::Chat, Some(user_id)) => state.open_chat_with(user_id, cx),
            (ActivityMenuItem::NotificationSettings, _) => {
                state.open_settings(SettingsSection::Notifications, cx)
            }
            (ActivityMenuItem::NoReactions, _) => {
                state.save_chat_setting(ChatSettingChange::NoLikes, cx)
            }
            (ActivityMenuItem::NoTeamMentions, _) => {
                state.save_chat_setting(ChatSettingChange::NoTeamAndChannelMentions, cx)
            }
            _ => {}
        }),
    }
}

#[cfg(test)]
mod tests {
    use super::ActivityMenuItem::*;
    use super::{MenuEntry, activity_menu_entries};
    use crate::activity::{Actor, Entry, Kind};

    fn entry(kind: Kind, activity_type: &str, subtype: &str) -> Entry {
        Entry {
            kind,
            activity_type: activity_type.into(),
            subtype: subtype.into(),
            actors: vec![Actor {
                user_id: Some("u1".into()),
                name: "Anna".into(),
            }],
            ..Entry::default()
        }
    }

    #[test]
    fn each_kind_of_activity_gets_the_items_of_teams() {
        let items = |entry: &Entry| activity_menu_entries(entry, true);
        let item = MenuEntry::Item;
        assert_eq!(
            items(&entry(Kind::MissedCall, "call", "missedCall")),
            [item(CallBack), item(Chat), item(Delete)]
        );
        assert_eq!(
            items(&entry(Kind::Call, "call", "voicemail")),
            [item(Delete)]
        );
        assert_eq!(
            items(&entry(Kind::Mention, "mention", "person")),
            [item(MarkRead), item(Delete)]
        );
        let read = Entry {
            read: true,
            ..entry(Kind::Reaction, "reactionInChat", "like")
        };
        assert_eq!(
            items(&read),
            [
                item(MarkUnread),
                item(Delete),
                MenuEntry::Separator,
                item(NotificationSettings),
                item(NoReactions)
            ]
        );
        assert!(items(&entry(Kind::Mention, "mention", "team")).contains(&item(NoTeamMentions)));
        assert!(
            items(&entry(Kind::Posted, "follow", "channelNewMessage"))
                .contains(&item(ChannelNotifications))
        );
    }
}
