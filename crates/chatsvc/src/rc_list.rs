//! The reply chain metadata of a whole channel in one read: `GET .../conversations/{channel}/rcmetadata`.
//!
//! The answer lists every thread (Threads layout) or post (Posts layout) of the channel that has
//! metadata, newest change first. `startTime` keeps the entries changed at or after that time
//! (`lu`, milliseconds), so a stored cursor makes a later read return only what changed, also a
//! follow set on another device.

use serde_json::Value;
use session::Request;

use crate::error::{Error, Result};
use crate::json_id::id_text;
use crate::messages::{MessageTransport, Messages, encode, ensure_success};
use crate::pins::{FeedFollow, ThreadState, number};
use crate::post_follow::PostFollowState;

/// What the web client asks for.
const PAGE_SIZE: usize = 6000;

/// One read of the list.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RcList {
    pub threads: Vec<ThreadState>,
    /// The newest `lu` of the entries: where the next read starts.
    pub max_lu: Option<i64>,
    /// More entries than one page held. The list is newest first, so the part after the page is
    /// the older part: a cursor must not move past it.
    pub has_more: bool,
}

/// An entry without metadata is skipped. `f` outside 1 to 3, or no `f`, is no statement
/// (`FeedFollow::Unknown`): the state we have stays. A bookmark of `0` is a read thread.
pub fn parse_rc_list(body: &Value) -> Result<RcList> {
    let entries = body
        .get("rcMetadataList")
        .and_then(Value::as_array)
        .ok_or_else(|| Error::UnexpectedAnswer("rcmetadata list missing".into()))?;
    let mut list = RcList {
        has_more: body.pointer("/_metadata/hasMore").and_then(Value::as_bool) == Some(true),
        ..Default::default()
    };
    for entry in entries {
        let Some(metadata) = entry.get("rcMetadata").filter(|value| value.is_object()) else {
            continue;
        };
        let Some(root_id) = entry.get("rootMessageId").and_then(id_text) else {
            continue;
        };
        list.max_lu = list.max_lu.max(number(metadata.get("lu")));
        list.threads.push(ThreadState {
            root_id,
            follow: number(metadata.get("f"))
                .and_then(|code| u64::try_from(code).ok())
                .and_then(PostFollowState::from_code)
                .map_or(FeedFollow::Unknown, FeedFollow::State),
            seen_reply_id: number(metadata.get("ch")),
            unread_after: number(metadata.get("chb")).filter(|bookmark| *bookmark > 0),
        });
    }
    Ok(list)
}

impl<T: MessageTransport> Messages<T> {
    pub fn rc_list_request(&self, channel_id: &str, since_ms: i64) -> Request {
        Request::get(format!(
            "{}/{}/rcmetadata?startTime={since_ms}&pageSize={PAGE_SIZE}",
            self.base_url,
            encode(channel_id)
        ))
    }

    /// The entries of a channel changed at or after `since_ms`; `0` reads all of them.
    pub async fn rc_list(&self, channel_id: &str, since_ms: i64) -> Result<RcList> {
        let answer = self
            .transport
            .send(self.rc_list_request(channel_id, since_ms))
            .await?;
        ensure_success(&answer)?;
        parse_rc_list(&answer.body)
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;

    use serde_json::json;
    use session::{ApiResponse, Method};

    use super::*;

    struct Canned {
        body: Value,
        requests: Mutex<Vec<Request>>,
    }

    impl MessageTransport for Canned {
        async fn send(&self, request: Request) -> Result<ApiResponse> {
            self.requests.lock().unwrap().push(request);
            Ok(ApiResponse {
                status: 200,
                body: self.body.clone(),
                retry_after: None,
            })
        }
    }

    /// The shape seen on a Threads channel and a Posts channel, with made-up ids: an explicit
    /// unfollow, a thread with only read markers, an implicit follow with a bookmark, and an
    /// explicit follow that arrives with string numbers.
    fn list() -> Value {
        json!({
            "_metadata": {"hasMore": false, "totalCount": 4},
            "conversationId": "19:c@thread.tacv2",
            "rcMetadataList": [
                {"conversationId": "19:c@thread.tacv2", "rootMessageId": 1000,
                 "rcMetadata": {"ch": 1002, "f": 3, "lu": 5000, "sl2": []}},
                {"conversationId": "19:c@thread.tacv2", "rootMessageId": "1100",
                 "rcMetadata": {"chb": 0, "chbv": 4000, "lu": 4000, "sl2": []}},
                {"conversationId": "19:c@thread.tacv2", "rootMessageId": 1200,
                 "rcMetadata": {"ch": 1210, "chb": 1205, "chbv": 3000, "f": 2, "lu": 3000}},
                {"conversationId": "19:c@thread.tacv2", "rootMessageId": 1300.0,
                 "rcMetadata": {"ch": "1301", "f": "1", "lu": "2000"}}
            ]
        })
    }

    #[test]
    fn every_entry_is_read_with_its_follow_state_and_markers() {
        let parsed = parse_rc_list(&list()).unwrap();
        assert!(!parsed.has_more);
        assert_eq!(parsed.max_lu, Some(5000));
        let state = |root: &str| {
            parsed
                .threads
                .iter()
                .find(|thread| thread.root_id == root)
                .unwrap()
        };
        assert_eq!(parsed.threads.len(), 4);
        assert_eq!(
            state("1000").follow,
            FeedFollow::State(PostFollowState::ExplicitUnfollow)
        );
        assert_eq!(state("1000").seen_reply_id, Some(1002));
        assert_eq!(
            state("1100").follow,
            FeedFollow::Unknown,
            "an entry without `f` says nothing about following"
        );
        assert_eq!(state("1100").unread_after, None, "a bookmark of 0 is read");
        assert_eq!(
            state("1200").follow,
            FeedFollow::State(PostFollowState::ImplicitFollow)
        );
        assert_eq!(state("1200").unread_after, Some(1205));
        assert_eq!(
            state("1300").follow,
            FeedFollow::State(PostFollowState::ExplicitFollow),
            "ids, times and codes arrive as numbers or strings"
        );
        assert_eq!(state("1300").seen_reply_id, Some(1301));
    }

    #[test]
    fn an_unknown_code_an_entry_without_metadata_and_a_missing_list_are_handled() {
        let body = json!({
            "_metadata": {"hasMore": true},
            "rcMetadataList": [
                {"rootMessageId": 1, "rcMetadata": {"f": 9, "lu": 10}},
                {"rootMessageId": 2, "rcMetadata": null},
                {"rcMetadata": {"f": 1, "lu": 99}},
                {"rootMessageId": 3, "rcMetadata": {"f": 0, "lu": 11}}
            ]
        });
        let parsed = parse_rc_list(&body).unwrap();
        assert!(parsed.has_more);
        assert_eq!(
            parsed.threads.len(),
            2,
            "no metadata and no root are skipped"
        );
        assert!(
            parsed
                .threads
                .iter()
                .all(|thread| thread.follow == FeedFollow::Unknown)
        );
        assert_eq!(
            parsed.max_lu,
            Some(11),
            "only the entries that were read count"
        );
        assert_eq!(
            parse_rc_list(&json!({"rcMetadataList": []}))
                .unwrap()
                .max_lu,
            None
        );
        assert!(parse_rc_list(&json!({})).is_err());
    }

    #[tokio::test]
    async fn the_request_names_the_channel_the_start_time_and_the_page_size() {
        let messages = Messages::with_transport(
            Canned {
                body: list(),
                requests: Mutex::new(Vec::new()),
            },
            "emea",
        );
        let read = messages
            .rc_list("19:c@thread.tacv2", 1_795_905_317_000)
            .await
            .unwrap();
        assert_eq!(read.threads.len(), 4);
        let requests = messages.transport.requests.lock().unwrap();
        assert_eq!(requests[0].method, Method::Get);
        assert_eq!(
            requests[0].url,
            "https://teams.cloud.microsoft/api/chatsvc/emea/v1/users/ME/conversations/19%3Ac%40thread.tacv2/rcmetadata?startTime=1795905317000&pageSize=6000"
        );
    }
}
