use std::collections::VecDeque;
use std::sync::Mutex;
use std::time::Duration;

use chatsvc::Result;
use chatsvc::messages::Messages;
use session::{ApiResponse, Method, Request};

struct Mock {
    answers: Mutex<VecDeque<u16>>,
    requests: Mutex<Vec<Request>>,
}

impl Mock {
    fn new(statuses: &[u16]) -> Self {
        Mock {
            answers: Mutex::new(statuses.iter().copied().collect()),
            requests: Mutex::new(Vec::new()),
        }
    }

    fn requests(&self) -> Vec<Request> {
        self.requests.lock().unwrap().clone()
    }
}

impl chatsvc::messages::MessageTransport for &Mock {
    async fn send(&self, request: Request) -> Result<ApiResponse> {
        self.requests.lock().unwrap().push(request);
        Ok(ApiResponse {
            status: self
                .answers
                .lock()
                .unwrap()
                .pop_front()
                .expect("mock exhausted"),
            body: serde_json::Value::Null,
            retry_after: None,
        })
    }
}

fn messages(mock: &Mock) -> Messages<&Mock> {
    Messages::with_transport(mock, "emea").with_retry_delay(Duration::ZERO)
}

fn keys(requests: &[Request]) -> Vec<String> {
    requests
        .iter()
        .map(|request| {
            request.body.as_ref().expect("a body")["emotions"]["key"]
                .as_str()
                .expect("a key")
                .to_owned()
        })
        .collect()
}

#[tokio::test]
async fn a_personal_reaction_is_put_under_its_emoticon_id() {
    let mock = Mock::new(&[200]);
    chatsvc::personal::set_reaction(&messages(&mock), "48:notes", "m1", "\u{1F525}")
        .await
        .unwrap();
    let requests = mock.requests();
    assert_eq!(requests.len(), 1);
    assert_eq!(requests[0].method, Method::Put);
    assert!(
        requests[0]
            .url
            .ends_with("/messages/m1/properties?name=emotions")
    );
    assert_eq!(keys(&requests), ["fire"]);
    assert!(requests[0].body.as_ref().unwrap()["emotions"]["value"].is_number());
}

#[tokio::test]
async fn a_personal_reaction_without_an_emoticon_id_is_put_as_its_glyph() {
    let mock = Mock::new(&[200]);
    chatsvc::personal::set_reaction(&messages(&mock), "48:notes", "m1", "\u{1FAE9}")
        .await
        .unwrap();
    assert_eq!(keys(&mock.requests()), ["\u{1FAE9}"]);
}

#[tokio::test]
async fn a_refused_personal_reaction_id_leads_to_the_next_one_of_the_glyph() {
    let mock = Mock::new(&[400, 200]);
    chatsvc::personal::set_reaction(&messages(&mock), "48:notes", "m1", "\u{1F44D}")
        .await
        .unwrap();
    assert_eq!(keys(&mock.requests()), ["like", "yes"]);
}

#[tokio::test]
async fn removing_a_personal_reaction_clears_the_id_and_the_glyph() {
    let mock = Mock::new(&[200, 404]);
    chatsvc::personal::unset_reaction(&messages(&mock), "48:notes", "m1", "\u{1F525}")
        .await
        .unwrap();
    let requests = mock.requests();
    assert_eq!(requests.len(), 2);
    assert!(
        requests
            .iter()
            .all(|request| request.method == Method::Delete)
    );
    assert_eq!(keys(&requests), ["fire", "\u{1F525}"]);
    assert!(requests.iter().all(|request| {
        request.body.as_ref().unwrap()["emotions"]
            .get("value")
            .is_none()
    }));
}

#[tokio::test]
async fn removing_a_personal_reaction_fails_when_no_key_is_left() {
    let mock = Mock::new(&[404, 404]);
    let removed =
        chatsvc::personal::unset_reaction(&messages(&mock), "48:notes", "m1", "\u{1F525}").await;
    assert!(removed.is_err());
}
