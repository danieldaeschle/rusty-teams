use std::sync::Arc;

use chrono::Duration;
use graph::Presence;
use teams_core::{Availability, CoreEvent, SyncConfig};

use super::common::*;

pub(crate) fn ids(values: &[&str]) -> Vec<String> {
    values.iter().map(|value| value.to_string()).collect()
}
#[tokio::test]
async fn avatars_are_fetched_cached_and_not_refetched_while_fresh() {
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
            fetched_at: chrono::Utc::now() - Duration::hours(25),
        })
        .unwrap();
    engine.fetch_avatars(&ids(&["ada"])).await.unwrap();
    assert_eq!(engine.avatar("ada").unwrap().bytes, [9]);
}

#[tokio::test]
async fn revalidated_avatar_emits_event_only_when_bytes_change() {
    let fake = Arc::new(Fake::default());
    fake.photos.lock().unwrap().insert("ada".into(), vec![1, 2]);
    let engine = engine_with(&fake, SyncConfig::default());
    let mut events = engine.subscribe();
    let stale_at = chrono::Utc::now() - Duration::hours(25);
    engine
        .store()
        .upsert_avatar(&store::AvatarRecord {
            user_id: "ada".into(),
            bytes: Some(vec![1, 2]),
            content_type: "image/jpeg".into(),
            fetched_at: stale_at,
        })
        .unwrap();

    // Same bytes: refetched (updating fetched_at), but no AvatarsChanged event.
    engine.fetch_avatars(&ids(&["ada"])).await.unwrap();
    assert_eq!(fake.photo_requests.lock().unwrap().len(), 1);
    assert!(events.try_recv().is_err());
    assert!(engine.store().avatar("ada").unwrap().unwrap().fetched_at > stale_at);

    // Changed bytes: emits AvatarsChanged and stores new bytes.
    engine
        .store()
        .upsert_avatar(&store::AvatarRecord {
            user_id: "ada".into(),
            bytes: Some(vec![1, 2]),
            content_type: "image/jpeg".into(),
            fetched_at: stale_at,
        })
        .unwrap();
    fake.photos.lock().unwrap().insert("ada".into(), vec![3, 4]);
    engine.fetch_avatars(&ids(&["ada"])).await.unwrap();
    assert_eq!(engine.avatar("ada").unwrap().bytes, [3, 4]);
    assert_eq!(
        events.try_recv().unwrap(),
        CoreEvent::AvatarsChanged {
            user_ids: ids(&["ada"])
        }
    );

    // Removed photo (Some -> None): emits AvatarsChanged and clears bytes.
    engine
        .store()
        .upsert_avatar(&store::AvatarRecord {
            user_id: "ada".into(),
            bytes: Some(vec![3, 4]),
            content_type: "image/jpeg".into(),
            fetched_at: stale_at,
        })
        .unwrap();
    fake.photos.lock().unwrap().remove("ada");
    engine.fetch_avatars(&ids(&["ada"])).await.unwrap();
    assert!(engine.avatar("ada").is_none());
    assert_eq!(
        events.try_recv().unwrap(),
        CoreEvent::AvatarsChanged {
            user_ids: ids(&["ada"])
        }
    );
}

#[tokio::test]
async fn failed_chat_picture_refresh_keeps_cached_bytes_and_mixed_batch_succeeds() {
    let fake = Arc::new(Fake::default());
    let engine = engine_with(&fake, SyncConfig::default());
    let mut events = engine.subscribe();
    let ok_url = "https://eu-prod.asyncgw.teams.microsoft.com/v1/objects/0-a/views/avatar_fullsize";
    let ok_key = teams_core::chat_picture_key(ok_url);
    let broken_key = teams_core::chat_picture_key(
        "https://eu-prod.asyncgw.teams.microsoft.com/v1/objects/broken/views/avatar_fullsize",
    );

    // Seed ok_key from the fake so revalidation yields identical bytes.
    engine.fetch_avatars(&[ok_key.clone()]).await.unwrap();
    let ok_bytes = engine.avatar(&ok_key).unwrap().bytes;
    let _ = events.try_recv();

    let stale_at = chrono::Utc::now() - Duration::hours(25);
    engine
        .store()
        .upsert_avatar(&store::AvatarRecord {
            user_id: ok_key.clone(),
            bytes: Some(ok_bytes),
            content_type: "image/png".into(),
            fetched_at: stale_at,
        })
        .unwrap();
    engine
        .store()
        .upsert_avatar(&store::AvatarRecord {
            user_id: broken_key.clone(),
            bytes: Some(b"\x89PNG-cached".to_vec()),
            content_type: "image/png".into(),
            fetched_at: stale_at,
        })
        .unwrap();

    // Mixed batch: ok_key is unchanged (no AvatarsChanged) and broken_key errors (reported as Error),
    // so overall result is Ok.
    engine
        .fetch_avatars(&[ok_key, broken_key.clone()])
        .await
        .unwrap();
    let mut saw_error = false;
    while let Ok(event) = events.try_recv() {
        assert!(
            !matches!(event, CoreEvent::AvatarsChanged { .. }),
            "unexpected AvatarsChanged: {event:?}"
        );
        if matches!(event, CoreEvent::Error { .. }) {
            saw_error = true;
        }
    }
    assert!(saw_error, "expected partial failure to be reported");

    let broken = engine.store().avatar(&broken_key).unwrap().unwrap();
    assert_eq!(broken.bytes.as_deref(), Some(b"\x89PNG-cached".as_slice()));
    assert!(broken.fetched_at > stale_at);
    assert!(broken.fetched_at < chrono::Utc::now() - Duration::hours(22));
}

#[tokio::test]
async fn bot_icon_revalidation_emits_event_only_when_bytes_change() {
    let icon_url =
        "https://us-prod.asyncgw.teams.microsoft.com/v1/objects/0-icon/views/imgpsh_fullsize";
    let store = Arc::new(store::Store::open_in_memory().unwrap());

    let fake1 = Arc::new(Fake::default());
    fake1
        .bot_profiles
        .lock()
        .unwrap()
        .push(chatsvc::BotProfile {
            bot_id: "bot-notify".into(),
            display_name: "Notify".into(),
            image_url: Some(icon_url.to_owned()),
        });
    let engine1 =
        teams_core::SyncEngine::with_config(Handle(fake1), store.clone(), SyncConfig::default());
    let mut events1 = engine1.subscribe();
    engine1
        .fetch_avatars(&ids(&["28:bot-notify"]))
        .await
        .unwrap();
    assert_eq!(
        events1.try_recv().unwrap(),
        CoreEvent::AvatarsChanged {
            user_ids: ids(&["28:bot-notify"])
        }
    );

    // Same bytes after TTL expires: no AvatarsChanged.
    let mut record = store.avatar("28:bot-notify").unwrap().unwrap();
    record.fetched_at = chrono::Utc::now() - Duration::hours(25);
    store.upsert_avatar(&record).unwrap();
    engine1
        .fetch_avatars(&ids(&["28:bot-notify"]))
        .await
        .unwrap();
    assert!(events1.try_recv().is_err());

    // Transient bot profile lookup failure: keeps cached icon and emits no AvatarsChanged.
    let failing = Arc::new(Fake::default());
    *failing.bot_profiles_fail.lock().unwrap() = true;
    let failing_engine =
        teams_core::SyncEngine::with_config(Handle(failing), store.clone(), SyncConfig::default());
    let mut failing_events = failing_engine.subscribe();
    let expected_bytes = record.bytes.clone().unwrap();
    record.fetched_at = chrono::Utc::now() - Duration::hours(25);
    store.upsert_avatar(&record).unwrap();
    failing_engine
        .fetch_avatars(&ids(&["28:bot-notify"]))
        .await
        .unwrap();
    assert_eq!(
        failing_engine.avatar("28:bot-notify").unwrap().bytes,
        expected_bytes
    );
    while let Ok(event) = failing_events.try_recv() {
        assert!(
            !matches!(event, CoreEvent::AvatarsChanged { .. }),
            "unexpected AvatarsChanged: {event:?}"
        );
    }

    // Icon removed on server: fresh engine reloads profile (image_url: None), clears bytes, emits event.
    let fake2 = Arc::new(Fake::default());
    fake2
        .bot_profiles
        .lock()
        .unwrap()
        .push(chatsvc::BotProfile {
            bot_id: "bot-notify".into(),
            display_name: "Notify".into(),
            image_url: None,
        });
    let engine2 =
        teams_core::SyncEngine::with_config(Handle(fake2), store.clone(), SyncConfig::default());
    let mut events2 = engine2.subscribe();
    record.fetched_at = chrono::Utc::now() - Duration::hours(25);
    store.upsert_avatar(&record).unwrap();
    engine2
        .fetch_avatars(&ids(&["28:bot-notify"]))
        .await
        .unwrap();
    assert!(engine2.avatar("28:bot-notify").is_none());
    assert_eq!(
        events2.try_recv().unwrap(),
        CoreEvent::AvatarsChanged {
            user_ids: ids(&["28:bot-notify"])
        }
    );
}
#[tokio::test]
async fn presence_maps_availability_and_announces_changes_once() {
    let fake = Arc::new(Fake::default());
    let entry = |user_id: &str, availability: &str| Presence {
        user_id: user_id.to_owned(),
        availability: availability.to_owned(),
        activity: None,
        out_of_office: false,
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
        activity: Some("OffWork".to_owned()),
        out_of_office: true,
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
        out_of_office: false,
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
