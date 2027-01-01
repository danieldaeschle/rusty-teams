use chrono::{DateTime, Utc};
use graph::Chat;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use store::ChatWriting;

use super::message::graph_message_json;

pub(super) const ORGID_PREFIX: &str = "8:orgid:";
const ONE_ON_ONE_SUFFIX: &str = "@unq.gbl.spaces";
const OWNER_ROLE: &str = "admin";
const PICTURE_PREFIX: &str = "URL@";

/// A chat member before its name is known.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NativeMember {
    pub user_id: String,
    pub owner: bool,
    #[serde(default)]
    pub guest: bool,
    pub name: Option<String>,
}

impl NativeMember {
    /// An agent or bot: its id keeps the `28:` prefix people lose (`8:orgid:`).
    pub fn is_bot(&self) -> bool {
        store::is_bot_id(&self.user_id)
    }
}

/// Graph lists chats, meetings and 1:1s; channels, teams and the service streams stay out.
pub fn chat_type(conversation: &Value) -> Option<&'static str> {
    let id = conversation["id"].as_str()?;
    if id.ends_with(ONE_ON_ONE_SUFFIX) {
        return Some("oneOnOne");
    }
    let thread = &conversation["threadProperties"];
    match thread["productThreadType"].as_str() {
        Some("OneToOneChat") => return Some("oneOnOne"),
        Some("Meeting") => return Some("meeting"),
        Some("Chat") => return Some("group"),
        Some(_) => return None,
        None => {}
    }
    match thread["threadType"].as_str() {
        Some("chat") if id.starts_with("19:") => Some("group"),
        Some("meeting") => Some("meeting"),
        _ => None,
    }
}

/// The two user ids of a `19:{a}_{b}@unq.gbl.spaces` chat.
pub fn one_on_one_ids(chat_id: &str) -> Option<[String; 2]> {
    let pair = chat_id
        .strip_prefix("19:")?
        .strip_suffix(ONE_ON_ONE_SUFFIX)?;
    let (first, second) = pair.split_once('_')?;
    if first.is_empty()
        || second.is_empty()
        || second.contains('_')
        || first.contains(':')
        || second.contains(':')
    {
        return None;
    }
    Some([first.to_owned(), second.to_owned()])
}

pub fn thread_members(thread: &Value) -> Vec<NativeMember> {
    roster_members(thread["members"].as_array().map_or(&[], Vec::as_slice))
}

pub fn thread_bots(thread: &Value) -> Vec<NativeMember> {
    roster_bots(thread["members"].as_array().map_or(&[], Vec::as_slice))
}

/// The people on a roster. Bots stay out: this list also feeds the chat
/// title, the member count, read receipts, presence and calls.
pub fn roster_members(rows: &[Value]) -> Vec<NativeMember> {
    rows.iter()
        .filter_map(|member| {
            let user_id = member["id"].as_str()?.strip_prefix(ORGID_PREFIX)?;
            Some(NativeMember {
                user_id: user_id.to_owned(),
                owner: member["role"]
                    .as_str()
                    .is_some_and(|role| role.eq_ignore_ascii_case(OWNER_ROLE)),
                guest: member["role"]
                    .as_str()
                    .is_some_and(|role| role.eq_ignore_ascii_case("guest")),
                name: None,
            })
        })
        .collect()
}

/// The agents and bots on a roster, beside the people. Their names are not
/// on the roster; the bot profile lookup fills them in later.
pub fn roster_bots(rows: &[Value]) -> Vec<NativeMember> {
    rows.iter()
        .filter_map(|member| {
            let user_id = member["id"].as_str()?;
            store::is_bot_id(user_id).then(|| NativeMember {
                user_id: user_id.to_owned(),
                owner: false,
                guest: false,
                name: None,
            })
        })
        .collect()
}

pub fn graph_member(member: &NativeMember, email: Option<&str>) -> Value {
    json!({
        "id": member.user_id,
        "userId": member.user_id,
        "displayName": member.name,
        "email": email,
        "roles": if member.owner {
            vec!["owner"]
        } else if member.guest {
            vec!["guest"]
        } else {
            Vec::new()
        },
    })
}

/// A chat service conversation in the shape of a Graph chat with `members` and `lastMessagePreview`.
pub fn graph_chat(conversation: &Value, members: Vec<Value>, bots: Vec<Value>) -> Option<Chat> {
    let id = conversation["id"].as_str()?;
    let kind = chat_type(conversation)?;
    let thread = &conversation["threadProperties"];
    let created = millis_text(&thread["createdat"]);
    let read = chatsvc::ReadHorizon::from_conversation(conversation);
    let preview = preview(id, &conversation["lastMessage"]);
    let last_updated = preview
        .as_ref()
        .and_then(|preview| preview["createdDateTime"].as_str().map(str::to_owned))
        .or_else(|| created.clone());
    serde_json::from_value(json!({
        "id": id,
        "topic": thread["topic"].as_str().filter(|topic| !topic.trim().is_empty()),
        "chatType": kind,
        "createdDateTime": created,
        "lastUpdatedDateTime": last_updated,
        "lastChangeDateTime": millis_text(&conversation["lastUpdatedMessageVersion"]),
        "members": members,
        "bots": bots,
        "lastMessagePreview": preview,
        "viewpoint": {
            "lastMessageReadDateTime": read_time(read.consumed_until_ms),
            "isHidden": null,
            "bookmark": read.bookmark_changed_at().map(|changed_at| {
                json!({"unreadFrom": read.marked_unread_from(), "changedAt": changed_at})
            }),
        },
        "pictureUrl": group_picture(kind, thread),
        "pictureKnown": true,
        "threaded": thread["chatModalityType"].as_str() == Some("Conversational"),
        "request": chatsvc::is_chat_request(conversation),
        "writing": chat_writing(thread).map(ChatWriting::key),
        "writesAlways": writes_always(thread),
    }))
    .ok()
}

/// Teams locks the composer after leaving, and as the organizer set it for the chat of a meeting.
fn chat_writing(thread: &Value) -> Option<ChatWriting> {
    let thread = thread.as_object()?;
    let at = |key: &str| {
        let value = thread.get(key)?;
        value.as_i64().or_else(|| value.as_str()?.parse().ok())
    };
    if let (Some(joined), Some(left)) = (at("lastjoinat"), at("lastleaveat"))
        && joined < left
    {
        return Some(ChatWriting::NotMember);
    }
    let policy = thread.get("meetingChatPolicy").and_then(Value::as_str);
    Some(match policy {
        Some("ChatDisabled" | "ChatDisabledForDevice") => ChatWriting::Off,
        Some(
            "InMeeting"
            | "InMeetingAnonymousDisabled"
            | "InMeetingRestrictOrganizer"
            | "InMeetingAnonymousDisabledRestrictOrganizer",
        ) => ChatWriting::DuringMeeting,
        _ => ChatWriting::Open,
    })
}

fn writes_always(thread: &Value) -> Option<&str> {
    let policy = thread["meetingChatPolicy"].as_str()?;
    if policy.ends_with("RestrictOrganizer") {
        return None;
    }
    thread["creator"].as_str()?.strip_prefix(ORGID_PREFIX)
}

/// The picture set on a group chat: thread property `picture` is `URL@` and an AMS view of the uploaded image.
/// Only a trusted chat service image host is kept, since the url is fetched with the user's token.
fn group_picture(kind: &str, thread: &Value) -> Option<String> {
    if kind != "group" {
        return None;
    }
    let url = thread["picture"].as_str()?.strip_prefix(PICTURE_PREFIX)?;
    chatsvc::is_ams_object_url(url).then(|| url.to_owned())
}

/// One chat from the chat service aggregator (`teams/users/me/chats/{id}`), which also has the meeting link.
/// The aggregator also answers for a channel (`topic`) or a team (`space`) thread.
pub fn is_team_thread(aggregator_chat: &Value) -> bool {
    matches!(
        aggregator_chat["threadType"].as_str(),
        Some("topic" | "space")
    )
}

/// In the order of their numbers in Teams web.
const MEETING_TYPES: [&str; 6] = [
    "None",
    "Adhoc",
    "Scheduled",
    "Recurring",
    "Broadcast",
    "MeetNow",
];

pub fn graph_chat_from_aggregator(
    chat: &Value,
    members: Vec<Value>,
    bots: Vec<Value>,
) -> Option<Chat> {
    if is_team_thread(chat) {
        return None;
    }
    let id = chat["id"].as_str()?;
    let kind = if chat["isOneOnOne"].as_bool() == Some(true) || id.ends_with(ONE_ON_ONE_SUFFIX) {
        "oneOnOne"
    } else if chat["chatType"].as_str() == Some("meeting") {
        "meeting"
    } else {
        "group"
    };
    let preview = preview(id, &chat["lastMessage"]);
    let read_ms = chat
        .pointer("/consumptionHorizon/originalArrivalTime")
        .and_then(Value::as_i64)
        .unwrap_or(0);
    serde_json::from_value(json!({
        "id": id,
        "topic": chat["title"].as_str().filter(|topic| !topic.trim().is_empty() && kind != "oneOnOne"),
        "chatType": kind,
        "createdDateTime": chat["createdAt"].as_str().and_then(rfc3339),
        "lastUpdatedDateTime": preview.as_ref().and_then(|preview| preview["createdDateTime"].as_str().map(str::to_owned)),
        "members": members,
        "bots": bots,
        "lastMessagePreview": preview,
        "viewpoint": {"lastMessageReadDateTime": read_time(read_ms), "isHidden": null},
        "onlineMeetingInfo": {
            "joinWebUrl": chat.pointer("/meetingInformation/meetingJoinUrl"),
            "tenantId": meeting_info_text(chat, "tenantId"),
            "organizerId": meeting_info_text(chat, "organizerId"),
            "meetingType": meeting_type(&chat["meetingInformation"]["meetingType"]),
        },
    }))
    .ok()
}

fn meeting_type(value: &Value) -> Option<&str> {
    let numbered = value
        .as_u64()
        .and_then(|number| MEETING_TYPES.get(usize::try_from(number).ok()?).copied());
    numbered
        .or_else(|| value.as_str())
        .filter(|name| MEETING_TYPES.contains(name) && *name != "None")
}

fn meeting_info_text<'a>(chat: &'a Value, key: &str) -> Option<&'a str> {
    chat.pointer(&format!("/meetingInformation/{key}"))?
        .as_str()
        .filter(|value| !value.is_empty())
}

pub fn aggregator_members(chat: &Value) -> Vec<NativeMember> {
    chat["members"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|member| {
            let mri = member["mri"].as_str()?;
            // Work uses `8:orgid:…`; personal Teams Free uses `8:live:…`. Prefer the
            // chatsvc MRI strip so ids match message `from` / `imdisplayname` rows.
            // A bot keeps its `28:` prefix, which is how the rest tells it apart.
            let user_id = if store::is_bot_id(mri) {
                mri
            } else {
                chatsvc::graph_events::user_id(mri)
            };
            if user_id.is_empty() {
                return None;
            }
            Some(NativeMember {
                user_id: user_id.to_owned(),
                owner: member["role"]
                    .as_str()
                    .is_some_and(|role| role.eq_ignore_ascii_case(OWNER_ROLE)),
                guest: member["role"]
                    .as_str()
                    .is_some_and(|role| role.eq_ignore_ascii_case("guest")),
                // Personal CSA members often omit both; sync fills names from messages.
                name: member["friendlyName"]
                    .as_str()
                    .or_else(|| member["displayName"].as_str())
                    .map(str::trim)
                    .filter(|name| !name.is_empty())
                    .map(str::to_owned),
            })
        })
        .collect()
}

/// Graph previews every last message; one the record mapping skips still dates the chat.
fn preview(conversation_id: &str, last_message: &Value) -> Option<Value> {
    if last_message
        .as_object()
        .is_none_or(|object| object.is_empty())
    {
        return None;
    }
    graph_message_json(conversation_id, last_message).or_else(|| {
        let id = chatsvc::id_text(last_message.get("id")?)?;
        let time = [
            "originalarrivaltime",
            "originalArrivalTime",
            "composetime",
            "composeTime",
        ]
        .iter()
        .find_map(|key| last_message[*key].as_str())
        .and_then(rfc3339)?;
        Some(json!({"id": id, "messageType": "systemEventMessage", "createdDateTime": time}))
    })
}

fn read_time(millis: i64) -> Option<String> {
    (millis > 0)
        .then(|| DateTime::<Utc>::from_timestamp_millis(millis))
        .flatten()
        .map(|time| time.to_rfc3339())
}

fn millis_text(value: &Value) -> Option<String> {
    read_time(millis(value)?)
}

fn millis(value: &Value) -> Option<i64> {
    value.as_i64().or_else(|| value.as_str()?.parse().ok())
}

/// The time the chat service sorts its list by, newest first. Never before the last change of a
/// message.
pub fn sorted_by(conversation: &Value) -> Option<DateTime<Utc>> {
    DateTime::from_timestamp_millis(millis(&conversation["version"])?)
}

fn rfc3339(text: &str) -> Option<String> {
    DateTime::parse_from_rfc3339(text)
        .ok()
        .map(|time| time.with_timezone(&Utc).to_rfc3339())
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_chat_says_who_may_write() {
        let chat = |thread: Value| {
            let conversation = json!({"id": "19:meeting_a@thread.v2", "threadProperties": thread});
            let chat = super::graph_chat(&conversation, Vec::new(), Vec::new()).unwrap();
            let writing = |me: &str| crate::mapping::chat_record(&chat, me).writing.unwrap();
            [writing("organizer"), writing("guest")]
        };
        let meeting = |policy: &str| {
            chat(json!({
                "productThreadType": "Meeting",
                "creator": "8:orgid:organizer",
                "meetingChatPolicy": policy,
            }))
        };
        use store::ChatWriting::{DuringMeeting, NotMember, Off, Open};
        assert_eq!(meeting("ChatEnabled"), [Open, Open]);
        assert_eq!(meeting("ChatEnabledAnonymousDisabled"), [Open, Open]);
        assert_eq!(meeting("ChatDisabled"), [Off, Off]);
        assert_eq!(meeting("InMeeting"), [Open, DuringMeeting]);
        assert_eq!(
            meeting("InMeetingRestrictOrganizer"),
            [DuringMeeting, DuringMeeting]
        );
        let left = |joined: &str, left: &str| {
            chat(json!({"productThreadType": "Chat", "lastjoinat": joined, "lastleaveat": left}))[0]
        };
        assert_eq!(left("1790000000000", "1790000009000"), NotMember);
        assert_eq!(left("1790000009000", "1790000000000"), Open);
    }

    #[test]
    fn roster_members_keep_people_from_both_pages_and_bots_stay_beside_them() {
        let rows = [
            json!({"id":"8:orgid:self"}),
            json!({"id":"28:bot"}),
            json!({"id":"8:orgid:other"}),
        ];
        let people = super::roster_members(&rows);
        assert_eq!(
            people
                .iter()
                .map(|p| p.user_id.as_str())
                .collect::<Vec<_>>(),
            ["self", "other"]
        );
        let bots = super::roster_bots(&rows);
        assert_eq!(
            bots.iter().map(|p| p.user_id.as_str()).collect::<Vec<_>>(),
            ["28:bot"]
        );
        assert!(bots[0].is_bot());
    }

    #[test]
    fn aggregator_members_keep_the_bot_prefix() {
        let chat = json!({"members": [
            {"mri": "8:orgid:ann", "friendlyName": "Ann"},
            {"mri": "28:helper", "friendlyName": "Helper"},
        ]});
        let members = aggregator_members(&chat);
        assert_eq!(members[0].user_id, "ann");
        assert!(!members[0].is_bot());
        assert_eq!(members[1].user_id, "28:helper");
        assert!(members[1].is_bot());
        assert_eq!(members[1].name.as_deref(), Some("Helper"));
    }

    #[test]
    fn a_channel_thread_from_the_aggregator_is_no_chat() {
        let channel = json!({"id": "19:c@thread.skype", "threadType": "topic", "chatType": "chat", "isOneOnOne": false});
        assert!(is_team_thread(&channel));
        assert!(graph_chat_from_aggregator(&channel, Vec::new(), Vec::new()).is_none());
        let group = json!({"id": "19:g@thread.v2", "threadType": "chat", "chatType": "chat", "isOneOnOne": false});
        assert!(!is_team_thread(&group));
        assert!(graph_chat_from_aggregator(&group, Vec::new(), Vec::new()).is_some());
    }

    use serde_json::json;

    use super::*;
    use crate::mapping::chat_record;
    use store::ChatRecord;

    fn conversation(id: &str, product: &str) -> Value {
        json!({
            "id": id,
            "properties": {"consumptionhorizon": "1794474789021;1794474789021;1"},
            "threadProperties": {"productThreadType": product, "topic": "Plan", "createdat": "1790000000000"},
            "lastMessage": {
                "id": "1794474789021",
                "messagetype": "RichText/Html",
                "content": "<p>hi</p>",
                "from": "https://x/contacts/8:orgid:ann",
                "imdisplayname": "Ann",
                "originalarrivaltime": "2026-11-12T09:13:09.021Z",
            },
        })
    }

    #[test]
    fn channels_and_streams_are_not_chats() {
        assert_eq!(
            chat_type(&conversation("19:a@thread.tacv2", "TeamsStandardChannel")),
            None
        );
        assert_eq!(
            chat_type(&conversation("48:notifications", "StreamOfNotifications")),
            None
        );
        assert_eq!(
            chat_type(&conversation("19:a@thread.v2", "Meeting")),
            Some("meeting")
        );
        assert_eq!(
            chat_type(&json!({"id": "19:ann_bob@unq.gbl.spaces"})),
            Some("oneOnOne")
        );
    }

    #[test]
    fn a_read_chat_with_an_unread_bookmark_is_unread() {
        let record = |bookmark: &str| {
            let mut group = conversation("19:a@thread.v2", "Chat");
            group["properties"]["consumptionHorizonBookmark"] = json!(bookmark);
            chat_record(&graph_chat(&group, Vec::new(), Vec::new()).unwrap(), "me")
        };
        let marked = record("1794474789020;1794474999000;1794474789021");
        assert!(marked.unread);
        let millis = |time: Option<DateTime<Utc>>| time.unwrap().timestamp_millis();
        assert_eq!(millis(marked.last_read_at), 1794474789020);
        assert!(marked.marked_unread);
        assert_eq!(millis(marked.mark_changed_at), 1794474999000);

        let cleared = record("0;1794474999000;0");
        assert!(!cleared.unread);
        assert_eq!(millis(cleared.last_read_at), 1794474789021);
        assert!(!cleared.marked_unread);
        assert_eq!(millis(cleared.mark_changed_at), 1794474999000);
    }

    #[test]
    fn a_conversation_says_what_it_is_sorted_by() {
        for version in [json!(1794474999035i64), json!("1794474999035")] {
            let time = sorted_by(&json!({"version": version})).unwrap();
            assert_eq!(time.timestamp_millis(), 1794474999035);
        }
        assert_eq!(sorted_by(&json!({})), None);
    }

    #[test]
    fn a_group_chat_keeps_the_picture_it_set_from_a_chat_service_host() {
        let picture = "https://eu-prod.asyncgw.teams.microsoft.com/v1/objects/0-weu-d1-abc/views/avatar_fullsize";
        let mut group = conversation("19:a@thread.v2", "Chat");
        group["lastUpdatedMessageVersion"] = json!(1794474999021i64);
        group["threadProperties"]["picture"] = json!(format!("URL@{picture}"));
        let record = chat_record(&graph_chat(&group, Vec::new(), Vec::new()).unwrap(), "me");
        assert_eq!(record.picture_url.as_deref(), Some(picture));
        assert!(record.picture_known);
        assert_eq!(record.threaded, Some(false));
        group["threadProperties"]["chatModalityType"] = json!("Conversational");
        let chat = graph_chat(&group, Vec::new(), Vec::new()).unwrap();
        assert_eq!(chat.threaded, Some(true));
        let changed = chat.last_change_date_time.unwrap();
        assert_eq!(changed.timestamp_millis(), 1794474999021);

        group["threadProperties"]["picture"] =
            json!("URL@https://evil.example/v1/objects/x/views/avatar_fullsize");
        let record = chat_record(&graph_chat(&group, Vec::new(), Vec::new()).unwrap(), "me");
        assert_eq!(record.picture_url, None);
        group["threadProperties"]["picture"] =
            json!("URL@https://eu-prod.asyncgw.teams.microsoft.com/urlp/v1/url/content?url=x");
        let record = chat_record(&graph_chat(&group, Vec::new(), Vec::new()).unwrap(), "me");
        assert_eq!(record.picture_url, None);

        let mut meeting = conversation("19:m@thread.v2", "Meeting");
        meeting["threadProperties"]["picture"] = json!(format!("URL@{picture}"));
        assert_eq!(
            graph_chat(&meeting, Vec::new(), Vec::new())
                .unwrap()
                .picture_url,
            None
        );

        let plain = graph_chat(
            &conversation("19:b@thread.v2", "Chat"),
            Vec::new(),
            Vec::new(),
        )
        .unwrap();
        assert_eq!(plain.picture_url, None);
        assert!(plain.picture_known);
    }

    #[test]
    fn a_read_group_chat_maps_to_a_record() {
        let members = vec![
            graph_member(
                &NativeMember {
                    user_id: "me".into(),
                    owner: true,
                    guest: false,
                    name: Some("Me".into()),
                },
                None,
            ),
            graph_member(
                &NativeMember {
                    user_id: "ann".into(),
                    owner: false,
                    guest: false,
                    name: Some("Ann Example".into()),
                },
                None,
            ),
        ];
        let chat =
            graph_chat(&conversation("19:a@thread.v2", "Chat"), members, Vec::new()).unwrap();
        let record = chat_record(&chat, "me");
        assert_eq!(record.title, "Plan");
        assert_eq!(record.kind, "group");
        assert_eq!(record.member_summary, "Ann Example");
        assert_eq!(record.last_message_preview.as_deref(), Some("hi"));
        assert!(!record.unread);
        assert!(chat.members[0].is_owner());
    }

    #[test]
    fn an_unmapped_last_message_still_dates_the_chat() {
        let mut pinned = conversation("19:a@thread.v2", "Chat");
        pinned["lastMessage"]["messagetype"] = json!("ThreadActivity/PinnedItemsUpdate");
        let chat = graph_chat(&pinned, Vec::new(), Vec::new()).unwrap();
        assert!(chat.last_message_time().is_some());
    }

    fn meeting_with_last(last_message: Value) -> ChatRecord {
        let mut meeting = conversation("19:meeting_m@thread.v2", "Meeting");
        meeting["lastMessage"] = last_message;
        chat_record(&graph_chat(&meeting, Vec::new(), Vec::new()).unwrap(), "me")
    }

    #[test]
    fn a_listed_file_or_card_reads_like_the_opened_chat() {
        let file = meeting_with_last(json!({
            "id": "1794474789021",
            "messagetype": "RichText/Html",
            "content": "",
            "from": "https://x/contacts/8:orgid:ann",
            "imdisplayname": "Ann",
            "originalarrivaltime": "2026-11-12T09:13:09.021Z",
            "properties": {"files": "[{\"itemid\":\"f1\",\"fileName\":\"Plan.docx\",\"fileInfo\":{\"fileUrl\":\"https://x/Plan.docx\"}}]"},
        }));
        assert_eq!(file.last_message_preview.as_deref(), Some("Sent a file"));
        assert_eq!(file.last_message_sender_name.as_deref(), Some("Ann"));
        assert!(!file.keeps_stored_preview);

        let card = meeting_with_last(json!({
            "id": "1794474789022",
            "messagetype": "RichText/Media_Card",
            "content": "",
            "from": "https://x/contacts/28:bot",
            "originalarrivaltime": "2026-11-12T09:13:09.021Z",
            "properties": {"cards": [{"cardClientId": "c1", "content": {"type": "AdaptiveCard", "body": [{"type": "TextBlock", "text": "Meeting notes are ready"}]}}]},
        }));
        assert_eq!(
            card.last_message_preview.as_deref(),
            Some("Meeting notes are ready")
        );
    }

    #[test]
    fn events_without_a_line_keep_the_stored_one() {
        let event = |message_type: &str, content: &str| {
            meeting_with_last(json!({
                "id": "1794474789023",
                "messagetype": message_type,
                "content": content,
                "from": "https://x/contacts/8:orgid:ann",
                "originalarrivaltime": "2026-11-12T09:13:09.021Z",
            }))
        };
        let left = event(
            "ThreadActivity/MemberLeft",
            r#"{"members":[{"id":"8:orgid:ann","friendlyname":"Ann"}],"initiator":"8:orgid:ann"}"#,
        );
        let removed = event(
            "ThreadActivity/DeleteMember",
            "<deletemember><initiator>8:orgid:me</initiator><target>8:orgid:ann</target></deletemember>",
        );
        let renamed = event(
            "ThreadActivity/TopicUpdate",
            "<topicupdate><initiator>8:orgid:ann</initiator><value>Daily</value></topicupdate>",
        );
        let unknown = event("ThreadActivity/PinnedItemsUpdate", "");
        for record in [left, removed, renamed, unknown] {
            assert_eq!(record.last_message_preview, None);
            assert!(record.keeps_stored_preview, "{}", record.id);
            assert_eq!(record.preview_at, None);
        }

        let deleted = meeting_with_last(json!({
            "id": "1794474789024",
            "messagetype": "RichText/Html",
            "content": "",
            "from": "https://x/contacts/8:orgid:ann",
            "originalarrivaltime": "2026-11-12T09:13:09.021Z",
            "properties": {"deletetime": "1794474790000"},
        }));
        assert!(deleted.last_message_deleted);
        assert!(!deleted.keeps_stored_preview);
    }

    #[test]
    fn meeting_metadata_without_a_url_keeps_tenant_and_organizer() {
        let chat = json!({
            "id": "19:meeting_x@thread.v2",
            "chatType": "meeting",
            "meetingInformation": {
                "tenantId": "tenant-1",
                "organizerId": "organizer-1"
            },
            "members": []
        });
        let graph = graph_chat_from_aggregator(&chat, Vec::new(), Vec::new()).unwrap();
        let info = graph.online_meeting_info.unwrap();
        assert_eq!(info.join_web_url, None);
        assert_eq!(info.tenant_id.as_deref(), Some("tenant-1"));
        assert_eq!(info.organizer_id.as_deref(), Some("organizer-1"));
    }

    #[test]
    fn a_meeting_says_its_type_by_name_or_number() {
        let found = [
            json!("Recurring"),
            json!(2),
            json!(0),
            json!(9),
            json!(null),
        ]
        .map(|value| meeting_type(&value).map(str::to_owned));
        let named = |name: &str| Some(name.to_owned());
        assert_eq!(
            found,
            [named("Recurring"), named("Scheduled"), None, None, None]
        );
    }

    #[test]
    fn the_aggregator_chat_has_the_meeting_link() {
        let chat = json!({
            "id": "19:meeting_x@thread.v2",
            "chatType": "meeting",
            "title": "Daily",
            "members": [{"mri": "8:orgid:ann", "role": "Admin", "friendlyName": "Ann"}],
            "meetingInformation": {"meetingJoinUrl": "https://teams.microsoft.com/l/meetup-join/x"},
            "lastMessage": {"id": "1", "messageType": "Text", "content": "hi", "from": "8:orgid:ann", "originalArrivalTime": "2026-11-12T09:13:09.021Z"},
        });
        let members: Vec<Value> = aggregator_members(&chat)
            .iter()
            .map(|member| graph_member(member, None))
            .collect();
        let graph = graph_chat_from_aggregator(&chat, members, Vec::new()).unwrap();
        assert_eq!(graph.chat_type, "meeting");
        assert_eq!(graph.members[0].display_name.as_deref(), Some("Ann"));
        assert_eq!(
            graph.online_meeting_info.unwrap().join_web_url.as_deref(),
            Some("https://teams.microsoft.com/l/meetup-join/x")
        );
    }

    #[test]
    fn one_on_one_ids_split_the_pair() {
        assert_eq!(
            one_on_one_ids("19:ann_bob@unq.gbl.spaces"),
            Some(["ann".to_owned(), "bob".to_owned()])
        );
        assert_eq!(one_on_one_ids("19:a@thread.v2"), None);
        assert_eq!(one_on_one_ids("19:_bob@unq.gbl.spaces"), None);
        assert_eq!(one_on_one_ids("19:ann_@unq.gbl.spaces"), None);
        assert_eq!(one_on_one_ids("19:a_b_c@unq.gbl.spaces"), None);
        assert_eq!(one_on_one_ids("19:28:bot_ann@unq.gbl.spaces"), None);
        assert_eq!(one_on_one_ids("19:ann_8:orgid:bob@unq.gbl.spaces"), None);
    }
}
