use serde_json::Value;
use session::{Request, Session};

use crate::error::Result;
use crate::relay::ic3_scope;
use crate::signaling::{CHATSVC_REGION, MEETING_MESSAGE_ID, MeetingTarget, routed_url};

const LIVE_STATE_PREFIX: &str = "awareness_conversationLiveState";
const MEETING_PROPERTY: &str = "meeting";
const ACTIVE_STATUS: &str = "Active";
const MILLISECOND_EPOCH_FLOOR: i64 = 1_000_000_000_000;

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LiveAttendance {
    pub count: usize,
    pub people: Vec<LiveAttendee>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LiveAttendee {
    pub user_id: Option<String>,
    pub name: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LiveMeeting {
    pub subject: Option<String>,
    pub started_at: Option<i64>,
    pub attendance: LiveAttendance,
    pub thread_id: String,
    pub message_id: Option<String>,
    pub conversation_url: Option<String>,
    pub expiration: Option<i64>,
    pub organizer_id: Option<String>,
    pub tenant_id: Option<String>,
    pub meeting_code: Option<String>,
    pub passcode: Option<String>,
}

impl LiveMeeting {
    pub fn is_running(&self, now_unix: i64) -> bool {
        self.expiration.is_none_or(|expires| expires > now_unix)
    }

    /// A channel can host several meetings in parallel, one per post.
    pub fn prejoin_url(&self, target: &MeetingTarget) -> Option<String> {
        if self.thread_id != target.thread_id
            || self.message_id.as_deref().unwrap_or(MEETING_MESSAGE_ID)
                != target.message_id.as_deref().unwrap_or(MEETING_MESSAGE_ID)
            || !self
                .organizer_id
                .as_deref()?
                .eq_ignore_ascii_case(&target.organizer_id)
            || !self
                .tenant_id
                .as_deref()?
                .eq_ignore_ascii_case(&target.tenant_id)
        {
            return None;
        }
        routed_url(self.conversation_url.as_deref()?).ok()
    }

    pub fn target(&self) -> Option<MeetingTarget> {
        let meeting_data = self
            .meeting_code
            .as_ref()
            .map(|code| serde_json::json!({"meetingCode": code, "passcode": self.passcode}));
        Some(MeetingTarget {
            thread_id: self.thread_id.clone(),
            message_id: self.message_id.clone(),
            tenant_id: self.tenant_id.clone()?,
            organizer_id: self.organizer_id.clone()?,
            meeting_data,
        })
    }
}

fn as_object(value: &Value) -> Option<Value> {
    match value {
        Value::String(text) => serde_json::from_str(text).ok(),
        Value::Object(_) => Some(value.clone()),
        _ => None,
    }
}

fn epoch_seconds(value: &Value) -> Option<i64> {
    let raw = value.as_i64().or_else(|| value.as_str()?.parse().ok())?;
    Some(if raw >= MILLISECOND_EPOCH_FLOOR {
        raw / 1000
    } else {
        raw
    })
}

fn property_text(value: &Value, key: &str) -> Option<String> {
    value[key]
        .as_str()
        .filter(|text| !text.is_empty())
        .map(str::to_owned)
}

fn thread_properties(body: &Value) -> Value {
    let mut merged = serde_json::Map::new();
    for key in ["properties", "threadProperties"] {
        if let Some(properties) = body.get(key).and_then(Value::as_object) {
            merged.extend(properties.clone());
        }
    }
    Value::Object(merged)
}

pub fn live_meeting(thread_id: &str, properties: &Value, now_unix: i64) -> Option<LiveMeeting> {
    let meeting = properties.get(MEETING_PROPERTY).and_then(as_object);
    let entries = properties.as_object()?;
    entries
        .iter()
        .filter(|(key, _)| key.starts_with(LIVE_STATE_PREFIX))
        .filter_map(|(key, value)| {
            let state = as_object(value)?;
            if state["status"].as_str() != Some(ACTIVE_STATUS) {
                return None;
            }
            let expiration = epoch_seconds(&state["expiration"]);
            if expiration.is_some_and(|expires| expires <= now_unix) {
                return None;
            }
            let key_message_id = key
                .strip_prefix(LIVE_STATE_PREFIX)
                .and_then(|rest| rest.strip_prefix(':'))
                .filter(|id| !id.is_empty())
                .map(str::to_owned);
            let message_id = property_text(&state, "messageId").or(key_message_id);
            let info = &state["meetingInfo"];
            let fallback = meeting.as_ref();
            Some(LiveMeeting {
                subject: property_text(info, "subject")
                    .or_else(|| property_text(&state, "subject")),
                started_at: epoch_seconds(&state["startTime"])
                    .or_else(|| {
                        state["startTime"]
                            .as_str()?
                            .parse::<chrono::DateTime<chrono::Utc>>()
                            .ok()
                            .map(|time| time.timestamp())
                    })
                    .filter(|start| *start > 0 && *start <= now_unix),
                attendance: live_attendance(&state),
                thread_id: thread_id.to_owned(),
                message_id,
                conversation_url: property_text(&state, "conversationUrl"),
                expiration,
                organizer_id: property_text(info, "organizerId")
                    .or_else(|| fallback.and_then(|meeting| property_text(meeting, "organizerId"))),
                tenant_id: property_text(info, "tenantId")
                    .or_else(|| fallback.and_then(|meeting| property_text(meeting, "tenantId"))),
                meeting_code: property_text(&state["meetingData"], "meetingCode"),
                passcode: property_text(&state["meetingData"], "passcode"),
            })
        })
        .next()
}

fn live_attendance(state: &Value) -> LiveAttendance {
    let participants = state["participants"].as_array();
    let people = participants
        .into_iter()
        .flatten()
        .filter_map(|person| {
            let name = property_text(person, "displayName")?;
            let user_id = property_text(person, "mri")
                .and_then(|mri| mri.strip_prefix("8:orgid:").map(str::to_owned));
            Some(LiveAttendee { name, user_id })
        })
        .take(2)
        .collect();
    let count = state["participantCount"]
        .as_u64()
        .and_then(|n| usize::try_from(n).ok())
        .unwrap_or_else(|| participants.map_or(0, Vec::len));
    LiveAttendance { people, count }
}

pub async fn fetch_live_meeting(session: &Session, thread_id: &str) -> Result<Option<LiveMeeting>> {
    let url = chatsvc::endpoints::resolve(session).await.rewrite_url(
        &chatsvc::conversations::thread_url(CHATSVC_REGION, thread_id),
    );
    let response = session.send(Request::get(url), &ic3_scope()).await?;
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_secs() as i64);
    Ok(live_meeting(
        thread_id,
        &thread_properties(&response.body),
        now,
    ))
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    const NOW: i64 = 1_791_600_000;

    fn live_state(status: &str, expiration: i64) -> String {
        json!({
            "conversationUrl": "https://conv/1",
            "conversationId": "1",
            "status": status,
            "expiration": expiration,
            "conversationType": "scheduledMeeting",
            "meetingInfo": {"organizerId": "org-1", "tenantId": "tenant-1"},
            "meetingData": {"meetingCode": "123", "passcode": "pw"},
        })
        .to_string()
    }

    #[test]
    fn the_live_preview_uses_only_supplied_attendees_and_keeps_the_total() {
        let properties = json!({"awareness_conversationLiveState:42": {
            "status": "Active", "startTime": (NOW - 7320) * 1000,
            "meetingInfo": {"subject":"Design review"},
            "participantCount": 6,
            "participants": [{"displayName":"Alex","mri":"8:orgid:alex"}, {"displayName":"Sam"}]
        }});
        let meeting = live_meeting("channel", &properties, NOW).unwrap();
        assert_eq!(meeting.subject.as_deref(), Some("Design review"));
        assert_eq!(meeting.started_at, Some(NOW - 7320));
        assert_eq!(meeting.attendance.count, 6);
        assert_eq!(
            meeting.attendance.people[0].user_id.as_deref(),
            Some("alex")
        );
        assert_eq!(meeting.attendance.people[1].name, "Sam");
    }

    #[test]
    fn an_active_unexpired_state_is_a_running_meeting() {
        let properties =
            json!({"awareness_conversationLiveState:0": live_state("Active", NOW + 600)});
        let meeting = live_meeting("19:m@thread.v2", &properties, NOW).unwrap();
        assert_eq!(meeting.organizer_id.as_deref(), Some("org-1"));
        assert_eq!(meeting.conversation_url.as_deref(), Some("https://conv/1"));
        let target = meeting.target().unwrap();
        assert_eq!(target.thread_id, "19:m@thread.v2");
        assert_eq!(target.tenant_id, "tenant-1");
        assert_eq!(target.meeting_data.unwrap()["meetingCode"], "123");
    }

    #[test]
    fn prejoin_uses_the_running_conversation_only_for_the_matching_channel_post() {
        let properties = json!({"awareness_conversationLiveState:12345": {
            "status": "Active",
            "conversationUrl": "https://api.conv.skype.com/conv/42",
            "meetingInfo": {"organizerId": "org-1", "tenantId": "tenant-1"}
        }});
        let live = live_meeting("19:channel@thread.tacv2", &properties, NOW).unwrap();
        let mut target = live.target().unwrap();
        assert_eq!(
            live.prejoin_url(&target).as_deref(),
            Some(
                "https://api.flightproxy.teams.microsoft.com/api/v2/ep/api.conv.skype.com/conv/42"
            )
        );
        target.message_id = Some("67890".into());
        assert_eq!(live.prejoin_url(&target), None);
        target.message_id = None;
        assert_eq!(live.prejoin_url(&target), None);
    }

    #[test]
    fn prejoin_accepts_the_default_chat_anchor_and_rejects_foreign_urls() {
        let properties =
            json!({"awareness_conversationLiveState:0":live_state("Active", NOW + 600)});
        let mut live = live_meeting("19:meeting@thread.v2", &properties, NOW).unwrap();
        let mut target = live.target().unwrap();
        target.message_id = None;
        live.conversation_url =
            Some("https://api.flightproxy.teams.microsoft.com/api/v2/ep/conv/42".into());
        assert!(live.prejoin_url(&target).is_some());
        live.conversation_url = Some("https://example.com/conv/42".into());
        assert_eq!(live.prejoin_url(&target), None);
    }

    #[test]
    fn no_state_expired_or_ended_means_no_join_button() {
        assert!(live_meeting("t", &json!({}), NOW).is_none());
        assert!(live_meeting("t", &json!({"topic": "x"}), NOW).is_none());
        let expired = json!({"awareness_conversationLiveState:0": live_state("Active", NOW - 1)});
        assert!(live_meeting("t", &expired, NOW).is_none());
        let ended = json!({"awareness_conversationLiveState:0": live_state("Ended", NOW + 600)});
        assert!(live_meeting("t", &ended, NOW).is_none());
    }

    #[test]
    fn a_known_meeting_stops_running_when_it_expires() {
        let properties =
            json!({"awareness_conversationLiveState:0": live_state("Active", NOW + 600)});
        let meeting = live_meeting("t", &properties, NOW).unwrap();
        assert!(meeting.is_running(NOW + 599));
        assert!(!meeting.is_running(NOW + 600));
    }

    #[test]
    fn a_second_parallel_state_still_counts() {
        let properties = json!({
            "awareness_conversationLiveState:0": live_state("Ended", NOW + 600),
            "awareness_conversationLiveState:1": live_state("Active", NOW + 600),
        });
        assert!(live_meeting("t", &properties, NOW).is_some());
    }

    #[test]
    fn expiration_in_milliseconds_is_understood() {
        let properties =
            json!({"awareness_conversationLiveState": live_state("Active", (NOW + 600) * 1000)});
        assert!(live_meeting("t", &properties, NOW).is_some());
        let past =
            json!({"awareness_conversationLiveState": live_state("Active", (NOW - 600) * 1000)});
        assert!(live_meeting("t", &past, NOW).is_none());
    }

    #[test]
    fn meeting_info_falls_back_to_the_meeting_property() {
        let mut state: Value = serde_json::from_str(&live_state("Active", NOW + 600)).unwrap();
        state.as_object_mut().unwrap().remove("meetingInfo");
        let properties = json!({
            "awareness_conversationLiveState:0": state.to_string(),
            "meeting": json!({"organizerId": "org-2", "tenantId": "tenant-2"}).to_string(),
        });
        let meeting = live_meeting("t", &properties, NOW).unwrap();
        assert_eq!(meeting.organizer_id.as_deref(), Some("org-2"));
        assert_eq!(meeting.tenant_id.as_deref(), Some("tenant-2"));
    }

    #[test]
    fn without_organizer_or_tenant_there_is_no_join_target() {
        let state = json!({"status": "Active", "expiration": NOW + 600});
        let properties = json!({"awareness_conversationLiveState:0": state.to_string()});
        let meeting = live_meeting("t", &properties, NOW).unwrap();
        assert!(meeting.target().is_none());
    }

    #[test]
    fn thread_and_conversation_properties_merge() {
        let body = json!({
            "properties": {"a": 1},
            "threadProperties": {"awareness_conversationLiveState:0": live_state("Active", NOW + 600)},
        });
        let merged = thread_properties(&body);
        assert!(merged.get("a").is_some());
        assert!(live_meeting("t", &merged, NOW).is_some());
    }
}
