//! Our writes against what Teams web sends, see `fixtures/teams_requests.json`. Everything others
//! see must look the same (GUARDRAILS.md): a refactor that changes a request fails here.

use std::collections::VecDeque;
use std::sync::Mutex;

use chatsvc::messages::{ConversationRef, MessageTransport, Messages};
use chatsvc::{HistoryShare, Result, ThreadMembers};
use serde_json::{Value, json};
use session::{ApiResponse, Request};

const CHAT: &str = "19:chat@thread.v2";
const PERSON: &str = "00000000-0000-0000-0000-0000000000aa";
const SERVICE: &str = "https://teams.cloud.microsoft/api/chatsvc/emea/";

#[derive(Default)]
struct Recorder {
    requests: Mutex<Vec<Request>>,
    answers: Mutex<VecDeque<Value>>,
}

impl MessageTransport for &Recorder {
    async fn send(&self, request: Request) -> Result<ApiResponse> {
        self.requests.lock().unwrap().push(request);
        Ok(ApiResponse {
            status: 200,
            body: self.answers.lock().unwrap().pop_front().unwrap_or_default(),
            retry_after: None,
        })
    }
}

impl Recorder {
    fn answering(answer: Value) -> Recorder {
        Recorder {
            answers: Mutex::new(VecDeque::from([answer])),
            ..Recorder::default()
        }
    }

    fn only(&self) -> Request {
        let mut requests = self.requests.lock().unwrap();
        assert_eq!(requests.len(), 1, "{requests:?}");
        requests.pop().unwrap()
    }
}

fn decoded(text: &str) -> String {
    percent_encoding::percent_decode_str(text)
        .decode_utf8()
        .unwrap()
        .into_owned()
}

/// Adds what is wrong in `sent` to `wrong`, with the path of the field.
fn compare(path: &str, expected: &Value, sent: &Value, wrong: &mut Vec<String>) {
    let fits = match (expected, sent) {
        (Value::Object(fields), Value::Object(sent)) => {
            let at = |key: &str| format!("{path}.{key}").trim_matches('.').to_owned();
            for (key, value) in fields {
                let name = key.trim_end_matches('?');
                match sent.get(name) {
                    Some(sent) => compare(&at(name), value, sent, wrong),
                    None if key.ends_with('?') => {}
                    None => wrong.push(format!("{} is missing", at(name))),
                }
            }
            let known =
                |key: &String| fields.contains_key(key) || fields.contains_key(&format!("{key}?"));
            let extra = sent.keys().filter(|key| !known(key));
            wrong.extend(extra.map(|key| format!("{} is not sent by Teams", at(key))));
            true
        }
        (Value::Array(items), Value::Array(sent)) => {
            for item in sent {
                compare(&format!("{path}[]"), &items[0], item, wrong);
            }
            !sent.is_empty()
        }
        (Value::String(kind), sent) if kind.starts_with('<') => match kind.as_str() {
            "<string>" => sent.is_string(),
            "<number>" => sent.is_number(),
            "<boolean>" => sent.is_boolean(),
            "<array>" => sent.is_array(),
            "<object>" => sent.is_object(),
            "<null>" => sent.is_null(),
            other => panic!("unknown kind {other} in the fixture"),
        },
        (expected, sent) => expected == sent,
    };
    if !fits {
        wrong.push(format!("{path}: expected {expected}, sent {sent}"));
    }
}

fn check(name: &str, request: &Request) {
    let fixtures: Value =
        serde_json::from_str(include_str!("fixtures/teams_requests.json")).unwrap();
    let expected = &fixtures["requests"][name];
    assert!(expected.is_object(), "no fixture for {name:?}");
    assert_eq!(expected["method"], request.method.as_str(), "{name}");
    let path = expected["path"]
        .as_str()
        .unwrap()
        .replace("{conversation}", CHAT)
        .replace("{message}", "42")
        .replace("{person}", &format!("8:orgid:{PERSON}"));
    let sent = decoded(request.url.strip_prefix(SERVICE).expect("another service"));
    assert_eq!(sent, path, "{name}");
    let mut wrong = Vec::new();
    compare(
        "",
        &expected["body"],
        request.body.as_ref().unwrap_or(&Value::Null),
        &mut wrong,
    );
    if let Some(differs) = expected["differs"].as_object() {
        wrong.retain(|line| {
            !differs
                .keys()
                .any(|field| *line == format!("{field} is not sent by Teams"))
        });
    }
    assert!(wrong.is_empty(), "{name}: {wrong:#?}");
}

#[tokio::test]
async fn messages_are_written_as_teams_does() {
    let chat = ConversationRef::chat(CHAT);
    macro_rules! sent {
        ($recorder:expr, |$messages:ident| $write:expr) => {{
            let recorder = $recorder;
            let $messages = Messages::with_transport(&recorder, "emea");
            $write.await.unwrap();
            recorder.only()
        }};
    }
    let posted = || Recorder::answering(json!({"OriginalArrivalTime": 42}));
    let properties = json!({
        "importance": "", "subject": "Plan", "mentions": "[]", "cards": "[]", "links": "[]",
        "files": "[]", "qtdMsgs": "[]",
    });
    let request = sent!(posted(), |messages| messages.post_message(
        &chat,
        "<p>hi</p>",
        "Ada",
        &properties
    ));
    check("send a message", &request);
    let quiet = Recorder::default;
    let request = sent!(quiet(), |messages| messages.edit_message_with_mentions(
        &chat,
        "42",
        "<p>hi</p>",
        Some("[]"),
        Some("Plan"),
        Some("[]")
    ));
    check("edit a message", &request);
    let request = sent!(quiet(), |messages| messages
        .soft_delete_message(&chat, "42"));
    check("delete a message", &request);
    let request = sent!(quiet(), |messages| messages.undelete_message(&chat, "42"));
    check("take a deletion back", &request);
    let request = sent!(quiet(), |messages| messages
        .set_emotion(&chat, "42", "like"));
    check("react", &request);
    let request = sent!(quiet(), |messages| messages
        .unset_emotion(&chat, "42", "like"));
    check("take a reaction back", &request);
    let forwarded = json!([{"statusCode": 201, "threadId": CHAT, "messageId": "43"}]);
    let request = sent!(Recorder::answering(forwarded), |messages| messages
        .forward_messages(CHAT, "19:other@thread.v2", &["42".to_owned()], ""));
    check("forward messages", &request);
}

#[tokio::test]
async fn group_chats_are_changed_as_teams_does() {
    let people = [PERSON.to_owned()];
    macro_rules! sent {
        (|$members:ident| $write:expr) => {{
            let recorder = Recorder::answering(json!({"id": CHAT}));
            let $members = ThreadMembers::with_transport(&recorder, "emea");
            $write.await.unwrap();
            recorder.only()
        }};
    }
    let share = HistoryShare::None;
    let request = sent!(|members| members.add(CHAT, &people, share, 1_000));
    check("add people to a chat", &request);
    let request = sent!(|members| members.remove(CHAT, PERSON));
    check("remove somebody from a chat", &request);
    let request = sent!(|members| members.set_topic(CHAT, "Plan"));
    check("rename a chat", &request);
    let request = sent!(|members| members.create_group(&people, Some("Plan")));
    check("create a group chat", &request);
}

#[test]
fn a_changed_request_is_noticed() {
    let expected = json!({"id": "<string>", "text?": "<string>", "kind": "a"});
    let wrong = |sent: Value| {
        let mut wrong = Vec::new();
        compare("", &expected, &sent, &mut wrong);
        wrong
    };
    assert!(wrong(json!({"id": "1", "kind": "a"})).is_empty());
    assert_eq!(wrong(json!({"kind": "a"})), ["id is missing"]);
    assert_eq!(
        wrong(json!({"id": "1", "kind": "a", "client": "rusty"})),
        ["client is not sent by Teams"]
    );
    assert_eq!(wrong(json!({"id": 1, "kind": "b"})).len(), 2);
}
