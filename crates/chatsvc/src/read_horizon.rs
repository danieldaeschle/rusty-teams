use chrono::{DateTime, Utc};
use serde_json::Value;

pub const PROPERTY_NAME: &str = "consumptionhorizon";
pub const BOOKMARK_PROPERTY_NAME: &str = "consumptionHorizonBookmark";
/// The channel's horizon for the replies of its threads ("reply chain consumption horizon").
pub const REPLY_CHAIN_PROPERTY_NAME: &str = "rclch";

/// Read state of one conversation as chatsvc lists it, judged like the Teams worker (`hasUnreadMessages`).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ReadHorizon {
    pub consumed_until_ms: i64,
    pub bookmark_ms: i64,
    pub bookmark_timestamp_ms: i64,
    pub bookmark_message_set: bool,
    pub last_message_ms: i64,
    pub last_message_from: Option<String>,
}

impl ReadHorizon {
    /// The bookmark this app has just set, as a listing will show it.
    pub fn set_bookmark(&mut self, bookmark: &str) {
        let bookmark = parse_horizon(Some(bookmark));
        self.bookmark_ms = bookmark.arrival_ms;
        self.bookmark_timestamp_ms = bookmark.timestamp_ms;
        self.bookmark_message_set = bookmark.message_set;
    }

    pub fn from_conversation(conversation: &Value) -> Self {
        let properties = &conversation["properties"];
        let horizon = parse_horizon(properties["consumptionhorizon"].as_str());
        let bookmark = parse_horizon(properties["consumptionHorizonBookmark"].as_str());
        let last_message = &conversation["lastMessage"];
        ReadHorizon {
            consumed_until_ms: horizon.arrival_ms,
            bookmark_ms: bookmark.arrival_ms,
            bookmark_timestamp_ms: bookmark.timestamp_ms,
            bookmark_message_set: bookmark.message_set,
            last_message_ms: last_message_ms(conversation),
            last_message_from: last_message["from"]
                .as_str()
                .and_then(|from| from.rsplit('/').next())
                .filter(|from| !from.is_empty())
                .map(str::to_owned),
        }
    }

    pub fn read_until_ms(&self, app_horizon_ms: i64) -> i64 {
        self.consumed_until_ms.max(app_horizon_ms)
    }

    pub fn is_unread(&self, my_user_id: &str) -> bool {
        self.is_unread_after(my_user_id, 0)
    }

    /// `app_horizon_ms` is the `appConsumptionHorizon` entry of the conversation's app ("Mark all as read").
    pub fn is_unread_after(&self, my_user_id: &str, app_horizon_ms: i64) -> bool {
        let app_horizon_set = app_horizon_ms > 0;
        let bookmark_cleared = app_horizon_set && app_horizon_ms >= self.bookmark_timestamp_ms;
        let bookmark_ms = if bookmark_cleared {
            0
        } else {
            self.bookmark_ms
        };
        if bookmark_ms != 0 && self.bookmark_message_set {
            return true;
        }
        let consumed_until_ms = self.read_until_ms(app_horizon_ms);
        let unread = bookmark_ms != 0 || self.last_message_ms > consumed_until_ms;
        let from_me = self
            .last_message_from
            .as_deref()
            .is_some_and(|from| !my_user_id.is_empty() && from.contains(my_user_id));
        unread && !from_me
    }

    /// The user's "Mark as unread": the chat is unread from this time on.
    pub fn marked_unread_from(&self) -> Option<DateTime<Utc>> {
        let is_marked = self.bookmark_ms != 0 && self.bookmark_message_set;
        is_marked
            .then(|| DateTime::from_timestamp_millis(self.bookmark_ms))
            .flatten()
    }

    /// When the user last marked the chat as unread, or read it and so removed the mark.
    pub fn bookmark_changed_at(&self) -> Option<DateTime<Utc>> {
        (self.bookmark_timestamp_ms > 0)
            .then(|| DateTime::from_timestamp_millis(self.bookmark_timestamp_ms))
            .flatten()
    }

    pub fn last_message_at(&self) -> Option<DateTime<Utc>> {
        (self.last_message_ms > 0)
            .then(|| DateTime::from_timestamp_millis(self.last_message_ms))
            .flatten()
    }
}

/// The value Teams writes when a conversation is read: last arrival time, now, client message id.
pub fn read_up_to(last_message_at: DateTime<Utc>, now: DateTime<Utc>) -> String {
    format!(
        "{};{};0",
        last_message_at.timestamp_millis(),
        now.timestamp_millis()
    )
}

/// What Teams web writes to the channel's `consumptionhorizon` a moment after a reply that also
/// goes to the channel: one millisecond after the arrival of the reply, now, and the
/// `clientmessageid` of the reply.
pub fn read_after_channel_reply(
    reply_arrived_at: DateTime<Utc>,
    now: DateTime<Utc>,
    client_message_id: &str,
) -> String {
    format!(
        "{};{};{client_message_id}",
        reply_arrived_at.timestamp_millis() + 1,
        now.timestamp_millis()
    )
}

/// What Teams web writes to `rclch` after a reply: the arrival time of that reply, now, and the
/// `clientmessageid` of the reply (part 1 equals the `ch` written just before it, part 3 is the
/// id the reply was sent with).
pub fn reply_chain_horizon(
    reply_arrived_at: DateTime<Utc>,
    now: DateTime<Utc>,
    client_message_id: &str,
) -> String {
    format!(
        "{};{};{client_message_id}",
        reply_arrived_at.timestamp_millis(),
        now.timestamp_millis()
    )
}

/// Teams' unread bookmark on a message: one millisecond before its arrival, now, its id.
pub fn bookmark_at(
    message_arrived_at: DateTime<Utc>,
    message_id: &str,
    now: DateTime<Utc>,
) -> String {
    format!(
        "{};{};{message_id}",
        message_arrived_at.timestamp_millis() - 1,
        now.timestamp_millis()
    )
}

/// The value Teams writes to clear the bookmark when a conversation is read.
pub fn cleared_bookmark(now: DateTime<Utc>) -> String {
    format!("0;{};0", now.timestamp_millis())
}

struct ParsedHorizon {
    arrival_ms: i64,
    timestamp_ms: i64,
    message_set: bool,
}

fn parse_horizon(text: Option<&str>) -> ParsedHorizon {
    let parts: Vec<&str> = text.unwrap_or_default().split(';').collect();
    let number = |part: &str| part.trim().parse::<i64>().ok();
    let unset = ParsedHorizon {
        arrival_ms: 0,
        timestamp_ms: 0,
        message_set: false,
    };
    let [arrival, timestamp, message_id] = parts.as_slice() else {
        return unset;
    };
    let message_id = message_id.trim();
    match (number(arrival), number(timestamp)) {
        (Some(arrival_ms), Some(timestamp_ms)) if !message_id.is_empty() => ParsedHorizon {
            arrival_ms,
            timestamp_ms,
            message_set: message_id != "0",
        },
        _ => unset,
    }
}

fn last_message_ms(conversation: &Value) -> i64 {
    if let Some(time) = conversation["lastMessageTimeUtc"].as_i64() {
        return time;
    }
    conversation["lastMessage"]["originalarrivaltime"]
        .as_str()
        .and_then(|text| DateTime::parse_from_rfc3339(text).ok())
        .map_or(0, |time| time.timestamp_millis())
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    const ME: &str = "8:orgid:me";

    fn conversation(
        horizon: Option<&str>,
        bookmark: Option<&str>,
        last: Option<(&str, &str)>,
    ) -> Value {
        json!({
            "id": "19:channel@thread.skype",
            "properties": {
                "consumptionhorizon": horizon,
                "consumptionHorizonBookmark": bookmark,
            },
            "lastMessage": last.map(|(arrival, from)| json!({
                "originalarrivaltime": arrival,
                "from": format!("https://teams.cloud.microsoft/api/chatsvc/emea/v1/users/ME/contacts/{from}"),
            })).unwrap_or_else(|| json!({})),
        })
    }

    fn unread(value: &Value) -> bool {
        ReadHorizon::from_conversation(value).is_unread(ME)
    }

    #[test]
    fn message_after_the_horizon_is_unread() {
        let value = conversation(
            Some("1791884440747;1791885752824;1131155174560809354"),
            None,
            Some(("2026-10-16T09:42:25.6780000Z", "8:orgid:other")),
        );
        assert!(unread(&value));
    }

    #[test]
    fn message_at_or_before_the_horizon_is_read() {
        let value = conversation(
            Some("1792171970947;1792171971513;1792171970879"),
            Some(""),
            Some(("2026-10-16T17:32:50.9470000Z", "8:orgid:other")),
        );
        assert!(!unread(&value));
    }

    #[test]
    fn missing_horizon_counts_every_message_as_unread() {
        let value = conversation(None, None, Some(("2026-10-16T20:30:58.901Z", "28:bot")));
        assert!(unread(&value));
    }

    #[test]
    fn channel_without_messages_is_read() {
        assert!(!unread(&conversation(None, None, None)));
    }

    #[test]
    fn own_last_message_is_read() {
        let value = conversation(Some("1;2;3"), None, Some(("2026-10-16T09:42:25.678Z", ME)));
        assert!(!unread(&value));
    }

    #[test]
    fn bookmark_with_a_message_marks_unread_even_for_own_message() {
        let value = conversation(
            Some("1792171970947;1792171971513;1"),
            Some("1792171970000;1792171971513;42"),
            Some(("2026-10-16T17:32:50.9470000Z", ME)),
        );
        assert!(unread(&value));
    }

    #[test]
    fn empty_bookmark_from_teams_is_ignored() {
        let value = conversation(
            Some("1792171970947;1792171971513;1"),
            Some("0;1697436994849;0"),
            Some(("2026-10-16T17:32:50.9470000Z", "8:orgid:other")),
        );
        assert!(!unread(&value));
    }

    #[test]
    fn only_a_bookmark_with_a_message_is_a_mark_as_unread() {
        let millis = |time: Option<DateTime<Utc>>| time.map(|time| time.timestamp_millis());
        for (bookmark, unread_from, changed_at) in [
            (
                Some("1792171970000;1792171971513;42"),
                Some(1792171970000),
                Some(1792171971513),
            ),
            (Some("0;1697436994849;0"), None, Some(1697436994849)),
            (Some("garbage"), None, None),
            (None, None, None),
        ] {
            let read = ReadHorizon::from_conversation(&conversation(None, bookmark, None));
            assert_eq!(
                millis(read.marked_unread_from()),
                unread_from,
                "{bookmark:?}"
            );
            assert_eq!(
                millis(read.bookmark_changed_at()),
                changed_at,
                "{bookmark:?}"
            );
        }
    }

    #[test]
    fn malformed_horizon_counts_as_none() {
        let value = conversation(
            Some("garbage"),
            None,
            Some(("2026-10-16T09:42:25.678Z", "8:orgid:other")),
        );
        assert!(unread(&value));
    }

    #[test]
    fn app_horizon_reads_everything_that_arrived_before_it() {
        let value = conversation(
            Some("1791884440747;1791885752824;1"),
            None,
            Some(("2026-10-16T09:42:25.6780000Z", "8:orgid:other")),
        );
        let horizon = ReadHorizon::from_conversation(&value);
        assert!(horizon.is_unread_after(ME, 0));
        assert!(horizon.is_unread_after(ME, horizon.last_message_ms - 1));
        assert!(!horizon.is_unread_after(ME, horizon.last_message_ms));
    }

    #[test]
    fn app_horizon_clears_an_older_bookmark_only() {
        let value = conversation(
            Some("1792171970947;1792171971513;1"),
            Some("1792171970000;1792171971513;42"),
            Some(("2026-10-16T17:32:50.9470000Z", "8:orgid:other")),
        );
        let horizon = ReadHorizon::from_conversation(&value);
        assert!(horizon.is_unread_after(ME, 1792171971512));
        assert!(!horizon.is_unread_after(ME, 1792171971513));
    }

    #[test]
    fn read_value_carries_the_last_arrival_and_now() {
        let last = DateTime::from_timestamp_millis(1792182658901).unwrap();
        let now = DateTime::from_timestamp_millis(1792190000000).unwrap();
        assert_eq!(read_up_to(last, now), "1792182658901;1792190000000;0");
    }

    #[test]
    fn the_channel_horizon_after_a_reply_is_one_millisecond_past_it_with_its_client_message_id() {
        let arrived = DateTime::from_timestamp_millis(1792182658901).unwrap();
        let now = DateTime::from_timestamp_millis(1792182659764).unwrap();
        assert_eq!(
            read_after_channel_reply(arrived, now, "1792182658777"),
            "1792182658902;1792182659764;1792182658777"
        );
    }

    #[test]
    fn reply_chain_value_carries_the_reply_time_now_and_the_client_message_id() {
        let arrived = DateTime::from_timestamp_millis(1792182658901).unwrap();
        let now = DateTime::from_timestamp_millis(1792190000000).unwrap();
        assert_eq!(
            reply_chain_horizon(arrived, now, "1792182658777"),
            "1792182658901;1792190000000;1792182658777"
        );
    }

    #[test]
    fn own_note_marked_unread_by_bookmark_is_unread_until_the_bookmark_is_cleared() {
        let arrived = DateTime::from_timestamp_millis(1792182658901).unwrap();
        let now = DateTime::from_timestamp_millis(1792190000000).unwrap();
        let bookmark = bookmark_at(arrived, "1792182658901", now);
        assert_eq!(bookmark, "1792182658900;1792190000000;1792182658901");
        let last = Some(("2026-10-16T21:10:58.901Z", ME));
        let marked = conversation(Some("1792182658901;1;0"), Some(&bookmark), last);
        assert!(unread(&marked));
        let cleared = cleared_bookmark(now);
        assert_eq!(cleared, "0;1792190000000;0");
        assert!(!unread(&conversation(
            Some("1792182658901;1;0"),
            Some(&cleared),
            last
        )));
    }
}
