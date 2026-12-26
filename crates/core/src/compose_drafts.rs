use chatsvc::{ComposeDraft, DraftList, ScheduledDraft};
use scraper::node::Element;
use scraper::{ElementRef, Html};
use serde_json::Value;
use store::{MessageImportance, MessageRecord};

use crate::emoticon_tags::CUSTOM_ITEMTYPE;
use crate::engine::SyncEngine;
use crate::error::Result;
use crate::mapping::message_record;
use crate::mentions::{MentionInput, apply_mentions};
use crate::native::graph_message;
use crate::remote::Remote;
use crate::teams_quote::{TeamsQuote, chatsvc_mention_html, message_properties, teams_quote};

/// A draft as Teams stores it.
#[derive(Debug, Clone, PartialEq)]
pub struct ComposeContent {
    pub html: String,
    pub properties: Value,
}

/// `None` when a mention has no form Teams could read back.
pub fn compose_content(
    html: &str,
    mentions: &[MentionInput],
    importance: MessageImportance,
) -> Option<ComposeContent> {
    compose_content_with_quotes(html, mentions, importance, &[])
}

/// `compose_content` with optional quoted reply records prepended and stored in `qtdMsgs`.
pub fn compose_content_with_quotes(
    html: &str,
    mentions: &[MentionInput],
    importance: MessageImportance,
    quoted: &[MessageRecord],
) -> Option<ComposeContent> {
    let (html, mentions) = apply_mentions(html, mentions);
    let quotes: Vec<TeamsQuote> = quoted.iter().filter_map(teams_quote).collect();
    let properties = message_properties(
        &quotes,
        &mentions,
        importance.stored(),
        &Value::Array(Vec::new()),
    )?;
    let quote_html: String = quotes.iter().map(|quote| quote.html.as_str()).collect();
    Some(ComposeContent {
        html: format!("{quote_html}{}", chatsvc_mention_html(&html, &mentions)),
        properties,
    })
}

/// Maps a `ScheduledDraft` into a `MessageRecord` so mentions and markup are decoded like normal messages.
pub fn scheduled_draft_record(draft: &ScheduledDraft) -> Option<MessageRecord> {
    let native = serde_json::json!({
        "id": if draft.id.is_empty() { &draft.client_message_id } else { &draft.id },
        "messagetype": "RichText/Html",
        "content": draft.html,
        "originalarrivaltime": draft.send_at.to_rfc3339(),
        "properties": draft.properties,
    });
    let message = graph_message(&draft.inner_thread_id, &native)?;
    message_record(&draft.inner_thread_id, &message)
}

/// The draft as a message; `None` when it holds more than text and mentions (a picture, a file,
/// a card, a quote, a subject), which the local draft would lose.
pub fn compose_draft_record(draft: &ComposeDraft) -> Option<MessageRecord> {
    let message = graph_message(&draft.inner_thread_id, draft.message.as_ref()?)?;
    let record = message_record(&draft.inner_thread_id, &message)?;
    let plain = matches!(record.attachments_json.trim(), "" | "[]")
        && record.subject.as_deref().unwrap_or_default().is_empty()
        && !holds_picture(&record.body_html)
        && !record.body_html.contains("<attachment");
    plain.then_some(record)
}

/// An image a local draft cannot hold: it only takes the organization's own emoji.
fn holds_picture(html: &str) -> bool {
    html.contains("<img")
        && Html::parse_fragment(html)
            .root_element()
            .descendants()
            .filter_map(ElementRef::wrap)
            .any(|element| element.value().name() == "img" && !is_own_emoji(element.value()))
}

fn is_own_emoji(image: &Element) -> bool {
    let id = image.attr("itemid").and_then(chatsvc::custom_emoji);
    image.attr("itemtype") == Some(CUSTOM_ITEMTYPE) && id.is_some()
}

impl<R: Remote> SyncEngine<R> {
    pub async fn draft_list(&self) -> Result<DraftList> {
        let mut drafts = self.remote.draft_list().await?;
        drafts.scheduled.sort_by_key(|draft| draft.send_at);
        Ok(drafts)
    }

    pub async fn save_compose_draft(
        &self,
        inner_thread_id: &str,
        content: &ComposeContent,
        client_message_id: &str,
        draft_id: Option<&str>,
    ) -> Result<()> {
        let display_name = self.display_name().await?;
        self.remote
            .save_compose_draft(
                inner_thread_id,
                &content.html,
                &content.properties,
                &display_name,
                client_message_id,
                draft_id,
            )
            .await
    }

    pub async fn delete_compose_draft(&self, draft_id: &str) -> Result<()> {
        self.remote.cancel_scheduled(draft_id).await
    }

    pub fn handle_draft_event(&self, event: &chatsvc::MessageEvent) {
        if event.kind == chatsvc::EventKind::DraftsChanged {
            let _ = self.events.send(crate::events::CoreEvent::DraftsChanged);
        }
    }
}
