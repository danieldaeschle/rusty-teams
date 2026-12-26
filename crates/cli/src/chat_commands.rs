use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use chatsvc::{EventKind, MessageEvent, Realtime, RealtimeEvent, StatusKind};
use chrono::{DateTime, Local, Utc};
use graph::Graph;
use store::MessageRecord;
use teams_core::{Draft, MessageExtras, SyncEngine};

use crate::BoxedResult;
use crate::cache_commands::open_store;
use crate::target::{Ambiguity, Target, all_targets, resolve};

/// A new message is often not fetchable yet when its notification arrives; the app waits the same way.
const ARRIVAL_RETRY_DELAYS: [Duration; 3] = [
    Duration::from_secs(1),
    Duration::from_secs(3),
    Duration::from_secs(8),
];

fn engine(graph: Graph, database: Option<PathBuf>) -> BoxedResult<SyncEngine> {
    Ok(SyncEngine::new(graph, open_store(database)?))
}

fn local_time(time: DateTime<Utc>) -> String {
    time.with_timezone(&Local)
        .format("%Y-%m-%d %H:%M")
        .to_string()
}

/// What a message without text carries, so images and files still show up.
fn non_text_summary(record: &MessageRecord) -> Option<String> {
    let mut parts = Vec::new();
    match teams_core::images(record).len() {
        0 => {}
        1 => parts.push("[image]".to_owned()),
        count => parts.push(format!("[{count} images]")),
    }
    for attachment in teams_core::attachments(record) {
        match attachment.name.filter(|name| !name.is_empty()) {
            Some(name) => parts.push(format!("[attachment: {name}]")),
            None => parts.push("[attachment]".to_owned()),
        }
    }
    (!parts.is_empty()).then(|| parts.join(" "))
}

/// A header line (time, sender, id) and the text indented below it.
/// `None` for deleted messages and for messages with nothing to show.
fn format_message(record: &MessageRecord, time: &str) -> Option<String> {
    if record.deleted {
        return None;
    }
    let text = teams_core::copy_text(record);
    let text = if text.is_empty() {
        non_text_summary(record)?
    } else {
        text
    };
    let sender = record.sender_name.as_deref().unwrap_or("?");
    let edited = if record.edited_at.is_some() {
        " (edited)"
    } else {
        ""
    };
    // Channel replies sit between the posts by time; name the post they answer.
    let reply = match &record.reply_to_id {
        Some(root_id) => format!(" (reply to {root_id})"),
        None => String::new(),
    };
    let mut lines = vec![format!(
        "[{time}] {sender}{edited}{reply}  {}",
        record.message_id
    )];
    lines.extend(text.lines().map(|line| format!("    {line}")));
    Some(lines.join("\n"))
}

pub async fn read(
    graph: Graph,
    database: Option<PathBuf>,
    chat: &str,
    limit: usize,
) -> BoxedResult<()> {
    let engine = engine(graph, database)?;
    let target = resolve(&engine, chat, Ambiguity::First).await?;
    engine.fetch_newer(&target.id).await?;
    let shown: Vec<String> = engine
        .open_conversation(&target.id)?
        .iter()
        .filter_map(|record| format_message(record, &local_time(record.created_at)))
        .collect();
    println!("== {} ==", target.title);
    for text in &shown[shown.len().saturating_sub(limit)..] {
        println!("{text}");
    }
    Ok(())
}

/// The composer's markdown, so the text is formatted as if typed in the app: bare URLs become links.
fn message_html(text: &str) -> String {
    Draft::from_markdown(text).to_html()
}

/// A channel takes a new post, a chat takes a message.
pub async fn send(
    graph: Graph,
    database: Option<PathBuf>,
    chat: &str,
    text: &str,
) -> BoxedResult<()> {
    if text.trim().is_empty() {
        return Err("the message is empty".into());
    }
    let engine = engine(graph, database)?;
    let target = resolve(&engine, chat, Ambiguity::Refuse).await?;
    let html = message_html(text);
    let extras = MessageExtras::default();
    let record = if target.is_channel {
        engine
            .post_to_channel_with_extras(&target.id, &html, None, &[], &extras)
            .await?
    } else {
        engine
            .send_message_with_extras(&target.id, &html, None, &[], &extras)
            .await?
    };
    println!("sent to {}: {}", target.title, record.message_id);
    Ok(())
}

/// A channel reply needs its post id, which only the cached record has.
async fn cached_message(
    engine: &SyncEngine,
    target: &Target,
    message_id: &str,
) -> BoxedResult<MessageRecord> {
    let lookup = || {
        engine
            .store()
            .messages_by_id(&target.id, &[message_id.to_owned()])
            .map(|mut found| found.remove(message_id))
    };
    if let Some(record) = lookup()? {
        return Ok(record);
    }
    engine.fetch_newer(&target.id).await?;
    lookup()?.ok_or_else(|| {
        format!(
            "message {message_id} is not among the cached messages of {}; only recent messages can be used",
            target.title
        )
        .into()
    })
}

pub async fn react(
    graph: Graph,
    database: Option<PathBuf>,
    chat: &str,
    message_id: &str,
    emoji: &str,
) -> BoxedResult<()> {
    let engine = engine(graph, database)?;
    let target = resolve(&engine, chat, Ambiguity::Refuse).await?;
    if target.is_channel {
        cached_message(&engine, &target, message_id).await?;
    }
    engine.set_reaction(&target.id, message_id, emoji).await?;
    println!("reacted {emoji} to {message_id} in {}", target.title);
    Ok(())
}

pub async fn delete(
    graph: Graph,
    database: Option<PathBuf>,
    chat: &str,
    message_id: &str,
) -> BoxedResult<()> {
    let engine = engine(graph, database)?;
    let target = resolve(&engine, chat, Ambiguity::Refuse).await?;
    let record = cached_message(&engine, &target, message_id).await?;
    // Owners can delete other people's channel posts; Teams offers Delete only on your own.
    // `SyncEngine::can_delete` needs a user id cached by an earlier sync, so ask for it here.
    let me = engine.remote().me().await?;
    if !teams_core::can_delete(&record, &me.id) {
        return Err(format!("message {message_id} is not yours or is already deleted").into());
    }
    engine.soft_delete_message(&target.id, message_id).await?;
    println!("deleted {message_id} in {}", target.title);
    Ok(())
}

/// Runs until Ctrl-C. Restarts the live connection when it ends, as the app does.
pub async fn watch(graph: Graph, database: Option<PathBuf>, chat: Option<&str>) -> BoxedResult<()> {
    let engine = Arc::new(engine(graph, database)?);
    let filter = match chat {
        Some(needle) => Some(resolve(&engine, needle, Ambiguity::First).await?),
        None => None,
    };
    match &filter {
        Some(target) => eprintln!("watching {} (Ctrl-C to stop)", target.title),
        None => eprintln!("watching all chats and channels (Ctrl-C to stop)"),
    }
    let mut backoff = RESTART_DELAY_MIN;
    loop {
        match Realtime::start(engine.remote().session()).await {
            Ok(mut realtime) => {
                backoff = RESTART_DELAY_MIN;
                while let Some(event) = realtime.recv().await {
                    handle_event(&engine, filter.as_ref(), event);
                }
                eprintln!("watch: live connection ended, restarting");
            }
            Err(error) => eprintln!("watch: could not connect ({error})"),
        }
        tokio::time::sleep(backoff).await;
        backoff = (backoff * 2).min(RESTART_DELAY_MAX);
    }
}

const RESTART_DELAY_MIN: Duration = Duration::from_secs(2);
const RESTART_DELAY_MAX: Duration = Duration::from_secs(30);

fn handle_event(engine: &Arc<SyncEngine>, filter: Option<&Target>, event: RealtimeEvent) {
    match event {
        RealtimeEvent::Message(event) => {
            let Some((conversation_id, message_id)) = arrival(&event, filter) else {
                return;
            };
            // Each arrival waits for its message on its own, so a slow one holds up no other.
            let engine = Arc::clone(engine);
            let with_title = filter.is_none();
            tokio::spawn(async move {
                if let Err(error) =
                    print_arrival(&engine, with_title, &conversation_id, &message_id).await
                {
                    eprintln!("watch: {error}");
                }
            });
        }
        // Like the app, no notice for MessageLoss: it also comes with every fresh connection.
        RealtimeEvent::Status(status)
            if matches!(status.kind, StatusKind::Disconnected | StatusKind::Error) =>
        {
            eprintln!("watch: {:?} {}", status.kind, status.detail);
        }
        _ => {}
    }
}

/// Only new messages in chats and channels are printed: edits, reactions and read
/// receipts name existing messages, and `48:` streams (notifications, call logs) are not chats.
fn arrival(event: &MessageEvent, filter: Option<&Target>) -> Option<(String, String)> {
    if event.kind != EventKind::NewMessage {
        return None;
    }
    let conversation_id = event.conversation_id.clone()?;
    let message_id = event.message_id.clone()?;
    if conversation_id.starts_with("48:") {
        return None;
    }
    if filter.is_some_and(|target| target.id != conversation_id) {
        return None;
    }
    Some((conversation_id, message_id))
}

async fn print_arrival(
    engine: &SyncEngine,
    with_title: bool,
    conversation_id: &str,
    message_id: &str,
) -> BoxedResult<()> {
    engine.fetch_newer(conversation_id).await?;
    engine
        .fetch_until_cached(conversation_id, message_id, &ARRIVAL_RETRY_DELAYS)
        .await?;
    let Some(record) = engine
        .store()
        .messages_by_id(conversation_id, &[message_id.to_owned()])?
        .remove(message_id)
    else {
        return Err(format!("message {message_id} in {conversation_id} did not arrive").into());
    };
    let Some(text) = format_message(&record, &local_time(record.created_at)) else {
        return Ok(());
    };
    // One print per arrival, so concurrent arrivals do not interleave.
    if with_title {
        let title = all_targets(&engine.sidebar()?)
            .into_iter()
            .find(|target| target.id == conversation_id)
            .map_or_else(|| conversation_id.to_owned(), |target| target.title);
        println!("-- {title} --\n{text}");
    } else {
        println!("{text}");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn message(body_html: &str) -> MessageRecord {
        MessageRecord {
            message_id: "1700000000000".to_owned(),
            sender_name: Some("Alex Example".to_owned()),
            body_html: body_html.to_owned(),
            ..MessageRecord::default()
        }
    }

    fn event(kind: EventKind, conversation_id: &str) -> MessageEvent {
        MessageEvent {
            resource_type: "NewMessage".to_owned(),
            kind,
            conversation_id: Some(conversation_id.to_owned()),
            message_id: Some("1700000000000".to_owned()),
            received_at: Utc::now(),
        }
    }

    fn target(id: &str) -> Target {
        Target {
            id: id.to_owned(),
            title: "Design review".to_owned(),
            is_channel: false,
        }
    }

    #[test]
    fn shows_sender_id_and_indented_text() {
        let text = format_message(&message("<p>Hello <b>there</b></p>"), "2026-01-02 09:30");
        assert_eq!(
            text.as_deref(),
            Some("[2026-01-02 09:30] Alex Example  1700000000000\n    Hello there")
        );
    }

    #[test]
    fn marks_edited_messages_and_replies() {
        let record = MessageRecord {
            edited_at: Some(Utc::now()),
            reply_to_id: Some("1600000000000".to_owned()),
            ..message("<p>fixed</p>")
        };
        let text = format_message(&record, "t").unwrap();
        assert!(
            text.starts_with("[t] Alex Example (edited) (reply to 1600000000000)"),
            "{text}"
        );
    }

    #[test]
    fn skips_deleted_messages() {
        let record = MessageRecord {
            deleted: true,
            ..message("<p>gone</p>")
        };
        assert_eq!(format_message(&record, "t"), None);
    }

    #[test]
    fn names_an_attachment_when_there_is_no_text() {
        let record = MessageRecord {
            attachments_json: r#"[{"name":"report.pdf"}]"#.to_owned(),
            ..message("")
        };
        let text = format_message(&record, "t").unwrap();
        assert!(text.ends_with("    [attachment: report.pdf]"), "{text}");
    }

    #[test]
    fn skips_a_message_with_nothing_to_show() {
        assert_eq!(format_message(&message(""), "t"), None);
    }

    #[test]
    fn bare_urls_are_sent_as_links() {
        let html = message_html("see https://example.com/page, and **this**");
        assert!(
            html.contains(r#"href="https://example.com/page""#),
            "{html}"
        );
        assert!(html.contains("this</"), "{html}");
        assert!(!html.contains("page,\""), "{html}");
    }

    #[test]
    fn watch_prints_only_new_messages() {
        let new = event(EventKind::NewMessage, "19:design");
        assert_eq!(
            arrival(&new, None),
            Some(("19:design".to_owned(), "1700000000000".to_owned()))
        );
        for kind in [EventKind::MessageUpdate, EventKind::ReadReceipt] {
            assert_eq!(arrival(&event(kind, "19:design"), None), None);
        }
        assert_eq!(
            arrival(&event(EventKind::NewMessage, "48:notifications"), None),
            None
        );
    }

    #[test]
    fn watch_keeps_to_the_chosen_chat() {
        let other = event(EventKind::NewMessage, "19:other");
        assert_eq!(arrival(&other, Some(&target("19:design"))), None);
        let same = event(EventKind::NewMessage, "19:design");
        assert!(arrival(&same, Some(&target("19:design"))).is_some());
    }
}
