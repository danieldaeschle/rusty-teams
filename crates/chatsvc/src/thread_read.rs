//! The read marker of a thread in a channel, written as Teams web does.
//!
//! Both writes go to the reply chain metadata of the thread's root, the resource that Follow and
//! Save use: `PUT …/conversations/{channel}/rcmetadata/{root}`.
//! - A reply you sent, or a reply newer than the marker you read: `{"ch": <time of that reply>}`.
//! - A thread with an unread mark (`chb`) that you open: `{"chb": 0}`.
//! - Both at once: `{"ch": <time of that reply>, "chb": 0}` in one request.
//!
//! The answer carries the whole metadata (`ch`, `chb`, `chbv`, `f`, `lu`, `sl2`); a write of `ch`
//! keeps the follow state `f`.

use serde_json::{Value, json};
use session::{Method, Request};

use crate::error::Result;
use crate::messages::{MessageTransport, Messages, ensure_success};

/// What a thread's reply chain metadata is told when its replies are read.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ThreadReadMark {
    /// The newest reply seen, by its time in milliseconds (`ch`). Also the id of that reply: in a
    /// channel the id of a message is its arrival time.
    Newest(i64),
    /// The newest reply seen in a thread that was marked unread: both in one request.
    NewestAndClearUnread(i64),
    /// The thread's unread mark is gone (`chb` 0).
    ClearUnread,
}

impl ThreadReadMark {
    fn body(self) -> Value {
        match self {
            ThreadReadMark::Newest(ch_ms) => json!({"ch": ch_ms}),
            ThreadReadMark::NewestAndClearUnread(ch_ms) => json!({"ch": ch_ms, "chb": 0}),
            ThreadReadMark::ClearUnread => json!({"chb": 0}),
        }
    }
}

impl<T: MessageTransport> Messages<T> {
    pub fn thread_read_request(
        &self,
        channel_id: &str,
        root_id: &str,
        mark: ThreadReadMark,
    ) -> Request {
        Request::with_body(
            Method::Put,
            self.rc_metadata_url(channel_id, root_id),
            mark.body(),
        )
    }

    pub async fn set_thread_read(
        &self,
        channel_id: &str,
        root_id: &str,
        mark: ThreadReadMark,
    ) -> Result<()> {
        let answer = self
            .transport
            .send(self.thread_read_request(channel_id, root_id, mark))
            .await?;
        ensure_success(&answer)
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;

    use session::ApiResponse;

    use super::*;

    struct Canned {
        status: u16,
        requests: Mutex<Vec<Request>>,
    }

    impl MessageTransport for Canned {
        async fn send(&self, request: Request) -> Result<ApiResponse> {
            self.requests.lock().unwrap().push(request);
            Ok(ApiResponse {
                status: self.status,
                body: json!({}),
                retry_after: None,
            })
        }
    }

    fn canned(status: u16) -> Messages<Canned> {
        Messages::with_transport(
            Canned {
                status,
                requests: Mutex::new(Vec::new()),
            },
            "emea",
        )
    }

    const URL: &str = "https://teams.cloud.microsoft/api/chatsvc/emea/v1/users/ME/conversations/19%3Ac%40thread.tacv2/rcmetadata/1791368000000";

    #[tokio::test]
    async fn a_read_reply_writes_ch_and_an_opened_unread_thread_writes_chb_0() {
        let messages = canned(200);
        for mark in [
            ThreadReadMark::Newest(1791368005000),
            ThreadReadMark::ClearUnread,
            ThreadReadMark::NewestAndClearUnread(1791368005000),
        ] {
            messages
                .set_thread_read("19:c@thread.tacv2", "1791368000000", mark)
                .await
                .unwrap();
        }
        let requests = messages.transport.requests.lock().unwrap();
        assert_eq!(requests.len(), 3);
        for request in requests.iter() {
            assert_eq!(request.method, Method::Put);
            assert_eq!(request.url, URL);
        }
        assert_eq!(requests[0].body, Some(json!({"ch": 1791368005000_i64})));
        assert_eq!(requests[1].body, Some(json!({"chb": 0})));
        assert_eq!(
            requests[2].body,
            Some(json!({"ch": 1791368005000_i64, "chb": 0}))
        );
    }

    #[tokio::test]
    async fn a_refused_write_is_an_error() {
        let messages = canned(403);
        assert!(
            messages
                .set_thread_read("19:c@thread.tacv2", "1", ThreadReadMark::ClearUnread)
                .await
                .is_err()
        );
    }
}
