//! What Teams shows beside the message of a bot: that AI wrote it, its sources, its sensitivity,
//! and that only the account can see it.
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::stored::AttachmentInfo;

pub const BOT_NOTES_TYPE: &str = "application/vnd.rusty-teams.bot-notes";
pub const CITATION_LINK_PREFIX: &str = "teams-citation:";
/// Teams shows this many.
const SHOWN_REPLIES: usize = 3;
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
    /// Buttons above the composer that send their text.
    #[serde(default)]
    pub replies: Vec<SuggestedReply>,
    /// The people who see them, by MRI. `None`: everybody.
    #[serde(default)]
    pub replies_for: Option<Vec<String>>,
    /// The bot asks whether its answer was good.
    #[serde(default)]
    pub feedback: Option<FeedbackForm>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum FeedbackForm {
    Teams,
    /// The bot sends a form of its own.
    Bot,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BotReaction {
    Like,
    Dislike,
}

impl BotReaction {
    pub(crate) fn name(self) -> &'static str {
        match self {
            BotReaction::Like => "like",
            BotReaction::Dislike => "dislike",
        }
    }
}

fn feedback_form(properties: &Value) -> Option<FeedbackForm> {
    let metadata = &properties["botMetadata"];
    let metadata = match metadata.as_str() {
        Some(text) => serde_json::from_str(text).unwrap_or_default(),
        None => metadata.clone(),
    };
    let kind = metadata["feedbackLoop"]["type"].as_str();
    match kind.map(str::to_ascii_lowercase).as_deref() {
        Some("custom") => Some(FeedbackForm::Bot),
        Some("default") => Some(FeedbackForm::Teams),
        _ => (properties["botFeedbackLoopEnabled"].as_bool() == Some(true))
            .then_some(FeedbackForm::Teams),
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SuggestedReply {
    pub title: String,
    pub text: String,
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
    /// The replies `user_id` may choose from.
    pub fn replies_of(&self, user_id: &str) -> &[SuggestedReply] {
        let shown = self.replies_for.as_ref().is_none_or(|people| {
            let mut ids = people
                .iter()
                .map(|mri| mri.rsplit(':').next().unwrap_or(mri));
            ids.any(|id| id == user_id)
        });
        if shown { &self.replies } else { &[] }
    }

    pub fn of_native(native: &Value) -> Option<BotNotes> {
        let properties = &native["properties"];
        let only_me = filled(&native["recipientId"])
            .or_else(|| filled(&native["recipientid"]))
            .is_some();
        let bot_account = native["from"]
            .as_str()
            .and_then(|from| from.rsplit('/').next())
            .is_some_and(|sender| sender.starts_with(BOT_CONTACT));
        let from_bot = bot_account || filled(&native["fromAgentIdentityBlueprintId"]).is_some();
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
            let suggested = &properties["suggestedActions"];
            let suggested = match suggested.as_str() {
                Some(text) => serde_json::from_str(text).unwrap_or_default(),
                None => suggested.clone(),
            };
            notes.replies = suggested["actions"]
                .as_array()
                .into_iter()
                .flatten()
                .filter(|action| {
                    let kind = action["type"].as_str();
                    kind.is_some_and(|kind| kind.eq_ignore_ascii_case("imBack"))
                })
                .filter_map(|action| {
                    let text = filled(&action["value"])?;
                    Some(SuggestedReply {
                        title: filled(&action["title"]).unwrap_or_else(|| text.clone()),
                        text,
                    })
                })
                .take(SHOWN_REPLIES)
                .collect();
            notes.replies_for = (suggested["to"].as_array())
                .filter(|_| !notes.replies.is_empty())
                .map(|people| people.iter().filter_map(filled).collect());
            notes.feedback = feedback_form(properties).filter(|_| bot_account);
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

    use super::{BotNotes, FeedbackForm, citation_of_link};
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
    fn a_bot_asks_for_feedback_with_its_own_form_or_the_one_of_teams() {
        let form = |from: &str, properties: Value| {
            let mut native = answer(from);
            native["properties"] = properties;
            BotNotes::of_native(&native).and_then(|notes| notes.feedback)
        };
        let own = json!({"botMetadata": "{\"feedbackLoop\":{\"type\":\"custom\"}}"});
        assert_eq!(form("28:helper", own.clone()), Some(FeedbackForm::Bot));
        assert_eq!(form("8:orgid:ann", own), None);
        let teams = json!({"botMetadata": "{\"feedbackLoop\":{\"type\":\"default\"}}"});
        assert_eq!(form("28:helper", teams), Some(FeedbackForm::Teams));
        let older = json!({"botFeedbackLoopEnabled": true});
        assert_eq!(form("28:helper", older), Some(FeedbackForm::Teams));
        assert_eq!(form("28:helper", json!({"botMetadata": "{"})), None);
        let mut agent = answer("8:orgid:agent");
        agent["fromAgentIdentityBlueprintId"] = json!("blueprint");
        agent["properties"]["botFeedbackLoopEnabled"] = json!(true);
        let notes = BotNotes::of_native(&agent).unwrap();
        assert!(notes.ai && notes.feedback.is_none());
    }

    #[test]
    fn suggested_replies_are_for_the_people_named() {
        let mut native = answer("28:helper");
        native["properties"] = json!({"suggestedActions": {
            "to": ["8:orgid:ann"],
            "actions": [
                {"type": "imBack", "title": "Yes", "value": "Yes, order it"},
                {"type": "Action.Submit", "title": "Later", "value": {}},
            ],
        }});
        let notes = BotNotes::of_native(&native).unwrap();
        assert_eq!(notes.replies_of("ann").len(), 1);
        assert_eq!(notes.replies_of("ann")[0].text, "Yes, order it");
        assert!(notes.replies_of("ben").is_empty());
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
