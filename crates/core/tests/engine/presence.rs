use std::sync::Arc;

use chrono::Duration;
use graph::Presence;
use teams_core::{Availability, CoreEvent, SyncConfig};

use super::common::*;

pub(crate) fn ids(values: &[&str]) -> Vec<String> {
    values.iter().map(|value| value.to_string()).collect()
}
#[tokio::test]
async fn avatars_are_fetched_cached_and_not_refetched_inside_seven_days() {
    let fake = Arc::new(Fake::default());
    fake.photos
        .lock()
        .unwrap()
        .insert("ada".into(), vec![1, 2, 3]);
    let engine = engine_with(&fake, SyncConfig::default());
    let mut events = engine.subscribe();
    engine
        .fetch_avatars(&ids(&["ada", "nobody", "ada"]))
        .await
        .unwrap();
    assert_eq!(
        *fake.photo_requests.lock().unwrap(),
        vec![ids(&["ada", "nobody"])]
    );
    let avatar = engine.avatar("ada").unwrap();
    assert_eq!(avatar.bytes, [1, 2, 3]);
    assert_eq!(avatar.content_type, "image/jpeg");
    assert!(engine.avatar("nobody").is_none());
    assert_eq!(
        events.try_recv().unwrap(),
        CoreEvent::AvatarsChanged {
            user_ids: ids(&["ada"])
        }
    );
    engine
        .fetch_avatars(&ids(&["ada", "nobody"]))
        .await
        .unwrap();
    assert_eq!(fake.photo_requests.lock().unwrap().len(), 1);
    assert!(events.try_recv().is_err());
}
#[tokio::test]
async fn a_group_chat_picture_is_fetched_from_its_url_into_the_avatar_cache() {
    let fake = Arc::new(Fake::default());
    let engine = engine_with(&fake, SyncConfig::default());
    let mut events = engine.subscribe();
    let picture =
        "https://eu-prod.asyncgw.teams.microsoft.com/v1/objects/0-a/views/avatar_fullsize";
    let key = teams_core::chat_picture_key(picture);
    engine.fetch_avatars(&[key.clone()]).await.unwrap();
    assert_eq!(
        *fake.hosted_requests.lock().unwrap(),
        vec![picture.to_owned()]
    );
    assert!(fake.photo_requests.lock().unwrap().is_empty());
    assert!(engine.avatar(&key).unwrap().bytes.starts_with(b"\x89PNG"));
    assert_eq!(
        events.try_recv().unwrap(),
        CoreEvent::AvatarsChanged {
            user_ids: vec![key.clone()]
        }
    );
    engine.fetch_avatars(&[key]).await.unwrap();
    assert_eq!(fake.hosted_requests.lock().unwrap().len(), 1);

    let broken = teams_core::chat_picture_key(
        "https://eu-prod.asyncgw.teams.microsoft.com/v1/objects/broken/views/avatar_fullsize",
    );
    assert!(engine.fetch_avatars(&[broken.clone()]).await.is_err());
    assert!(engine.avatar(&broken).is_none());
    engine.fetch_avatars(&[broken]).await.unwrap();
    assert_eq!(fake.hosted_requests.lock().unwrap().len(), 2);

    let elsewhere = teams_core::chat_picture_key(
        "https://eu-prod.asyncgw.teams.microsoft.com/urlp/v1/url/content?url=x",
    );
    assert!(engine.fetch_avatars(&[elsewhere]).await.is_err());
    assert_eq!(fake.hosted_requests.lock().unwrap().len(), 2);
}

#[tokio::test]
async fn an_org_bot_icon_on_the_chat_service_is_fetched_with_the_account() {
    let fake = Arc::new(Fake::default());
    let icon =
        "https://us-prod.asyncgw.teams.microsoft.com/v1/objects/0-icon/views/imgpsh_fullsize";
    fake.bot_profiles.lock().unwrap().push(chatsvc::BotProfile {
        bot_id: "bot-notify".into(),
        display_name: "Notify".into(),
        image_url: Some(icon.to_owned()),
    });
    let engine = engine_with(&fake, SyncConfig::default());
    engine
        .fetch_avatars(&ids(&["28:bot-notify"]))
        .await
        .unwrap();
    assert!(fake.external_requests.lock().unwrap().is_empty());
    assert_eq!(*fake.hosted_requests.lock().unwrap(), [icon]);
    assert!(engine.avatar("28:bot-notify").is_some());
}

#[tokio::test]
async fn stale_avatars_are_fetched_again() {
    let fake = Arc::new(Fake::default());
    fake.photos.lock().unwrap().insert("ada".into(), vec![9]);
    let engine = engine_with(&fake, SyncConfig::default());
    engine
        .store()
        .upsert_avatar(&store::AvatarRecord {
            user_id: "ada".into(),
            bytes: None,
            content_type: String::new(),
            fetched_at: chrono::Utc::now() - Duration::days(8),
        })
        .unwrap();
    engine.fetch_avatars(&ids(&["ada"])).await.unwrap();
    assert_eq!(engine.avatar("ada").unwrap().bytes, [9]);
}
#[tokio::test]
async fn presence_maps_availability_and_announces_changes_once() {
    let fake = Arc::new(Fake::default());
    let entry = |user_id: &str, availability: &str| Presence {
        user_id: user_id.to_owned(),
        availability: availability.to_owned(),
        activity: None,
    };
    *fake.presence_answers.lock().unwrap() = vec![
        entry("ada", "BusyIdle"),
        entry("bob", "BeRightBack"),
        entry("cy", "PresenceUnknown"),
        entry("di", "DoNotDisturb"),
    ];
    let engine = engine_with(&fake, SyncConfig::default());
    let mut events = engine.subscribe();
    assert!(engine.presence("ada").is_none());
    let wanted = ids(&["ada", "bob", "cy", "di"]);
    engine.refresh_presence(&wanted).await.unwrap();
    assert_eq!(
        engine.presence("ada").unwrap().availability,
        Availability::Busy
    );
    assert_eq!(
        engine.presence("bob").unwrap().availability,
        Availability::Away
    );
    assert_eq!(
        engine.presence("cy").unwrap().availability,
        Availability::Unknown
    );
    assert_eq!(
        engine.presence("di").unwrap().availability,
        Availability::DoNotDisturb
    );
    assert_eq!(events.try_recv().unwrap(), CoreEvent::PresenceChanged);
    engine.refresh_presence(&wanted).await.unwrap();
    assert!(events.try_recv().is_err());
}
#[tokio::test]
async fn setting_own_availability_writes_then_reads_back_and_announces() {
    let fake = Arc::new(Fake::default());
    *fake.own_status_answer.lock().unwrap() = chatsvc::PresenceStatus {
        availability: "Busy".into(),
        ..chatsvc::PresenceStatus::default()
    };
    let engine = engine_with(&fake, SyncConfig::default());
    let mut events = engine.subscribe();
    let forced = chatsvc::ForcedAvailability {
        kind: chatsvc::ForcedKind::Busy,
        expires_at: None,
    };
    engine.set_own_availability(Some(forced)).await.unwrap();
    assert_eq!(*fake.availability_puts.lock().unwrap(), vec![Some(forced)]);
    assert_eq!(
        engine.presence(ME).unwrap().availability,
        Availability::Busy
    );
    assert!(matches!(
        events.try_recv().unwrap(),
        CoreEvent::PresenceStatusChanged(status) if status.availability == "Busy"
    ));
    assert_eq!(events.try_recv().unwrap(), CoreEvent::PresenceChanged);
}
#[tokio::test]
async fn setting_the_own_note_forwards_the_note() {
    let fake = Arc::new(Fake::default());
    let engine = engine_with(&fake, SyncConfig::default());
    engine.set_own_status_note(None).await.unwrap();
    assert_eq!(*fake.note_puts.lock().unwrap(), vec![None]);
}
fn trouter_endpoint(endpoint_id: &str) -> chatsvc::TrouterEndpoint {
    chatsvc::TrouterEndpoint {
        endpoint_id: endpoint_id.to_owned(),
        trouter_uri: "https://go-eu.trouter.teams.microsoft.com/v4/f/x/unifiedPresenceService"
            .to_owned(),
    }
}
#[tokio::test]
async fn presence_subscribes_watched_users_once_the_endpoint_is_known() {
    let fake = Arc::new(Fake::default());
    let engine = engine_with(&fake, SyncConfig::default());
    engine.watch_presence(&ids(&["ada", "bob"])).await.unwrap();
    assert!(fake.presence_subscriptions.lock().unwrap().is_empty());
    engine
        .presence_endpoint(trouter_endpoint("e1"))
        .await
        .unwrap();
    engine.watch_presence(&ids(&["bob", "cy"])).await.unwrap();
    engine.watch_presence(&ids(&["cy"])).await.unwrap();
    assert_eq!(
        *fake.presence_subscriptions.lock().unwrap(),
        vec![
            ("e1".to_owned(), ids(&["ada", "bob"]), true),
            ("e1".to_owned(), ids(&["cy"]), false),
        ]
    );
    engine
        .presence_endpoint(trouter_endpoint("e1"))
        .await
        .unwrap();
    assert_eq!(fake.presence_subscriptions.lock().unwrap().len(), 2);
    engine.resubscribe_presence().await.unwrap();
    engine
        .presence_endpoint(trouter_endpoint("e2"))
        .await
        .unwrap();
    assert_eq!(
        fake.presence_subscriptions.lock().unwrap()[2..],
        [
            ("e1".to_owned(), ids(&["ada", "bob", "cy"]), true),
            ("e2".to_owned(), ids(&["ada", "bob", "cy"]), true),
        ]
    );
}
#[tokio::test]
async fn a_reconnect_subscribes_again_and_reads_everyone_once() {
    let fake = Arc::new(Fake::default());
    let engine = engine_with(&fake, SyncConfig::default());
    engine.watch_presence(&ids(&["bob", "ada"])).await.unwrap();
    engine
        .presence_endpoint(trouter_endpoint("e1"))
        .await
        .unwrap();
    *fake.presence_answers.lock().unwrap() = vec![Presence {
        user_id: "ada".to_owned(),
        availability: "Offline".to_owned(),
        activity: Some("OutOfOffice".to_owned()),
    }];
    engine.presence_reconnected().await.unwrap();
    assert_eq!(
        fake.presence_subscriptions.lock().unwrap().last().cloned(),
        Some(("e1".to_owned(), ids(&["ada", "bob"]), true))
    );
    assert_eq!(
        engine.presence("ada").unwrap().availability,
        Availability::Offline
    );
}
#[tokio::test]
async fn pushed_presence_announces_changes_once() {
    let fake = Arc::new(Fake::default());
    let engine = engine_with(&fake, SyncConfig::default());
    let mut events = engine.subscribe();
    let update = |user_id: &str, availability: &str| chatsvc::PresenceUpdate {
        user_id: user_id.to_owned(),
        availability: availability.to_owned(),
        activity: None,
    };
    let updates = vec![update("ada", "Busy"), update("bob", "Away")];
    engine.apply_presence(&updates);
    assert_eq!(
        engine.presence("ada").unwrap().availability,
        Availability::Busy
    );
    assert_eq!(events.try_recv().unwrap(), CoreEvent::PresenceChanged);
    assert!(events.try_recv().is_err());
    engine.apply_presence(&updates);
    assert!(events.try_recv().is_err());
}
