use std::sync::{Arc, Mutex};

use graph::{HostedImage, Message, MessageExtras, UploadedFile};
use teams_core::{CoreEvent, Error, ShareRole};

use super::channels::channel_engine;
use super::common::*;

#[tokio::test]
async fn chat_upload_goes_to_chat_files_and_is_shared_with_the_other_members() {
    let fake = Arc::new(Fake::default());
    let engine = chat_engine(&fake, small_pages()).await;
    let steps = Arc::new(Mutex::new(Vec::new()));
    let seen = steps.clone();

    let reference = engine
        .upload_attachment(CHAT, "plan.pdf", &[1, 2, 3], move |percent| {
            seen.lock().unwrap().push(percent)
        })
        .await
        .unwrap();

    assert_eq!(
        fake.calls(),
        ["upload chat-files plan.pdf 3", "share item-1 user-ada"]
    );
    assert_eq!(*steps.lock().unwrap(), [50, 100]);
    assert_eq!(reference.attachment_id, "GUID-1");
    assert_eq!(reference.content_url, "https://files.example/dav");
    assert_eq!(reference.name, "plan.pdf");
}
#[tokio::test]
async fn channel_upload_uses_the_cached_files_folder_and_shares_nothing() {
    let fake = Arc::new(Fake::default());
    let engine = channel_engine(&fake).await;

    engine
        .upload_attachment(CHANNEL, "a.pdf", &[1], |_| {})
        .await
        .unwrap();
    engine
        .upload_attachment(CHANNEL, "b.pdf", &[1, 2], |_| {})
        .await
        .unwrap();

    assert_eq!(*fake.folder_requests.lock().unwrap(), 1);
    let uploads: Vec<String> = fake
        .calls()
        .into_iter()
        .filter(|call| call.starts_with("upload") || call.starts_with("share"))
        .collect();
    assert_eq!(
        uploads,
        [
            "upload drive-1/folder-1 a.pdf 1",
            "upload drive-1/folder-1 b.pdf 2"
        ]
    );
}
fn uploaded() -> UploadedFile {
    UploadedFile {
        drive_id: "drive-1".into(),
        item_id: "item-1".into(),
        name: "a.pdf".into(),
        web_url: "https://files.example/web".into(),
        web_dav_url: None,
        etag: "\"{GUID-1},2\"".into(),
        home_drive: false,
    }
}
#[tokio::test]
async fn a_file_in_the_home_drive_is_shared_by_email() {
    let fake = Arc::new(Fake::default());
    let engine = chat_engine(&fake, small_pages()).await;
    let file = UploadedFile {
        home_drive: true,
        ..uploaded()
    };
    let link = engine.share_attachment(CHAT, &file).await.unwrap();
    assert_eq!(link.as_deref(), Some("https://files.example/share"));
    assert!(
        fake.calls()
            .contains(&"share item-1 ada@example.com".to_owned())
    );
}
#[tokio::test]
async fn the_people_of_a_chat_get_access_to_a_pasted_link() {
    const LINK: &str = "https://contoso.sharepoint.com/:w:/s/team/x";
    let fake = Arc::new(Fake::default());
    *fake.cloud_file.lock().unwrap() = Some(uploaded());
    let engine = chat_engine(&fake, small_pages()).await;
    let access = engine.link_access(CHAT, LINK).await.unwrap().unwrap();
    let group = fake.calls().contains(&format!("check {LINK} 2"));
    assert!(access.someone_lacks);
    assert_eq!(access.later_people_lack, group);
    engine
        .grant_link_access(CHAT, LINK, ShareRole::Write)
        .await
        .unwrap();
    let calls = fake.calls();
    assert!(
        calls
            .iter()
            .any(|call| call.starts_with("share item-1 ") && call.ends_with(" to edit"))
    );
    assert!(
        calls
            .iter()
            .any(|call| call.starts_with(&format!("grant {LINK} ")))
    );
}
#[tokio::test]
async fn a_home_drive_file_is_not_sent_as_shared_when_nobody_has_an_email() {
    let fake = Arc::new(Fake::default());
    *fake.omit_member_email.lock().unwrap() = true;
    let engine = chat_engine(&fake, small_pages()).await;
    let file = UploadedFile {
        home_drive: true,
        ..uploaded()
    };

    let error = engine.share_attachment(CHAT, &file).await.unwrap_err();
    assert!(matches!(
        error,
        Error::Graph(graph::Error::SharingDenied(_))
    ));
    assert!(fake.calls().iter().all(|call| !call.starts_with("share")));
}
#[tokio::test]
async fn sharing_fails_loudly_when_the_chat_members_are_unknown() {
    let fake = Arc::new(Fake::default());
    let engine = chat_engine(&fake, small_pages()).await;
    engine
        .store()
        .upsert_chats(&[store::ChatRecord {
            id: "19:bare@thread.v2".into(),
            ..Default::default()
        }])
        .unwrap();

    let error = engine
        .share_attachment("19:bare@thread.v2", &uploaded())
        .await
        .unwrap_err();
    assert!(error.to_string().contains("Chat members not loaded yet."));
    engine.share_attachment(CHAT, &uploaded()).await.unwrap();
    assert!(fake.calls().contains(&"share item-1 user-ada".to_owned()));
}
#[tokio::test]
async fn discarding_an_upload_deletes_the_drive_item() {
    let fake = Arc::new(Fake::default());
    let engine = chat_engine(&fake, small_pages()).await;
    engine.discard_attachment(&uploaded()).await.unwrap();
    engine.retry_discarded_attachments().await.unwrap();
    assert_eq!(fake.calls(), ["delete_file item-1"]);
}
#[tokio::test]
async fn a_failed_discard_is_retried_after_restart_until_it_succeeds() {
    let directory = tempfile::tempdir().unwrap();
    let fake = Arc::new(Fake::default());
    let open = || {
        let store = store::Store::open(&directory.path().join("cache.sqlite3")).unwrap();
        teams_core::SyncEngine::new(Handle(fake.clone()), Arc::new(store))
    };
    *fake.delete_status.lock().unwrap() = Some(503);
    let engine = open();
    let file = uploaded();
    engine.discard_attachment(&file).await.unwrap_err();
    drop(engine);

    let engine = open();
    engine.retry_discarded_attachments().await.unwrap_err();
    assert_eq!(
        engine.store().pending_discards().unwrap(),
        [store::DiscardedUpload {
            drive_id: file.drive_id,
            item_id: file.item_id,
            etag: file.etag,
        }]
    );
    *fake.delete_status.lock().unwrap() = None;
    engine.retry_discarded_attachments().await.unwrap();
    engine.retry_discarded_attachments().await.unwrap();
    assert_eq!(fake.calls(), ["delete_file item-1"; 3]);
}
#[tokio::test]
async fn repeated_discards_keep_one_retry_per_drive_item() {
    let fake = Arc::new(Fake::default());
    let engine = engine_with(&fake, small_pages());
    *fake.delete_status.lock().unwrap() = Some(403);
    for drive in ["first", "first", "second"] {
        let file = UploadedFile {
            drive_id: drive.into(),
            ..uploaded()
        };
        engine.discard_attachment(&file).await.unwrap_err();
    }

    let mut drives: Vec<_> = engine
        .store()
        .pending_discards()
        .unwrap()
        .into_iter()
        .map(|file| file.drive_id)
        .collect();
    drives.sort();
    assert_eq!(drives, ["first", "second"]);
    *fake.delete_status.lock().unwrap() = None;
    engine.retry_discarded_attachments().await.unwrap();
    assert!(engine.store().pending_discards().unwrap().is_empty());
}
#[tokio::test]
async fn reattaching_a_discarded_upload_cancels_the_delete() {
    let fake = Arc::new(Fake::default());
    let engine = Arc::new(channel_engine(&fake).await);
    let guest = engine_with(&fake, small_pages()).with_home_engine(engine.clone());
    let file = UploadedFile {
        home_drive: true,
        ..uploaded()
    };
    *fake.delete_status.lock().unwrap() = Some(503);
    guest.discard_attachment(&file).await.unwrap_err();
    assert!(guest.store().pending_discards().unwrap().is_empty());
    assert_eq!(engine.store().pending_discards().unwrap().len(), 1);
    drop(guest);

    *fake.delete_status.lock().unwrap() = None;
    *fake.cloud_file.lock().unwrap() = Some(file.clone());
    let picked = graph::CloudFile {
        name: file.name,
        web_url: file.web_url,
        size: 10,
        drive_id: None,
        item_id: None,
        last_opened: None,
    };
    engine.attach_cloud_file(CHANNEL, &picked).await.unwrap();
    engine.retry_discarded_attachments().await.unwrap();
    assert_eq!(fake.calls(), ["delete_file item-1"]);
}
#[tokio::test]
async fn discard_retries_also_protect_a_version_without_an_attachment_guid() {
    let fake = Arc::new(Fake::default());
    let engine = engine_with(&fake, small_pages());
    let file = UploadedFile {
        etag: r#""abc,3""#.into(),
        ..uploaded()
    };
    *fake.delete_status.lock().unwrap() = Some(503);
    engine.discard_attachment(&file).await.unwrap_err();
    *fake.delete_status.lock().unwrap() = None;
    engine.retry_discarded_attachments().await.unwrap();
    assert_eq!(fake.calls(), ["delete_file item-1"; 2]);
}
#[tokio::test]
async fn discard_retries_stop_when_the_upload_is_gone_or_changed() {
    for status in [404, 412] {
        let fake = Arc::new(Fake::default());
        let engine = engine_with(&fake, small_pages());
        *fake.delete_status.lock().unwrap() = Some(503);
        engine.discard_attachment(&uploaded()).await.unwrap_err();
        *fake.delete_status.lock().unwrap() = Some(status);
        engine.retry_discarded_attachments().await.unwrap();
        engine.retry_discarded_attachments().await.unwrap();
        assert_eq!(fake.calls(), ["delete_file item-1"; 2]);
    }
}
#[tokio::test]
async fn an_edit_keeps_the_images_and_files_of_the_original() {
    let fake = Arc::new(Fake::default());
    let engine = chat_engine(&fake, small_pages()).await;
    engine
        .store()
        .upsert_messages(&[store::MessageRecord {
            conversation_id: CHAT.into(),
            message_id: "m-edit".into(),
            created_at: base(),
            body_html: "<p>old</p><p><img src=\"https://graph.microsoft.com/v1.0/chats/c/messages/1/hostedContents/9/$value\"></p><attachment id=\"G1\"></attachment>".into(),
            attachments_json: r#"[{"content_type":"reference","name":"a.pdf","url":"https://x/a.pdf","text":null}]"#.into(),
            reactions_json: "[]".into(),
            mentions_json: "[]".into(),
            ..Default::default()
        }])
        .unwrap();

    let _ = engine.edit_message(CHAT, "m-edit", "new").await;

    let call = fake
        .calls()
        .into_iter()
        .find(|call| call.starts_with("edit"))
        .unwrap();
    assert!(call.contains("<p>new</p><p><img src=\"https://graph.microsoft.com/"));
    let extras = fake.extras_sent.lock().unwrap();
    assert_eq!(extras[0].files[0].attachment_id, "G1");
    assert_eq!(extras[0].files[0].content_url, "https://x/a.pdf");
}
#[tokio::test]
async fn download_streams_every_chunk_and_reports_progress() {
    let fake = Arc::new(Fake::default());
    let engine = chat_engine(&fake, small_pages()).await;
    let written = Mutex::new(0usize);
    let percents = Mutex::new(Vec::new());
    let shared = engine
        .download_file(
            "https://files.example/doc",
            |bytes| {
                *written.lock().unwrap() += bytes.len();
                Ok(())
            },
            |percent| percents.lock().unwrap().push(percent),
        )
        .await
        .unwrap();
    assert_eq!(*written.lock().unwrap() as u64, shared.size);
    let chunk = graph::DOWNLOAD_CHUNK_BYTES;
    let ranges: Vec<String> = fake
        .calls()
        .into_iter()
        .filter(|call| call.starts_with("range"))
        .collect();
    assert_eq!(
        ranges,
        vec![
            format!("range https://dl.example/big 0-{}", chunk - 1),
            format!("range https://dl.example/big {chunk}-{}", 2 * chunk - 1),
            format!("range https://dl.example/big {}-", 2 * chunk),
        ]
    );
    let percents = percents.lock().unwrap();
    assert_eq!(percents.first(), Some(&0));
    assert_eq!(percents.last(), Some(&100));
    assert!(percents.windows(2).all(|pair| pair[0] <= pair[1]));
}
#[tokio::test]
async fn library_download_uses_the_listing_url_and_refetches_the_item_without_one() {
    let library_file = |cached_url: Option<&str>| teams_core::LibraryFile {
        drive_id: "drive".into(),
        item_id: "item".into(),
        name: "big.bin".into(),
        size: 2 * graph::DOWNLOAD_CHUNK_BYTES + 3,
        cached_url: cached_url.map(str::to_owned),
        version_id: None,
    };
    let fake = Arc::new(Fake::default());
    let engine = chat_engine(&fake, small_pages()).await;
    engine
        .download_library_file(
            &library_file(Some("https://dl.example/listed")),
            |_| Ok(()),
            |_| {},
        )
        .await
        .unwrap();
    let calls = fake.calls();
    assert!(!calls.iter().any(|call| call.starts_with("resolve")));
    assert!(
        calls
            .iter()
            .any(|call| call.starts_with("range https://dl.example/listed "))
    );
    engine
        .download_library_file(&library_file(None), |_| Ok(()), |_| {})
        .await
        .unwrap();
    let calls = fake.calls();
    assert!(calls.contains(&"resolve item drive/item".to_owned()));
    assert!(
        calls
            .iter()
            .any(|call| call.starts_with("range https://dl.example/fresh "))
    );
    let earlier = teams_core::LibraryFile {
        version_id: Some("1.0".into()),
        ..library_file(None)
    };
    engine
        .download_library_file(&earlier, |_| Ok(()), |_| {})
        .await
        .unwrap();
    let calls = fake.calls();
    assert!(calls.contains(&"resolve version drive/item 1.0".to_owned()));
    assert!(
        calls
            .iter()
            .any(|call| call.starts_with("range https://dl.example/version "))
    );
}
#[tokio::test]
async fn download_keeps_a_file_that_grew_past_the_reported_size() {
    let fake = Arc::new(Fake::default());
    let engine = chat_engine(&fake, small_pages()).await;
    let written = Mutex::new(0usize);
    let percents = Mutex::new(Vec::new());
    let shared = engine
        .download_file(
            "https://files.example/grown",
            |bytes| {
                *written.lock().unwrap() += bytes.len();
                Ok(())
            },
            |percent| percents.lock().unwrap().push(percent),
        )
        .await
        .unwrap();
    assert_eq!(*written.lock().unwrap() as u64, shared.size + 10);
    assert!(
        percents
            .lock()
            .unwrap()
            .iter()
            .all(|percent| *percent <= 100)
    );
}
#[tokio::test]
async fn download_rejects_a_short_chunk() {
    let fake = Arc::new(Fake::default());
    let engine = chat_engine(&fake, small_pages()).await;
    let result = engine
        .download_file("https://files.example/short", |_| Ok(()), |_| {})
        .await;
    assert!(result.is_err());
}
#[tokio::test]
async fn a_file_over_the_limit_is_refused_before_it_is_fetched() {
    let fake = Arc::new(Fake::default());
    let engine = chat_engine(&fake, small_pages()).await;
    let size = 2 * graph::DOWNLOAD_CHUNK_BYTES + 3;
    let url = "https://files.example/doc";
    let refused = engine.download_file_up_to(url, size - 1, |_| Ok(())).await;
    assert!(matches!(
        refused,
        Err(Error::Io(error)) if error.kind() == std::io::ErrorKind::FileTooLarge
    ));
    assert!(!fake.calls().iter().any(|call| call.starts_with("range")));
    let shared = engine.download_file_up_to(url, size, |_| Ok(())).await;
    assert_eq!(shared.unwrap().size, size);
}
#[tokio::test]
async fn download_stops_when_the_writer_fails() {
    let fake = Arc::new(Fake::default());
    let engine = chat_engine(&fake, small_pages()).await;
    let result = engine
        .download_file(
            "https://files.example/doc",
            |_| Err(std::io::Error::other("disk full")),
            |_| {},
        )
        .await;
    assert!(matches!(result, Err(Error::Io(_))));
    let ranges = fake
        .calls()
        .into_iter()
        .filter(|call| call.starts_with("range"))
        .count();
    assert_eq!(ranges, 1);
}
#[tokio::test]
async fn upload_to_an_unknown_conversation_fails() {
    let fake = Arc::new(Fake::default());
    let engine = chat_engine(&fake, small_pages()).await;
    assert!(
        engine
            .upload_attachment("unknown", "a.pdf", &[1], |_| {})
            .await
            .is_err()
    );
}
#[tokio::test]
async fn send_with_extras_hands_images_and_files_to_the_remote() {
    let fake = Arc::new(Fake::default());
    let engine = chat_engine(&fake, small_pages()).await;
    let extras = MessageExtras {
        new_file_count: 0,
        placed_pictures: Vec::new(),
        removed_files: Vec::new(),
        cards: Vec::new(),
        kept: Vec::new(),
        images: vec![HostedImage {
            content_type: "image/png".into(),
            bytes: Arc::new(vec![9]),
        }],
        files: Vec::new(),
        importance: None,
        links_json: None,
        share_in_main: false,
        limit_replies: false,
        cross_post_channels: Vec::new(),
        client_message_id: None,
    };

    engine
        .send_message_with_extras(CHAT, "look", None, &[], &extras)
        .await
        .unwrap();
    engine.send_message(CHAT, "plain", None).await.unwrap();

    let calls = fake.calls();
    assert!(
        calls.contains(&format!("ams upload {CHAT} image.png 1")),
        "{calls:?}"
    );
    let posts = fake.chatsvc_posts.lock().unwrap();
    assert!(posts[0].1.contains("0-ams"));
    assert_eq!(posts[1].1, "<p>plain</p>");
}
#[tokio::test]
async fn a_sent_image_is_cached_under_the_server_url_without_a_download() {
    let directory = tempfile::tempdir().unwrap();
    let fake = Arc::new(Fake::default());
    *fake.chats.lock().unwrap() = vec![chat(CHAT, Some("Planning"), 5, 5, ME, false)];
    let engine = engine_with(&fake, small_pages())
        .with_image_dir(directory.path(), 1024 * 1024)
        .unwrap();
    engine.refresh_sidebar().await.unwrap();
    let extras = MessageExtras {
        new_file_count: 0,
        placed_pictures: Vec::new(),
        removed_files: Vec::new(),
        cards: Vec::new(),
        kept: Vec::new(),
        images: vec![HostedImage {
            content_type: "image/png".into(),
            bytes: Arc::new(vec![9, 8, 7]),
        }],
        files: Vec::new(),
        importance: None,
        links_json: None,
        share_in_main: false,
        limit_replies: false,
        cross_post_channels: Vec::new(),
        client_message_id: None,
    };
    let mut events = engine.subscribe();

    engine
        .send_message_with_extras(CHAT, "look", None, &[], &extras)
        .await
        .unwrap();

    assert_eq!(engine.image(SENT_AMS_IMAGE).unwrap().bytes, vec![9, 8, 7]);
    assert!(fake.hosted_requests.lock().unwrap().is_empty());
    let mut seeded = false;
    while let Ok(event) = events.try_recv() {
        seeded |= matches!(event, CoreEvent::ImagesChanged { keys } if keys == vec![SENT_AMS_IMAGE.to_owned()]);
    }
    assert!(seeded);
}

#[tokio::test]
async fn engines_on_one_picture_folder_see_each_others_downloads() {
    let directory = tempfile::tempdir().unwrap();
    let fake = Arc::new(Fake::default());
    *fake.chats.lock().unwrap() = vec![chat(CHAT, Some("Planning"), 5, 5, ME, false)];
    let home = engine_with(&fake, small_pages())
        .with_image_dir(directory.path(), 1024 * 1024)
        .unwrap();
    // A guest org of the same account, started before the picture arrives.
    let guest = engine_with(&Arc::new(Fake::default()), small_pages())
        .with_image_dir(directory.path(), 1024 * 1024)
        .unwrap();
    home.refresh_sidebar().await.unwrap();
    let extras = MessageExtras {
        new_file_count: 0,
        placed_pictures: Vec::new(),
        removed_files: Vec::new(),
        cards: Vec::new(),
        kept: Vec::new(),
        images: vec![HostedImage {
            content_type: "image/png".into(),
            bytes: Arc::new(vec![9, 8, 7]),
        }],
        files: Vec::new(),
        importance: None,
        links_json: None,
        share_in_main: false,
        limit_replies: false,
        cross_post_channels: Vec::new(),
        client_message_id: None,
    };

    home.send_message_with_extras(CHAT, "look", None, &[], &extras)
        .await
        .unwrap();

    let image = teams_core::ImageRef {
        id: SENT_AMS_IMAGE.into(),
        url: SENT_AMS_IMAGE.into(),
        width: None,
        height: None,
        alt: None,
    };
    assert_eq!(guest.image_path(&image), home.image_path(&image));
    assert!(guest.image_path(&image).is_some());
}

const SENT_AMS_IMAGE: &str =
    "https://de-prod.asyncgw.teams.microsoft.com/v1/objects/0-ams/views/imgpsh_fullsize";
const HOSTED: &str =
    "https://graph.microsoft.com/v1.0/chats/c/messages/m0001/hostedContents/h1/$value";
fn message_with_image(id: u32, minute: i64, url: &str) -> Message {
    message(
        id,
        minute,
        &format!("<p>look</p><img src=\"{url}\" width=\"300\" height=\"150\">"),
    )
}
#[tokio::test]
async fn images_are_fetched_once_cached_and_announced() {
    let fake = Arc::new(Fake::default());
    fake.set_chat_messages(vec![message_with_image(1, 1, HOSTED)]);
    let engine = chat_engine(&fake, small_pages()).await;
    engine.fetch_newer(CHAT).await.unwrap();
    let record = engine.open_conversation(CHAT).unwrap().remove(0);
    let found = teams_core::images(&record);
    assert_eq!(found.len(), 1);
    assert_eq!((found[0].width, found[0].height), (Some(300), Some(150)));
    assert!(found[0].id.starts_with("0-"));
    assert!(engine.image(found[0].key()).is_none());

    let mut events = engine.subscribe();
    engine.fetch_image(&found[0]).await.unwrap();
    engine.fetch_image(&found[0]).await.unwrap();
    assert_eq!(fake.hosted_requests.lock().unwrap().len(), 1);
    assert_eq!(
        events.try_recv().unwrap(),
        CoreEvent::ImagesChanged {
            keys: vec![HOSTED.to_owned()]
        }
    );
    let stored = engine.image(found[0].key()).unwrap();
    assert_eq!(stored.content_type, "image/png");
    assert_eq!((stored.width, stored.height), (Some(40), Some(20)));
}
#[tokio::test]
async fn gif_and_sticker_images_load_without_graph_and_keep_their_cache_key() {
    let fake = Arc::new(Fake::default());
    let engine = chat_engine(&fake, small_pages()).await;
    let proxied = "https://de-prod.asyncgw.teams.microsoft.com/urlp/v1/url/content?url=https%3a%2f%2fstatics.teams.cdn.office.net%2fx%2fa.png";
    let image = teams_core::ImageRef {
        id: "x".to_owned(),
        url: proxied.to_owned(),
        width: None,
        height: None,
        alt: None,
    };
    engine.fetch_image(&image).await.unwrap();
    assert_eq!(
        *fake.external_requests.lock().unwrap(),
        ["https://statics.teams.cdn.office.net/x/a.png"]
    );
    assert!(engine.image(proxied).is_some());
}
#[tokio::test]
async fn a_public_card_picture_uses_the_teams_proxy_and_account_ones_are_refused() {
    let fake = Arc::new(Fake::default());
    let engine = chat_engine(&fake, small_pages()).await;
    let image = |url: &str| teams_core::ImageRef {
        id: "card".to_owned(),
        url: url.to_owned(),
        width: None,
        height: None,
        alt: None,
    };
    let public = "https://img.example/hero.png";
    let mut events = engine.subscribe();
    engine.fetch_public_image(&image(public)).await.unwrap();
    assert!(fake.external_requests.lock().unwrap().is_empty());
    assert_eq!(
        *fake.hosted_requests.lock().unwrap(),
        [chatsvc::card_image_proxy_url(public)]
    );
    assert_eq!(
        events.try_recv().unwrap(),
        CoreEvent::ImagesChanged {
            keys: vec![public.to_owned()]
        }
    );
    assert!(engine.image(public).is_some());
    // Only https, and never an image that needs the account's token.
    let proxied = "https://eu-prod.asyncgw.teams.microsoft.com/urlp/v1/url/content?url=https%3A%2F%2Fforms.example.com%2Fbar.png";
    for refused in [
        "http://img.example/hero.png",
        proxied,
        "data:image/png;base64,AAAA",
    ] {
        assert!(
            engine.fetch_public_image(&image(refused)).await.is_err(),
            "{refused}"
        );
    }
    assert!(fake.external_requests.lock().unwrap().is_empty());
}
#[tokio::test]
async fn a_failed_image_fetch_is_an_error_and_can_be_retried() {
    let fake = Arc::new(Fake::default());
    let engine = chat_engine(&fake, small_pages()).await;
    let image = teams_core::ImageRef {
        id: "x".to_owned(),
        url: "https://graph.microsoft.com/v1.0/chats/broken".to_owned(),
        width: None,
        height: None,
        alt: None,
    };
    assert!(engine.fetch_image(&image).await.is_err());
    assert!(engine.fetch_image(&image).await.is_err());
    assert_eq!(fake.hosted_requests.lock().unwrap().len(), 2);
}
#[tokio::test]
async fn images_land_as_lru_files_and_are_served_by_path() {
    let directory = tempfile::tempdir().unwrap();
    let fake = Arc::new(Fake::default());
    *fake.chats.lock().unwrap() = vec![chat(CHAT, Some("Planning"), 5, 5, ME, false)];
    let engine = engine_with(&fake, small_pages())
        .with_image_dir(directory.path(), 1024 * 1024)
        .unwrap();
    engine.refresh_sidebar().await.unwrap();
    let image = teams_core::ImageRef {
        id: "h1".to_owned(),
        url: HOSTED.to_owned(),
        width: None,
        height: None,
        alt: None,
    };
    assert!(engine.image_path(&image).is_none());
    let mut events = engine.subscribe();
    let path = engine.fetch_image(&image).await.unwrap().unwrap();
    assert_eq!(path.extension().unwrap(), "png");
    assert!(path.starts_with(directory.path()));
    assert_eq!(engine.image_path(&image), Some(path.clone()));
    assert_eq!(engine.fetch_image(&image).await.unwrap(), Some(path));
    assert_eq!(fake.hosted_requests.lock().unwrap().len(), 1);
    assert!(matches!(
        events.try_recv().unwrap(),
        CoreEvent::ImagesChanged { .. }
    ));
    let stored = engine.image(HOSTED).unwrap();
    assert_eq!((stored.width, stored.height), (Some(40), Some(20)));
    assert!(engine.store().image(HOSTED).unwrap().is_none());
}

#[tokio::test]
async fn a_pasted_teams_image_from_graph_is_fetched_without_the_internet_proxy() {
    let fake = Arc::new(Fake::default());
    *fake.allow_paste_internet_image.lock().unwrap() = Some(false);
    let engine = chat_engine(&fake, small_pages()).await;
    // The id encodes `id=..,type=1,url=<AMS url>`.
    let graph = "https://graph.microsoft.com/v1.0/chats/19:chat@thread.v2/messages/1727/hostedContents/aWQ9MC1ldXdlLWQzLWEsdHlwZT0xLHVybD1odHRwczovL2V1LWFwaS5hc20uc2t5cGUuY29tL3YxL29iamVjdHMvMC1ldXdlLWQzLWEvdmlld3MvaW1ncHNoX2Z1bGxzaXpl/$value";
    engine.pasted_image(graph).await.unwrap();
    assert_eq!(*fake.hosted_requests.lock().unwrap(), [graph]);
}

#[tokio::test]
async fn a_pasted_proxied_internet_image_follows_the_paste_policy() {
    let fake = Arc::new(Fake::default());
    *fake.allow_paste_internet_image.lock().unwrap() = Some(false);
    let engine = chat_engine(&fake, small_pages()).await;
    let proxied = chatsvc::image_proxy_url("https://example.com/a.png");
    let result = engine.pasted_image(&proxied).await;
    assert!(matches!(result, Err(Error::Unsupported(_))), "{result:?}");
    assert!(fake.hosted_requests.lock().unwrap().is_empty());

    *fake.allow_paste_internet_image.lock().unwrap() = Some(true);
    engine.pasted_image(&proxied).await.unwrap();
    assert_eq!(*fake.hosted_requests.lock().unwrap(), [proxied]);
}

#[tokio::test]
async fn a_pasted_teams_object_on_asyncgw_is_not_an_internet_image() {
    let fake = Arc::new(Fake::default());
    *fake.allow_paste_internet_image.lock().unwrap() = Some(false);
    let engine = chat_engine(&fake, small_pages()).await;
    let object = "https://de-prod.asyncgw.teams.microsoft.com/v1/objects/0-weu-d1-abc/views/imgo";
    engine.pasted_image(object).await.unwrap();
    assert_eq!(*fake.hosted_requests.lock().unwrap(), [object]);
}

#[tokio::test]
async fn a_hosted_contents_link_around_an_internet_image_follows_the_paste_policy() {
    use base64::Engine as _;

    let fake = Arc::new(Fake::default());
    *fake.allow_paste_internet_image.lock().unwrap() = Some(false);
    let engine = chat_engine(&fake, small_pages()).await;
    let proxied = chatsvc::image_proxy_url("https://example.com/track.png");
    let encoded =
        base64::engine::general_purpose::STANDARD.encode(format!("id=x,type=1,url={proxied}"));
    let wrapped = format!("https://example.com/hostedContents/{encoded}/$value");
    let result = engine.pasted_image(&wrapped).await;
    assert!(matches!(result, Err(Error::Unsupported(_))), "{result:?}");
    assert!(fake.hosted_requests.lock().unwrap().is_empty());
}
