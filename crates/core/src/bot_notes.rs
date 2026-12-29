//! What Teams shows beside the message of a bot: that AI wrote it, its sources, its sensitivity,
//! and that only the account can see it.
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::stored::AttachmentInfo;

pub const BOT_NOTES_TYPE: &str = "application/vnd.rusty-teams.bot-notes";
pub const CITATION_LINK_PREFIX: &str = "teams-citation:";
const BOT_CONTACT: &str = "28:";

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct BotNotes {
    #[serde(default)]
    pub ai: bool,
    #[serde(default)]
    pub only_me: bool,
    #[serde(default)]
    pub sensitivity: Option<BotSensitivity>,
    #[serde(default)]
    pub citations: Vec<Citation>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BotSensitivity {
    pub title: String,
    pub description: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Citation {
    pub number: u32,
    pub title: String,
    pub excerpt: Option<String>,
    pub link: Option<String>,
}

fn filled(value: &Value) -> Option<String> {
    let text = value.as_str()?.trim();
    (!text.is_empty()).then(|| text.to_owned())
}

impl BotNotes {
    pub fn of_native(native: &Value) -> Option<BotNotes> {
        let properties = &native["properties"];
        let only_me = filled(&native["recipientId"])
            .or_else(|| filled(&native["recipientid"]))
            .is_some();
        let from_bot = native["from"]
            .as_str()
            .and_then(|from| from.rsplit('/').next())
            .is_some_and(|sender| sender.starts_with(BOT_CONTACT))
            || filled(&native["fromAgentIdentityBlueprintId"]).is_some();
        let mut notes = BotNotes {
            only_me,
            ..Default::default()
        };
        if from_bot {
            notes.ai = properties["botPoweredByAI"].as_bool() == Some(true);
            let label = &properties["botSensitivityLabel"];
            notes.sensitivity = filled(&label["title"]).map(|title| BotSensitivity {
                title,
                description: filled(&label["description"]),
            });
            let citations = properties["botCitations"].as_array();
            notes.citations = citations
                .into_iter()
                .flatten()
                .filter_map(|citation| {
                    Some(Citation {
                        number: citation["id"].as_u64()?.try_into().ok()?,
                        title: filled(&citation["title"])?,
                        excerpt: filled(&citation["excerpt"]),
                        link: filled(&citation["link"]),
                    })
                })
                .collect();
        }
        (notes != BotNotes::default()).then_some(notes)
    }

    /// Kept beside the attachments of the message, as Teams keeps the banner of an announcement.
    pub(crate) fn attachment(&self) -> Value {
        json!({
            "contentType": BOT_NOTES_TYPE,
            "content": serde_json::to_string(self).unwrap_or_default(),
        })
    }

    pub fn from_attachments(attachments: &[AttachmentInfo]) -> Option<BotNotes> {
        attachments
            .iter()
            .find(|attachment| attachment.content_type.as_deref() == Some(BOT_NOTES_TYPE))
            .and_then(|attachment| serde_json::from_str(attachment.content.as_deref()?).ok())
    }

    /// The link of the source `[number]` in the text of a message.
    pub(crate) fn citation_link(
        &self,
        conversation_id: &str,
        message_id: &str,
        text: &str,
    ) -> Option<String> {
        let number: u32 = text.strip_prefix('[')?.strip_suffix(']')?.parse().ok()?;
        self.citations
            .iter()
            .any(|citation| citation.number == number)
            .then(|| format!("{CITATION_LINK_PREFIX}{conversation_id}|{message_id}|{number}"))
    }
}

/// The conversation, message and number behind the link of a source.
pub fn citation_of_link(url: &str) -> Option<(&str, &str, u32)> {
    let mut parts = url.strip_prefix(CITATION_LINK_PREFIX)?.splitn(3, '|');
    let (conversation_id, message_id) = (parts.next()?, parts.next()?);
    Some((conversation_id, message_id, parts.next()?.parse().ok()?))
}

#[cfg(test)]
mod tests {
    use serde_json::{Value, json};

    use super::{BotNotes, citation_of_link};
    use crate::stored::attachments;

    fn answer(from: &str) -> Value {
        json!({
            "id": "1790000000000",
            "messagetype": "RichText/Html",
            "originalarrivaltime": "2026-12-01T10:00:00Z",
            "from": format!("https://teams.microsoft.com/api/chatsvc/v1/users/ME/contacts/{from}"),
            "imdisplayname": "Helper",
            "content": "<p>Two weeks <cite itemscope itemtype=\"http://schema.skype.com/Citation\">[1]</cite> <cite itemscope itemtype=\"http://schema.skype.com/Citation\">[7]</cite></p>",
            "properties": {
                "botPoweredByAI": true,
                "botSensitivityLabel": {"title": "Confidential", "description": "Only for staff"},
                "botCitations": [
                    {"id": 1, "title": "Handbook", "excerpt": "Two weeks", "link": "https://contoso.com/handbook"},
                    {"id": 2},
                ],
            },
        })
    }

    #[test]
    fn an_answer_of_a_bot_keeps_its_label_and_sources() {
        let message = crate::native::graph_message("19:a@thread.v2", &answer("28:helper")).unwrap();
        let record = crate::mapping::message_record("19:a@thread.v2", &message).unwrap();
        let notes = BotNotes::from_attachments(&attachments(&record)).unwrap();
        assert!(notes.ai && !notes.only_me);
        assert_eq!(notes.sensitivity.unwrap().title, "Confidential");
        assert_eq!(notes.citations.len(), 1);
        assert_eq!(notes.citations[0].title, "Handbook");
        let link = "teams-citation:19:a@thread.v2|1790000000000|1";
        assert!(
            record
                .body_html
                .contains(&format!("<a href=\"{link}\">[1]</a>"))
        );
        assert!(!record.body_html.contains("|7\""));
        assert_eq!(
            citation_of_link(link),
            Some(("19:a@thread.v2", "1790000000000", 1))
        );
    }

    #[test]
    fn a_person_cannot_label_a_message_as_ai() {
        assert_eq!(BotNotes::of_native(&answer("8:orgid:ann")), None);
    }

    #[test]
    fn a_message_for_one_person_says_so() {
        let mut native = answer("28:helper");
        native["properties"] = json!({});
        assert_eq!(BotNotes::of_native(&native), None);
        native["recipientId"] = json!("8:orgid:ann");
        assert!(BotNotes::of_native(&native).unwrap().only_me);
    }
}
