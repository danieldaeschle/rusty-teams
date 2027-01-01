use chrono::{DateTime, Utc};
use serde::Deserialize;

pub const UNKNOWN_USER_NAME: &str = "Unknown User";
/// Graph names a deleted account "?" in chat members.
const DELETED_USER_NAME: &str = "?";

#[derive(Debug, Clone, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct User {
    pub id: String,
    pub display_name: Option<String>,
    pub mail: Option<String>,
    pub user_principal_name: Option<String>,
    pub job_title: Option<String>,
    pub department: Option<String>,
}

#[derive(Debug, Clone, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct Member {
    pub id: Option<String>,
    pub user_id: Option<String>,
    pub tenant_id: Option<String>,
    pub display_name: Option<String>,
    pub email: Option<String>,
    #[serde(default)]
    pub roles: Vec<String>,
}

impl Member {
    pub fn is_owner(&self) -> bool {
        self.has_role("owner")
    }

    pub fn is_guest(&self) -> bool {
        self.has_role("guest")
    }

    fn has_role(&self, wanted: &str) -> bool {
        self.roles
            .iter()
            .any(|role| role.eq_ignore_ascii_case(wanted))
    }

    pub fn name(&self) -> &str {
        [&self.display_name, &self.email]
            .into_iter()
            .flatten()
            .map(|name| name.trim())
            .find(|name| !name.is_empty() && *name != DELETED_USER_NAME)
            .unwrap_or(UNKNOWN_USER_NAME)
    }
}

#[derive(Debug, Clone, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct Identity {
    pub id: Option<String>,
    pub display_name: Option<String>,
    #[serde(default)]
    pub conversation_identity_type: Option<String>,
}

#[derive(Debug, Clone, Deserialize, PartialEq, Default)]
pub struct Sender {
    pub user: Option<Identity>,
    pub application: Option<Identity>,
    pub tag: Option<Identity>,
    pub conversation: Option<Identity>,
}

impl Sender {
    pub fn display_name(&self) -> Option<&str> {
        [&self.user, &self.application, &self.tag, &self.conversation]
            .into_iter()
            .flatten()
            .find_map(|identity| identity.display_name.as_deref())
    }

    pub fn target_id(&self) -> Option<&str> {
        [&self.user, &self.application, &self.tag, &self.conversation]
            .into_iter()
            .flatten()
            .find_map(|identity| identity.id.as_deref())
    }

    pub fn is_group(&self) -> bool {
        self.tag.is_some() || self.conversation.is_some()
    }

    /// "tag", or the conversation type of a group mention: "channel", "team" or "chat".
    pub fn group_kind(&self) -> Option<&str> {
        if self.tag.is_some() {
            return Some("tag");
        }
        self.conversation
            .as_ref()
            .and_then(|conversation| conversation.conversation_identity_type.as_deref())
    }

    pub fn user_id(&self) -> Option<&str> {
        self.user.as_ref().and_then(|user| user.id.as_deref())
    }

    pub fn application_id(&self) -> Option<&str> {
        self.application
            .as_ref()
            .and_then(|application| application.id.as_deref())
    }
}

#[derive(Debug, Clone, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct Body {
    pub content_type: String,
    pub content: Option<String>,
}

#[derive(Debug, Clone, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct Attachment {
    pub id: Option<String>,
    pub content_type: Option<String>,
    pub content_url: Option<String>,
    pub name: Option<String>,
    pub content: Option<String>,
    pub teams_app_id: Option<String>,
}

#[derive(Debug, Clone, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct Reaction {
    pub reaction_type: String,
    pub created_date_time: Option<DateTime<Utc>>,
    pub user: Option<Sender>,
}

#[derive(Debug, Clone, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct Mention {
    pub id: Option<i64>,
    pub mention_text: Option<String>,
    pub mentioned: Option<Sender>,
    /// Ours, not Graph's: contact info of a person, who is not notified.
    #[serde(default)]
    pub shared_contact: bool,
}

#[derive(Debug, Clone, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct Message {
    pub id: String,
    pub message_type: Option<String>,
    pub created_date_time: Option<DateTime<Utc>>,
    pub last_modified_date_time: Option<DateTime<Utc>>,
    pub last_edited_date_time: Option<DateTime<Utc>>,
    pub deleted_date_time: Option<DateTime<Utc>>,
    pub is_deleted: Option<bool>,
    pub reply_to_id: Option<String>,
    pub subject: Option<String>,
    pub importance: Option<String>,
    pub from: Option<Sender>,
    pub body: Option<Body>,
    pub event_detail: Option<serde_json::Value>,
    #[serde(default)]
    pub attachments: Vec<Attachment>,
    #[serde(default)]
    pub reactions: Vec<Reaction>,
    #[serde(default)]
    pub mentions: Vec<Mention>,
    #[serde(default)]
    pub replies: Vec<Message>,
    /// A reply that was sent to the chat as well as to its thread. Graph does not say it; the
    /// chat service does.
    #[serde(default)]
    pub shared_in_main: bool,
}

impl Message {
    pub fn is_deleted(&self) -> bool {
        self.deleted_date_time.is_some() || self.is_deleted == Some(true)
    }
}

#[derive(Debug, Clone, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct ChatViewpoint {
    pub last_message_read_date_time: Option<DateTime<Utc>>,
    pub is_hidden: Option<bool>,
    /// Graph does not send this; the chat service does.
    #[serde(default)]
    pub bookmark: Option<ReadBookmark>,
}

/// Teams' "Mark as unread" on a chat, or the trace of one that is gone.
#[derive(Debug, Clone, Copy, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct ReadBookmark {
    /// `None`: the chat is not marked any more.
    pub unread_from: Option<DateTime<Utc>>,
    pub changed_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct Chat {
    pub id: String,
    pub topic: Option<String>,
    pub chat_type: String,
    pub created_date_time: Option<DateTime<Utc>>,
    pub last_updated_date_time: Option<DateTime<Utc>>,
    /// When any message last changed, also by an edit or a deletion; only the chat service says so.
    #[serde(default)]
    pub last_change_date_time: Option<DateTime<Utc>>,
    #[serde(default)]
    pub members: Vec<Member>,
    /// Agents and bots in the chat, beside the people in `members`. Graph does
    /// not send this; the chat service roster fills it.
    #[serde(default)]
    pub bots: Vec<Member>,
    pub last_message_preview: Option<Message>,
    pub viewpoint: Option<ChatViewpoint>,
    #[serde(default)]
    pub online_meeting_info: Option<OnlineMeetingInfo>,
    /// The group chat's own picture (an AMS view), from the chat service; Graph has no chat photos.
    #[serde(default)]
    pub picture_url: Option<String>,
    /// Whether the source says if the chat has a picture: `false` keeps the one stored before.
    #[serde(default)]
    pub picture_known: bool,
    /// Whether messages have threads here; only the chat service says so.
    #[serde(default)]
    pub threaded: Option<bool>,
    /// Whether the chat waits for the account to accept or block it; only the chat service says so.
    #[serde(default)]
    pub request: Option<bool>,
    /// The key of the store's `ChatWriting`; only the chat service says so.
    #[serde(default)]
    pub writing: Option<String>,
    /// Who may write in the chat of a meeting also outside it: its organizer.
    #[serde(default)]
    pub writes_always: Option<String>,
}

#[derive(Debug, Clone, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct OnlineMeetingInfo {
    pub join_web_url: Option<String>,
    #[serde(default)]
    pub tenant_id: Option<String>,
    #[serde(default)]
    pub organizer_id: Option<String>,
    /// `Scheduled`, `Recurring`, `MeetNow` and so on. Only the Teams chat service tells it.
    #[serde(default)]
    pub meeting_type: Option<String>,
}

impl Chat {
    pub fn title(&self, my_user_id: &str) -> String {
        if let Some(topic) = self.topic.as_deref().filter(|topic| !topic.is_empty()) {
            return topic.to_owned();
        }
        let names: Vec<&str> = self
            .members
            .iter()
            .filter(|member| member.user_id.as_deref() != Some(my_user_id))
            // A bot in a group chat does not name it; a 1:1 bot chat keeps its name.
            .filter(|member| {
                self.chat_type.eq_ignore_ascii_case("oneOnOne")
                    || !member
                        .user_id
                        .as_deref()
                        .is_some_and(|id| id.starts_with("28:"))
            })
            .chain(self.named_partner_bots())
            .map(Member::name)
            .collect();
        if names.is_empty() {
            self.preview_sender_name(my_user_id)
                .unwrap_or("(only you)")
                .to_owned()
        } else {
            names.join(", ")
        }
    }

    /// The bot a 1:1 chat is with, when only `bots` lists it and its name is known.
    pub fn named_partner_bots(&self) -> impl Iterator<Item = &Member> {
        let one_on_one = self.chat_type.eq_ignore_ascii_case("oneOnOne");
        self.bots.iter().filter(move |bot| {
            one_on_one
                && (bot.display_name.as_deref()).is_some_and(|name| !name.trim().is_empty())
                && !(self.members.iter()).any(|member| member.user_id == bot.user_id)
        })
    }

    /// The other side of a 1:1 chat that Graph lists without a member, such as a bot, read from the `19:{a}_{b}@unq.gbl.spaces` id.
    pub fn memberless_partner_id(&self, my_user_id: &str) -> Option<&str> {
        if !self.chat_type.eq_ignore_ascii_case("oneOnOne")
            || self
                .members
                .iter()
                .any(|member| member.user_id.as_deref() != Some(my_user_id))
        {
            return None;
        }
        let pair = self
            .id
            .strip_prefix("19:")?
            .strip_suffix("@unq.gbl.spaces")?;
        let (first, second) = pair.split_once('_')?;
        match (first == my_user_id, second == my_user_id) {
            (true, false) => Some(second),
            (false, true) => Some(first),
            _ => None,
        }
        .filter(|partner| !partner.is_empty())
    }

    fn preview_sender_name(&self, my_user_id: &str) -> Option<&str> {
        let sender = self.last_message_preview.as_ref()?.from.as_ref()?;
        let application = sender
            .application
            .as_ref()
            .and_then(|identity| identity.display_name.as_deref());
        let other_user = sender
            .user
            .as_ref()
            .filter(|identity| identity.id.as_deref() != Some(my_user_id))
            .and_then(|identity| identity.display_name.as_deref());
        application.or(other_user).filter(|name| !name.is_empty())
    }

    pub fn last_message_time(&self) -> Option<DateTime<Utc>> {
        self.last_message_preview
            .as_ref()
            .and_then(|preview| preview.created_date_time)
    }
}

#[derive(Debug, Clone, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct Team {
    pub id: String,
    pub display_name: String,
}

#[derive(Debug, Clone, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct Tag {
    pub id: String,
    pub display_name: String,
    pub member_count: Option<u32>,
}

#[derive(Debug, Clone, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct Channel {
    pub id: String,
    pub display_name: String,
    #[serde(default, deserialize_with = "membership_type")]
    pub membership_type: Option<String>,
}

/// Graph names a shared channel `unknownFutureValue` unless a request asks for later enum values:
/// `shared` is the only one behind that sentinel.
fn membership_type<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<String>, D::Error> {
    let kind = Option::<String>::deserialize(deserializer)?;
    Ok(kind.map(|kind| match kind.as_str() {
        "unknownFutureValue" => "shared".to_owned(),
        _ => kind,
    }))
}

/// A channel of another team that is shared with a team of the user.
#[derive(Debug, Clone, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct IncomingChannel {
    pub id: String,
    pub display_name: String,
    #[serde(rename = "@odata.id")]
    pub odata_id: Option<String>,
}

impl IncomingChannel {
    /// The team that owns the channel: its messages and files are only found under that one.
    pub fn host_team_id(&self) -> Option<&str> {
        let (_, after) = self.odata_id.as_deref()?.split_once("/teams/")?;
        after.split('/').next().filter(|id| !id.is_empty())
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Photo {
    pub bytes: Vec<u8>,
    pub content_type: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Presence {
    pub user_id: String,
    pub availability: String,
    pub activity: Option<String>,
    pub out_of_office: bool,
}
