//! Voice messages: a card with the length and the address of the recording.

use chatsvc::ConversationRef;
use chrono::{DateTime, Utc};
use graph::MessageExtras;
use serde_json::{Value, json};
use store::MessageRecord;

use crate::engine::{Conversation, SyncEngine};
use crate::error::{Error, Result};
use crate::remote::Remote;
use crate::stored::AttachmentInfo;
use crate::teams_quote::message_properties;

pub const VOICE_CARD_TYPE: &str = "application/vnd.microsoft.card.audio";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VoiceNote {
    pub url: String,
    /// As the sender's app wrote it, zero when it did not.
    pub seconds: u32,
}

pub fn voice_notes(attachments: &[AttachmentInfo]) -> Vec<VoiceNote> {
    let cards = attachments.iter().filter(|attachment| {
        (attachment.content_type.as_deref())
            .is_some_and(|kind| kind.eq_ignore_ascii_case(VOICE_CARD_TYPE))
    });
    cards
        .filter_map(|card| voice_note(card.content.as_deref()?))
        .collect()
}

fn voice_note(content: &str) -> Option<VoiceNote> {
    let card: serde_json::Value = serde_json::from_str(content).ok()?;
    let url = card.pointer("/media/0/url")?.as_str()?;
    // Only the account's own media store gets the sign-in, so nothing else is loaded.
    chatsvc::is_ams_object_url(url).then(|| VoiceNote {
        url: url.to_owned(),
        seconds: (card["duration"].as_str())
            .and_then(iso_seconds)
            .unwrap_or_default(),
    })
}

/// `PT1M12.5S`, rounded down.
fn iso_seconds(text: &str) -> Option<u32> {
    let mut rest = text.strip_prefix("PT").filter(|rest| !rest.is_empty())?;
    let mut total = 0f64;
    while !rest.is_empty() {
        let end = rest.find(['H', 'M', 'S'])?;
        let value: f64 = rest[..end].parse().ok()?;
        total += value
            * match &rest[end..=end] {
                "H" => 3600.,
                "M" => 60.,
                _ => 1.,
            };
        rest = &rest[end + 1..];
    }
    (0. ..f64::from(u32::MAX))
        .contains(&total)
        .then_some(total as u32)
}

/// What Teams calls the file of a voice message.
pub const VOICE_FILE_NAME: &str = "voice_message.m4a";

/// The body and the card of a voice message: the body has only a mark for the place of the card.
pub struct VoicePost {
    pub html: String,
    /// The `cards` property, JSON in a string as Teams writes it.
    pub cards: String,
    card_id: String,
    content: String,
}

impl VoicePost {
    /// `card_id` only has to be new within the message.
    pub fn new(card_id: &str, url: &str, seconds: u32) -> VoicePost {
        let content = json!({"duration": format!("PT{seconds}S"), "media": [{"url": url}]});
        let card = json!({
            "cardClientId": card_id,
            "contentType": VOICE_CARD_TYPE,
            "content": content,
        });
        VoicePost {
            html: format!(
                r#"<p><span itemid="{card_id}" itemscope="" itemtype="http://schema.skype.com/InputExtension"></span></p>"#
            ),
            cards: json!([card]).to_string(),
            card_id: card_id.to_owned(),
            content: content.to_string(),
        }
    }

    /// The posted message as the cache keeps it.
    pub fn message(
        &self,
        message_id: &str,
        (user_id, display_name): (&str, &str),
    ) -> Option<graph::Message> {
        let created_at = (message_id.parse::<i64>().ok())
            .and_then(DateTime::from_timestamp_millis)
            .unwrap_or_else(Utc::now);
        serde_json::from_value(json!({
            "id": message_id,
            "messageType": "message",
            "createdDateTime": created_at.to_rfc3339(),
            "from": {"user": {"id": user_id, "displayName": display_name}},
            "body": {"contentType": "html", "content": self.html},
            "attachments": [{
                "id": self.card_id,
                "contentType": VOICE_CARD_TYPE,
                "content": self.content,
            }],
        }))
        .ok()
    }
}

impl<R: Remote> SyncEngine<R> {
    /// Chats only, as in Teams. A 1:1 chat that does not exist yet is made first.
    pub async fn send_voice_note(
        &self,
        conversation_id: &str,
        bytes: &[u8],
        seconds: u32,
    ) -> Result<MessageRecord> {
        if self.unconfirmed_chat(conversation_id)?
            && let Some(chat) = self.ensure_one_on_one_for_send(conversation_id).await?
        {
            // The recording is readable by the members of the chat, so the chat comes first.
            return self
                .post_voice_note(&chat.conversation_id, bytes, seconds)
                .await;
        }
        let sent = self.post_voice_note(conversation_id, bytes, seconds).await;
        let Err(error) = sent else {
            return sent;
        };
        let chat = self.recover_one_on_one(conversation_id, error).await?;
        self.post_voice_note(&chat.conversation_id, bytes, seconds)
            .await
    }

    async fn post_voice_note(
        &self,
        conversation_id: &str,
        bytes: &[u8],
        seconds: u32,
    ) -> Result<MessageRecord> {
        if !matches!(self.resolve(conversation_id).await?, Conversation::Chat) {
            return Err(Error::Unsupported("a voice message in a channel"));
        }
        self.ensure_display_name().await?;
        let me = self
            .me()
            .ok_or(Error::Unsupported("sending before sign-in"))?;
        let uploaded = self
            .remote
            .upload_ams_voice(conversation_id, bytes, VOICE_FILE_NAME)
            .await?;
        let post = VoicePost::new(&card_id(), &uploaded.url, seconds);
        let mut properties = message_properties(&[], &[], None, &json!([]))
            .ok_or(Error::Unsupported("a voice message"))?;
        properties["cards"] = Value::String(post.cards.clone());
        let message_id = self
            .remote
            .post_chatsvc_message(
                None,
                &ConversationRef::chat(conversation_id),
                &post.html,
                &me.display_name,
                &properties,
            )
            .await?;
        let message = post
            .message(&message_id, (&me.user_id, &me.display_name))
            .ok_or(Error::Unsupported("a send answer without a message shape"))?;
        self.cache_sent(
            conversation_id,
            &message,
            &post.html,
            &MessageExtras::default(),
        )
    }
}

pub fn card_id() -> String {
    format!("{:032x}", Utc::now().timestamp_nanos_opt().unwrap_or(1))
}

#[cfg(test)]
mod tests {
    use super::*;

    const URL: &str = "https://eu-api.asm.skype.com/v1/objects/0-weu-d1-example/views/audio";

    fn note(url: &str, duration: &str) -> Option<VoiceNote> {
        let card = serde_json::json!({"duration": duration, "media": [{"url": url}]});
        voice_note(&card.to_string())
    }

    #[test]
    fn a_voice_card_gives_the_recording_and_its_length() {
        for (duration, seconds) in [("PT6S", 6), ("PT1M12.5S", 72), ("PT1H", 3600), ("6", 0)] {
            let note = note(URL, duration).unwrap();
            assert_eq!((note.url.as_str(), note.seconds), (URL, seconds));
        }
    }

    #[test]
    fn a_sent_voice_message_reads_back_as_one() {
        let post = VoicePost::new("c1", URL, 7);
        assert!(post.html.contains(r#"itemid="c1""#));
        let cards: serde_json::Value = serde_json::from_str(&post.cards).unwrap();
        assert_eq!(cards[0]["cardClientId"], "c1");
        assert_eq!(cards[0]["content"]["duration"], "PT7S");
        let message = post.message("1700000000000", ("me", "Me")).unwrap();
        let record = crate::mapping::message_record("chat", &message).unwrap();
        let notes = voice_notes(&crate::stored::attachments(&record));
        let expected = VoiceNote {
            url: URL.to_owned(),
            seconds: 7,
        };
        assert_eq!(notes, [expected]);
        assert!(!crate::stored::can_edit(&record, "me"));
    }

    #[test]
    fn a_recording_outside_the_media_store_is_not_loaded() {
        assert_eq!(
            note("https://evil.example/v1/objects/a/views/audio", "PT6S"),
            None
        );
        assert_eq!(voice_note("{}"), None);
        assert_eq!(voice_note("no json"), None);
    }
}
