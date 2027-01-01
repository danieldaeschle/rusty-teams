use std::collections::VecDeque;
use std::sync::Mutex;
use std::time::Duration;

use chatsvc::messages::{ConversationRef, EditChanges, Messages};
use chatsvc::{Error, Result};
use serde_json::Value;
use session::{ApiResponse, Method, Request};

struct Mock {
    answers: Mutex<VecDeque<u16>>,
    requests: Mutex<Vec<Request>>,
    /// What a read of a message answers.
    message: Value,
}

impl Mock {
    fn new(statuses: &[u16]) -> Self {
        Mock {
            answers: Mutex::new(statuses.iter().copied().collect()),
            requests: Mutex::new(Vec::new()),
            message: Value::Null,
        }
    }

    fn requests(&self) -> Vec<Request> {
        self.requests.lock().unwrap().clone()
    }
}

impl chatsvc::messages::MessageTransport for &Mock {
    async fn send(&self, request: Request) -> Result<ApiResponse> {
        let read = request.method == Method::Get;
        self.requests.lock().unwrap().push(request);
        Ok(ApiResponse {
            status: self
                .answers
                .lock()
                .unwrap()
                .pop_front()
                .expect("mock exhausted"),
            body: if read {
                self.message.clone()
            } else {
                Value::Null
            },
            retry_after: None,
        })
    }
}

fn messages(mock: &Mock) -> Messages<&Mock> {
    Messages::with_transport(mock, "emea").with_retry_delay(Duration::ZERO)
}

const BASE: &str = "https://teams.cloud.microsoft/api/chatsvc/emea/v1/users/ME/conversations";

#[tokio::test]
async fn edit_chat_puts_the_message_object() {
    let mock = Mock::new(&[200, 200]);
    messages(&mock)
        .edit_message(&ConversationRef::chat("19:a@thread.v2"), "m1", "<p>hi</p>")
        .await
        .unwrap();
    let requests = mock.requests();
    assert_eq!(requests.len(), 2);
    assert_eq!(requests[0].method, Method::Get);
    assert_eq!(requests[0].url, requests[1].url);
    assert_eq!(requests[1].method, Method::Put);
    assert_eq!(
        requests[0].url,
        format!("{BASE}/19%3Aa%40thread.v2/messages/m1")
    );
    let body = requests[1].body.as_ref().unwrap();
    assert_eq!(body["id"], "m1");
    assert_eq!(body["content"], "<p>hi</p>");
    assert_eq!(body["messagetype"], "RichText/Html");
    assert_eq!(body["contenttype"], "text");
    assert!(body["properties"].get("qtdMsgs").is_none());
    assert!(
        body["properties"]["edittime"]
            .as_str()
            .unwrap()
            .parse::<i64>()
            .is_ok()
    );
}

#[tokio::test]
async fn messages_edit_put_includes_the_quoted_messages_alongside_mentions_and_subject() {
    let mock = Mock::new(&[200, 200]);
    let quoted = r#"[{"messageId":"42","sender":"8:orgid:ada","time":42}]"#;
    messages(&mock)
        .edit_message_with(
            &ConversationRef::chat("19:a"),
            "m1",
            "answer",
            &EditChanges {
                mentions: Some("[]"),
                subject: Some("Plan"),
                qtd_msgs: Some(quoted),
                ..EditChanges::default()
            },
        )
        .await
        .unwrap();
    let requests = mock.requests();
    let properties = &requests[1].body.as_ref().unwrap()["properties"];
    assert_eq!(requests[1].method, Method::Put);
    assert_eq!(properties["qtdMsgs"], quoted);
    assert_eq!(properties["mentions"], "[]");
    assert_eq!(properties["subject"], "Plan");
}

#[tokio::test]
async fn personal_messages_edit_put_keeps_the_quote_property() {
    let mock = Mock::new(&[200, 200]);
    let quoted = r#"[{"messageId":"42","sender":"8:live:ada","time":42}]"#;
    let html =
        r#"<blockquote itemtype="http://schema.skype.com/Reply" itemid="42"></blockquote>answer"#;
    chatsvc::personal::edit_html_with_quotes(
        &Messages::for_personal(&mock),
        "19:a",
        "m1",
        html,
        Some(quoted),
        Some("[]"),
    )
    .await
    .unwrap();
    let requests = mock.requests();
    assert_eq!(requests[1].method, Method::Put);
    assert!(
        requests[1]
            .url
            .starts_with("https://teams.live.com/api/chatsvc/consumer/")
    );
    let body = requests[1].body.as_ref().unwrap();
    assert_eq!(body["content"], html);
    assert_eq!(body["properties"]["qtdMsgs"], quoted);
    assert_eq!(body["properties"]["mentions"], "[]");
}

#[tokio::test]
async fn channel_reply_encodes_the_messageid_suffix() {
    let mock = Mock::new(&[200, 200]);
    messages(&mock)
        .edit_message(
            &ConversationRef::channel_reply("19:c@thread.tacv2", "root1"),
            "r1",
            "x",
        )
        .await
        .unwrap();
    assert_eq!(
        mock.requests()[1].url,
        format!("{BASE}/19%3Ac%40thread.tacv2%3Bmessageid%3Droot1/messages/r1")
    );
}

#[tokio::test]
async fn channel_root_uses_the_channel_id() {
    let mock = Mock::new(&[200, 200]);
    messages(&mock)
        .edit_message(
            &ConversationRef::channel_root("19:c@thread.tacv2"),
            "m1",
            "x",
        )
        .await
        .unwrap();
    assert_eq!(
        mock.requests()[1].url,
        format!("{BASE}/19%3Ac%40thread.tacv2/messages/m1")
    );
}

#[tokio::test]
async fn an_edit_sends_again_what_the_message_has() {
    let preview = |url: &str| serde_json::json!({"url": url, "previewenabled": true});
    let links = Value::Array(vec![
        preview("https://a.example/?x=1&y=2"),
        preview("https://gone.example/"),
    ]);
    let context = serde_json::json!({"messageId": 42});
    let mut mock = Mock::new(&[200, 200]);
    mock.message = serde_json::json!({"properties": {
        "importance": "high",
        "subject": "Plan",
        "files": "[{\"itemid\":\"f1\"}]",
        "cards": "[{\"cardClientId\":\"c1\"}]",
        "links": links.to_string(),
        "formatVariant": "TEAMS",
        "originalMessageContext": context,
        "originalMessageContext1": context,
        "mentions": "[{\"itemid\":0}]",
        "edittime": "1",
        "emotions": [],
        "languageStamp": "languages=en:99",
        "deletetime": null,
    }});
    messages(&mock)
        .edit_message(
            &ConversationRef::chat("19:a"),
            "m1",
            "<a href=\"https://a.example/?x=1&amp;y=2\">link</a>",
        )
        .await
        .unwrap();
    let requests = mock.requests();
    let mut properties = requests[1].body.as_ref().unwrap()["properties"].clone();
    let edited_at = properties.as_object_mut().unwrap().remove("edittime");
    assert_ne!(edited_at, Some(serde_json::json!("1")));
    let expected = serde_json::json!({
        "importance": "high",
        "subject": "Plan",
        "files": "[{\"itemid\":\"f1\"}]",
        "cards": "[{\"cardClientId\":\"c1\"}]",
        "links": Value::Array(vec![preview("https://a.example/?x=1&y=2")]).to_string(),
        "formatVariant": "TEAMS",
        "originalMessageContext": context,
        "originalMessageContext1": context,
    });
    assert_eq!(properties, expected);
}

#[tokio::test]
async fn an_edit_keeps_the_preview_of_an_address_with_an_apostrophe() {
    let url = "https://a.example/o'neill?x=1&y=2";
    let links = serde_json::json!([{"url": url, "previewenabled": true}]).to_string();
    for href in [
        "https://a.example/o&#x27;neill?x=1&amp;y=2",
        "https://a.example/o&#39;neill?x=1&amp;y=2",
        "https://a.example/o'neill?x=1&amp;y=2",
        "https://a.example/o'neill?x=1&y=2",
    ] {
        let mut mock = Mock::new(&[200, 200]);
        mock.message = serde_json::json!({"properties": {"links": links}});
        messages(&mock)
            .edit_message(
                &ConversationRef::chat("19:a"),
                "m1",
                &format!("<a href=\"{href}\">link</a>"),
            )
            .await
            .unwrap();
        let sent = mock.requests()[1].body.clone().unwrap();
        assert_eq!(sent["properties"]["links"], links, "{href}");
    }
}

#[tokio::test]
async fn an_edit_of_a_forward_sends_the_forwarded_messages_again() {
    let quote = |text: &str| {
        format!("<blockquote itemtype=\"http://schema.skype.com/Forward\">{text}</blockquote>")
    };
    let first = quote("<blockquote itemtype=\"http://schema.skype.com/Reply\">a</blockquote>b");
    let second = quote("<p>c</p>");
    let mut mock = Mock::new(&[200, 200]);
    mock.message = serde_json::json!({
        "content": format!("<p>old</p>{first}{second}"),
        "properties": {
            "forwardTemplateId": "basic_forward_message_template",
            "originalMessageContext": {"messageId": 42, "originalThreadId": "19:b", "threadType": "chat"},
            "originalMessageContext1": "{\"messageId\":\"43\"}",
            "additionalMessageContext": {},
            "replyPermission": "AuthorAndOwners",
        },
    });
    messages(&mock)
        .edit_message(
            &ConversationRef::chat("19:a"),
            "m1",
            "<attachment id=\"42\"></attachment><attachment id=\"43\"></attachment><p>new</p>",
        )
        .await
        .unwrap();
    let body = mock.requests()[1].body.clone().unwrap();
    assert_eq!(body["content"], format!("<p>new</p>{first}{second}"));
    let mut properties = body["properties"].clone();
    properties.as_object_mut().unwrap().remove("edittime");
    let expected = serde_json::json!({
        "forwardTemplateId": "basic_forward_message_template",
        "originalMessageContext": {"messageId": 42, "originalThreadId": "19:b"},
        "originalMessageContext1": {"messageId": "43"},
        "additionalMessageContext": {},
        "replyPermission": "AuthorAndOwners",
    });
    assert_eq!(properties, expected);
}

#[tokio::test]
async fn an_edit_keeps_the_mentions_that_are_still_in_the_text() {
    let mut mock = Mock::new(&[200, 200, 200, 200]);
    mock.message = serde_json::json!({"properties": {"mentions": "[{\"itemid\":0}]"}});
    let html = "<span itemtype=\"http://schema.skype.com/Mention\" itemid=\"0\">Ada</span> hi";
    let chat = ConversationRef::chat("19:a");
    let new = "[{\"itemid\":0,\"mri\":\"8:orgid:ada\"}]";
    for mentions in [None, Some(new)] {
        messages(&mock)
            .edit_message_with(
                &chat,
                "m1",
                html,
                &EditChanges {
                    mentions,
                    ..EditChanges::default()
                },
            )
            .await
            .unwrap();
    }
    let sent = |index: usize| {
        mock.requests()[index].body.as_ref().unwrap()["properties"]["mentions"].clone()
    };
    assert_eq!(sent(1), "[{\"itemid\":0}]");
    assert_eq!(sent(3), new);
}

#[tokio::test]
async fn an_edit_adds_files_to_those_the_message_has() {
    let new_files = [serde_json::json!({"itemid": "f2"})];
    for (before, after) in [
        (
            Value::from(r#"[{"itemid":"f1"}]"#),
            r#"[{"itemid":"f1"},{"itemid":"f2"}]"#,
        ),
        (Value::Null, r#"[{"itemid":"f2"}]"#),
    ] {
        let mut mock = Mock::new(&[200, 200]);
        mock.message = serde_json::json!({"properties": {"importance": "high", "files": before}});
        let changes = EditChanges {
            importance: Some(""),
            new_files: &new_files,
            ..EditChanges::default()
        };
        messages(&mock)
            .edit_message_with(&ConversationRef::chat("19:a"), "m1", "x", &changes)
            .await
            .unwrap();
        let properties = mock.requests()[1].body.as_ref().unwrap()["properties"].clone();
        assert_eq!(properties["files"], after);
        assert_eq!(properties["importance"], "");
    }
}

#[tokio::test]
async fn an_edit_takes_out_only_the_files_it_names() {
    let mut mock = Mock::new(&[200, 200]);
    let files = r#"[{"itemid":"f1"},{"itemid":"f2","id":"f2"},{"id":"f3"}]"#;
    mock.message = serde_json::json!({"properties": {"files": files}});
    let changes = EditChanges {
        removed_files: &["f2".to_owned(), "f3".to_owned()],
        ..EditChanges::default()
    };
    messages(&mock)
        .edit_message_with(&ConversationRef::chat("19:a"), "m1", "x", &changes)
        .await
        .unwrap();
    let body = mock.requests()[1].body.clone().unwrap();
    assert_eq!(body["properties"]["files"], r#"[{"itemid":"f1"}]"#);
}

#[tokio::test]
async fn an_edited_reply_stays_in_the_chat_it_was_shared_to() {
    let mut mock = Mock::new(&[200, 200]);
    mock.message = serde_json::json!({"properties": {"isSharedInMain": true}});
    messages(&mock)
        .edit_message(&ConversationRef::chat("19:a"), "m1", "x")
        .await
        .unwrap();
    let body = mock.requests()[1].body.clone().unwrap();
    assert_eq!(body["properties"]["isSharedInMain"], true);
}

#[tokio::test]
async fn a_message_that_cannot_be_read_is_not_edited() {
    let mock = Mock::new(&[500]);
    let edited = messages(&mock)
        .edit_message(&ConversationRef::chat("19:a"), "m1", "x")
        .await;
    assert!(edited.is_err());
    assert_eq!(mock.requests().len(), 1, "nothing was written");
}

#[tokio::test]
async fn delete_is_soft_without_a_body() {
    let mock = Mock::new(&[200]);
    messages(&mock)
        .soft_delete_message(&ConversationRef::chat("19:a@thread.v2"), "m1")
        .await
        .unwrap();
    let requests = mock.requests();
    assert_eq!(requests[0].method, Method::Delete);
    assert_eq!(
        requests[0].url,
        format!("{BASE}/19%3Aa%40thread.v2/messages/m1?behavior=softDelete")
    );
    assert!(requests[0].body.is_none());
}

#[tokio::test]
async fn undelete_clears_the_delete_time_property_like_teams() {
    let mock = Mock::new(&[200]);
    messages(&mock)
        .undelete_message(&ConversationRef::chat("19:a@thread.v2"), "m1")
        .await
        .unwrap();
    let requests = mock.requests();
    assert_eq!(requests.len(), 1);
    assert_eq!(requests[0].method, Method::Delete);
    assert_eq!(
        requests[0].url,
        format!("{BASE}/19%3Aa%40thread.v2/messages/m1/properties?name=deletetime")
    );
    assert_eq!(
        requests[0].body,
        Some(serde_json::json!({"deletetime": null}))
    );
}

#[tokio::test]
async fn edit_retries_once_on_404() {
    let mock = Mock::new(&[404, 200, 404, 200]);
    messages(&mock)
        .edit_message(&ConversationRef::chat("19:a"), "m1", "x")
        .await
        .unwrap();
    let requests = mock.requests();
    assert_eq!(requests.len(), 4);
    assert_eq!(requests[2].url, requests[3].url);
}

#[tokio::test]
async fn edit_gives_up_after_the_second_404() {
    let mock = Mock::new(&[200, 404, 404]);
    let error = messages(&mock)
        .edit_message(&ConversationRef::chat("19:a"), "m1", "x")
        .await
        .unwrap_err();
    assert!(matches!(
        error,
        Error::Session(session::Error::Api { status: 404, .. })
    ));
    assert_eq!(mock.requests().len(), 3);
}

#[tokio::test]
async fn delete_does_not_retry_on_404() {
    let mock = Mock::new(&[404]);
    assert!(
        messages(&mock)
            .soft_delete_message(&ConversationRef::chat("19:a"), "m1")
            .await
            .is_err()
    );
    assert_eq!(mock.requests().len(), 1);
}

#[test]
fn messages_use_the_ic3_scope() {
    let scope = chatsvc::messages::messages_scope();
    assert_eq!(scope.resource, session::IC3);
    assert_eq!(scope.name, "Teams.AccessAsUser.All");
}

#[tokio::test]
async fn set_emotion_puts_key_and_numeric_timestamp() {
    let mock = Mock::new(&[200]);
    messages(&mock)
        .set_emotion(
            &ConversationRef::chat("19:a@thread.v2"),
            "m1",
            "1f603_grinningfacewithbigeyes",
        )
        .await
        .unwrap();
    let requests = mock.requests();
    assert_eq!(requests[0].method, Method::Put);
    assert!(
        requests[0]
            .url
            .ends_with("/messages/m1/properties?name=emotions")
    );
    let emotions = &requests[0].body.as_ref().unwrap()["emotions"];
    assert_eq!(emotions["key"], "1f603_grinningfacewithbigeyes");
    assert!(emotions["value"].is_number());
}

#[tokio::test]
async fn a_refused_reaction_key_leads_to_the_other_one_of_the_same_glyph() {
    let keys = chatsvc::reaction_keys_to_send("\u{231B}");
    assert_eq!(keys, ["holdon", "231b_hourglassdone"]);
    let conversation = ConversationRef::chat("19:a@thread.v2");
    let mock = Mock::new(&[400, 200]);
    messages(&mock)
        .set_first_accepted_emotion(&conversation, "m1", &keys)
        .await
        .unwrap();
    let requests = mock.requests();
    let sent = &requests[1].body.as_ref().unwrap()["emotions"]["key"];
    assert_eq!(sent, "231b_hourglassdone");

    let mock = Mock::new(&[403]);
    let denied = messages(&mock)
        .set_first_accepted_emotion(&conversation, "m1", &keys)
        .await;
    assert!(denied.is_err());
    assert_eq!(mock.requests().len(), 1);
}

#[tokio::test]
async fn unset_emotion_deletes_with_key_body_and_retries_a_500() {
    let mock = Mock::new(&[500, 200]);
    messages(&mock)
        .unset_emotion(&ConversationRef::chat("19:a@thread.v2"), "m1", "like")
        .await
        .unwrap();
    let requests = mock.requests();
    assert_eq!(requests.len(), 2);
    assert_eq!(requests[1].method, Method::Delete);
    assert!(requests[1].url.ends_with("/properties?name=emotions"));
    assert_eq!(
        requests[1].body.as_ref().unwrap(),
        &serde_json::json!({"emotions": {"key": "like"}})
    );
}

#[tokio::test]
async fn emotion_gives_up_after_the_second_500() {
    let mock = Mock::new(&[500, 500]);
    assert!(
        messages(&mock)
            .set_emotion(&ConversationRef::chat("19:a"), "m1", "like")
            .await
            .is_err()
    );
    assert_eq!(mock.requests().len(), 2);
}

#[tokio::test]
async fn unset_emotions_tries_every_key_and_succeeds_if_one_does() {
    let mock = Mock::new(&[404, 200]);
    messages(&mock)
        .unset_emotions(&ConversationRef::chat("19:a"), "m1", &["primary", "alias"])
        .await
        .unwrap();
    let requests = mock.requests();
    assert_eq!(requests.len(), 2);
    assert_eq!(
        requests[0].body.as_ref().unwrap()["emotions"]["key"],
        "primary"
    );
    assert_eq!(
        requests[1].body.as_ref().unwrap()["emotions"]["key"],
        "alias"
    );
}

#[tokio::test]
async fn unset_emotions_fails_when_every_key_fails() {
    let mock = Mock::new(&[404, 404]);
    assert!(
        messages(&mock)
            .unset_emotions(&ConversationRef::chat("19:a"), "m1", &["primary", "alias"])
            .await
            .is_err()
    );
}

#[tokio::test]
async fn send_typing_posts_a_control_message_without_retrying() {
    let mock = Mock::new(&[201, 500]);
    let chat = ConversationRef::chat("19:a@thread.v2");
    messages(&mock).send_typing(&chat).await.unwrap();
    assert!(messages(&mock).send_typing(&chat).await.is_err());
    let requests = mock.requests();
    assert_eq!(requests.len(), 2);
    assert_eq!(requests[0].method, Method::Post);
    assert_eq!(
        requests[0].url,
        format!("{BASE}/19%3Aa%40thread.v2/messages")
    );
    let start = requests[0].body.as_ref().unwrap();
    assert_eq!(start["messagetype"], "Control/Typing");
    assert_eq!(start["content"], "");
    assert_eq!(start["contenttype"], "Application/Message");
}

#[tokio::test]
async fn send_typing_addresses_a_channel_reply_thread() {
    let mock = Mock::new(&[201]);
    messages(&mock)
        .send_typing(&ConversationRef::channel_reply("19:c@thread.tacv2", "99"))
        .await
        .unwrap();
    assert_eq!(
        mock.requests()[0].url,
        format!("{BASE}/19%3Ac%40thread.tacv2%3Bmessageid%3D99/messages")
    );
}

#[tokio::test]
async fn set_links_puts_the_array_as_a_string() {
    let mock = Mock::new(&[200]);
    let links = r#"[{"itemid":"0","url":"https://a.example"}]"#;
    messages(&mock)
        .set_links(&ConversationRef::chat("19:a@thread.v2"), "m1", links)
        .await
        .unwrap();
    let requests = mock.requests();
    assert_eq!(requests[0].method, Method::Put);
    assert_eq!(
        requests[0].url,
        format!("{BASE}/19%3Aa%40thread.v2/messages/m1/properties?name=links")
    );
    assert_eq!(requests[0].body.as_ref().unwrap()["links"], links);
}

#[tokio::test]
async fn set_links_in_a_channel_reply_targets_the_thread_conversation() {
    let mock = Mock::new(&[200]);
    messages(&mock)
        .set_links(
            &ConversationRef::channel_reply("19:c@thread.tacv2", "root1"),
            "r1",
            "[]",
        )
        .await
        .unwrap();
    assert_eq!(
        mock.requests()[0].url,
        format!(
            "{BASE}/19%3Ac%40thread.tacv2%3Bmessageid%3Droot1/messages/r1/properties?name=links"
        )
    );
}

#[tokio::test]
async fn link_info_encodes_the_url_for_the_preview_service() {
    let mock = Mock::new(&[200]);
    messages(&mock)
        .link_info("https://a.example/x?y=1&z=2")
        .await
        .unwrap();
    assert_eq!(mock.requests()[0].method, Method::Get);
    assert_eq!(
        mock.requests()[0].url,
        "https://de-prod.asyncgw.teams.microsoft.com/urlp/v1/url/info?url=https%3A%2F%2Fa.example%2Fx%3Fy%3D1%26z%3D2"
    );
}

#[tokio::test]
async fn link_images_outside_the_preview_service_are_refused_without_a_request() {
    let mock = Mock::new(&[]);
    assert!(
        messages(&mock)
            .link_image("https://evil.example/a.png")
            .await
            .is_err()
    );
    assert!(mock.requests().is_empty());
}

#[tokio::test]
async fn list_message_links_asks_for_the_msnp24_view() {
    let mock = Mock::new(&[200]);
    messages(&mock)
        .list_message_links(&ConversationRef::channel_root("19:c@thread.tacv2"), 50)
        .await
        .unwrap();
    assert_eq!(
        mock.requests()[0].url,
        format!("{BASE}/19%3Ac%40thread.tacv2/messages?view=msnp24Equivalent&pageSize=50")
    );
}

struct ArrivalMock {
    requests: Mutex<Vec<Request>>,
}

impl chatsvc::messages::MessageTransport for &ArrivalMock {
    async fn send(&self, request: Request) -> Result<ApiResponse> {
        self.requests.lock().unwrap().push(request);
        Ok(ApiResponse {
            status: 201,
            body: serde_json::json!({"OriginalArrivalTime": 1727203440000.0}),
            retry_after: None,
        })
    }
}

#[tokio::test]
async fn post_message_sends_rich_text_to_the_reply_thread_and_returns_the_arrival_id() {
    let mock = ArrivalMock {
        requests: Mutex::new(Vec::new()),
    };
    let properties =
        serde_json::json!({"importance": "", "mentions": "[]", "formatVariant": "TEAMS"});
    let message_id = Messages::with_transport(&mock, "emea")
        .post_message(
            &ConversationRef::channel_reply("19:c@thread.tacv2", "99"),
            "<p>hi</p>",
            "Daniel",
            &properties,
        )
        .await
        .unwrap();
    assert_eq!(message_id, "1727203440000");
    let requests = mock.requests.lock().unwrap().clone();
    assert_eq!(requests[0].method, Method::Post);
    assert_eq!(
        requests[0].url,
        format!("{BASE}/19%3Ac%40thread.tacv2%3Bmessageid%3D99/messages")
    );
    let body = requests[0].body.as_ref().unwrap();
    assert_eq!(body["messagetype"], "RichText/Html");
    assert_eq!(body["contenttype"], "text");
    assert_eq!(body["content"], "<p>hi</p>");
    assert_eq!(body["imdisplayname"], "Daniel");
    assert_eq!(body["properties"], properties);
    assert_eq!(body["amsreferences"], serde_json::json!([]));
    assert_eq!(body["replyChainId"], "99", "the body names the root too");
    let client_message_id = body["clientmessageid"].as_str().unwrap();
    assert!((2..=19).contains(&client_message_id.len()));
    assert!(
        client_message_id
            .chars()
            .all(|character| character.is_ascii_digit())
    );
}

#[tokio::test]
async fn only_a_channel_reply_names_the_root_of_its_thread_in_the_body() {
    let mock = ArrivalMock {
        requests: Mutex::new(Vec::new()),
    };
    let properties = serde_json::json!({"importance": ""});
    for conversation in [
        ConversationRef::channel_root("19:c@thread.tacv2"),
        ConversationRef::chat("19:chat@thread.v2"),
        // A reply in a chat thread was not captured with it: it is sent as before.
        ConversationRef::channel_reply("19:chat@thread.v2", "99"),
    ] {
        Messages::with_transport(&mock, "emea")
            .post_message(&conversation, "<p>hi</p>", "Daniel", &properties)
            .await
            .unwrap();
    }
    for request in mock.requests.lock().unwrap().iter() {
        let body = request.body.as_ref().unwrap();
        assert!(body.get("replyChainId").is_none(), "{}", request.url);
    }
}

#[tokio::test]
async fn cards_go_to_the_cards_property_of_the_post() {
    let mock = Mock::new(&[404, 200]);
    messages(&mock)
        .set_cards(
            &ConversationRef::ChannelRoot {
                channel_id: "19:c@thread.skype".into(),
            },
            "17",
            "[]",
        )
        .await
        .unwrap();
    let requests = mock.requests();
    assert_eq!(requests.len(), 2);
    assert_eq!(requests[1].method, Method::Put);
    assert_eq!(
        requests[1].url,
        format!("{BASE}/19%3Ac%40thread.skype/messages/17/properties?name=cards")
    );
    assert_eq!(requests[1].body.as_ref().unwrap()["cards"], "[]");
}

struct ReplyMock {
    status: u16,
    body: Value,
}

impl chatsvc::messages::MessageTransport for &ReplyMock {
    async fn send(&self, _request: Request) -> Result<ApiResponse> {
        Ok(ApiResponse {
            status: self.status,
            body: self.body.clone(),
            retry_after: None,
        })
    }
}

async fn post_with(status: u16, body: Value) -> Result<String> {
    let mock = ReplyMock { status, body };
    Messages::with_transport(&mock, "emea")
        .post_message(
            &ConversationRef::chat("19:a@thread.v2"),
            "<p>hi</p>",
            "Daniel",
            &serde_json::json!({}),
        )
        .await
}

#[tokio::test]
async fn post_message_reads_alternate_id_fields() {
    for (key, value, expected) in [
        (
            "originalArrivalTime",
            serde_json::json!(1727203440000u64),
            "1727203440000",
        ),
        (
            "ORIGINALARRIVALTIME",
            serde_json::json!("1727203440001"),
            "1727203440001",
        ),
        ("ID", serde_json::json!("1727203440002"), "1727203440002"),
        (
            "MessageId",
            serde_json::json!(1727203440003u64),
            "1727203440003",
        ),
    ] {
        let body = serde_json::json!({ key: value });
        assert_eq!(post_with(201, body).await.unwrap(), expected, "{key}");
    }
}

#[tokio::test]
async fn post_message_reads_the_id_from_a_created_location_header() {
    let body = serde_json::json!({
        "location": "https://teams.cloud.microsoft/api/chatsvc/amer/v1/users/ME/conversations/19%3Aa%40thread.v2/messages/1727203440000?x=1"
    });
    assert_eq!(post_with(201, body).await.unwrap(), "1727203440000");
}

#[tokio::test]
async fn post_message_ignores_a_location_that_is_not_a_message() {
    for (status, body) in [
        (
            201,
            serde_json::json!({"location": "https://teams.cloud.microsoft/"}),
        ),
        (
            201,
            serde_json::json!({"location": "https://teams.cloud.microsoft/messages"}),
        ),
        (
            200,
            serde_json::json!({"location": "https://teams.cloud.microsoft/messages/1727203440000"}),
        ),
    ] {
        let error = post_with(status, body).await.unwrap_err();
        assert!(
            matches!(error, Error::UnexpectedAnswer(_)),
            "{status}: {error:?}"
        );
    }
}

#[tokio::test]
async fn post_message_reports_the_status_and_shape_of_a_malformed_answer() {
    let body = serde_json::json!({
        "_metadata": {"type": "x"},
        "messages": [{"content": "private message text"}],
        "tenantId": "t"
    });
    let error = post_with(200, body).await.unwrap_err();
    let Error::UnexpectedAnswer(message) = error else {
        panic!("expected UnexpectedAnswer, got {error:?}");
    };
    assert!(message.contains("HTTP 200"), "{message}");
    assert!(
        message.contains("keys [_metadata, messages, tenantId]"),
        "{message}"
    );
    assert!(!message.contains("private message text"), "{message}");
}

#[tokio::test]
async fn post_message_reports_a_redirect_instead_of_a_missing_id() {
    let body = serde_json::json!({
        "location": "https://teams.cloud.microsoft/api/chatsvc/amer/v1/users/ME/conversations/19%3Aa%40thread.v2/messages"
    });
    let error = post_with(302, body).await.unwrap_err();
    assert!(matches!(
        error,
        Error::Session(session::Error::Api { status: 302, .. })
    ));
}
