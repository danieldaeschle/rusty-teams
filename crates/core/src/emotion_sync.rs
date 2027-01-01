use std::collections::HashMap;

use chatsvc::{ConversationRef, EmotionReaction, MessageEmotions};
use chrono::{DateTime, Utc};
use futures_util::stream::{self, StreamExt};
use serde_json::{Map, Value, json};
use store::MessageRecord;

use crate::cross_post::{CROSS_POST_TYPE, CrossPostMark};
use crate::email_details::{EMAIL_DETAILS_TYPE, EmailDetails};
use crate::engine::{Conversation, SyncEngine};
use crate::mapping::attachment_info;
use crate::remote::Remote;
use crate::reply_limit::REPLY_LIMIT_TYPE;
use crate::stored::{AttachmentInfo, ReactionInfo, attachments, reactions};

const PAGE_MARGIN: usize = 20;
const MAX_PAGE_SIZE: usize = 200;
const MAX_GROUPS: usize = 10;
const MAX_IN_FLIGHT: usize = 3;
/// Replies stand between the posts of a channel, so one page may not reach the oldest post.
const MAX_POST_PAGES: usize = 3;

impl<R: Remote> SyncEngine<R> {
    /// Graph reports reactions without their skin tone; Teams reads the chat service
    /// `emotions`, so the records take theirs from there. Failures keep the Graph reactions.
    /// The posts of a channel also take from there what Graph does not tell.
    pub(crate) async fn apply_chat_emotions(
        &self,
        conversation_id: &str,
        records: &mut [MessageRecord],
    ) {
        let Ok(conversation) = self.resolve_stored(conversation_id) else {
            return;
        };
        let groups = emotion_groups(conversation_id, &conversation, records);
        let requests = groups
            .into_iter()
            .take(MAX_GROUPS)
            .filter_map(|(target, members)| {
                let newest = members
                    .iter()
                    .map(|index| &records[*index])
                    .max_by_key(|record| record.created_at)
                    .map(|record| record.message_id.clone())?;
                let page_size = (members.len() + PAGE_MARGIN).min(MAX_PAGE_SIZE);
                Some((target, newest, page_size))
            });
        let responses: Vec<_> = stream::iter(requests)
            .map(|(target, newest, page_size)| async move {
                self.remote
                    .message_emotions(&target, &newest, page_size)
                    .await
                    .unwrap_or_default()
            })
            .buffer_unordered(MAX_IN_FLIGHT)
            .collect()
            .await;
        let mut answers: HashMap<String, MessageEmotions> = (responses.into_iter().flatten())
            .map(|answer| (answer.message_id.clone(), answer))
            .collect();
        let is_channel = matches!(conversation, Conversation::Channel { .. });
        if is_channel {
            self.read_older_posts(conversation_id, records, &mut answers)
                .await;
            self.keep_post_marks(conversation_id, records, &answers);
        }
        for record in records.iter_mut().filter(|record| !record.deleted) {
            let Some(answer) = answers.get(&record.message_id) else {
                continue;
            };
            record.reactions_json = reactions_json(record, &answer.reactions);
            if is_channel && record.reply_to_id.is_none() {
                let marks = post_marks(&answer.post_properties);
                let marks = self.with_failed_channels(conversation_id, record, marks);
                set_post_marks(record, marks);
            }
        }
    }

    async fn read_older_posts(
        &self,
        channel_id: &str,
        records: &[MessageRecord],
        answers: &mut HashMap<String, MessageEmotions>,
    ) {
        for _ in 1..MAX_POST_PAGES {
            let posts = || (records.iter()).filter(|record| is_live_post(record));
            if !posts().any(|record| answers.contains_key(&record.message_id)) {
                return;
            }
            let Some(newest) = posts()
                .filter(|record| !answers.contains_key(&record.message_id))
                .max_by_key(|record| record.created_at)
            else {
                return;
            };
            let target = ConversationRef::channel_root(channel_id);
            let page = (self.remote)
                .message_emotions(&target, &newest.message_id, MAX_PAGE_SIZE)
                .await
                .unwrap_or_default();
            if !page
                .iter()
                .any(|answer| answer.message_id == newest.message_id)
            {
                return;
            }
            answers.extend((page.into_iter()).map(|answer| (answer.message_id.clone(), answer)));
        }
    }

    /// The service does not say which channels a post did not reach.
    fn with_failed_channels(
        &self,
        channel_id: &str,
        record: &MessageRecord,
        mut marks: Vec<AttachmentInfo>,
    ) -> Vec<AttachmentInfo> {
        let Some(mark) = CrossPostMark::from_attachments(&marks) else {
            return marks;
        };
        let id = &record.message_id;
        let stored = (self.store)
            .messages_by_id(channel_id, std::slice::from_ref(id))
            .unwrap_or_default();
        let Some(known) = (stored.get(id)).map(attachments) else {
            return marks;
        };
        let has_failed = CrossPostMark::from_attachments(&known)
            .is_some_and(|known| known.id == mark.id && !known.failed_channels.is_empty());
        if has_failed {
            let is_cross_post = |attachment: &AttachmentInfo| {
                attachment.content_type.as_deref() == Some(CROSS_POST_TYPE)
            };
            marks.retain(|mark| !is_cross_post(mark));
            marks.extend(known.into_iter().filter(is_cross_post));
        }
        marks
    }

    /// The author can still delete a post elsewhere that is already gone here.
    fn keep_failed_deletes(&self, channel_id: &str, records: &mut [MessageRecord]) {
        let ids: Vec<String> = (records.iter())
            .filter(|record| record.deleted && record.reply_to_id.is_none())
            .map(|record| record.message_id.clone())
            .collect();
        if ids.is_empty() {
            return;
        }
        let stored = (self.store.messages_by_id(channel_id, &ids)).unwrap_or_default();
        for record in records.iter_mut().filter(|record| record.deleted) {
            let Some(known) = stored.get(&record.message_id).map(attachments) else {
                continue;
            };
            if CrossPostMark::from_attachments(&known).is_some_and(|mark| mark.is_left_somewhere())
            {
                let marks = known.into_iter().filter(is_post_mark);
                set_post_marks(record, marks.collect());
            }
        }
    }

    /// A post the chat service did not answer for keeps what is stored about it.
    fn keep_post_marks(
        &self,
        channel_id: &str,
        records: &mut [MessageRecord],
        answers: &HashMap<String, MessageEmotions>,
    ) {
        self.keep_failed_deletes(channel_id, records);
        let unanswered = |record: &MessageRecord| {
            is_live_post(record) && !answers.contains_key(&record.message_id)
        };
        let ids: Vec<String> = (records.iter())
            .filter(|record| unanswered(record))
            .map(|record| record.message_id.clone())
            .collect();
        if ids.is_empty() {
            return;
        }
        let stored = (self.store.messages_by_id(channel_id, &ids)).unwrap_or_default();
        for record in records.iter_mut().filter(|record| unanswered(record)) {
            if let Some(known) = stored.get(&record.message_id) {
                let marks = attachments(known).into_iter().filter(is_post_mark);
                set_post_marks(record, marks.collect());
            }
        }
    }
}

fn is_live_post(record: &MessageRecord) -> bool {
    record.reply_to_id.is_none() && !record.deleted
}

fn is_post_mark(attachment: &AttachmentInfo) -> bool {
    matches!(
        attachment.content_type.as_deref(),
        Some(EMAIL_DETAILS_TYPE | REPLY_LIMIT_TYPE | CROSS_POST_TYPE)
    )
}

fn post_marks(properties: &Map<String, Value>) -> Vec<AttachmentInfo> {
    let native = json!({ "properties": properties });
    let email = EmailDetails::of_native(&native).map(|email| email.attachment());
    (email.into_iter())
        .chain(crate::reply_limit::attachment_of_native(&native))
        .chain(CrossPostMark::of_native(&native).map(|mark| mark.attachment()))
        .filter_map(|mark| serde_json::from_value(mark).ok())
        .map(|mark| attachment_info(&mark))
        .collect()
}

fn set_post_marks(record: &mut MessageRecord, marks: Vec<AttachmentInfo>) {
    let mut all = attachments(record);
    if marks.is_empty() && !all.iter().any(is_post_mark) {
        return;
    }
    all.retain(|attachment| !is_post_mark(attachment));
    all.extend(marks);
    if let Ok(json) = serde_json::to_string(&all) {
        record.attachments_json = json;
    }
}

fn emotion_groups(
    conversation_id: &str,
    conversation: &Conversation,
    records: &[MessageRecord],
) -> Vec<(ConversationRef, Vec<usize>)> {
    let live = (0..records.len()).filter(|index| !records[*index].deleted);
    match conversation {
        Conversation::Chat => vec![(ConversationRef::chat(conversation_id), live.collect())],
        Conversation::Channel { .. } => {
            let mut groups: Vec<(ConversationRef, Vec<usize>)> = Vec::new();
            let mut positions: HashMap<Option<String>, usize> = HashMap::new();
            for index in live {
                let root = records[index].reply_to_id.clone();
                let position = *positions.entry(root.clone()).or_insert_with(|| {
                    let target = match &root {
                        Some(root_id) => ConversationRef::channel_reply(conversation_id, root_id),
                        None => ConversationRef::channel_root(conversation_id),
                    };
                    groups.push((target, Vec::new()));
                    groups.len() - 1
                });
                groups[position].1.push(index);
            }
            groups
        }
    }
}

fn reactions_json(record: &MessageRecord, found: &[EmotionReaction]) -> String {
    let names: HashMap<Option<String>, Option<String>> = reactions(record)
        .into_iter()
        .map(|reaction| (reaction.user_id, reaction.user_name))
        .collect();
    let converted: Vec<ReactionInfo> = found
        .iter()
        .map(|reaction| ReactionInfo {
            reaction_type: chatsvc::reaction_glyph_for_key(&reaction.key)
                .unwrap_or_else(|| reaction.key.clone()),
            user_id: reaction.user_id.clone(),
            user_name: names.get(&reaction.user_id).cloned().flatten(),
            created_at: reaction
                .time_ms
                .and_then(DateTime::<Utc>::from_timestamp_millis),
        })
        .collect();
    serde_json::to_string(&converted).unwrap_or_else(|_| record.reactions_json.clone())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn record(id: &str, reply_to: Option<&str>) -> MessageRecord {
        MessageRecord {
            conversation_id: "19:c".into(),
            message_id: id.into(),
            reply_to_id: reply_to.map(str::to_owned),
            reactions_json:
                r#"[{"reaction_type":"👍","user_id":"aaa","user_name":"Lea","created_at":null}]"#
                    .into(),
            ..MessageRecord::default()
        }
    }

    #[test]
    fn chat_service_keys_replace_graph_reactions_and_keep_names() {
        let found = [EmotionReaction {
            key: "yes-tone2".into(),
            user_id: Some("aaa".into()),
            time_ms: Some(1_792_135_855_841),
        }];
        let json = reactions_json(&record("1", None), &found);
        let parsed: Vec<ReactionInfo> = serde_json::from_str(&json).unwrap();
        assert_eq!(parsed[0].reaction_type, "👍🏼");
        assert_eq!(parsed[0].user_name.as_deref(), Some("Lea"));
        assert!(parsed[0].created_at.is_some());
        assert_eq!(reactions_json(&record("1", None), &[]), "[]");
    }

    #[test]
    fn channel_messages_group_by_thread() {
        let records = [
            record("r1", None),
            record("a", Some("r1")),
            record("b", Some("r1")),
        ];
        let groups = emotion_groups(
            "19:c",
            &Conversation::Channel {
                team_id: "t".into(),
            },
            &records,
        );
        assert_eq!(groups.len(), 2);
        assert_eq!(groups[0].0, ConversationRef::channel_root("19:c"));
        assert_eq!(groups[1].0, ConversationRef::channel_reply("19:c", "r1"));
        assert_eq!(groups[1].1, vec![1, 2]);
    }
}
