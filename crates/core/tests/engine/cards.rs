use std::sync::Arc;

use graph::Message;
use serde_json::json;
use teams_core::SyncEngine;

use super::common::*;

const BOT_GUID: &str = "0000aaaa-0000-0000-0000-000000000001";
pub(crate) fn chat_app(app_id: &str, name: &str, bot_ids: &[&str]) -> chatsvc::ChatApp {
    chatsvc::ChatApp {
        app_id: app_id.to_owned(),
        name: name.to_owned(),
        short_description: None,
        bot_ids: bot_ids.iter().map(|bot| (*bot).to_owned()).collect(),
        icon_url: None,
        accent_color: None,
        web_application_resource: None,
        valid_domains: Vec::new(),
        tabs: Vec::new(),
        commands: Vec::new(),
    }
}
fn bot_message(application_id: &str) -> Message {
    serde_json::from_value(json!({
        "id": "m0001",
        "messageType": "message",
        "createdDateTime": base().to_rfc3339(),
        "from": {"application": {"id": application_id, "displayName": "Wiki Bot"}},
        "body": {"contentType": "html", "content": "<attachment id=\"a1\"></attachment>"},
    }))
    .unwrap()
}
async fn card_engine(fake: &Arc<Fake>, application_id: &str) -> SyncEngine<Handle> {
    let engine = chat_engine(fake, small_pages()).await;
    fake.set_chat_messages(vec![bot_message(application_id)]);
    engine.fetch_newer(CHAT).await.unwrap();
    engine
}
fn submit_action(data: serde_json::Value) -> teams_core::CardAction {
    let card = json!({"body": [{"type": "TextBlock", "text": "x"}], "actions": [
        {"type": "Action.Submit", "title": "Go", "data": data}
    ]});
    teams_core::AdaptiveCard::parse(&card.to_string())
        .unwrap()
        .actions
        .remove(0)
}
#[tokio::test]
async fn card_submit_invokes_the_matching_bot_and_caches_the_apps() {
    let fake = Arc::new(Fake::default());
    *fake.apps.lock().unwrap() = vec![
        chat_app(
            "app-other",
            "Other",
            &["0000bbbb-0000-0000-0000-000000000002"],
        ),
        chat_app("app-wiki", "Wiki", &[BOT_GUID]),
    ];
    let engine = card_engine(&fake, BOT_GUID).await;
    let action = submit_action(json!({"type": "unwatch"}));

    let first = engine.card_action(CHAT, "m0001", 0, &action).await.unwrap();
    let second = engine.card_action(CHAT, "m0001", 0, &action).await.unwrap();

    assert_eq!(first, teams_core::CardActionOutcome::Sent);
    assert_eq!(second, first);
    assert_eq!(*fake.app_calls.lock().unwrap(), 1);
    let invokes = fake.invokes.lock().unwrap();
    assert_eq!(invokes[0].app_id, "app-wiki");
    assert_eq!(invokes[0].bot_id, BOT_GUID);
    assert_eq!(invokes[0].name.as_deref(), Some("messageback"));
    assert_eq!(invokes[0].value, json!({"type": "unwatch"}));
    assert_eq!(invokes[0].server_message_id.as_deref(), Some("m0001"));
    assert_eq!(invokes[0].conversation_id, CHAT);
    assert_eq!(invokes[0].display_name, "Me Myself");
}
#[tokio::test]
async fn a_dialog_submit_goes_to_the_app_that_opened_it_after_the_chat_apps_changed() {
    let fake = Arc::new(Fake::default());
    *fake.apps.lock().unwrap() = vec![chat_app("app-wiki", "Wiki", &[BOT_GUID])];
    let engine = card_engine(&fake, BOT_GUID).await;
    let opener = engine.card_app(CHAT, "m0001", 0).await.unwrap();
    *fake.apps.lock().unwrap() = vec![chat_app("app-replaced", "Replaced", &[BOT_GUID])];
    tokio::time::pause();
    tokio::time::advance(std::time::Duration::from_secs(301)).await;
    assert!(engine.refresh_chat_apps(CHAT).await);
    assert_eq!(
        engine.card_app(CHAT, "m0001", 0).await.unwrap().0.app_id,
        "app-replaced"
    );

    engine
        .task_submit_to(&opener, CHAT, "m0001", json!({"answer": "yes"}))
        .await
        .unwrap();

    let invokes = fake.invokes.lock().unwrap();
    assert_eq!(invokes[0].app_id, "app-wiki");
    assert_eq!(invokes[0].bot_id, BOT_GUID);
    assert_eq!(invokes[0].name.as_deref(), Some("task/submit"));
}
#[tokio::test]
async fn a_bot_installed_for_the_user_answers_its_card_in_the_personal_chat() {
    let fake = Arc::new(Fake::default());
    *fake.apps.lock().unwrap() = vec![chat_app("app-tabs", "Tabs", &[])];
    *fake.user_apps.lock().unwrap() = vec![chat_app("app-notices", "Notices", &[BOT_GUID])];
    let engine = card_engine(&fake, BOT_GUID).await;
    let action = submit_action(json!({"optionId": "approve"}));

    engine.card_action(CHAT, "m0001", 0, &action).await.unwrap();
    engine.card_action(CHAT, "m0001", 0, &action).await.unwrap();

    assert_eq!(*fake.user_app_calls.lock().unwrap(), 1);
    let invokes = fake.invokes.lock().unwrap();
    assert_eq!(invokes[0].app_id, "app-notices");
    assert_eq!(invokes[0].bot_id, BOT_GUID);
}
#[tokio::test]
async fn card_action_never_falls_back_to_the_only_bot_app() {
    let fake = Arc::new(Fake::default());
    *fake.apps.lock().unwrap() = vec![
        chat_app("app-tabs", "Tabs", &[]),
        chat_app("app-wiki", "Wiki", &[BOT_GUID]),
    ];
    *fake.user_apps.lock().unwrap() = vec![chat_app(
        "app-notices",
        "Notices",
        &["0000cccc-0000-0000-0000-000000000003"],
    )];
    let engine = card_engine(&fake, "unrelated-id").await;
    assert!(
        engine
            .card_action(CHAT, "m0001", 0, &submit_action(json!({})))
            .await
            .is_err()
    );
    assert!(fake.invokes.lock().unwrap().is_empty());
}
#[tokio::test]
async fn a_matching_sender_app_can_refresh_automatically() {
    let fake = Arc::new(Fake::default());
    *fake.apps.lock().unwrap() = vec![chat_app("app-wiki", "Wiki", &[BOT_GUID])];
    let engine = card_engine(&fake, BOT_GUID).await;
    let action = teams_core::ExecuteAction {
        id: None,
        verb: Some("refresh".into()),
        data: json!({}),
    };
    engine
        .card_refresh(
            CHAT,
            "m0001",
            0,
            &action,
            teams_core::ExecuteTrigger::Automatic,
        )
        .await
        .unwrap();
    assert_eq!(fake.invokes.lock().unwrap().len(), 1);
}
#[tokio::test]
async fn message_extension_card_routes_by_its_persisted_app_id() {
    let fake = Arc::new(Fake::default());
    *fake.apps.lock().unwrap() = vec![
        chat_app("app-other", "Other", &["other-bot"]),
        chat_app("app-wiki", "Wiki", &[BOT_GUID]),
    ];
    let engine = chat_engine(&fake, small_pages()).await;
    let mut value = json!({
        "id": "m0001", "messageType": "message",
        "createdDateTime": base().to_rfc3339(),
        "body": {"contentType": "html", "content": "<attachment id=\"a1\"></attachment>"}
    });
    value["from"] = json!({"user": {"id": "user-author", "displayName": "Author"}});
    value["attachments"] = json!([{
        "id": "a1", "contentType": "application/vnd.microsoft.card.adaptive",
        "teamsAppId": "APP-WIKI", "content": "{\"type\":\"AdaptiveCard\",\"body\":[{\"type\":\"TextBlock\",\"text\":\"Card\"}]}"
    }]);
    fake.set_chat_messages(vec![serde_json::from_value(value).unwrap()]);
    engine.fetch_newer(CHAT).await.unwrap();
    engine
        .card_action(CHAT, "m0001", 0, &submit_action(json!({})))
        .await
        .unwrap();
    let action = teams_core::ExecuteAction {
        id: None,
        verb: Some("refresh".into()),
        data: json!({}),
    };
    assert!(
        engine
            .card_refresh(
                CHAT,
                "m0001",
                0,
                &action,
                teams_core::ExecuteTrigger::Automatic
            )
            .await
            .is_err()
    );
    assert_eq!(fake.invokes.lock().unwrap().len(), 1);
    engine
        .card_refresh(
            CHAT,
            "m0001",
            0,
            &action,
            teams_core::ExecuteTrigger::Manual,
        )
        .await
        .unwrap();
    let invokes = fake.invokes.lock().unwrap();
    assert_eq!(invokes.len(), 2);
    assert_eq!(invokes[0].app_id, "app-wiki");
    assert_eq!(invokes[0].bot_id, BOT_GUID);
}
#[tokio::test]
async fn user_card_routing_uses_only_the_clicked_parsed_card() {
    for first_app in [None, Some("app-other")] {
        let fake = Arc::new(Fake::default());
        *fake.apps.lock().unwrap() = vec![chat_app("app-wiki", "Wiki", &[BOT_GUID])];
        if first_app.is_some() {
            fake.apps
                .lock()
                .unwrap()
                .push(chat_app("app-other", "Other", &["other-bot"]));
        }
        let engine = chat_engine(&fake, small_pages()).await;
        let content =
            "{\"type\":\"AdaptiveCard\",\"body\":[{\"type\":\"TextBlock\",\"text\":\"Card\"}]}";
        let message: Message = serde_json::from_value(json!({
            "id": "m0001", "messageType": "message", "createdDateTime": base().to_rfc3339(),
            "from": {"user": {"id": "user-author"}},
            "body": {"contentType": "html", "content": "cards"},
            "attachments": [
                {"id":"invalid", "contentType":"application/vnd.microsoft.card.adaptive", "teamsAppId":"app-wiki", "content":"invalid"},
                {"id":"a", "contentType":"application/vnd.microsoft.card.adaptive", "teamsAppId":first_app, "content":content},
                {"id":"b", "contentType":"application/vnd.microsoft.card.adaptive", "teamsAppId":"app-wiki", "content":content}
            ]
        })).unwrap();
        fake.set_chat_messages(vec![message]);
        engine.fetch_newer(CHAT).await.unwrap();
        let first = engine
            .card_action(CHAT, "m0001", 0, &submit_action(json!({})))
            .await;
        if first_app.is_none() {
            assert!(first.is_err());
            assert!(fake.invokes.lock().unwrap().is_empty());
        } else {
            first.unwrap();
            assert_eq!(fake.invokes.lock().unwrap()[0].app_id, "app-other");
        }
        engine
            .card_action(CHAT, "m0001", 1, &submit_action(json!({})))
            .await
            .unwrap();
        assert_eq!(
            fake.invokes.lock().unwrap().last().unwrap().app_id,
            "app-wiki"
        );
    }
}
#[tokio::test]
async fn card_action_with_several_unmatched_bot_apps_is_an_error() {
    let fake = Arc::new(Fake::default());
    *fake.apps.lock().unwrap() = vec![
        chat_app("app-one", "One", &["bot-1"]),
        chat_app("app-two", "Two", &["bot-2"]),
    ];
    let engine = card_engine(&fake, "unrelated-id").await;
    let outcome = engine
        .card_action(CHAT, "m0001", 0, &submit_action(json!({})))
        .await;
    assert!(outcome.is_err());
    assert!(fake.invokes.lock().unwrap().is_empty());
}
#[tokio::test]
async fn card_answers_map_to_outcomes() {
    use chatsvc::{InvokeResponse, TaskContent, TaskContinue, TaskResponse};
    use teams_core::{CardActionOutcome, TaskDialog, TaskDialogKind};

    let fake = Arc::new(Fake::default());
    *fake.apps.lock().unwrap() = vec![chat_app("app-wiki", "Wiki", &[BOT_GUID])];
    let engine = card_engine(&fake, BOT_GUID).await;
    let action = submit_action(json!({"msteams": {"type": "task/fetch"}}));
    let answers = [
        (
            InvokeResponse::Card(json!({"type": "AdaptiveCard"})),
            CardActionOutcome::ReplaceCard(json!({"type": "AdaptiveCard"}).to_string()),
        ),
        (
            InvokeResponse::Message("Saved".into()),
            CardActionOutcome::Message("Saved".into()),
        ),
        (
            InvokeResponse::Task(TaskResponse::Message("Done".into())),
            CardActionOutcome::Message("Done".into()),
        ),
        (
            InvokeResponse::Failed {
                status_code: 500,
                message: "Broken".into(),
            },
            CardActionOutcome::Failed("The app answered 500: Broken".into()),
        ),
        (
            InvokeResponse::Task(TaskResponse::Continue(TaskContinue {
                title: Some("Settings".into()),
                width: None,
                height: Some(chatsvc::DialogLength::Pixels(300)),
                content: TaskContent::Url {
                    url: "https://bot.example/task".into(),
                    fallback_url: None,
                },
            })),
            CardActionOutcome::Dialog(TaskDialog {
                title: Some("Settings".into()),
                width: chatsvc::DialogLength::Pixels(520),
                height: chatsvc::DialogLength::Pixels(300),
                kind: TaskDialogKind::Url {
                    url: "https://bot.example/task".into(),
                    fallback_url: "https://bot.example/task".into(),
                },
            }),
        ),
        (
            InvokeResponse::Task(TaskResponse::Continue(TaskContinue {
                title: None,
                width: Some(chatsvc::DialogLength::Pixels(600)),
                height: Some(chatsvc::DialogLength::Pixels(400)),
                content: TaskContent::Card(json!({"type": "AdaptiveCard"})),
            })),
            CardActionOutcome::Dialog(TaskDialog {
                title: None,
                width: chatsvc::DialogLength::Pixels(600),
                height: chatsvc::DialogLength::Pixels(400),
                kind: TaskDialogKind::Card(json!({"type": "AdaptiveCard"}).to_string()),
            }),
        ),
    ];
    for (answer, expected) in answers {
        *fake.invoke_answer.lock().unwrap() = Some(answer);
        assert_eq!(
            engine.card_action(CHAT, "m0001", 0, &action).await.unwrap(),
            expected
        );
    }
    assert_eq!(
        fake.invokes.lock().unwrap()[0].name.as_deref(),
        Some("task/fetch")
    );
}
#[tokio::test]
async fn task_submit_wraps_the_data_for_the_dialog() {
    let fake = Arc::new(Fake::default());
    *fake.apps.lock().unwrap() = vec![chat_app("app-wiki", "Wiki", &[BOT_GUID])];
    let engine = card_engine(&fake, BOT_GUID).await;
    engine
        .task_submit(CHAT, "m0001", 0, json!({"choice": "a"}))
        .await
        .unwrap();
    let invokes = fake.invokes.lock().unwrap();
    assert_eq!(invokes[0].name.as_deref(), Some("task/submit"));
    assert_eq!(
        invokes[0].value,
        json!({"data": {"choice": "a"}, "context": {"theme": "dark"}})
    );
}
#[tokio::test]
async fn dialog_identity_names_the_user_and_the_tenant() {
    let fake = Arc::new(Fake::default());
    let engine = card_engine(&fake, BOT_GUID).await;
    let identity = engine.dialog_identity().await.unwrap();
    assert_eq!(identity.user_id, ME);
    assert_eq!(identity.display_name, "Me Myself");
    assert_eq!(identity.tenant_id, "tenant-1");
}
#[tokio::test]
async fn card_actions_without_a_payload_are_rejected() {
    let fake = Arc::new(Fake::default());
    let engine = card_engine(&fake, BOT_GUID).await;
    let card = json!({"body": [{"type": "TextBlock", "text": "x"}], "actions": [
        {"type": "Action.OpenUrl", "title": "Open", "url": "https://example.com"}
    ]});
    let action = teams_core::AdaptiveCard::parse(&card.to_string())
        .unwrap()
        .actions
        .remove(0);
    assert!(engine.card_action(CHAT, "m0001", 0, &action).await.is_err());
}
#[tokio::test]
async fn bot_messages_remember_their_application() {
    let fake = Arc::new(Fake::default());
    let engine = card_engine(&fake, BOT_GUID).await;
    let record = engine.open_conversation(CHAT).unwrap().remove(0);
    assert_eq!(record.sender_application_id.as_deref(), Some(BOT_GUID));
    assert_eq!(record.sender_id, None);
}
const PREVIEW_LINKS: &str =
    r#"[{"url":"https://a.example/x","preview":{"title":"Example"},"previewenabled":true}]"#;
#[tokio::test]
async fn links_from_the_chat_service_survive_the_next_graph_sync() {
    let fake = Arc::new(Fake::default());
    let engine = chat_engine(&fake, small_pages()).await;
    fake.set_chat_messages(vec![message(
        1,
        1,
        "<p><a href=\"https://a.example/x\">link</a></p>",
    )]);
    *fake.link_pages.lock().unwrap() = vec![chatsvc::MessageLinks {
        message_id: "m0001".into(),
        links_json: PREVIEW_LINKS.into(),
    }];

    let delta = engine.fetch_newer(CHAT).await.unwrap();
    assert_eq!(delta.added[0].links_json, PREVIEW_LINKS);
    assert_eq!(
        engine.open_conversation(CHAT).unwrap()[0].links_json,
        PREVIEW_LINKS
    );
    assert_eq!(*fake.link_page_calls.lock().unwrap(), [CHAT]);

    let again = engine.fetch_newer(CHAT).await.unwrap();
    assert!(again.is_empty());
    assert_eq!(
        engine.open_conversation(CHAT).unwrap()[0].links_json,
        PREVIEW_LINKS
    );
}
#[tokio::test]
async fn messages_without_anchors_do_not_ask_the_chat_service() {
    let fake = Arc::new(Fake::default());
    let engine = chat_engine(&fake, small_pages()).await;
    fake.set_chat_messages(vec![message(1, 1, "<p>plain</p>")]);
    engine.fetch_newer(CHAT).await.unwrap();
    assert!(fake.link_page_calls.lock().unwrap().is_empty());
}
#[tokio::test]
async fn a_failing_chat_service_leaves_no_preview() {
    let fake = Arc::new(Fake::default());
    let engine = chat_engine(&fake, small_pages()).await;
    fake.set_chat_messages(vec![message(1, 1, "<a href=\"https://a.example\">x</a>")]);
    let delta = engine.fetch_newer(CHAT).await.unwrap();
    assert_eq!(delta.added[0].links_json, "[]");
}
#[tokio::test]
async fn attaching_a_preview_puts_the_links_and_keeps_them_locally() {
    let fake = Arc::new(Fake::default());
    let engine = chat_engine(&fake, small_pages()).await;
    let sent = engine
        .send_message_with_mentions(CHAT, "see https://a.example/x", None, &[])
        .await
        .unwrap();
    let preview = engine
        .link_preview_for("https://a.example/x")
        .await
        .unwrap()
        .unwrap();

    engine
        .attach_link_preview(CHAT, &sent.message_id, &preview)
        .await
        .unwrap();

    let put = fake.links_put.lock().unwrap().clone();
    assert_eq!(put.len(), 1);
    assert_eq!(put[0].0, sent.message_id);
    assert!(put[0].1.contains("\"itemid\":\"0\""));
    let stored = engine
        .store()
        .messages_by_id(CHAT, std::slice::from_ref(&sent.message_id))
        .unwrap();
    assert_eq!(stored[&sent.message_id].links_json, put[0].1);
}
#[tokio::test]
async fn link_infos_are_fetched_once_per_url_and_internal_links_never() {
    let fake = Arc::new(Fake::default());
    let engine = chat_engine(&fake, small_pages()).await;
    for _ in 0..2 {
        engine
            .link_preview_for("https://a.example/x")
            .await
            .unwrap();
    }
    assert!(
        engine
            .link_preview_for("https://contoso.sharepoint.com/x")
            .await
            .unwrap()
            .is_none()
    );
    assert_eq!(*fake.link_info_calls.lock().unwrap(), 1);
}
#[tokio::test]
async fn feedback_goes_to_the_bot_that_answered() {
    use teams_core::BotReaction;

    let fake = Arc::new(Fake::default());
    *fake.apps.lock().unwrap() = vec![chat_app("app-wiki", "Wiki", &[BOT_GUID])];
    let engine = card_engine(&fake, BOT_GUID).await;
    let bot = engine.card_app(CHAT, "m0001", 0).await.unwrap();
    engine
        .feedback_form(&bot, CHAT, "m0001", BotReaction::Dislike)
        .await
        .unwrap();
    let form = json!({"feedbackText": "Too long"});
    engine
        .submit_feedback(&bot, CHAT, "m0001", BotReaction::Like, &form)
        .await
        .unwrap();

    let invokes = fake.invokes.lock().unwrap();
    assert_eq!(invokes[0].name.as_deref(), Some("message/fetchTask"));
    assert_eq!(
        invokes[0].value,
        json!({"data": {"actionName": "feedback", "actionValue": {"reaction": "dislike"}}})
    );
    assert_eq!(invokes[1].bot_id, BOT_GUID);
    assert_eq!(invokes[1].name.as_deref(), Some("message/submitAction"));
    assert_eq!(
        invokes[1].value,
        json!({"actionName": "feedback", "actionValue": {
            "reaction": "like",
            "feedback": "{\"feedbackText\":\"Too long\"}",
        }})
    );
}

fn app_with_an_action() -> teams_core::ChatApp {
    teams_core::apps_in_answer(&json!({"value": {"definitions": [{
        "id": "app-tasks", "name": "Tasks", "inputExtensions": [{"botId": BOT_GUID, "commands": [
            {"id": "create", "title": "Create", "type": "action", "context": ["message"]},
        ]}],
    }]}}))
    .remove(0)
}

#[tokio::test]
async fn an_action_on_a_message_gets_the_message() {
    let fake = Arc::new(Fake::default());
    let engine = chat_engine(&fake, small_pages()).await;
    fake.set_chat_messages(vec![message(1, 1, "hi")]);
    engine.fetch_newer(CHAT).await.unwrap();
    *fake.extension_answer.lock().unwrap() =
        Some(teams_core::ExtensionAnswer::Message("Done".into()));
    let app = app_with_an_action();
    let step = teams_core::CommandStep::Open {
        theme: "default".into(),
    };
    let on = |message_id: &str| teams_core::CommandOrigin {
        conversation_id: CHAT.into(),
        message_id: Some(message_id.into()),
    };
    let command = &app.commands[0];
    let known = message(1, 1, "hi").id;
    let answer = engine
        .run_command(&app, command, &on(&known), step.clone())
        .await
        .unwrap();
    assert_eq!(answer, teams_core::ExtensionAnswer::Message("Done".into()));
    let unknown = engine.run_command(&app, command, &on("nobody"), step).await;
    assert!(unknown.is_err());
    let invokes = fake.invokes.lock().unwrap();
    assert_eq!(invokes.len(), 1);
    assert_eq!(invokes[0].value["messagePayload"]["id"], known.as_str());
    assert_eq!(invokes[0].value["commandContext"], "message");
    assert_eq!(invokes[0].server_message_id, None);
}

#[tokio::test]
async fn a_message_carries_the_card_of_an_app() {
    let fake = Arc::new(Fake::default());
    let engine = chat_engine(&fake, small_pages()).await;
    let card = teams_core::OutgoingCard {
        id: "card1".into(),
        app_id: "app-tasks".into(),
        app_name: "Tasks".into(),
        app_icon: None,
        content_type: "application/vnd.microsoft.card.adaptive".into(),
        content: r#"{"type":"AdaptiveCard","body":[{"type":"TextBlock","text":"Plan"}]}"#.into(),
    };
    let extras = teams_core::ScheduledExtras {
        cards: std::slice::from_ref(&card),
        ..Default::default()
    };
    engine
        .schedule_message_with_extras(CHAT, None, "<p>look</p>", &[], extras, base())
        .await
        .unwrap();
    let extras = teams_core::MessageExtras {
        cards: vec![card],
        ..Default::default()
    };
    engine
        .send_message_with_extras(CHAT, "<p>look</p>", None, &[], &extras)
        .await
        .unwrap();
    let posts = fake.chatsvc_posts.lock().unwrap();
    let (_, html, _, properties) = posts.last().expect("a post");
    assert!(html.contains(r#"itemid="card1""#), "{html}");
    let cards: serde_json::Value =
        serde_json::from_str(properties["cards"].as_str().unwrap()).unwrap();
    assert_eq!(cards[0]["cardClientId"], "card1");
    assert_eq!(cards[0]["content"]["body"][0]["text"], "Plan");
    let stored = engine.store().messages(CHAT, None, 5).unwrap();
    let shown = teams_core::attachments(stored.last().unwrap());
    assert!(shown[0].adaptive_card().is_some());
}
