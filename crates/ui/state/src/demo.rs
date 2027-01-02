use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::time::Instant;

use chatsvc::contact_book::{Contact, ContactCategory, ContactMarks};
use chrono::{DateTime, Duration, Local, TimeZone, Utc};
use gpui_kit::{App, Entity};
use store::{
    ChannelLayoutRecord, ChannelMentions, ChannelNotificationLevel, ChannelNotifications,
    ChannelRecord, ChannelTabRecord, ChatRecord, MemberRecord, MessageImportance, MessageRecord,
    Store, TeamLayoutRecord, TeamRecord,
};
use teams_core::substrate_search::{
    SearchFile, SearchMessage, SearchPicture, SearchText, Suggestions,
};
use teams_core::{
    ANNOUNCEMENT_BANNER_TYPE, Activity, ActivityHorizons, ActivityItem, ActivitySnapshot,
    BOT_NOTES_TYPE, BotNotes, BotSensitivity, CITATION_LINK_PREFIX, CROSS_POST_TYPE, CallEvent,
    CallPhase, CallType, CardActionOutcome, ChatApp, Citation, CrossPostChange, CrossPostMark,
    EMAIL_DETAILS_TYPE, EmailDetails, FeedbackForm, FolderSort, Gif, Language, LanguageSettings,
    LinkPreview, MentionCandidate, NOTES_CHAT_ID, POLICY_MARK_TYPE, PersonCandidate, PersonSource,
    PinnedMessage, PolicyMark, PolicyRule, REPLY_LIMIT_TYPE, SavedMessage, SuggestedReply,
    TaskDialog, TaskDialogKind, Translation, TranslationBehavior, TranslationStatus,
};

use crate::app_state::{AppState, Selection};
use crate::card_actions::{CardAnswer, CardTask};
use crate::data::{AvatarState, FolderInfo, FolderKind, Person, PresenceKind};
use crate::message_actions::{ForwardSource, SharedRecap};
use crate::{demo_clip, demo_gifs};

static SEARCHABLE_GIFS: OnceLock<Vec<Gif>> = OnceLock::new();

pub const DEMO_USER_ID: &str = "demo-me";
/// The recording of the demo voice messages, which the player knows.
/// The video and the still picture of a clip recorded in the demo.
pub(crate) fn recorded_clip_urls(number: i64) -> (String, String) {
    let views = format!("https://eu-api.asm.skype.com/v1/objects/0-weu-d1-clip{number}/views");
    (format!("{views}/video"), format!("{views}/thumbnail"))
}

pub const VOICE_URL: &str = "https://eu-api.asm.skype.com/v1/objects/0-weu-d1-demo/views/audio";
pub const DEMO_HOME_ORG: &str = "00000000-0000-4000-8000-00000000c050";
pub const DEMO_FABRIKAM_ORG: &str = "00000000-0000-4000-8000-00000000fab1";
pub const DEMO_NORTHWIND_ORG: &str = "00000000-0000-4000-8000-0000000000aa";
pub const DEMO_USER_NAME: &str = "Dana Demo";
/// The id of the demo chat that is shown as a request of somebody new.
const CHAT_REQUEST_VARIABLE: &str = "TEAMS_DEMO_CHAT_REQUEST";
/// The id of the demo channel that is shown as archived.
const ARCHIVED_CHANNEL_VARIABLE: &str = "TEAMS_DEMO_ARCHIVED_CHANNEL";
const DEMO_USER_EMAIL: &str = "dana.demo@example.com";
const DEMO_TIME_ZONE: &str = "W. Europe Standard Time";
pub const PHOTO_SIZE: usize = 48;
const DEMO_PHOTO_SIDE: usize = 240;
/// The picture the Release planning group set for itself (served from the image below, never fetched).
const RELEASE_PICTURE_URL: &str =
    "https://eu-prod.asyncgw.teams.microsoft.com/v1/objects/0-demo-release/views/avatar_fullsize";
pub const STAGING_IMAGE_KEY: &str = "demo://staging-dashboard";
const DEMO_PICTURE_FILE_URL: &str =
    "https://contoso.sharepoint.com/sites/demo/Staging-dashboard.png";
const PENDING_IMAGE_KEY: &str = "demo://pending-screenshot";
const STAGING_SIZE: (usize, usize) = (960, 540);
const LINK_IMAGE_KEY: &str =
    "https://de-prod.asyncgw.teams.microsoft.com/urlp/v1/url/image/Thumbnail?url=demo";
const LINK_IMAGE_SIZE: (u32, u32) = (320, 180);
const DEMO_CLIP_URL: &str = "https://eu-api.asm.skype.com/v1/objects/0-weu-d1-democlip/views/video";
const DEMO_CLIP_THUMBNAIL_KEY: &str =
    "https://eu-api.asm.skype.com/v1/objects/0-weu-d1-democlip/views/thumbnail";
pub const PRIORITY_CHAT: &str = "demo-chat-priya";
const BOT_CHAT: &str = "demo-chat-wiki-bot";
const BOT_NAME: &str = "Wiki Bot";
const ECHO_CHAT: &str = "demo-chat-echo";
const ECHO_BOT_ID: &str = "28:demo-echo";
const BOT_APP_NAME: &str = "Wiki Cloud";
const BOT_ID: &str = "00000000-0000-0000-0000-00000000b07a";
const CARD_ANSWER_DELAY: std::time::Duration = std::time::Duration::from_millis(700);
const CARD_PERSON_URL: &str = "https://avatars.githubusercontent.com/u/9919?s=64";
const CARD_PAGE_URL: &str = "https://avatars.githubusercontent.com/u/9919?s=64";
/// The share of votes each option of the demo poll got, with its bar image behind the Teams URL proxy
/// (served from a generated file, never fetched), as a Forms poll result card carries them.
const POLL_RESULTS: [(&str, u32, u32); 4] = [
    ("Tuesday", 6, 60),
    ("Wednesday", 3, 30),
    ("Thursday", 1, 10),
    ("Friday", 0, 0),
];
const POLL_BAR_SIZE: (usize, usize) = (400, 8);
const POLL_BAR_FILL: [u8; 3] = [0x5B, 0x5F, 0xC7];
const POLL_BAR_TRACK: [u8; 3] = [0xE1, 0xE1, 0xE1];
const NEW_CHAT_PREFIX: &str = "demo-chat-new-";
const PEOPLE_DIRECTORY: [(&str, &str, &str, &str); 5] = [
    (
        MARA_ID,
        "Mara Lindqvist",
        "Product Owner",
        "mara.lindqvist@example.com",
    ),
    (
        JONAS_ID,
        "Jonas Ortega",
        "Backend Engineer",
        "jonas.ortega@example.com",
    ),
    (
        PRIYA_ID,
        "Priya Nair",
        "Engineering Manager",
        "priya.nair@example.com",
    ),
    (
        LEA_ID,
        "Lea Schneider",
        "Customer Success",
        "lea.schneider@example.com",
    ),
    (
        TOBIAS_ID,
        "Tobias Klein",
        "Support Engineer",
        "tobias.klein@example.com",
    ),
];

/// Two colleagues and people from outside, one with a phone number only.
pub fn contacts() -> Vec<Contact> {
    let outside = [
        ("Amelia", "Stone", "Fabrikam", "Buyer", "+1 555 0142"),
        (
            "Diego",
            "Marin",
            "Northwind Traders",
            "Logistics",
            "+1 555 0127",
        ),
        ("Hanna", "Berg", "Fabrikam", "Head of Sales", "+1 555 0163"),
        ("Samir", "Haddad", "Contoso", "Consultant", "+1 555 0118"),
    ];
    let outside = outside.map(|(first, last, company, title, phone)| Contact {
        first_name: first.into(),
        last_name: last.into(),
        company: company.into(),
        job_title: title.into(),
        emails: vec![format!("{first}.{last}@example.com").to_lowercase()],
        business_phones: vec![phone.into()],
        ..Contact::default()
    });
    let colleagues = PEOPLE_DIRECTORY.iter().take(2).map(|person| {
        let (first, last) = person.1.split_once(' ').unwrap_or((person.1, ""));
        Contact {
            user_id: person.0.into(),
            first_name: first.into(),
            last_name: last.into(),
            company: "Contoso".into(),
            job_title: person.2.into(),
            office: "Zurich".into(),
            emails: vec![person.3.into()],
            notes: "Knows the release plan".into(),
            ..Contact::default()
        }
    });
    let reception = Contact {
        display_name: "Reception".into(),
        business_phones: vec!["+1 555 0100".into()],
        office: "Ground floor".into(),
        ..Contact::default()
    };
    let mut contacts: Vec<Contact> = colleagues.chain(outside).chain([reception]).collect();
    for (index, contact) in contacts.iter_mut().enumerate() {
        contact.id = format!("demo-contact-{index}");
        contact.created = format!("2026-01-{:02}T08:00:00Z", 28 - index);
        if contact.display_name.is_empty() {
            contact.display_name = format!("{} {}", contact.first_name, contact.last_name);
        }
    }
    contacts
}

/// Mara is a favorite, and the people from outside have categories.
pub fn contact_marks() -> HashMap<String, ContactMarks> {
    let category = |name: &str, color: u8| ContactCategory {
        name: name.into(),
        color: Some(color),
    };
    let marks = |contact: Contact| {
        let categories = match contact.company.as_str() {
            "Fabrikam" => vec![category("Customers", 7)],
            "Northwind Traders" => vec![category("Customers", 7), category("Suppliers", 1)],
            _ => Vec::new(),
        };
        let marks = ContactMarks {
            favorite: contact.user_id == MARA_ID,
            categories,
        };
        (contact.id, marks)
    };
    contacts().into_iter().map(marks).collect()
}

pub struct Palette {
    background: [u8; 3],
    skin: [u8; 3],
    hair: [u8; 3],
    shirt: [u8; 3],
}

pub const MARA: Palette = Palette {
    background: [0x3f, 0x5f, 0x7a],
    skin: [0xe0, 0xb2, 0x93],
    hair: [0xd9, 0xa4, 0x41],
    shirt: [0x1e, 0x29, 0x3b],
};
const PRIYA: Palette = Palette {
    background: [0x4b, 0x3b, 0x5c],
    skin: [0x9a, 0x6a, 0x4a],
    hair: [0x1c, 0x19, 0x17],
    shirt: [0xbe, 0x12, 0x3c],
};
const TOBIAS: Palette = Palette {
    background: [0x3b, 0x4a, 0x3f],
    skin: [0xf1, 0xc7, 0xa5],
    hair: [0x57, 0x53, 0x4e],
    shirt: [0x0f, 0x76, 0x6e],
};

pub const MARA_ID: &str = "demo-mara";
pub const JONAS_ID: &str = "demo-jonas";
pub const PRIYA_ID: &str = "demo-priya";
pub const LEA_ID: &str = "demo-lea";
pub const TOBIAS_ID: &str = "demo-tobias";

const DEMO_PRIVATE_CHANNEL: &str = "Runbooks";
const DEMO_TEAMS: [(&str, &str, [&str; 3]); 4] = [
    (
        "demo-team-1",
        "Platform",
        ["General", "Incidents", "Releases"],
    ),
    ("demo-team-2", "Product", ["General", "Roadmap", "Feedback"]),
    (
        "demo-team-3",
        "Operations",
        ["General", "On call", "Runbooks"],
    ),
    (
        "demo-team-4",
        "Archive 2025",
        ["General", "Trade fair", "Office move"],
    ),
];
const DEMO_TEAM_ORDER: [&str; 4] = ["demo-team-2", "demo-team-1", "demo-team-3", "demo-team-4"];
const DEMO_HIDDEN_TEAM: &str = "demo-team-4";
/// A channel of Product that is shared with Platform.
const DEMO_SHARED_CHANNEL: &str = "demo-channel-shared";
pub const LIMITED_POST: &str = "roadmap1";
/// A post of the demo user in several channels that did not reach one of them.
pub const CROSS_POST: &str = "crosspost1";
/// Where it is.
pub const CROSS_POST_CHANNELS: [&str; 2] = ["demo-channel-2-1", "demo-channel-1-1"];
const DEMO_OWNED_CHANNELS: [&str; 4] = [
    "demo-channel-1-1",
    "demo-channel-1-2",
    "demo-channel-1-3",
    DEMO_SHARED_CHANNEL,
];
const DEMO_HIDDEN_CHANNEL: &str = "demo-channel-3-3";
const DEMO_CHANNEL_MENTIONS: [(&str, ChannelMentions); 4] = [
    ("demo-channel-1-2", mentions(2, 0, 0)),
    ("demo-channel-2-1", mentions(0, 1, 0)),
    (DEMO_HIDDEN_CHANNEL, mentions(1, 0, 0)),
    ("demo-channel-4-2", mentions(1, 0, 1)),
];
/// The demo channel with the Threads layout: its posts have replies, and some are from the user.
const DEMO_THREADS_CHANNEL: &str = "demo-channel-1-2";
const PINNED_CHANNEL: &str = "demo-channel-1-1";
const PINNED_POST: &str = "t3";

const fn mentions(personal: u32, channel: u32, team: u32) -> ChannelMentions {
    ChannelMentions {
        personal,
        channel,
        team,
    }
}
const DEMO_CHANNEL_NOTIFICATIONS: [(&str, ChannelNotificationLevel, bool); 4] = [
    (
        "demo-channel-1-1",
        ChannelNotificationLevel::BannerAndFeed,
        false,
    ),
    (
        "demo-channel-1-2",
        ChannelNotificationLevel::BannerAndFeed,
        true,
    ),
    ("demo-channel-1-3", ChannelNotificationLevel::Off, false),
    ("demo-channel-2-2", ChannelNotificationLevel::Off, false),
];

const UNREAD_CHAT: &str = "demo-chat-atlas";
pub const RELEASE_CHAT: &str = "demo-chat-release";
const PINNED_MESSAGE: &str = "m5b";
// Messages the demo Activity feed points at.
const MERGE_REPLY: &str = "t3-merge";
const ALLHANDS_POLICY: &str = "demo-allhands-policy";
const RELEASE_POST: &str = "demo-release-post";

const FRENCH_MESSAGE: &str = "m10-fr";
const SPANISH_MESSAGE: &str = "m11-es";
const SAVED_MESSAGES: [&str; 2] = ["m4", "m5c"];
/// A demo message with a "Remind me" set for tomorrow morning.
const REMINDER_MESSAGE: &str = "m4";
const FORWARD_ITEMTYPE: &str = "http://schema.skype.com/Forward";
const FAVORITES_ID: &str = "demo-folder-favorites";
const CUSTOMERS_FOLDER: &str = "demo-folder-customers";
const ATLAS_FOLDER: &str = "demo-folder-atlas";
const TODO_FOLDER: &str = "demo-folder-todo";
const MUTED_CHATS: [&str; 6] = [
    "demo-chat-muted-lunch",
    "demo-chat-muted-offsite",
    "demo-chat-muted-kudos",
    "demo-chat-muted-bikes",
    "demo-chat-muted-book",
    "demo-chat-muted-games",
];

fn member(user_id: &str, name: &str) -> MemberRecord {
    MemberRecord {
        user_id: Some(user_id.to_owned()),
        display_name: name.to_owned(),
    }
}

fn people(extra: &[(&str, &str)]) -> Vec<MemberRecord> {
    std::iter::once(member(DEMO_USER_ID, DEMO_USER_NAME))
        .chain(extra.iter().map(|(id, name)| member(id, name)))
        .collect()
}

pub fn at(days_ago: i64, hour: u32, minute: u32) -> DateTime<Utc> {
    let day = Local::now().date_naive() - Duration::days(days_ago);
    let local = day.and_hms_opt(hour, minute, 0).expect("valid time");
    Local
        .from_local_datetime(&local)
        .earliest()
        .map_or_else(Utc::now, |time| time.with_timezone(&Utc))
}

struct DemoChat {
    id: &'static str,
    kind: &'static str,
    title: &'static str,
    members: Vec<MemberRecord>,
    time: DateTime<Utc>,
    unread: bool,
    preview: Option<(&'static str, &'static str, &'static str)>,
    deleted: bool,
}

fn demo_chats() -> Vec<DemoChat> {
    let group = |extra: &[(&str, &str)]| people(extra);
    vec![
        DemoChat {
            id: BOT_CHAT,
            kind: "oneOnOne",
            title: BOT_NAME,
            members: people(&[]),
            time: at(0, 13, 45),
            unread: true,
            preview: Some(("", BOT_NAME, "Mara Lindqvist edited your page")),
            deleted: false,
        },
        DemoChat {
            id: "demo-chat-mara",
            kind: "oneOnOne",
            title: "Mara Lindqvist",
            members: people(&[(MARA_ID, "Mara Lindqvist")]),
            time: at(0, 13, 38),
            unread: false,
            preview: Some((
                MARA_ID,
                "Mara Lindqvist",
                "Let's sync live, here is the meeting: Join the Teams meeting",
            )),
            deleted: false,
        },
        DemoChat {
            id: RELEASE_CHAT,
            kind: "group",
            title: "Release planning",
            members: group(&[
                (MARA_ID, "Mara Lindqvist"),
                (JONAS_ID, "Jonas Ortega"),
                (PRIYA_ID, "Priya Nair"),
                (LEA_ID, "Lea Schneider"),
            ]),
            time: at(0, 13, 52),
            unread: false,
            preview: Some((
                LEA_ID,
                "Lea Schneider",
                "1\u{fe0f}\u{20e3}Freeze the branch 2\u{fe0f}\u{20e3}Tag the release 3\u{fe0f}\u{20e3} Publish the notes",
            )),
            deleted: false,
        },
        DemoChat {
            id: "demo-chat-customer-1",
            kind: "group",
            title: "Customer North - Operations",
            members: group(&[(LEA_ID, "Lea Schneider"), (TOBIAS_ID, "Tobias Klein")]),
            time: at(0, 12, 50),
            unread: true,
            preview: Some((LEA_ID, "Lea Schneider", "Access is enabled now")),
            deleted: false,
        },
        DemoChat {
            id: "demo-chat-customer-2",
            kind: "group",
            title: "Customer South - Rollout",
            members: group(&[(JONAS_ID, "Jonas Ortega"), (PRIYA_ID, "Priya Nair")]),
            time: at(0, 9, 5),
            unread: true,
            preview: Some((JONAS_ID, "Jonas Ortega", "Meeting is set for Friday")),
            deleted: false,
        },
        DemoChat {
            id: "demo-chat-customer-3",
            kind: "group",
            title: "Customer West - Support",
            members: group(&[(TOBIAS_ID, "Tobias Klein"), (LEA_ID, "Lea Schneider")]),
            time: at(1, 16, 0),
            unread: false,
            preview: Some((TOBIAS_ID, "Tobias Klein", "Ticket is closed")),
            deleted: false,
        },
        DemoChat {
            id: "demo-chat-customer-4",
            kind: "group",
            title: "Customer East - Pilot",
            members: group(&[(MARA_ID, "Mara Lindqvist"), (PRIYA_ID, "Priya Nair")]),
            time: at(3, 10, 0),
            unread: false,
            preview: Some((DEMO_USER_ID, DEMO_USER_NAME, "I'll send the documents")),
            deleted: false,
        },
        DemoChat {
            id: "demo-chat-atlas",
            kind: "group",
            title: "Atlas core team",
            members: group(&[
                (PRIYA_ID, "Priya Nair"),
                (LEA_ID, "Lea Schneider"),
                (MARA_ID, "Mara Lindqvist"),
            ]),
            time: at(0, 13, 12),
            unread: true,
            preview: Some((PRIYA_ID, "Priya Nair", "Who is taking the review?")),
            deleted: false,
        },
        DemoChat {
            id: ECHO_CHAT,
            kind: "oneOnOne",
            title: "Echo",
            members: people(&[(ECHO_BOT_ID, "Echo")]),
            time: at(0, 11, 20),
            unread: false,
            preview: Some(("", "", "Recording is ready")),
            deleted: false,
        },
        DemoChat {
            id: NOTES_CHAT_ID,
            kind: "oneOnOne",
            title: "Dana Demo (You)",
            members: people(&[]),
            time: at(0, 8, 20),
            unread: false,
            preview: Some((DEMO_USER_ID, DEMO_USER_NAME, "Release notes draft")),
            deleted: false,
        },
        DemoChat {
            id: "demo-chat-jonas",
            kind: "oneOnOne",
            title: "Jonas Ortega",
            members: people(&[(JONAS_ID, "Jonas Ortega")]),
            time: at(0, 11, 2),
            unread: false,
            preview: Some((DEMO_USER_ID, DEMO_USER_NAME, "Thanks, it's merged")),
            deleted: false,
        },
        DemoChat {
            id: "demo-chat-priya",
            kind: "oneOnOne",
            title: "Priya Nair",
            members: people(&[(PRIYA_ID, "Priya Nair")]),
            time: at(0, 10, 47),
            unread: false,
            preview: Some((PRIYA_ID, "Priya Nair", "Yes, here is the screenshot:")),
            deleted: false,
        },
        DemoChat {
            id: "demo-chat-tobias",
            kind: "oneOnOne",
            title: "Tobias Klein",
            members: people(&[(TOBIAS_ID, "Tobias Klein")]),
            time: at(2, 9, 30),
            unread: false,
            preview: Some((DEMO_USER_ID, DEMO_USER_NAME, "Forwarded a message")),
            deleted: false,
        },
        DemoChat {
            id: "demo-chat-allhands",
            kind: "group",
            title: "All-hands announcements",
            members: group(&[(LEA_ID, "Lea Schneider"), (MARA_ID, "Mara Lindqvist")]),
            time: at(0, 9, 0),
            unread: true,
            preview: Some((
                LEA_ID,
                "Lea Schneider",
                "Dana please read the new vacation policy before Friday.",
            )),
            deleted: false,
        },
        DemoChat {
            id: "demo-chat-design",
            kind: "group",
            title: "Design review",
            members: group(&[(MARA_ID, "Mara Lindqvist"), (TOBIAS_ID, "Tobias Klein")]),
            time: at(2, 15, 0),
            unread: false,
            preview: Some((MARA_ID, "Mara Lindqvist", "alt")),
            deleted: true,
        },
        DemoChat {
            id: "demo-chat-quarterly",
            kind: "group",
            title: "Quarterly numbers, finance review and planning 2027",
            members: group(&[(LEA_ID, "Lea Schneider"), (JONAS_ID, "Jonas Ortega")]),
            time: at(4, 11, 0),
            unread: false,
            preview: Some((LEA_ID, "Lea Schneider", "Draft attached")),
            deleted: false,
        },
        DemoChat {
            id: "demo-chat-meeting-standup",
            kind: "meeting",
            title: "Daily standup",
            members: group(&[(JONAS_ID, "Jonas Ortega"), (PRIYA_ID, "Priya Nair")]),
            time: at(0, 9, 52),
            unread: true,
            preview: Some((
                PRIYA_ID,
                "Priya Nair",
                "I will quickly fix the comments and then push the final version before the review starts.",
            )),
            deleted: false,
        },
        DemoChat {
            id: "demo-chat-meeting-retro",
            kind: "meeting",
            title: "Sprint retrospective",
            members: group(&[(MARA_ID, "Mara Lindqvist"), (TOBIAS_ID, "Tobias Klein")]),
            time: at(3, 15, 30),
            unread: false,
            preview: Some((MARA_ID, "Mara Lindqvist", "Notes are in the wiki")),
            deleted: false,
        },
        DemoChat {
            id: "demo-chat-muted-lunch",
            kind: "group",
            title: "Lunch crew",
            members: group(&[(JONAS_ID, "Jonas Ortega"), (LEA_ID, "Lea Schneider")]),
            time: at(0, 12, 5),
            unread: true,
            preview: Some((JONAS_ID, "Jonas Ortega", "\u{1F4F7} GIF")),
            deleted: false,
        },
        DemoChat {
            id: "demo-chat-muted-offsite",
            kind: "group",
            title: "Team offsite 2027",
            members: group(&[(LEA_ID, "Lea Schneider"), (LEA_ID, "Lea Schneider")]),
            time: at(1, 16, 20),
            unread: false,
            preview: Some((LEA_ID, "Lea Schneider", "Voting closes tomorrow")),
            deleted: false,
        },
        DemoChat {
            id: "demo-chat-muted-kudos",
            kind: "group",
            title: "Kudos corner",
            members: group(&[(MARA_ID, "Mara Lindqvist"), (LEA_ID, "Lea Schneider")]),
            time: at(2, 10, 0),
            unread: false,
            preview: Some((
                MARA_ID,
                "Mara Lindqvist",
                "Thanks for the release! \u{1F602}",
            )),
            deleted: false,
        },
        DemoChat {
            id: "demo-chat-muted-bikes",
            kind: "group",
            title: "Bike to work",
            members: group(&[(TOBIAS_ID, "Tobias Klein"), (LEA_ID, "Lea Schneider")]),
            time: at(4, 8, 15),
            unread: false,
            preview: Some((TOBIAS_ID, "Tobias Klein", "Sent a file")),
            deleted: false,
        },
        DemoChat {
            id: "demo-chat-muted-book",
            kind: "group",
            title: "Book club",
            members: group(&[(PRIYA_ID, "Priya Nair"), (LEA_ID, "Lea Schneider")]),
            time: at(6, 19, 40),
            unread: false,
            preview: Some((PRIYA_ID, "Priya Nair", "Sent a card")),
            deleted: false,
        },
        DemoChat {
            id: "demo-chat-muted-games",
            kind: "group",
            title: "Board game night",
            members: group(&[(JONAS_ID, "Jonas Ortega"), (LEA_ID, "Lea Schneider")]),
            time: at(9, 18, 0),
            unread: false,
            preview: Some((JONAS_ID, "Jonas Ortega", "Who brings the snacks?")),
            deleted: false,
        },
    ]
}

/// `members`: who is in the chat now. `None` for a channel or a new chat.
pub fn mention_candidates(
    conversation_id: &str,
    query: &str,
    members: Option<&[MemberRecord]>,
) -> Vec<MentionCandidate> {
    let needle = query.trim().to_lowercase();
    let matches = |name: &str| needle.is_empty() || name.to_lowercase().contains(&needle);
    let offered = |user_id: &str| {
        members.is_none_or(|members| {
            members
                .iter()
                .any(|member| member.user_id.as_deref() == Some(user_id))
        })
    };
    let people = PEOPLE_DIRECTORY
        .iter()
        .filter(|(user_id, name, _, _)| matches(name) && offered(user_id))
        .map(|(user_id, name, job_title, mail)| {
            MentionCandidate::Person(PersonCandidate {
                user_id: (*user_id).to_owned(),
                display_name: (*name).to_owned(),
                mail: Some((*mail).to_owned()),
                job_title: Some((*job_title).to_owned()),
                source: PersonSource::Member,
            })
        });
    let everyone = demo_chats()
        .into_iter()
        .find(|chat| chat.id == conversation_id && matches!(chat.kind, "group" | "meeting"))
        .map(|chat| MentionCandidate::Everyone {
            chat_id: chat.id.to_owned(),
        });
    // As in Teams: `@` alone lists people only, and `@channel` and `@team` always match. The
    // team is offered only in a standard channel.
    let scope: Vec<MentionCandidate> = match demo_channel(conversation_id) {
        Some((team_id, team_name, channel_name)) if !needle.is_empty() => {
            let team = (channel_name != DEMO_PRIVATE_CHANNEL).then(|| {
                (
                    "team",
                    MentionCandidate::Team {
                        team_id: team_id.to_owned(),
                        name: team_name.to_owned(),
                    },
                )
            });
            team.into_iter()
                .chain([
                    (
                        "channel",
                        MentionCandidate::Channel {
                            channel_id: conversation_id.to_owned(),
                            name: channel_name.to_owned(),
                        },
                    ),
                    (
                        "",
                        MentionCandidate::Tag {
                            tag_id: "demo-tag-design".to_owned(),
                            name: "Designers".to_owned(),
                            member_count: Some(3),
                        },
                    ),
                ])
                .filter(|(keyword, candidate)| {
                    keyword.starts_with(&needle) || matches(candidate.display_name())
                })
                .map(|(_, candidate)| candidate)
                .collect()
        }
        _ => Vec::new(),
    };
    let app = bot_app();
    // Only the bot's own chat has it as a member.
    let bot = (conversation_id == BOT_CHAT)
        .then(|| MentionCandidate::Bot {
            bot_id: BOT_ID.to_owned(),
            app_id: app.app_id,
            name: app.name,
            description: app.short_description,
            icon_url: app.icon_url,
        })
        .filter(|candidate| matches(candidate.display_name()));
    bot.into_iter()
        .chain(people)
        .chain(scope)
        .chain(everyone)
        .collect()
}

/// The team id, team name and channel name of a demo channel id (`demo-channel-{team}-{channel}`).
fn demo_channel(conversation_id: &str) -> Option<(&'static str, &'static str, &'static str)> {
    let (team, channel) = conversation_id
        .strip_prefix("demo-channel-")?
        .split_once('-')?;
    let (team_id, team_name, channels) =
        DEMO_TEAMS.get(team.parse::<usize>().ok()?.checked_sub(1)?)?;
    let channel_name = channels.get(channel.parse::<usize>().ok()?.checked_sub(1)?)?;
    Some((team_id, team_name, channel_name))
}

pub fn send_in_chat(
    chat: &ChatRecord,
    preview: &str,
    html: &str,
    now: DateTime<Utc>,
) -> (ChatRecord, MessageRecord) {
    let mut chat = chat.clone();
    chat.last_message_at = Some(now);
    chat.preview_at = Some(now);
    chat.last_message_preview = Some(preview.to_owned());
    chat.last_message_sender_id = Some(DEMO_USER_ID.to_owned());
    chat.last_message_sender_name = Some(DEMO_USER_NAME.to_owned());
    chat.last_message_deleted = false;
    chat.unread = false;
    let record = message(
        &chat.id,
        &format!("demo-sent-{}", now.timestamp_millis()),
        None,
        (DEMO_USER_ID, DEMO_USER_NAME),
        now,
        html,
        "[]",
        false,
    );
    (chat, record)
}

pub fn new_chat(
    existing: &[ChatRecord],
    people: &[(String, String)],
    topic: Option<&str>,
    preview: &str,
    html: &str,
    now: DateTime<Utc>,
) -> (ChatRecord, MessageRecord) {
    let number = existing
        .iter()
        .filter(|chat| chat.id.starts_with(NEW_CHAT_PREFIX))
        .count()
        + 1;
    let one_on_one = people.len() == 1;
    let members = std::iter::once(member(DEMO_USER_ID, DEMO_USER_NAME))
        .chain(people.iter().map(|(user_id, name)| member(user_id, name)))
        .collect();
    let chat = ChatRecord {
        id: format!("{NEW_CHAT_PREFIX}{number}"),
        kind: if one_on_one { "oneOnOne" } else { "group" }.to_owned(),
        title: if one_on_one {
            String::new()
        } else {
            topic.unwrap_or_default().to_owned()
        },
        member_summary: people
            .iter()
            .map(|(_, name)| name.as_str())
            .collect::<Vec<_>>()
            .join(", "),
        members,
        ..Default::default()
    };
    send_in_chat(&chat, preview, html, now)
}

fn image_directory() -> PathBuf {
    std::env::temp_dir().join("rusty-teams-demo")
}

fn searchable_file(name: &str, author: &str) -> SearchFile {
    SearchFile {
        name: name.to_owned(),
        author: Some(author.to_owned()),
        url: Some(format!("https://example.com/{}", name.replace(' ', "%20"))),
        ..SearchFile::default()
    }
}

/// The right spelling of a search with a typing error.
pub fn suggested_text(query: &str) -> Option<String> {
    (query.to_lowercase() == "relase").then(|| "release".to_owned())
}

/// The files a search for `query` finds.
pub fn found_files(query: &str) -> Vec<SearchFile> {
    let query = query.to_lowercase();
    [
        ("Release plan.docx", "Mara Lindqvist"),
        ("Release checklist.xlsx", "Jonas Ortega"),
        ("Budget 2027.xlsx", "Priya Nair"),
    ]
    .into_iter()
    .filter(|(name, _)| !query.is_empty() && name.to_lowercase().contains(&query))
    .map(|(name, author)| searchable_file(name, author))
    .collect()
}

/// Messages with a picture, for the Images tab of the search.
pub fn found_picture_messages(query: &str) -> Vec<SearchMessage> {
    let query = query.to_lowercase();
    [
        (
            STAGING_IMAGE_KEY,
            "Mara Lindqvist",
            MARA_ID,
            "Release on staging",
        ),
        (
            CARD_PAGE_URL,
            "Jonas Ortega",
            JONAS_ID,
            "The release page, final version",
        ),
        (
            LINK_IMAGE_KEY,
            "Mara Lindqvist",
            MARA_ID,
            "Preview of the release notes",
        ),
        (
            DEMO_CLIP_THUMBNAIL_KEY,
            "Jonas Ortega",
            JONAS_ID,
            "Release demo",
        ),
    ]
    .into_iter()
    .enumerate()
    .filter(|(_, (_, _, _, text))| !query.is_empty() && text.to_lowercase().contains(&query))
    .map(|(index, (url, author, author_id, text))| SearchMessage {
        conversation_id: RELEASE_CHAT.to_owned(),
        message_id: PINNED_MESSAGE.to_owned(),
        sent_at: Some(at(index as i64, 10, 30)),
        sender_name: Some(author.to_owned()),
        sender_mri: Some(format!("8:orgid:{author_id}")),
        preview: text.to_owned(),
        pictures: vec![SearchPicture::Inline {
            url: url.to_owned(),
        }],
        ..SearchMessage::default()
    })
    .collect()
}

/// What Teams' search offers for an empty field: earlier searches and files.
pub fn search_suggestions() -> Suggestions {
    let searched = |text: &str| SearchText {
        text: text.to_owned(),
        ..SearchText::default()
    };
    Suggestions {
        texts: vec![searched("release checklist"), searched("budget")],
        files: vec![searchable_file("Release plan.docx", "Mara Lindqvist")],
        ..Suggestions::default()
    }
}

pub fn search_gifs(query: &str) -> Vec<Gif> {
    let query = query.trim().to_lowercase();
    SEARCHABLE_GIFS
        .get()
        .into_iter()
        .flatten()
        .filter(|gif| gif.title.to_lowercase().contains(&query))
        .cloned()
        .collect()
}

pub fn language_settings() -> LanguageSettings {
    LanguageSettings {
        display_locale: Some("en-US".to_owned()),
        target_locale: Some("en".to_owned()),
        behavior: TranslationBehavior::Ask,
        authoring_locales: vec!["de-DE".to_owned(), "en-US".to_owned()],
        preferences: serde_json::Map::new(),
    }
}

pub fn language_list() -> Vec<Language> {
    [
        ("de", "German"),
        ("en", "English"),
        ("es", "Spanish"),
        ("fr", "French"),
        ("it", "Italian"),
        ("ja", "Japanese"),
        ("nl", "Dutch"),
        ("pt", "Portuguese"),
    ]
    .into_iter()
    .map(|(code, name)| Language {
        code: code.to_owned(),
        name: name.to_owned(),
    })
    .collect()
}

pub fn language_stamps(conversation_id: &str) -> HashMap<String, String> {
    if conversation_id != RELEASE_CHAT {
        return HashMap::new();
    }
    HashMap::from([
        (
            FRENCH_MESSAGE.to_owned(),
            "languages=fr:100;en:12;length:104;&detector=Bling".to_owned(),
        ),
        (
            SPANISH_MESSAGE.to_owned(),
            "languages=es:100;pt:31;length:94;&detector=Bling".to_owned(),
        ),
    ])
}

pub fn translations(message_ids: &[String]) -> Vec<Translation> {
    let translated = |message_id: &str| match message_id {
        FRENCH_MESSAGE => Some(
            "<p>Hello everyone, <strong>version 0.2</strong> is ready. Can you check the checklist before Friday?</p>",
        ),
        SPANISH_MESSAGE => Some(
            "<p>Thanks for the heads-up. I will test the build this afternoon and let you know if anything breaks.</p>",
        ),
        _ => None,
    };
    message_ids
        .iter()
        .map(|message_id| Translation {
            message_id: message_id.clone(),
            version: None,
            status: if translated(message_id).is_some() {
                TranslationStatus::Done
            } else {
                TranslationStatus::Failed
            },
            content_html: translated(message_id).map(str::to_owned),
            subject: None,
            title: None,
        })
        .collect()
}

pub fn channel_read_until(channel_id: &str) -> Option<DateTime<Utc>> {
    match channel_id {
        PINNED_CHANNEL => Some(at(0, 11, 0)),
        // Before the double-charges post, so that post is new and already answered by others.
        DEMO_THREADS_CHANNEL => Some(at(0, 9, 0)),
        _ => None,
    }
}

pub fn chat_read_until(chat_id: &str) -> Option<DateTime<Utc>> {
    (chat_id == UNREAD_CHAT).then(|| at(0, 8, 0))
}

pub fn first_unread(conversation_id: &str) -> Option<String> {
    (conversation_id == UNREAD_CHAT).then(|| "u3".to_owned())
}

pub fn read_message_ids(records: &[MessageRecord]) -> std::collections::HashSet<String> {
    let newest = records.iter().max_by_key(|record| record.created_at);
    records
        .iter()
        .filter(|record| {
            Some(record.message_id.as_str()) != newest.map(|newest| newest.message_id.as_str())
        })
        .map(|record| record.message_id.clone())
        .collect()
}

pub fn start_session(state: &Entity<AppState>, cx: &mut App) {
    state.update(cx, |state, cx| {
        seed_directory(state);
        seed_orgs(state);
        state.demo_live_meetings();
        state.select(first_selection(), cx);
    });
}

/// Three orgs for the account menu: the home org, a guest org with a new chat message and
/// one that asks to sign in again.
fn seed_orgs(state: &mut AppState) {
    let org = |id: &str, name: &str, guest: bool| app_base::orgs::Org {
        id: id.to_owned(),
        name: name.to_owned(),
        guest,
        member: false,
    };
    state.orgs.replace_list(vec![
        org(DEMO_HOME_ORG, "Contoso", false),
        org(DEMO_FABRIKAM_ORG, "Fabrikam", true),
        org(DEMO_NORTHWIND_ORG, "Northwind Traders", true),
    ]);
    state
        .org_unread
        .entry(DEMO_FABRIKAM_ORG.to_owned())
        .or_default()
        .insert(guest_chat_id(DEMO_FABRIKAM_ORG, "project"));
    state.org_sign_in.insert(DEMO_NORTHWIND_ORG.to_owned());
    state.org_live_blocked.insert(DEMO_FABRIKAM_ORG.to_owned());
}

/// A guest org of the demo, opened from the account menu: its own chats in its own cache.
pub fn start_guest_session(state: &Entity<AppState>, cx: &mut App) {
    state.update(cx, |state, cx| {
        seed_directory(state);
        for folder in &mut state.directory.folders {
            folder.conversation_ids.clear();
        }
        state
            .directory
            .folders
            .retain(|folder| folder.kind != FolderKind::UserCreated);
        let project = state
            .org()
            .map(|org| guest_chat_id(&org.id, "project"))
            .unwrap_or_default();
        state.select(Selection::Chat(project), cx);
    });
}

fn guest_chat_id(org_id: &str, name: &str) -> String {
    format!(
        "19:demo-{name}-{}@thread.v2",
        &org_id[org_id.len().saturating_sub(4)..]
    )
}

/// Chats of a demo guest org: a project group and a one-on-one with its host.
pub fn seed_guest(store: &Store, org: &app_base::orgs::Org) {
    let host = ("demo-guest-host", "Lena Fischer");
    let colleague = ("demo-guest-colleague", "Tomás Ruiz");
    let project = guest_chat_id(&org.id, "project");
    let direct = guest_chat_id(&org.id, "host");
    let chat = |id: &str,
                kind: &str,
                title: &str,
                members: Vec<MemberRecord>,
                time,
                unread,
                preview: (&str, &str, &str)| ChatRecord {
        id: id.to_owned(),
        kind: kind.to_owned(),
        title: title.to_owned(),
        member_summary: title.to_owned(),
        last_message_at: Some(time),
        unread,
        members,
        last_message_preview: Some(preview.2.to_owned()),
        last_message_sender_id: Some(preview.0.to_owned()),
        last_message_sender_name: Some(preview.1.to_owned()),
        picture_known: true,
        ..Default::default()
    };
    let welcome = format!("Welcome to {}! The shared workspace is ready.", org.name);
    let _ = store.upsert_chats(&[
        chat(
            &project,
            "group",
            &format!("{} rollout", org.name),
            people(&[host, colleague]),
            at(0, 9, 40),
            true,
            (
                colleague.0,
                colleague.1,
                "Can you review the checklist before Friday?",
            ),
        ),
        chat(
            &direct,
            "oneOnOne",
            host.1,
            people(&[host]),
            at(1, 16, 5),
            false,
            (host.0, host.1, &welcome),
        ),
    ]);
    let _ = store.set_meta("me_user_id", DEMO_USER_ID);
    let _ = store.set_meta("me_display_name", DEMO_USER_NAME);
    let _ = store.upsert_messages(&[
        message(
            &direct,
            "g1",
            None,
            host,
            at(1, 16, 5),
            &format!("<p>{welcome}</p>"),
            "[]",
            false,
        ),
        message(
            &project,
            "g2",
            None,
            host,
            at(0, 9, 12),
            "<p>Kickoff notes are in the files tab.</p>",
            "[]",
            false,
        ),
        message(
            &project,
            "g3",
            None,
            colleague,
            at(0, 9, 40),
            "<p>Can you review the checklist before Friday?</p>",
            "[]",
            false,
        ),
    ]);
}

pub fn first_selection() -> Selection {
    Selection::Chat(RELEASE_CHAT.to_owned())
}

pub fn activity_snapshot() -> ActivitySnapshot {
    let item = |message_id: &str,
                activity_type: &str,
                subtype: &str,
                conversation_id: &str,
                thread_type: &str,
                source_message_id: &str,
                actor: (&str, &str),
                preview: &str,
                time: DateTime<Utc>,
                read: bool| ActivityItem {
        message_id: message_id.to_owned(),
        activity_id: message_id.to_owned(),
        activity_type: activity_type.to_owned(),
        activity_subtype: subtype.to_owned(),
        source_thread_id: conversation_id.to_owned(),
        source_message_id: (!source_message_id.is_empty()).then(|| source_message_id.to_owned()),
        source_reply_chain_id: (!source_message_id.is_empty())
            .then(|| source_message_id.to_owned()),
        source_user_id: Some(format!("8:orgid:{}", actor.0)),
        source_user_name: actor.1.to_owned(),
        preview: preview.to_owned(),
        preview_template: "hasText".to_owned(),
        thread_type: Some(thread_type.to_owned()),
        count: 1,
        timestamp_ms: time.timestamp_millis(),
        version_ms: time.timestamp_millis(),
        read_flag: read,
        ..ActivityItem::default()
    };
    let items = vec![
        item(
            "demo-activity-1",
            "replyInChat",
            "",
            UNREAD_CHAT,
            "chat",
            "u6",
            (PRIYA_ID, "Priya Nair"),
            "Who is taking the review?",
            at(0, 13, 12),
            false,
        ),
        ActivityItem {
            count: 2,
            ..item(
                "demo-activity-2",
                "reactionInChat",
                CUSTOM_REACTIONS[1],
                RELEASE_CHAT,
                "chat",
                "m3",
                (PRIYA_ID, "Priya Nair"),
                "I'll take the changelog.",
                at(0, 13, 20),
                false,
            )
        },
        ActivityItem {
            // A reply: the thread is the rollout post it answers.
            source_reply_chain_id: Some(PINNED_POST.to_owned()),
            ..item(
                "demo-activity-3",
                "mention",
                "person",
                PINNED_CHANNEL,
                "topic",
                MERGE_REPLY,
                (MARA_ID, "Mara Lindqvist"),
                "Dana can you approve the merge? The pipeline is waiting.",
                at(0, 11, 40),
                false,
            )
        },
        item(
            "demo-activity-4",
            "mentionInChat",
            "person",
            "demo-chat-allhands",
            "chat",
            ALLHANDS_POLICY,
            (LEA_ID, "Lea Schneider"),
            "Dana please read the new vacation policy before Friday.",
            at(0, 9, 0),
            false,
        ),
        item(
            "demo-activity-5",
            "follow",
            "channelNewMessage",
            "demo-channel-1-3",
            "topic",
            RELEASE_POST,
            (MARA_ID, "Mara Lindqvist"),
            "Release 4.2 is tagged, notes are in the wiki.",
            at(1, 17, 30),
            true,
        ),
        item(
            "demo-activity-6",
            "call",
            "missedCall",
            "demo-chat-customer-3",
            "chat",
            "",
            (TOBIAS_ID, "Tobias Klein"),
            "",
            at(1, 16, 0),
            true,
        ),
        ActivityItem {
            source_thread_id: String::new(),
            source_message_id: Some("1".to_owned()),
            source_reply_chain_id: None,
            source_user_id: None,
            source_app_name: Some("Meeting Recaps".to_owned()),
            preview_template: "previewUnavailable".to_owned(),
            template_parameters: [("subject".to_owned(), "Following: Sprint Review ".to_owned())]
                .into(),
            event_start_ms: Some(at(1, 10, 0).timestamp_millis()),
            event_end_ms: Some(at(1, 11, 0).timestamp_millis()),
            ..item(
                "demo-activity-7",
                "msGraph",
                "recapIsReadyForFollowedMeetingsV2",
                "",
                "",
                "",
                ("", "Meeting Recaps"),
                "You're following this meeting",
                at(1, 11, 30),
                true,
            )
        },
        item(
            "demo-activity-9",
            "dLP",
            "notifySender",
            RELEASE_CHAT,
            "chat",
            "",
            ("", ""),
            "The account number of the supplier",
            at(1, 15, 20),
            true,
        ),
        // A Calendar app item for "Design review" in the demo calendar: clicking it opens the
        // event in the app calendar.
        ActivityItem {
            source_thread_id: String::new(),
            source_message_id: None,
            source_reply_chain_id: None,
            source_user_id: None,
            source_app_name: Some("Calendar".to_owned()),
            event_start_ms: Some(
                (crate::call::calendar::demo_anchor() + Duration::minutes(240)).timestamp_millis(),
            ),
            event_end_ms: Some(
                (crate::call::calendar::demo_anchor() + Duration::minutes(300)).timestamp_millis(),
            ),
            ..item(
                "demo-activity-8",
                "msGraph",
                "eventUpdated",
                "",
                "",
                "",
                ("", "Calendar"),
                "Design review",
                at(0, 8, 15),
                false,
            )
        },
    ];
    ActivitySnapshot {
        items,
        horizons: ActivityHorizons::default(),
    }
}

fn seed_chats(store: &Store) {
    let chat_request = std::env::var(CHAT_REQUEST_VARIABLE).ok();
    let chats: Vec<ChatRecord> = demo_chats()
        .into_iter()
        .map(|demo| ChatRecord {
            id: demo.id.to_owned(),
            kind: demo.kind.to_owned(),
            title: if demo.kind == "oneOnOne" {
                String::new()
            } else {
                demo.title.to_owned()
            },
            member_summary: if demo.kind == "group" {
                let others = demo.members.iter();
                let names: Vec<&str> = others
                    .filter(|member| member.user_id.as_deref() != Some(DEMO_USER_ID))
                    .map(|member| member.display_name.as_str())
                    .collect();
                names.join(", ")
            } else {
                demo.title.to_owned()
            },
            last_message_at: Some(demo.time),
            unread: demo.unread,
            members: demo.members,
            // One agent in the release chat, so the participants popup shows it.
            bots: if demo.id == RELEASE_CHAT {
                vec![MemberRecord {
                    user_id: Some("28:demo-helper".to_owned()),
                    display_name: "Release Helper".to_owned(),
                }]
            } else {
                Vec::new()
            },
            last_message_preview: demo.preview.map(|(_, _, text)| text.to_owned()),
            last_message_sender_id: demo.preview.map(|(id, _, _)| id.to_owned()),
            last_message_sender_name: demo.preview.map(|(_, name, _)| name.to_owned()),
            last_message_deleted: demo.deleted,
            threaded: Some(demo.id == UNREAD_CHAT),
            request: Some(chat_request.as_deref() == Some(demo.id)),
            picture_url: (demo.id == RELEASE_CHAT).then(|| RELEASE_PICTURE_URL.to_owned()),
            picture_known: true,
            ..Default::default()
        })
        .collect();
    let _ = store.upsert_chats(&chats);
    for chat_id in MUTED_CHATS {
        let _ = store.set_chat_muted(chat_id, true);
    }
}

/// Personal demo: chats and messages only — no Teams/channel fixtures (ADR 0031).
pub fn seed_personal(store: &Store) {
    seed_chats(store);
    let _ = store.set_meta("me_user_id", DEMO_USER_ID);
    let _ = store.set_meta("me_display_name", DEMO_USER_NAME);
    let _ = store.upsert_messages(&release_messages());
    let _ = store.upsert_messages(&unread_messages());
    let _ = store.upsert_messages(&allhands_messages());
    let _ = store.upsert_messages(&priority_messages());
    let _ = store.upsert_messages(&notes_messages());
    let _ = store.set_meta("demo_personal", "1");
}

pub fn seed(store: &Store) {
    seed_chats(store);
    let teams: Vec<TeamRecord> = DEMO_TEAMS
        .iter()
        .map(|(id, name, _)| TeamRecord {
            id: (*id).to_owned(),
            name: (*name).to_owned(),
        })
        .collect();
    let _ = store.upsert_teams(&teams);
    let mut channels = Vec::new();
    for (team_index, (team_id, _, names)) in DEMO_TEAMS.iter().enumerate() {
        for (channel_index, name) in names.iter().enumerate() {
            channels.push(ChannelRecord {
                id: format!("demo-channel-{}-{}", team_index + 1, channel_index + 1),
                team_id: (*team_id).to_owned(),
                name: (*name).to_owned(),
                membership_type: Some(
                    if *name == DEMO_PRIVATE_CHANNEL {
                        "private"
                    } else {
                        "standard"
                    }
                    .to_owned(),
                ),
                last_message_at: Some(at(channel_index as i64, 12, 10)),
                unread: (team_index == 0 && channel_index == 1)
                    || (team_index == 1 && channel_index == 0),
            });
        }
    }
    channels.push(ChannelRecord {
        id: DEMO_SHARED_CHANNEL.to_owned(),
        team_id: "demo-team-2".to_owned(),
        name: "Partner projects".to_owned(),
        membership_type: Some("shared".to_owned()),
        last_message_at: Some(at(0, 11, 20)),
        unread: false,
    });
    for channel in channels.iter_mut().filter(|channel| {
        DEMO_CHANNEL_MENTIONS
            .iter()
            .any(|(id, _)| *id == channel.id)
    }) {
        channel.unread = true;
    }
    let _ = store.upsert_channels(&channels);
    let _ = store.set_channel_shares("demo-team-1", &[DEMO_SHARED_CHANNEL.to_owned()]);
    let _ = store.replace_team_layout(&demo_team_layout(&channels));
    let _ = teams_core::save_teams_about(store, &demo_teams_about());
    let _ = store.replace_channel_mentions(
        &DEMO_CHANNEL_MENTIONS
            .iter()
            .map(|(id, mentions)| ((*id).to_owned(), *mentions))
            .collect::<Vec<_>>(),
    );
    let _ = store.set_meta("me_user_id", DEMO_USER_ID);
    let _ = store.set_meta("me_display_name", DEMO_USER_NAME);
    crate::call::calendar::seed_demo_outlook_calendars(store);
    let _ = store.upsert_messages(&release_messages());
    let _ = store.upsert_messages(&unread_messages());
    let _ = store.upsert_messages(&allhands_messages());
    let _ = store.upsert_messages(&channel_messages());
    let _ = store.upsert_messages(&partner_channel_messages());
    let _ = store.upsert_messages(&threads_channel_messages());
    // Jonas sent this reply to the channel as well, so it is a post of the channel too.
    let _ = store.mark_shared_replies(DEMO_THREADS_CHANNEL, &["i3r2".to_owned()]);
    // Mara answered the post of the user after the user last read its thread: "New" on it until
    // the thread is opened.
    let _ = store.upsert_thread_states(
        DEMO_THREADS_CHANNEL,
        &[store::ThreadStateRecord {
            root_id: "i2".to_owned(),
            follow: None,
            seen_reply_id: Some(at(1, 15, 2).timestamp_millis()),
            unread_after: None,
        }],
    );
    let _ = store.mark_shared_replies(UNREAD_CHAT, &["u2-r2".to_owned()]);
    let _ = store.upsert_messages(&priority_messages());
    let _ = store.upsert_messages(&notes_messages());
    let _ = store.upsert_messages(&meeting_link_messages());
    let _ = store.upsert_messages(&standup_messages());
    let _ = store.upsert_messages(&call_messages());
    let _ = store.upsert_messages(&crate::demo_meetings::meeting_messages());
    let _ = store.upsert_messages(&bot_messages());
}

/// Name, mailbox, seats, building. The third one is always taken.
const MEETING_ROOMS: [(&str, &str, u32, &str); 6] = [
    ("Aurora", "room-aurora@example.com", 7, "North"),
    ("Basalt", "room-basalt@example.com", 4, "North"),
    ("Cedar", "room-cedar@example.com", 12, "North"),
    ("Delta", "room-delta@example.com", 7, "South"),
    ("Ember", "room-ember@example.com", 2, "South"),
    ("Fjord", "room-fjord@example.com", 20, "South"),
];
const TAKEN_ROOM: &str = MEETING_ROOMS[2].1;

pub fn meeting_rooms() -> Vec<graph::MeetingRoom> {
    MEETING_ROOMS
        .into_iter()
        .map(|(name, address, capacity, building)| graph::MeetingRoom {
            name: name.to_owned(),
            address: address.to_owned(),
            capacity: Some(capacity),
            building: Some(building.to_owned()),
        })
        .collect()
}

pub fn room_schedules(
    addresses: &[String],
    start: DateTime<Utc>,
    end: DateTime<Utc>,
) -> Vec<chatsvc::PersonSchedule> {
    addresses
        .iter()
        .map(|address| chatsvc::PersonSchedule {
            email: address.clone(),
            items: Vec::new(),
            busy: (address == TAKEN_ROOM)
                .then(|| chatsvc::BusyTime {
                    start,
                    end,
                    status: "busy".to_owned(),
                })
                .into_iter()
                .collect(),
            error: None,
        })
        .collect()
}

/// A day for the Scheduler: meetings that differ from person to person, one calendar unknown.
pub fn day_lanes(
    owners: Vec<crate::call::scheduler::LaneOwner>,
    day: DateTime<Utc>,
) -> Vec<crate::call::scheduler::Lane> {
    const DAYS: [&[(i64, i64, &str)]; 4] = [
        &[(9 * 60, 30, "busy"), (13 * 60, 90, "busy")],
        &[(8 * 60, 60, "tentative"), (10 * 60, 60, "busy")],
        &[(11 * 60, 120, "oof"), (15 * 60, 60, "busy")],
        &[(8 * 60, 9 * 60, "workingElsewhere"), (14 * 60, 45, "busy")],
    ];
    owners
        .into_iter()
        .enumerate()
        .map(|(index, owner)| {
            let entries = DAYS[index % DAYS.len()];
            let known = !owner.invitee.name.contains('@');
            crate::call::scheduler::Lane {
                busy: known.then(|| {
                    entries
                        .iter()
                        .map(|(start, length, status)| {
                            let start = day + Duration::minutes(*start);
                            chatsvc::BusyTime {
                                start,
                                end: start + Duration::minutes(*length),
                                status: (*status).to_owned(),
                            }
                        })
                        .collect()
                }),
                owner,
            }
        })
        .collect()
}

fn photo(palette: &Palette) -> AvatarState {
    crate::data::avatar_state_from("image/png", encode_png(palette), false)
}

pub const CUSTOM_REACTIONS: [&str; 3] = [
    "team-coffee;demo-coffee",
    "team-party;demo-party",
    "team-wave;demo-wave",
];

/// Who added the org emoji of the demo.
pub(crate) fn custom_emoji_origins() -> Vec<chatsvc::custom_emojis::OrgEmoji> {
    let origin = |key: &str| chatsvc::custom_emojis::OrgEmoji {
        key: key.to_owned(),
        creator: Some(MARA_ID.to_owned()),
        created_at: Some(at(20, 9, 0)),
    };
    CUSTOM_REACTIONS.into_iter().map(origin).collect()
}

/// The key of the new emoji, whose picture is written to a file like a fetched one.
pub(crate) fn add_custom_emoji(state: &mut AppState, name: &str, picture: &[u8]) -> String {
    let key = format!("{name};demo-{name}");
    let folder = std::env::temp_dir().join(format!("teams-demo-emoji-{}", std::process::id()));
    let path = folder.join(name);
    let written = std::fs::create_dir_all(&folder).and_then(|()| std::fs::write(&path, picture));
    if let Some(emoji) = chatsvc::custom_emoji(&key).filter(|_| written.is_ok()) {
        state.directory.set_image(&emoji.image_url(), &path);
    }
    key
}

/// An org emoji typed inline in a message, as Teams sends it.
fn inline_custom_emoji(key: &str) -> String {
    let emoji = chatsvc::custom_emoji(key).expect("demo custom emoji");
    format!(
        "<span contenteditable=\"false\"><img alt=\"{}\" itemid=\"{key}\" itemtype=\"http://schema.skype.com/CustomEmoji\" src=\"{}\" style=\"width:20px;height:20px;\"></span>",
        emoji.name,
        emoji.image_url()
    )
}

pub fn seed_directory(state: &mut AppState) {
    state.own_status = crate::own_status::demo_status();
    state.out_of_office = Some(crate::out_of_office::OutOfOfficeSettings::default_at(
        Utc::now(),
    ));
    state.own_email = DEMO_USER_EMAIL.to_owned();
    state.own_time_zone = Some(DEMO_TIME_ZONE.to_owned());
    state.translation.settings = Some(language_settings());
    state.apply_regional_format();
    state.translation.languages = language_list();
    let directory = &mut state.directory;
    directory.me = Some(Person {
        user_id: DEMO_USER_ID.to_owned(),
        display_name: DEMO_USER_NAME.to_owned(),
    });
    let ids = |list: &[&str]| list.iter().map(|id| (*id).to_owned()).collect::<Vec<_>>();
    directory.folders = vec![
        FolderInfo {
            id: FAVORITES_ID.to_owned(),
            name: String::new(),
            kind: FolderKind::Favorites,
            expanded: None,
            sort: FolderSort::Custom,
            unread_only: false,
            // Teams keeps a favorite channel in Favorites next to the chats.
            conversation_ids: ids(&["demo-chat-mara", DEMO_EXTRA_TABS_CHANNEL, RELEASE_CHAT]),
            emoji: None,
        },
        FolderInfo {
            id: CUSTOMERS_FOLDER.to_owned(),
            name: "Customers".to_owned(),
            kind: FolderKind::UserCreated,
            expanded: None,
            sort: FolderSort::Custom,
            unread_only: false,
            conversation_ids: ids(&[
                "demo-chat-customer-1",
                "demo-chat-customer-2",
                "demo-chat-customer-3",
                "demo-chat-customer-4",
            ]),
            emoji: Some("handshake".to_owned()),
        },
        FolderInfo {
            id: ATLAS_FOLDER.to_owned(),
            name: "Project Atlas".to_owned(),
            kind: FolderKind::UserCreated,
            expanded: None,
            // Sorted by recency; switching to Custom shows the saved order.
            sort: FolderSort::MostRecent,
            unread_only: false,
            conversation_ids: ids(&["demo-chat-jonas", "demo-chat-atlas"]),
            emoji: Some(CUSTOM_REACTIONS[1].to_owned()),
        },
        FolderInfo {
            id: TODO_FOLDER.to_owned(),
            name: "To do".to_owned(),
            kind: FolderKind::UserCreated,
            expanded: None,
            sort: FolderSort::Custom,
            unread_only: false,
            conversation_ids: Vec::new(),
            emoji: None,
        },
    ];
    state.bot_apps.insert(BOT_CHAT.to_owned(), vec![bot_app()]);
    state.personal_apps.list = personal_apps();
    state.personal_apps.can_pin = true;
    state
        .directory
        .mark_image_failed("https://images.example.invalid/missing.png");
    let directory = &mut state.directory;
    directory.pinned_channels = ids(&["demo-channel-1-1", "demo-channel-3-2"]);
    directory
        .unread_counts
        .insert("demo-chat-atlas".to_owned(), 5);
    directory
        .unread_counts
        .insert("demo-chat-customer-1".to_owned(), 2);
    directory
        .unread_counts
        .insert("demo-chat-customer-2".to_owned(), 1);
    directory
        .unread_counts
        .insert("demo-chat-allhands".to_owned(), 120);
    directory
        .unread_importance
        .insert(UNREAD_CHAT.to_owned(), MessageImportance::Urgent);
    directory
        .unread_importance
        .insert("demo-chat-customer-1".to_owned(), MessageImportance::High);
    directory.set_avatar(MARA_ID, photo(&MARA));
    directory.set_avatar(PRIYA_ID, photo(&PRIYA));
    directory.set_avatar(TOBIAS_ID, photo(&TOBIAS));
    directory.set_avatar(
        &teams_core::chat_picture_key(RELEASE_PICTURE_URL),
        crate::data::avatar_state_from("image/png", release_picture_png(), false),
    );
    directory.set_avatar(
        &format!("{}{BOT_ID}", store::BOT_MRI_PREFIX),
        crate::data::avatar_state_from("image/png", bot_icon_png(), true),
    );
    for (user_id, kind) in [
        (MARA_ID, PresenceKind::Available),
        (JONAS_ID, PresenceKind::Busy),
        (PRIYA_ID, PresenceKind::Away),
        (TOBIAS_ID, PresenceKind::Offline),
        (LEA_ID, PresenceKind::BusyOutOfOffice),
        (DEMO_USER_ID, PresenceKind::Available),
    ] {
        directory.set_presence(user_id, kind);
    }
    directory.set_activity(JONAS_ID, Some(Activity::InACall));
    directory.set_activity(LEA_ID, Some(Activity::InAConferenceCall));
    let directory_path = image_directory();
    // Every demo session shows the same files, and a test run starts thousands of them.
    static FILES: OnceLock<DemoFiles> = OnceLock::new();
    let files = FILES.get_or_init(|| DemoFiles::write(&directory_path));
    if let Some(path) = &files.staging {
        state.directory.set_image(STAGING_IMAGE_KEY, path);
        state.directory.set_image(LINK_IMAGE_KEY, path);
        state.directory.set_image(CARD_PERSON_URL, path);
        state.directory.set_image(CARD_PAGE_URL, path);
        let picture = teams_core::FileCard {
            name: String::new(),
            kind: teams_core::FileKind::Image,
            content_type: None,
            size: None,
            open_url: DEMO_PICTURE_FILE_URL.to_owned(),
        };
        if let Some(thumbnail) = picture.preview() {
            state.directory.set_image(&thumbnail.url, path);
        }
    }
    if let Some((clip, poster)) = &files.clip {
        state.directory.set_image(DEMO_CLIP_URL, clip);
        state.directory.set_image(DEMO_CLIP_THUMBNAIL_KEY, poster);
    }
    for (percent, path) in &files.poll_bars {
        state.directory.set_image(&poll_bar_url(*percent), path);
    }
    state.keep_emoji_origins(custom_emoji_origins());
    for key in CUSTOM_REACTIONS {
        let emoji = chatsvc::custom_emoji(key).unwrap();
        let name = emoji.object_id.trim_start_matches("demo-");
        state.directory.set_image(
            &emoji.image_url(),
            &directory_path.join(demo_gifs::file_name(name)),
        );
    }
    state.directory.set_image(
        demo_gifs::RECEIVED_GIF_KEY,
        &directory_path.join(demo_gifs::file_name(demo_gifs::RECEIVED_GIF_NAME)),
    );
    state.typing.start(
        "demo-chat-mara",
        MARA_ID,
        "Mara Lindqvist",
        Instant::now(),
        Utc::now(),
    );
    state.collapsed.insert(CUSTOMERS_FOLDER.to_owned());
    state.last_sync = Some(Utc::now());
    state.apply_bot_titles();
    seed_message_actions(state);
}

/// The pictures, clip and GIFs of the demo on the disk.
struct DemoFiles {
    staging: Option<PathBuf>,
    clip: Option<(PathBuf, PathBuf)>,
    poll_bars: Vec<(u32, PathBuf)>,
}

impl DemoFiles {
    fn write(directory: &Path) -> Self {
        let _ = std::fs::create_dir_all(directory);
        let save = |name: String, png: Vec<u8>| {
            let path = directory.join(name);
            std::fs::write(&path, png).ok().map(|()| path)
        };
        let _ = SEARCHABLE_GIFS.set(demo_gifs::generate(directory));
        Self {
            staging: save(
                "staging-dashboard.png".to_owned(),
                encode_rgb(STAGING_SIZE.0, STAGING_SIZE.1, staging_pixel),
            ),
            clip: demo_clip::write(directory),
            poll_bars: POLL_RESULTS
                .iter()
                .filter_map(|(_, _, percent)| {
                    let png = encode_rgb(POLL_BAR_SIZE.0, POLL_BAR_SIZE.1, |column, _| {
                        poll_bar_pixel(column, *percent)
                    });
                    Some((*percent, save(format!("poll-bar-{percent}.png"), png)?))
                })
                .collect(),
        }
    }
}

fn seed_message_actions(state: &mut AppState) {
    state.pins.insert(
        PINNED_CHANNEL.to_owned(),
        vec![PinnedMessage {
            message_id: PINNED_POST.to_owned(),
            pinned_at: Some(at(0, 9, 45)),
            parent_id: None,
        }],
    );
    state.pins.insert(
        RELEASE_CHAT.to_owned(),
        vec![PinnedMessage {
            message_id: PINNED_MESSAGE.to_owned(),
            pinned_at: Some(at(0, 11, 30)),
            parent_id: None,
        }],
    );
    let tabs = ["Release checklist", "Retro board", "Lunch poll"];
    state.chat_tabs.insert(
        RELEASE_CHAT.to_owned(),
        tabs.map(|name| demo_tab(RELEASE_CHAT, name, "app", Some("https://apps.example.com/")))
            .into(),
    );
    state.storyline_policy = teams_core::StorylinePolicy {
        yammer_enabled: true,
        storyline_enabled: true,
        allow_storyline_post: true,
    };
    let ids: Vec<String> = SAVED_MESSAGES.iter().map(|id| (*id).to_owned()).collect();
    let records = state
        .store
        .messages_by_id(RELEASE_CHAT, &ids)
        .unwrap_or_default();
    let saved = SAVED_MESSAGES
        .iter()
        .enumerate()
        .filter_map(|(position, id)| {
            let record = records.get(*id)?;
            Some(SavedMessage {
                conversation_id: record.conversation_id.clone(),
                message_id: record.message_id.clone(),
                root_id: record.message_id.clone(),
                author_id: record.sender_id.clone(),
                author_name: record.sender_name.clone(),
                preview: crate::rows::reply_excerpt(record),
                saved_at: at(position as i64, 15, 20),
                topic: None,
            })
        })
        .collect();
    state.saved.replace(saved);
    if let Some(record) = records.get(REMINDER_MESSAGE) {
        let reminder = store::ReminderRecord {
            conversation_id: record.conversation_id.clone(),
            message_id: record.message_id.clone(),
            root_id: None,
            author_id: record.sender_id.clone(),
            author_name: record.sender_name.clone(),
            preview: crate::rows::reply_excerpt(record),
            remind_at: crate::reminders::ReminderChoice::Tomorrow.at(chrono::Local::now()),
            created_at: at(0, 15, 25),
            notified: false,
        };
        state.reminders.replace(vec![reminder]);
    }
}

/// Two people have read the own messages of a demo group.
pub fn read_by(chat_id: &str) -> Option<crate::rows::ReadBy> {
    let names = ["Mara Lindqvist", "Jonas Ortega"].map(str::to_owned);
    (chat_id == "demo-chat-release").then(|| crate::rows::ReadBy {
        names: names.to_vec(),
        total: 4,
    })
}

pub fn forwarded_message(
    chat: &ChatRecord,
    source: &ForwardSource,
    comment: &str,
    now: DateTime<Utc>,
) -> (ChatRecord, MessageRecord) {
    let comment_html = if comment.is_empty() {
        String::new()
    } else {
        format!("<p>{}</p>", teams_core::escape_html(comment))
    };
    let quotes: String = source
        .messages
        .iter()
        .map(|item| {
            format!(
                "<blockquote itemscope=\"\" itemtype=\"{FORWARD_ITEMTYPE}\" itemid=\"{}\"><strong>{}</strong><p>{}</p></blockquote>",
                teams_core::escape_html(&item.message_id),
                teams_core::escape_html(&item.author),
                teams_core::escape_html(&item.text),
            )
        })
        .collect();
    let preview = source
        .messages
        .first()
        .map(|item| item.text.as_str())
        .unwrap_or_default();
    send_in_chat(chat, preview, &format!("{comment_html}{quotes}"), now)
}

pub fn shared_recap_message(
    chat: &ChatRecord,
    recap: &SharedRecap,
    comment: &str,
    now: DateTime<Utc>,
) -> (ChatRecord, MessageRecord) {
    let title = teams_core::escape_html(&recap.title);
    let body = format!(
        "<p>{}</p><p><a href=\"{}\">{title}</a></p>",
        teams_core::escape_html(comment),
        teams_core::escape_html(&recap.url),
    );
    send_in_chat(chat, &recap.title, &body, now)
}

/// A 38 line config with one very long line, to try a code block that scrolls both ways.
fn tall_code() -> String {
    let mut lines = vec!["# release freeze settings".to_owned()];
    for n in 1..=18 {
        lines.push(format!("[branch.release_{n}]\nfrozen = true"));
    }
    lines.insert(
        10,
        format!("allowed_authors = [{}]", "\"dev@example.com\", ".repeat(14)),
    );
    lines.join("\n")
}

#[allow(clippy::too_many_arguments)]
fn message(
    conversation: &str,
    id: &str,
    reply_to: Option<&str>,
    sender: (&str, &str),
    time: DateTime<Utc>,
    html: &str,
    reactions_json: &str,
    edited: bool,
) -> MessageRecord {
    MessageRecord {
        conversation_id: conversation.to_owned(),
        message_id: id.to_owned(),
        reply_to_id: reply_to.map(str::to_owned),
        sender_id: Some(sender.0.to_owned()),
        sender_name: Some(sender.1.to_owned()),
        sender_application_id: None,
        links_json: "[]".to_owned(),
        created_at: time,
        edited_at: edited.then_some(time + Duration::minutes(2)),
        deleted: false,
        body_html: html.to_owned(),
        attachments_json: "[]".to_owned(),
        reactions_json: reactions_json.to_owned(),
        mentions_json: "[]".to_owned(),
        subject: None,
        call_event_json: None,
        importance: Default::default(),
        shared_in_main: false,
    }
}

pub fn roster_record(
    conversation: &str,
    id: &str,
    time: DateTime<Utc>,
    event: &teams_core::roster_event::RosterEvent,
) -> MessageRecord {
    MessageRecord {
        conversation_id: conversation.to_owned(),
        message_id: id.to_owned(),
        created_at: time,
        links_json: "[]".to_owned(),
        attachments_json: "[]".to_owned(),
        reactions_json: "[]".to_owned(),
        mentions_json: "[]".to_owned(),
        call_event_json: Some(event.to_json()),
        ..MessageRecord::default()
    }
}

fn call_record(
    conversation: &str,
    id: &str,
    time: DateTime<Utc>,
    event: CallEvent,
) -> MessageRecord {
    MessageRecord {
        conversation_id: conversation.to_owned(),
        message_id: id.to_owned(),
        created_at: time,
        links_json: "[]".to_owned(),
        attachments_json: "[]".to_owned(),
        reactions_json: "[]".to_owned(),
        mentions_json: "[]".to_owned(),
        call_event_json: Some(event.to_json()),
        ..MessageRecord::default()
    }
}

fn call_event(
    phase: CallPhase,
    call_id: &str,
    initiator: (&str, &str),
    duration_seconds: Option<u64>,
    participant_ids: &[&str],
) -> CallEvent {
    CallEvent {
        phase,
        call_type: CallType::Call,
        call_id: call_id.to_owned(),
        duration_seconds,
        initiator_id: Some(initiator.0.to_owned()),
        initiator_name: Some(initiator.1.to_owned()),
        participant_ids: participant_ids.iter().map(|id| (*id).to_owned()).collect(),
        participant_names: Vec::new(),
        recording: None,
        huddle: false,
    }
}

fn call_messages() -> Vec<MessageRecord> {
    let mara = (MARA_ID, "Mara Lindqvist");
    let me = (DEMO_USER_ID, DEMO_USER_NAME);
    let jonas = (JONAS_ID, "Jonas Ortega");
    let both = [DEMO_USER_ID, MARA_ID];
    vec![
        call_record(
            "demo-chat-mara",
            "call-1-started",
            at(0, 12, 4),
            call_event(CallPhase::Started, "demo-call-1", me, None, &[]),
        ),
        call_record(
            "demo-chat-mara",
            "call-1-ended",
            at(0, 12, 16),
            call_event(CallPhase::Ended, "demo-call-1", me, Some(723), &both),
        ),
        call_record(
            "demo-chat-mara",
            "call-2-started",
            at(0, 13, 9),
            call_event(CallPhase::Started, "demo-call-2", mara, None, &[]),
        ),
        call_record(
            "demo-chat-mara",
            "call-2-ended",
            at(0, 13, 10),
            call_event(CallPhase::Ended, "demo-call-2", mara, Some(60), &[MARA_ID]),
        ),
        call_record(
            "demo-chat-meeting-standup",
            "call-3-started",
            at(0, 9, 50),
            CallEvent {
                call_type: CallType::Meeting,
                ..call_event(CallPhase::Started, "demo-call-3", jonas, None, &[])
            },
        ),
    ]
}

fn with_importance(mut record: MessageRecord, importance: MessageImportance) -> MessageRecord {
    record.importance = importance;
    record
}

fn with_subject(mut record: MessageRecord, subject: &str) -> MessageRecord {
    record.subject = Some(subject.to_owned());
    record
}

/// `record` mentions the demo user in its first `<at>`.
fn mentioning_me(mut record: MessageRecord) -> MessageRecord {
    record.mentions_json =
        serde_json::json!([{ "user_id": DEMO_USER_ID, "name": DEMO_USER_NAME, "id": 0 }])
            .to_string();
    record
}

/// A Graph forward of a Teams video clip, as Teams sends a forwarded phone recording.
fn forwarded_clip_attachments(message_id: &str, sender_id: &str) -> String {
    let content = serde_json::json!({
        "originalMessageId": message_id,
        "originalMessageContent": format!(
            r#"<p><video src="{DEMO_CLIP_URL}" itemscope="" itemtype="http://schema.skype.com/AMSVideo" width="720" height="1280" data-duration="PT3S" alt="Media"></video></p>"#
        ),
        "originalMessageSender": {"user": {"id": sender_id, "displayName": null}},
    });
    serde_json::json!([{
        "content_type": "forwardedMessageReference",
        "id": message_id,
        "content": content.to_string(),
    }])
    .to_string()
}

pub const LOOP_URL: &str =
    "https://contoso-my.sharepoint.com/:fl:/g/personal/priya_contoso_com/Actions.loop";
/// The Loop component of the standup, as Graph exports one.
pub const LOOP_HTML: &str = r#"<html><body>
<h1>Actions from the standup</h1>
<ul><li><input type="checkbox" checked="true"><label>Ask the network team about the proxy</label></li><li><input type="checkbox"><label>Move the demo to Thursday</label></li></ul>
<table><thead><tr><td>Task</td><td>Who</td><td>Until</td></tr></thead><tbody>
<tr><td>Update the runbook</td><td><a href="mailto:priya.nair@example.com">Priya Nair</a></td><td>Friday</td></tr>
<tr><td>Check the alerts</td><td>Jonas Ortega</td><td>Monday</td></tr>
</tbody></table>
</body></html>"#;

fn with_attachments(mut record: MessageRecord, attachments_json: &str) -> MessageRecord {
    record.attachments_json = attachments_json.to_owned();
    record
}

fn with_links(mut record: MessageRecord, links_json: String) -> MessageRecord {
    record.links_json = links_json;
    record
}

pub fn link_preview(url: &str) -> Option<LinkPreview> {
    Some(LinkPreview {
        url: url.to_owned(),
        title: Some("Release checklist Q4".to_owned()),
        description: Some(
            "Everything that has to be green before the release candidate goes out on Friday."
                .to_owned(),
        ),
        image_url: Some(LINK_IMAGE_KEY.to_owned()),
        image_width: Some(LINK_IMAGE_SIZE.0),
        image_height: Some(LINK_IMAGE_SIZE.1),
    })
}

fn bot_messages() -> Vec<MessageRecord> {
    let card = serde_json::json!({
        "type": "AdaptiveCard",
        "body": [
            {"type": "ColumnSet", "columns": [
                {"type": "Column", "width": "auto", "verticalContentAlignment": "center", "items": [
                    {"type": "Image", "url": CARD_PERSON_URL, "size": "small", "style": "person", "height": "32px"}
                ]},
                {"type": "Column", "width": "stretch", "verticalContentAlignment": "center", "items": [
                    {"type": "TextBlock", "size": "medium", "weight": "bolder", "wrap": true, "text": "Mara Lindqvist edited your page"}
                ]}
            ]},
            {"type": "ColumnSet", "separator": true, "columns": [
                {"type": "Column", "width": "auto", "items": [
                    {"type": "Image", "url": CARD_PAGE_URL, "width": "24px", "height": "24px"}
                ]},
                {"type": "Column", "width": "stretch", "items": [
                    {"type": "TextBlock", "weight": "bolder", "wrap": true, "text": "[**Release Checklist Q4**](https://example.com/wiki/release-checklist) in [**Platform**](https://example.com/wiki/platform)"},
                    {"type": "TextBlock", "spacing": "small", "isSubtle": true, "wrap": true, "text": "Owned by: Dana Demo"}
                ]}
            ]},
            {"type": "TextBlock", "id": "owner-note", "isVisible": false, "isSubtle": true, "wrap": true, "text": "Owner notes are only shown on request."},
            {"type": "ActionSet", "actions": [
                {"type": "Action.OpenUrl", "title": "View page", "url": "https://example.com/wiki/release-checklist"},
                {"type": "Action.OpenUrl", "title": "View changes", "url": "https://example.com/wiki/release-checklist/changes"},
                {"type": "Action.Submit", "title": "Watch page", "data": {"action": "watch"}},
                {"type": "Action.Submit", "title": "Stop watching", "data": {"action": "unwatch"}},
                {"type": "Action.Submit", "title": "Settings", "data": {"msteams": {"type": "task/fetch"}}},
                {"type": "Action.Submit", "title": "Open page", "data": {"msteams": {"type": "task/fetch"}, "dialog": "page"}},
                {"type": "Action.ToggleVisibility", "title": "Owner notes", "targetElements": ["owner-note"]},
                {"type": "Action.ShowCard", "title": "Details", "card": {"body": [
                    {"type": "TextBlock", "wrap": true, "text": "Last edited by **Mara Lindqvist** on Tuesday."}
                ]}}
            ]}
        ]
    });
    let mut messages = vec![
        bot_card_message("b1", at(0, 13, 45), &card),
        bot_card_message("b2", at(0, 13, 52), &input_card()),
        bot_card_message(
            "b3",
            at(0, 13, 58),
            &crate::demo_input_cards::all_inputs_card(),
        ),
    ];
    messages.extend(
        crate::demo_cards::behaviour_cards()
            .iter()
            .zip(0u32..)
            .map(|(card, index)| bot_card_message(&format!("g{index}"), at(0, 14, index), card)),
    );
    messages.extend(crate::demo_chart_cards::cards().iter().zip(0..).map(
        |(chart_card, minute)| {
            bot_card_message(&format!("c{minute}"), at(0, 15, minute), chart_card)
        },
    ));
    messages.push(bot_card_message("p1", at(0, 15, 50), &poll_result_card()));
    let mut webhook = bot_card_message("w1", at(0, 16, 0), &connector_card());
    webhook.attachments_json = webhook.attachments_json.replace(
        "application/vnd.microsoft.card.adaptive",
        "application/vnd.microsoft.teams.card.o365connector",
    );
    messages.push(webhook);
    let mut extension = bot_card_message(
        "extension",
        at(0, 16, 5),
        &serde_json::json!({
            "type": "AdaptiveCard",
            "body": [
                {"type": "TextBlock", "weight": "bolder", "text": "Release checklist shared from Wiki"},
                {"type": "TextBlock", "wrap": true, "text": "This card was posted through a message extension."}
            ]
        }),
    );
    extension.sender_id = Some(PRIYA_ID.to_owned());
    extension.sender_name = Some("Priya Nair".to_owned());
    extension.sender_application_id = None;
    let mut attachments: serde_json::Value =
        serde_json::from_str(&extension.attachments_json).unwrap();
    attachments[0]["teams_app_id"] = serde_json::json!("demo-app-wiki");
    extension.attachments_json = attachments.to_string();
    messages.push(extension);
    messages.push(bot_card_message(
        "unavailable-image",
        at(0, 16, 6),
        &serde_json::json!({
            "type": "AdaptiveCard",
            "body": [
                {"type": "TextBlock", "weight": "bolder", "text": "Release preview"},
                {"type": "Image", "url": "https://images.example.invalid/missing.png", "width": "300px", "height": "60px", "altText": "Unavailable release preview"}
            ]
        }),
    ));
    messages.push(bot_card_message(
        "full-width",
        at(0, 16, 7),
        &full_width_card(),
    ));
    messages.push(bot_answer());
    if std::env::var_os("TEAMS_DEMO_POLICY_MARKS").is_some() {
        messages.extend(marked_messages());
    }
    messages
}

/// `TEAMS_DEMO_SUGGESTED_REPLIES`: Teams suggests answers in every chat.
pub(crate) fn suggested_replies(
    store: &Store,
    chat_id: &str,
) -> Option<teams_core::SuggestedReplies> {
    std::env::var_os("TEAMS_DEMO_SUGGESTED_REPLIES")?;
    let newest = store.messages(chat_id, None, 1).ok()?.pop()?;
    Some(suggested_answers(&newest.message_id))
}

/// Three answers and a file, as Teams keeps them with the chat.
pub fn suggested_answers(message_id: &str) -> teams_core::SuggestedReplies {
    let now = Utc::now().to_rfc3339();
    let action = |kind: &str, title: &str| {
        serde_json::json!({"type": "imBack", "title": title, "value": title, "channelData": {
            "id": title, "utcTime": now, "type": kind, "targetMessageId": message_id,
        }})
    };
    let actions = [
        action("file_sharing", "File"),
        action("reply", "Yes, that works for me"),
        action("reply", "I will have a look"),
        action("reply", "Thanks!"),
    ];
    let activity = serde_json::json!({
        "type": "suggestion",
        "from": {"id": "28:30005246-e706-444f-ba61-8647ef09db75", "name": "Cortana"},
        "timestamp": now,
        "replyToId": message_id,
        "suggestedActions": {"actions": actions},
    });
    let kept = serde_json::json!({ "suggestedActivities": [activity] });
    teams_core::SuggestedReplies::parse(&kept.to_string())
}

/// `TEAMS_DEMO_SEND_SUGGESTION`: the other person works tomorrow, not today.
pub(crate) fn send_suggestion() -> Option<teams_core::SendSuggestion> {
    std::env::var_os("TEAMS_DEMO_SEND_SUGGESTION")?;
    let tomorrow = Utc::now().date_naive().succ_opt()?;
    Some(teams_core::SendSuggestion {
        hours: graph::MailboxWorkingHours {
            days: vec![chrono::Datelike::weekday(&tomorrow)],
            start: chrono::NaiveTime::from_hms_opt(7, 0, 0)?,
            end: chrono::NaiveTime::from_hms_opt(16, 0, 0)?,
            time_zone: Some("UTC".to_owned()),
            locale: None,
        },
        quiet_until: None,
    })
}

/// A card asking for the full width as Teams documents it, with a stretched bar across it.
fn full_width_card() -> serde_json::Value {
    let (option, _, percent) = POLL_RESULTS[0];
    serde_json::json!({
        "type": "AdaptiveCard",
        "msteams": {"width": "Full"},
        "body": [
            {"type": "TextBlock", "weight": "bolder", "text": "Weekly digest"},
            {"type": "TextBlock", "wrap": true, "isSubtle": true, "text": format!("Full width card. Most votes: {option}, {percent}%.")},
            {"type": "Image", "url": poll_bar_url(percent), "size": "stretch", "spacing": "small", "altText": format!("{percent}%")}
        ]
    })
}

/// A Forms-style poll result: per option its name, the votes and a stretched percentage bar image without a height.
fn poll_result_card() -> serde_json::Value {
    let options: Vec<serde_json::Value> = POLL_RESULTS
        .iter()
        .map(|(option, votes, percent)| {
            serde_json::json!({"type": "Container", "spacing": "medium", "items": [
                {"type": "ColumnSet", "columns": [
                    {"type": "Column", "width": "stretch", "items": [
                        {"type": "TextBlock", "wrap": true, "text": option}
                    ]},
                    {"type": "Column", "width": "auto", "items": [
                        {"type": "TextBlock", "isSubtle": true, "text": format!("{votes} ({percent}%)")}
                    ]}
                ]},
                {"type": "Image", "url": poll_bar_url(*percent), "size": "stretch", "spacing": "small", "altText": format!("{percent}%")}
            ]})
        })
        .collect();
    serde_json::json!({
        "type": "AdaptiveCard",
        "body": [
            {"type": "TextBlock", "size": "medium", "weight": "bolder", "wrap": true, "text": "Which day suits the team offsite?"},
            {"type": "TextBlock", "isSubtle": true, "spacing": "none", "text": "10 responses \u{b7} Results are visible to everyone"},
            {"type": "Container", "items": options}
        ]
    })
}

fn poll_bar_url(percent: u32) -> String {
    format!(
        "https://eu-prod.asyncgw.teams.microsoft.com/urlp/v1/url/content?url=https%3A%2F%2Fforms.example.com%2Fimages%2Fpercentagebar{percent}.png&v=1"
    )
}

fn poll_bar_pixel(column: usize, percent: u32) -> [u8; 3] {
    if column * 100 < POLL_BAR_SIZE.0 * percent as usize {
        POLL_BAR_FILL
    } else {
        POLL_BAR_TRACK
    }
}

fn connector_card() -> serde_json::Value {
    serde_json::json!({
        "@type": "MessageCard",
        "summary": "Build failed",
        "title": "Pipeline main",
        "sections": [{
            "activityTitle": "Build 128 failed",
            "activitySubtitle": "on agent 3",
            "facts": [{"name": "Branch", "value": "main"}, {"name": "Duration", "value": "4 min"}],
            "text": "See the log for details."
        }],
        "potentialAction": [{
            "@type": "OpenUri",
            "name": "Open log",
            "targets": [{"os": "default", "uri": "https://example.com/ci/128"}]
        }]
    })
}

/// Messages that a rule of the organization blocked or warns about, for a look at them.
fn marked_messages() -> Vec<MessageRecord> {
    let all = [
        (PolicyRule::Organization, true),
        (PolicyRule::FileType, true),
        (PolicyRule::HarmfulLink, false),
        (PolicyRule::Phishing, false),
    ];
    let senders = [(PRIYA_ID, "Priya Nair"), (DEMO_USER_ID, DEMO_USER_NAME)];
    let mut minute = 30;
    let mut messages = Vec::new();
    for sender in senders {
        for (rule, blocked) in all {
            let mark = PolicyMark {
                rule,
                blocked,
                reported: false,
                has_case: rule == PolicyRule::Organization,
            };
            let attachments = serde_json::json!([{
                "content_type": POLICY_MARK_TYPE,
                "name": null,
                "url": null,
                "text": null,
                "content": serde_json::to_string(&mark).unwrap(),
            }]);
            messages.push(with_attachments(
                message(
                    BOT_CHAT,
                    &format!("marked-{minute}"),
                    None,
                    sender,
                    at(0, 16, minute),
                    "<p>Please look at the list before Friday.</p>",
                    "[]",
                    false,
                ),
                &attachments.to_string(),
            ));
            minute += 1;
        }
    }
    messages
}

/// An answer with the label, the sensitivity and the sources that Teams shows for AI.
fn bot_answer() -> MessageRecord {
    const ID: &str = "answer";
    let source = |number: u32| {
        format!("<a href=\"{CITATION_LINK_PREFIX}{BOT_CHAT}|{ID}|{number}\">[{number}]</a>")
    };
    let notes = BotNotes {
        ai: true,
        only_me: true,
        sensitivity: Some(BotSensitivity {
            title: "Confidential".to_owned(),
            description: Some("Only for people at Contoso".to_owned()),
        }),
        citations: vec![
            Citation {
                number: 1,
                title: "Release handbook".to_owned(),
                excerpt: Some(
                    "The code freeze starts two weeks before a release. Only fixes for blockers go in after that."
                        .to_owned(),
                ),
                link: Some("https://contoso.sharepoint.com/release-handbook".to_owned()),
            },
            Citation {
                number: 2,
                title: "Notes of the release meeting".to_owned(),
                excerpt: None,
                link: None,
            },
        ],
        replies: ["Remind me on Wednesday", "Show the open changes"]
            .map(|text| SuggestedReply {
                title: text.to_owned(),
                text: text.to_owned(),
            })
            .into(),
        replies_for: None,
        feedback: Some(FeedbackForm::Teams),
    };
    let attachments = serde_json::json!([{
        "content_type": BOT_NOTES_TYPE,
        "name": null,
        "url": null,
        "text": null,
        "content": serde_json::to_string(&notes).unwrap(),
    }]);
    let mut record = with_attachments(
        message(
            BOT_CHAT,
            ID,
            None,
            ("", BOT_NAME),
            at(0, 16, 20),
            &format!(
                "<p>The code freeze starts two weeks before the release {}. The next one is on Thursday {}.</p>",
                source(1),
                source(2)
            ),
            "[]",
            false,
        ),
        &attachments.to_string(),
    );
    record.sender_id = None;
    record.sender_application_id = Some(BOT_ID.to_owned());
    record
}

fn bot_card_message(id: &str, time: DateTime<Utc>, card: &serde_json::Value) -> MessageRecord {
    let attachments = serde_json::json!([{
        "content_type": "application/vnd.microsoft.card.adaptive",
        "name": null,
        "url": null,
        "text": null,
        "content": card.to_string()
    }]);
    let mut record = with_attachments(
        message(
            BOT_CHAT,
            id,
            None,
            ("", BOT_NAME),
            time,
            &format!("<attachment id=\"{id}\"></attachment>"),
            "[]",
            false,
        ),
        &attachments.to_string(),
    );
    record.sender_id = None;
    record.sender_application_id = Some(BOT_ID.to_owned());
    record
}

fn input_card() -> serde_json::Value {
    serde_json::json!({
        "type": "AdaptiveCard",
        "body": [
            {"type": "TextBlock", "size": "medium", "weight": "bolder", "text": "Release request"},
            {"type": "Input.Text", "id": "title", "label": "Title", "placeholder": "Short summary", "isRequired": true, "errorMessage": "Give the release a title"},
            {"type": "Input.Text", "id": "notes", "label": "Notes", "placeholder": "Anything the reviewers should know", "isMultiline": true},
            {"type": "Input.Text", "id": "token", "label": "Access code", "style": "Password", "regex": "^\\d{4}$", "errorMessage": "Enter four digits"},
            {"type": "ColumnSet", "columns": [
                {"type": "Column", "width": "stretch", "items": [
                    {"type": "Input.Number", "id": "count", "label": "Servers", "placeholder": "1-20", "min": 1, "max": 20, "value": 4}
                ]},
                {"type": "Column", "width": "stretch", "items": [
                    {"type": "Input.Date", "id": "day", "label": "Release day", "value": "2026-11-02"}
                ]},
                {"type": "Column", "width": "stretch", "items": [
                    {"type": "Input.Time", "id": "hour", "label": "Start time", "value": "09:30"}
                ]}
            ]},
            {"type": "Input.ChoiceSet", "id": "channel", "label": "Channel", "placeholder": "Pick a channel", "isRequired": true, "choices": [
                {"title": "Stable", "value": "stable"}, {"title": "Beta", "value": "beta"}, {"title": "Nightly", "value": "nightly"}
            ]},
            {"type": "Input.ChoiceSet", "id": "region", "label": "Region", "style": "expanded", "value": "eu", "choices": [
                {"title": "Europe", "value": "eu"}, {"title": "North America", "value": "na"}
            ]},
            {"type": "Input.ChoiceSet", "id": "checks", "label": "Checks", "style": "expanded", "isMultiSelect": true, "value": "lint", "choices": [
                {"title": "Lint", "value": "lint"}, {"title": "Unit tests", "value": "unit"}, {"title": "Smoke tests", "value": "smoke"}
            ]},
            {"type": "Input.Toggle", "id": "notify", "title": "Notify the team", "value": "yes", "valueOn": "yes", "valueOff": "no"}
        ],
        "actions": [
            {"type": "Action.Submit", "title": "Request release", "data": {"action": "release"}},
            {"type": "Action.Submit", "title": "Cancel", "associatedInputs": "none", "data": {"action": "cancel"}}
        ]
    })
}

pub fn workflow_templates() -> teams_core::WorkflowTemplates {
    let named = |titles: &[&str]| -> Vec<teams_core::WorkflowTemplate> {
        let template = |title: &&str| teams_core::WorkflowTemplate {
            id: (*title).to_owned(),
            title: (*title).to_owned(),
            icons: Vec::new(),
            page_url: "https://example.com/workflow".to_owned(),
        };
        titles.iter().map(template).collect()
    };
    let notify = [
        "Notify when a new file is added",
        "Notify when a task is completed",
        "Post a message when a form is answered",
    ];
    let digest = ["Post a list of open tasks every morning"];
    let more = ["Send a reminder for this meeting", "Start an approval"];
    teams_core::WorkflowTemplates {
        notify: named(&notify),
        digest: named(&digest),
        all: named(&[&more[..], &notify, &digest].concat()),
    }
}

fn bot_app() -> ChatApp {
    ChatApp {
        app_id: "demo-app-wiki".to_owned(),
        name: BOT_APP_NAME.to_owned(),
        short_description: Some("Finds and updates wiki pages from the chat.".to_owned()),
        bot_ids: vec![BOT_ID.to_owned()],
        icon_url: None,
        accent_color: None,
        web_application_resource: None,
        // The demo page dialog shows example.com.
        valid_domains: vec!["example.com".to_owned()],
        tabs: Vec::new(),
        commands: Vec::new(),
    }
}

fn personal_apps() -> Vec<teams_core::BarApp> {
    let page = |id: &str, name: &str| ChatApp {
        app_id: id.to_owned(),
        name: name.to_owned(),
        short_description: None,
        bot_ids: Vec::new(),
        tabs: vec![teams_core::AppTab {
            entity_id: "home".to_owned(),
            content_url: "https://example.com/".to_owned(),
            scopes: vec!["personal".to_owned()],
        }],
        ..bot_app()
    };
    let in_bar = |app: ChatApp, after: Option<&'static str>| teams_core::BarApp {
        app,
        outline_url: None,
        pinned: after.is_some(),
        after,
    };
    vec![
        in_bar(page("demo-app-tasks", "Task Board"), Some("teams")),
        in_bar(page("demo-app-expenses", "Expenses"), None),
        in_bar(page("demo-app-learning", "Learning Paths"), None),
        in_bar(page("demo-app-rooms", "Meeting Room Finder"), None),
        in_bar(bot_app(), None),
    ]
}

/// The apps of the demo meeting.
pub fn meeting_apps() -> Vec<teams_core::MeetingApp> {
    let app = |id: &str, name: &str| teams_core::MeetingApp {
        id: id.to_owned(),
        name: name.to_owned(),
        app: ChatApp {
            app_id: id.to_owned(),
            name: name.to_owned(),
            ..bot_app()
        },
        page: teams_core::AppTab {
            entity_id: "panel".to_owned(),
            content_url: "https://example.com/".to_owned(),
            scopes: Vec::new(),
        },
        goes_on_stage: id == "demo-app-polls",
        to_add: None,
    };
    vec![
        app("demo-app-polls", "Polls"),
        app("demo-app-agenda", "Agenda"),
    ]
}

pub fn meeting_offers() -> Vec<teams_core::OfferedApp> {
    let names = ["Quiz", "Retro board", "Workshop timer"];
    let offer = |(at, name): (usize, &str)| teams_core::OfferedApp {
        is_mine: at == 0,
        found: teams_core::TabApp {
            app: ChatApp {
                app_id: format!("demo-app-offer-{at}"),
                name: name.to_owned(),
                short_description: Some("Sample app for meetings".to_owned()),
                ..bot_app()
            },
            setup_url: "https://example.com/".to_owned(),
            to_add: Some(serde_json::json!({})),
        },
    };
    names.into_iter().enumerate().map(offer).collect()
}

pub fn tab_apps() -> Vec<teams_core::TabApp> {
    let apps = meeting_apps().into_iter();
    apps.map(|found| teams_core::TabApp {
        setup_url: "https://example.com/".to_owned(),
        to_add: (found.id == "demo-app-agenda").then(|| serde_json::json!({"id": found.id})),
        app: found.app,
    })
    .collect()
}

pub async fn card_answer(task: CardTask) -> CardAnswer {
    tokio::time::sleep(CARD_ANSWER_DELAY).await;
    let data = match task {
        CardTask::Feedback(..) => return Ok((CardActionOutcome::Sent, None)),
        CardTask::Command(run, step) => {
            let outcome = crate::demo_apps::answer(step).await?.into();
            return Ok((outcome, Some(run.recipient())));
        }
        CardTask::FeedbackForm(_) => return Err("Not supported".to_owned()),
        CardTask::Submit(_) => {
            return Ok((
                CardActionOutcome::Message("Settings saved".into()),
                Some((bot_app(), BOT_ID.to_owned())),
            ));
        }
        CardTask::Action(action) => match action.invoke_payload() {
            Some(payload) => payload.value,
            None => return Err("Not supported".to_owned()),
        },
    };
    let outcome = if data.pointer("/data/dialog").and_then(|kind| kind.as_str()) == Some("page") {
        CardActionOutcome::Dialog(page_dialog())
    } else if data.pointer("/data/type").and_then(|kind| kind.as_str()) == Some("task/fetch") {
        CardActionOutcome::Dialog(TaskDialog {
            title: None,
            width: chatsvc::DialogLength::Pixels(520),
            height: chatsvc::DialogLength::Pixels(300),
            kind: TaskDialogKind::Card(settings_card().to_string()),
        })
    } else if data.get("action").and_then(|action| action.as_str()) == Some("unwatch") {
        CardActionOutcome::Failed("The app answered 500: demo failure".into())
    } else {
        CardActionOutcome::Sent
    };
    Ok((outcome, Some((bot_app(), BOT_ID.to_owned()))))
}

pub async fn refresh_answer() -> CardAnswer {
    tokio::time::sleep(CARD_ANSWER_DELAY).await;
    Ok((
        CardActionOutcome::ReplaceCard(crate::demo_cards::refreshed_card().to_string()),
        Some((bot_app(), BOT_ID.to_owned())),
    ))
}

/// A dialog with the app's web page, drawn in the main window on Windows.
fn page_dialog() -> TaskDialog {
    TaskDialog {
        title: Some("Release checklist".to_owned()),
        width: chatsvc::DialogLength::Large,
        height: chatsvc::DialogLength::Large,
        kind: TaskDialogKind::Url {
            url: "https://example.com/".to_owned(),
            fallback_url: "https://example.com/".to_owned(),
        },
    }
}

fn settings_card() -> serde_json::Value {
    serde_json::json!({
        "type": "AdaptiveCard",
        "body": [
            {"type": "TextBlock", "weight": "bolder", "text": "Notification settings"},
            {"type": "TextBlock", "wrap": true, "isSubtle": true, "text": "Choose how the bot tells you about page changes."},
            {"type": "Input.ChoiceSet", "id": "frequency", "label": "Frequency", "style": "expanded", "value": "daily", "choices": [
                {"title": "Immediately", "value": "now"}, {"title": "Daily digest", "value": "daily"}
            ]},
            {"type": "Input.Toggle", "id": "mentions", "title": "Only when I am mentioned", "value": "false"}
        ],
        "actions": [
            {"type": "Action.Submit", "title": "Save", "data": {"save": true}}
        ]
    })
}

pub const DEMO_TENANT_ID: &str = "demo-tenant";
const DEMO_MEETING_LINK: &str = "https://teams.microsoft.com/l/meetup-join/19%3ameeting_ZGVtbw%40thread.v2/0?context=%7b%22Tid%22%3a%22demo-tenant%22%2c%22Oid%22%3a%22demo-mara%22%7d";

fn meeting_link_messages() -> Vec<MessageRecord> {
    let mara = (MARA_ID, "Mara Lindqvist");
    vec![message(
        "demo-chat-mara",
        "ml1",
        None,
        mara,
        at(0, 13, 38),
        &format!(
            "<p>Let's sync live, here is the meeting: <a href=\"{DEMO_MEETING_LINK}\">Join the Teams meeting</a></p>"
        ),
        "[]",
        false,
    )]
}

fn standup_messages() -> Vec<MessageRecord> {
    let jonas = (JONAS_ID, "Jonas Ortega");
    let priya = (PRIYA_ID, "Priya Nair");
    vec![
        with_attachments(
            message(
                "demo-chat-meeting-standup",
                "su1",
                None,
                priya,
                at(0, 9, 30),
                "<p>Notes from today.</p>",
                "[]",
                false,
            ),
            r#"[{"content_type":"reference","name":"Standup-notes.docx","url":"https://example.com/files/standup-notes.docx","text":null,"size":38900},{"content_type":"application/vnd.microsoft.card.fluidEmbedCard","name":null,"url":null,"text":null,"size":null,"content":"{\"componentUrl\":\"https://contoso-my.sharepoint.com/:fl:/g/personal/priya_contoso_com/Actions.loop\"}"}]"#,
        ),
        with_attachments(
            message(
                "demo-chat-meeting-standup",
                "su1v",
                None,
                priya,
                at(0, 9, 32),
                "",
                "[]",
                false,
            ),
            r#"[{"content_type":"application/vnd.microsoft.card.audio","name":null,"url":null,"text":null,"content":"{\"duration\":\"PT6S\",\"media\":[{\"url\":\"https://eu-api.asm.skype.com/v1/objects/0-weu-d1-demo/views/audio\"}]}"}]"#,
        ),
        with_attachments(
            message(
                "demo-chat-meeting-standup",
                "su2",
                None,
                jonas,
                at(0, 9, 45),
                "<p>Recording is available</p>",
                "[]",
                false,
            ),
            r#"[{"content_type":"reference","name":"Standup-recording.mp4","url":"https://contoso-my.sharepoint.com/personal/jonas_contoso_com/Documents/Recordings/Standup-recording.mp4","text":null,"size":18400000}]"#,
        ),
        with_links(
            message(
                "demo-chat-meeting-standup",
                "su3",
                None,
                jonas,
                at(0, 9, 50),
                "<p><a href=\"https://example.com/checklist\">https://example.com/checklist</a></p>",
                "[]",
                false,
            ),
            link_preview("https://example.com/checklist")
                .map(|preview| preview.links_json())
                .unwrap_or_default(),
        ),
        message(
            "demo-chat-meeting-standup",
            "su3a",
            None,
            priya,
            at(0, 9, 51),
            "<p>Slides: <a href=\"https://contoso.sharepoint.com/sites/demo/Standup-slides.pptx\">Standup slides</a></p>",
            "[]",
            false,
        ),
        message(
            "demo-chat-meeting-standup",
            "su4",
            None,
            priya,
            at(0, 9, 52),
            "<p>I will quickly fix the comments and then push the final version before the review starts.</p>",
            "[]",
            false,
        ),
    ]
}

fn notes_messages() -> Vec<MessageRecord> {
    vec![message(
        NOTES_CHAT_ID,
        "n1",
        None,
        (DEMO_USER_ID, DEMO_USER_NAME),
        at(0, 8, 20),
        "<p>Release notes draft</p>",
        "[]",
        false,
    )]
}

fn priority_messages() -> Vec<MessageRecord> {
    let priya = (PRIYA_ID, "Priya Nair");
    let me = (DEMO_USER_ID, DEMO_USER_NAME);
    vec![
        message(
            PRIORITY_CHAT,
            "p1",
            None,
            me,
            at(0, 10, 40),
            "<p>Have you seen the error on staging yet?</p>",
            "[]",
            false,
        ),
        message(
            PRIORITY_CHAT,
            "p2",
            None,
            priya,
            at(0, 10, 47),
            &format!(
                "<p>Yes, here is the screenshot:</p><img src=\"{PENDING_IMAGE_KEY}\" width=\"1280\" height=\"720\">"
            ),
            "[]",
            false,
        ),
    ]
    .into_iter()
    .map(|record| match record.message_id.as_str() {
        "p2" => with_importance(record, MessageImportance::High),
        _ => record,
    })
    .collect()
}

fn reaction(kind: &str, users: &[(&str, &str, DateTime<Utc>)]) -> Vec<serde_json::Value> {
    users
        .iter()
        .map(|(user_id, user_name, created_at)| {
            serde_json::json!({
                "reaction_type": kind,
                "user_id": user_id,
                "user_name": user_name,
                "created_at": created_at,
            })
        })
        .collect()
}

fn reactions_json(groups: Vec<Vec<serde_json::Value>>) -> String {
    serde_json::Value::Array(groups.into_iter().flatten().collect()).to_string()
}

fn release_messages() -> Vec<MessageRecord> {
    let chat = RELEASE_CHAT;
    let mara = (MARA_ID, "Mara Lindqvist");
    let jonas = (JONAS_ID, "Jonas Ortega");
    let me = (DEMO_USER_ID, DEMO_USER_NAME);
    let jonas_name = "Jonas Ortega";
    let priya_name = "Priya Nair";
    let lea_name = "Lea Schneider";
    let mara_name = "Mara Lindqvist";
    let tobias_name = "Tobias Klein";
    let likes = reactions_json(vec![reaction(
        "like",
        &[
            (JONAS_ID, jonas_name, at(1, 16, 30)),
            (PRIYA_ID, priya_name, at(1, 17, 2)),
            (LEA_ID, lea_name, at(0, 8, 15)),
        ],
    )]);
    let hearts = reactions_json(vec![reaction(
        "heart",
        &[
            (DEMO_USER_ID, DEMO_USER_NAME, at(0, 10, 35)),
            (JONAS_ID, jonas_name, at(0, 10, 33)),
        ],
    )]);
    let party = reactions_json(vec![reaction(
        CUSTOM_REACTIONS[1],
        &[
            (MARA_ID, mara_name, at(0, 9, 10)),
            (PRIYA_ID, priya_name, at(0, 13, 20)),
        ],
    )]);
    let many = reactions_json(vec![
        reaction(
            "like",
            &[
                (MARA_ID, mara_name, at(0, 13, 37)),
                (JONAS_ID, jonas_name, at(0, 13, 38)),
                (PRIYA_ID, priya_name, at(0, 13, 40)),
                (LEA_ID, lea_name, at(0, 13, 45)),
                (TOBIAS_ID, tobias_name, at(0, 13, 50)),
            ],
        ),
        reaction(
            "heart",
            &[
                (LEA_ID, lea_name, at(0, 13, 46)),
                (TOBIAS_ID, tobias_name, at(0, 13, 51)),
            ],
        ),
        reaction("\u{1F389}", &[(MARA_ID, mara_name, at(0, 13, 39))]),
    ]);
    vec![
        message(
            chat,
            "m1",
            None,
            mara,
            at(1, 16, 20),
            "<p>Release candidate is on staging. Can someone run the regression suite?</p>",
            "[]",
            false,
        ),
        message(
            chat,
            "m2",
            None,
            mara,
            at(1, 16, 22),
            "<p>Checklist lives in <a href=\"https://example.com/checklist\">release checklist</a>.</p>",
            &likes,
            false,
        ),
        with_links(
            message(
                chat,
                "m2a",
                None,
                mara,
                at(1, 16, 23),
                "<p><a href=\"https://example.com/checklist\">https://example.com/checklist</a></p>",
                "[]",
                false,
            ),
            link_preview("https://example.com/checklist")
                .map(|preview| preview.links_json())
                .unwrap_or_default(),
        ),
        message(
            chat,
            "m2b",
            None,
            mara,
            at(1, 16, 40),
            &format!(
                "<p>Staging dashboard right now:</p><img src=\"{STAGING_IMAGE_KEY}\" width=\"{}\" height=\"{}\">",
                STAGING_SIZE.0, STAGING_SIZE.1
            ),
            "[]",
            false,
        ),
        with_attachments(
            message(
                chat,
                "m2c",
                None,
                mara,
                at(1, 16, 41),
                "<p>Checklist and rollout plan attached.</p>",
                "[]",
                false,
            ),
            r#"[{"content_type":"reference","name":"Release-Checklist-Q4.xlsx","url":"https://example.com/files/checklist.xlsx","text":null,"size":48213},{"content_type":"reference","name":"Rollout-Plan.pdf","url":"https://example.com/files/plan.pdf","text":null,"size":2306867}]"#,
        ),
        message(
            chat,
            "m3",
            None,
            me,
            at(0, 9, 2),
            "<p>I'll take the changelog.</p>",
            &party,
            false,
        ),
        message(
            chat,
            "m4",
            None,
            jonas,
            at(0, 10, 14),
            "<p><at id=\"0\">Mara Lindqvist</at> can you take a quick look at this? It runs before <code>cargo test</code>.</p><pre><code class=\"language-rust\">// only release branches\nfn freeze(branch: &amp;str) -&gt; bool {\n    branch.starts_with(\"release/\")\n}</code></pre>",
            "[]",
            false,
        ),
        message(
            chat,
            "m4b",
            None,
            jonas,
            at(0, 10, 20),
            &format!(
                "<p>And the config it reads, in case the long line matters:</p><pre><code class=\"language-toml\">{}</code></pre>",
                tall_code()
            ),
            "[]",
            false,
        ),
        message(
            chat,
            "m5",
            None,
            mara,
            at(0, 10, 31),
            "<blockquote itemscope=\"\" itemtype=\"http://schema.skype.com/Reply\" itemid=\"m4\"><strong itemprop=\"mri\">Jonas Ortega</strong><p itemprop=\"preview\">can you take a quick look at this?</p></blockquote><p>Looks good. Small thing: the name could say what it checks.</p>",
            &hearts,
            true,
        ),
        message(
            chat,
            "m5b",
            None,
            mara,
            at(0, 10, 40),
            "<p>Rollout for Friday:</p><ul><li>Freeze the release branch</li><li>Run the smoke tests on staging, then post the results in the channel</li><li>Ship<ul><li>Windows installer</li><li>Linux <code>.AppImage</code></li></ul></li></ul><p>Order:</p><ol><li>Tag</li><li>Build</li><li>Announce</li></ol>",
            "[]",
            false,
        ),
        message(
            chat,
            "m5c",
            None,
            jonas,
            at(0, 11, 5),
            "<h2>Release notes 0.2</h2><p>The <s>old sync path</s> <u>is gone</u>.</p><table><thead><tr><th>Area</th><th>Owner</th></tr></thead><tbody><tr><td>Sync</td><td>Priya</td></tr><tr><td>Render</td><td>Jonas</td></tr></tbody></table><hr><blockquote>Measure twice, cut once.</blockquote><p><span style=\"background-color: rgb(255, 255, 0)\">Important:</span> <span style=\"color: #c00000\">backup first</span>.</p><p style=\"margin-left:40px;\">Then <span style=\"color:#1E53A3;\">sync</span> <span style=\"background-color:#82CDA8;\">once</span>.</p><pre class=\"language-plaintext skipProofing\" spellcheck=\"false\"><code>backup --all<br>sync --once</code></pre>",
            "[]",
            false,
        ),
        message(
            chat,
            "m5d",
            None,
            (PRIYA_ID, priya_name),
            at(0, 12, 20),
            &format!(
                "<p>FYI, the customer asked for this.</p><blockquote itemscope=\"\" itemtype=\"{FORWARD_ITEMTYPE}\" itemid=\"1790000000000\"><strong>Tobias Klein</strong><p>Can we move the freeze to Thursday? The customer demo is on Friday morning.</p></blockquote>"
            ),
            "[]",
            false,
        ),
        message(
            chat,
            "m5e",
            None,
            jonas,
            at(0, 12, 40),
            "<p>Context from the old planning chat.</p><attachment id=\"1789000000000\"></attachment>",
            r#"[{"content_type":"forwardedMessageReference","name":null,"url":null,"text":null,"id":"1789000000000","content":null,"unavailable":true}]"#,
            false,
        ),
        with_attachments(
            message(
                chat,
                "m5f",
                None,
                (PRIYA_ID, priya_name),
                at(0, 12, 45),
                "<attachment id=\"1791000000000\"></attachment>",
                "[]",
                false,
            ),
            &forwarded_clip_attachments("1791000000000", TOBIAS_ID),
        ),
        message(
            chat,
            "m6",
            None,
            me,
            at(0, 13, 35),
            "<p>Thanks, renamed \u{1f60a} <strong>Tagging</strong> now \u{1f680}</p>",
            "[]",
            false,
        ),
        message(
            chat,
            "m7",
            None,
            me,
            at(0, 13, 36),
            "<p>Build 42 is green, see <a href=\"https://example.com/build/42\">pipeline</a>.</p>",
            &many,
            false,
        ),
        with_links(
            message(
                chat,
                "m7a",
                None,
                me,
                at(0, 13, 37),
                "<p>Notes are in <a href=\"https://example.com/notes\">https://example.com/notes</a></p>",
                "[]",
                false,
            ),
            LinkPreview {
                url: "https://example.com/notes".to_owned(),
                title: Some("Release notes 0.2".to_owned()),
                description: Some("What changed since 0.1".to_owned()),
                image_url: None,
                image_width: None,
                image_height: None,
            }
            .links_json(),
        ),
        message(
            chat,
            "m8",
            None,
            jonas,
            at(0, 13, 40),
            "<p>Formula check: H<sub>2</sub>O and x<sup>2</sup> + y<sup>2</sup>. <span style=\"font-size:xx-small;\">Small print, reviewed by <at id=\"0\">Mara Lindqvist</at>.</span> <span style=\"font-size:x-large;\">Big news:</span> the <span style=\"font-size:x-large;\"><a href=\"https://example.com/notes\">release notes</a></span> are out.</p>",
            "[]",
            false,
        ),
        message(
            chat,
            "m9",
            None,
            (PRIYA_ID, priya_name),
            at(0, 13, 45),
            &format!(
                "<p>Ship it! {}</p><img src=\"{}\" width=\"{}\" height=\"{}\" alt=\"Party\" itemtype=\"http://schema.skype.com/Giphy\">",
                inline_custom_emoji(CUSTOM_REACTIONS[1]),
                demo_gifs::RECEIVED_GIF_KEY,
                demo_gifs::RECEIVED_GIF_SIZE.0,
                demo_gifs::RECEIVED_GIF_SIZE.1
            ),
            "[]",
            false,
        ),
        message(
            chat,
            FRENCH_MESSAGE,
            None,
            (LEA_ID, lea_name),
            at(0, 13, 47),
            "<p>Bonjour \u{e0} tous, la <strong>version 0.2</strong> est pr\u{ea}te. Pouvez-vous v\u{e9}rifier la liste de contr\u{f4}le avant vendredi\u{a0}?</p>",
            "[]",
            false,
        ),
        message(
            chat,
            SPANISH_MESSAGE,
            None,
            jonas,
            at(0, 13, 49),
            "<p>Gracias por el aviso. Probar\u{e9} la compilaci\u{f3}n esta tarde y os dir\u{e9} si algo falla.</p>",
            "[]",
            false,
        ),
        message(
            chat,
            "m10",
            None,
            (PRIYA_ID, priya_name),
            at(0, 13, 50),
            "<p><emoji id=\"heart\" alt=\"\u{2764}\u{fe0f}\" title=\"Heart\"></emoji></p>",
            &many,
            false,
        ),
        message(
            chat,
            "m11",
            None,
            me,
            at(0, 13, 51),
            "<p>\u{1f44d}\u{1f389}</p>",
            "[]",
            false,
        ),
        message(
            chat,
            "m11b",
            None,
            me,
            at(0, 13, 51) + Duration::seconds(30),
            r#"<blockquote itemscope="" itemtype="http://schema.skype.com/Reply" itemid="m8"><strong itemprop="mri">Jonas Ortega</strong><p itemprop="preview">Big news: the release notes are out.</p></blockquote><p>Got it, checking the links now.</p>"#,
            "[]",
            false,
        ),
        message(
            chat,
            "m12",
            None,
            (LEA_ID, lea_name),
            at(0, 13, 52),
            "<p><strong>1\u{fe0f}\u{20e3}Freeze the branch</strong></p><p><strong>2\u{fe0f}\u{20e3}Tag the release</strong></p><p>3\u{fe0f}\u{20e3} Publish the notes</p>",
            "[]",
            false,
        ),
    ]
}

fn allhands_messages() -> Vec<MessageRecord> {
    vec![mentioning_me(message(
        "demo-chat-allhands",
        ALLHANDS_POLICY,
        None,
        (LEA_ID, "Lea Schneider"),
        at(0, 9, 0),
        "<p><at id=\"0\">Dana</at> please read the new vacation policy before Friday.</p>",
        "[]",
        false,
    ))]
}

fn unread_messages() -> Vec<MessageRecord> {
    let me = (DEMO_USER_ID, DEMO_USER_NAME);
    let lea = (LEA_ID, "Lea Schneider");
    let mara = (MARA_ID, "Mara Lindqvist");
    let priya = (PRIYA_ID, "Priya Nair");
    let rows = [
        (
            "u1",
            me,
            at(1, 17, 5),
            "<p>Can you enable access for North?</p>",
        ),
        ("u2", mara, at(1, 17, 20), "<p>I'll check with IT.</p>"),
        (
            "u2-review",
            me,
            at(1, 17, 30),
            "<p>Thanks. The access review is due on Friday.</p>",
        ),
        (
            "u3",
            lea,
            at(0, 12, 40),
            "<p>Good morning, access is ready.</p>",
        ),
        (
            "u4",
            lea,
            at(0, 12, 41),
            "<p>Sign in with your company ID, no password needed.</p>",
        ),
        ("u5", lea, at(0, 12, 50), "<p>Access is enabled now</p>"),
        // The chat list preview and the first Activity item name this message, a reply to
        // the demo user's own. As the newest unread message it carries the urgent mark the
        // chat row shows.
        (
            "u6",
            priya,
            at(0, 13, 12),
            "<blockquote itemscope=\"\" itemtype=\"http://schema.skype.com/Reply\" itemid=\"u2-review\"><strong itemprop=\"mri\">Dana Demo</strong><p itemprop=\"preview\">Thanks. The access review is due on Friday.</p></blockquote><p>Who is taking the review?</p>",
        ),
    ];
    // A chat with threads: these stand below the message they answer.
    let replies = [
        (
            "u2-r1",
            priya,
            at(1, 17, 24),
            "<p>They need the user names.</p>",
        ),
        (
            "u2-r2",
            me,
            at(1, 17, 26),
            "<p>I sent the list this morning.</p>",
        ),
        (
            "u2-r3",
            mara,
            at(0, 12, 20),
            "<p>IT has the list. They start with the first ten today.</p>",
        ),
    ]
    .map(|(id, sender, time, html)| {
        message(UNREAD_CHAT, id, Some("u2"), sender, time, html, "[]", false)
    });
    rows.into_iter()
        .map(|(id, sender, time, html)| {
            message(UNREAD_CHAT, id, None, sender, time, html, "[]", false)
        })
        .chain(replies)
        .map(|record| match record.message_id.as_str() {
            "u6" => with_importance(record, MessageImportance::Urgent),
            _ => record,
        })
        .collect()
}

const DEMO_EXTRA_TABS_CHANNEL: &str = "demo-channel-1-2";
const DEMO_EXTRA_TABS: [&str; 6] = [
    "Incident dashboard",
    "Postmortems",
    "Escalation policy",
    "Status page",
    "Vendor contacts",
    "On-call calendar",
];

fn demo_tab(
    channel_id: &str,
    name: &str,
    definition_id: &str,
    open_url: Option<&str>,
) -> ChannelTabRecord {
    ChannelTabRecord {
        tab_id: format!("{channel_id}-{}", name.to_lowercase().replace(' ', "-")),
        name: name.to_owned(),
        definition_id: definition_id.to_owned(),
        open_url: open_url.map(str::to_owned),
    }
}

fn demo_channel_tabs(channel_id: &str) -> Vec<ChannelTabRecord> {
    let mut tabs = vec![
        demo_tab(
            channel_id,
            "Runbook",
            "com.microsoft.teamspace.tab.web",
            Some("https://wiki.example.com/display/TEAM/Runbook"),
        ),
        demo_tab(
            channel_id,
            "Sprint board",
            "com.microsoft.teamspace.tab.planner",
            None,
        ),
        demo_tab(
            channel_id,
            "Team notes",
            "0d820ecd-def2-4297-adad-78056cde7c78",
            Some("https://onenote.example.com/notes"),
        ),
    ];
    if channel_id == DEMO_EXTRA_TABS_CHANNEL {
        tabs.extend(DEMO_EXTRA_TABS.iter().map(|name| {
            demo_tab(
                channel_id,
                name,
                "com.microsoft.teamspace.tab.web",
                Some("https://wiki.example.com/display/TEAM/Page"),
            )
        }));
    }
    tabs
}

fn demo_access(channel: &ChannelRecord) -> store::ChannelAccess {
    let archived = std::env::var(ARCHIVED_CHANNEL_VARIABLE).is_ok_and(|id| id == channel.id);
    let lock = archived.then_some(store::ChannelLock::ChannelArchived);
    store::ChannelAccess {
        can_leave: channel.name == DEMO_PRIVATE_CHANNEL,
        change_tabs: !archived,
        post_lock: lock,
        reply_lock: lock,
    }
}

pub fn channel_email() -> teams_core::ChannelEmail {
    teams_core::ChannelEmail {
        address: "0a1b2c3d.contoso.com@emea.teams.ms".to_owned(),
        senders: teams_core::ChannelEmailSenders::Domains,
        domains: vec!["contoso.com".to_owned(), "fabrikam.com".to_owned()],
    }
}

fn demo_teams_about() -> teams_core::TeamsAbout {
    use teams_core::TeamRole::{Guest, Member, Owner};
    [
        ("demo-team-1", "Runs the shared services", false, 24, Owner),
        ("demo-team-2", "Plans what is built next", true, 11, Member),
        ("demo-team-3", "On call and runbooks", true, 8, Member),
        (
            "demo-team-4",
            "Projects that ended in 2025",
            false,
            37,
            Guest,
        ),
    ]
    .into_iter()
    .map(|(id, description, private, people, role)| {
        let about = teams_core::TeamAbout {
            description: description.to_owned(),
            private: Some(private),
            people,
            role,
            archived: false,
            mailbox: true,
            change_email: role == Owner,
            moderated_channels: (role == Owner)
                .then(|| DEMO_OWNED_CHANNELS.map(str::to_owned).to_vec())
                .unwrap_or_default(),
            warning_channel: (id == "demo-team-2").then(|| "demo-channel-2-1".to_owned()),
            owned_shared_channels: (id == "demo-team-1")
                .then(|| DEMO_SHARED_CHANNEL.to_owned())
                .into_iter()
                .collect(),
        };
        (id.to_owned(), about)
    })
    .collect()
}

fn demo_team_layout(channels: &[ChannelRecord]) -> Vec<TeamLayoutRecord> {
    DEMO_TEAM_ORDER
        .iter()
        .map(|team_id| TeamLayoutRecord {
            copy_blocked: false,
            rights: store::TeamRights {
                owner: *team_id == "demo-team-1",
                edit_channel: *team_id == "demo-team-1",
                delete_channel: *team_id == "demo-team-1",
                add_channel: true,
                add_private_channel: true,
                add_shared_channel: true,
                leave: true,
                add_workflow: true,
                ..Default::default()
            },
            team_id: (*team_id).to_owned(),
            hidden: *team_id == DEMO_HIDDEN_TEAM,
            channels: channels
                .iter()
                .filter(|channel| channel.team_id == *team_id)
                .map(|channel| ChannelLayoutRecord {
                    substrate_group_id: None,
                    channel_id: channel.id.clone(),
                    general: channel.name == "General",
                    hidden: channel.id == DEMO_HIDDEN_CHANNEL,
                    threaded: channel.id == DEMO_THREADS_CHANNEL,
                    external_members: channel.id == DEMO_SHARED_CHANNEL,
                    access: demo_access(channel),
                    tabs: demo_channel_tabs(&channel.id),
                    notifications: DEMO_CHANNEL_NOTIFICATIONS
                        .iter()
                        .find(|(id, _, _)| *id == channel.id)
                        .map(|(_, level, include_replies)| ChannelNotifications {
                            level: *level,
                            include_replies: *include_replies,
                        })
                        .unwrap_or_default(),
                })
                .collect(),
        })
        .collect()
}

const ROLLOUT_REPLIES: [(&str, &str); 12] = [
    (MARA_ID, "Staging looks good on my side."),
    (JONAS_ID, "Smoke tests passed, no regressions."),
    (PRIYA_ID, "Docs for the new settings page are merged."),
    (LEA_ID, "Support is briefed, nothing blocking."),
    (MARA_ID, "Can we keep the old export for one more release?"),
    (JONAS_ID, "Yes, behind a flag. I will add it today."),
    (PRIYA_ID, "Changelog draft is ready for review."),
    (LEA_ID, "Customer success wants a heads-up the day before."),
    (MARA_ID, "I will send that mail on Thursday."),
    (JONAS_ID, "Flag is in, rebuilding staging now."),
    (PRIYA_ID, "Rollback steps are in the runbook."),
    (LEA_ID, "All green from QA. Go for Friday."),
];

fn partner_channel_messages() -> Vec<MessageRecord> {
    let post = |id: &str, sender, minute, html: &str| {
        let time = at(0, 11, minute);
        message(
            DEMO_SHARED_CHANNEL,
            id,
            None,
            sender,
            time,
            html,
            "[]",
            false,
        )
    };
    vec![
        post(
            "p1",
            (MARA_ID, "Mara Lindqvist"),
            5,
            "<p>The shared plan for the pilot is in the Files tab.</p>",
        ),
        post(
            "p2",
            (TOBIAS_ID, "Tobias Klein"),
            20,
            "<p>Thanks, we will add our dates this week.</p>",
        ),
    ]
}

fn channel_messages() -> Vec<MessageRecord> {
    let channel = "demo-channel-1-1";
    let mara = (MARA_ID, "Mara Lindqvist");
    let tobias = (TOBIAS_ID, "Tobias Klein");
    let people = [
        (MARA_ID, "Mara Lindqvist"),
        (JONAS_ID, "Jonas Ortega"),
        (PRIYA_ID, "Priya Nair"),
        (LEA_ID, "Lea Schneider"),
    ];
    let rollout_replies = ROLLOUT_REPLIES
        .iter()
        .enumerate()
        .map(|(index, (sender, text))| {
            let sender = people
                .iter()
                .copied()
                .find(|(id, _)| id == sender)
                .expect("known person");
            message(
                channel,
                &format!("t3r{}", index + 1),
                Some("t3"),
                sender,
                at(0, 9, 40) + Duration::minutes(6 * index as i64),
                &format!("<p>{text}</p>"),
                "[]",
                false,
            )
        });
    let mut records = vec![
        message(
            channel,
            "t1",
            None,
            mara,
            at(0, 8, 0),
            "<p>Weekly sync notes are up.</p>",
            "[]",
            false,
        ),
        message(
            channel,
            "t1r1",
            Some("t1"),
            tobias,
            at(0, 8, 20),
            "<p>Thanks, adding my items.</p>",
            "[]",
            false,
        ),
        with_subject(
            message(
                channel,
                "t3",
                None,
                tobias,
                at(0, 9, 30),
                "<p>Release build 42 is green, deploying to staging now.</p>",
                "[]",
                false,
            ),
            "Release 42 rollout",
        ),
        message(
            channel,
            "t2",
            None,
            tobias,
            at(0, 10, 0),
            "<p>Who owns the on-call handover?</p>",
            "[]",
            false,
        ),
        message(
            channel,
            "t4",
            None,
            mara,
            at(3, 8, 42),
            "<p>Sprint Demos.</p><p>I added you both to the sprint. <at id=\"0\">Tobias Klein</at> did you present everything about the migration tool? The spec is at <a href=\"https://wiki.example.com/display/TEAM/Settings+types+and+password+policies\">https://wiki.example.com/display/TEAM/Settings+types+and+password+policies</a>Can you please review it?</p>",
            "[]",
            false,
        ),
        message(
            channel,
            "t4r1",
            Some("t4"),
            tobias,
            at(0, 9, 15),
            "<p>Yes, all done.</p>",
            "[]",
            false,
        ),
    ];
    records.extend(rollout_replies);
    records.push(mentioning_me(message(
        channel,
        MERGE_REPLY,
        Some(PINNED_POST),
        mara,
        at(0, 11, 40),
        "<p><at id=\"0\">Dana</at> can you approve the merge? The pipeline is waiting.</p>",
        "[]",
        false,
    )));
    records.push(message(
        "demo-channel-1-3",
        RELEASE_POST,
        None,
        mara,
        at(1, 17, 30),
        "<p>Release 4.2 is tagged, notes are in the wiki.</p>",
        "[]",
        false,
    ));
    records.extend(code_post(channel, tobias));
    records.push(email_post(channel));
    records.push(limited_post(mara));
    records.push(cross_post((DEMO_USER_ID, DEMO_USER_NAME)));
    records.extend(shared_channel_messages(channel, mara, tobias));
    records.push(with_subject(
        message(
            "demo-channel-1-3",
            "r1",
            None,
            (DEMO_USER_ID, DEMO_USER_NAME),
            at(0, 10, 0),
            "<p>Staging is ready, please check your features before Thursday.</p>",
            "[]",
            false,
        ),
        "Release 43 review",
    ));
    records
}

/// An incident channel in the Threads layout: each post has replies from several people, and the
/// user starts and answers some.
fn threads_channel_messages() -> Vec<MessageRecord> {
    let channel = DEMO_THREADS_CHANNEL;
    let me = (DEMO_USER_ID, DEMO_USER_NAME);
    let mara = (MARA_ID, "Mara Lindqvist");
    let jonas = (JONAS_ID, "Jonas Ortega");
    let priya = (PRIYA_ID, "Priya Nair");
    let lea = (LEA_ID, "Lea Schneider");
    let post = |id: &str, sender, time, text: &str| {
        message(
            channel,
            id,
            None,
            sender,
            time,
            &format!("<p>{text}</p>"),
            "[]",
            false,
        )
    };
    let reply = |id: &str, root: &str, sender, time, text: &str| {
        message(
            channel,
            id,
            Some(root),
            sender,
            time,
            &format!("<p>{text}</p>"),
            "[]",
            false,
        )
    };
    vec![
        post(
            "i1",
            mara,
            at(1, 14, 5),
            "Checkout latency is up since the 14:00 deploy. Looking at the payment service.",
        ),
        reply(
            "i1r1",
            "i1",
            jonas,
            at(1, 14, 12),
            "Same on my side, p95 doubled.",
        ),
        reply(
            "i1r2",
            "i1",
            priya,
            at(1, 14, 20),
            "Rolling back to the previous build.",
        ),
        reply(
            "i1r3",
            "i1",
            me,
            at(1, 14, 31),
            "Thanks, I will update the status page.",
        ),
        post(
            "i2",
            me,
            at(1, 15, 2),
            "Status page is updated. Back to normal?",
        ),
        reply(
            "i2r1",
            "i2",
            mara,
            at(1, 15, 10),
            "Latency is back under 300 ms.",
        ),
        post(
            "i6",
            lea,
            at(1, 13, 40),
            "The nightly backup failed again. Does anyone know why?",
        ),
        reply(
            "i6r1",
            "i6",
            mara,
            at(1, 13, 55),
            "The disk was full, I cleared the old snapshots.",
        ),
        reply(
            "i6r2",
            "i6",
            jonas,
            at(1, 14, 1),
            "I will add an alert for it.",
        ),
        post(
            "i3",
            lea,
            at(0, 9, 15),
            "Customers report double charges from yesterday. Can someone check the ledger?",
        ),
        reply(
            "i3r1",
            "i3",
            priya,
            at(0, 9, 40),
            "Found 12 orders, refunding them now.",
        ),
        reply(
            "i3r2",
            "i3",
            jonas,
            at(0, 9, 52),
            "I will add a duplicate check to the retry.",
        ),
        mentioning_me(reply(
            "i3r3",
            "i3",
            lea,
            at(0, 10, 3),
            "<at id=\"0\">Dana</at> support has the list of orders.",
        )),
        reply(
            "i3r4",
            "i3",
            priya,
            at(0, 10, 20),
            "Refunds are out. I keep the list for the postmortem.",
        ),
        mentioning_me(MessageRecord {
            subject: Some("Postmortem".into()),
            ..post(
                "i4",
                priya,
                at(0, 11, 30),
                "<at id=\"0\">Dana</at> the postmortem is on Thursday at 10:00.",
            )
        }),
        post("i5", me, at(0, 11, 45), "I will bring the timeline."),
    ]
}

fn cross_post(me: (&str, &str)) -> MessageRecord {
    let mark = CrossPostMark {
        id: "demo-cross-post".into(),
        change: CrossPostChange::Post,
        failed_channels: vec!["demo-channel-2-2".into()],
        can_retry: true,
    };
    let attachments = serde_json::json!([{
        "content_type": CROSS_POST_TYPE,
        "name": null,
        "url": null,
        "text": null,
        "content": serde_json::json!(mark).to_string(),
    }]);
    let post = message(
        "demo-channel-2-1",
        CROSS_POST,
        None,
        me,
        at(1, 9, 40),
        "<p>The office is closed on Friday. Please plan your releases for Thursday.</p>",
        "[]",
        true,
    );
    with_attachments(
        with_subject(post, "Office closed"),
        &attachments.to_string(),
    )
}

/// Only its author and the moderators answer it, and the demo user is neither.
fn limited_post(author: (&str, &str)) -> MessageRecord {
    let limit = serde_json::json!([{
        "content_type": REPLY_LIMIT_TYPE,
        "name": null,
        "url": null,
        "text": null,
        "content": null,
    }]);
    let post = message(
        "demo-channel-2-1",
        LIMITED_POST,
        None,
        author,
        at(1, 9, 15),
        "<p>The roadmap for the next quarter is final. Please send questions to me directly.</p>",
        "[]",
        false,
    );
    with_attachments(with_subject(post, "Roadmap"), &limit.to_string())
}

fn email_post(channel: &str) -> MessageRecord {
    let email = EmailDetails {
        recipients: vec![
            "Incidents".into(),
            "Mara Lindqvist".into(),
            "Jonas Ortega".into(),
        ],
        others: 2,
        original_url: Some(
            "https://demo.sharepoint.example/sites/demo/Disk-almost-full.eml".into(),
        ),
    };
    let details = serde_json::json!([{
        "content_type": EMAIL_DETAILS_TYPE,
        "name": null,
        "url": null,
        "text": null,
        "content": serde_json::to_string(&email).unwrap(),
    }]);
    let sender = ("", "monitoring@contoso.example");
    let mail = message(
        channel,
        "mail1",
        None,
        sender,
        at(0, 8, 45),
        "<p>The disk of build-07 is 92 % full. Please free some space before tonight.</p>",
        "[]",
        false,
    );
    let mail = MessageRecord {
        sender_id: None,
        ..mail
    };
    with_attachments(with_subject(mail, "Disk almost full"), &details.to_string())
}

fn code_post(channel: &str, tobias: (&str, &str)) -> Vec<MessageRecord> {
    let laughs = reactions_json(vec![reaction(
        "laugh",
        &[
            (PRIYA_ID, "Priya Nair", at(0, 11, 20)),
            (JONAS_ID, "Jonas Ortega", at(0, 11, 22)),
        ],
    )]);
    vec![
        with_subject(
            message(
                channel,
                "t8",
                None,
                tobias,
                at(0, 11, 5),
                "<p>I got this error message when running \"Invoke-WebRequest\" in the build script:</p><p>&nbsp;</p><p><code>Invoke-WebRequest : The response content cannot be parsed because the Internet Explorer engine is not available, or Internet Explorer's first-launch configuration is not complete. Specify the UseBasicParsing parameter and try again.</code></p>",
                &laughs,
                false,
            ),
            "Build script error",
        ),
        message(
            channel,
            "t8r1",
            Some("t8"),
            (JONAS_ID, "Jonas Ortega"),
            at(0, 11, 30),
            "<p>Add <code>-UseBasicParsing</code> to the call, that fixes it.</p>",
            "[]",
            false,
        ),
        with_attachments(
            with_subject(
                message(
                    channel,
                    "t9",
                    None,
                    tobias,
                    at(0, 12, 10),
                    "<attachment id=\"announcement-card-demo\"></attachment><p>Please merge your last changes by Thursday 18:00. Anything later goes into release 44.</p>",
                    "[]",
                    false,
                ),
                "Code freeze starts Thursday",
            ),
            &format!(
                r#"[{{"content_type":"{ANNOUNCEMENT_BANNER_TYPE}","id":"announcement-card-demo","name":null,"url":null,"text":null,"content":{}}}]"#,
                serde_json::Value::String(
                    r#"{"title":"Release 43 ships Friday","cardImageType":"colorTheme","cardImageDetails":{"colorTheme":"periwinkleBlue"}}"#.to_owned()
                )
            ),
        ),
    ]
}

fn shared_channel_messages(
    channel: &str,
    mara: (&str, &str),
    tobias: (&str, &str),
) -> Vec<MessageRecord> {
    let priya = (PRIYA_ID, "Priya Nair");
    let jonas = (JONAS_ID, "Jonas Ortega");
    let reference = |name: &str, size: u64| {
        format!(
            r#"{{"content_type":"reference","name":"{name}","url":"https://demo.sharepoint.example/sites/demo/{name}","text":null,"size":{size}}}"#
        )
    };
    vec![
        with_attachments(
            with_subject(
                message(
                    channel,
                    "t5",
                    None,
                    priya,
                    at(1, 14, 5),
                    "<p>Roadmap deck and checklist for Q4 are attached.</p>",
                    "[]",
                    false,
                ),
                "Q4 planning files",
            ),
            &format!(
                "[{},{}]",
                reference("Roadmap-Q4.pptx", 3_412_000),
                reference("Release-Checklist-Q4.xlsx", 48_213)
            ),
        ),
        message(
            channel,
            "t5r1",
            Some("t5"),
            jonas,
            at(1, 14, 30),
            "<p>Rollback steps are here: <a href=\"https://docs.example.org/runbooks/rollback\">https://docs.example.org/runbooks/rollback</a></p>",
            "[]",
            false,
        ),
        with_attachments(
            message(
                channel,
                "t6",
                None,
                mara,
                at(12, 10, 0),
                "<p>Postmortem draft for the September outage. Status page: <a href=\"https://status.example.com/incidents/2026-09\">https://status.example.com/incidents/2026-09</a></p>",
                "[]",
                false,
            ),
            &format!("[{}]", reference("Postmortem-Draft.docx", 91_400)),
        ),
        with_attachments(
            message(
                channel,
                "t7",
                None,
                tobias,
                at(20, 9, 0),
                "<p>Rollout plan for the new export, please review.</p>",
                "[]",
                false,
            ),
            &format!("[{}]", reference("Rollout-Plan.pdf", 2_306_867)),
        ),
        with_attachments(
            message(
                channel,
                "t9",
                None,
                mara,
                at(21, 9, 0),
                "<p>The export parser.</p>",
                "[]",
                false,
            ),
            &format!(
                "[{},{},{},{}]",
                reference("parser.rs", 640),
                reference("Dockerfile.dev", 380),
                reference("README.md", 1_200),
                reference("tool.exe", 5_242_880)
            ),
        ),
        with_attachments(
            message(
                channel,
                "t10",
                None,
                priya,
                at(22, 9, 0),
                "<p>The staging dashboard after the fix, and a photo of the whiteboard.</p>",
                "[]",
                false,
            ),
            &format!(
                r#"[{{"content_type":"reference","name":"Staging-dashboard.png","url":"{DEMO_PICTURE_FILE_URL}","text":null,"size":48200}},{}]"#,
                reference("Whiteboard.heic", 1_804_000)
            ),
        ),
    ]
}

/// The text the viewer shows for the demo file `README.md`.
pub const DEMO_MARKDOWN_TEXT: &str = r#"# Export service

A small service that turns **reports** into *files*, see [the docs](https://example.com/docs).

## Rollout checklist

- [x] Parser merged
- [x] Staging deploy
- [ ] Customer pilot
  - first with the pilot team
  - then everyone

## Limits

| Format | Size limit | Speed |
|:-------|:----------:|------:|
| CSV    | 50 MB      | fast  |
| XLSX   | 10 MB      | slow  |

```rust
fn main() {
    println!("export started");
}
```

```mermaid
flowchart LR
  Request --> Parser --> Queue
  Queue --> Writer --> Storage
  Parser -->|invalid| Rejected
```

![Staging dashboard](images/staging.png)
"#;

/// The picture `README.md` shows; the demo has no SharePoint to fetch it from.
pub fn demo_markdown_image() -> Vec<u8> {
    encode_rgb(STAGING_SIZE.0, STAGING_SIZE.1, staging_pixel)
}

/// The bytes of a demo picture file. Like a real HEIC file, `Whiteboard.heic` can't be decoded.
pub fn demo_picture_file(name: &str) -> Vec<u8> {
    if name.ends_with(".png") {
        demo_markdown_image()
    } else {
        Vec::new()
    }
}

/// The text the viewer shows for the demo file `parser.rs`.
pub const DEMO_FILE_TEXT: &str = "use std::collections::HashMap;\n\n/// Counts the words in `text`. This comment is long on purpose, so that the viewer has a line to wrap over several rows.\nfn count_words(text: &str) -> HashMap<&str, usize> {\n    let mut counts = HashMap::new();\n    for word in text.split_whitespace() {\n        *counts.entry(word).or_insert(0) += 1;\n    }\n    counts\n}\n\nfn main() {\n    let counts = count_words(\"to be or not to be\");\n    println!(\"{} distinct words\", counts.len());\n}\n";

fn crc32(bytes: &[u8]) -> u32 {
    let mut crc = 0xffff_ffffu32;
    for byte in bytes {
        crc ^= u32::from(*byte);
        for _ in 0..8 {
            crc = if crc & 1 == 1 {
                (crc >> 1) ^ 0xedb8_8320
            } else {
                crc >> 1
            };
        }
    }
    !crc
}

fn adler32(bytes: &[u8]) -> u32 {
    let (mut low, mut high) = (1u32, 0u32);
    for byte in bytes {
        low = (low + u32::from(*byte)) % 65521;
        high = (high + low) % 65521;
    }
    (high << 16) | low
}

fn png_chunk(output: &mut Vec<u8>, kind: &[u8; 4], data: &[u8]) {
    output.extend_from_slice(&(data.len() as u32).to_be_bytes());
    let mut body = kind.to_vec();
    body.extend_from_slice(data);
    output.extend_from_slice(&body);
    output.extend_from_slice(&crc32(&body).to_be_bytes());
}

fn inside(x: f32, y: f32, center: (f32, f32), radius: (f32, f32)) -> bool {
    ((x - center.0) / radius.0).powi(2) + ((y - center.1) / radius.1).powi(2) <= 1.
}

fn staging_pixel(column: usize, row: usize) -> [u8; 3] {
    let (width, height) = (STAGING_SIZE.0 as f32, STAGING_SIZE.1 as f32);
    let (x, y) = (column as f32, row as f32);
    let shade = y / height;
    let background = [
        (30. - 14. * shade) as u8,
        (41. - 16. * shade) as u8,
        (59. - 14. * shade) as u8,
    ];
    let bar_width = width / 14.;
    let slot = (x / bar_width) as usize;
    let in_bar = x - slot as f32 * bar_width > bar_width * 0.18;
    let bar_height = height * (0.25 + 0.5 * (((slot * 7 + 3) % 11) as f32 / 11.));
    let on_bars = in_bar && y > height * 0.86 - bar_height && y < height * 0.86 && slot < 14;
    let header = y < height * 0.1;
    if header {
        [22, 30, 45]
    } else if on_bars {
        if slot % 4 == 3 {
            [226, 87, 47]
        } else {
            [88, 133, 196]
        }
    } else if (y - height * 0.86).abs() < 1.5 {
        [71, 85, 105]
    } else {
        background
    }
}

pub fn encode_png(palette: &Palette) -> Vec<u8> {
    let scale = PHOTO_SIZE as f32 / DEMO_PHOTO_SIDE as f32;
    encode_rgb(DEMO_PHOTO_SIDE, DEMO_PHOTO_SIDE, |column, row| {
        let (x, y) = ((column as f32 + 0.5) * scale, (row as f32 + 0.5) * scale);
        if inside(x, y, (24., 21.), (8.5, 9.5)) {
            palette.skin
        } else if inside(x, y, (24., 19.), (10.5, 11.)) && y < 22. {
            palette.hair
        } else if inside(x, y, (24., 50.), (22., 19.)) {
            palette.shirt
        } else {
            palette.background
        }
    })
}

/// A new url for a picture set on a demo group, never fetched: each change gets its own cache key.
pub(crate) fn new_group_picture_url() -> String {
    format!(
        "https://eu-prod.asyncgw.teams.microsoft.com/v1/objects/0-demo-{}/views/avatar_fullsize",
        Utc::now().timestamp_millis()
    )
}

/// A white page on teal, the kind of icon an organization gives its own Teams app.
fn bot_icon_png() -> Vec<u8> {
    let scale = PHOTO_SIZE as f32 / DEMO_PHOTO_SIDE as f32;
    encode_rgb(DEMO_PHOTO_SIDE, DEMO_PHOTO_SIDE, |column, row| {
        let (x, y) = ((column as f32 + 0.5) * scale, (row as f32 + 0.5) * scale);
        let page = (14.0..34.).contains(&x) && (10.0..38.).contains(&y);
        let line =
            (18.0..30.).contains(&x) && [16., 22., 28.].iter().any(|top| (y - top).abs() < 1.);
        if page && line {
            [0x03, 0x83, 0x87]
        } else if page {
            [0xf5, 0xf5, 0xf4]
        } else {
            [0x00, 0x99, 0x9e]
        }
    })
}

/// A rocket over a dusk sky, the kind of picture a team sets on its group chat.
fn release_picture_png() -> Vec<u8> {
    let scale = PHOTO_SIZE as f32 / DEMO_PHOTO_SIDE as f32;
    encode_rgb(DEMO_PHOTO_SIDE, DEMO_PHOTO_SIDE, |column, row| {
        let (x, y) = ((column as f32 + 0.5) * scale, (row as f32 + 0.5) * scale);
        let body = (x - 24.).abs() < 4. && (14.0..34.).contains(&y);
        let nose = y < 14. && y > 8. && (x - 24.).abs() < (y - 8.) * 4. / 6.;
        let fins = (30.0..36.).contains(&y) && (x - 24.).abs() < 4. + (y - 30.);
        let flame = (34.0..40.).contains(&y) && (x - 24.).abs() < (40. - y) / 2.;
        if body || nose || fins {
            [0xf5, 0xf5, 0xf4]
        } else if flame {
            [0xfb, 0xbf, 0x24]
        } else {
            let t = y / PHOTO_SIZE as f32;
            [
                (0x1e as f32 + t * (0xc2 - 0x1e) as f32) as u8,
                (0x1b as f32 + t * (0x41 - 0x1b) as f32) as u8,
                (0x4b as f32 + t * (0x0c - 0x4b) as f32) as u8,
            ]
        }
    })
}

fn encode_rgb(width: usize, height: usize, pixel: impl Fn(usize, usize) -> [u8; 3]) -> Vec<u8> {
    let mut raw = Vec::with_capacity(height * (width * 3 + 1));
    for row in 0..height {
        raw.push(0);
        for column in 0..width {
            raw.extend_from_slice(&pixel(column, row));
        }
    }
    let mut zlib = vec![0x78, 0x01];
    let mut blocks = raw.chunks(65535).peekable();
    while let Some(block) = blocks.next() {
        zlib.push(u8::from(blocks.peek().is_none()));
        zlib.extend_from_slice(&(block.len() as u16).to_le_bytes());
        zlib.extend_from_slice(&(!(block.len() as u16)).to_le_bytes());
        zlib.extend_from_slice(block);
    }
    zlib.extend_from_slice(&adler32(&raw).to_be_bytes());
    let mut header = Vec::new();
    header.extend_from_slice(&(width as u32).to_be_bytes());
    header.extend_from_slice(&(height as u32).to_be_bytes());
    header.extend_from_slice(&[8, 2, 0, 0, 0]);
    let mut png = vec![0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a];
    png_chunk(&mut png, b"IHDR", &header);
    png_chunk(&mut png, b"IDAT", &zlib);
    png_chunk(&mut png, b"IEND", &[]);
    png
}

/// The demo person with this email address, as the directory lookup would find them.
pub fn user_id_for_address(address: &str) -> Option<&'static str> {
    PEOPLE_DIRECTORY
        .iter()
        .find(|(_, _, _, email)| email.eq_ignore_ascii_case(address))
        .map(|(user_id, ..)| *user_id)
}

pub fn member_for_address(address: &str) -> Option<store::MemberRecord> {
    PEOPLE_DIRECTORY
        .iter()
        .find(|(_, _, _, email)| email.eq_ignore_ascii_case(address))
        .map(|(user_id, name, ..)| store::MemberRecord {
            user_id: Some((*user_id).to_owned()),
            display_name: (*name).to_owned(),
        })
}

/// The demo person's email address for a display name, so demo meetings carry one like real ones.
pub fn address_for_name(name: &str) -> Option<String> {
    PEOPLE_DIRECTORY
        .iter()
        .find(|(_, person, _, _)| *person == name)
        .map(|(.., email)| (*email).to_owned())
}

/// Gives demo meetings of a known demo person that person's address as organizer.
pub fn add_organizer_addresses(events: &mut [chatsvc::calendar::CalendarEvent]) {
    for event in events {
        if event.organizer_address.is_none() {
            event.organizer_address = event.organizer_name.as_deref().and_then(address_for_name);
        }
    }
}

/// Adds the team a user of the demo creates and returns its General channel.
pub fn create_team(store: &Store, name: &str) -> String {
    let team_id = format!("demo-created-team-{}", Utc::now().timestamp_micros());
    let channel_id = format!("{team_id}-general");
    let _ = store.upsert_teams(&[TeamRecord {
        id: team_id.clone(),
        name: name.to_owned(),
    }]);
    let _ = store.upsert_channels(&[ChannelRecord {
        id: channel_id.clone(),
        team_id,
        name: "General".to_owned(),
        membership_type: None,
        last_message_at: None,
        unread: false,
    }]);
    channel_id
}

pub fn joinable_teams(query: &str) -> Vec<teams_core::JoinableTeam> {
    [
        (
            "cycling",
            "Cycling club",
            "Rides after work and on weekends",
        ),
        ("photo", "Photography", "Pictures, tips and a monthly walk"),
        (
            "accessibility",
            "Accessibility guild",
            "Make our products work for everyone",
        ),
        (
            "lunch",
            "Lunch roulette",
            "Meet somebody new every Thursday",
        ),
        ("books", "Book club", ""),
    ]
    .into_iter()
    .filter(|(_, name, _)| name.to_lowercase().contains(&query.to_lowercase()))
    .map(|(id, name, description)| teams_core::JoinableTeam {
        group_id: format!("demo-join-{id}"),
        name: name.to_owned(),
        description: description.to_owned(),
    })
    .collect()
}

pub fn team_tags() -> Vec<teams_core::TeamTag> {
    [("Design", 3), ("On call", 2), ("Release", 4)]
        .into_iter()
        .map(|(name, count)| teams_core::TeamTag {
            tag_id: name.to_lowercase(),
            tag_name: name.to_owned(),
            member_count: Some(count),
            version: Some(1),
        })
        .collect()
}

pub fn tag_people(tag_id: &str) -> Vec<String> {
    let (skipped, count) = match tag_id {
        "design" => (1, 3),
        "on call" => (3, 2),
        "release" => (0, 4),
        _ => (0, 0),
    };
    team_members()
        .into_iter()
        .filter_map(|member| member.user_id)
        .skip(skipped)
        .take(count)
        .collect()
}

pub fn channel_invites() -> Vec<teams_core::ReceivedInvitation> {
    use teams_core::InvitationState::{Declined, Pending, Sent};
    let now = Utc::now();
    [
        (
            "Launch planning",
            "Nora Feldmann",
            Some("Fabrikam"),
            Sent,
            12 * 24,
        ),
        ("Design reviews", "Paul Winter", None, Sent, 5),
        (
            "Supplier updates",
            "Lea Brandt",
            Some("Northwind"),
            Pending,
            6 * 24,
        ),
        ("Brand assets", "Paul Winter", None, Declined, 9 * 24),
    ]
    .into_iter()
    .map(
        |(channel, inviter, organization, state, hours)| teams_core::ReceivedInvitation {
            id: format!("demo-invite-{channel}"),
            state,
            channel_id: format!("demo-invited-{channel}"),
            channel_name: channel.into(),
            external: organization.is_some(),
            organization: organization.map(Into::into),
            inviter_id: format!("demo-{inviter}"),
            inviter_name: inviter.into(),
            team_name: (state != Sent).then(|| "Platform".into()),
            expires_at: Some(now + Duration::hours(hours) + Duration::minutes(30)),
        },
    )
    .collect()
}

pub fn teams_activity(range: teams_core::ActivityRange) -> teams_core::TeamsActivity {
    use teams_core::{ActivityRange, TeamKind};
    let days: u64 = match range {
        ActivityRange::Week => 7,
        ActivityRange::Month => 30,
        ActivityRange::Quarter => 90,
    };
    let end = Utc::now().date_naive() - Duration::days(1);
    let team = |(id, name, kind, people, guests): (&str, &str, TeamKind, u64, u64)| {
        teams_core::TeamActivity {
            group_id: id.into(),
            name: name.into(),
            kind: Some(kind),
            active_users: Some(people),
            daily_users: (0..days)
                .map(|day| people.saturating_sub((day * 7 + people) % 5 + day % 3))
                .collect(),
            active_guests: Some(guests),
            posts: Some(people * days / 9),
            replies: Some(people * days / 4),
        }
    };
    teams_core::TeamsActivity {
        start: Some(end - Duration::days(days as i64 - 1)),
        end: Some(end),
        cut_off: None,
        teams: [
            ("demo-team-1", "Platform", TeamKind::Public, 21, 2),
            ("demo-team-2", "Product", TeamKind::Private, 10, 0),
            ("demo-team-3", "Operations", TeamKind::Private, 7, 1),
            ("demo-team-4", "Archive 2025", TeamKind::Public, 0, 0),
        ]
        .map(team)
        .to_vec(),
    }
}

pub fn join_candidates() -> Vec<teams_core::JoinCandidate> {
    [
        (
            "Nora Feldmann",
            "Data Analyst",
            "Hamburg",
            Some(DEMO_USER_NAME),
        ),
        ("Paul Winter", "Field Engineer", "Leipzig", None),
        ("Lea Brandt", "UX Researcher", "Vienna", None),
    ]
    .into_iter()
    .map(
        |(name, job_title, location, sponsor)| teams_core::JoinCandidate {
            user_mri: format!("8:orgid:demo-{name}"),
            user_id: format!("demo-{name}"),
            name: name.into(),
            job_title: Some(job_title.into()),
            location: Some(location.into()),
            sponsors: sponsor.map(Into::into).into_iter().collect(),
        },
    )
    .collect()
}

pub fn channel_description(channel_id: &str) -> String {
    match channel_id {
        "demo-channel-1-1" => {
            "News for everyone who works on the product: releases, plans and dates.".to_owned()
        }
        _ => String::new(),
    }
}

pub fn team_members() -> Vec<crate::manage_team::TeamMember> {
    std::iter::once((DEMO_USER_ID, DEMO_USER_NAME, DEMO_USER_EMAIL))
        .chain(
            PEOPLE_DIRECTORY
                .iter()
                .map(|(user_id, name, _, email)| (*user_id, *name, *email)),
        )
        .enumerate()
        .map(
            |(index, (user_id, name, email))| crate::manage_team::TeamMember {
                user_id: Some(user_id.to_owned()),
                name: name.to_owned(),
                email: Some(email.to_owned()),
                owner: index <= 1 || index == 3,
                guest: index == 5,
            },
        )
        .collect()
}

#[cfg(test)]
mod tests {
    #[test]
    fn the_demo_page_dialog_is_on_the_bot_apps_domains() {
        let TaskDialogKind::Url { url, .. } = super::page_dialog().kind else {
            panic!("the page dialog shows a url");
        };
        assert!(super::bot_app().allows_task_url(&url));
    }

    use super::*;

    #[test]
    fn one_demo_channel_uses_the_threads_layout_and_has_replies_from_the_user() {
        let store = Store::open_in_memory().unwrap();
        seed(&store);
        let sidebar = store.sidebar().unwrap();
        let threaded: Vec<&str> = sidebar
            .teams
            .iter()
            .flat_map(|team| team.threaded_channel_ids.iter().map(String::as_str))
            .collect();
        assert_eq!(threaded, [DEMO_THREADS_CHANNEL]);
        let messages = threads_channel_messages();
        let replies = |own: bool| {
            messages
                .iter()
                .filter(|message| message.reply_to_id.is_some())
                .filter(|message| (message.sender_id.as_deref() == Some(DEMO_USER_ID)) == own)
                .count()
        };
        assert!(replies(true) > 0 && replies(false) > 0);
    }

    /// Every demo Activity item that names a message opens one that exists and says what
    /// the item says. A reply item's message quotes the message it answers. A reaction item
    /// counts the message's reactors and names the newest of them, any other item names
    /// the message's sender.
    #[test]
    fn activity_items_open_the_message_they_describe() {
        let store = Store::open_in_memory().unwrap();
        seed(&store);
        for item in activity_snapshot().items {
            let Some(message_id) = item.source_message_id.as_deref() else {
                continue;
            };
            if item.source_thread_id.is_empty() {
                continue;
            }
            let messages = store.messages(&item.source_thread_id, None, 1000).unwrap();
            let find = |id: &str| messages.iter().find(|record| record.message_id == id);
            let message = find(message_id).unwrap_or_else(|| {
                panic!("{} opens missing message {message_id}", item.activity_id)
            });
            // A reply names its post as its thread, any other message names itself.
            let thread = message.reply_to_id.as_deref().unwrap_or(message_id);
            assert!(
                find(thread).is_some(),
                "{} has no thread {thread}",
                item.activity_id
            );
            assert_eq!(
                item.source_reply_chain_id.as_deref(),
                Some(thread),
                "{} names another thread",
                item.activity_id
            );
            if !item.preview.is_empty() {
                assert_eq!(
                    teams_core::preview_text(&message.body_html).as_deref(),
                    Some(item.preview.as_str()),
                    "{}",
                    item.activity_id
                );
            }
            // The item names the message's sender, a reaction item whoever reacted.
            if !item.activity_type.starts_with("reaction") {
                let sender = message
                    .sender_id
                    .as_deref()
                    .map(|sender_id| format!("8:orgid:{sender_id}"));
                assert_eq!(sender, item.source_user_id, "{}", item.activity_id);
                assert_eq!(
                    message.sender_name.as_deref(),
                    Some(item.source_user_name.as_str()),
                    "{}",
                    item.activity_id
                );
            }
            if item.activity_type.starts_with("reply") {
                let quoted = teams_core::message_quote(message)
                    .unwrap_or_else(|| panic!("{} opens no reply", item.activity_id));
                let answered = find(&quoted.message_id).unwrap_or_else(|| {
                    panic!(
                        "{} answers missing message {}",
                        item.activity_id, quoted.message_id
                    )
                });
                assert_eq!(
                    quoted.sender_name, answered.sender_name,
                    "{}",
                    item.activity_id
                );
                assert_eq!(
                    Some(quoted.preview),
                    teams_core::preview_text(&answered.body_html),
                    "{}",
                    item.activity_id
                );
            }
            if item.activity_type.starts_with("mention") {
                assert!(
                    teams_core::mentions(message)
                        .iter()
                        .any(|mention| mention.user_id.as_deref() == Some(DEMO_USER_ID)),
                    "{} does not mention the demo user",
                    item.activity_id
                );
            }
            if item.activity_type.starts_with("reaction") {
                let reactions = teams_core::reactions(message);
                let reactors: std::collections::HashSet<&str> = reactions
                    .iter()
                    .filter_map(|reaction| reaction.user_id.as_deref())
                    .collect();
                assert_eq!(reactors.len(), item.count as usize, "{}", item.activity_id);
                // The item names whoever reacted last.
                let newest = reactions
                    .iter()
                    .max_by_key(|reaction| reaction.created_at)
                    .unwrap_or_else(|| panic!("{} has no reaction", item.activity_id));
                assert_eq!(
                    newest
                        .user_id
                        .as_deref()
                        .map(|user_id| format!("8:orgid:{user_id}")),
                    item.source_user_id,
                    "{}",
                    item.activity_id
                );
                assert_eq!(
                    newest.user_name.as_deref(),
                    Some(item.source_user_name.as_str()),
                    "{}",
                    item.activity_id
                );
            }
        }
    }

    /// Whoever writes in the Atlas chat is one of its members, the demo user included.
    #[test]
    fn atlas_chat_messages_come_from_its_members() {
        let store = Store::open_in_memory().unwrap();
        seed(&store);
        let chats = store.recent_chats(1000).unwrap();
        let chat = chats.iter().find(|chat| chat.id == UNREAD_CHAT).unwrap();
        for message in store.messages(UNREAD_CHAT, None, 1000).unwrap() {
            let sender = message.sender_id.as_deref();
            assert!(
                chat.members
                    .iter()
                    .any(|member| member.user_id.as_deref() == sender),
                "{} comes from {sender:?}, who is not in the chat",
                message.message_id
            );
        }
    }

    /// Two messages with one ID are one message in the store: the later replaces the
    /// earlier.
    #[test]
    fn release_chat_messages_have_their_own_ids() {
        let messages = release_messages();
        let ids: std::collections::HashSet<&str> = messages
            .iter()
            .map(|record| record.message_id.as_str())
            .collect();
        assert_eq!(ids.len(), messages.len());
    }

    /// A chat whose newest message comes from a person shows that message in its row: its
    /// time, its sender and, when the message has text, that text. A bot's card has no
    /// sender, and its row shows a summary.
    #[test]
    fn chat_rows_show_their_newest_message() {
        // Seeding reads the clock for the rows and again for the messages. Seed again if
        // the local day changed in between, which would set them a day apart.
        let store = loop {
            let day = Local::now().date_naive();
            let store = Store::open_in_memory().unwrap();
            seed(&store);
            if Local::now().date_naive() == day {
                break store;
            }
        };
        for chat in store.recent_chats(1000).unwrap() {
            let messages = store.messages(&chat.id, None, 1000).unwrap();
            let Some(newest) = messages.iter().max_by_key(|record| record.created_at) else {
                continue;
            };
            let Some(newest_sender) = newest.sender_id.as_deref() else {
                continue;
            };
            assert_eq!(chat.last_message_at, Some(newest.created_at), "{}", chat.id);
            assert_eq!(
                chat.last_message_sender_id.as_deref(),
                Some(newest_sender),
                "{}",
                chat.id
            );
            assert_eq!(
                chat.last_message_sender_name, newest.sender_name,
                "{}",
                chat.id
            );
            if let Some(text) = teams_core::preview_text(&newest.body_html) {
                assert_eq!(
                    chat.last_message_preview.as_deref(),
                    Some(text.as_str()),
                    "{}",
                    chat.id
                );
            }
        }
    }

    #[test]
    fn the_poll_result_card_draws_thin_bars_from_the_url_proxy() {
        let card = teams_core::AdaptiveCard::parse(&poll_result_card().to_string()).unwrap();
        let bars = card.image_urls();
        assert_eq!(bars.len(), POLL_RESULTS.len());
        assert!(bars.iter().all(|url| teams_core::is_account_image_url(url)));
        let png = encode_rgb(POLL_BAR_SIZE.0, POLL_BAR_SIZE.1, |column, _| {
            poll_bar_pixel(column, 60)
        });
        let bar = image::load_from_memory(&png).unwrap().to_rgb8();
        assert_eq!(bar.dimensions(), (400, 8));
        assert_eq!(bar.get_pixel(239, 4).0, POLL_BAR_FILL);
        assert_eq!(bar.get_pixel(240, 4).0, POLL_BAR_TRACK);
    }

    #[test]
    fn the_demo_has_one_important_and_one_urgent_message() {
        let store = Store::open_in_memory().unwrap();
        seed(&store);
        let importance = |chat: &str, message_id: &str| {
            store
                .messages(chat, None, 50)
                .unwrap()
                .into_iter()
                .find(|record| record.message_id == message_id)
                .map(|record| record.importance)
        };
        assert_eq!(
            importance(PRIORITY_CHAT, "p2"),
            Some(MessageImportance::High)
        );
        assert_eq!(
            importance(UNREAD_CHAT, "u6"),
            Some(MessageImportance::Urgent)
        );
    }

    #[test]
    fn a_multi_forward_quotes_each_message_in_order_after_the_comment() {
        let store = Store::open_in_memory().unwrap();
        seed(&store);
        let chat = store
            .recent_chats(100)
            .unwrap()
            .into_iter()
            .find(|chat| chat.id == PRIORITY_CHAT)
            .unwrap();
        let item = |message_id: &str, text: &str| crate::message_actions::ForwardItem {
            message_id: message_id.to_owned(),
            author: "Synthetic Sender".to_owned(),
            time: "09:00".to_owned(),
            text: text.to_owned(),
            has_files: false,
        };
        let source = ForwardSource {
            conversation_id: PRIORITY_CHAT.to_owned(),
            messages: vec![item("m1", "first"), item("m2", "second")],
        };
        let (_, record) = forwarded_message(&chat, &source, "fyi", Utc::now());
        let html = &record.body_html;
        assert!(html.starts_with("<p>fyi</p>"));
        assert_eq!(html.matches(FORWARD_ITEMTYPE).count(), 2);
        assert!(html.find("first").unwrap() < html.find("second").unwrap());
    }

    #[test]
    fn png_has_signature_and_ends_with_iend() {
        let png = encode_png(&MARA);
        assert_eq!(&png[..8], &[0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a]);
        assert_eq!(&png[png.len() - 8..png.len() - 4], b"IEND");
    }

    #[test]
    fn crc_and_adler_match_known_values() {
        assert_eq!(crc32(b"IEND"), 0xae42_6082);
        assert_eq!(adler32(b"Wikipedia"), 0x11e6_0398);
    }

    #[test]
    fn mention_candidates_filter_by_name_and_add_scope_in_channels() {
        let chat = mention_candidates("demo-chat-release", "ma", None);
        assert_eq!(chat.len(), 2);
        assert_eq!(chat[0].display_name(), "Mara Lindqvist");
        assert!(matches!(chat[1], MentionCandidate::Everyone { .. }));
        let channel = mention_candidates("demo-channel-1-1", "gen", None);
        assert!(matches!(channel[0], MentionCandidate::Channel { .. }));
        assert!(
            mention_candidates("demo-channel-1-1", "", None)
                .iter()
                .all(|candidate| matches!(candidate, MentionCandidate::Person(_)))
        );
        assert!(matches!(
            &mention_candidates("demo-channel-1-1", "team", None)[..],
            [MentionCandidate::Team { name, .. }] if name == "Platform"
        ));
        // Operations › Runbooks is private: the channel by its own name, no team.
        assert!(matches!(
            &mention_candidates("demo-channel-3-3", "team", None)[..],
            []
        ));
        assert!(matches!(
            &mention_candidates("demo-channel-3-3", "chan", None)[..],
            [MentionCandidate::Channel { name, .. }] if name == "Runbooks"
        ));
        let all = mention_candidates("demo-chat-release", "", None);
        assert_eq!(all.len(), 6);
        assert!(matches!(all[5], MentionCandidate::Everyone { .. }));
        let mara = [member(MARA_ID, "Mara Lindqvist")];
        let offered = |query| mention_candidates("demo-chat-release", query, Some(&mara));
        assert_eq!(offered("").len(), 2);
        assert_eq!(offered("mara")[0].display_name(), "Mara Lindqvist");
        assert!(matches!(
            offered("tobias")[..],
            [MentionCandidate::Everyone { .. }]
        ));
        let in_bot_chat = mention_candidates(BOT_CHAT, "wiki", None);
        assert!(matches!(in_bot_chat[..], [MentionCandidate::Bot { .. }]));
        assert!(
            mention_candidates("demo-chat-mara", "", None)
                .iter()
                .all(|candidate| !matches!(candidate, MentionCandidate::Everyone { .. }))
        );
        assert!(matches!(
            mention_candidates("demo-channel-1-1", "desi", None)[0],
            MentionCandidate::Tag { .. }
        ));
    }

    #[test]
    fn new_group_chat_gets_a_title_and_the_first_message() {
        let people = vec![
            (MARA_ID.to_owned(), "Mara Lindqvist".to_owned()),
            (JONAS_ID.to_owned(), "Jonas Ortega".to_owned()),
        ];
        let now = Utc::now();
        let (chat, record) = new_chat(
            &[],
            &people,
            Some("Crew"),
            "Hello all",
            "Hello <i>all</i>",
            now,
        );
        assert_eq!(chat.id, "demo-chat-new-1");
        assert_eq!(chat.kind, "group");
        assert_eq!(chat.title, "Crew");
        assert_eq!(chat.member_summary, "Mara Lindqvist, Jonas Ortega");
        assert_eq!(chat.members.len(), 3);
        assert_eq!(chat.members[0].user_id.as_deref(), Some(DEMO_USER_ID));
        assert_eq!(chat.last_message_preview.as_deref(), Some("Hello all"));
        assert_eq!(chat.last_message_at, Some(now));
        assert_eq!(record.conversation_id, chat.id);
        assert_eq!(record.sender_id.as_deref(), Some(DEMO_USER_ID));
        assert!(record.body_html.contains("Hello"));
    }

    #[test]
    fn new_one_on_one_chat_has_no_title_and_counts_up() {
        let people = vec![(LEA_ID.to_owned(), "Lea Schneider".to_owned())];
        let (first, _) = new_chat(&[], &people, None, "Hi", "Hi", Utc::now());
        assert_eq!(first.kind, "oneOnOne");
        assert!(first.title.is_empty());
        let (second, _) = new_chat(&[first], &people, None, "Hi again", "Hi again", Utc::now());
        assert_eq!(second.id, "demo-chat-new-2");
    }

    #[test]
    fn sending_into_a_chat_refreshes_its_preview() {
        let base = ChatRecord {
            id: "demo-chat-x".to_owned(),
            unread: true,
            ..Default::default()
        };
        let (chat, record) = send_in_chat(&base, "Ping", "Ping", Utc::now());
        assert!(!chat.unread);
        assert_eq!(chat.last_message_preview.as_deref(), Some("Ping"));
        assert_eq!(record.conversation_id, "demo-chat-x");
    }

    #[test]
    fn demo_covers_the_sidebar_edge_cases() {
        let chats = demo_chats();
        assert!(chats.iter().any(|chat| chat.deleted));
        assert!(chats.iter().any(|chat| chat.title.len() > 40));
        assert!(chats.iter().filter(|chat| chat.unread).count() >= 3);
    }
}
