use chatsvc::{ThreadActivity, ThreadActivityKind};
use chrono::{DateTime, Datelike, Utc};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use store::{MemberRecord, MessageRecord, UNRESOLVED_NAME_PREFIX};

const MEMBERS_ADDED_TYPE: &str = "#microsoft.graph.membersAddedEventMessageDetail";
const MEMBERS_DELETED_TYPE: &str = "#microsoft.graph.membersDeletedEventMessageDetail";
const MEMBERS_LEFT_TYPE: &str = "#microsoft.graph.membersLeftEventMessageDetail";
const CHAT_RENAMED_TYPE: &str = "#microsoft.graph.chatRenamedEventMessageDetail";
const APP_INSTALLED_TYPE: &str = "#microsoft.graph.teamsAppInstalledEventMessageDetail";
const APP_REMOVED_TYPE: &str = "#microsoft.graph.teamsAppRemovedEventMessageDetail";
const MESSAGE_PINNED_TYPE: &str = "#microsoft.graph.messagePinnedEventMessageDetail";
const MESSAGE_UNPINNED_TYPE: &str = "#microsoft.graph.messageUnpinnedEventMessageDetail";
const PICTURE_CHANGED_TYPE: &str = "chatPictureChanged";
const RETENTION_DELETED_TYPE: &str = "retentionDeleted";
const EARLIER_HIDDEN_TYPE: &str = "earlierMessagesHidden";
const NAMES_CHANGED_TYPE: &str = "membersChangedTheirNames";
const NAMES_RESTORED_TYPE: &str = "originalNamesRestored";
const CHANNEL_SUFFIXES: [&str; 2] = ["@thread.tacv2", "@thread.skype"];
const DAY_SECONDS: i64 = 86_400;
const UNNAMED_APP: &str = "an app";

/// Whether the id alone tells that the conversation is a channel.
pub fn has_channel_id(conversation_id: &str) -> bool {
    CHANNEL_SUFFIXES
        .iter()
        .any(|suffix| conversation_id.ends_with(suffix))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum RosterChange {
    Added,
    Removed,
    Left,
    Renamed,
    AppAdded,
    Invited,
    MeetingNamed,
    AppRemoved,
    MessagePinned,
    MessageUnpinned,
    PictureChanged,
    /// A retention rule of the organization deleted older messages.
    RetentionDeleted,
    /// The messages from before the user joined stay hidden.
    EarlierHidden,
    /// People took another name for a meeting. `topic` is the new one when it was one person.
    NamesChanged,
    /// After the meeting everybody has the own name again.
    NamesRestored,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum SharedHistory {
    #[default]
    None,
    Days(u32),
    All,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RosterEvent {
    pub change: RosterChange,
    pub initiator_id: Option<String>,
    pub initiator_name: Option<String>,
    pub member_ids: Vec<String>,
    pub member_names: Vec<Option<String>>,
    /// Members the event names without an id, as a guest can be: not in `member_ids`.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub unknown_members: usize,
    #[serde(default)]
    pub history: SharedHistory,
    #[serde(default)]
    pub topic: Option<String>,
    #[serde(default)]
    pub app_name: Option<String>,
}

fn is_zero(count: &usize) -> bool {
    *count == 0
}

#[derive(Serialize, Deserialize)]
struct StoredRoster {
    roster: RosterEvent,
}

impl RosterEvent {
    pub fn from_graph(detail: &Value, created_at: Option<DateTime<Utc>>) -> Option<RosterEvent> {
        let kind = detail.get("@odata.type")?.as_str()?;
        let listed = detail
            .get("members")
            .and_then(Value::as_array)
            .map_or(0, Vec::len);
        let members: Vec<(String, Option<String>)> = detail
            .get("members")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(|member| {
                let user_id = member.get("id")?.as_str()?.to_owned();
                Some((user_id, display_name(member)))
            })
            .collect();
        let initiator = detail
            .pointer("/initiator/user")
            .or_else(|| detail.pointer("/initiator/application"));
        let initiator_id = initiator
            .and_then(|identity| identity.get("id"))
            .and_then(Value::as_str)
            .map(str::to_owned);
        let only_initiator =
            members.len() == 1 && initiator_id.as_deref() == Some(members[0].0.as_str());
        let change = match kind {
            MEMBERS_ADDED_TYPE => RosterChange::Added,
            MEMBERS_LEFT_TYPE => RosterChange::Left,
            MEMBERS_DELETED_TYPE if only_initiator => RosterChange::Left,
            MEMBERS_DELETED_TYPE => RosterChange::Removed,
            CHAT_RENAMED_TYPE => RosterChange::Renamed,
            APP_INSTALLED_TYPE => RosterChange::AppAdded,
            APP_REMOVED_TYPE => RosterChange::AppRemoved,
            MESSAGE_PINNED_TYPE => RosterChange::MessagePinned,
            MESSAGE_UNPINNED_TYPE => RosterChange::MessageUnpinned,
            PICTURE_CHANGED_TYPE => RosterChange::PictureChanged,
            RETENTION_DELETED_TYPE => RosterChange::RetentionDeleted,
            EARLIER_HIDDEN_TYPE => RosterChange::EarlierHidden,
            NAMES_CHANGED_TYPE => RosterChange::NamesChanged,
            NAMES_RESTORED_TYPE => RosterChange::NamesRestored,
            _ => return None,
        };
        let history = match change {
            RosterChange::Added => shared_history(
                detail
                    .get("visibleHistoryStartDateTime")
                    .and_then(Value::as_str),
                created_at,
            ),
            _ => SharedHistory::None,
        };
        let unknown_members = listed - members.len();
        let (member_ids, member_names) = members.into_iter().unzip();
        Some(RosterEvent {
            change,
            initiator_name: initiator.and_then(display_name),
            initiator_id,
            member_ids,
            member_names,
            unknown_members,
            history,
            topic: match change {
                RosterChange::Renamed => detail.get("chatDisplayName"),
                RosterChange::NamesChanged => detail.get("newDisplayName"),
                _ => None,
            }
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|topic| !topic.is_empty())
            .map(str::to_owned),
            app_name: matches!(change, RosterChange::AppAdded | RosterChange::AppRemoved)
                .then(|| detail.get("teamsAppDisplayName").and_then(Value::as_str))
                .flatten()
                .map(str::trim)
                .filter(|name| !name.is_empty())
                .map(str::to_owned),
        })
    }

    /// A change of members needs their names, and only chats show the other changes.
    pub fn has_a_line_in(&self, conversation_id: &str) -> bool {
        match self.change {
            RosterChange::Added
            | RosterChange::Removed
            | RosterChange::Left
            | RosterChange::Invited => !self.member_ids.is_empty(),
            _ => !has_channel_id(conversation_id),
        }
    }

    pub fn from_thread_activity(activity: &ThreadActivity) -> RosterEvent {
        let (change, member_ids, topic) = match &activity.kind {
            ThreadActivityKind::MembersJoined { member_ids } => {
                (RosterChange::Invited, member_ids.clone(), None)
            }
            ThreadActivityKind::TopicUpdated { topic } => {
                (RosterChange::MeetingNamed, Vec::new(), Some(topic.clone()))
            }
        };
        RosterEvent {
            change,
            initiator_id: activity.initiator_id.clone(),
            initiator_name: None,
            member_names: vec![None; member_ids.len()],
            member_ids,
            unknown_members: 0,
            history: SharedHistory::None,
            topic,
            app_name: None,
        }
    }

    pub fn from_json(json: &str) -> Option<RosterEvent> {
        serde_json::from_str::<StoredRoster>(json)
            .ok()
            .map(|stored| stored.roster)
    }

    pub fn to_json(&self) -> String {
        serde_json::to_string(&StoredRoster {
            roster: self.clone(),
        })
        .unwrap_or_default()
    }

    /// Teams names the person by the name from before the change, even when the id has another one.
    pub fn first_renamed(&self, name_of: impl Fn(Option<&str>, Option<&str>) -> String) -> String {
        match self.member_names.first() {
            Some(Some(before)) => before.clone(),
            _ => name_of(self.member_ids.first().map(String::as_str), None),
        }
    }

    /// Teams wording; `name_of` gets each user id with the name the event carries.
    pub fn text(&self, name_of: impl Fn(Option<&str>, Option<&str>) -> String) -> String {
        let initiator = name_of(self.initiator_id.as_deref(), self.initiator_name.as_deref());
        let initiator_among_others = self.change == RosterChange::Added
            && self.member_ids.len() > 1
            && self.initiator_id.is_some();
        let targets: Vec<String> = self
            .member_ids
            .iter()
            .zip(&self.member_names)
            .filter(|(user_id, _)| {
                !initiator_among_others || self.initiator_id.as_deref() != Some(user_id.as_str())
            })
            .map(|(user_id, name)| name_of(Some(user_id), name.as_deref()))
            .collect();
        let targets = join_targets(&targets);
        match self.change {
            RosterChange::Left => format!("{initiator} left the chat."),
            RosterChange::Renamed => match &self.topic {
                Some(topic) => format!("{initiator} changed the group name to {topic}."),
                None => format!("{initiator} removed the group name for this conversation."),
            },
            RosterChange::Removed => format!("{initiator} removed {targets} from the chat."),
            RosterChange::Invited if self.member_ids.len() == 1 => {
                format!("{targets} was invited to the meeting.")
            }
            RosterChange::Invited => format!("{targets} were invited to the meeting."),
            RosterChange::MeetingNamed => {
                format!(
                    "{initiator} named the meeting {}.",
                    self.topic.as_deref().unwrap_or_default()
                )
            }
            RosterChange::AppAdded => {
                let app = self.app_name.as_deref().unwrap_or(UNNAMED_APP);
                format!("{initiator} added {app} to the chat.")
            }
            RosterChange::AppRemoved => {
                let app = self.app_name.as_deref().unwrap_or(UNNAMED_APP);
                format!("{initiator} removed {app} from the chat.")
            }
            RosterChange::MessagePinned => format!("{initiator} pinned a message."),
            RosterChange::MessageUnpinned => format!("{initiator} unpinned a message."),
            RosterChange::PictureChanged => {
                format!("{initiator} changed the group profile picture.")
            }
            RosterChange::RetentionDeleted => {
                "We've deleted older messages due to your org's retention policy.".to_owned()
            }
            RosterChange::NamesChanged => {
                let first = self.first_renamed(&name_of);
                match (&self.topic, self.member_ids.len()) {
                    (Some(name), _) => format!("{first} changed their display name to {name}."),
                    (None, 2) => format!("{first} and 1 other changed their display names."),
                    (None, count) => format!(
                        "{first} and {} others changed their display names.",
                        count.saturating_sub(1)
                    ),
                }
            }
            RosterChange::NamesRestored => "Original display names have been restored.".to_owned(),
            RosterChange::EarlierHidden => {
                "You won't see messages that were sent before you joined the chat.".to_owned()
            }
            RosterChange::Added => match self.history {
                SharedHistory::None => format!("{initiator} added {targets} to the chat."),
                SharedHistory::All => {
                    format!("{initiator} added {targets} to the chat and shared all chat history.")
                }
                SharedHistory::Days(1) => format!(
                    "{initiator} added {targets} to the chat and shared chat history from the past day."
                ),
                SharedHistory::Days(days) => format!(
                    "{initiator} added {targets} to the chat and shared chat history from the past {days} days."
                ),
            },
        }
    }
}

pub fn thread_activity_record(conversation_id: &str, activity: &ThreadActivity) -> MessageRecord {
    MessageRecord {
        conversation_id: conversation_id.to_owned(),
        message_id: activity.message_id.clone(),
        created_at: activity.created_at,
        attachments_json: "[]".to_owned(),
        reactions_json: "[]".to_owned(),
        mentions_json: "[]".to_owned(),
        links_json: "[]".to_owned(),
        call_event_json: Some(RosterEvent::from_thread_activity(activity).to_json()),
        ..MessageRecord::default()
    }
}

pub fn roster_event(record: &MessageRecord) -> Option<RosterEvent> {
    RosterEvent::from_json(record.call_event_json.as_deref()?)
}

pub fn merge_members(members: &mut Vec<MemberRecord>, added: &[MemberRecord]) {
    for person in added {
        let known = members
            .iter()
            .any(|member| member.user_id.is_some() && member.user_id == person.user_id);
        if !known {
            members.push(person.clone());
        }
    }
}

fn join_targets(targets: &[String]) -> String {
    match targets {
        [] => String::new(),
        [only] => only.clone(),
        [first, second] => format!("{first} and {second}"),
        [first, rest @ ..] => format!("{first} and {} others", rest.len()),
    }
}

fn display_name(identity: &Value) -> Option<String> {
    identity
        .get("displayName")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|name| !name.is_empty() && !name.starts_with(UNRESOLVED_NAME_PREFIX))
        .map(str::to_owned)
}

fn shared_history(visible_from: Option<&str>, created_at: Option<DateTime<Utc>>) -> SharedHistory {
    let Some(visible_from) = visible_from.and_then(|text| DateTime::parse_from_rfc3339(text).ok())
    else {
        return SharedHistory::None;
    };
    if visible_from.year() <= 1 {
        return SharedHistory::All;
    }
    let Some(created_at) = created_at else {
        return SharedHistory::None;
    };
    let seconds = (created_at - visible_from.with_timezone(&Utc)).num_seconds();
    match (seconds + DAY_SECONDS / 2) / DAY_SECONDS {
        days if days >= 1 => SharedHistory::Days(u32::try_from(days).unwrap_or(u32::MAX)),
        _ => SharedHistory::None,
    }
}

#[cfg(test)]
mod tests {
    use chrono::TimeZone;
    use serde_json::json;

    use super::*;

    fn created() -> Option<DateTime<Utc>> {
        Some(Utc.with_ymd_and_hms(2026, 10, 17, 9, 0, 0).unwrap())
    }

    fn added(members: Value, visible_from: Value) -> RosterEvent {
        RosterEvent::from_graph(
            &json!({
                "@odata.type": MEMBERS_ADDED_TYPE,
                "visibleHistoryStartDateTime": visible_from,
                "members": members,
                "initiator": {"user": {"id": "me", "displayName": "Daniel"}},
            }),
            created(),
        )
        .unwrap()
    }

    fn plain_names(user_id: Option<&str>, name: Option<&str>) -> String {
        name.or(user_id).unwrap_or("Unknown").to_owned()
    }

    #[test]
    fn meeting_chat_activities_read_like_teams() {
        let activity = |kind| ThreadActivity {
            message_id: "1".into(),
            created_at: Utc::now(),
            initiator_id: Some("boss".into()),
            kind,
        };
        let invited = |ids: &[&str]| {
            RosterEvent::from_thread_activity(&activity(ThreadActivityKind::MembersJoined {
                member_ids: ids.iter().map(|id| (*id).to_owned()).collect(),
            }))
            .text(plain_names)
        };
        assert_eq!(invited(&["ann"]), "ann was invited to the meeting.");
        assert_eq!(
            invited(&["ann", "bob"]),
            "ann and bob were invited to the meeting."
        );
        assert_eq!(
            invited(&["ann", "bob", "cy"]),
            "ann and 2 others were invited to the meeting."
        );
        let named =
            RosterEvent::from_thread_activity(&activity(ThreadActivityKind::TopicUpdated {
                topic: "Tree service".into(),
            }));
        assert_eq!(
            named.text(plain_names),
            "boss named the meeting Tree service."
        );
        let record = thread_activity_record(
            "19:meeting_x@thread.v2",
            &activity(ThreadActivityKind::TopicUpdated {
                topic: "Tree service".into(),
            }),
        );
        assert_eq!(roster_event(&record), Some(named));
    }

    #[test]
    fn a_rename_reads_like_teams() {
        let renamed = |name: Value| {
            RosterEvent::from_graph(
                &json!({
                    "@odata.type": CHAT_RENAMED_TYPE,
                    "chatDisplayName": name,
                    "initiator": {"user": {"id": "me", "displayName": "Daniel"}},
                }),
                created(),
            )
            .unwrap()
        };
        let event = renamed(json!("Release crew"));
        assert_eq!(event.change, RosterChange::Renamed);
        assert_eq!(
            event.text(plain_names),
            "Daniel changed the group name to Release crew."
        );
        assert_eq!(RosterEvent::from_json(&event.to_json()).unwrap(), event);
        assert_eq!(
            renamed(json!(null)).text(plain_names),
            "Daniel removed the group name for this conversation."
        );
    }

    #[test]
    fn added_without_history_reads_like_teams() {
        let event = added(
            json!([{"id": "ann", "displayName": "Ann"}]),
            json!("2026-10-17T09:00:00Z"),
        );
        assert_eq!(event.history, SharedHistory::None);
        assert_eq!(event.text(plain_names), "Daniel added Ann to the chat.");
    }

    #[test]
    fn shared_history_is_all_or_rounded_days() {
        let all = added(json!([{"id": "ann"}]), json!("0001-01-01T00:00:00Z"));
        assert_eq!(all.history, SharedHistory::All);
        assert_eq!(
            all.text(plain_names),
            "Daniel added ann to the chat and shared all chat history."
        );
        let one = added(json!([{"id": "ann"}]), json!("2026-10-16T08:59:58Z"));
        assert_eq!(
            one.text(plain_names),
            "Daniel added ann to the chat and shared chat history from the past day."
        );
        let week = added(json!([{"id": "ann"}]), json!("2026-10-10T09:00:00Z"));
        assert_eq!(week.history, SharedHistory::Days(7));
    }

    #[test]
    fn targets_join_with_and_then_count_the_rest() {
        let two = added(json!([{"id": "ann"}, {"id": "bob"}]), Value::Null);
        assert_eq!(
            two.text(plain_names),
            "Daniel added ann and bob to the chat."
        );
        let four = added(
            json!([{"id": "ann"}, {"id": "bob"}, {"id": "cid"}, {"id": "dan"}]),
            Value::Null,
        );
        assert_eq!(
            four.text(plain_names),
            "Daniel added ann and 3 others to the chat."
        );
    }

    #[test]
    fn the_creator_of_a_chat_is_not_listed_among_the_added() {
        let event = RosterEvent {
            change: RosterChange::Added,
            initiator_id: Some("me".to_owned()),
            initiator_name: Some("Daniel".to_owned()),
            member_ids: vec!["me".to_owned(), "nr".to_owned()],
            member_names: vec![Some("Daniel".to_owned()), Some("Nataliia".to_owned())],
            unknown_members: 0,
            history: SharedHistory::None,
            topic: None,
            app_name: None,
        };
        let names = |_: Option<&str>, name: Option<&str>| name.unwrap_or_default().to_owned();
        assert_eq!(event.text(names), "Daniel added Nataliia to the chat.");
    }

    #[test]
    fn self_removal_is_leaving() {
        let detail = json!({
            "@odata.type": MEMBERS_DELETED_TYPE,
            "members": [{"id": "me"}],
            "initiator": {"user": {"id": "me", "displayName": "Daniel"}},
        });
        let event = RosterEvent::from_graph(&detail, created()).unwrap();
        assert_eq!(event.change, RosterChange::Left);
        assert_eq!(event.text(plain_names), "Daniel left the chat.");
        let mut removed = detail.clone();
        removed["members"] = json!([{"id": "ann", "displayName": "Ann"}]);
        let event = RosterEvent::from_graph(&removed, created()).unwrap();
        assert_eq!(event.text(plain_names), "Daniel removed Ann from the chat.");
    }

    #[test]
    fn stored_json_round_trips_and_is_not_a_call_event() {
        let event = added(json!([{"id": "ann"}]), Value::Null);
        let json = event.to_json();
        assert_eq!(RosterEvent::from_json(&json), Some(event));
        assert!(crate::CallEvent::from_json(&json).is_none());
        assert!(RosterEvent::from_json("{\"phase\":\"Ended\"}").is_none());
    }

    #[test]
    fn other_events_are_not_roster_changes() {
        let joined = json!({"@odata.type": "#microsoft.graph.membersJoinedEventMessageDetail"});
        assert!(RosterEvent::from_graph(&joined, created()).is_none());
    }

    #[test]
    fn merging_skips_known_members() {
        let member = |user_id: &str| MemberRecord {
            user_id: Some(user_id.to_owned()),
            display_name: user_id.to_owned(),
        };
        let mut members = vec![member("me"), member("ann")];
        merge_members(&mut members, &[member("ann"), member("bob")]);
        let ids: Vec<_> = members
            .iter()
            .filter_map(|record| record.user_id.clone())
            .collect();
        assert_eq!(ids, ["me", "ann", "bob"]);
    }

    #[test]
    fn an_installed_app_reads_like_teams() {
        let detail = json!({
            "@odata.type": APP_INSTALLED_TYPE,
            "teamsAppId": "app-1",
            "teamsAppDisplayName": "Jira",
            "initiator": {"user": {"id": "ann", "displayName": "Ann Example"}},
        });
        let event = RosterEvent::from_graph(&detail, created()).unwrap();
        assert_eq!(event.change, RosterChange::AppAdded);
        assert!(event.member_ids.is_empty());
        assert_eq!(
            event.text(plain_names),
            "Ann Example added Jira to the chat."
        );
    }
}
