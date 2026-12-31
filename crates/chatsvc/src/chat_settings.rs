use serde_json::{Map, Value, json};
use session::Session;

use crate::app_bar::CALENDAR_APP_ID;
use crate::error::Result;
use crate::messages::{MessageTransport, SessionMessageTransport};
use crate::settings::UserSettings;

const READ_RECEIPTS_KEY: &str = "readReceiptsEnabled";
const MEETING_REPORT_KEY: &str = "showInMeetingReport";
const CALL_ACCESSIBILITY_KEY: &str = "callAccessibilitySettings";
const PLACES_KEY: &str = "placesSettings";
const UPDATE_LOCATION_FIELD: &str = "autoUpdateLocationPreference";
const SIGN_LANGUAGE_FIELD: &str = "accessibilityModeEnabledV2";
const SIGN_INTERPRETERS_FIELD: &str = "selectedDHHInterpreters";
const PROFANITY_FILTER_FIELD: &str = "profanityFilterEnabled";
const MESSAGE_DENSITY_KEY: &str = "messageDensity";
const COMPOSE_SETTINGS_KEY: &str = "composeUserSettings";
const SEND_SUGGESTIONS_KEY: &str = "suggestedScheduleMessageDeliverySettings";
const SUGGESTED_REPLIES_KEY: &str = "suggestedRepliesSettings";
const SUGGESTIONS_FIELD: &str = "suggestionsEnabled";
const PERSONAL_SETTINGS_KEY: &str = "userPersonalSettings";
const ENTER_KEY_FIELD: &str = "enterKeyBehavior";
const MESSAGING_SETTINGS: &str = "messagingSettings";
const UP_ARROW_FIELD: &str = "upArrowKeyBehavior";
const TOAST_SETTINGS: &str = "toastSettings";
const ACTIVITY_SETTINGS: &str = "activityGenerationSettings";
const EMAIL_SETTINGS: &str = "emailSettings";
const EMAIL_DELAY_FIELD: &str = "EmailNotificationDelay";
const CHAT_SETTINGS: &str = "chatSettings";
const SELECTED_PRESET_FIELD: &str = "selectedPreset";
/// The last choice in the menu of a 1:1 chat's call button.
const HEADER_CALL_FIELD: &str = "mruChatHeaderCallOption";
const VIDEO_CALL: &str = "VIDEO_CALL";
const VOICE_CALL: &str = "VOICE_CALL";
const ACCEPTED_MEETINGS_FIELD: &str = "meetingChatNotificationForAcceptedMeetings";
const OPEN_MEETINGS_FIELD: &str = "meetingChatNotificationForTentativeMeetings";
const SHOW_PREVIEW_FIELD: &str = "ShowPreviewInToasts";
const CHAT_MESSAGES_FIELD: &str = "Chat";
const PERSONAL_MENTIONS_FIELD: &str = "MentionInChat_Person_v2";
const EVERYONE_MENTIONS_FIELD: &str = "MentionInChat_Everyone";
const LIKES_FIELD: &str = "LikeInChat_v2";
const CHANNEL_MENTIONS_FIELD: &str = "Mention_Channel";
const TEAM_MENTIONS_FIELD: &str = "Mention_Team";
const CHANNEL_LIKES_FIELD: &str = "Like";
const SHOWN_CHANNEL_MENTIONS_FIELD: &str = "Visible_ChannelMention_v2";
/// Alerts of apps, by app id. The Calendar app holds the ones for meetings.
const APP_ALERTS_KEY: &str = "userGraphSettings";
/// "New invites, updates and cancellations sent to me": the first one stands for all in Teams.
const EVENT_INVITE_FIELDS: [&str; 12] = [
    "privateMeetingCreated",
    "privateMeetingUpdated",
    "privateMeetingCanceled",
    "channelMeetingCreated",
    "channelMeetingUpdated",
    "channelMeetingCanceled",
    "delegateMeetingCreated",
    "delegateMeetingUpdated",
    "delegateMeetingCanceled",
    "privateMeetingForwarded",
    "channelMeetingForwarded",
    "channelMeetingForwardedWithoutOrganizer",
];
/// "When people forward meetings I've organized".
const EVENT_FORWARD_FIELDS: [&str; 4] = [
    "privateMeetingForwardedNotification",
    "privateMeetingForwardedNotificationWithAttendee",
    "privateMeetingForwardedNotificationWithTwoAttendee",
    "privateMeetingForwardedNotificationWithAttendeeAndTotal",
];
const ACCOUNT_KEYS: [&str; 10] = [
    SUGGESTED_REPLIES_KEY,
    SEND_SUGGESTIONS_KEY,
    PLACES_KEY,
    CALL_ACCESSIBILITY_KEY,
    READ_RECEIPTS_KEY,
    MEETING_REPORT_KEY,
    MESSAGE_DENSITY_KEY,
    COMPOSE_SETTINGS_KEY,
    PERSONAL_SETTINGS_KEY,
    APP_ALERTS_KEY,
];

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum MessageDensity {
    #[default]
    Comfy,
    Compact,
}

impl MessageDensity {
    pub const ALL: [MessageDensity; 2] = [MessageDensity::Comfy, MessageDensity::Compact];

    pub fn property_value(self) -> &'static str {
        match self {
            MessageDensity::Comfy => "COMFY",
            MessageDensity::Compact => "COMPACT",
        }
    }

    fn from_property(value: &str) -> Option<Self> {
        MessageDensity::ALL
            .into_iter()
            .find(|density| density.property_value() == value)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum EnterKeyBehavior {
    #[default]
    Send,
    NewLine,
}

impl EnterKeyBehavior {
    pub const ALL: [EnterKeyBehavior; 2] = [EnterKeyBehavior::Send, EnterKeyBehavior::NewLine];

    pub fn property_value(self) -> &'static str {
        match self {
            EnterKeyBehavior::Send => "Default",
            EnterKeyBehavior::NewLine => "CreateNewLine",
        }
    }

    fn from_property(value: &str) -> Option<Self> {
        EnterKeyBehavior::ALL
            .into_iter()
            .find(|behavior| behavior.property_value() == value)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum UpArrowBehavior {
    NavigateToMessages,
    #[default]
    EditLastMessage,
    StayInCompose,
}

impl UpArrowBehavior {
    pub const ALL: [UpArrowBehavior; 3] = [
        UpArrowBehavior::NavigateToMessages,
        UpArrowBehavior::EditLastMessage,
        UpArrowBehavior::StayInCompose,
    ];

    pub fn property_value(self) -> &'static str {
        match self {
            UpArrowBehavior::NavigateToMessages => "NAVIGATE_TO_MESSAGES",
            UpArrowBehavior::EditLastMessage => "EDIT_LAST_MESSAGE",
            UpArrowBehavior::StayInCompose => "STAY_IN_COMPOSE",
        }
    }

    fn from_property(value: &str) -> Option<Self> {
        UpArrowBehavior::ALL
            .into_iter()
            .find(|behavior| behavior.property_value() == value)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum NotificationPreset {
    AllActivity,
    MentionsAndReplies,
    #[default]
    Customised,
}

impl NotificationPreset {
    pub const ALL: [NotificationPreset; 3] = [
        NotificationPreset::AllActivity,
        NotificationPreset::MentionsAndReplies,
        NotificationPreset::Customised,
    ];

    pub fn property_value(self) -> i64 {
        match self {
            NotificationPreset::AllActivity => 1,
            NotificationPreset::MentionsAndReplies => 2,
            NotificationPreset::Customised => 3,
        }
    }

    fn from_property(value: &Value) -> Option<Self> {
        let number = value
            .as_i64()
            .or_else(|| value.as_str().and_then(|text| text.parse().ok()))?;
        NotificationPreset::ALL
            .into_iter()
            .find(|preset| preset.property_value() == number)
    }
}

/// Teams' "Show in Activity and banner" / "Show in Activity" / "Off" choice, stored as toast, email and activity flags.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ActivityAlert {
    #[default]
    BannerAndFeed,
    OnlyFeed,
    OnlyBanner,
    Off,
}

impl ActivityAlert {
    fn flags(self) -> (bool, bool, bool) {
        match self {
            ActivityAlert::Off => (false, false, false),
            ActivityAlert::OnlyFeed => (false, false, true),
            ActivityAlert::OnlyBanner => (true, false, true),
            ActivityAlert::BannerAndFeed => (true, true, true),
        }
    }

    pub fn shows_banner(self) -> bool {
        matches!(
            self,
            ActivityAlert::BannerAndFeed | ActivityAlert::OnlyBanner
        )
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MeetingChatNotifications {
    Mute,
    Unmute,
    MuteUntilJoin,
}

impl MeetingChatNotifications {
    pub const ALL: [MeetingChatNotifications; 3] = [
        MeetingChatNotifications::Mute,
        MeetingChatNotifications::Unmute,
        MeetingChatNotifications::MuteUntilJoin,
    ];

    pub fn property_value(self) -> &'static str {
        match self {
            MeetingChatNotifications::Mute => "MeetingsManuallyUnmuted",
            MeetingChatNotifications::Unmute => "MeetingsUserIsInvitedTo",
            MeetingChatNotifications::MuteUntilJoin => "MeetingsUserParticipatesIn",
        }
    }

    fn from_property(value: &str) -> Option<Self> {
        MeetingChatNotifications::ALL
            .into_iter()
            .find(|choice| choice.property_value() == value)
    }
}

/// How often Teams mails the user about activity they have not seen.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MissedActivityEmails {
    Immediately,
    Every10Minutes,
    Hourly,
    Every8Hours,
    Daily,
    Never,
}

impl MissedActivityEmails {
    pub const ALL: [MissedActivityEmails; 6] = [
        MissedActivityEmails::Immediately,
        MissedActivityEmails::Every10Minutes,
        MissedActivityEmails::Hourly,
        MissedActivityEmails::Every8Hours,
        MissedActivityEmails::Daily,
        MissedActivityEmails::Never,
    ];

    /// What Teams does until the user chooses.
    pub fn default_for(personal_account: bool) -> Self {
        if personal_account {
            MissedActivityEmails::Daily
        } else {
            MissedActivityEmails::Hourly
        }
    }

    pub fn property_value(self) -> &'static str {
        match self {
            MissedActivityEmails::Immediately => "Immediately",
            MissedActivityEmails::Every10Minutes => "Every10Mins",
            MissedActivityEmails::Hourly => "Hourly",
            MissedActivityEmails::Every8Hours => "EveryEightHours",
            MissedActivityEmails::Daily => "Daily",
            MissedActivityEmails::Never => "Never",
        }
    }

    fn from_property(value: &str) -> Option<Self> {
        MissedActivityEmails::ALL
            .into_iter()
            .find(|choice| choice.property_value() == value)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct NotificationAccountSettings {
    pub preset: NotificationPreset,
    pub chat_messages: ActivityAlert,
    pub personal_mentions: ActivityAlert,
    pub everyone_mentions: ActivityAlert,
    pub channel_mentions: ActivityAlert,
    pub team_mentions: ActivityAlert,
    pub likes: ActivityAlert,
    pub event_invites: ActivityAlert,
    pub event_forwards: ActivityAlert,
    pub show_preview: bool,
    pub accepted_meetings: MeetingChatNotifications,
    /// Meetings answered with "tentative" or not at all.
    pub open_meetings: MeetingChatNotifications,
    /// `None` until the user chooses, then the default depends on the kind of account.
    pub missed_activity_emails: Option<MissedActivityEmails>,
}

impl Default for NotificationAccountSettings {
    fn default() -> Self {
        NotificationAccountSettings {
            preset: NotificationPreset::default(),
            chat_messages: ActivityAlert::OnlyBanner,
            personal_mentions: ActivityAlert::BannerAndFeed,
            everyone_mentions: ActivityAlert::BannerAndFeed,
            channel_mentions: ActivityAlert::BannerAndFeed,
            team_mentions: ActivityAlert::BannerAndFeed,
            likes: ActivityAlert::BannerAndFeed,
            event_invites: ActivityAlert::BannerAndFeed,
            event_forwards: ActivityAlert::BannerAndFeed,
            show_preview: true,
            accepted_meetings: MeetingChatNotifications::Unmute,
            open_meetings: MeetingChatNotifications::MuteUntilJoin,
            missed_activity_emails: None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ChatAccountSettings {
    pub read_receipts: bool,
    /// "Identify me in attendance reports"; `None` until the user chooses, then the policy decides.
    pub in_attendance_reports: Option<bool>,
    /// Set the work location from the organization's networks; `None` until the user chooses.
    pub update_location: Option<bool>,
    pub message_density: MessageDensity,
    pub enter_key: EnterKeyBehavior,
    pub up_arrow: UpArrowBehavior,
    pub calls_with_video: bool,
    /// Offers to send a message when the working hours of the other person start.
    pub send_suggestions: bool,
    /// Answers above the box for the latest message.
    pub suggested_replies: bool,
    pub notifications: NotificationAccountSettings,
}

impl Default for ChatAccountSettings {
    fn default() -> Self {
        ChatAccountSettings {
            read_receipts: true,
            in_attendance_reports: None,
            update_location: None,
            message_density: MessageDensity::default(),
            enter_key: EnterKeyBehavior::default(),
            up_arrow: UpArrowBehavior::default(),
            calls_with_video: false,
            send_suggestions: true,
            suggested_replies: true,
            notifications: NotificationAccountSettings::default(),
        }
    }
}

/// Teams' "Sign language mode": in meetings the chosen interpreters stay large.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct SignLanguageSettings {
    pub enabled: bool,
    /// The MRIs of the interpreters.
    pub interpreters: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ChatSettingChange {
    ProfanityFilter(bool),
    SignLanguageMode(bool),
    SignInterpreter {
        mri: String,
        chosen: bool,
    },
    ReadReceipts(bool),
    SuggestedReplies(bool),
    InAttendanceReports(bool),
    UpdateLocation(bool),
    MessageDensity(MessageDensity),
    EnterKey(EnterKeyBehavior),
    UpArrow(UpArrowBehavior),
    CallsWithVideo(bool),
    Preset(NotificationPreset),
    ChatMessages(ActivityAlert),
    PersonalMentions(ActivityAlert),
    EveryoneMentions(ActivityAlert),
    ChannelMentions(ActivityAlert),
    TeamMentions(ActivityAlert),
    Likes(ActivityAlert),
    EventInvites(ActivityAlert),
    EventForwards(ActivityAlert),
    /// "Turn off all likes and reactions" of an Activity entry: chats and channels.
    NoLikes,
    /// "Turn off all channel and team mentions" of an Activity entry.
    NoTeamAndChannelMentions,
    ShowPreview(bool),
    AcceptedMeetings(MeetingChatNotifications),
    OpenMeetings(MeetingChatNotifications),
    MissedActivityEmails(MissedActivityEmails),
}

/// The account properties Teams keeps these settings in, as last read from `users/ME/properties`.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct ChatSettingsDocument {
    properties: Map<String, Value>,
}

impl ChatSettingsDocument {
    pub fn from_properties(properties: &Value) -> Self {
        let properties = ACCOUNT_KEYS
            .iter()
            .filter_map(|key| Some(((*key).to_owned(), properties.get(*key)?.clone())))
            .collect();
        ChatSettingsDocument { properties }
    }

    pub fn from_text(text: &str) -> Self {
        serde_json::from_str::<Value>(text)
            .map(|value| ChatSettingsDocument::from_properties(&value))
            .unwrap_or_default()
    }

    pub fn to_text(&self) -> String {
        Value::Object(self.properties.clone()).to_string()
    }

    /// Keeps a locally stored `messageDensity` when a server refresh omits it (e.g. personal Teams Free).
    pub fn keep_message_density_from(&mut self, existing: &ChatSettingsDocument) {
        if !self.properties.contains_key(MESSAGE_DENSITY_KEY)
            && let Some(value) = existing.properties.get(MESSAGE_DENSITY_KEY)
        {
            self.properties
                .insert(MESSAGE_DENSITY_KEY.to_owned(), value.clone());
        }
    }

    pub fn property_value(&self, key: &str) -> Option<&Value> {
        self.properties.get(key)
    }

    pub fn restore_property(&mut self, key: &str, value: Option<Value>) {
        match value {
            Some(value) => {
                self.properties.insert(key.to_owned(), value);
            }
            None => {
                self.properties.remove(key);
            }
        }
    }

    pub fn settings(&self) -> ChatAccountSettings {
        let defaults = ChatAccountSettings::default();
        let personal = self.json_property(PERSONAL_SETTINGS_KEY);
        let compose = self.json_property(COMPOSE_SETTINGS_KEY);
        ChatAccountSettings {
            read_receipts: self
                .properties
                .get(READ_RECEIPTS_KEY)
                .and_then(flag)
                .unwrap_or(defaults.read_receipts),
            in_attendance_reports: self.properties.get(MEETING_REPORT_KEY).and_then(flag),
            update_location: match text_at(
                &self.json_property(PLACES_KEY),
                &[UPDATE_LOCATION_FIELD],
            ) {
                Some("Enabled") => Some(true),
                Some("Disabled") => Some(false),
                _ => None,
            },
            message_density: self
                .properties
                .get(MESSAGE_DENSITY_KEY)
                .and_then(Value::as_str)
                .and_then(MessageDensity::from_property)
                .unwrap_or(defaults.message_density),
            enter_key: text_at(&compose, &[ENTER_KEY_FIELD])
                .and_then(EnterKeyBehavior::from_property)
                .unwrap_or(defaults.enter_key),
            up_arrow: text_at(&personal, &[MESSAGING_SETTINGS, UP_ARROW_FIELD])
                .and_then(UpArrowBehavior::from_property)
                .unwrap_or(defaults.up_arrow),
            calls_with_video: text_at(&personal, &[CHAT_SETTINGS, HEADER_CALL_FIELD])
                == Some(VIDEO_CALL),
            send_suggestions: self
                .json_property(SEND_SUGGESTIONS_KEY)
                .get(SUGGESTIONS_FIELD)
                .and_then(flag)
                .unwrap_or(defaults.send_suggestions),
            suggested_replies: self
                .json_property(SUGGESTED_REPLIES_KEY)
                .get(SUGGESTIONS_FIELD)
                .and_then(flag)
                .unwrap_or(defaults.suggested_replies),
            notifications: NotificationAccountSettings {
                event_invites: self
                    .event_alert(EVENT_INVITE_FIELDS[0], defaults.notifications.event_invites),
                event_forwards: self.event_alert(
                    EVENT_FORWARD_FIELDS[0],
                    defaults.notifications.event_forwards,
                ),
                ..notification_settings(&personal)
            },
        }
    }

    pub fn sign_language(&self) -> SignLanguageSettings {
        let accessibility = self.json_property(CALL_ACCESSIBILITY_KEY);
        SignLanguageSettings {
            enabled: accessibility
                .get(SIGN_LANGUAGE_FIELD)
                .and_then(flag)
                .unwrap_or_default(),
            interpreters: accessibility
                .get(SIGN_INTERPRETERS_FIELD)
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .filter_map(|mri| Some(mri.as_str()?.to_owned()))
                .collect(),
        }
    }

    /// Whether live captions hide profane words. Teams reads the default from its configuration,
    /// so without a choice the words stay hidden.
    pub fn filters_profanity(&self) -> bool {
        self.json_property(CALL_ACCESSIBILITY_KEY)
            .get(PROFANITY_FILTER_FIELD)
            .and_then(flag)
            .unwrap_or(true)
    }

    fn with_accessibility(&self, field: &str, value: Value) -> (&'static str, Value) {
        let mut accessibility = self.json_property(CALL_ACCESSIBILITY_KEY);
        accessibility.insert(field.to_owned(), value);
        (
            CALL_ACCESSIBILITY_KEY,
            Value::String(Value::Object(accessibility).to_string()),
        )
    }

    /// Applies the change and returns the property write Teams makes for it: name and value.
    pub fn apply(&mut self, change: ChatSettingChange) -> (&'static str, Value) {
        let (name, value) = match change {
            ChatSettingChange::ProfanityFilter(enabled) => {
                self.with_accessibility(PROFANITY_FILTER_FIELD, json!(enabled))
            }
            ChatSettingChange::SignLanguageMode(enabled) => {
                self.with_accessibility(SIGN_LANGUAGE_FIELD, json!(enabled))
            }
            ChatSettingChange::SignInterpreter { mri, chosen } => {
                let mut interpreters = self.sign_language().interpreters;
                interpreters.retain(|other| *other != mri);
                if chosen {
                    interpreters.push(mri);
                }
                self.with_accessibility(SIGN_INTERPRETERS_FIELD, json!(interpreters))
            }
            ChatSettingChange::ReadReceipts(enabled) => {
                (READ_RECEIPTS_KEY, Value::String(enabled.to_string()))
            }
            ChatSettingChange::SuggestedReplies(shown) => (
                SUGGESTED_REPLIES_KEY,
                Value::String(json!({ SUGGESTIONS_FIELD: shown }).to_string()),
            ),
            ChatSettingChange::InAttendanceReports(identified) => {
                (MEETING_REPORT_KEY, Value::String(identified.to_string()))
            }
            ChatSettingChange::UpdateLocation(enabled) => {
                let mut places = self.json_property(PLACES_KEY);
                let choice = if enabled { "Enabled" } else { "Disabled" };
                places.insert(UPDATE_LOCATION_FIELD.to_owned(), json!(choice));
                (PLACES_KEY, Value::String(Value::Object(places).to_string()))
            }
            ChatSettingChange::MessageDensity(density) => (
                MESSAGE_DENSITY_KEY,
                Value::String(density.property_value().to_owned()),
            ),
            ChatSettingChange::EnterKey(behavior) => {
                let mut compose = self.json_property(COMPOSE_SETTINGS_KEY);
                compose.insert(ENTER_KEY_FIELD.to_owned(), json!(behavior.property_value()));
                (
                    COMPOSE_SETTINGS_KEY,
                    Value::String(Value::Object(compose).to_string()),
                )
            }
            ChatSettingChange::EventInvites(alert) => {
                self.with_event_alerts(&EVENT_INVITE_FIELDS, alert)
            }
            ChatSettingChange::EventForwards(alert) => {
                self.with_event_alerts(&EVENT_FORWARD_FIELDS, alert)
            }
            personal_change => {
                let mut personal = self.json_property(PERSONAL_SETTINGS_KEY);
                apply_personal(&mut personal, personal_change);
                (
                    PERSONAL_SETTINGS_KEY,
                    Value::String(Value::Object(personal).to_string()),
                )
            }
        };
        self.properties.insert(name.to_owned(), value.clone());
        (name, value)
    }

    fn event_alert(&self, field: &str, fallback: ActivityAlert) -> ActivityAlert {
        self.json_property(APP_ALERTS_KEY)
            .get(CALENDAR_APP_ID)
            .and_then(Value::as_object)
            .map_or(fallback, |app| activity_alert(app, field, fallback))
    }

    fn with_event_alerts(&self, fields: &[&str], alert: ActivityAlert) -> (&'static str, Value) {
        let mut apps = self.json_property(APP_ALERTS_KEY);
        let calendar = group_mut(&mut apps, CALENDAR_APP_ID);
        for field in fields {
            set_alert(calendar, field, alert);
        }
        (
            APP_ALERTS_KEY,
            Value::String(Value::Object(apps).to_string()),
        )
    }

    fn json_property(&self, key: &str) -> Map<String, Value> {
        match self.properties.get(key) {
            Some(Value::String(text)) => serde_json::from_str::<Value>(text)
                .ok()
                .and_then(|value| value.as_object().cloned())
                .unwrap_or_default(),
            Some(Value::Object(object)) => object.clone(),
            _ => Map::new(),
        }
    }
}

fn flag(value: &Value) -> Option<bool> {
    match value {
        Value::Bool(flag) => Some(*flag),
        Value::String(text) => Some(!text.trim().eq_ignore_ascii_case("false")),
        _ => None,
    }
}

fn value_at<'a>(object: &'a Map<String, Value>, path: &[&str]) -> Option<&'a Value> {
    let (first, rest) = path.split_first()?;
    rest.iter()
        .try_fold(object.get(*first)?, |value, field| value.get(*field))
}

fn text_at<'a>(object: &'a Map<String, Value>, path: &[&str]) -> Option<&'a str> {
    value_at(object, path)?.as_str()
}

fn flag_at(object: &Map<String, Value>, group: &str, field: &str) -> Option<bool> {
    value_at(object, &[group, field]).and_then(flag)
}

fn activity_alert(
    personal: &Map<String, Value>,
    field: &str,
    fallback: ActivityAlert,
) -> ActivityAlert {
    let (fallback_toast, _, fallback_activity) = fallback.flags();
    let toast = flag_at(personal, TOAST_SETTINGS, field).unwrap_or(fallback_toast);
    let activity = flag_at(personal, ACTIVITY_SETTINGS, field).unwrap_or(fallback_activity);
    match (activity, toast) {
        (true, true) => ActivityAlert::BannerAndFeed,
        (true, false) => ActivityAlert::OnlyFeed,
        (false, true) => ActivityAlert::OnlyBanner,
        (false, false) => ActivityAlert::Off,
    }
}

fn chat_messages_alert(personal: &Map<String, Value>) -> ActivityAlert {
    match flag_at(personal, TOAST_SETTINGS, CHAT_MESSAGES_FIELD) {
        Some(false) => ActivityAlert::Off,
        _ => ActivityAlert::OnlyBanner,
    }
}

fn notification_settings(personal: &Map<String, Value>) -> NotificationAccountSettings {
    let defaults = NotificationAccountSettings::default();
    let meeting_chats = |field: &str, default: MeetingChatNotifications| {
        text_at(personal, &[CHAT_SETTINGS, field])
            .and_then(MeetingChatNotifications::from_property)
            .unwrap_or(default)
    };
    NotificationAccountSettings {
        preset: personal
            .get(SELECTED_PRESET_FIELD)
            .and_then(NotificationPreset::from_property)
            .unwrap_or(defaults.preset),
        chat_messages: chat_messages_alert(personal),
        personal_mentions: activity_alert(
            personal,
            PERSONAL_MENTIONS_FIELD,
            defaults.personal_mentions,
        ),
        everyone_mentions: activity_alert(
            personal,
            EVERYONE_MENTIONS_FIELD,
            defaults.everyone_mentions,
        ),
        channel_mentions: activity_alert(
            personal,
            CHANNEL_MENTIONS_FIELD,
            defaults.channel_mentions,
        ),
        team_mentions: activity_alert(personal, TEAM_MENTIONS_FIELD, defaults.team_mentions),
        likes: activity_alert(personal, LIKES_FIELD, defaults.likes),
        show_preview: text_at(personal, &[TOAST_SETTINGS, SHOW_PREVIEW_FIELD])
            .map_or(defaults.show_preview, |value| value != "Off"),
        accepted_meetings: meeting_chats(ACCEPTED_MEETINGS_FIELD, defaults.accepted_meetings),
        open_meetings: meeting_chats(OPEN_MEETINGS_FIELD, defaults.open_meetings),
        missed_activity_emails: text_at(personal, &[EMAIL_SETTINGS, EMAIL_DELAY_FIELD])
            .and_then(MissedActivityEmails::from_property),
        ..defaults
    }
}

fn group_mut<'a>(personal: &'a mut Map<String, Value>, group: &str) -> &'a mut Map<String, Value> {
    let entry = personal
        .entry(group.to_owned())
        .or_insert_with(|| Value::Object(Map::new()));
    if !entry.is_object() {
        *entry = Value::Object(Map::new());
    }
    entry.as_object_mut().expect("group is an object")
}

fn set_field(personal: &mut Map<String, Value>, group: &str, field: &str, value: Value) {
    group_mut(personal, group).insert(field.to_owned(), value);
}

fn set_alert(personal: &mut Map<String, Value>, field: &str, alert: ActivityAlert) {
    let (toast, email, activity) = alert.flags();
    set_field(personal, TOAST_SETTINGS, field, Value::Bool(toast));
    set_field(personal, EMAIL_SETTINGS, field, Value::Bool(email));
    set_field(personal, ACTIVITY_SETTINGS, field, Value::Bool(activity));
}

fn turn_off(personal: &mut Map<String, Value>, fields: &[&str]) {
    for field in fields {
        set_alert(personal, field, ActivityAlert::Off);
    }
    personal.insert(
        SELECTED_PRESET_FIELD.to_owned(),
        json!(NotificationPreset::Customised.property_value()),
    );
}

fn apply_personal(personal: &mut Map<String, Value>, change: ChatSettingChange) {
    match change {
        ChatSettingChange::UpArrow(behavior) => set_field(
            personal,
            MESSAGING_SETTINGS,
            UP_ARROW_FIELD,
            json!(behavior.property_value()),
        ),
        ChatSettingChange::CallsWithVideo(video) => set_field(
            personal,
            CHAT_SETTINGS,
            HEADER_CALL_FIELD,
            json!(if video { VIDEO_CALL } else { VOICE_CALL }),
        ),
        ChatSettingChange::Preset(preset) => {
            personal.insert(
                SELECTED_PRESET_FIELD.to_owned(),
                json!(preset.property_value()),
            );
        }
        ChatSettingChange::ChatMessages(alert) => set_alert(personal, CHAT_MESSAGES_FIELD, alert),
        ChatSettingChange::PersonalMentions(alert) => {
            set_alert(personal, PERSONAL_MENTIONS_FIELD, alert)
        }
        ChatSettingChange::EveryoneMentions(alert) => {
            set_alert(personal, EVERYONE_MENTIONS_FIELD, alert)
        }
        ChatSettingChange::ChannelMentions(alert) => {
            set_alert(personal, CHANNEL_MENTIONS_FIELD, alert)
        }
        ChatSettingChange::TeamMentions(alert) => set_alert(personal, TEAM_MENTIONS_FIELD, alert),
        ChatSettingChange::Likes(alert) => set_alert(personal, LIKES_FIELD, alert),
        ChatSettingChange::NoLikes => turn_off(personal, &[LIKES_FIELD, CHANNEL_LIKES_FIELD]),
        ChatSettingChange::NoTeamAndChannelMentions => turn_off(
            personal,
            &[
                TEAM_MENTIONS_FIELD,
                SHOWN_CHANNEL_MENTIONS_FIELD,
                CHANNEL_MENTIONS_FIELD,
            ],
        ),
        ChatSettingChange::ShowPreview(shown) => set_field(
            personal,
            TOAST_SETTINGS,
            SHOW_PREVIEW_FIELD,
            json!(if shown { "On" } else { "Off" }),
        ),
        ChatSettingChange::AcceptedMeetings(choice) => set_field(
            personal,
            CHAT_SETTINGS,
            ACCEPTED_MEETINGS_FIELD,
            json!(choice.property_value()),
        ),
        ChatSettingChange::OpenMeetings(choice) => set_field(
            personal,
            CHAT_SETTINGS,
            OPEN_MEETINGS_FIELD,
            json!(choice.property_value()),
        ),
        ChatSettingChange::MissedActivityEmails(choice) => set_field(
            personal,
            EMAIL_SETTINGS,
            EMAIL_DELAY_FIELD,
            json!(choice.property_value()),
        ),
        ChatSettingChange::ProfanityFilter(_)
        | ChatSettingChange::SignLanguageMode(_)
        | ChatSettingChange::SignInterpreter { .. }
        | ChatSettingChange::ReadReceipts(_)
        | ChatSettingChange::SuggestedReplies(_)
        | ChatSettingChange::InAttendanceReports(_)
        | ChatSettingChange::UpdateLocation(_)
        | ChatSettingChange::MessageDensity(_)
        | ChatSettingChange::EnterKey(_)
        | ChatSettingChange::EventInvites(_)
        | ChatSettingChange::EventForwards(_) => {}
    }
}

pub struct ChatSettingsClient<T: MessageTransport = SessionMessageTransport> {
    settings: UserSettings<T>,
}

impl ChatSettingsClient<SessionMessageTransport> {
    pub fn new(session: &Session) -> Self {
        ChatSettingsClient::with_settings(UserSettings::new(session))
    }
}

impl ChatSettingsClient<crate::personal::PersonalCookieTransport> {
    pub fn for_personal(session: &Session) -> Self {
        ChatSettingsClient::with_settings(UserSettings::for_personal(
            crate::personal::PersonalCookieTransport::new(session),
        ))
    }
}

impl<T: MessageTransport> ChatSettingsClient<T> {
    pub fn with_settings(settings: UserSettings<T>) -> Self {
        ChatSettingsClient { settings }
    }

    pub async fn read(&self) -> Result<ChatSettingsDocument> {
        Ok(ChatSettingsDocument::from_properties(
            &self.settings.properties().await?,
        ))
    }

    /// Reads the current properties first so fields this client does not know survive the write.
    pub async fn write(&self, change: ChatSettingChange) -> Result<ChatSettingsDocument> {
        let mut document = self.read().await?;
        let (name, value) = document.apply(change);
        self.settings.set_property(name, value).await?;
        Ok(document)
    }
}

#[cfg(test)]
mod tests {
    use std::collections::VecDeque;
    use std::sync::Mutex;

    use session::{ApiResponse, Method, Request};

    use super::*;

    struct Canned {
        answers: Mutex<VecDeque<(u16, Value)>>,
        requests: Mutex<Vec<Request>>,
    }

    impl MessageTransport for &Canned {
        async fn send(&self, request: Request) -> Result<ApiResponse> {
            self.requests.lock().unwrap().push(request);
            let (status, body) = self.answers.lock().unwrap().pop_front().expect("exhausted");
            Ok(ApiResponse {
                status,
                body,
                retry_after: None,
            })
        }
    }

    fn parsed(text: &str) -> Value {
        serde_json::from_str(text).unwrap()
    }

    #[test]
    fn missing_properties_give_the_teams_defaults() {
        let settings = ChatSettingsDocument::from_properties(&json!({})).settings();
        assert_eq!(settings, ChatAccountSettings::default());
        assert!(settings.read_receipts);
        assert_eq!(settings.message_density, MessageDensity::Comfy);
        assert_eq!(settings.enter_key, EnterKeyBehavior::Send);
        assert_eq!(settings.up_arrow, UpArrowBehavior::EditLastMessage);
        assert_eq!(
            settings.notifications.preset,
            NotificationPreset::Customised
        );
        assert_eq!(
            settings.notifications.accepted_meetings,
            MeetingChatNotifications::Unmute
        );
        assert_eq!(
            settings.notifications.open_meetings,
            MeetingChatNotifications::MuteUntilJoin
        );
    }

    #[test]
    fn reads_every_setting_from_the_teams_properties() {
        let personal = json!({
            "messagingSettings": {"upArrowKeyBehavior": "STAY_IN_COMPOSE"},
            "selectedPreset": 2,
            "toastSettings": {"Chat": false, "MentionInChat_Person_v2": false, "LikeInChat_v2": true, "ShowPreviewInToasts": "Off", "Mention_Team": false, "Mention_Channel": true},
            "activityGenerationSettings": {"MentionInChat_Person_v2": true, "LikeInChat_v2": false, "MentionInChat_Everyone": false, "Mention_Team": true, "Mention_Channel": true},
            "chatSettings": {
                "meetingChatNotificationForAcceptedMeetings": "MeetingsManuallyUnmuted",
                "meetingChatNotificationForTentativeMeetings": "MeetingsUserIsInvitedTo",
            },
        });
        let document = ChatSettingsDocument::from_properties(&json!({
            "readReceiptsEnabled": "false",
            "messageDensity": "COMPACT",
            "composeUserSettings": "{\"enterKeyBehavior\":\"CreateNewLine\"}",
            "userPersonalSettings": personal.to_string(),
            "unrelated": "dropped",
        }));
        let settings = document.settings();
        assert!(!settings.read_receipts);
        assert_eq!(settings.message_density, MessageDensity::Compact);
        assert_eq!(settings.enter_key, EnterKeyBehavior::NewLine);
        assert_eq!(settings.up_arrow, UpArrowBehavior::StayInCompose);
        let notifications = settings.notifications;
        assert_eq!(notifications.preset, NotificationPreset::MentionsAndReplies);
        assert_eq!(notifications.chat_messages, ActivityAlert::Off);
        assert_eq!(notifications.personal_mentions, ActivityAlert::OnlyFeed);
        assert_eq!(notifications.likes, ActivityAlert::OnlyBanner);
        assert_eq!(notifications.everyone_mentions, ActivityAlert::OnlyBanner);
        assert_eq!(notifications.team_mentions, ActivityAlert::OnlyFeed);
        assert_eq!(notifications.channel_mentions, ActivityAlert::BannerAndFeed);
        assert!(!notifications.show_preview);
        assert_eq!(
            notifications.accepted_meetings,
            MeetingChatNotifications::Mute
        );
        assert_eq!(
            notifications.open_meetings,
            MeetingChatNotifications::Unmute
        );
        assert!(!document.to_text().contains("unrelated"));
    }

    #[test]
    fn the_name_in_attendance_reports_is_unknown_until_it_is_chosen() {
        let mut document = ChatSettingsDocument::default();
        assert_eq!(document.settings().in_attendance_reports, None);
        assert_eq!(
            document.apply(ChatSettingChange::InAttendanceReports(false)),
            ("showInMeetingReport", json!("false"))
        );
        assert_eq!(document.settings().in_attendance_reports, Some(false));
    }

    #[test]
    fn the_automatic_work_location_is_saved_beside_the_other_places() {
        let mut document = ChatSettingsDocument::from_properties(&json!({
            "placesSettings": "{\"autoUpdateLocationPreference\":\"Unknown\",\"nearbyBadgeCompleted\":true}"
        }));
        assert_eq!(document.settings().update_location, None);
        let (name, value) = document.apply(ChatSettingChange::UpdateLocation(true));
        assert_eq!(name, "placesSettings");
        assert_eq!(
            parsed(value.as_str().unwrap()),
            json!({"autoUpdateLocationPreference": "Enabled", "nearbyBadgeCompleted": true})
        );
        assert_eq!(document.settings().update_location, Some(true));
        document.apply(ChatSettingChange::UpdateLocation(false));
        assert_eq!(document.settings().update_location, Some(false));
    }

    #[test]
    fn the_interpreters_are_saved_beside_the_other_accessibility_settings() {
        let mut document = ChatSettingsDocument::from_properties(&json!({
            "callAccessibilitySettings": "{\"startCaptionsAutomatically\":true}"
        }));
        assert_eq!(document.sign_language(), SignLanguageSettings::default());
        document.apply(ChatSettingChange::SignLanguageMode(true));
        let interpreter = |mri: &str, chosen| ChatSettingChange::SignInterpreter {
            mri: mri.into(),
            chosen,
        };
        document.apply(interpreter("8:orgid:a", true));
        document.apply(interpreter("8:orgid:b", true));
        document.apply(interpreter("8:orgid:b", true));
        let (name, value) = document.apply(interpreter("8:orgid:a", false));
        assert_eq!(name, "callAccessibilitySettings");
        assert_eq!(
            parsed(value.as_str().unwrap()),
            json!({
                "startCaptionsAutomatically": true,
                "accessibilityModeEnabledV2": true,
                "selectedDHHInterpreters": ["8:orgid:b"],
            })
        );
        let reread = ChatSettingsDocument::from_text(&document.to_text());
        assert_eq!(
            reread.sign_language(),
            SignLanguageSettings {
                enabled: true,
                interpreters: vec!["8:orgid:b".into()],
            }
        );
    }

    #[test]
    fn profane_words_are_hidden_until_the_account_says_otherwise() {
        let filters = |settings: &str| {
            ChatSettingsDocument::from_properties(&json!({"callAccessibilitySettings": settings}))
                .filters_profanity()
        };
        assert!(filters("{}"));
        assert!(filters("{\"profanityFilterEnabled\":true}"));
        assert!(!filters("{\"profanityFilterEnabled\":false}"));
    }

    #[test]
    fn send_suggestions_are_on_until_switched_off() {
        let settings = |properties: Value| ChatSettingsDocument::from_properties(&properties);
        assert!(settings(json!({})).settings().send_suggestions);
        let off = json!({ SEND_SUGGESTIONS_KEY: "{\"suggestionsEnabled\":false}" });
        assert!(!settings(off).settings().send_suggestions);
    }

    #[test]
    fn read_receipts_follow_teams_parsing() {
        let read = |value: Value| {
            ChatSettingsDocument::from_properties(&json!({"readReceiptsEnabled": value}))
                .settings()
                .read_receipts
        };
        assert!(read(json!("true")));
        assert!(!read(json!(" False ")));
        assert!(!read(json!(false)));
        assert!(read(json!("anything")));
    }

    #[test]
    fn plain_properties_are_written_as_teams_strings() {
        let mut document = ChatSettingsDocument::default();
        assert_eq!(
            document.apply(ChatSettingChange::ReadReceipts(false)),
            ("readReceiptsEnabled", json!("false"))
        );
        assert_eq!(
            document.apply(ChatSettingChange::MessageDensity(MessageDensity::Compact)),
            ("messageDensity", json!("COMPACT"))
        );
        let settings = document.settings();
        assert!(!settings.read_receipts);
        assert_eq!(settings.message_density, MessageDensity::Compact);
    }

    #[test]
    fn enter_key_keeps_other_compose_fields() {
        let mut document = ChatSettingsDocument::from_properties(&json!({
            "composeUserSettings": "{\"enterKeyBehavior\":\"Default\",\"future\":1}"
        }));
        let (name, value) = document.apply(ChatSettingChange::EnterKey(EnterKeyBehavior::NewLine));
        assert_eq!(name, "composeUserSettings");
        assert_eq!(
            parsed(value.as_str().unwrap()),
            json!({"enterKeyBehavior": "CreateNewLine", "future": 1})
        );
    }

    #[test]
    fn personal_settings_changes_keep_unknown_fields() {
        let mut document = ChatSettingsDocument::from_properties(&json!({
            "userPersonalSettings": "{\"soundsSettings\":{\"alertSound\":\"All\"},\"messagingSettings\":{\"shouldShowDiscoverApp\":true}}"
        }));
        document.apply(ChatSettingChange::UpArrow(
            UpArrowBehavior::NavigateToMessages,
        ));
        let (name, value) =
            document.apply(ChatSettingChange::Preset(NotificationPreset::AllActivity));
        assert_eq!(name, "userPersonalSettings");
        assert_eq!(
            parsed(value.as_str().unwrap()),
            json!({
                "soundsSettings": {"alertSound": "All"},
                "messagingSettings": {"shouldShowDiscoverApp": true, "upArrowKeyBehavior": "NAVIGATE_TO_MESSAGES"},
                "selectedPreset": 1,
            })
        );
    }

    #[test]
    fn the_call_choice_is_read_and_written_like_teams() {
        let mut document = ChatSettingsDocument::from_properties(&json!({
            "userPersonalSettings": "{\"chatSettings\":{\"meetingChatNotification\":\"Mute\"}}"
        }));
        assert!(!document.settings().calls_with_video);
        let (_, value) = document.apply(ChatSettingChange::CallsWithVideo(true));
        assert_eq!(
            parsed(value.as_str().unwrap()),
            json!({"chatSettings": {
                "meetingChatNotification": "Mute",
                "mruChatHeaderCallOption": "VIDEO_CALL",
            }})
        );
        assert!(document.settings().calls_with_video);
        document.apply(ChatSettingChange::CallsWithVideo(false));
        assert!(!document.settings().calls_with_video);
    }

    #[test]
    fn alerts_write_toast_email_and_activity_like_teams() {
        let mut document = ChatSettingsDocument::default();
        document.apply(ChatSettingChange::ChatMessages(ActivityAlert::Off));
        document.apply(ChatSettingChange::PersonalMentions(ActivityAlert::OnlyFeed));
        let (_, value) = document.apply(ChatSettingChange::Likes(ActivityAlert::BannerAndFeed));
        let personal = parsed(value.as_str().unwrap());
        assert_eq!(
            personal["toastSettings"],
            json!({"Chat": false, "MentionInChat_Person_v2": false, "LikeInChat_v2": true})
        );
        assert_eq!(
            personal["emailSettings"],
            json!({"Chat": false, "MentionInChat_Person_v2": false, "LikeInChat_v2": true})
        );
        assert_eq!(
            personal["activityGenerationSettings"],
            json!({"Chat": false, "MentionInChat_Person_v2": true, "LikeInChat_v2": true})
        );
        let notifications = document.settings().notifications;
        assert_eq!(notifications.chat_messages, ActivityAlert::Off);
        assert_eq!(notifications.personal_mentions, ActivityAlert::OnlyFeed);
        assert_eq!(notifications.likes, ActivityAlert::BannerAndFeed);
    }

    #[test]
    fn team_and_channel_mentions_write_their_teams_keys() {
        let mut document = ChatSettingsDocument::default();
        document.apply(ChatSettingChange::TeamMentions(ActivityAlert::OnlyFeed));
        let (_, value) = document.apply(ChatSettingChange::ChannelMentions(ActivityAlert::Off));
        let personal = parsed(value.as_str().unwrap());
        assert_eq!(
            personal["toastSettings"],
            json!({"Mention_Team": false, "Mention_Channel": false})
        );
        assert_eq!(
            personal["activityGenerationSettings"],
            json!({"Mention_Team": true, "Mention_Channel": false})
        );
        let notifications = document.settings().notifications;
        assert_eq!(notifications.team_mentions, ActivityAlert::OnlyFeed);
        assert_eq!(notifications.channel_mentions, ActivityAlert::Off);
    }

    #[test]
    fn invitation_alerts_are_kept_with_the_calendar_app_like_teams() {
        let mut document = ChatSettingsDocument::from_properties(&json!({
            "userGraphSettings": json!({
                "other-app": {"toastSettings": {"done": true}},
                CALENDAR_APP_ID: {"toastSettings": {"privateMeetingCreated": false}},
            })
            .to_string()
        }));
        let alerts = document.settings().notifications;
        assert_eq!(alerts.event_invites, ActivityAlert::OnlyFeed);
        assert_eq!(alerts.event_forwards, ActivityAlert::BannerAndFeed);
        let (name, value) = document.apply(ChatSettingChange::EventInvites(ActivityAlert::Off));
        assert_eq!(name, "userGraphSettings");
        let written = parsed(value.as_str().unwrap());
        assert_eq!(written["other-app"]["toastSettings"]["done"], json!(true));
        let calendar = &written[CALENDAR_APP_ID];
        for group in [
            "toastSettings",
            "activityGenerationSettings",
            "emailSettings",
        ] {
            assert_eq!(calendar[group].as_object().unwrap().len(), 12);
            assert_eq!(calendar[group]["delegateMeetingCanceled"], json!(false));
        }
        document.apply(ChatSettingChange::EventForwards(ActivityAlert::OnlyFeed));
        let alerts = document.settings().notifications;
        assert_eq!(alerts.event_invites, ActivityAlert::Off);
        assert_eq!(alerts.event_forwards, ActivityAlert::OnlyFeed);
    }

    #[test]
    fn missed_activity_emails_are_kept_beside_the_other_email_settings() {
        let mut document = ChatSettingsDocument::from_properties(&json!({
            "userPersonalSettings": "{\"emailSettings\":{\"EmailNotificationDelay\":\"Weekly\",\"EmailDigestDelay\":\"Daily\",\"Like\":true}}"
        }));
        let chosen = |document: &ChatSettingsDocument| {
            document.settings().notifications.missed_activity_emails
        };
        assert_eq!(chosen(&document), None);
        for choice in MissedActivityEmails::ALL {
            let (name, value) = document.apply(ChatSettingChange::MissedActivityEmails(choice));
            assert_eq!(name, "userPersonalSettings");
            assert_eq!(
                parsed(value.as_str().unwrap()),
                json!({"emailSettings": {
                    "EmailNotificationDelay": choice.property_value(),
                    "EmailDigestDelay": "Daily",
                    "Like": true,
                }})
            );
            assert_eq!(chosen(&document), Some(choice));
        }
    }

    #[test]
    fn preview_and_meeting_chats_round_trip() {
        let mut document = ChatSettingsDocument::default();
        document.apply(ChatSettingChange::ShowPreview(false));
        document.apply(ChatSettingChange::AcceptedMeetings(
            MeetingChatNotifications::Mute,
        ));
        document.apply(ChatSettingChange::OpenMeetings(
            MeetingChatNotifications::Unmute,
        ));
        let restored = ChatSettingsDocument::from_text(&document.to_text());
        let notifications = restored.settings().notifications;
        assert!(!notifications.show_preview);
        assert_eq!(
            notifications.accepted_meetings,
            MeetingChatNotifications::Mute
        );
        assert_eq!(
            notifications.open_meetings,
            MeetingChatNotifications::Unmute
        );
        assert_eq!(restored, document);
    }

    #[tokio::test]
    async fn write_reads_then_puts_the_named_property() {
        let transport = Canned {
            answers: Mutex::new(
                vec![
                    (200, json!({"messageDensity": "COMFY", "other": 1})),
                    (200, Value::Null),
                ]
                .into(),
            ),
            requests: Mutex::new(Vec::new()),
        };
        let client =
            ChatSettingsClient::with_settings(UserSettings::with_transport(&transport, "emea"));
        let document = client
            .write(ChatSettingChange::MessageDensity(MessageDensity::Compact))
            .await
            .unwrap();
        assert_eq!(document.settings().message_density, MessageDensity::Compact);
        let requests = transport.requests.lock().unwrap();
        assert_eq!(requests[0].method, Method::Get);
        assert_eq!(requests[1].method, Method::Put);
        assert_eq!(
            requests[1].url,
            "https://teams.cloud.microsoft/api/chatsvc/emea/v1/users/ME/properties?name=messageDensity"
        );
        assert_eq!(requests[1].body, Some(json!({"messageDensity": "COMPACT"})));
    }

    #[tokio::test]
    async fn personal_write_reads_then_puts_consumer_user_properties() {
        let transport = Canned {
            answers: Mutex::new(
                vec![
                    (200, json!({"readReceiptsEnabled": "true"})),
                    (200, Value::Null),
                ]
                .into(),
            ),
            requests: Mutex::new(Vec::new()),
        };
        let client = ChatSettingsClient::with_settings(UserSettings::for_personal(&transport));
        let document = client
            .write(ChatSettingChange::ReadReceipts(false))
            .await
            .unwrap();
        assert!(!document.settings().read_receipts);
        let requests = transport.requests.lock().unwrap();
        assert_eq!(requests.len(), 2);
        assert_eq!(requests[0].method, Method::Get);
        assert_eq!(
            requests[0].url,
            "https://teams.live.com/api/chatsvc/consumer/v1/users/ME/properties"
        );
        assert_eq!(requests[1].method, Method::Put);
        assert_eq!(
            requests[1].url,
            "https://teams.live.com/api/chatsvc/consumer/v1/users/ME/properties?name=readReceiptsEnabled"
        );
        assert_eq!(
            requests[1].body,
            Some(json!({"readReceiptsEnabled": "false"}))
        );
    }

    #[test]
    fn keep_message_density_from_preserves_local_compact_when_server_omits_it() {
        let mut local = ChatSettingsDocument::default();
        local.apply(ChatSettingChange::MessageDensity(MessageDensity::Compact));

        let mut from_server = ChatSettingsDocument::from_properties(&json!({
            "readReceiptsEnabled": "false",
        }));
        from_server.keep_message_density_from(&local);
        assert_eq!(
            from_server.settings().message_density,
            MessageDensity::Compact
        );
        assert!(!from_server.settings().read_receipts);

        let mut from_server_with_density = ChatSettingsDocument::from_properties(&json!({
            "messageDensity": "COMFY",
        }));
        from_server_with_density.keep_message_density_from(&local);
        assert_eq!(
            from_server_with_density.settings().message_density,
            MessageDensity::Comfy
        );
    }

    #[test]
    fn restore_property_reverts_only_the_target_key_and_keeps_message_density() {
        let mut document = ChatSettingsDocument::default();
        let previous_receipts = document.property_value(READ_RECEIPTS_KEY).cloned();
        let (key, _) = document.apply(ChatSettingChange::ReadReceipts(false));
        document.apply(ChatSettingChange::MessageDensity(MessageDensity::Compact));

        document.restore_property(key, previous_receipts);
        assert!(document.settings().read_receipts);
        assert_eq!(document.settings().message_density, MessageDensity::Compact);
    }

    #[test]
    fn turning_reactions_off_from_an_activity_covers_chats_and_channels() {
        let mut document = ChatSettingsDocument::default();
        document.apply(ChatSettingChange::Preset(NotificationPreset::AllActivity));
        let (_, value) = document.apply(ChatSettingChange::NoLikes);
        let personal = parsed(value.as_str().unwrap());
        for group in [
            "toastSettings",
            "emailSettings",
            "activityGenerationSettings",
        ] {
            assert_eq!(
                personal[group],
                json!({"Like": false, "LikeInChat_v2": false})
            );
        }
        assert_eq!(personal["selectedPreset"], json!(3));
        let (_, value) = document.apply(ChatSettingChange::NoTeamAndChannelMentions);
        let personal = parsed(value.as_str().unwrap());
        assert_eq!(
            personal["toastSettings"]["Visible_ChannelMention_v2"],
            json!(false)
        );
        assert_eq!(personal["toastSettings"]["Mention_Team"], json!(false));
    }
}
