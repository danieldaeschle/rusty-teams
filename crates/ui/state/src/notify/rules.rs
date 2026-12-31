use std::collections::HashMap;
use std::time::{Duration, Instant};

use calling::Progress;
use chrono::{DateTime, Utc};
use store::{ChannelNotificationLevel, ChannelNotifications, MeetingAnswer, MessageImportance};
use teams_core::{
    ActivityAlert, DesktopNotifications, ImageRef, MeetingChatNotifications,
    NotificationAccountSettings, NotificationPreset, PreviewEmoji, TextPreview,
};

use super::sound_settings::SoundSettings;
use super::sounds::Ringtone;
use crate::call::{CallKind, CallModel};
use chatsvc::sounds::RingtoneCallType;

pub const SOUND_THROTTLE: Duration = Duration::from_secs(10);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Corner {
    TopLeft,
    TopRight,
    BottomLeft,
    #[default]
    BottomRight,
}

impl Corner {
    pub const ALL: [Corner; 4] = [
        Corner::TopLeft,
        Corner::TopRight,
        Corner::BottomLeft,
        Corner::BottomRight,
    ];

    pub fn label(self) -> String {
        match self {
            Corner::TopLeft => app_base::ui_locale::tr("state.corner.top_left"),
            Corner::TopRight => app_base::ui_locale::tr("state.corner.top_right"),
            Corner::BottomLeft => app_base::ui_locale::tr("state.corner.bottom_left"),
            Corner::BottomRight => app_base::ui_locale::tr("state.corner.bottom_right"),
        }
    }

    pub fn key(self) -> &'static str {
        match self {
            Corner::TopLeft => "top_left",
            Corner::TopRight => "top_right",
            Corner::BottomLeft => "bottom_left",
            Corner::BottomRight => "bottom_right",
        }
    }

    pub fn from_key(key: &str) -> Option<Corner> {
        Corner::ALL.into_iter().find(|corner| corner.key() == key)
    }

    pub fn is_bottom(self) -> bool {
        matches!(self, Corner::BottomLeft | Corner::BottomRight)
    }

    pub fn is_right(self) -> bool {
        matches!(self, Corner::TopRight | Corner::BottomRight)
    }

    pub fn next(self) -> Corner {
        let index = Corner::ALL
            .iter()
            .position(|corner| *corner == self)
            .unwrap_or(0);
        Corner::ALL[(index + 1) % Corner::ALL.len()]
    }
}

/// How long a notification stays, with the times Teams offers.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Stay {
    /// Mentions stay longer than other messages.
    #[default]
    Automatic,
    Seconds(u16),
}

impl Stay {
    pub const ALL: [Stay; 7] = [
        Stay::Automatic,
        Stay::Seconds(5),
        Stay::Seconds(7),
        Stay::Seconds(15),
        Stay::Seconds(30),
        Stay::Seconds(60),
        Stay::Seconds(300),
    ];

    pub fn label(self) -> String {
        use app_base::ui_locale::{tr, tr_with};
        let count = |count: u16| count.to_string();
        match self {
            Stay::Automatic => tr("settings.notifications.stay_automatic"),
            Stay::Seconds(60) => tr("settings.notifications.stay_minute"),
            Stay::Seconds(seconds) if seconds > 60 => tr_with(
                "settings.notifications.stay_minutes",
                &[("count", &count(seconds / 60))],
            ),
            Stay::Seconds(seconds) => tr_with(
                "settings.notifications.stay_seconds",
                &[("count", &count(seconds))],
            ),
        }
    }

    pub fn key(self) -> String {
        match self {
            Stay::Automatic => "automatic".to_owned(),
            Stay::Seconds(seconds) => seconds.to_string(),
        }
    }

    pub fn from_key(key: &str) -> Option<Stay> {
        Stay::ALL.into_iter().find(|stay| stay.key() == key)
    }
}

/// How much room a message notification takes, with the two sizes of Teams.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ToastSize {
    #[default]
    Comfy,
    /// One line of text, with the reply button beside it.
    Compact,
}

impl ToastSize {
    pub const ALL: [ToastSize; 2] = [ToastSize::Comfy, ToastSize::Compact];

    pub fn label(self) -> String {
        app_base::ui_locale::tr(match self {
            ToastSize::Comfy => "settings.notifications.size_comfy",
            ToastSize::Compact => "settings.notifications.size_compact",
        })
    }

    pub fn key(self) -> &'static str {
        match self {
            ToastSize::Comfy => "comfy",
            ToastSize::Compact => "compact",
        }
    }

    pub fn from_key(key: &str) -> Option<ToastSize> {
        ToastSize::ALL.into_iter().find(|size| size.key() == key)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Settings {
    /// Master switch: no toast, desktop notification, sound, flash, ring or reminder at all.
    pub all_off: bool,
    /// Toasts, ring and meeting cards show inside the main window, never as windows of their own
    /// or as desktop notifications.
    pub in_app_only: bool,
    pub account: NotificationAccountSettings,
    pub corner: Corner,
    pub stay: Stay,
    pub size: ToastSize,
    pub flash: bool,
    pub system_notifications: bool,
    pub unread_badge: bool,
    pub show_in_tray: bool,
    pub close_to_tray: bool,
    pub mute_in_calls: bool,
    /// Play Teams' own notification sounds instead of letting the OS alert sound accompany
    /// Linux desktop notifications.
    pub use_teams_sound: bool,
    pub sounds: SoundSettings,
}

impl Settings {
    /// Linux already routes to its desktop service unless in-app delivery is forced.
    pub fn use_system_notifications(&self) -> bool {
        !self.in_app_only && (cfg!(target_os = "linux") || self.system_notifications)
    }

    /// Whether Rusty Teams plays its own notification sound instead of leaving the alert sound
    /// to Linux desktop notifications.
    pub fn plays_teams_notification_sound(&self) -> bool {
        self.use_teams_sound || !cfg!(target_os = "linux") || !self.use_system_notifications()
    }
}

impl Default for Settings {
    fn default() -> Self {
        Settings {
            all_off: false,
            in_app_only: false,
            account: NotificationAccountSettings::default(),
            corner: Corner::BottomRight,
            stay: Stay::Automatic,
            size: ToastSize::Comfy,
            flash: true,
            system_notifications: cfg!(target_os = "linux"),
            unread_badge: true,
            show_in_tray: true,
            close_to_tray: true,
            mute_in_calls: false,
            use_teams_sound: true,
            sounds: SoundSettings::default(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ChatKind {
    Direct,
    Group { member_count: usize },
    Channel { team: String, channel: String },
}

/// As many as the inline images a new message may fetch on arrival (`MAX_ARRIVAL_PREVIEWS`).
const MAX_ARRIVAL_PICTURES: usize = 4;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Preview {
    Text(String),
    /// Text with org emoji, whose pictures the toast draws in place of their `:name:`, or mentions.
    EmojiText(TextPreview),
    Image,
}

impl Preview {
    pub fn text(&self) -> Option<&str> {
        match self {
            Preview::Text(text) => Some(text),
            Preview::EmojiText(preview) => Some(&preview.text),
            Preview::Image => None,
        }
    }

    pub fn emoji(&self) -> &[PreviewEmoji] {
        match self {
            Preview::EmojiText(preview) => &preview.emoji,
            Preview::Text(_) | Preview::Image => &[],
        }
    }

    pub fn mentions(&self) -> &[std::ops::Range<usize>] {
        match self {
            Preview::EmojiText(preview) => &preview.mentions,
            Preview::Text(_) | Preview::Image => &[],
        }
    }

    /// The emoji pictures a toast may fetch although nobody opened the chat yet: the first few
    /// different ones, about what its two lines show.
    pub fn arrival_pictures(&self) -> Vec<ImageRef> {
        let mut seen = std::collections::HashSet::new();
        self.emoji()
            .iter()
            .filter_map(|emoji| chatsvc::org_emoji_arrival_url(&emoji.url))
            .filter(|url| seen.insert(url.clone()))
            .take(MAX_ARRIVAL_PICTURES)
            .map(|url| ImageRef {
                id: String::new(),
                url,
                width: None,
                height: None,
                alt: None,
            })
            .collect()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct ChannelSignals {
    pub mentions_channel: bool,
    pub mentions_team: bool,
    /// A mention of a tag I am in, or of a chat.
    pub mentions_other_group: bool,
    /// A mention of a tag. The message does not say whether I am in it.
    pub mentions_tag: bool,
    pub in_my_thread: bool,
    pub hidden: bool,
    pub is_reply: bool,
    pub notifications: ChannelNotifications,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct ChatSignals {
    pub meeting: bool,
    pub participated: bool,
    /// How I answered the invitation of a meeting chat. `None`: not known yet.
    pub meeting_answer: Option<MeetingAnswer>,
    pub desktop: DesktopNotifications,
    pub from_priority_contact: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Incoming {
    pub conversation_id: String,
    pub message_id: String,
    pub kind: ChatKind,
    pub chat_title: String,
    pub sender_id: Option<String>,
    pub sender_name: String,
    pub preview: Preview,
    pub mentions_me: bool,
    /// The mention is @everyone in a chat, with no personal mention beside it.
    pub everyone_only: bool,
    /// The message has an @everyone in a chat that counts for me, with or without a personal
    /// mention beside it.
    pub mentions_everyone: bool,
    pub muted: bool,
    pub signals: ChannelSignals,
    pub chat: ChatSignals,
    pub created_at: DateTime<Utc>,
    pub importance: MessageImportance,
}

impl Incoming {
    pub fn is_direct(&self) -> bool {
        self.kind == ChatKind::Direct
    }

    /// Teams counts priority contacts only in a chat with that one person.
    pub fn is_priority(&self) -> bool {
        self.is_direct() && self.chat.from_priority_contact
    }

    pub fn is_urgent(&self) -> bool {
        self.importance == MessageImportance::Urgent
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Environment {
    pub chat_in_foreground: bool,
    pub system_quiet: bool,
    pub own_do_not_disturb: bool,
    pub paused: bool,
    pub own_busy: bool,
    pub in_call: bool,
    /// What the menu of the running meeting says, instead of the setting for all calls.
    pub muted_for_meeting: Option<bool>,
}

impl Environment {
    pub fn busy(&self) -> bool {
        self.in_call || self.own_busy
    }

    fn muted_by_call(&self, settings: &Settings) -> bool {
        self.in_call && self.muted_for_meeting.unwrap_or(settings.mute_in_calls)
    }
}

pub fn in_call(server_in_call: bool, native_call: Option<&CallModel>) -> bool {
    server_in_call || native_call.is_some_and(CallModel::is_active)
}

pub fn should_ringback(native_call: Option<&CallModel>) -> bool {
    native_call.is_some_and(|model| {
        !model.incoming
            && model.kind != CallKind::Meeting
            && model.is_connecting()
            && matches!(model.progress, Some(Progress::Calling | Progress::Ringing))
    })
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Decision {
    pub toast: bool,
    pub sound: bool,
    pub urgent_sound: bool,
}

pub fn alerts(account: &NotificationAccountSettings, incoming: &Incoming) -> bool {
    channel_alerts(account, incoming) && (!incoming.muted || incoming.mentions_me)
}

/// The same message once it is known that I am in the tag it mentions.
pub fn with_my_tag(mut incoming: Incoming) -> Incoming {
    incoming.signals.mentions_other_group = true;
    incoming
}

/// Whether the message shows a toast only if I am in the tag it mentions.
pub fn waits_for_tag(settings: &Settings, incoming: &Incoming, environment: Environment) -> bool {
    incoming.signals.mentions_tag
        && !decide(settings, incoming, environment).toast
        && decide(settings, &with_my_tag(incoming.clone()), environment).toast
}

/// @channel and @team follow the account's "Channel mentions" and "Team mentions", not the
/// channel's own setting, as in Teams.
fn group_mention_alert(
    account: &NotificationAccountSettings,
    signals: ChannelSignals,
) -> ActivityAlert {
    [
        (signals.mentions_channel, account.channel_mentions),
        (signals.mentions_team, account.team_mentions),
    ]
    .into_iter()
    .filter(|(mentioned, _)| *mentioned)
    .map(|(_, alert)| alert)
    .max_by_key(|alert| match alert {
        ActivityAlert::Off => 0,
        ActivityAlert::OnlyFeed => 1,
        ActivityAlert::OnlyBanner | ActivityAlert::BannerAndFeed => 2,
    })
    .unwrap_or(ActivityAlert::Off)
}

fn channel_alerts(account: &NotificationAccountSettings, incoming: &Incoming) -> bool {
    if !matches!(incoming.kind, ChatKind::Channel { .. }) || incoming.mentions_me {
        return true;
    }
    let signals = incoming.signals;
    if signals.hidden {
        return false;
    }
    if signals.mentions_other_group
        || signals.in_my_thread
        || group_mention_alert(account, signals) != ActivityAlert::Off
    {
        return true;
    }
    let notifications = signals.notifications;
    notifications.level != ChannelNotificationLevel::Off
        && (!signals.is_reply || notifications.include_replies)
}

fn channel_toasts(account: &NotificationAccountSettings, incoming: &Incoming) -> bool {
    if !matches!(incoming.kind, ChatKind::Channel { .. }) || incoming.mentions_me {
        return true;
    }
    let signals = incoming.signals;
    signals.mentions_other_group
        || signals.in_my_thread
        || group_mention_alert(account, signals).shows_banner()
        || (signals.notifications.level == ChannelNotificationLevel::BannerAndFeed
            && (!signals.is_reply || signals.notifications.include_replies))
}

fn account_toasts(account: &NotificationAccountSettings, incoming: &Incoming) -> bool {
    if matches!(incoming.kind, ChatKind::Channel { .. }) {
        let group_banner = group_mention_alert(account, incoming.signals).shows_banner();
        return if incoming.mentions_me {
            account.personal_mentions.shows_banner() || group_banner
        } else {
            account.preset != NotificationPreset::MentionsAndReplies
                || incoming.signals.in_my_thread
                || incoming.signals.mentions_other_group
                || group_banner
        };
    }
    let chat = incoming.chat;
    if chat.desktop == DesktopNotifications::Off {
        return false;
    }
    if incoming.mentions_me {
        // Like a channel's @channel beside a personal mention: either setting can ask for the
        // banner. @everyone has its own "Everyone in chat @mentions".
        let personal = !incoming.everyone_only && account.personal_mentions.shows_banner();
        let everyone = incoming.mentions_everyone && account.everyone_mentions.shows_banner();
        return personal || everyone;
    }
    let quiet = |setting: MeetingChatNotifications| match setting {
        MeetingChatNotifications::Mute => true,
        MeetingChatNotifications::MuteUntilJoin => !chat.participated,
        MeetingChatNotifications::Unmute => false,
    };
    let meeting_muted = chat.meeting
        && match chat.meeting_answer {
            Some(MeetingAnswer::Unmuted) => false,
            Some(MeetingAnswer::NotComing) => !chat.participated,
            Some(MeetingAnswer::Accepted) => quiet(account.accepted_meetings),
            Some(MeetingAnswer::Open) | None => quiet(account.open_meetings),
        };
    !meeting_muted
        && (chat.desktop == DesktopNotifications::On || account.chat_messages.shows_banner())
}

pub fn shows_preview(settings: &Settings) -> bool {
    settings.account.show_preview
}

const SILENT: Decision = Decision {
    toast: false,
    sound: false,
    urgent_sound: false,
};

/// Teams lets urgent messages through Do not disturb ("You'll only get notifications for urgent messages and from your priority contacts").
pub fn decide(settings: &Settings, incoming: &Incoming, environment: Environment) -> Decision {
    let urgent = incoming.is_urgent();
    let breaks_through = urgent || incoming.is_priority();
    let suppressed = settings.all_off
        || !alerts(&settings.account, incoming)
        || !channel_toasts(&settings.account, incoming)
        || environment.chat_in_foreground
        || environment.system_quiet
        || (environment.own_do_not_disturb && !breaks_through)
        || environment.paused
        || environment.muted_by_call(settings)
        || (!urgent && !account_toasts(&settings.account, incoming));
    if suppressed {
        return SILENT;
    }
    let busy_allows = settings.sounds.sound_when_busy || !environment.busy();
    let normal_sound = match environment.own_do_not_disturb {
        true => settings.sounds.urgent_sound,
        false => settings.sounds.notification_sound,
    };
    let urgent_sound = urgent && settings.sounds.urgent_sound && busy_allows;
    Decision {
        toast: true,
        sound: urgent_sound || (!urgent && normal_sound && busy_allows),
        urgent_sound,
    }
}

pub fn decide_proposal(
    settings: &Settings,
    desktop: DesktopNotifications,
    environment: Environment,
) -> Decision {
    let suppressed = settings.all_off
        || desktop == DesktopNotifications::Off
        || environment.chat_in_foreground
        || environment.system_quiet
        || environment.own_do_not_disturb
        || environment.paused
        || environment.muted_by_call(settings);
    if suppressed {
        return SILENT;
    }
    Decision {
        toast: true,
        sound: settings.sounds.notification_sound
            && (settings.sounds.sound_when_busy || !environment.busy()),
        urgent_sound: false,
    }
}

fn busy_allows_sound(settings: &Settings, busy: bool) -> bool {
    !busy || settings.sounds.sound_when_busy
}

pub fn ringtone_for(
    settings: &Settings,
    call_type: RingtoneCallType,
    in_call: bool,
    busy: bool,
) -> Option<Ringtone> {
    let audible = !settings.all_off
        && settings.sounds.call_and_meeting_sound
        && busy_allows_sound(settings, busy);
    audible.then_some(if in_call {
        Ringtone::Beep
    } else {
        settings.sounds.ringtones.get(call_type)
    })
}

pub fn meeting_start_sound(settings: &Settings, busy: bool) -> bool {
    !settings.all_off && settings.sounds.call_and_meeting_sound && busy_allows_sound(settings, busy)
}

#[derive(Default)]
pub struct SoundThrottle {
    last_played: HashMap<String, Instant>,
}

impl SoundThrottle {
    pub fn allow(&mut self, conversation_id: &str, now: Instant) -> bool {
        let allowed = self
            .last_played
            .get(conversation_id)
            .is_none_or(|last| now.duration_since(*last) >= SOUND_THROTTLE);
        if allowed {
            self.last_played.insert(conversation_id.to_owned(), now);
        }
        allowed
    }
}

pub fn should_flash(settings: &Settings, toast_shown: bool, window_active: bool) -> bool {
    !settings.all_off && settings.flash && toast_shown && !window_active
}

#[cfg(test)]
mod tests {
    use calling::{CallState, EndReason};
    use teams_core::ActivityAlert;

    use super::*;

    fn incoming(kind: ChatKind) -> Incoming {
        Incoming {
            conversation_id: "chat".into(),
            message_id: "1".into(),
            kind,
            chat_title: "Chat".into(),
            sender_id: Some("u1".into()),
            sender_name: "Mara".into(),
            preview: Preview::Text("Hello".into()),
            mentions_me: false,
            everyone_only: false,
            mentions_everyone: false,
            muted: false,
            signals: ChannelSignals::default(),
            chat: ChatSignals::default(),
            created_at: Utc::now(),
            importance: Default::default(),
        }
    }

    fn channel() -> Incoming {
        incoming(ChatKind::Channel {
            team: "Team".into(),
            channel: "General".into(),
        })
    }

    fn group() -> Incoming {
        incoming(ChatKind::Group { member_count: 5 })
    }

    #[test]
    fn a_toast_fetches_no_emoji_picture_from_another_site() {
        let emoji = |url: &str| PreviewEmoji {
            range: 0..6,
            url: url.into(),
        };
        let org = chatsvc::custom_emoji("ship;0-demo-d2-abc")
            .unwrap()
            .image_url();
        let preview = Preview::EmojiText(TextPreview {
            text: ":ship:".into(),
            emoji: vec![emoji("https://example.com/ship.png"), emoji(&org)],
            ..TextPreview::default()
        });
        let fetched: Vec<_> = preview
            .arrival_pictures()
            .into_iter()
            .map(|picture| picture.url)
            .collect();
        assert_eq!(fetched, [org]);
    }

    #[test]
    fn a_toast_fetches_a_few_different_emoji_pictures() {
        let emoji: Vec<_> = ["a", "a", "b", "c", "d", "e"]
            .iter()
            .enumerate()
            .map(|(index, object)| PreviewEmoji {
                range: index..index + 1,
                url: chatsvc::custom_emoji(&format!("x;0-demo-d2-{object}"))
                    .unwrap()
                    .image_url(),
            })
            .collect();
        let preview = Preview::EmojiText(TextPreview {
            text: "abcdef".into(),
            emoji,
            ..TextPreview::default()
        });
        let fetched: Vec<_> = preview
            .arrival_pictures()
            .into_iter()
            .map(|picture| picture.url.rsplit('/').nth(2).unwrap().to_owned())
            .collect();
        assert_eq!(
            fetched,
            ["0-demo-d2-a", "0-demo-d2-b", "0-demo-d2-c", "0-demo-d2-d"]
        );
    }

    #[test]
    fn paused_notifications_stay_silent_even_when_urgent() {
        let mut incoming = incoming(ChatKind::Direct);
        incoming.importance = MessageImportance::Urgent;
        let paused = Environment {
            paused: true,
            ..Environment::default()
        };
        assert_eq!(decide(&Settings::default(), &incoming, paused), SILENT);
    }

    #[test]
    fn turning_every_notification_off_silences_everything() {
        let off = Settings {
            all_off: true,
            ..Settings::default()
        };
        let mut urgent = incoming(ChatKind::Direct);
        urgent.importance = MessageImportance::Urgent;
        assert_eq!(decide(&off, &urgent, Environment::default()), SILENT);
        assert_eq!(decide(&off, &group(), Environment::default()), SILENT);
        assert_eq!(
            decide_proposal(&off, DesktopNotifications::On, Environment::default()),
            SILENT
        );
        assert_eq!(
            ringtone_for(&off, RingtoneCallType::Regular, false, false),
            None
        );
        assert!(!meeting_start_sound(&off, false));
        assert!(!should_flash(&off, true, false));
        assert!(should_flash(&Settings::default(), true, false));
    }

    #[test]
    fn keeping_notifications_in_the_app_still_shows_and_sounds_them() {
        let in_app = Settings {
            in_app_only: true,
            ..Settings::default()
        };
        assert_eq!(
            decide(&in_app, &group(), Environment::default()),
            decide(&Settings::default(), &group(), Environment::default())
        );
    }

    #[test]
    fn plain_message_gets_toast_and_sound() {
        let decision = decide(&Settings::default(), &group(), Environment::default());
        assert_eq!(
            decision,
            Decision {
                toast: true,
                sound: true,
                urgent_sound: false,
            }
        );
    }

    #[test]
    fn proposals_toast_like_messages_but_ignore_chat_mute() {
        let settings = Settings::default();
        let shown = decide_proposal(
            &settings,
            DesktopNotifications::default(),
            Environment::default(),
        );
        assert!(shown.toast && shown.sound);
        for environment in [
            Environment {
                chat_in_foreground: true,
                ..Default::default()
            },
            Environment {
                own_do_not_disturb: true,
                ..Default::default()
            },
            Environment {
                system_quiet: true,
                ..Default::default()
            },
        ] {
            assert_eq!(
                decide_proposal(&settings, DesktopNotifications::default(), environment),
                SILENT
            );
        }
        assert_eq!(
            decide_proposal(&settings, DesktopNotifications::Off, Environment::default()),
            SILENT
        );
    }

    #[test]
    fn foreground_chat_is_silent() {
        let environment = Environment {
            chat_in_foreground: true,
            ..Default::default()
        };
        assert_eq!(decide(&Settings::default(), &group(), environment), SILENT);
    }

    #[test]
    fn focus_assist_and_dnd_are_silent() {
        for environment in [
            Environment {
                system_quiet: true,
                ..Default::default()
            },
            Environment {
                own_do_not_disturb: true,
                ..Default::default()
            },
        ] {
            assert_eq!(decide(&Settings::default(), &group(), environment), SILENT);
        }
    }

    #[test]
    fn a_priority_contact_passes_do_not_disturb_only_in_the_chat_with_them() {
        let dnd = Environment {
            own_do_not_disturb: true,
            ..Default::default()
        };
        let from = |kind, from_priority_contact| Incoming {
            kind,
            chat: ChatSignals {
                from_priority_contact,
                ..ChatSignals::default()
            },
            ..group()
        };
        let mut settings = Settings::default();
        settings.sounds.urgent_sound = true;
        let shown = decide(&settings, &from(ChatKind::Direct, true), dnd);
        assert!(shown.toast && shown.sound && !shown.urgent_sound);
        settings.sounds.urgent_sound = false;
        let quiet = decide(&settings, &from(ChatKind::Direct, true), dnd);
        assert!(quiet.toast && !quiet.sound);
        assert_eq!(
            decide(&settings, &from(ChatKind::Direct, false), dnd),
            SILENT
        );
        assert_eq!(decide(&settings, &from(group().kind, true), dnd), SILENT);
        settings.all_off = true;
        assert_eq!(
            decide(&settings, &from(ChatKind::Direct, true), dnd),
            SILENT
        );
    }

    fn urgent() -> Incoming {
        Incoming {
            importance: MessageImportance::Urgent,
            ..group()
        }
    }

    #[test]
    fn urgent_passes_do_not_disturb_and_the_account_rules_with_the_urgent_sound() {
        let dnd = Environment {
            own_do_not_disturb: true,
            ..Default::default()
        };
        assert_eq!(
            decide(&Settings::default(), &urgent(), dnd),
            Decision {
                toast: true,
                sound: true,
                urgent_sound: true,
            }
        );
        let mut chat_off = urgent();
        chat_off.chat.desktop = DesktopNotifications::Off;
        assert!(decide(&Settings::default(), &chat_off, Environment::default()).toast);
        let foreground = Environment {
            chat_in_foreground: true,
            ..Default::default()
        };
        assert_eq!(decide(&Settings::default(), &urgent(), foreground), SILENT);
    }

    #[test]
    fn urgent_sound_follows_its_own_setting() {
        let mut settings = Settings::default();
        settings.sounds.urgent_sound = false;
        let decision = decide(&settings, &urgent(), Environment::default());
        assert!(decision.toast && !decision.sound && !decision.urgent_sound);
        settings.sounds.urgent_sound = true;
        settings.sounds.notification_sound = false;
        let decision = decide(&settings, &urgent(), Environment::default());
        assert!(decision.sound && decision.urgent_sound);
        let important = Incoming {
            importance: MessageImportance::High,
            ..group()
        };
        assert!(!decide(&settings, &important, Environment::default()).sound);
    }

    #[test]
    fn in_call_follows_server_presence_or_a_live_native_call() {
        let model = |state| {
            let mut model = CallModel::incoming("Bea", "8:orgid:b", "Bea");
            model.state = state;
            model
        };
        let since = std::time::Instant::now();
        assert!(!in_call(false, None));
        assert!(in_call(true, None));
        assert!(in_call(false, Some(&model(CallState::Connecting))));
        assert!(in_call(false, Some(&model(CallState::Connected { since }))));
        assert!(in_call(
            false,
            Some(&model(CallState::Reconnecting { since }))
        ));
        assert!(!in_call(false, Some(&model(CallState::Idle))));
        assert!(!in_call(
            false,
            Some(&model(CallState::Ended {
                reason: EndReason::LocalHangup
            }))
        ));
    }

    #[test]
    fn ringback_plays_only_while_an_outgoing_non_meeting_call_is_connecting() {
        let callees = [("8:orgid:a".to_owned(), "Ana".to_owned())];
        let outgoing = |progress: Option<Progress>, state: CallState| {
            let mut model = CallModel::people("Ana", &callees);
            model.progress = progress;
            model.state = state;
            model
        };
        let since = std::time::Instant::now();
        assert!(!should_ringback(None));
        assert!(!should_ringback(Some(&outgoing(
            None,
            CallState::Connecting
        ))));
        assert!(should_ringback(Some(&outgoing(
            Some(Progress::Calling),
            CallState::Connecting
        ))));
        assert!(should_ringback(Some(&outgoing(
            Some(Progress::Ringing),
            CallState::Connecting
        ))));
        assert!(!should_ringback(Some(&outgoing(
            Some(Progress::Ringing),
            CallState::Connected { since }
        ))));
        let ended = CallState::Ended {
            reason: EndReason::LocalHangup,
        };
        assert!(!should_ringback(Some(&outgoing(
            Some(Progress::Ringing),
            ended
        ))));
        let mut meeting = CallModel::meeting("Standup", false);
        meeting.progress = Some(Progress::Calling);
        assert!(!should_ringback(Some(&meeting)));
        let mut incoming = CallModel::incoming("Bea", "8:orgid:b", "Bea");
        incoming.progress = Some(Progress::Ringing);
        assert!(!should_ringback(Some(&incoming)));
        let mut echo = CallModel::test();
        echo.state = CallState::Connecting;
        echo.progress = Some(Progress::Calling);
        assert!(should_ringback(Some(&echo)));
    }

    #[test]
    fn calls_and_busy_keep_the_sound_unless_the_busy_setting_is_off() {
        let busy_environments = [
            Environment {
                in_call: true,
                ..Default::default()
            },
            Environment {
                own_busy: true,
                ..Default::default()
            },
        ];
        let quiet_when_busy = Settings {
            sounds: SoundSettings {
                sound_when_busy: false,
                ..Default::default()
            },
            ..Default::default()
        };
        for environment in busy_environments {
            assert!(decide(&Settings::default(), &group(), environment).sound);
            assert_eq!(
                decide(&quiet_when_busy, &group(), environment),
                Decision {
                    toast: true,
                    sound: false,
                    urgent_sound: false,
                }
            );
        }
        assert!(decide(&quiet_when_busy, &group(), Environment::default()).sound);
    }

    #[test]
    fn incoming_calls_ring_the_chosen_tone_and_beep_during_a_call() {
        let mut settings = Settings::default();
        settings.sounds.ringtones.regular = Ringtone::Bop;
        assert_eq!(
            ringtone_for(&settings, RingtoneCallType::Regular, false, false),
            Some(Ringtone::Bop)
        );
        assert_eq!(
            ringtone_for(&settings, RingtoneCallType::Regular, true, true),
            Some(Ringtone::Beep)
        );
        settings.sounds.ringtones.delegate = Ringtone::Ring;
        assert_eq!(
            ringtone_for(&settings, RingtoneCallType::Delegate, false, false),
            Some(Ringtone::Ring)
        );
        settings.sounds.sound_when_busy = false;
        assert_eq!(
            ringtone_for(&settings, RingtoneCallType::Regular, false, true),
            None
        );
        assert_eq!(
            ringtone_for(&settings, RingtoneCallType::Regular, false, false),
            Some(Ringtone::Bop)
        );
        settings.sounds.call_and_meeting_sound = false;
        assert_eq!(
            ringtone_for(&settings, RingtoneCallType::Regular, false, false),
            None
        );
        assert!(!meeting_start_sound(&settings, false));
    }

    #[test]
    fn meeting_start_sound_follows_the_call_and_busy_settings() {
        let mut settings = Settings::default();
        assert!(meeting_start_sound(&settings, false));
        assert!(meeting_start_sound(&settings, true));
        settings.sounds.sound_when_busy = false;
        assert!(!meeting_start_sound(&settings, true));
    }

    #[test]
    fn mute_in_calls_drops_the_toast_only_while_in_a_call() {
        let settings = Settings {
            mute_in_calls: true,
            ..Default::default()
        };
        let in_call = Environment {
            in_call: true,
            ..Default::default()
        };
        assert_eq!(decide(&settings, &group(), in_call), SILENT);
        assert!(decide(&settings, &group(), Environment::default()).toast);
    }

    #[test]
    fn the_choice_for_a_meeting_wins_over_the_setting_for_calls() {
        for setting in [false, true] {
            let settings = Settings {
                mute_in_calls: setting,
                ..Default::default()
            };
            for muted in [false, true] {
                let meeting = Environment {
                    in_call: true,
                    muted_for_meeting: Some(muted),
                    ..Default::default()
                };
                assert_eq!(decide(&settings, &group(), meeting).toast, !muted);
                let proposal = decide_proposal(&settings, DesktopNotifications::On, meeting);
                assert_eq!(proposal.toast, !muted);
            }
        }
    }

    #[test]
    fn muted_chat_only_alerts_and_notifies_for_mentions() {
        let mut muted = group();
        muted.muted = true;
        assert!(!alerts(&defaults(), &muted));
        assert_eq!(
            decide(&Settings::default(), &muted, Environment::default()),
            SILENT
        );
        muted.mentions_me = true;
        assert!(alerts(&defaults(), &muted));
        assert!(decide(&Settings::default(), &muted, Environment::default()).toast);
    }

    fn defaults() -> NotificationAccountSettings {
        NotificationAccountSettings::default()
    }

    #[test]
    fn team_and_channel_mentions_follow_the_account_settings() {
        let triggers: [fn(&mut Incoming); 2] = [
            |incoming| incoming.signals.mentions_channel = true,
            |incoming| incoming.signals.mentions_team = true,
        ];
        for trigger in triggers {
            let mut mention = channel_with(ChannelNotificationLevel::Off, false);
            mention.signals.is_reply = true;
            trigger(&mut mention);
            let off = with_account(|account| {
                account.channel_mentions = ActivityAlert::Off;
                account.team_mentions = ActivityAlert::Off;
            });
            assert!(!channel_alerts(&off.account, &mention));
            assert_eq!(decide(&off, &mention, Environment::default()), SILENT);
            let feed = with_account(|account| {
                account.channel_mentions = ActivityAlert::OnlyFeed;
                account.team_mentions = ActivityAlert::OnlyFeed;
            });
            assert!(channel_alerts(&feed.account, &mention));
            assert!(!decide(&feed, &mention, Environment::default()).toast);
            let mentions_only = with_account(|account| {
                account.preset = NotificationPreset::MentionsAndReplies;
            });
            assert!(decide(&mentions_only, &mention, Environment::default()).toast);
        }
        let mut feed_mention_reply = channel_with(ChannelNotificationLevel::BannerAndFeed, false);
        feed_mention_reply.signals.is_reply = true;
        feed_mention_reply.signals.mentions_team = true;
        let team_feed = with_account(|account| account.team_mentions = ActivityAlert::OnlyFeed);
        assert!(channel_alerts(&team_feed.account, &feed_mention_reply));
        assert!(!decide(&team_feed, &feed_mention_reply, Environment::default()).toast);
        let mut me_and_team = channel_with(ChannelNotificationLevel::Off, false);
        me_and_team.mentions_me = true;
        me_and_team.signals.mentions_team = true;
        let personal_feed =
            with_account(|account| account.personal_mentions = ActivityAlert::OnlyFeed);
        assert!(decide(&personal_feed, &me_and_team, Environment::default()).toast);
        let mut team_only = channel_with(ChannelNotificationLevel::Off, false);
        team_only.signals.mentions_team = true;
        let channel_off = with_account(|account| account.channel_mentions = ActivityAlert::Off);
        assert!(decide(&channel_off, &team_only, Environment::default()).toast);
    }

    fn with_account(change: impl FnOnce(&mut NotificationAccountSettings)) -> Settings {
        let mut settings = Settings::default();
        change(&mut settings.account);
        settings
    }

    fn toasts(settings: &Settings, incoming: &Incoming) -> bool {
        decide(settings, incoming, Environment::default()).toast
    }

    fn mention(mut incoming: Incoming) -> Incoming {
        incoming.mentions_me = true;
        incoming
    }

    #[test]
    fn chat_message_notifications_off_keeps_personal_mentions() {
        let settings = with_account(|account| account.chat_messages = ActivityAlert::Off);
        assert!(!toasts(&settings, &group()));
        assert!(!toasts(&settings, &incoming(ChatKind::Direct)));
        assert!(toasts(&settings, &mention(group())));
    }

    #[test]
    fn personal_mentions_only_in_activity_give_no_banner() {
        let settings = with_account(|account| account.personal_mentions = ActivityAlert::OnlyFeed);
        assert!(!toasts(&settings, &mention(group())));
        assert!(!toasts(&settings, &mention(channel())));
        assert!(toasts(&settings, &group()));
    }

    #[test]
    fn everyone_in_a_chat_follows_its_own_setting() {
        let everyone = |mut incoming: Incoming| {
            incoming.mentions_me = true;
            incoming.everyone_only = true;
            incoming.mentions_everyone = true;
            incoming
        };
        let only_everyone = with_account(|account| {
            account.personal_mentions = ActivityAlert::Off;
            account.everyone_mentions = ActivityAlert::BannerAndFeed;
        });
        assert!(toasts(&only_everyone, &everyone(group())));
        assert!(!toasts(&only_everyone, &mention(group())));
        // A personal mention beside @everyone: either setting asks for the banner.
        let mut both = everyone(group());
        both.everyone_only = false;
        assert!(toasts(&only_everyone, &both));
        let only_personal = with_account(|account| {
            account.personal_mentions = ActivityAlert::BannerAndFeed;
            account.everyone_mentions = ActivityAlert::OnlyFeed;
            account.chat_messages = ActivityAlert::Off;
        });
        assert!(!toasts(&only_personal, &everyone(group())));
        assert!(toasts(&only_personal, &mention(group())));
        assert!(toasts(&only_personal, &both));
    }

    #[test]
    fn mentions_and_replies_preset_drops_plain_channel_posts() {
        let settings =
            with_account(|account| account.preset = NotificationPreset::MentionsAndReplies);
        let mut post = channel_with(ChannelNotificationLevel::BannerAndFeed, true);
        assert!(!toasts(&settings, &post));
        post.signals.in_my_thread = true;
        assert!(toasts(&settings, &post));
        assert!(toasts(&settings, &mention(channel())));
        assert!(toasts(&settings, &group()));
    }

    fn meeting_chat(participated: bool) -> Incoming {
        let mut message = group();
        message.chat.meeting = true;
        message.chat.participated = participated;
        message
    }

    #[test]
    fn meeting_chats_stay_quiet_until_i_take_part() {
        let settings = Settings::default();
        assert!(!toasts(&settings, &meeting_chat(false)));
        assert!(toasts(&settings, &meeting_chat(true)));
        assert!(toasts(&settings, &mention(meeting_chat(false))));
    }

    #[test]
    fn meeting_chat_mute_and_unmute() {
        let muted = with_account(|account| account.open_meetings = MeetingChatNotifications::Mute);
        assert!(!toasts(&muted, &meeting_chat(true)));
        assert!(toasts(&muted, &mention(meeting_chat(true))));
        let unmuted =
            with_account(|account| account.open_meetings = MeetingChatNotifications::Unmute);
        assert!(toasts(&unmuted, &meeting_chat(false)));
    }

    #[test]
    fn a_meeting_chat_follows_my_answer_to_the_invitation() {
        let answered = |answer: MeetingAnswer| {
            let mut message = meeting_chat(false);
            message.chat.meeting_answer = Some(answer);
            message
        };
        let standard = Settings::default();
        assert!(toasts(&standard, &answered(MeetingAnswer::Accepted)));
        assert!(!toasts(&standard, &answered(MeetingAnswer::Open)));
        assert!(!toasts(&standard, &answered(MeetingAnswer::NotComing)));
        assert!(toasts(&standard, &answered(MeetingAnswer::Unmuted)));
        let muted = with_account(|account| {
            account.accepted_meetings = MeetingChatNotifications::Mute;
            account.open_meetings = MeetingChatNotifications::Unmute;
        });
        assert!(!toasts(&muted, &answered(MeetingAnswer::Accepted)));
        assert!(toasts(&muted, &answered(MeetingAnswer::Open)));
        assert!(!toasts(&muted, &answered(MeetingAnswer::NotComing)));
        assert!(toasts(&muted, &answered(MeetingAnswer::Unmuted)));
    }

    #[test]
    fn per_chat_desktop_preference_overrides_the_account() {
        let mut silenced = group();
        silenced.chat.desktop = DesktopNotifications::Off;
        assert!(!toasts(&Settings::default(), &silenced));
        assert!(!toasts(&Settings::default(), &mention(silenced)));
        let settings = with_account(|account| account.chat_messages = ActivityAlert::Off);
        let mut selected = group();
        selected.chat.desktop = DesktopNotifications::On;
        assert!(toasts(&settings, &selected));
    }

    fn channel_with(level: ChannelNotificationLevel, include_replies: bool) -> Incoming {
        let mut message = channel();
        message.signals.notifications = ChannelNotifications {
            level,
            include_replies,
        };
        message
    }

    fn toast_of(incoming: &Incoming) -> bool {
        decide(&Settings::default(), incoming, Environment::default()).toast
    }

    #[test]
    fn banner_and_activity_posts_toast_and_feed() {
        let post = channel_with(ChannelNotificationLevel::BannerAndFeed, false);
        assert!(channel_alerts(&defaults(), &post));
        assert!(toast_of(&post));
    }

    #[test]
    fn activity_only_posts_feed_without_a_toast() {
        let post = channel_with(ChannelNotificationLevel::Feed, false);
        assert!(channel_alerts(&defaults(), &post));
        assert_eq!(
            decide(&Settings::default(), &post, Environment::default()),
            SILENT
        );
        assert!(channel_alerts(&defaults(), &channel()));
    }

    #[test]
    fn off_channel_stays_silent_except_for_mentions_and_my_threads() {
        let mut post = channel_with(ChannelNotificationLevel::Off, true);
        assert!(!channel_alerts(&defaults(), &post));
        assert_eq!(
            decide(&Settings::default(), &post, Environment::default()),
            SILENT
        );
        post.signals.is_reply = true;
        assert!(!channel_alerts(&defaults(), &post));
        let triggers: [fn(&mut Incoming); 5] = [
            |incoming| incoming.mentions_me = true,
            |incoming| incoming.signals.mentions_channel = true,
            |incoming| incoming.signals.mentions_team = true,
            |incoming| incoming.signals.mentions_other_group = true,
            |incoming| incoming.signals.in_my_thread = true,
        ];
        for trigger in triggers {
            let mut mention = channel_with(ChannelNotificationLevel::Off, false);
            trigger(&mut mention);
            assert!(channel_alerts(&defaults(), &mention));
            assert!(toast_of(&mention));
        }
    }

    #[test]
    fn a_tag_mention_toasts_only_once_i_am_known_to_be_in_the_tag() {
        let waits = |incoming: &Incoming| {
            waits_for_tag(&Settings::default(), incoming, Environment::default())
        };
        for level in [
            ChannelNotificationLevel::Off,
            ChannelNotificationLevel::Feed,
        ] {
            let mut post = channel_with(level, false);
            assert!(!waits(&post));
            post.signals.mentions_tag = true;
            assert!(!toast_of(&post));
            assert!(waits(&post));
            assert!(toast_of(&with_my_tag(post)));
        }
        let mut shown_anyway = channel_with(ChannelNotificationLevel::BannerAndFeed, false);
        shown_anyway.signals.mentions_tag = true;
        assert!(toast_of(&shown_anyway) && !waits(&shown_anyway));
        let mut hidden = channel();
        hidden.signals.mentions_tag = true;
        hidden.signals.hidden = true;
        assert!(!waits(&hidden));
    }

    #[test]
    fn replies_need_include_replies_or_my_thread() {
        for level in [
            ChannelNotificationLevel::Feed,
            ChannelNotificationLevel::BannerAndFeed,
        ] {
            let mut reply = channel_with(level, false);
            reply.signals.is_reply = true;
            assert!(!channel_alerts(&defaults(), &reply));
            reply.signals.in_my_thread = true;
            assert!(channel_alerts(&defaults(), &reply));
            let mut included = channel_with(level, true);
            included.signals.is_reply = true;
            assert!(channel_alerts(&defaults(), &included));
        }
        let mut banner_reply = channel_with(ChannelNotificationLevel::BannerAndFeed, true);
        banner_reply.signals.is_reply = true;
        assert!(toast_of(&banner_reply));
        let mut feed_reply = channel_with(ChannelNotificationLevel::Feed, true);
        feed_reply.signals.is_reply = true;
        assert!(!toast_of(&feed_reply));
    }

    #[test]
    fn hidden_channel_only_alerts_for_mentions_of_me() {
        let triggers: [fn(&mut Incoming); 3] = [
            |incoming| incoming.signals.mentions_channel = true,
            |incoming| incoming.signals.in_my_thread = true,
            |incoming| {
                incoming.signals.notifications.level = ChannelNotificationLevel::BannerAndFeed
            },
        ];
        for trigger in triggers {
            let mut message = channel();
            trigger(&mut message);
            message.signals.hidden = true;
            assert!(!channel_alerts(&defaults(), &message));
        }
        let mut mention = channel();
        mention.signals.hidden = true;
        mention.mentions_me = true;
        assert!(channel_alerts(&defaults(), &mention));
    }

    #[test]
    fn chats_ignore_channel_signals() {
        assert!(channel_alerts(&defaults(), &group()));
        assert!(channel_alerts(&defaults(), &incoming(ChatKind::Direct)));
    }

    #[test]
    fn sound_setting_off_keeps_toast() {
        let settings = Settings {
            sounds: SoundSettings {
                notification_sound: false,
                ..Default::default()
            },
            ..Default::default()
        };
        let decision = decide(&settings, &group(), Environment::default());
        assert_eq!(
            decision,
            Decision {
                toast: true,
                sound: false,
                urgent_sound: false,
            }
        );
    }

    #[test]
    fn throttle_allows_once_per_window_per_chat() {
        let mut throttle = SoundThrottle::default();
        let start = Instant::now();
        assert!(throttle.allow("a", start));
        assert!(!throttle.allow("a", start + Duration::from_secs(9)));
        assert!(throttle.allow("b", start + Duration::from_secs(9)));
        assert!(throttle.allow("a", start + Duration::from_secs(10)));
    }

    #[test]
    fn flash_needs_toast_inactive_window_and_setting() {
        let settings = Settings::default();
        assert!(should_flash(&settings, true, false));
        assert!(!should_flash(&settings, true, true));
        assert!(!should_flash(&settings, false, false));
        let off = Settings {
            flash: false,
            ..Default::default()
        };
        assert!(!should_flash(&off, true, false));
    }

    #[test]
    fn corner_keys_round_trip() {
        for corner in Corner::ALL {
            assert_eq!(Corner::from_key(corner.key()), Some(corner));
        }
        assert_eq!(Corner::BottomRight.next(), Corner::TopLeft);
    }
}
