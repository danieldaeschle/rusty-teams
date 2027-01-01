//! The answers Teams suggests for the latest message of a chat.
//! Teams web: worker inner~2 `eE`, `ChatSmartRepliesContainer` (chunk 408799).

use chrono::{DateTime, NaiveDateTime, Utc};
use serde_json::Value;

use crate::SuggestedReply;
use crate::engine::SyncEngine;
use crate::error::Result;
use crate::events::CoreEvent;
use crate::remote::Remote;

/// Cortana, in whose name the service suggests.
const SUGGESTER: &str = "28:30005246-e706-444f-ba61-8647ef09db75";
const SHOWN: usize = 3;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Suggestion {
    Reply(SuggestedReply),
    /// Teams offers to share a file, only in a 1:1 chat.
    ShareFile,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Made {
    suggestion: Suggestion,
    answers: String,
    at: Option<DateTime<Utc>>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SuggestedReplies(Vec<Made>);

fn moment(value: &Value) -> Option<DateTime<Utc>> {
    let text = value.as_str()?;
    let zoned = text.parse().ok();
    zoned.or_else(|| Some(text.parse::<NaiveDateTime>().ok()?.and_utc()))
}

fn filled(value: &Value) -> Option<&str> {
    value.as_str().filter(|text| !text.trim().is_empty())
}

fn made(action: &Value, activity: &Value) -> Option<Made> {
    let data = &action["channelData"];
    if data["id"].is_null() || data["utcTime"].is_null() {
        return None;
    }
    let suggestion = match data["type"].as_str() {
        None | Some("reply") => {
            let text = filled(&action["value"]).or_else(|| filled(&action["title"]))?;
            Suggestion::Reply(SuggestedReply {
                title: filled(&action["title"]).unwrap_or(text).to_owned(),
                text: text.to_owned(),
            })
        }
        Some("file_sharing") => Suggestion::ShareFile,
        _ => return None,
    };
    Some(Made {
        suggestion,
        answers: filled(&data["targetMessageId"])
            .or_else(|| filled(&activity["replyToId"]))?
            .to_owned(),
        at: moment(&data["utcTime"]),
    })
}

impl SuggestedReplies {
    /// Reads the text of the conversation's `quickReplyAugmentation`.
    pub fn parse(augmentation: &str) -> SuggestedReplies {
        let Ok(augmentation) = serde_json::from_str::<Value>(augmentation) else {
            return SuggestedReplies::default();
        };
        augmentation["suggestedActivities"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|activity| {
                activity["type"] == "suggestion" && activity["from"]["id"] == SUGGESTER
            })
            .filter_map(|activity| {
                let actions = activity["suggestedActions"]["actions"].as_array()?;
                let made: Vec<Made> = actions
                    .iter()
                    .filter_map(|action| made(action, activity))
                    .collect();
                Some((moment(&activity["timestamp"])?, made))
            })
            .filter(|(_, made)| !made.is_empty())
            .max_by_key(|(at, _)| *at)
            .map(|(_, made)| SuggestedReplies(made))
            .unwrap_or_default()
    }

    /// What answers `newest`, unless the message changed since.
    pub fn answering(
        &self,
        newest: &str,
        edited_at: Option<DateTime<Utc>>,
        one_on_one: bool,
    ) -> Vec<Suggestion> {
        let fitting: Vec<&Suggestion> = self
            .0
            .iter()
            .filter(|made| made.answers == newest)
            .filter(|made| edited_at.is_none_or(|edited| made.at.is_some_and(|at| edited < at)))
            .map(|made| &made.suggestion)
            .collect();
        let replies = fitting
            .iter()
            .filter(|suggestion| matches!(suggestion, Suggestion::Reply(_)));
        let file = one_on_one && fitting.contains(&&Suggestion::ShareFile);
        file.then_some(Suggestion::ShareFile)
            .into_iter()
            .chain(replies.map(|reply| (*reply).clone()))
            .take(SHOWN)
            .collect()
    }
}

impl<R: Remote> SyncEngine<R> {
    pub async fn suggested_replies(&self, chat_id: &str) -> Result<SuggestedReplies> {
        let augmentation = self.remote.suggested_replies(chat_id).await?;
        Ok(SuggestedReplies::parse(&augmentation.unwrap_or_default()))
    }

    pub fn handle_suggested_replies(&self, event: &chatsvc::SuggestedRepliesEvent) {
        let _ = self.events.send(CoreEvent::SuggestedReplies {
            conversation_id: event.conversation_id.clone(),
            replies: SuggestedReplies::parse(&event.augmentation),
        });
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn action(kind: &str, value: &str, target: &str) -> Value {
        json!({"type": "imBack", "title": value, "value": value, "channelData": {
            "id": "s1", "utcTime": "2026-12-31T10:00:05.000Z", "type": kind,
            "targetMessageId": target,
        }})
    }

    fn activity(at: &str, from: &str, actions: Vec<Value>) -> Value {
        json!({"type": "suggestion", "from": {"id": from, "name": "Cortana"}, "timestamp": at,
            "replyToId": "42", "suggestedActions": {"actions": actions}})
    }

    fn read(activities: Vec<Value>) -> SuggestedReplies {
        SuggestedReplies::parse(&json!({ "suggestedActivities": activities }).to_string())
    }

    fn titles(shown: &[Suggestion]) -> Vec<&str> {
        shown
            .iter()
            .map(|suggestion| match suggestion {
                Suggestion::Reply(reply) => reply.title.as_str(),
                Suggestion::ShareFile => "<file>",
            })
            .collect()
    }

    #[test]
    fn the_newest_suggestions_answer_the_newest_message_only() {
        let old = activity(
            "2026-12-31T09:00:00Z",
            SUGGESTER,
            vec![action("reply", "Old", "41")],
        );
        let new = activity(
            "2026-12-31T10:00:05Z",
            SUGGESTER,
            ["Yes", "No", "Maybe", "Later"]
                .map(|text| action("reply", text, "42"))
                .into(),
        );
        let replies = read(vec![new, old]);
        assert_eq!(
            titles(&replies.answering("42", None, false)),
            ["Yes", "No", "Maybe"]
        );
        assert!(replies.answering("43", None, false).is_empty());
        assert!(replies.answering("41", None, false).is_empty());
    }

    #[test]
    fn an_edit_after_the_suggestion_takes_it_away() {
        let replies = read(vec![activity(
            "2026-12-31T10:00:05Z",
            SUGGESTER,
            vec![action("reply", "Yes", "")],
        )]);
        let edited = |text: &str| replies.answering("42", Some(text.parse().unwrap()), true);
        assert_eq!(titles(&edited("2026-12-31T10:00:01Z")), ["Yes"]);
        assert!(edited("2026-12-31T10:00:09Z").is_empty());
    }

    #[test]
    fn a_file_is_offered_in_a_one_on_one_chat() {
        let replies = read(vec![activity(
            "2026-12-31T10:00:05Z",
            SUGGESTER,
            vec![
                action("reply", "On it", "42"),
                action("file_sharing", "", "42"),
                action("meeting", "Schedule", "42"),
            ],
        )]);
        assert_eq!(
            titles(&replies.answering("42", None, true)),
            ["<file>", "On it"]
        );
        assert_eq!(titles(&replies.answering("42", None, false)), ["On it"]);
    }

    #[test]
    fn suggestions_of_others_and_broken_text_count_as_none() {
        let foreign = activity(
            "2026-12-31T10:00:05Z",
            "28:somebody",
            vec![action("reply", "Yes", "42")],
        );
        assert_eq!(read(vec![foreign]), SuggestedReplies::default());
        for text in ["", "{}", "not json", "{\"suggestedActivities\":[]}"] {
            assert_eq!(SuggestedReplies::parse(text), SuggestedReplies::default());
        }
    }
}
