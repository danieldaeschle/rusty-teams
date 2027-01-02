use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use chatsvc::ams::AmsImage;
use chatsvc::personal::PersonalShareLink;
use chrono::{DateTime, SubsecRound, Utc};
use gpui_kit::Context;
use serde_json::{Value, json};
use store::{MessageRecord, OutboxRecord, OutboxState, OutboxTarget, Store, plain_text};
use teams_core::{FileReference, HostedImage, LinkPreview, QuoteInfo, quote_html};
use uuid::Uuid;

use crate::app_state::{AppEvent, AppState};
use crate::backend::Engine;
use crate::notice::short_error;
use crate::outgoing::{Outgoing, ReplyPreview};
use crate::personal_sync::my_display_name;
use crate::runtime;
use crate::stored_outgoing::{decode, encode};

const RETRY_BACKOFF: [Duration; 3] = [
    Duration::from_secs(2),
    Duration::from_secs(8),
    Duration::from_secs(30),
];
const DUPLICATE_WINDOW_SECONDS: i64 = 5;
const RECENT_MESSAGES: usize = 30;

pub fn new_outbox_id() -> String {
    Uuid::new_v4().to_string()
}

pub fn outbox_record(
    id: &str,
    conversation_id: &str,
    target: OutboxTarget,
    thread_root_id: Option<&str>,
    outgoing: &Outgoing,
    created_at: DateTime<Utc>,
) -> Option<OutboxRecord> {
    let stored = encode(outgoing)?;
    Some(OutboxRecord {
        id: id.to_owned(),
        conversation_id: conversation_id.to_owned(),
        target,
        thread_root_id: thread_root_id.map(str::to_owned),
        payload: stored.payload,
        images: stored.images,
        state: OutboxState::Sending,
        last_error: None,
        created_at,
    })
}

pub fn outgoing_of(record: &OutboxRecord) -> Option<Outgoing> {
    decode(&record.payload, &record.images)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Delivered {
    Complete {
        message_id: Option<String>,
    },
    /// The post went out but its announcement banner could not be set.
    WithoutBanner,
}

/// For a message that was tried before: its request may have reached Teams although the answer did
/// not come back. Posts of channels carry no id of ours, so they go out again.
pub async fn deliver_again(
    engine: &Arc<Engine>,
    outbox_id: &str,
    conversation_id: &str,
    target: OutboxTarget,
    thread_root_id: Option<&str>,
    outgoing: &Outgoing,
) -> teams_core::Result<Delivered> {
    if engine.store().channel(conversation_id)?.is_none()
        && let Some(id) = client_message_id(outbox_id)
    {
        let posted = engine
            .find_posted(conversation_id, thread_root_id, &id)
            .await;
        match posted {
            Ok(None) => {}
            Ok(message_id) => {
                let _ = engine.fetch_newer(conversation_id).await;
                return Ok(Delivered::Complete { message_id });
            }
            // Nothing can be in a chat that is gone; sending finds the new one.
            Err(error) if error.is_missing_thread() => {}
            Err(error) => return Err(error),
        }
    }
    deliver(
        engine,
        outbox_id,
        conversation_id,
        target,
        thread_root_id,
        outgoing,
    )
    .await
}

/// A post confirmed by Teams during outbox recovery.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResentMessage {
    pub outbox_id: String,
    pub message_id: Option<String>,
}

/// The conversation to refresh, the delivery to confirm if this pass posted, and why the people of
/// the chat cannot edit a file.
type ResendUpdate = (String, Option<ResentMessage>, Option<teams_core::Error>);

/// What the message of this outbox row is posted with, on every try.
pub fn client_message_id(outbox_id: &str) -> Option<String> {
    Uuid::parse_str(outbox_id)
        .ok()
        .map(chatsvc::client_message_id)
}

/// Messages of this pass that are some row's own: the same text in another row is one more message.
type Claimed = Mutex<HashSet<String>>;

pub async fn deliver(
    engine: &Arc<Engine>,
    outbox_id: &str,
    conversation_id: &str,
    target: OutboxTarget,
    thread_root_id: Option<&str>,
    outgoing: &Outgoing,
) -> teams_core::Result<Delivered> {
    let extras = teams_core::MessageExtras {
        client_message_id: client_message_id(outbox_id),
        ..outgoing.extras()
    };
    let html = outgoing.html();
    let mentions = &outgoing.mentions;
    let quoted: Vec<&str> = outgoing
        .replies
        .iter()
        .map(|reply| reply.message_id.as_str())
        .collect();
    let others = &outgoing.cross_post_channels;
    let mut files_not_shared = false;
    if !others.is_empty() {
        let files: Vec<_> = (outgoing.files.iter())
            .filter_map(|file| file.uploaded.clone())
            .collect();
        // As in Teams, the post goes out all the same.
        if let Err(error) = engine
            .share_with_teams(conversation_id, others, &files)
            .await
        {
            log::warn!("files not shared with the other teams of a post: {error}");
            files_not_shared = true;
        }
    }
    let record = match (target, quoted.is_empty()) {
        (_, false) => {
            engine
                .reply_in_thread_with_extras(
                    conversation_id,
                    &quoted,
                    thread_root_id,
                    &html,
                    mentions,
                    &extras,
                )
                .await
        }
        (OutboxTarget::Flat, true) => {
            engine
                .send_message_with_extras(conversation_id, &html, None, mentions, &extras)
                .await
        }
        (OutboxTarget::Post, true) => match &outgoing.banner {
            Some(banner) => {
                let posted = engine
                    .post_announcement(
                        conversation_id,
                        &html,
                        outgoing.subject.as_deref(),
                        mentions,
                        &extras,
                        banner,
                    )
                    .await;
                if matches!(posted, Ok(_) | Err(teams_core::Error::PostedWithoutBanner)) {
                    discard_banner_image(banner);
                }
                match posted {
                    Err(teams_core::Error::PostedWithoutBanner) => {
                        if files_not_shared {
                            engine.announce_files_not_shared();
                        }
                        return Ok(Delivered::WithoutBanner);
                    }
                    other => other,
                }
            }
            None => {
                engine
                    .post_to_channel_with_extras(
                        conversation_id,
                        &html,
                        outgoing.subject.as_deref(),
                        mentions,
                        &extras,
                    )
                    .await
            }
        },
        (OutboxTarget::Thread, true) => {
            engine
                .send_message_with_extras(conversation_id, &html, thread_root_id, mentions, &extras)
                .await
        }
    }?;
    if files_not_shared {
        engine.announce_files_not_shared();
    }
    // A post for several channels took its preview along.
    let preview =
        (outgoing.link_preview.clone()).filter(|_| outgoing.cross_post_channels.is_empty());
    if let Some(preview) = preview {
        let (engine, conversation_id, message_id) = (
            engine.clone(),
            record.conversation_id,
            record.message_id.clone(),
        );
        runtime::handle().spawn(async move {
            let _ = engine
                .attach_link_preview(&conversation_id, &message_id, &preview)
                .await;
        });
    }
    Ok(Delivered::Complete {
        message_id: Some(record.message_id),
    })
}

fn discard_banner_image(banner: &teams_core::AnnouncementBanner) {
    if let teams_core::BannerBackground::LocalImage(path) = &banner.background {
        crate::banner_image::discard_banner_image(std::path::Path::new(path));
    }
}

/// Sending the same request again would not help.
pub(crate) fn is_permanent(error: &teams_core::Error) -> bool {
    match error {
        teams_core::Error::Graph(graph::Error::Session(session::Error::Api { status, .. })) => {
            (400..500).contains(status) && !matches!(status, 408 | 429)
        }
        teams_core::Error::Graph(graph::Error::NotAMember)
        | teams_core::Error::Unsupported(_)
        | teams_core::Error::BannerImage(_)
        | teams_core::Error::UnknownConversation(_) => true,
        _ => false,
    }
}

/// Letters and digits, or for a message without any, such as one emoji, all that is there.
fn comparable(text: &str) -> String {
    let words: String = text.chars().filter(|c| c.is_alphanumeric()).collect();
    if words.is_empty() {
        text.split_whitespace().collect()
    } else {
        words
    }
}

fn sent_with_same_text(
    recent: &[MessageRecord],
    my_user_id: &str,
    created_at: DateTime<Utc>,
    text: &str,
    claimed: &Claimed,
) -> Option<String> {
    let wanted = comparable(text);
    if wanted.is_empty() {
        return None;
    }
    let since = created_at - chrono::Duration::seconds(DUPLICATE_WINDOW_SECONDS);
    let claimed = locked(claimed);
    recent
        .iter()
        .find(|message| {
            !message.deleted
                && message.sender_id.as_deref() == Some(my_user_id)
                && message.created_at >= since
                && !claimed.contains(&message.message_id)
                && comparable(&plain_text(&message.body_html)) == wanted
        })
        .map(|message| message.message_id.clone())
}

fn locked(claimed: &Claimed) -> std::sync::MutexGuard<'_, HashSet<String>> {
    claimed.lock().unwrap_or_else(|error| error.into_inner())
}

/// A file-only message has no caption to compare, and repeated captions can refer to
/// different uploads. Match the full set of references in the original thread.
fn sent_files_match(
    message: &MessageRecord,
    outgoing: &Outgoing,
    thread_root: Option<&str>,
) -> bool {
    if message.reply_to_id.as_deref() != thread_root {
        return false;
    }
    // A cloud reference can be intentionally shared again with another caption.
    if outgoing.files.iter().all(|file| file.uploaded.is_none())
        && comparable(&plain_text(&message.body_html)) != comparable(&outgoing.text())
    {
        return false;
    }
    let mut stored = teams_core::attachments(message);
    stored.retain(|attachment| attachment.is_file());
    if stored.len() != outgoing.files.len() {
        return false;
    }
    for file in &outgoing.files {
        let reference = &file.reference;
        let Some(index) = stored.iter().position(|attachment| {
            attachment.id.as_deref().is_some_and(|id| {
                !id.is_empty() && id.eq_ignore_ascii_case(&reference.attachment_id)
            }) || (!reference.content_url.is_empty()
                && attachment.url.as_deref() == Some(&reference.content_url))
        }) else {
            return false;
        };
        stored.swap_remove(index);
    }
    true
}

fn files_already_sent(
    recent: &[MessageRecord],
    my_user_id: &str,
    record: &OutboxRecord,
    outgoing: &Outgoing,
    claimed: &Claimed,
) -> bool {
    let since = record.created_at - chrono::Duration::seconds(DUPLICATE_WINDOW_SECONDS);
    let sent = recent.iter().find(|message| {
        !message.deleted
            && message.sender_id.as_deref() == Some(my_user_id)
            && message.created_at >= since
            && !locked(claimed).contains(&message.message_id)
            && sent_files_match(message, outgoing, record.thread_root_id.as_deref())
    });
    sent.is_some_and(|sent| locked(claimed).insert(sent.message_id.clone()))
}

/// Personal replay has no client message id. A row left behind after a successful post is
/// treated as delivered when the same text is already in the chat.
async fn personal_already_sent(
    session: &session::Session,
    store: &Store,
    record: &OutboxRecord,
    outgoing: &Outgoing,
    claimed: &Claimed,
) -> bool {
    let _ = refresh_personal_conversation(session, store, &record.conversation_id).await;
    let Some(me) = store
        .meta("me_user_id")
        .ok()
        .flatten()
        .filter(|id| !id.is_empty())
    else {
        return false;
    };
    let Ok(recent) = store.messages(&record.conversation_id, None, RECENT_MESSAGES) else {
        return false;
    };
    if !outgoing.files.is_empty() {
        return files_already_sent(&recent, &me, record, outgoing, claimed);
    }
    let sent = sent_with_same_text(&recent, &me, record.created_at, &outgoing.text(), claimed);
    sent.is_some_and(|id| locked(claimed).insert(id))
}

/// The same text in another thread is another message.
fn keep_place(recent: &mut Vec<MessageRecord>, thread_root: Option<&str>) {
    recent.retain(|message| message.reply_to_id.as_deref() == thread_root);
}

/// The same text in the thread alone is not the reply that was to stand in the chat too.
fn keep_shared(recent: &mut Vec<MessageRecord>, shared: &HashSet<String>) {
    recent.retain(|message| shared.contains(&message.message_id));
}

async fn already_sent(
    engine: &Engine,
    record: &mut OutboxRecord,
    outgoing: &Outgoing,
    claimed: &Claimed,
) -> teams_core::Result<bool> {
    if let Err(error) = engine.fetch_newer(&record.conversation_id).await {
        let chat = engine
            .recover_one_on_one(&record.conversation_id, error)
            .await?;
        record.conversation_id = chat.conversation_id;
        engine.fetch_newer(&record.conversation_id).await?;
    }
    let Some(me) = engine.me() else {
        return Ok(false);
    };
    let store = engine.store();
    // Chat messages carry an id of ours. Graph, which takes the posts of channels, has none.
    if store.channel(&record.conversation_id)?.is_none()
        && let Some(id) = client_message_id(&record.id)
    {
        let root = record.thread_root_id.as_deref();
        let posted = engine
            .find_posted(&record.conversation_id, root, &id)
            .await?;
        return Ok(posted.is_some());
    }
    let mut recent = match record.thread_root_id.as_deref() {
        Some(root) => store.thread_messages(&record.conversation_id, root)?,
        None => store.messages(&record.conversation_id, None, RECENT_MESSAGES)?,
    };
    keep_place(&mut recent, record.thread_root_id.as_deref());
    if outgoing.share_in_main {
        keep_shared(
            &mut recent,
            &store.shared_reply_ids(&record.conversation_id)?,
        );
    }
    if !outgoing.files.is_empty() {
        return Ok(files_already_sent(
            &recent,
            &me.user_id,
            record,
            outgoing,
            claimed,
        ));
    }
    let text = outgoing.text();
    let sent = sent_with_same_text(&recent, &me.user_id, record.created_at, &text, claimed);
    Ok(sent.is_some_and(|id| locked(claimed).insert(id)))
}

async fn attempt(
    engine: &Arc<Engine>,
    record: &mut OutboxRecord,
    outgoing: &Outgoing,
    claimed: &Claimed,
) -> teams_core::Result<Option<Delivered>> {
    // A send cut off by the quit may have gone through. It stops the retry but does not confirm
    // this particular send.
    if already_sent(engine, record, outgoing, claimed).await? {
        return Ok(None);
    }
    let delivered = deliver(
        engine,
        &record.id,
        &record.conversation_id,
        record.target,
        record.thread_root_id.as_deref(),
        outgoing,
    )
    .await?;
    if let Delivered::Complete {
        message_id: Some(id),
    } = &delivered
    {
        locked(claimed).insert(id.clone());
    }
    Ok(Some(delivered))
}

async fn resend(
    engine: &Arc<Engine>,
    record: &mut OutboxRecord,
    outgoing: &Outgoing,
    claimed: &Claimed,
) -> Result<Option<Delivered>, String> {
    let mut failure = String::new();
    for attempt_number in 0..=RETRY_BACKOFF.len() {
        if let Some(delay) = attempt_number
            .checked_sub(1)
            .map(|index| RETRY_BACKOFF[index])
        {
            tokio::time::sleep(delay).await;
        }
        // A previous send may have rekeyed this queued row, even if the retry failed.
        if let Some(id) = engine
            .store()
            .outbox_conversation(&record.id)
            .map_err(|e| short_error(&e))?
        {
            record.conversation_id = id;
        } else {
            return Ok(None);
        }
        match attempt(engine, record, outgoing, claimed).await {
            Ok(posted) => return Ok(posted),
            Err(error) if is_permanent(&error) => return Err(short_error(&error)),
            Err(error) => failure = short_error(&error),
        }
    }
    Err(failure)
}

async fn resend_record(
    engine: &Arc<Engine>,
    mut record: OutboxRecord,
    claimed: &Claimed,
) -> ResendUpdate {
    let mut refused = None;
    let outcome = match outgoing_of(&record) {
        Some(outgoing) => {
            let outcome = resend(engine, &mut record, &outgoing, claimed).await;
            // Before the row goes, so a quit in between does not lose it. Without a row the user
            // took the message back.
            let kept = engine.store().outbox_conversation(&record.id);
            if outcome.is_ok() && matches!(kept, Ok(Some(_))) {
                let files = outgoing.files_to_edit();
                refused = share_to_edit(engine, &record.conversation_id, &files)
                    .await
                    .err();
            }
            outcome
        }
        None => Err(app_base::ui_locale::tr("state.outbox.unreadable")),
    };
    let (conversation_id, posted) = settle_resend(engine.store(), record, outcome);
    (conversation_id, posted, refused)
}

pub fn share_error_text(error: &teams_core::Error) -> String {
    app_base::ui_locale::tr(match error {
        teams_core::Error::Graph(graph::Error::SharingDenied(_)) => "attachments.not_shared",
        _ => "attachments.share_failed",
    })
}

/// Tries every file, and returns the first error.
async fn share_to_edit(
    engine: &Engine,
    conversation_id: &str,
    files: &[teams_core::UploadedFile],
) -> teams_core::Result<()> {
    let mut outcome = Ok(());
    for file in files {
        let shared = engine
            .share_with_chat(conversation_id, file, teams_core::ShareRole::Write)
            .await;
        outcome = outcome.and(shared.map(|_| ()));
    }
    outcome
}

fn settle_resend(
    store: &Store,
    record: OutboxRecord,
    outcome: Result<Option<Delivered>, String>,
) -> (String, Option<ResentMessage>) {
    let conversation_id = store
        .outbox_conversation(&record.id)
        .ok()
        .flatten()
        .unwrap_or(record.conversation_id);
    let posted = match outcome {
        Ok(delivery) => {
            let _ = store.delete_outbox(&record.id);
            delivery.map(|delivery| ResentMessage {
                outbox_id: record.id,
                message_id: match delivery {
                    Delivered::Complete { message_id } => message_id,
                    Delivered::WithoutBanner => None,
                },
            })
        }
        Err(error) => {
            let _ = store.mark_outbox_failed(&record.id, &error);
            None
        }
    };
    (conversation_id, posted)
}

/// A file that is not in the sender's OneDrive is refused instead of being left out silently.
fn ensure_personal_sendable(target: OutboxTarget, outgoing: &Outgoing) -> teams_core::Result<()> {
    if !matches!(target, OutboxTarget::Flat) {
        return Err(teams_core::Error::Unsupported(
            "personal Teams Free only sends chat messages and quote replies",
        ));
    }
    if outgoing.files.iter().any(|file| file.uploaded.is_none()) {
        return Err(teams_core::Error::Unsupported(
            "sending this file with a personal account",
        ));
    }
    Ok(())
}

/// Shares each file as Teams does, when the message goes out. Asking again answers the same link.
/// The result is the message's `files` property.
async fn share_personal_files<Share>(
    outgoing: &Outgoing,
    share: impl Fn(String) -> Share,
) -> teams_core::Result<Value>
where
    Share: Future<Output = chatsvc::Result<PersonalShareLink>>,
{
    let mut files = Vec::new();
    for file in &outgoing.files {
        let Some(uploaded) = &file.uploaded else {
            continue;
        };
        let link = share(uploaded.item_id.clone()).await?;
        files.push(personal_file(&file.reference, &uploaded.item_id, &link));
    }
    Ok(Value::Array(files))
}

fn personal_file(file: &FileReference, item_id: &str, link: &PersonalShareLink) -> Value {
    let extension = file
        .name
        .rsplit_once('.')
        .map(|(_, extension)| extension.to_ascii_lowercase())
        .unwrap_or_default();
    let site = file
        .content_url
        .split_once("/Documents/")
        .map_or("", |(site, _)| site);
    json!({
        "@type": "http://schema.skype.com/File",
        "version": 2,
        "id": file.attachment_id,
        "itemid": file.attachment_id,
        "baseUrl": site,
        "type": extension,
        "fileType": extension,
        "title": file.name,
        "fileName": file.name,
        "state": "active",
        "objectUrl": file.content_url,
        "fileInfo": {
            "itemId": item_id,
            "fileUrl": file.content_url,
            "siteUrl": site,
            "serverRelativeUrl": "",
            "shareUrl": link.url,
            "shareId": link.id,
        },
        "fileChicletState": {"serviceName": "p2p", "state": "active"},
    })
}

/// The message body with each inline image uploaded and linked the way Teams does. `uploaded`
/// keeps what is up already, so another attempt goes on after it. The second text is the
/// message's `mentions` property.
async fn personal_body_html<Upload>(
    outgoing: &Outgoing,
    uploaded: &mut Vec<AmsImage>,
    upload: impl Fn(HostedImage) -> Upload,
) -> teams_core::Result<(String, String)>
where
    Upload: Future<Output = teams_core::Result<AmsImage>>,
{
    let (html, mentions) = teams_core::personal_mentions(&outgoing.html(), &outgoing.mentions)?;
    for image in outgoing.extras().images.into_iter().skip(uploaded.len()) {
        uploaded.push(upload(image).await?);
    }
    Ok((teams_core::with_ams_images(&html, uploaded), mentions))
}

async fn upload_personal_image(
    session: &session::Session,
    conversation_id: &str,
    image: HostedImage,
) -> teams_core::Result<AmsImage> {
    chatsvc::personal::upload_image(
        session,
        conversation_id,
        &image.bytes,
        &teams_core::image_file_name(&image),
    )
    .await
    .map_err(teams_core::Error::from)
}

async fn share_personal_file(
    session: &session::Session,
    item_id: String,
) -> chatsvc::Result<PersonalShareLink> {
    chatsvc::personal::share_file(session, &item_id).await
}

fn with_personal_quote(
    store: &Store,
    record: &OutboxRecord,
    outgoing: &Outgoing,
    body: String,
) -> String {
    let blockquotes: String = outgoing
        .replies
        .iter()
        .map(|reply| {
            let original = quoted_original(store, record, reply);
            quote_html(&QuoteInfo {
                message_id: reply.message_id.clone(),
                preview: reply.excerpt.clone(),
                sender_name: original
                    .and_then(|message| message.sender_name)
                    .or_else(|| Some(reply.author.clone())),
            })
        })
        .collect();
    format!("{blockquotes}{body}")
}

fn quoted_original(
    store: &Store,
    record: &OutboxRecord,
    reply: &ReplyPreview,
) -> Option<MessageRecord> {
    store
        .messages_by_id(
            &record.conversation_id,
            std::slice::from_ref(&reply.message_id),
        )
        .ok()?
        .remove(&reply.message_id)
}

fn personal_message_properties(
    store: &Store,
    record: &OutboxRecord,
    outgoing: &Outgoing,
    mentions: &str,
    files: &Value,
) -> Value {
    let quoted: Vec<Value> = outgoing
        .replies
        .iter()
        .map(|reply| {
            let original = quoted_original(store, record, reply);
            let sender = original
                .as_ref()
                .and_then(|message| message.sender_id.as_deref())
                .map(|user_id| format!("8:live:{user_id}"))
                .unwrap_or_else(|| format!("8:live:{}", reply.author));
            let time = original
                .map(|message| message.created_at.timestamp_millis())
                .unwrap_or_else(|| Utc::now().timestamp_millis());
            json!({"messageId": reply.message_id, "sender": sender, "time": time})
        })
        .collect();
    json!({
        "importance": outgoing.importance.stored(),
        "links": outgoing
            .link_preview
            .as_ref()
            .map_or_else(|| "[]".to_owned(), LinkPreview::links_json),
        "mentions": mentions,
        "onbehalfof": null,
        "files": files.to_string(),
        "qtdMsgs": Value::Array(quoted).to_string(),
        "formatVariant": "TEAMS",
    })
}

/// Sends through the personal page-fetch session (ADR 0031): plain chat messages and
/// quote replies with inline images on `teams.live.com`, with no channels or banners.
async fn personal_attempt(
    session: &session::Session,
    messages: &chatsvc::personal::PersonalMessages,
    store: &Store,
    record: &OutboxRecord,
    outgoing: &Outgoing,
    uploaded: &mut Vec<AmsImage>,
    display_name: &str,
    claimed: &Claimed,
) -> teams_core::Result<Delivered> {
    ensure_personal_sendable(record.target, outgoing)?;
    // A compose send that posted and then failed to delete its row must not be posted again.
    if personal_already_sent(session, store, record, outgoing, claimed).await {
        return Ok(Delivered::Complete { message_id: None });
    }
    let (body, mentions) = personal_body_html(outgoing, uploaded, |image| {
        upload_personal_image(session, &record.conversation_id, image)
    })
    .await?;
    let html = with_personal_quote(store, record, outgoing, body);
    let files =
        share_personal_files(outgoing, |item_id| share_personal_file(session, item_id)).await?;
    let properties = personal_message_properties(store, record, outgoing, &mentions, &files);
    let message_id = chatsvc::personal::post_html_message_with_properties(
        messages,
        &record.conversation_id,
        &html,
        display_name,
        &properties,
    )
    .await
    .map_err(teams_core::Error::from)?;
    locked(claimed).insert(message_id.clone());
    Ok(Delivered::Complete {
        message_id: Some(message_id),
    })
}

/// The body, mentions and attachments the cache keeps for a posted message, as the next read
/// brings them.
fn stored_personal_body(
    conversation_id: &str,
    message_id: &str,
    created_at: DateTime<Utc>,
    html: String,
    properties: &Value,
) -> (String, String, String) {
    let native = json!({
        "id": message_id,
        "messagetype": "RichText/Html",
        "composetime": created_at.to_rfc3339(),
        "content": html,
        "properties": properties,
    });
    teams_core::native::graph_message(conversation_id, &native)
        .and_then(|message| teams_core::message_record(conversation_id, &message))
        .map_or_else(
            || (html, "[]".to_owned(), "[]".to_owned()),
            |record| {
                (
                    record.body_html,
                    record.mentions_json,
                    record.attachments_json,
                )
            },
        )
}

/// Immediate personal deliver for compose (mirrors Work `deliver` + finish_send).
/// Upserts the posted message right away so Sending can clear; conversation refresh
/// runs in the background and must not block that status.
pub async fn deliver_personal(
    session: &session::Session,
    store: &store::Store,
    conversation_id: &str,
    target: OutboxTarget,
    outgoing: &Outgoing,
) -> teams_core::Result<Delivered> {
    ensure_personal_sendable(target, outgoing)?;
    let display_name = {
        let name = my_display_name(store);
        if name.is_empty() {
            "Me".to_owned()
        } else {
            name
        }
    };
    let messages = chatsvc::personal::messages(session);
    let record = OutboxRecord {
        id: String::new(),
        conversation_id: conversation_id.to_owned(),
        target,
        thread_root_id: None,
        payload: String::new(),
        images: Vec::new(),
        state: OutboxState::Sending,
        last_error: None,
        created_at: Utc::now(),
    };
    let (body, mentions) = personal_body_html(outgoing, &mut Vec::new(), |image| {
        upload_personal_image(session, conversation_id, image)
    })
    .await?;
    let html = with_personal_quote(store, &record, outgoing, body);
    let files =
        share_personal_files(outgoing, |item_id| share_personal_file(session, item_id)).await?;
    let properties = personal_message_properties(store, &record, outgoing, &mentions, &files);
    let message_id = chatsvc::personal::post_html_message_with_properties(
        &messages,
        conversation_id,
        &html,
        &display_name,
        &properties,
    )
    .await
    .map_err(teams_core::Error::from)?;
    let my_user_id = store.meta("me_user_id").ok().flatten();
    let created_at = message_id
        .parse::<i64>()
        .ok()
        .and_then(chrono::DateTime::<Utc>::from_timestamp_millis)
        .unwrap_or_else(Utc::now);
    let (body_html, mentions_json, attachments_json) =
        stored_personal_body(conversation_id, &message_id, created_at, html, &properties);
    let record = store::MessageRecord {
        conversation_id: conversation_id.to_owned(),
        message_id: message_id.clone(),
        sender_id: my_user_id,
        sender_name: Some(display_name),
        created_at,
        body_html,
        mentions_json,
        attachments_json,
        links_json: outgoing
            .link_preview
            .as_ref()
            .map_or_else(|| "[]".to_owned(), LinkPreview::links_json),
        ..store::MessageRecord::default()
    };
    let _ = store.upsert_messages(&[record]);
    Ok(Delivered::Complete {
        message_id: Some(message_id),
    })
}

/// Pull the open personal conversation after send. Call after `finish_send` so the
/// Sending spinner is already cleared.
pub async fn refresh_personal_conversation(
    session: &session::Session,
    store: &store::Store,
    conversation_id: &str,
) -> bool {
    let transport = chatsvc::personal::PersonalCookieTransport::new(session);
    let page = chatsvc::personal::fetch_messages_page(&transport, conversation_id, None).await;
    let Ok(page) = page else {
        return false;
    };
    let synced: Vec<_> = page
        .messages
        .iter()
        .filter_map(|native| {
            let graph = teams_core::native::graph_message(conversation_id, native)?;
            teams_core::message_record(conversation_id, &graph)
        })
        .collect();
    let newest = synced.iter().map(|record| record.created_at).max();
    let note_page = |state: &mut store::SyncState, prior_newest, _| {
        crate::personal_sync::note_newest_page(state, &page, newest, prior_newest);
    };
    store
        .upsert_messages_with_sync_state(conversation_id, &synced, false, note_page)
        .is_ok()
}

async fn personal_resend(
    session: &session::Session,
    messages: &chatsvc::personal::PersonalMessages,
    store: &Store,
    record: &OutboxRecord,
    outgoing: &Outgoing,
    display_name: &str,
    claimed: &Claimed,
) -> Result<(), String> {
    let mut failure = String::new();
    let mut uploaded = Vec::new();
    for attempt_number in 0..=RETRY_BACKOFF.len() {
        if session.is_revoked() {
            return Err(String::new());
        }
        if let Some(delay) = attempt_number
            .checked_sub(1)
            .map(|index| RETRY_BACKOFF[index])
        {
            tokio::time::sleep(delay).await;
        }
        if session.is_revoked() {
            return Err(String::new());
        }
        match personal_attempt(
            session,
            messages,
            store,
            record,
            outgoing,
            &mut uploaded,
            display_name,
            claimed,
        )
        .await
        {
            Ok(_) => return Ok(()),
            Err(error) if is_permanent(&error) => return Err(short_error(&error)),
            Err(error) => failure = short_error(&error),
        }
    }
    Err(failure)
}

async fn personal_resend_record(
    session: &session::Session,
    messages: &chatsvc::personal::PersonalMessages,
    store: &store::Store,
    record: OutboxRecord,
    display_name: &str,
    claimed: &Claimed,
) {
    if session.is_revoked() {
        return;
    }
    let outcome = match outgoing_of(&record) {
        Some(outgoing) => {
            personal_resend(
                session,
                messages,
                store,
                &record,
                &outgoing,
                display_name,
                claimed,
            )
            .await
        }
        None => Err(app_base::ui_locale::tr("state.outbox.unreadable")),
    };
    match outcome {
        Ok(()) => store.delete_outbox(&record.id).ok(),
        // A withdrawn session must not fail a queued message; the next verified session resends it.
        Err(_) if session.is_revoked() => None,
        Err(error) => store.mark_outbox_failed(&record.id, &error).ok(),
    };
}

/// The store keeps `created_at` in whole milliseconds: a row saved later in the same millisecond
/// reads back before `now`. (Not a rowid cutoff: a retry keeps its rowid with a new `created_at`.)
fn resend_cutoff(now: DateTime<Utc>) -> DateTime<Utc> {
    now.trunc_subsecs(3)
}

/// A copied row is replayed only while compose does not still own it and the store still has it
/// as sending. Compose deletes the row after its own post succeeds.
fn replay_row(store: &Store, held: &Mutex<HashSet<String>>, id: &str) -> bool {
    let owned = held
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .contains(id);
    !owned && store.outbox_is_sending(id).unwrap_or(false)
}

/// The rows saved before `cutoff`, by conversation in first-seen order.
fn saved_before(
    records: Vec<OutboxRecord>,
    cutoff: DateTime<Utc>,
    released: &HashSet<String>,
) -> Vec<(String, Vec<OutboxRecord>)> {
    let mut by_conversation: Vec<(String, Vec<OutboxRecord>)> = Vec::new();
    let mut positions: HashMap<String, usize> = HashMap::new();
    for record in records
        .into_iter()
        .filter(|record| record.created_at < cutoff || released.contains(&record.id))
    {
        let position = *positions
            .entry(record.conversation_id.clone())
            .or_insert_with(|| {
                by_conversation.push((record.conversation_id.clone(), Vec::new()));
                by_conversation.len() - 1
            });
        by_conversation[position].1.push(record);
    }
    by_conversation
}

impl AppState {
    pub fn resend_outbox(&mut self, cx: &mut Context<Self>) {
        if self.mode.demo || self.mode.read_only || self.outbox_resending {
            return;
        }
        if let Some(engine) = self.engine.clone() {
            self.resend_outbox_via_engine(engine, cx);
            return;
        }
        if let Some(session) = self.personal_session.clone() {
            self.resend_outbox_via_personal(session, cx);
        }
    }

    /// Read off the UI thread, as sync holds the store at startup. A row saved after the cutoff
    /// belongs to a send that delivers it itself.
    fn resend_outbox_via_engine(&mut self, engine: Arc<Engine>, cx: &mut Context<Self>) {
        self.outbox_resending = true;
        let store = self.store.clone();
        let cutoff = resend_cutoff(Utc::now());
        let held = self.outbox_compose.clone();
        let released = std::mem::take(&mut self.outbox_replay_now);
        let (finished, finished_conversations) = tokio::sync::mpsc::unbounded_channel();
        runtime::handle().spawn(async move {
            let Ok(records) = store.sending_outbox() else {
                return;
            };
            for (conversation_id, records) in saved_before(records, cutoff, &released) {
                let (engine, store, held, finished) = (
                    engine.clone(),
                    store.clone(),
                    held.clone(),
                    finished.clone(),
                );
                runtime::handle().spawn(async move {
                    let claimed = Claimed::default();
                    for record in records {
                        let settled = if replay_row(&store, &held, &record.id) {
                            resend_record(&engine, record, &claimed).await
                        } else {
                            (conversation_id.clone(), None, None)
                        };
                        let _ = finished.send(settled);
                    }
                });
            }
        });
        self.watch_outbox_resend(finished_conversations, None, cx);
    }

    /// Personal path (ADR 0031): no Engine/SyncEngine, sends through the page-fetch session. Read
    /// off the UI thread with the same cutoff as the engine path.
    fn resend_outbox_via_personal(&mut self, session: session::Session, cx: &mut Context<Self>) {
        if !personal_queue_belongs_to_session(self) {
            return;
        }
        self.outbox_resending = true;
        let pass_session = session.clone();
        let store = self.store.clone();
        let cutoff = resend_cutoff(Utc::now());
        let held = self.outbox_compose.clone();
        let released = std::mem::take(&mut self.outbox_replay_now);
        let display_name = {
            let name = my_display_name(&store);
            // chatsvc still wants imdisplayname; sync may not have recorded it yet.
            if name.is_empty() {
                "Me".to_owned()
            } else {
                name
            }
        };
        let (finished, finished_conversations) = tokio::sync::mpsc::unbounded_channel();
        runtime::handle().spawn(async move {
            let Ok(records) = store.sending_outbox() else {
                return;
            };
            for (conversation_id, records) in saved_before(records, cutoff, &released) {
                let (session, store, held, display_name, finished) = (
                    session.clone(),
                    store.clone(),
                    held.clone(),
                    display_name.clone(),
                    finished.clone(),
                );
                // One task per chat, so a slow image holds up only its own chat.
                runtime::handle().spawn(async move {
                    let messages = chatsvc::personal::messages(&session);
                    let claimed = Claimed::default();
                    for record in records {
                        if replay_row(&store, &held, &record.id) {
                            personal_resend_record(
                                &session,
                                &messages,
                                &store,
                                record,
                                &display_name,
                                &claimed,
                            )
                            .await;
                        }
                        let _ = finished.send((conversation_id.clone(), None, None));
                    }
                });
            }
        });
        self.watch_outbox_resend(finished_conversations, Some(pass_session), cx);
    }

    /// Refreshes each conversation as its rows finish; the resend ends when every sender is done.
    /// A personal pass that skipped a withdrawn session starts again when a live successor is
    /// already connected: that successor's `PersonalSession` event arrived while this pass held
    /// `outbox_resending`.
    fn watch_outbox_resend(
        &self,
        mut finished_conversations: tokio::sync::mpsc::UnboundedReceiver<ResendUpdate>,
        withdrawn: Option<session::Session>,
        cx: &mut Context<Self>,
    ) {
        cx.spawn(async move |this, cx| {
            while let Some((conversation_id, posted, refused)) = finished_conversations.recv().await
            {
                this.update(cx, |state, cx| {
                    if let Some(error) = refused {
                        state.edit_access_refused(&error, cx);
                    }
                    state.outbox_update(conversation_id, posted, cx)
                })
                .ok();
            }
            this.update(cx, |state, cx| {
                state.outbox_resending = false;
                let successor = withdrawn.as_ref().is_some_and(session::Session::is_revoked)
                    && state
                        .personal_session
                        .as_ref()
                        .is_some_and(|session| !session.is_revoked());
                if successor || std::mem::take(&mut state.outbox_resend_again) {
                    state.resend_outbox(cx);
                }
            })
            .ok();
        })
        .detach();
    }

    /// For a message that just went out and still has its outbox row.
    pub fn give_sent_edit_access(&self, outbox_id: &str, cx: &mut Context<Self>) {
        let Ok(Some(chat)) = self.store.outbox_conversation(outbox_id) else {
            return;
        };
        let records = self
            .store
            .outbox_for_conversation(&chat)
            .unwrap_or_default();
        let files = (records.iter().find(|record| record.id == outbox_id))
            .and_then(outgoing_of)
            .map(|outgoing| outgoing.files_to_edit())
            .unwrap_or_default();
        self.give_edit_access(chat, files, cx);
    }

    /// Lets the people of a chat edit the files of a message that just went out.
    pub fn give_edit_access(
        &self,
        conversation_id: String,
        files: Vec<teams_core::UploadedFile>,
        cx: &mut Context<Self>,
    ) {
        let Some(engine) = self.engine.clone().filter(|_| !files.is_empty()) else {
            return;
        };
        let shared =
            runtime::spawn(async move { share_to_edit(&engine, &conversation_id, &files).await });
        cx.spawn(async move |this, cx| {
            if let Ok(Err(error)) = shared.await {
                this.update(cx, |state, cx| state.edit_access_refused(&error, cx))
                    .ok();
            }
        })
        .detach();
    }

    fn edit_access_refused(&mut self, error: &teams_core::Error, cx: &mut Context<Self>) {
        self.diagnostics
            .record(format!("outbox: edit access not given: {error}"));
        self.raise_notice(share_error_text(error), None, cx);
    }

    pub fn outbox_changed(&mut self, conversation_id: String, cx: &mut Context<Self>) {
        self.outbox_update(conversation_id, None, cx);
    }

    fn outbox_update(
        &mut self,
        conversation_id: String,
        posted: Option<ResentMessage>,
        cx: &mut Context<Self>,
    ) {
        self.refresh_local_previews(cx);
        cx.emit(AppEvent::Outbox {
            conversation_id,
            posted,
        });
    }

    /// Marks a row as owned by the compose send that is about to post it.
    pub fn begin_outbox_compose(&mut self, id: String) {
        self.outbox_compose
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .insert(id);
    }

    /// Compose settled. A row it left queued is replayed now, or when the current pass ends.
    pub fn end_outbox_compose(&mut self, id: &str, replay_queued: bool, cx: &mut Context<Self>) {
        self.outbox_compose
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .remove(id);
        if !replay_queued || !self.store.outbox_is_sending(id).unwrap_or(false) {
            return;
        }
        // The cutoff can land in the same stored millisecond as this row. Compose no longer
        // owns it, so this pass must still be allowed to take it.
        self.outbox_replay_now.insert(id.to_owned());
        if self.outbox_resending {
            self.outbox_resend_again = true;
        } else {
            self.resend_outbox(cx);
        }
    }
}

/// The personal cache belongs to the Microsoft account that queued its sends. A later handoff
/// can sign a different account into the same local slot; those rows stay until that account
/// is back.
fn personal_queue_belongs_to_session(state: &AppState) -> bool {
    let meta = |key: &str| state.store.meta(key).ok().flatten();
    let expected = crate::account_context::AccountContext::path(&state.account)
        .map(|path| crate::account_context::AccountContext::load(&path))
        .and_then(|context| context.personal_account);
    crate::personal_sync::personal_cache_belongs_to_session(
        meta(crate::personal_sync::PERSONAL_CACHE_ACCOUNT).as_deref(),
        meta(crate::personal_sync::PERSONAL_CACHE_USER).as_deref(),
        meta("me_user_id").as_deref(),
        expected.as_deref(),
        meta(crate::personal_sync::PERSONAL_CACHE_ACCOUNT_LIVE).as_deref(),
        meta(crate::personal_sync::PERSONAL_CACHE_USER_LIVE).as_deref(),
    )
}

#[cfg(test)]
mod tests {
    use chrono::TimeZone;
    use gpui_kit::{Image, ImageFormat};
    use teams_core::Draft;

    use super::*;
    use crate::outgoing::{InlineImage, OutgoingFile, OutgoingImage};

    fn message(sender: &str, second: u32, html: &str) -> MessageRecord {
        MessageRecord {
            message_id: format!("m{second}"),
            sender_id: Some(sender.to_owned()),
            created_at: Utc.with_ymd_and_hms(2026, 10, 6, 9, 0, second).unwrap(),
            body_html: html.to_owned(),
            ..MessageRecord::default()
        }
    }

    fn sent_at(second: u32) -> DateTime<Utc> {
        Utc.with_ymd_and_hms(2026, 10, 6, 9, 0, second).unwrap()
    }

    #[test]
    fn the_same_text_in_another_thread_is_another_message() {
        let reply = |root: Option<&str>| MessageRecord {
            reply_to_id: root.map(str::to_owned),
            ..message("me", 25, "<p>Yes</p>")
        };
        let sent_already = |in_thread: Option<&str>, wanted: Option<&str>| {
            let mut recent = vec![reply(in_thread)];
            keep_place(&mut recent, wanted);
            sent_with_same_text(&recent, "me", sent_at(30), "Yes", &Claimed::default()).is_some()
        };
        assert!(sent_already(Some("a"), Some("a")));
        assert!(sent_already(None, None));
        assert!(!sent_already(Some("b"), Some("a")));
        assert!(!sent_already(Some("a"), None));
        assert!(!sent_already(None, Some("a")));
    }

    #[test]
    fn a_reply_in_the_thread_alone_is_not_the_one_for_the_chat_too() {
        let reply = |id: &str| MessageRecord {
            message_id: id.to_owned(),
            ..message("me", 25, "<p>Yes</p>")
        };
        let mut recent = vec![reply("thread-only")];
        assert!(
            sent_with_same_text(&recent, "me", sent_at(30), "Yes", &Claimed::default()).is_some()
        );
        let shared = HashSet::from(["both".to_owned()]);
        keep_shared(&mut recent, &shared);
        assert!(
            sent_with_same_text(&recent, "me", sent_at(30), "Yes", &Claimed::default()).is_none()
        );
        recent = vec![reply("thread-only"), reply("both")];
        keep_shared(&mut recent, &shared);
        assert!(
            sent_with_same_text(&recent, "me", sent_at(30), "Yes", &Claimed::default()).is_some()
        );
    }

    fn sending(id: &str, conversation_id: &str, second: u32) -> OutboxRecord {
        OutboxRecord {
            id: id.to_owned(),
            conversation_id: conversation_id.to_owned(),
            target: OutboxTarget::Flat,
            thread_root_id: None,
            payload: String::new(),
            images: Vec::new(),
            state: OutboxState::Sending,
            last_error: None,
            created_at: sent_at(second),
        }
    }

    /// Two pasted images in the text "a ￼ b ￼", as a reply.
    fn reply_with_images() -> Outgoing {
        let image = |bytes: Vec<u8>| {
            OutgoingImage::Inline(InlineImage {
                name: "shot.png".to_owned(),
                image: Arc::new(Image::from_bytes(ImageFormat::Png, bytes)),
                dimensions: None,
                alt: None,
            })
        };
        Outgoing {
            draft: Draft::plain("a \u{FFFC} b \u{FFFC}"),
            subject: None,
            mentions: Vec::new(),
            replies: vec![ReplyPreview {
                message_id: "1".to_owned(),
                author: "Ada".to_owned(),
                excerpt: "earlier".to_owned(),
            }],
            edit: None,
            images: vec![image(vec![1]), image(vec![2])],
            files: Vec::new(),
            link_preview: None,
            importance: Default::default(),
            banner: None,
            share_in_main: false,
            limit_replies: false,
            cross_post_channels: Vec::new(),
            cards: Vec::new(),
        }
    }

    fn ams(id: &str) -> AmsImage {
        AmsImage {
            object_id: id.to_owned(),
            url: format!("https://ams.example/{id}"),
        }
    }

    #[test]
    fn a_personal_reply_carries_images_and_files_that_were_uploaded() {
        let mut outgoing = reply_with_images();
        assert!(ensure_personal_sendable(OutboxTarget::Flat, &outgoing).is_ok());
        assert!(ensure_personal_sendable(OutboxTarget::Thread, &outgoing).is_err());
        outgoing.files.push(OutgoingFile {
            name: "plan.pdf".to_owned(),
            size: 1,
            kind: teams_core::FileKind::Pdf,
            reference: teams_core::FileReference {
                attachment_id: "a".to_owned(),
                content_url: "https://example.test/plan.pdf".to_owned(),
                name: "plan.pdf".to_owned(),
            },
            uploaded: None,
            access: None,
        });
        assert!(ensure_personal_sendable(OutboxTarget::Flat, &outgoing).is_err());
        outgoing.files[0].uploaded = Some(uploaded_plan());
        assert!(ensure_personal_sendable(OutboxTarget::Flat, &outgoing).is_ok());
    }

    fn uploaded_plan() -> teams_core::UploadedFile {
        teams_core::UploadedFile {
            drive_id: "drive".into(),
            item_id: "ITEM!1".into(),
            name: "plan.pdf".into(),
            web_url: String::new(),
            web_dav_url: None,
            etag: String::new(),
            home_drive: false,
        }
    }

    #[tokio::test]
    async fn a_file_of_a_personal_account_goes_out_with_its_link() {
        const GUID: &str = "11111111-2222-3333-4444-555555555555";
        let site = "https://example.com/personal/0123456789abcdef";
        let url = format!("{site}/Documents/Microsoft Teams Chat Files/plan.pdf");
        let mut outgoing = reply_with_images();
        outgoing.images.clear();
        outgoing.replies.clear();
        outgoing.files.push(OutgoingFile {
            name: "plan.pdf".to_owned(),
            size: 1,
            kind: teams_core::FileKind::Pdf,
            reference: teams_core::FileReference {
                attachment_id: GUID.to_owned(),
                content_url: url.clone(),
                name: "plan.pdf".to_owned(),
            },
            uploaded: Some(uploaded_plan()),
            access: None,
        });
        let files = share_personal_files(&outgoing, |item_id| async move {
            assert_eq!(item_id, "ITEM!1");
            Ok(PersonalShareLink {
                url: "https://example.com/share".into(),
                id: Some("share-1".into()),
            })
        })
        .await
        .unwrap();
        assert_eq!(files[0]["itemid"], GUID);
        assert_eq!(files[0]["baseUrl"], site);
        assert_eq!(files[0]["fileType"], "pdf");
        assert_eq!(
            files[0]["fileInfo"],
            json!({
                "itemId": "ITEM!1",
                "fileUrl": url,
                "siteUrl": site,
                "serverRelativeUrl": "",
                "shareUrl": "https://example.com/share",
                "shareId": "share-1",
            })
        );

        let store = Store::open_in_memory().unwrap();
        let record = sending("a", "19:family@thread.v2", 30);
        let properties = personal_message_properties(&store, &record, &outgoing, "[]", &files);
        let html = String::new();
        let (_, _, attachments) =
            stored_personal_body("19:family@thread.v2", "1", sent_at(31), html, &properties);
        let mut sent = message("me", 31, "");
        sent.attachments_json = attachments;
        assert!(sent_files_match(&sent, &outgoing, None));
        let claimed = Claimed::default();
        assert!(files_already_sent(
            std::slice::from_ref(&sent),
            "me",
            &record,
            &outgoing,
            &claimed
        ));
        assert!(
            !files_already_sent(&[sent], "me", &record, &outgoing, &claimed),
            "one message stands for one send"
        );
    }

    #[tokio::test]
    async fn another_attempt_goes_on_after_the_images_already_uploaded() {
        let outgoing = reply_with_images();
        let mut uploaded = Vec::new();
        let first = personal_body_html(&outgoing, &mut uploaded, |image| async move {
            match image.bytes.as_slice() {
                [1] => Ok(ams("one")),
                _ => Err(teams_core::Error::Unsupported("offline")),
            }
        })
        .await;
        assert!(first.is_err());
        let (body, _) = personal_body_html(&outgoing, &mut uploaded, |image| async move {
            assert_eq!(image.bytes.as_slice(), [2], "the first image is up already");
            Ok(ams("two"))
        })
        .await
        .unwrap();
        assert!(!body.contains("hostedContents"));
        let (one, two) = (body.find("ams.example/one"), body.find("ams.example/two"));
        assert!(one.is_some() && one < two, "{body}");
        let store = Store::open_in_memory().unwrap();
        let html = with_personal_quote(&store, &sending("a", "a", 0), &outgoing, body.clone());
        assert!(html.ends_with(&body) && html.contains("earlier"));
    }

    #[tokio::test]
    async fn a_personal_mention_is_sent_and_kept_as_one() {
        let outgoing = Outgoing {
            draft: Draft::plain("hi @Ada Sample"),
            mentions: vec![teams_core::MentionInput::user("ada-live", "Ada Sample")],
            images: Vec::new(),
            replies: Vec::new(),
            ..reply_with_images()
        };
        let (html, mentions) = personal_body_html(&outgoing, &mut Vec::new(), |_| async move {
            Err(teams_core::Error::Unsupported("no image"))
        })
        .await
        .unwrap();
        let store = Store::open_in_memory().unwrap();
        let record = sending("a", "19:family@thread.v2", 0);
        let properties =
            personal_message_properties(&store, &record, &outgoing, &mentions, &json!([]));
        let sent = properties["mentions"].as_str().unwrap();
        assert!(sent.contains("\"mri\":\"8:live:ada-live\""), "{sent}");
        let (body, kept, _) =
            stored_personal_body("19:family@thread.v2", "1", sent_at(1), html, &properties);
        assert!(body.contains("<at id=\"0\">Ada Sample</at>"), "{body}");
        assert!(kept.contains("ada-live"), "{kept}");
    }

    #[test]
    fn resend_settles_under_the_rekeyed_conversation_on_success_and_failure() {
        let store = Store::open_in_memory().unwrap();
        let sent = sending("sent", "old", 1);
        let failed = sending("failed", "old", 2);
        let skipped = sending("skipped", "old", 3);
        store.put_outbox(&sent).unwrap();
        store.put_outbox(&failed).unwrap();
        store.put_outbox(&skipped).unwrap();
        store.rekey_chat("old", "new").unwrap();

        let posted = Delivered::Complete {
            message_id: Some("confirmed".into()),
        };
        let (chat, delivery) = settle_resend(&store, sent, Ok(Some(posted)));
        assert_eq!(chat, "new");
        let delivery = delivery.unwrap();
        assert_eq!(delivery.outbox_id, "sent");
        assert_eq!(delivery.message_id.as_deref(), Some("confirmed"));
        assert_eq!(
            settle_resend(&store, failed, Err("refused".into())),
            ("new".into(), None)
        );
        assert_eq!(
            settle_resend(&store, skipped, Ok(None)),
            ("new".into(), None)
        );
        let rows = store.outbox_for_conversation("new").unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].id, "failed");
        assert_eq!(rows[0].state, OutboxState::Failed);
    }

    #[test]
    fn a_compose_send_is_not_replayed_while_its_row_is_still_sending() {
        let store = Store::open_in_memory().unwrap();
        let row = sending("live", "c", 1);
        store.put_outbox(&row).unwrap();
        let held = Mutex::new(HashSet::from(["live".to_owned()]));
        assert!(!replay_row(&store, &held, "live"));
        held.lock().unwrap().clear();
        assert!(replay_row(&store, &held, "live"));
        store.delete_outbox("live").unwrap();
        assert!(!replay_row(&store, &held, "live"));
    }

    #[test]
    fn a_row_saved_in_the_millisecond_the_resend_starts_is_not_resent() {
        let now = sent_at(20) + chrono::Duration::nanoseconds(1_500_000);
        let cutoff = resend_cutoff(now);
        assert_eq!(cutoff, sent_at(20) + chrono::Duration::milliseconds(1));
        // Saved 100 ns after the start, read back from the store in whole milliseconds.
        let saved = now + chrono::Duration::nanoseconds(100);
        let mut row = sending("a1", "a", 0);
        row.created_at = DateTime::from_timestamp_millis(saved.timestamp_millis()).unwrap();
        assert!(saved_before(vec![row.clone()], cutoff, &HashSet::new()).is_empty());
        row.created_at = sent_at(20);
        assert_eq!(saved_before(vec![row], cutoff, &HashSet::new()).len(), 1);
    }

    #[test]
    fn a_resend_skips_rows_saved_at_or_after_its_start() {
        let records = vec![
            sending("a1", "a", 10),
            sending("b1", "b", 11),
            sending("a2", "a", 12),
            sending("a3", "a", 20),
            sending("b2", "b", 21),
        ];
        let ids = |groups: Vec<(String, Vec<OutboxRecord>)>| {
            groups
                .into_iter()
                .map(|(conversation, records)| {
                    let ids: Vec<String> = records.into_iter().map(|record| record.id).collect();
                    (conversation, ids)
                })
                .collect::<Vec<_>>()
        };
        assert_eq!(
            ids(saved_before(records, sent_at(20), &HashSet::new())),
            vec![
                ("a".to_owned(), vec!["a1".to_owned(), "a2".to_owned()]),
                ("b".to_owned(), vec!["b1".to_owned()]),
            ]
        );
        assert!(saved_before(vec![sending("c1", "c", 5)], sent_at(5), &HashSet::new()).is_empty());
        let released = HashSet::from(["c1".to_owned()]);
        assert_eq!(
            saved_before(vec![sending("c1", "c", 5)], sent_at(5), &released).len(),
            1
        );
    }

    #[test]
    fn interrupted_file_sends_match_the_attachment_and_thread_even_without_text() {
        let mut outgoing = reply_with_images();
        outgoing.draft = Draft::plain("");
        outgoing.images.clear();
        outgoing.replies.clear();
        outgoing.files.push(OutgoingFile {
            name: "report.pdf".into(),
            size: 10,
            kind: teams_core::FileKind::Pdf,
            reference: teams_core::FileReference {
                attachment_id: "guid-1".into(),
                content_url: "https://files.example/report.pdf".into(),
                name: "report.pdf".into(),
            },
            uploaded: None,
            access: None,
        });
        let mut sent = message("me", 31, "");
        sent.attachments_json = r#"[{"content_type":"reference","id":"GUID-1","url":"https://files.example/share","name":"report.pdf","text":null}]"#.into();
        assert!(sent_files_match(&sent, &outgoing, None));
        assert!(!sent_files_match(&sent, &outgoing, Some("other-thread")));
        sent.body_html = "Here".into();
        assert!(!sent_files_match(&sent, &outgoing, None));
        outgoing.draft = Draft::plain("Here");
        outgoing.files[0].reference.attachment_id = "other".into();
        assert!(!sent_files_match(&sent, &outgoing, None));
        outgoing.files[0].reference.content_url = "https://files.example/share".into();
        assert!(sent_files_match(&sent, &outgoing, None));
        outgoing.files.push(outgoing.files[0].clone());
        assert!(!sent_files_match(&sent, &outgoing, None));
    }

    #[test]
    fn an_own_message_with_the_same_text_after_the_send_is_a_duplicate() {
        let recent = [message("me", 31, "<p>Hello <at>Ada</at>!</p>")];
        assert!(
            sent_with_same_text(
                &recent,
                "me",
                sent_at(30),
                "Hello @Ada!",
                &Claimed::default()
            )
            .is_some()
        );
    }

    #[test]
    fn a_message_up_to_five_seconds_before_the_send_still_counts() {
        let recent = [message("me", 25, "<p>Hi</p>")];
        assert!(
            sent_with_same_text(&recent, "me", sent_at(30), "Hi", &Claimed::default()).is_some()
        );
        let recent = [message("me", 24, "<p>Hi</p>")];
        assert!(
            sent_with_same_text(&recent, "me", sent_at(30), "Hi", &Claimed::default()).is_none()
        );
    }

    #[test]
    fn other_senders_other_text_and_empty_text_are_no_duplicates() {
        let recent = [
            message("other", 31, "<p>Hi</p>"),
            message("me", 32, "<p>Bye</p>"),
        ];
        assert!(
            sent_with_same_text(&recent, "me", sent_at(30), "Hi", &Claimed::default()).is_none()
        );
        let image_only = [message("me", 31, "<img src=\"x\">")];
        assert!(
            sent_with_same_text(&image_only, "me", sent_at(30), "", &Claimed::default()).is_none()
        );
    }

    #[test]
    fn the_same_text_twice_is_two_messages_and_an_emoji_is_a_text() {
        let claimed = Claimed::default();
        let recent = [
            message("me", 31, "<p>ok</p>"),
            message("me", 32, "<p>👍</p>"),
        ];
        let sent = |text: &str| {
            let id = sent_with_same_text(&recent, "me", sent_at(30), text, &claimed)?;
            locked(&claimed).insert(id.clone());
            Some(id)
        };
        assert!(sent("ok").is_some());
        assert_eq!(sent("ok"), None);
        assert_eq!(sent("👎"), None);
        assert!(sent("👍").is_some());
    }

    #[test]
    fn deleted_messages_are_no_duplicates() {
        let mut deleted = message("me", 31, "<p>Hi</p>");
        deleted.deleted = true;
        assert!(
            sent_with_same_text(&[deleted], "me", sent_at(30), "Hi", &Claimed::default()).is_none()
        );
    }

    #[test]
    fn client_errors_fail_at_once_and_server_errors_retry() {
        let api = |status| {
            teams_core::Error::Graph(graph::Error::Session(session::Error::api(
                status,
                "https://graph.test",
                serde_json::json!({}),
            )))
        };
        assert!(is_permanent(&api(403)));
        assert!(is_permanent(&teams_core::Error::Graph(
            graph::Error::NotAMember
        )));
        assert!(is_permanent(&api(400)));
        assert!(!is_permanent(&api(429)));
        assert!(!is_permanent(&api(503)));
        assert!(!is_permanent(&teams_core::Error::Graph(
            graph::Error::Download("x".into())
        )));
    }
}
