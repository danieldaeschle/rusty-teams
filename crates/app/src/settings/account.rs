use gpui_kit::*;
use teams_core::{
    ActivityAlert, ChatSettingChange, EnterKeyBehavior, MeetingChatNotifications, MessageDensity,
    NotificationPreset, UpArrowBehavior,
};

use super::rows::{Choice, control_row, select};
use crate::app_state::AppState;
use crate::i18n::tr;

pub struct Labeled<T: 'static> {
    pub label: &'static str,
    pub value: T,
}

const fn option<T>(label: &'static str, value: T) -> Labeled<T> {
    Labeled { label, value }
}

pub const DENSITY: [Labeled<MessageDensity>; 2] = [
    option("settings.account.density_comfy", MessageDensity::Comfy),
    option("settings.account.density_compact", MessageDensity::Compact),
];

pub const ENTER_KEY: [Labeled<EnterKeyBehavior>; 2] = [
    option("settings.account.enter_send", EnterKeyBehavior::Send),
    option("settings.account.enter_new_line", EnterKeyBehavior::NewLine),
];

pub const UP_ARROW: [Labeled<UpArrowBehavior>; 3] = [
    option(
        "settings.account.up_navigate",
        UpArrowBehavior::NavigateToMessages,
    ),
    option("settings.account.up_edit", UpArrowBehavior::EditLastMessage),
    option("settings.account.up_stay", UpArrowBehavior::StayInCompose),
];

pub const PRESETS: [Labeled<NotificationPreset>; 3] = [
    option(
        "settings.account.preset_all",
        NotificationPreset::AllActivity,
    ),
    option(
        "settings.account.preset_mentions",
        NotificationPreset::MentionsAndReplies,
    ),
    option(
        "settings.account.preset_custom",
        NotificationPreset::Customised,
    ),
];

pub const CHAT_MESSAGES: [Labeled<ActivityAlert>; 2] = [
    option("settings.account.alert_banner", ActivityAlert::OnlyBanner),
    option("sidebar.notify_off", ActivityAlert::Off),
];

pub const MENTIONS: [Labeled<ActivityAlert>; 2] = [
    option(
        "settings.account.alert_feed_banner",
        ActivityAlert::BannerAndFeed,
    ),
    option("settings.account.alert_feed", ActivityAlert::OnlyFeed),
];

pub const ACTIVITY_OR_OFF: [Labeled<ActivityAlert>; 3] = [
    option(
        "settings.account.alert_feed_banner",
        ActivityAlert::BannerAndFeed,
    ),
    option("settings.account.alert_feed", ActivityAlert::OnlyFeed),
    option("sidebar.notify_off", ActivityAlert::Off),
];

pub const MEETING_CHATS: [Labeled<MeetingChatNotifications>; 3] = [
    option(
        "settings.account.meeting_mute",
        MeetingChatNotifications::Mute,
    ),
    option(
        "settings.account.meeting_unmute",
        MeetingChatNotifications::Unmute,
    ),
    option(
        "settings.account.meeting_mute_until_join",
        MeetingChatNotifications::MuteUntilJoin,
    ),
];

pub fn preset_detail(preset: NotificationPreset) -> String {
    tr(match preset {
        NotificationPreset::AllActivity => "settings.account.preset_all_detail",
        NotificationPreset::MentionsAndReplies => "settings.account.preset_mentions_detail",
        NotificationPreset::Customised => "settings.account.preset_custom_detail",
    })
}

pub fn meeting_chats_detail(setting: MeetingChatNotifications) -> String {
    tr(match setting {
        MeetingChatNotifications::Mute => "settings.account.meeting_mute_detail",
        MeetingChatNotifications::Unmute => "settings.account.meeting_unmute_detail",
        MeetingChatNotifications::MuteUntilJoin => "settings.account.meeting_until_join_detail",
    })
}

pub fn label_of<T: PartialEq + Copy>(options: &[Labeled<T>], current: T) -> String {
    options
        .iter()
        .find(|option| option.value == current)
        .map(|option| tr(option.label))
        .unwrap_or_default()
}

pub fn account_select<T: PartialEq + Copy + 'static>(
    app: &Entity<AppState>,
    (id, title, detail): (
        &'static str,
        impl Into<SharedString>,
        impl Into<SharedString>,
    ),
    options: &'static [Labeled<T>],
    current: T,
    change: fn(T) -> ChatSettingChange,
) -> Div {
    let choices = options
        .iter()
        .map(|option| {
            let (app, value) = (app.clone(), option.value);
            Choice::new(tr(option.label), value == current, move |cx| {
                app.update(cx, |state, cx| state.save_chat_setting(change(value), cx))
            })
        })
        .collect();
    control_row(
        title,
        detail,
        select(id, label_of(options, current), false, choices),
    )
}

#[cfg(test)]
mod tests {
    use teams_core::{ActivityAlert, MeetingChatNotifications, MessageDensity, UpArrowBehavior};

    use super::{CHAT_MESSAGES, DENSITY, MEETING_CHATS, MENTIONS, UP_ARROW, label_of};

    #[test]
    fn every_value_has_a_teams_label() {
        let _guard = crate::i18n::locale_test_lock();
        assert_eq!(
            label_of(&DENSITY, MessageDensity::Compact),
            "settings.account.density_compact"
        );
        assert_eq!(
            label_of(&UP_ARROW, UpArrowBehavior::default()),
            "settings.account.up_edit"
        );
        assert_eq!(
            label_of(&MEETING_CHATS, MeetingChatNotifications::default()),
            "settings.account.meeting_mute_until_join"
        );
        assert_eq!(
            label_of(&CHAT_MESSAGES, ActivityAlert::OnlyBanner),
            "settings.account.alert_banner"
        );
        assert_eq!(label_of(&MENTIONS, ActivityAlert::Off), "");
    }
}
