use std::collections::BTreeSet;

use serde_json::Value;
use session::Request;

use super::Pins;
use super::chats::ensure_success;
use super::transport::CsaTransport;
use crate::error::{Error, Result};
use crate::messages::encode;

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

    pub async fn shared_reply_ids(
        &self,
        team_thread_id: &str,
        channel_id: &str,
    ) -> Result<Vec<String>> {
        let answer = self
            .transport
            .send(self.channel_feed_request(team_thread_id, channel_id))
            .await?;
        ensure_success(&answer)?;
        parse_shared_reply_ids(&answer.body)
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
            .shared_reply_ids("19:team@thread.tacv2", "19:c@thread.tacv2")
            .await
            .unwrap();
        assert_eq!(found, vec!["1102".to_owned()]);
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
