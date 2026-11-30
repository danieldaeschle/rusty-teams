use std::sync::Arc;

use chrono::{Duration, TimeZone};
use graph::{Chat, Message};
use serde_json::json;
use teams_core::{CoreEvent, SyncEngine};

use super::common::*;

fn millis(minute: i64) -> i64 {
    (base() + Duration::minutes(minute)).timestamp_millis()
}
fn horizon_of(user: &str, read_minute: i64, at_minute: i64) -> chatsvc::MemberHorizon {
    chatsvc::receipts::parse_horizon(
        &format!("8:orgid:{user}"),
        &format!(
            "{};{};6638000000000000001",
            millis(read_minute),
            millis(at_minute)
        ),
    )
    .unwrap()
}
fn own_message(id: u32, minute: i64) -> Message {
    serde_json::from_value(json!({
        "id": format!("m{id:04}"),
        "messageType": "message",
        "createdDateTime": (base() + Duration::minutes(minute)).to_rfc3339(),
        "from": {"user": {"id": ME, "displayName": "Me Myself"}},
        "body": {"contentType": "html", "content": "<p>mine</p>"},
    }))
    .unwrap()
}
fn group_chat(id: &str) -> Chat {
    serde_json::from_value(json!({
        "id": id,
        "topic": "Planning",
        "chatType": "group",
        "lastUpdatedDateTime": base().to_rfc3339(),
        "members": [
            {"userId": ME, "displayName": "Me Myself"},
            {"userId": "user-ada", "displayName": "Ada Example"},
            {"userId": "user-bob", "displayName": "Bob Example"},
            {"userId": "user-cy", "displayName": "Cy Example"}
        ],
        "viewpoint": {"lastMessageReadDateTime": base().to_rfc3339(), "isHidden": false},
    }))
    .unwrap()
}
async fn receipt_engine(fake: &Arc<Fake>, chats: Vec<Chat>) -> SyncEngine<Handle> {
    *fake.chats.lock().unwrap() = chats;
    fake.set_chat_messages(vec![
        own_message(1, 1),
        message(2, 2, "<p>theirs</p>"),
        own_message(3, 3),
    ]);
    let engine = engine_with(fake, small_pages())
        .with_receipt_debounce(std::time::Duration::from_millis(60));
    engine.refresh_sidebar().await.unwrap();
    engine.fetch_newer(CHAT).await.unwrap();
    engine
}
fn one_on_one() -> Chat {
    chat(CHAT, None, 5, 5, ME, false)
}
#[tokio::test]
async fn one_on_one_read_up_to_horizon() {
    let fake = Arc::new(Fake::default());
    let engine = receipt_engine(&fake, vec![one_on_one()]).await;
    *fake.horizons.lock().unwrap() =
        vec![horizon_of("user-me", 3, 3), horizon_of("user-ada", 2, 9)];
    let mut events = engine.subscribe();
    engine.refresh_receipts(CHAT).await.unwrap();
    assert_eq!(
        events.try_recv().unwrap(),
        CoreEvent::ReceiptsChanged {
            conversation_id: CHAT.into()
        }
    );
    assert_eq!(
        engine.receipt_state(CHAT, "m0001"),
        teams_core::ReceiptState::Read {
            readers: vec![teams_core::ReceiptReader {
                name: "Ada Example".into(),
                at: base() + Duration::minutes(9),
            }],
            total_others: 1,
        }
    );
    assert_eq!(
        engine.receipt_state(CHAT, "m0003"),
        teams_core::ReceiptState::Sent
    );
    assert_eq!(
        engine.receipt_state(CHAT, "m0002"),
        teams_core::ReceiptState::Unknown
    );
    assert_eq!(
        engine.receipt_state(CHAT, "missing"),
        teams_core::ReceiptState::Unknown
    );
}
#[tokio::test]
async fn stored_horizons_show_receipts_after_a_restart_before_any_refresh() {
    let fake = Arc::new(Fake::default());
    let engine = receipt_engine(&fake, vec![one_on_one()]).await;
    *fake.horizons.lock().unwrap() =
        vec![horizon_of("user-me", 3, 3), horizon_of("user-ada", 2, 9)];
    engine.refresh_receipts(CHAT).await.unwrap();
    let restarted =
        SyncEngine::with_config(Handle(fake.clone()), engine.store().clone(), small_pages());
    fake.horizons.lock().unwrap().clear();

    assert!(matches!(
        restarted.receipt_state(CHAT, "m0001"),
        teams_core::ReceiptState::Read { .. }
    ));
    assert_eq!(
        restarted.receipt_state(CHAT, "m0003"),
        teams_core::ReceiptState::Sent
    );
}
#[tokio::test]
async fn horizon_equal_to_creation_time_counts_as_read() {
    let fake = Arc::new(Fake::default());
    let engine = receipt_engine(&fake, vec![one_on_one()]).await;
    *fake.horizons.lock().unwrap() = vec![horizon_of("user-ada", 3, 3)];
    engine.refresh_receipts(CHAT).await.unwrap();
    assert!(matches!(
        engine.receipt_state(CHAT, "m0003"),
        teams_core::ReceiptState::Read { .. }
    ));
}
#[tokio::test]
async fn nobody_read_means_sent() {
    let fake = Arc::new(Fake::default());
    let engine = receipt_engine(&fake, vec![one_on_one()]).await;
    *fake.horizons.lock().unwrap() =
        vec![horizon_of("user-me", 3, 3), horizon_of("user-ada", 0, 0)];
    engine.refresh_receipts(CHAT).await.unwrap();
    assert_eq!(
        engine.receipt_state(CHAT, "m0001"),
        teams_core::ReceiptState::Sent
    );
    assert_eq!(
        engine.receipt_state(CHAT, "m0003"),
        teams_core::ReceiptState::Sent
    );
}
#[tokio::test]
async fn group_partial_read_lists_who_and_total() {
    let fake = Arc::new(Fake::default());
    let engine = receipt_engine(&fake, vec![group_chat(CHAT)]).await;
    *fake.horizons.lock().unwrap() = vec![
        horizon_of("user-me", 3, 3),
        horizon_of("user-cy", 3, 8),
        horizon_of("user-ada", 1, 6),
        horizon_of("user-bob", 0, 0),
    ];
    engine.refresh_receipts(CHAT).await.unwrap();
    let names = |state: teams_core::ReceiptState| match state {
        teams_core::ReceiptState::Read {
            readers,
            total_others,
        } => (
            readers
                .into_iter()
                .map(|reader| reader.name)
                .collect::<Vec<_>>(),
            total_others,
        ),
        other => panic!("expected read, got {other:?}"),
    };
    assert_eq!(
        names(engine.receipt_state(CHAT, "m0001")),
        (vec!["Ada Example".to_owned(), "Cy Example".to_owned()], 3)
    );
    assert_eq!(
        names(engine.receipt_state(CHAT, "m0003")),
        (vec!["Cy Example".to_owned()], 3)
    );
}
fn meeting_chat() -> Chat {
    let mut chat = one_on_one();
    chat.chat_type = "meeting".into();
    chat
}
#[tokio::test]
async fn meeting_chats_without_horizons_mark_own_messages_sent() {
    let fake = Arc::new(Fake::default());
    let engine = receipt_engine(&fake, vec![meeting_chat()]).await;
    engine.refresh_receipts(CHAT).await.unwrap();
    assert_eq!(
        engine.receipt_state(CHAT, "m0001"),
        teams_core::ReceiptState::Sent
    );
    assert_eq!(
        engine.receipt_state(CHAT, "m0002"),
        teams_core::ReceiptState::Unknown
    );
}
#[tokio::test]
async fn meeting_chats_take_their_system_events_from_chatsvc() {
    let fake = Arc::new(Fake::default());
    *fake.thread_activities.lock().unwrap() = vec![chatsvc::ThreadActivity {
        message_id: "activity-1".into(),
        created_at: base(),
        initiator_id: Some(ME.into()),
        kind: chatsvc::ThreadActivityKind::TopicUpdated {
            topic: "Tree service".into(),
        },
    }];
    let engine = receipt_engine(&fake, vec![meeting_chat()]).await;
    let records = engine.open_conversation(CHAT).unwrap();
    let event = records
        .iter()
        .find(|record| record.message_id == "activity-1")
        .and_then(teams_core::roster_event::roster_event)
        .expect("meeting event stored");
    assert_eq!(
        event.change,
        teams_core::roster_event::RosterChange::MeetingNamed
    );
    assert_eq!(records.len(), 4);
}
#[tokio::test]
async fn disabled_receipts_are_unknown() {
    let fake = Arc::new(Fake::default());
    let engine = receipt_engine(&fake, vec![one_on_one()]).await;
    engine.refresh_receipts(CHAT).await.unwrap();
    assert_eq!(
        engine.receipt_state(CHAT, "m0001"),
        teams_core::ReceiptState::Unknown
    );
    *fake.horizons.lock().unwrap() = vec![horizon_of("user-me", 3, 3)];
    engine.refresh_receipts(CHAT).await.unwrap();
    assert_eq!(
        engine.receipt_state(CHAT, "m0001"),
        teams_core::ReceiptState::Unknown
    );
}
#[tokio::test]
async fn disabling_after_reading_clears_the_state_and_announces() {
    let fake = Arc::new(Fake::default());
    let engine = receipt_engine(&fake, vec![one_on_one()]).await;
    *fake.horizons.lock().unwrap() = vec![horizon_of("user-ada", 3, 3)];
    engine.refresh_receipts(CHAT).await.unwrap();
    let mut events = engine.subscribe();
    fake.horizons.lock().unwrap().clear();
    engine.refresh_receipts(CHAT).await.unwrap();
    assert_eq!(
        events.try_recv().unwrap(),
        CoreEvent::ReceiptsChanged {
            conversation_id: CHAT.into()
        }
    );
    assert_eq!(
        engine.receipt_state(CHAT, "m0001"),
        teams_core::ReceiptState::Unknown
    );
}
#[tokio::test]
async fn unchanged_horizons_announce_nothing() {
    let fake = Arc::new(Fake::default());
    let engine = receipt_engine(&fake, vec![one_on_one()]).await;
    *fake.horizons.lock().unwrap() = vec![horizon_of("user-ada", 3, 3)];
    engine.refresh_receipts(CHAT).await.unwrap();
    let mut events = engine.subscribe();
    engine.refresh_receipts(CHAT).await.unwrap();
    assert!(events.try_recv().is_err());
}
#[tokio::test]
async fn channels_and_deleted_messages_have_no_state() {
    let fake = Arc::new(Fake::default());
    let engine = receipt_engine(&fake, vec![one_on_one()]).await;
    *fake.horizons.lock().unwrap() = vec![horizon_of("user-ada", 3, 3)];
    engine.refresh_receipts(CHAT).await.unwrap();
    let mut deleted = engine.open_conversation(CHAT).unwrap().remove(0);
    deleted.deleted = true;
    assert_eq!(
        engine.receipt_state_for(&deleted),
        teams_core::ReceiptState::Unknown
    );
    engine.refresh_receipts(CHANNEL).await.unwrap_err();
    assert_eq!(*fake.horizon_calls.lock().unwrap(), 1);
}
#[tokio::test]
async fn read_event_burst_triggers_one_fetch() {
    let fake = Arc::new(Fake::default());
    let engine = receipt_engine(&fake, vec![one_on_one()]).await;
    *fake.horizons.lock().unwrap() = vec![horizon_of("user-ada", 1, 4)];
    engine.refresh_receipts(CHAT).await.unwrap();
    let before = *fake.horizon_calls.lock().unwrap();
    *fake.horizons.lock().unwrap() = vec![horizon_of("user-ada", 3, 7)];
    let event = read_event(Some(CHAT));
    let started = std::time::Instant::now();
    tokio::join!(
        engine.handle_receipt_event(&event),
        engine.handle_receipt_event(&event),
        engine.handle_receipt_event(&event),
    );
    assert!(started.elapsed() >= std::time::Duration::from_millis(60));
    assert_eq!(*fake.horizon_calls.lock().unwrap(), before + 1);
    assert!(matches!(
        engine.receipt_state(CHAT, "m0003"),
        teams_core::ReceiptState::Read { .. }
    ));
}
pub(crate) fn read_event(conversation_id: Option<&str>) -> chatsvc::MessageEvent {
    chatsvc::MessageEvent {
        resource_type: "NewMessage".into(),
        kind: chatsvc::EventKind::ReadReceipt,
        conversation_id: conversation_id.map(str::to_owned),
        message_id: None,
        received_at: base(),
    }
}
#[tokio::test]
async fn events_for_other_kinds_or_unopened_chats_do_nothing() {
    let fake = Arc::new(Fake::default());
    let engine = receipt_engine(&fake, vec![one_on_one()]).await;
    let mut typing = read_event(Some(CHAT));
    typing.kind = chatsvc::EventKind::Typing;
    engine.handle_receipt_event(&typing).await;
    engine.handle_receipt_event(&read_event(Some(CHAT))).await;
    engine.handle_receipt_event(&read_event(None)).await;
    assert_eq!(*fake.horizon_calls.lock().unwrap(), 0);
}
#[tokio::test]
async fn reconnect_refetches_known_chats_only() {
    let fake = Arc::new(Fake::default());
    let engine = receipt_engine(&fake, vec![one_on_one()]).await;
    let status = |kind| chatsvc::StatusEvent {
        kind,
        detail: String::new(),
    };
    engine
        .handle_receipt_status(&status(chatsvc::StatusKind::Connected))
        .await;
    assert_eq!(*fake.horizon_calls.lock().unwrap(), 0);
    *fake.horizons.lock().unwrap() = vec![horizon_of("user-ada", 1, 4)];
    engine.refresh_receipts(CHAT).await.unwrap();
    engine
        .handle_receipt_status(&status(chatsvc::StatusKind::Disconnected))
        .await;
    assert_eq!(*fake.horizon_calls.lock().unwrap(), 1);
    *fake.horizons.lock().unwrap() = vec![horizon_of("user-ada", 3, 7)];
    let mut events = engine.subscribe();
    engine
        .handle_receipt_status(&status(chatsvc::StatusKind::MessageLoss))
        .await;
    assert_eq!(*fake.horizon_calls.lock().unwrap(), 2);
    assert!(matches!(
        events.try_recv().unwrap(),
        CoreEvent::ReceiptsChanged { .. }
    ));
}
