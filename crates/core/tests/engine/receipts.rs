use std::sync::Arc;

use chrono::Duration;
use graph::{Chat, Message};
use serde_json::json;
use teams_core::{CoreEvent, SyncConfig, SyncEngine};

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
fn readers_of(state: teams_core::ReceiptState) -> (Vec<String>, usize) {
    match state {
        teams_core::ReceiptState::Read {
            readers,
            total_others,
        } => (
            readers.into_iter().map(|reader| reader.name).collect(),
            total_others,
        ),
        other => panic!("expected read, got {other:?}"),
    }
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
    assert_eq!(
        readers_of(engine.receipt_state(CHAT, "m0001")),
        (vec!["Ada Example".to_owned(), "Cy Example".to_owned()], 3)
    );
    assert_eq!(
        readers_of(engine.receipt_state(CHAT, "m0003")),
        (vec!["Cy Example".to_owned()], 3)
    );
}
fn member_horizon(member_id: &str, read_minute: Option<i64>) -> chatsvc::MemberHorizon {
    let read_until = read_minute.map_or(0, millis);
    chatsvc::receipts::parse_horizon(member_id, &format!("{read_until};{read_until};1")).unwrap()
}
#[tokio::test]
async fn everyone_has_read_counts_each_person_once_and_no_bot() {
    let ada = member_horizon("8:orgid:user-ada", Some(1));
    let bob = member_horizon("8:orgid:user-bob", Some(1));
    let cy = member_horizon("8:orgid:user-cy", Some(1));
    let cy_never_read = member_horizon("8:orgid:user-cy", None);
    let guest = "8:teamsvisitor:guest";
    let bot = member_horizon("28:bot-id", None);
    let everyone = vec![ada.clone(), bob.clone(), cy];
    let with = |more: chatsvc::MemberHorizon| [everyone.clone(), vec![more]].concat();
    let cases = [
        ("all three", everyone.clone(), true),
        ("no horizon for Cy", vec![ada.clone(), bob.clone()], false),
        ("Cy never read", vec![ada, bob, cy_never_read], false),
        ("unread guest", with(member_horizon(guest, None)), false),
        ("guest who read", with(member_horizon(guest, Some(1))), true),
        (
            "guest without an id who read",
            with(member_horizon(guest, Some(1))),
            true,
        ),
        ("silent guest without an id", everyone.clone(), false),
        ("bot", with(bot.clone()), true),
        ("bot by its bare id", with(bot), true),
    ];
    for (case, horizons, expected) in cases {
        let fake = Arc::new(Fake::default());
        let mut chat = group_chat(CHAT);
        // The chat list can hold a bot by its bare id.
        let bot_id = if case == "bot by its bare id" {
            "bot-id"
        } else {
            "28:bot-id"
        };
        let bot = json!({"userId": bot_id, "displayName": "Planner"});
        chat.members.push(serde_json::from_value(bot).unwrap());
        if case.contains("guest without an id") {
            let guest = json!({"userId": null, "displayName": "Guest"});
            chat.members.push(serde_json::from_value(guest).unwrap());
        }
        let engine = receipt_engine(&fake, vec![chat]).await;
        *fake.horizons.lock().unwrap() = horizons;
        engine.refresh_receipts(CHAT).await.unwrap();
        let state = engine.receipt_state(CHAT, "m0001");
        assert_eq!(state.read_by_everyone(), expected, "{case}");
        assert!(!engine.receipt_state(CHAT, "m0003").read_by_everyone());
    }
}
#[tokio::test]
async fn a_chat_partner_who_never_opened_the_chat_leaves_the_message_sent() {
    let fake = Arc::new(Fake::default());
    let engine = receipt_engine(&fake, vec![one_on_one()]).await;
    *fake.horizons.lock().unwrap() = vec![member_horizon("8:orgid:user-ada", None)];
    engine.refresh_receipts(CHAT).await.unwrap();
    assert_eq!(
        engine.receipt_state(CHAT, "m0001"),
        teams_core::ReceiptState::Sent
    );
}
#[tokio::test]
async fn members_who_join_or_leave_an_open_chat_change_who_has_to_read() {
    let fake = Arc::new(Fake::default());
    let engine = receipt_engine(&fake, vec![group_chat(CHAT)]).await;
    let readers = ["user-ada", "user-bob", "user-cy"];
    *fake.horizons.lock().unwrap() = readers.map(|user| horizon_of(user, 3, 4)).to_vec();
    engine.refresh_receipts(CHAT).await.unwrap();
    let read_by_all = || engine.receipt_state(CHAT, "m0001").read_by_everyone();
    assert!(read_by_all());
    let dee = store::MemberRecord {
        user_id: Some("user-dee".into()),
        display_name: "Dee Example".into(),
    };
    let share = chatsvc::HistoryShare::Days(7);
    engine
        .add_chat_members(CHAT, std::slice::from_ref(&dee), share)
        .await
        .unwrap();
    assert!(!read_by_all());
    engine.remove_chat_member(CHAT, "user-dee").await.unwrap();
    assert!(read_by_all());
    *fake.horizons_fail.lock().unwrap() = true;
    engine.add_chat_members(CHAT, &[dee], share).await.unwrap();
    assert!(!read_by_all());
}
#[tokio::test]
async fn a_member_added_by_someone_else_has_to_read_too() {
    let fake = Arc::new(Fake::default());
    let engine = receipt_engine(&fake, vec![group_chat(CHAT)]).await;
    let readers = ["user-ada", "user-bob", "user-cy"];
    *fake.horizons.lock().unwrap() = readers.map(|user| horizon_of(user, 3, 4)).to_vec();
    engine.refresh_receipts(CHAT).await.unwrap();
    let read_by_all = || engine.receipt_state(CHAT, "m0001").read_by_everyone();
    assert!(read_by_all());
    let mut events = engine.subscribe();
    let dee = json!({"userId": "user-dee", "displayName": "Dee Example"});
    fake.chats.lock().unwrap()[0]
        .members
        .push(serde_json::from_value(dee).unwrap());
    engine.refresh_sidebar().await.unwrap();
    assert!(!read_by_all());
    let receipts_changed = CoreEvent::ReceiptsChanged {
        conversation_id: CHAT.to_owned(),
    };
    assert!(std::iter::from_fn(|| events.try_recv().ok()).any(|event| event == receipts_changed));
}
#[tokio::test]
async fn a_member_removed_by_someone_else_no_longer_has_to_read() {
    let fake = Arc::new(Fake::default());
    let engine = receipt_engine(&fake, vec![group_chat(CHAT)]).await;
    let (ada, bob, cy) = (
        horizon_of("user-ada", 3, 4),
        horizon_of("user-bob", 0, 0),
        horizon_of("user-cy", 3, 4),
    );
    *fake.horizons.lock().unwrap() = vec![ada.clone(), bob, cy.clone()];
    engine.refresh_receipts(CHAT).await.unwrap();
    let read_by_all = || engine.receipt_state(CHAT, "m0001").read_by_everyone();
    assert!(!read_by_all());
    engine.refresh_sidebar().await.unwrap();
    assert_eq!(*fake.horizon_calls.lock().unwrap(), 1);
    fake.chats.lock().unwrap()[0]
        .members
        .retain(|member| member.user_id.as_deref() != Some("user-bob"));
    *fake.horizons.lock().unwrap() = vec![ada, cy];
    *fake.horizons_fail.lock().unwrap() = true;
    engine.refresh_sidebar().await.unwrap();
    assert!(!read_by_all());
    *fake.horizons_fail.lock().unwrap() = false;
    for _ in 0..2 {
        engine.refresh_sidebar().await.unwrap();
        assert!(read_by_all());
    }
    assert_eq!(*fake.horizon_calls.lock().unwrap(), 3);
}
#[tokio::test]
async fn an_answer_from_before_the_removal_does_not_end_the_retries() {
    let fake = Arc::new(Fake::default());
    let engine = Arc::new(receipt_engine(&fake, vec![group_chat(CHAT)]).await);
    let (ada, bob) = (horizon_of("user-ada", 3, 4), horizon_of("user-bob", 0, 0));
    *fake.horizons.lock().unwrap() = vec![ada.clone(), bob];
    engine.refresh_receipts(CHAT).await.unwrap();
    let (entered, release) = (
        Arc::new(tokio::sync::Notify::new()),
        Arc::new(tokio::sync::Notify::new()),
    );
    *fake.pause_horizons_at.lock().unwrap() = Some((entered.clone(), release.clone()));
    let older = {
        let engine = engine.clone();
        tokio::spawn(async move { engine.refresh_receipts(CHAT).await })
    };
    entered.notified().await;
    fake.chats.lock().unwrap()[0]
        .members
        .retain(|member| matches!(member.user_id.as_deref(), Some(ME | "user-ada")));
    *fake.horizons_fail.lock().unwrap() = true;
    engine.refresh_sidebar().await.unwrap();
    release.notify_one();
    older.await.unwrap().unwrap();
    *fake.horizons_fail.lock().unwrap() = false;
    *fake.horizons.lock().unwrap() = vec![ada];
    engine.refresh_sidebar().await.unwrap();
    assert!(engine.receipt_state(CHAT, "m0001").read_by_everyone());
}
type Gate = (Arc<tokio::sync::Notify>, Arc<tokio::sync::Notify>);
const WEEK: chatsvc::HistoryShare = chatsvc::HistoryShare::Days(7);
fn dee() -> store::MemberRecord {
    store::MemberRecord {
        user_id: Some("user-dee".into()),
        display_name: "Dee Example".into(),
    }
}
fn member_ids(engine: &SyncEngine<Handle>, chat_id: &str) -> Vec<String> {
    let chat = engine.store().chat(chat_id).unwrap().unwrap();
    let ids = chat.members.into_iter().filter_map(|member| member.user_id);
    ids.collect()
}
/// The service lists the members the app already shows, so a sync finds no other change.
fn list_known_members(fake: &Fake, engine: &SyncEngine<Handle>) {
    let known = member_ids(engine, CHAT);
    let mut listed = group_chat(CHAT).members;
    let dee = json!({"userId": "user-dee", "displayName": "Dee Example"});
    listed.push(serde_json::from_value(dee).unwrap());
    listed.retain(|member| known.iter().any(|id| member.user_id.as_ref() == Some(id)));
    fake.chats.lock().unwrap()[0].members = listed;
}
/// A refresh of the read marks that has its answer already and hands it over at `gate.1`.
async fn slow_refresh(
    fake: &Fake,
    engine: &Arc<SyncEngine<Handle>>,
) -> (Gate, tokio::task::JoinHandle<teams_core::Result<()>>) {
    let gate = Gate::default();
    *fake.pause_horizons_at.lock().unwrap() = Some(gate.clone());
    let engine = engine.clone();
    let running = tokio::spawn(async move { engine.refresh_receipts(CHAT).await });
    gate.0.notified().await;
    (gate, running)
}
#[tokio::test]
async fn an_answer_from_between_two_member_changes_does_not_end_the_retries() {
    for second_is_an_add in [false, true] {
        let fake = Arc::new(Fake::default());
        let engine = Arc::new(receipt_engine(&fake, vec![group_chat(CHAT)]).await);
        let fail = |fails| *fake.horizons_fail.lock().unwrap() = fails;
        let marks = ["user-ada", "user-bob", "user-cy"].map(|user| horizon_of(user, 3, 4));
        *fake.horizons.lock().unwrap() = marks.to_vec();
        engine.refresh_receipts(CHAT).await.unwrap();
        fail(true);
        engine.remove_chat_member(CHAT, "user-cy").await.unwrap();
        fail(false);
        let (gate, between) = slow_refresh(&fake, &engine).await;
        fail(true);
        if second_is_an_add {
            engine.add_chat_members(CHAT, &[dee()], WEEK).await.unwrap();
        } else {
            engine.remove_chat_member(CHAT, "user-bob").await.unwrap();
        }
        gate.1.notify_one();
        between.await.unwrap().unwrap();
        list_known_members(&fake, &engine);
        let before = *fake.horizon_calls.lock().unwrap();
        engine.refresh_sidebar().await.unwrap();
        fail(false);
        for _ in 0..2 {
            engine.refresh_sidebar().await.unwrap();
        }
        let asked = *fake.horizon_calls.lock().unwrap() - before;
        assert_eq!(asked, 2, "a failed try, then one with an answer");
    }
}
#[tokio::test]
async fn an_older_answer_does_not_replace_the_read_marks_from_after_a_removal() {
    let fake = Arc::new(Fake::default());
    let engine = Arc::new(receipt_engine(&fake, vec![group_chat(CHAT)]).await);
    let (ada, cy) = (horizon_of("user-ada", 3, 4), horizon_of("user-cy", 3, 4));
    let everyone = vec![ada.clone(), horizon_of("user-bob", 0, 0), cy.clone()];
    *fake.horizons.lock().unwrap() = everyone;
    engine.refresh_receipts(CHAT).await.unwrap();
    let (gate, older) = slow_refresh(&fake, &engine).await;
    *fake.horizons.lock().unwrap() = vec![ada, cy];
    engine.remove_chat_member(CHAT, "user-bob").await.unwrap();
    gate.1.notify_one();
    older.await.unwrap().unwrap();
    assert!(engine.receipt_state(CHAT, "m0001").read_by_everyone());
}
#[tokio::test]
async fn an_answer_that_lands_while_a_removal_by_someone_else_is_synced_is_asked_for_again() {
    let fake = Arc::new(Fake::default());
    let engine = Arc::new(receipt_engine(&fake, vec![group_chat(CHAT)]).await);
    let (ada, cy) = (horizon_of("user-ada", 3, 4), horizon_of("user-cy", 3, 4));
    *fake.horizons.lock().unwrap() = vec![ada.clone(), horizon_of("user-bob", 0, 0), cy.clone()];
    engine.refresh_receipts(CHAT).await.unwrap();
    let (gate, older) = slow_refresh(&fake, &engine).await;
    // A sync has stored the new members and still waits for the next page.
    let mut chat = engine.store().chat(CHAT).unwrap().unwrap();
    chat.members
        .retain(|member| member.user_id.as_deref() != Some("user-bob"));
    engine.store().upsert_chats(&[chat]).unwrap();
    gate.1.notify_one();
    older.await.unwrap().unwrap();
    list_known_members(&fake, &engine);
    *fake.horizons.lock().unwrap() = vec![ada, cy];
    engine.refresh_sidebar().await.unwrap();
    assert!(engine.receipt_state(CHAT, "m0001").read_by_everyone());
}
#[tokio::test]
async fn the_later_request_wins_when_two_answers_cross() {
    let fake = Arc::new(Fake::default());
    let engine = Arc::new(receipt_engine(&fake, vec![group_chat(CHAT)]).await);
    let read = |users: &[&str]| -> Vec<_> {
        let until = |user: &str| {
            if users.contains(&user) {
                (3, 4)
            } else {
                (0, 0)
            }
        };
        let marks = ["user-ada", "user-bob", "user-cy"].map(|user| {
            let (minute, at) = until(user);
            horizon_of(user, minute, at)
        });
        marks.to_vec()
    };
    *fake.horizons.lock().unwrap() = read(&["user-ada"]);
    let (gate, older) = slow_refresh(&fake, &engine).await;
    *fake.horizons.lock().unwrap() = read(&["user-ada", "user-bob", "user-cy"]);
    engine.refresh_receipts(CHAT).await.unwrap();
    gate.1.notify_one();
    older.await.unwrap().unwrap();
    assert!(engine.receipt_state(CHAT, "m0001").read_by_everyone());
}
#[tokio::test]
async fn an_older_page_from_before_a_removal_does_not_undo_it() {
    let fake = Arc::new(Fake::default());
    let stored = receipt_engine(&fake, vec![group_chat(CHAT)]).await;
    let stored = stored.store().chat(CHAT).unwrap().unwrap();
    let newer = super::pages::numbered_chats(5);
    fake.chats.lock().unwrap().splice(..0, newer);
    let config = SyncConfig {
        chat_page_size: 5,
        chat_limit: 5,
        ..SyncConfig::default()
    };
    let engine = Arc::new(engine_with(&fake, config));
    engine.refresh_sidebar().await.unwrap();
    engine.store().upsert_chats(&[stored]).unwrap();
    let gate = Gate::default();
    *fake.pause_chats_at.lock().unwrap() = Some(gate.clone());
    let older = {
        let engine = engine.clone();
        tokio::spawn(async move { engine.load_older_chats().await })
    };
    gate.0.notified().await;
    engine.remove_chat_member(CHAT, "user-bob").await.unwrap();
    gate.1.notify_one();
    assert_eq!(older.await.unwrap().unwrap(), 1);
    assert_eq!(member_ids(&engine, CHAT), [ME, "user-ada", "user-cy"]);
}
#[tokio::test]
async fn a_chat_list_from_before_member_changes_does_not_undo_them() {
    const ADDED: &str = "19:added@thread.v2";
    const READDED: &str = "19:readded@thread.v2";
    const ELSEWHERE: &str = "19:changed-elsewhere@thread.v2";
    let fake = Arc::new(Fake::default());
    let chats = [CHAT, ADDED, READDED, ELSEWHERE].map(group_chat).to_vec();
    let engine = Arc::new(receipt_engine(&fake, chats).await);
    fake.chats.lock().unwrap()[3].members.truncate(2);
    let gate = Gate::default();
    *fake.pause_activity_feed.lock().unwrap() = Some(gate.clone());
    let older = {
        let engine = engine.clone();
        tokio::spawn(async move { engine.refresh_sidebar().await })
    };
    gate.0.notified().await;
    engine.remove_chat_member(CHAT, "user-bob").await.unwrap();
    engine.remove_chat_member(CHAT, "user-cy").await.unwrap();
    engine
        .add_chat_members(ADDED, &[dee()], WEEK)
        .await
        .unwrap();
    let bob = store::MemberRecord {
        user_id: Some("user-bob".into()),
        display_name: "Bob Example".into(),
    };
    engine
        .remove_chat_member(READDED, "user-bob")
        .await
        .unwrap();
    engine
        .add_chat_members(READDED, &[bob], WEEK)
        .await
        .unwrap();
    gate.1.notify_one();
    older.await.unwrap().unwrap();
    assert_eq!(member_ids(&engine, CHAT), [ME, "user-ada"]);
    let added = [ME, "user-ada", "user-bob", "user-cy", "user-dee"];
    assert_eq!(member_ids(&engine, ADDED), added);
    let readded = [ME, "user-ada", "user-cy", "user-bob"];
    assert_eq!(member_ids(&engine, READDED), readded);
    assert_eq!(member_ids(&engine, ELSEWHERE), [ME, "user-ada"]);
    fake.chats.lock().unwrap()[0].members.truncate(3);
    engine.refresh_sidebar().await.unwrap();
    let listed_later = [ME, "user-ada", "user-bob"];
    assert_eq!(member_ids(&engine, CHAT), listed_later);
}
fn status(kind: chatsvc::StatusKind) -> chatsvc::StatusEvent {
    chatsvc::StatusEvent {
        kind,
        detail: String::new(),
    }
}
#[tokio::test]
async fn a_hidden_chat_is_not_asked_for_again() {
    let fake = Arc::new(Fake::default());
    let engine = receipt_engine(&fake, vec![one_on_one()]).await;
    *fake.horizons.lock().unwrap() = vec![horizon_of("user-ada", 2, 9)];
    engine.refresh_receipts(CHAT).await.unwrap();
    *fake.fetchable_chats.lock().unwrap() = vec![one_on_one()];
    engine.hide_chat(CHAT).await.unwrap();
    engine
        .handle_receipt_status(&status(chatsvc::StatusKind::Connected))
        .await;
    engine.handle_receipt_event(&read_event(Some(CHAT))).await;
    assert!(engine.store().chat(CHAT).unwrap().is_none());
    for _ in 0..2 {
        engine.refresh_sidebar().await.unwrap();
        assert!(engine.store().chat(CHAT).unwrap().is_none());
    }
    assert_eq!(*fake.horizon_calls.lock().unwrap(), 1);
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
async fn a_hidden_meeting_chat_keeps_its_sent_marks() {
    let fake = Arc::new(Fake::default());
    let engine = receipt_engine(&fake, vec![meeting_chat()]).await;
    engine.refresh_receipts(CHAT).await.unwrap();
    engine.hide_chat(CHAT).await.unwrap();
    engine.refresh_sidebar().await.unwrap();
    assert_eq!(
        engine.receipt_state(CHAT, "m0001"),
        teams_core::ReceiptState::Sent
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
