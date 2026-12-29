use std::collections::BTreeSet;

use serde_json::Value;
use session::Request;

use super::Pins;
use super::chats::ensure_success;
use super::transport::CsaTransport;
use crate::error::{Error, Result};
use crate::json_id::id_text;
use crate::messages::encode;
use crate::post_follow::PostFollowState;

const FEED_PAGE_SIZE: usize = 40;
/// Replies each post carries in the feed; the flag is read from the ones shown.
const TAIL_REPLIES: usize = 3;

fn message_id(value: &Value) -> Option<String> {
    match value.get("id")? {
        Value::String(text) => Some(text.clone()),
        Value::Number(number) => Some(number.to_string()),
        _ => None,
    }
}

fn flagged(value: &Value, pointer: &str) -> bool {
    value.pointer(pointer).and_then(Value::as_bool) == Some(true)
}

/// A shared reply is in the feed twice with one id: as a post of its own (`isSharedFromL2`) and
/// as a reply of its root (`properties.isSharedInMain`). Either one marks it.
pub fn parse_shared_reply_ids(body: &Value) -> Result<Vec<String>> {
    let posts = body
        .get("posts")
        .and_then(Value::as_array)
        .ok_or_else(|| Error::UnexpectedAnswer("channel feed posts missing".into()))?;
    let mut shared = BTreeSet::new();
    for post in posts {
        if flagged(post, "/isSharedFromL2")
            && let Some(id) = message_id(post)
        {
            shared.insert(id);
        }
        for reply in post
            .pointer("/replies/messages")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
        {
            if flagged(reply, "/properties/isSharedInMain")
                && let Some(id) = message_id(reply)
            {
                shared.insert(id);
            }
        }
    }
    Ok(shared.into_iter().collect())
}

/// What the feed says about whether a thread is followed. A word we do not know, or no word, is
/// not a statement: the state we have stays.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FeedFollow {
    Unknown,
    /// `followState: "none"`: Teams says there is no follow state.
    Cleared,
    State(PostFollowState),
}

/// What the feed says about one thread (`rcMetadataResponse.rcMetadata`). Fields the feed leaves
/// out stay `None`. What the markers mean comes from comparing feeds of a test channel taken before
/// and after marking a reply unread and reading the thread again in the web client.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ThreadState {
    pub root_id: String,
    pub follow: FeedFollow,
    /// `l2ch`: the newest reply id seen. It does not move when a reply is marked unread.
    pub seen_reply_id: Option<i64>,
    /// `l2chBookmark`: replies with a higher id are unread. Teams writes `0` once the thread is
    /// read again; that is `None` here.
    pub unread_after: Option<i64>,
}

/// What one read of the feed gives: the shared replies and the state of each thread on the page.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ChannelFeed {
    pub shared_reply_ids: Vec<String>,
    pub threads: Vec<ThreadState>,
}

pub(crate) fn number(value: Option<&Value>) -> Option<i64> {
    match value? {
        // An id may arrive as `1783430602049.0`, as `json_id::id_text` knows.
        Value::Number(number) => number.as_i64().or_else(|| {
            number
                .as_f64()
                .filter(|float| float.fract() == 0.0 && float.abs() < 9.0e15)
                .map(|float| float as i64)
        }),
        Value::String(text) => text.parse().ok(),
        _ => None,
    }
}

/// A post without replies has no metadata (`rcMetadata: null`, status 404): no entry, not an error.
pub fn parse_thread_states(body: &Value) -> Result<Vec<ThreadState>> {
    let posts = body
        .get("posts")
        .and_then(Value::as_array)
        .ok_or_else(|| Error::UnexpectedAnswer("channel feed posts missing".into()))?;
    let mut states = Vec::new();
    for post in posts {
        let Some(metadata) = post
            .pointer("/rcMetadataResponse/rcMetadata")
            .filter(|value| value.is_object())
        else {
            continue;
        };
        // A shared reply is a post of its own; its metadata is the thread's, not a thread of its own.
        if flagged(post, "/isSharedFromL2") {
            continue;
        }
        let Some(root_id) = post.get("id").and_then(id_text) else {
            continue;
        };
        states.push(ThreadState {
            root_id,
            follow: match metadata.get("followState").and_then(Value::as_str) {
                Some("none") => FeedFollow::Cleared,
                Some(word) => {
                    PostFollowState::from_word(word).map_or(FeedFollow::Unknown, FeedFollow::State)
                }
                None => FeedFollow::Unknown,
            },
            seen_reply_id: number(metadata.get("l2ch")),
            unread_after: number(metadata.get("l2chBookmark")).filter(|bookmark| *bookmark > 0),
        });
    }
    Ok(states)
}

impl<T: CsaTransport> Pins<T> {
    /// The feed as the web client asks for a Threads channel. `team_thread_id` is the team's
    /// thread id (its General channel), not the group id.
    pub fn channel_feed_request(&self, team_thread_id: &str, channel_id: &str) -> Request {
        Request::get(format!(
            "{}/containers/{}/posts?modality=conversational&pageSize={FEED_PAGE_SIZE}&teamId={}&includeRcMetadata=true&shouldIncludeSharedToL1Rc=true&filterSystemMessage=true&includeReplySummary=true&tailMessageSize={TAIL_REPLIES}",
            self.api_url,
            encode(channel_id),
            encode(team_thread_id),
        ))
    }

    pub async fn channel_feed(
        &self,
        team_thread_id: &str,
        channel_id: &str,
    ) -> Result<ChannelFeed> {
        let answer = self
            .transport
            .send(self.channel_feed_request(team_thread_id, channel_id))
            .await?;
        ensure_success(&answer)?;
        Ok(ChannelFeed {
            shared_reply_ids: parse_shared_reply_ids(&answer.body)?,
            threads: parse_thread_states(&answer.body)?,
        })
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;

    use serde_json::json;
    use session::ApiResponse;

    use super::*;

    struct Canned {
        body: Value,
        requests: Mutex<Vec<Request>>,
    }

    impl CsaTransport for Canned {
        async fn send(&self, request: Request) -> Result<ApiResponse> {
            self.requests.lock().unwrap().push(request);
            Ok(ApiResponse {
                status: 207,
                body: self.body.clone(),
                retry_after: None,
            })
        }
    }

    /// The shape of a feed seen on a test channel, with made-up ids and no text: a post with a
    /// reply shared to the channel and its detached post, a post with a thread-only reply, and a
    /// post without replies.
    fn feed() -> Value {
        json!({
            "hasMore": false,
            "rcMetadataStatusCode": 200,
            "posts": [
                {
                    "containerId": "19:c@thread.tacv2",
                    "id": "1000",
                    "latestMessageTime": "2026-12-27T10:00:00Z",
                    "message": {"id": "1000", "parentMessageId": "1000", "properties": {}},
                    "rcMetadataResponse": {"statusCode": 404, "error": {"errorCode": 1, "message": "none"}, "rcMetadata": null}
                },
                {
                    "containerId": "19:c@thread.tacv2",
                    "id": "1100",
                    "message": {"id": "1100", "parentMessageId": "1100", "properties": {}},
                    "rcMetadataResponse": {"statusCode": 200, "rcMetadata": {
                        "followState": "implicitFollow", "isRootSaved": false, "l2ch": 1102,
                        "lastUpdated": 1, "savedL2Ids": []}},
                    "replies": {
                        "totalCount": 2,
                        "rcLiteSummary": {"count": 2},
                        "messages": [
                            {"id": "1101", "parentMessageId": "1100", "properties": {}},
                            {"id": "1102", "parentMessageId": "1100", "properties": {
                                "isSharedInMain": true,
                                "sharedInfo": {"sharedRefId": 1103}}}
                        ]
                    }
                },
                {
                    "containerId": "19:c@thread.tacv2",
                    "id": "1102",
                    "isSharedFromL2": true,
                    "shareRefId": 1103,
                    "message": {"id": "1102", "parentMessageId": "1100", "properties": {
                        "isSharedInMain": true, "sharedInfo": {"sharedRefId": 1103}}}
                },
                {
                    "containerId": "19:c@thread.tacv2",
                    "id": "1200",
                    "message": {"id": "1200", "parentMessageId": "1200", "properties": {}},
                    "replies": {"totalCount": 1, "messages": [
                        {"id": "1201", "parentMessageId": "1200", "properties": {"subject": "x"}}
                    ]}
                }
            ]
        })
    }

    #[test]
    fn a_shared_reply_is_found_once_by_its_id_and_a_thread_only_reply_is_not() {
        let parsed = parse_shared_reply_ids(&feed()).unwrap();
        assert_eq!(parsed, vec!["1102".to_owned()]);
    }

    #[test]
    fn the_state_of_a_thread_is_read_and_a_post_without_metadata_has_none() {
        let states = parse_thread_states(&feed()).unwrap();
        assert_eq!(
            states,
            vec![ThreadState {
                root_id: "1100".to_owned(),
                follow: FeedFollow::State(PostFollowState::ImplicitFollow),
                seen_reply_id: Some(1102),
                unread_after: None,
            }],
            "1000 has null metadata, the detached post 1102 is no thread, 1200 has no metadata"
        );
    }

    #[test]
    fn follow_words_and_markers_in_both_spellings_are_read() {
        let body = json!({"posts": [
            {"id": 5, "rcMetadataResponse": {"rcMetadata": {
                "followState": "explicitUnfollow", "l2ch": "70", "l2chBookmark": 60}}},
            {"id": "6", "rcMetadataResponse": {"rcMetadata": {"followState": "none"}}},
            {"id": "7", "rcMetadataResponse": {"rcMetadata": {"l2ch": 9, "l2chBookmark": 0}}}
        ]});
        let states = parse_thread_states(&body).unwrap();
        assert_eq!(states[0].root_id, "5");
        assert_eq!(
            states[0].follow,
            FeedFollow::State(PostFollowState::ExplicitUnfollow)
        );
        assert_eq!(
            (states[0].seen_reply_id, states[0].unread_after),
            (Some(70), Some(60))
        );
        assert_eq!(
            states[1].follow,
            FeedFollow::Cleared,
            "`none` is a statement"
        );
        assert_eq!(
            states[2].unread_after, None,
            "a bookmark of 0 is a read thread"
        );
        assert!(parse_thread_states(&json!({})).is_err());
    }

    #[test]
    fn an_unknown_or_missing_follow_word_is_not_a_statement() {
        let body = json!({"posts": [
            {"id": 1, "rcMetadataResponse": {"rcMetadata": {"followState": "somethingNew"}}},
            {"id": 2, "rcMetadataResponse": {"rcMetadata": {"l2ch": 5}}}
        ]});
        let states = parse_thread_states(&body).unwrap();
        assert_eq!(states[0].follow, FeedFollow::Unknown);
        assert_eq!(states[1].follow, FeedFollow::Unknown);
    }

    #[test]
    fn markers_that_arrive_as_whole_floats_are_read_and_fractions_are_not() {
        let body = json!({"posts": [
            {"id": 1, "rcMetadataResponse": {"rcMetadata": {
                "l2ch": 1783430602049.0, "l2chBookmark": 1783430602048.0}}},
            {"id": 2, "rcMetadataResponse": {"rcMetadata": {"l2ch": 1.5}}}
        ]});
        let states = parse_thread_states(&body).unwrap();
        assert_eq!(states[0].seen_reply_id, Some(1783430602049));
        assert_eq!(states[0].unread_after, Some(1783430602048));
        assert_eq!(states[1].seen_reply_id, None);
    }

    #[test]
    fn a_reply_marked_only_in_its_root_or_only_as_a_post_is_still_found() {
        let only_reply = json!({"posts": [{"id": "1", "replies": {"messages": [
            {"id": "2", "properties": {"isSharedInMain": true}}]}}]});
        let only_post = json!({"posts": [{"id": "3", "isSharedFromL2": true}]});
        assert_eq!(
            parse_shared_reply_ids(&only_reply).unwrap(),
            vec!["2".to_owned()]
        );
        assert_eq!(
            parse_shared_reply_ids(&only_post).unwrap(),
            vec!["3".to_owned()]
        );
    }

    #[test]
    fn a_feed_without_the_post_list_is_an_error_not_an_empty_answer() {
        assert!(parse_shared_reply_ids(&json!({"hasMore": false})).is_err());
        assert!(
            parse_shared_reply_ids(&json!({"posts": []}))
                .unwrap()
                .is_empty()
        );
    }

    #[tokio::test]
    async fn the_request_carries_the_team_thread_id_and_the_channel_like_the_web_client() {
        let pins = Pins::with_transport(
            Canned {
                body: feed(),
                requests: Mutex::new(Vec::new()),
            },
            "emea",
        );
        let found = pins
            .channel_feed("19:team@thread.tacv2", "19:c@thread.tacv2")
            .await
            .unwrap();
        assert_eq!(found.shared_reply_ids, vec!["1102".to_owned()]);
        assert_eq!(found.threads.len(), 1);
        let url = pins.transport.requests.lock().unwrap()[0].url.clone();
        assert!(url.starts_with(
            "https://teams.cloud.microsoft/api/csa/emea/api/v1/containers/19%3Ac%40thread.tacv2/posts?"
        ));
        for part in [
            "modality=conversational",
            "teamId=19%3Ateam%40thread.tacv2",
            "includeRcMetadata=true",
            "includeReplySummary=true",
            "tailMessageSize=3",
        ] {
            assert!(url.contains(part), "{part} missing in {url}");
        }
    }
}
