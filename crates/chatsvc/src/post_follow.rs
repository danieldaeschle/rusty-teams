use serde_json::json;
use session::{Method, Request};

use crate::error::Result;
use crate::members::user_mri;
use crate::messages::{MessageTransport, Messages, encode, ensure_success};

const FOLLOW_EMOTION: &str = "follow";
const EXPLICIT_FOLLOW: u8 = 1;
const IMPLICIT_FOLLOW: u8 = 2;
const EXPLICIT_UNFOLLOW: u8 = 3;

/// Teams' reply chain follow state (`rcMetadata.f`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PostFollowState {
    ExplicitFollow,
    ImplicitFollow,
    ExplicitUnfollow,
}

impl PostFollowState {
    pub fn from_code(code: u64) -> Option<Self> {
        match u8::try_from(code).ok()? {
            EXPLICIT_FOLLOW => Some(PostFollowState::ExplicitFollow),
            IMPLICIT_FOLLOW => Some(PostFollowState::ImplicitFollow),
            EXPLICIT_UNFOLLOW => Some(PostFollowState::ExplicitUnfollow),
            _ => None,
        }
    }

    /// The word the channel feed uses (`rcMetadata.followState`). `none` and unknown words say nothing.
    pub fn from_word(word: &str) -> Option<Self> {
        match word {
            "explicitFollow" => Some(PostFollowState::ExplicitFollow),
            "implicitFollow" => Some(PostFollowState::ImplicitFollow),
            "explicitUnfollow" => Some(PostFollowState::ExplicitUnfollow),
            _ => None,
        }
    }

    /// The code of the `rcmetadata` list and write of Teams, and of the store.
    pub fn code(self) -> i64 {
        match self {
            PostFollowState::ExplicitFollow => EXPLICIT_FOLLOW.into(),
            PostFollowState::ImplicitFollow => IMPLICIT_FOLLOW.into(),
            PostFollowState::ExplicitUnfollow => EXPLICIT_UNFOLLOW.into(),
        }
    }

    pub fn followed(self) -> bool {
        self != PostFollowState::ExplicitUnfollow
    }
}

impl<T: MessageTransport> Messages<T> {
    fn user_conversations_url(&self, user_id: &str) -> String {
        self.base_url
            .replace("/users/ME/", &format!("/users/{}/", user_mri(user_id)))
    }

    pub fn post_follow_request(
        &self,
        user_id: &str,
        channel_id: &str,
        root_id: &str,
        followed: bool,
    ) -> Request {
        let code = if followed {
            EXPLICIT_FOLLOW
        } else {
            EXPLICIT_UNFOLLOW
        };
        Request::with_body(
            Method::Put,
            format!(
                "{}/{}/rcmetadata/{}",
                self.user_conversations_url(user_id),
                encode(channel_id),
                encode(root_id)
            ),
            json!({"f": code}),
        )
    }

    pub fn post_follow_annotation_request(
        &self,
        channel_id: &str,
        root_id: &str,
        followed: bool,
    ) -> Request {
        Request::with_body(
            Method::Put,
            format!(
                "{}/{}/messages/{}/properties?name=emotions",
                self.base_url,
                encode(channel_id),
                encode(root_id)
            ),
            json!({"emotions": {"key": FOLLOW_EMOTION, "value": u8::from(followed)}}),
        )
    }

    /// Teams writes the reply chain metadata first and the `follow` annotation only after it succeeded.
    pub async fn set_post_followed(
        &self,
        user_id: &str,
        channel_id: &str,
        root_id: &str,
        followed: bool,
    ) -> Result<Option<String>> {
        let answer = self
            .transport
            .send(self.post_follow_request(user_id, channel_id, root_id, followed))
            .await?;
        ensure_success(&answer)?;
        let annotation = self
            .transport
            .send(self.post_follow_annotation_request(channel_id, root_id, followed))
            .await
            .and_then(|answer| ensure_success(&answer));
        Ok(annotation.err().map(|error| error.to_string()))
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn code_and_word_name_the_same_states() {
        for (word, state) in [
            ("explicitFollow", super::PostFollowState::ExplicitFollow),
            ("implicitFollow", super::PostFollowState::ImplicitFollow),
            ("explicitUnfollow", super::PostFollowState::ExplicitUnfollow),
        ] {
            assert_eq!(super::PostFollowState::from_word(word), Some(state));
            assert_eq!(
                super::PostFollowState::from_code(u64::try_from(state.code()).unwrap()),
                Some(state)
            );
        }
        assert_eq!(super::PostFollowState::from_word("none"), None);
        assert_eq!(super::PostFollowState::from_code(0), None);
    }

    use std::sync::Mutex;

    use serde_json::Value;
    use session::ApiResponse;

    use super::*;

    struct Canned {
        statuses: Vec<u16>,
        body: Value,
        requests: Mutex<Vec<Request>>,
    }

    impl MessageTransport for Canned {
        async fn send(&self, request: Request) -> Result<ApiResponse> {
            let mut requests = self.requests.lock().unwrap();
            let status = self.statuses[requests.len().min(self.statuses.len() - 1)];
            requests.push(request);
            Ok(ApiResponse {
                status,
                body: self.body.clone(),
                retry_after: None,
            })
        }
    }

    fn canned(status: u16, body: Value) -> Messages<Canned> {
        canned_sequence(vec![status], body)
    }

    fn canned_sequence(statuses: Vec<u16>, body: Value) -> Messages<Canned> {
        Messages::with_transport(
            Canned {
                statuses,
                body,
                requests: Mutex::new(Vec::new()),
            },
            "emea",
        )
    }

    const BASE: &str = "https://teams.cloud.microsoft/api/chatsvc/emea/v1/users";

    #[tokio::test]
    async fn follow_writes_reply_chain_metadata_then_annotation() {
        let messages = canned(200, json!({}));
        messages
            .set_post_followed("a1", "19:c@thread.tacv2", "1791368000000", true)
            .await
            .unwrap();
        messages
            .set_post_followed("a1", "19:c@thread.tacv2", "1791368000000", false)
            .await
            .unwrap();
        let requests = messages.transport.requests.lock().unwrap();
        assert_eq!(requests[0].method, Method::Put);
        assert_eq!(
            requests[0].url,
            format!(
                "{BASE}/8:orgid:a1/conversations/19%3Ac%40thread.tacv2/rcmetadata/1791368000000"
            )
        );
        assert_eq!(requests[0].body, Some(json!({"f": 1})));
        assert_eq!(
            requests[1].url,
            format!(
                "{BASE}/ME/conversations/19%3Ac%40thread.tacv2/messages/1791368000000/properties?name=emotions"
            )
        );
        assert_eq!(
            requests[1].body,
            Some(json!({"emotions": {"key": "follow", "value": 1}}))
        );
        assert_eq!(requests[2].body, Some(json!({"f": 3})));
        assert_eq!(
            requests[3].body,
            Some(json!({"emotions": {"key": "follow", "value": 0}}))
        );
    }

    #[tokio::test]
    async fn failed_metadata_write_skips_the_annotation() {
        let messages = canned(403, json!({}));
        assert!(
            messages
                .set_post_followed("a1", "19:c", "1", true)
                .await
                .is_err()
        );
        assert_eq!(messages.transport.requests.lock().unwrap().len(), 1);
    }

    #[tokio::test]
    async fn failed_annotation_still_counts_as_followed() {
        let messages = canned_sequence(vec![200, 500], json!({}));
        let annotation_failure = messages
            .set_post_followed("a1", "19:c", "1", true)
            .await
            .unwrap();
        assert!(annotation_failure.is_some());
        assert_eq!(messages.transport.requests.lock().unwrap().len(), 2);
    }
}
