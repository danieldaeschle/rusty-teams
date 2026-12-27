//! Voice messages: a card with the length and the address of the recording.

use crate::stored::AttachmentInfo;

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
    fn a_recording_outside_the_media_store_is_not_loaded() {
        assert_eq!(
            note("https://evil.example/v1/objects/a/views/audio", "PT6S"),
            None
        );
        assert_eq!(voice_note("{}"), None);
        assert_eq!(voice_note("no json"), None);
    }
}
