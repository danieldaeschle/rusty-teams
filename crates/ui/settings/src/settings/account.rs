use gpui_kit::*;
use teams_core::{
    ActivityAlert, ChatSettingChange, EnterKeyBehavior, MeetingChatNotifications, MessageDensity,
    MissedActivityEmails, NotificationPreset, UpArrowBehavior,
};

use crate::app_state::AppState;
use crate::i18n::{tr, tr_shortcut};
use crate::views::settings_rows::{Choice, control_row, select};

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

const EMAILS_HOURLY: Labeled<MissedActivityEmails> = option(
    "settings.account.emails_hourly",
    MissedActivityEmails::Hourly,
);
const EMAILS_DAILY: Labeled<MissedActivityEmails> =
    option("settings.account.emails_daily", MissedActivityEmails::Daily);
const EMAILS_OFF: Labeled<MissedActivityEmails> =
    option("sidebar.notify_off", MissedActivityEmails::Never);

const MISSED_ACTIVITY_EMAILS: [Labeled<MissedActivityEmails>; 6] = [
    option(
        "settings.account.emails_immediately",
        MissedActivityEmails::Immediately,
    ),
    option(
        "settings.account.emails_10_minutes",
        MissedActivityEmails::Every10Minutes,
    ),
    EMAILS_HOURLY,
    option(
        "settings.account.emails_8_hours",
        MissedActivityEmails::Every8Hours,
    ),
    EMAILS_DAILY,
    EMAILS_OFF,
];

/// Teams offers fewer choices on a personal account. One that has another choice gets the full list,
/// so what is set stays visible.
const PERSONAL_MISSED_ACTIVITY_EMAILS: [Labeled<MissedActivityEmails>; 3] =
    [EMAILS_HOURLY, EMAILS_DAILY, EMAILS_OFF];

pub fn missed_activity_emails(
    personal_account: bool,
    current: MissedActivityEmails,
) -> &'static [Labeled<MissedActivityEmails>] {
    let personal = &PERSONAL_MISSED_ACTIVITY_EMAILS;
    if personal_account && personal.iter().any(|option| option.value == current) {
        personal
    } else {
        &MISSED_ACTIVITY_EMAILS
    }
}

pub fn preset_detail(preset: NotificationPreset) -> String {
    tr(match preset {
        NotificationPreset::AllActivity => "settings.account.preset_all_detail",
        NotificationPreset::MentionsAndReplies => "settings.account.preset_mentions_detail",
        NotificationPreset::Customised => "settings.account.preset_custom_detail",
    })
}

pub fn label_of<T: PartialEq + Copy>(options: &[Labeled<T>], current: T) -> String {
    options
        .iter()
        .find(|option| option.value == current)
        .map(|option| tr_shortcut(option.label))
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
) -> Stateful<Div> {
    let choices = options
        .iter()
        .map(|option| {
            let (app, value) = (app.clone(), option.value);
            Choice::new(tr_shortcut(option.label), value == current, move |cx| {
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
    use teams_core::{
        ActivityAlert, MeetingChatNotifications, MessageDensity, MissedActivityEmails,
        UpArrowBehavior,
    };

    use super::{
        CHAT_MESSAGES, DENSITY, MEETING_CHATS, MENTIONS, UP_ARROW, label_of, missed_activity_emails,
    };

    #[test]
    fn every_value_has_a_teams_label() {
        let _guard = crate::i18n::locale_test_lock();
        assert_eq!(label_of(&DENSITY, MessageDensity::Compact), "Compact");
        assert_eq!(
            label_of(&UP_ARROW, UpArrowBehavior::default()),
            "Edit last message"
        );
        assert_eq!(
            label_of(&MEETING_CHATS, MeetingChatNotifications::MuteUntilJoin),
            "Mute until I join or send a message"
        );
        assert_eq!(
            label_of(&CHAT_MESSAGES, ActivityAlert::OnlyBanner),
            "Show in banner"
        );
        assert_eq!(label_of(&MENTIONS, ActivityAlert::Off), "");
    }

    #[test]
    fn missed_activity_emails_offer_what_teams_offers() {
        let _guard = crate::i18n::locale_test_lock();
        let labels = |personal_account| -> Vec<String> {
            let default = MissedActivityEmails::default_for(personal_account);
            missed_activity_emails(personal_account, default)
                .iter()
                .map(|option| crate::i18n::tr(option.label))
                .collect()
        };
        assert_eq!(
            labels(false),
            [
                "As soon as possible",
                "Once every 10 mins",
                "Once every hour",
                "Once every 8 hours",
                "Daily",
                "Off",
            ]
        );
        assert_eq!(labels(true), ["Once every hour", "Daily", "Off"]);
        for (personal_account, label) in [(false, "Once every hour"), (true, "Daily")] {
            let default = MissedActivityEmails::default_for(personal_account);
            let options = missed_activity_emails(personal_account, default);
            assert_eq!(label_of(options, default), label);
        }
        for choice in MissedActivityEmails::ALL {
            assert_ne!(label_of(missed_activity_emails(true, choice), choice), "");
        }
    }
}
