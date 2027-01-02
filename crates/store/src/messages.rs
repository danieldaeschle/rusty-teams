use std::collections::{HashMap, HashSet, hash_map::Entry};

use chrono::{DateTime, Utc};
use rusqlite::{OptionalExtension, Row, TransactionBehavior, params, params_from_iter};

use crate::chat_history::cleared_until;
use crate::error::Result;
use crate::models::{
    MessageImportance, MessageRecord, MessageVersion, RecentScope, SavedRecording, SyncState,
    UNKNOWN_USER_NAME, resolved_name,
};
use crate::retention::{has_reply_after, retention_until, without_content};
use crate::search::index_message;
use crate::shared_replies::MARK_SHARED_REPLY;
use crate::store::Store;
use crate::sync_state::{read_sync_state, write_sync_state};
use crate::text::plain_text;
use crate::time::{from_millis, optional_from_millis, optional_to_millis, to_millis};

/// As in the index `messages_by_unnamed_sender`. Bots get their name from the bot lookup.
const UNNAMED_SENDER: &str = "sender_id IS NOT NULL AND sender_application_id IS NULL
    AND call_event_json IS NULL
    AND (sender_name IS NULL OR sender_name = '' OR substr(sender_name, 1, 6) = 'orgid:')";
/// Answered by the index `messages_by_unread` alone, without reading the messages.
const COUNT_MESSAGES_AFTER: &str = "SELECT COUNT(*) FROM messages
     WHERE conversation_id = ?1 AND deleted = 0 AND created_at > ?2
       AND call_event_json IS NULL
       AND (sender_id IS NULL OR sender_id != ?3)";
const MESSAGE_COLUMNS: &str = "conversation_id, message_id, reply_to_id, sender_id, sender_name, created_at, \
     edited_at, deleted, body_html, attachments_json, reactions_json, mentions_json, sender_application_id, links_json, subject, call_event_json, importance";

#[derive(Debug, Default)]
pub struct MessageChanges {
    pub added: Vec<MessageRecord>,
    pub updated: Vec<MessageRecord>,
    pub kept: HashSet<String>,
}

// Left alone, SQLite walks every message of the conversation for these three. The first names its
// index; the others have an open lower bound for `created_at`, because their index is optional and
// naming a missing one is an error.
const HAS_MESSAGE_FROM: &str = "SELECT EXISTS(
         SELECT 1 FROM messages INDEXED BY messages_by_sender_time
         WHERE conversation_id = ?1 AND sender_id = ?2 AND call_event_json IS NULL)";
const RECORDING_EVENTS: &str =
    "SELECT COUNT(*), MAX(created_at), SUM(length(call_event_json)) FROM messages
     WHERE conversation_id = ?1 AND created_at >= ?2 AND call_event_json IS NOT NULL
       AND json_valid(call_event_json)
       AND json_extract(call_event_json, '$.recording') IS NOT NULL";
const CALL_EVENTS_NAMING: &str = "SELECT call_event_json FROM messages
     WHERE conversation_id = ?1 AND created_at >= ?2 AND call_event_json IS NOT NULL
       AND instr(call_event_json, ?3) > 0";

impl Store {
    pub fn upsert_messages(&self, messages: &[MessageRecord]) -> Result<()> {
        self.upsert_message_changes(messages, false).map(|_| ())
    }

    /// Like [`Store::upsert_messages`] for an older page of a list ordered by last change: a row
    /// stored with a later edit, or deleted since, is newer than the copy on the older page and is
    /// kept. Returns the ids of the rows kept. The stored rows are read in the write transaction,
    /// so the comparison cannot miss a write made in between.
    pub fn upsert_older_messages(&self, messages: &[MessageRecord]) -> Result<HashSet<String>> {
        self.upsert_message_changes(messages, true)
            .map(|changes| changes.kept)
    }

    /// Upserts `messages` and updates `sync_state` for `conversation_id` in one SQLite write
    /// transaction so a failed cursor write rolls back the messages too. `prior_newest` and
    /// `prior_oldest` are read before inserting `messages`. Returns what `update_state` returns
    /// and the committed changes, as [`Store::upsert_message_changes`] gives them.
    pub fn upsert_messages_with_sync_state<T>(
        &self,
        conversation_id: &str,
        messages: &[MessageRecord],
        keep_newer: bool,
        update_state: impl FnOnce(&mut SyncState, Option<DateTime<Utc>>, Option<DateTime<Utc>>) -> T,
    ) -> Result<(T, MessageChanges)> {
        let plain_bodies: Vec<String> = messages
            .iter()
            .map(|message| {
                if message.deleted {
                    String::new()
                } else {
                    plain_text(&message.body_html)
                }
            })
            .collect();
        let mut connection = self.lock()?;
        let transaction = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let (prior_newest, prior_oldest): (Option<i64>, Option<i64>) = transaction.query_row(
            // Together in one SELECT they read the whole conversation.
            "SELECT (SELECT MAX(created_at) FROM messages WHERE conversation_id = ?1),
                    (SELECT MIN(created_at) FROM messages WHERE conversation_id = ?1)",
            [conversation_id],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )?;
        let prior_newest = optional_from_millis(prior_newest);
        let prior_oldest = optional_from_millis(prior_oldest);
        let mut changes = MessageChanges::default();
        let mut written: HashMap<(&str, &str), (bool, MessageRecord)> = HashMap::new();
        if !messages.is_empty() {
            upsert_messages_in_tx(
                &transaction,
                messages,
                &plain_bodies,
                keep_newer,
                &mut written,
                &mut changes.kept,
            )?;
        }
        let before = read_sync_state(&transaction, conversation_id)?;
        let mut state = before.clone().unwrap_or_default();
        let result = update_state(&mut state, prior_newest, prior_oldest);
        if before.as_ref() != Some(&state) {
            write_sync_state(&transaction, conversation_id, &state)?;
        }
        transaction.commit()?;
        for (_, (added, record)) in written {
            if added {
                changes.added.push(record);
            } else {
                changes.updated.push(record);
            }
        }
        Ok((result, changes))
    }

    /// The actual committed changes, including merged optional metadata. Unchanged rows
    /// produce no delta; each changed message is returned once in its final stored version.
    pub fn upsert_message_changes(
        &self,
        messages: &[MessageRecord],
        keep_newer: bool,
    ) -> Result<MessageChanges> {
        if messages.is_empty() {
            return Ok(MessageChanges::default());
        }
        // Extract plain text for FTS5 before taking the SQLite writer lock.
        let plain_bodies: Vec<String> = messages
            .iter()
            .map(|message| {
                if message.deleted {
                    String::new()
                } else {
                    plain_text(&message.body_html)
                }
            })
            .collect();
        let mut changes = MessageChanges::default();
        let mut written: HashMap<(&str, &str), (bool, MessageRecord)> = HashMap::new();
        let mut connection = self.lock()?;
        // Reserve the WAL writer before the first read so another connection cannot
        // commit a newer snapshot that would make our transaction fail on promotion.
        let transaction = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
        upsert_messages_in_tx(
            &transaction,
            messages,
            &plain_bodies,
            keep_newer,
            &mut written,
            &mut changes.kept,
        )?;
        transaction.commit()?;
        for (_, (added, record)) in written {
            if added {
                changes.added.push(record);
            } else {
                changes.updated.push(record);
            }
        }
        Ok(changes)
    }

    /// People who wrote in the conversation and whose messages carry no name.
    pub fn unnamed_senders(&self, conversation_id: &str) -> Result<Vec<String>> {
        let connection = self.read()?;
        let mut statement = connection.prepare_cached(&format!(
            "SELECT DISTINCT sender_id FROM messages WHERE conversation_id = ?1 AND {UNNAMED_SENDER}"
        ))?;
        let user_ids = statement.query_map([conversation_id], |row| row.get(0))?;
        Ok(user_ids.collect::<rusqlite::Result<_>>()?)
    }

    /// Writes the names of [`Store::unnamed_senders`]. Returns whether a message changed.
    pub fn name_senders(
        &self,
        conversation_id: &str,
        names: &HashMap<String, String>,
    ) -> Result<bool> {
        if names.is_empty() {
            return Ok(false);
        }
        let mut connection = self.lock()?;
        let transaction = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let mut changed = false;
        for (user_id, name) in names {
            let named: Vec<MessageRecord> = transaction
                .prepare_cached(&format!(
                    "UPDATE messages INDEXED BY messages_by_sender_time SET sender_name = ?3
                     WHERE conversation_id = ?1 AND sender_id = ?2 AND {UNNAMED_SENDER}
                     RETURNING {MESSAGE_COLUMNS}"
                ))?
                .query_map(params![conversation_id, user_id, name], message_from_row)?
                .collect::<rusqlite::Result<_>>()?;
            for record in named.iter().filter(|record| !record.deleted) {
                index_message(&transaction, record, &plain_text(&record.body_html))?;
            }
            changed |= !named.is_empty();
        }
        transaction.commit()?;
        Ok(changed)
    }

    pub fn clear_message_subject(&self, conversation_id: &str, message_id: &str) -> Result<()> {
        self.lock()?.execute(
            "UPDATE messages SET subject = NULL WHERE conversation_id = ?1 AND message_id = ?2",
            params![conversation_id, message_id],
        )?;
        Ok(())
    }

    pub fn set_message_links(
        &self,
        conversation_id: &str,
        message_id: &str,
        links_json: &str,
    ) -> Result<bool> {
        let connection = self.lock()?;
        let changed = connection.execute(
            "UPDATE messages SET links_json = ?3
             WHERE conversation_id = ?1 AND message_id = ?2 AND links_json <> ?3",
            params![conversation_id, message_id, links_json],
        )?;
        Ok(changed > 0)
    }

    /// Whether `user_id` wrote in the conversation, over the whole cached history.
    pub fn has_message_from(&self, conversation_id: &str, user_id: &str) -> Result<bool> {
        let connection = self.read()?;
        let mut statement = connection.prepare_cached(HAS_MESSAGE_FROM)?;
        Ok(statement.query_row(params![conversation_id, user_id], |row| row.get(0))?)
    }

    /// How many recording events of the conversation are cached, when the newest arrived, and
    /// the total size of their event data: it changes when a recording event arrives, and when
    /// Teams updates one in place (a recording that finishes moves from `initial` to `success`).
    pub fn recording_events(
        &self,
        conversation_id: &str,
    ) -> Result<(u64, Option<DateTime<Utc>>, u64)> {
        let connection = self.read()?;
        let (count, newest, size): (i64, Option<i64>, Option<i64>) = connection.query_row(
            RECORDING_EVENTS,
            params![conversation_id, i64::MIN],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )?;
        Ok((
            count.unsigned_abs(),
            newest.map(from_millis),
            size.unwrap_or_default().unsigned_abs(),
        ))
    }

    /// The cached "Recording is ready" events of the conversation that carry a recording link,
    /// newest first; with `window`, only those that arrived in it.
    pub fn saved_recordings(
        &self,
        conversation_id: &str,
        window: Option<(DateTime<Utc>, DateTime<Utc>)>,
    ) -> Result<Vec<SavedRecording>> {
        let (from, to) = window.map_or((i64::MIN, i64::MAX), |(from, to)| {
            (to_millis(from), to_millis(to))
        });
        self.query_saved_recordings(
            "created_at BETWEEN ?2 AND ?3",
            params![conversation_id, from, to],
        )
    }

    /// The cached "Recording is ready" event `message_id` of the conversation, if it is one.
    pub fn saved_recording(
        &self,
        conversation_id: &str,
        message_id: &str,
    ) -> Result<Option<SavedRecording>> {
        Ok(self
            .query_saved_recordings("message_id = ?2", params![conversation_id, message_id])?
            .into_iter()
            .next())
    }

    fn query_saved_recordings(
        &self,
        filter: &str,
        parameters: impl rusqlite::Params,
    ) -> Result<Vec<SavedRecording>> {
        let connection = self.read()?;
        let mut statement = connection.prepare_cached(&saved_recordings_sql(filter))?;
        let recordings = statement
            .query_map(parameters, |row| {
                Ok(SavedRecording {
                    message_id: row.get(0)?,
                    created_at: from_millis(row.get(1)?),
                    url: row.get(2)?,
                    name: row.get(3)?,
                    duration_seconds: row
                        .get::<_, Option<i64>>(4)?
                        .and_then(|seconds| u64::try_from(seconds).ok()),
                    began_at: row.get::<_, Option<i64>>(5)?.map(from_millis),
                    organizer_id: row.get(6)?,
                })
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(recordings)
    }

    /// The call events of the conversation that name `user_id`, over the whole cached history.
    pub fn call_events_naming(&self, conversation_id: &str, user_id: &str) -> Result<Vec<String>> {
        let connection = self.read()?;
        let mut statement = connection.prepare_cached(CALL_EVENTS_NAMING)?;
        let quoted = format!("\"{user_id}\"");
        let events = statement
            .query_map(params![conversation_id, i64::MIN, quoted], |row| row.get(0))?
            .collect::<rusqlite::Result<Vec<String>>>()?;
        Ok(events)
    }

    pub fn count_messages_after(
        &self,
        conversation_id: &str,
        after: Option<DateTime<Utc>>,
        not_from_user_id: &str,
    ) -> Result<usize> {
        let connection = self.read()?;
        let mut statement = connection.prepare_cached(COUNT_MESSAGES_AFTER)?;
        let count: i64 = statement.query_row(
            params![
                conversation_id,
                optional_to_millis(after).unwrap_or(i64::MIN),
                not_from_user_id
            ],
            |row| row.get(0),
        )?;
        Ok(count as usize)
    }

    /// Teams marks a chat in the list by the importance of its last message while it is unread and from someone else.
    pub fn unread_last_message_importance(
        &self,
        conversation_id: &str,
        after: Option<DateTime<Utc>>,
        not_from_user_id: &str,
    ) -> Result<MessageImportance> {
        let connection = self.read()?;
        let mut statement = connection.prepare_cached(
            "SELECT importance, sender_id, created_at FROM messages
             WHERE conversation_id = ?1 AND deleted = 0 AND call_event_json IS NULL
             ORDER BY created_at DESC, message_id DESC LIMIT 1",
        )?;
        let last: Option<(Option<String>, Option<String>, i64)> = statement
            .query_row(params![conversation_id], |row| {
                Ok((row.get(0)?, row.get(1)?, row.get(2)?))
            })
            .optional()?;
        let Some((importance, sender_id, created_at)) = last else {
            return Ok(MessageImportance::Normal);
        };
        let unread = created_at > optional_to_millis(after).unwrap_or(i64::MIN);
        let from_others = sender_id.as_deref() != Some(not_from_user_id);
        Ok(if unread && from_others {
            MessageImportance::from_stored(importance.as_deref())
        } else {
            MessageImportance::Normal
        })
    }

    pub fn first_message_after_from_others(
        &self,
        conversation_id: &str,
        after: Option<DateTime<Utc>>,
        not_from_user_id: &str,
    ) -> Result<Option<String>> {
        let connection = self.read()?;
        let mut statement = connection.prepare_cached(
            "SELECT message_id FROM messages
             WHERE conversation_id = ?1 AND deleted = 0 AND created_at > ?2
               AND call_event_json IS NULL
               AND (sender_id IS NULL OR sender_id != ?3)
             ORDER BY created_at ASC, message_id ASC LIMIT 1",
        )?;
        Ok(statement
            .query_row(
                params![
                    conversation_id,
                    optional_to_millis(after).unwrap_or(i64::MIN),
                    not_from_user_id
                ],
                |row| row.get(0),
            )
            .optional()?)
    }

    /// Oldest-first page of the `limit` newest messages strictly older than `before` (all when `None`).
    pub fn messages(
        &self,
        conversation_id: &str,
        before: Option<DateTime<Utc>>,
        limit: usize,
    ) -> Result<Vec<MessageRecord>> {
        let connection = self.read()?;
        let mut messages = match before {
            Some(before) => {
                let mut statement = connection.prepare_cached(&format!(
                    "SELECT {MESSAGE_COLUMNS} FROM messages
                     WHERE conversation_id = ?1 AND created_at < ?2
                     ORDER BY created_at DESC, message_id DESC LIMIT ?3"
                ))?;
                statement
                    .query_map(
                        params![conversation_id, to_millis(before), limit as i64],
                        message_from_row,
                    )?
                    .collect::<rusqlite::Result<Vec<_>>>()?
            }
            None => {
                let mut statement = connection.prepare_cached(&format!(
                    "SELECT {MESSAGE_COLUMNS} FROM messages
                     WHERE conversation_id = ?1
                     ORDER BY created_at DESC, message_id DESC LIMIT ?2"
                ))?;
                statement
                    .query_map(params![conversation_id, limit as i64], message_from_row)?
                    .collect::<rusqlite::Result<Vec<_>>>()?
            }
        };
        messages.reverse();
        Ok(messages)
    }

    /// How many messages the newest page needs to reach back to `message_id`, itself included.
    /// 0 when it is not stored or takes more than `limit`.
    pub fn messages_back_to(
        &self,
        conversation_id: &str,
        message_id: &str,
        limit: usize,
    ) -> Result<usize> {
        let connection = self.read()?;
        let count: i64 = connection
            .prepare_cached(
                "SELECT COUNT(*) FROM (
                     SELECT 1 FROM messages
                     WHERE conversation_id = ?1 AND (created_at, message_id) >= (
                         SELECT created_at, message_id FROM messages
                         WHERE conversation_id = ?1 AND message_id = ?2
                     ) LIMIT ?3
                 )",
            )?
            .query_row(
                params![conversation_id, message_id, limit as i64 + 1],
                |row| row.get(0),
            )?;
        let count = count as usize;
        Ok(if count > limit { 0 } else { count })
    }

    pub fn message(
        &self,
        conversation_id: &str,
        message_id: &str,
    ) -> Result<Option<MessageRecord>> {
        let connection = self.read()?;
        let mut statement = connection.prepare_cached(&format!(
            "SELECT {MESSAGE_COLUMNS} FROM messages WHERE conversation_id = ?1 AND message_id = ?2"
        ))?;
        Ok(statement
            .query_row([conversation_id, message_id], message_from_row)
            .optional()?)
    }

    pub fn messages_between(
        &self,
        conversation_id: &str,
        from: DateTime<Utc>,
        to: DateTime<Utc>,
    ) -> Result<Vec<MessageRecord>> {
        let connection = self.read()?;
        let mut statement = connection.prepare_cached(&format!(
            "SELECT {MESSAGE_COLUMNS} FROM messages
             WHERE conversation_id = ?1 AND created_at >= ?2 AND created_at <= ?3
             ORDER BY created_at ASC, message_id ASC"
        ))?;
        let messages = statement
            .query_map(
                params![conversation_id, to_millis(from), to_millis(to)],
                message_from_row,
            )?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(messages)
    }

    pub fn newest_message_at(&self, conversation_id: &str) -> Result<Option<DateTime<Utc>>> {
        let connection = self.read()?;
        let newest = connection
            .prepare_cached("SELECT MAX(created_at) FROM messages WHERE conversation_id = ?1")?
            .query_row([conversation_id], |row| row.get(0))?;
        Ok(optional_from_millis(newest))
    }

    pub fn newest_message_at_from(
        &self,
        conversation_id: &str,
        user_id: &str,
    ) -> Result<Option<DateTime<Utc>>> {
        let connection = self.read()?;
        let newest = connection
            .prepare_cached(
                "SELECT MAX(created_at) FROM messages
                 WHERE conversation_id = ?1 AND sender_id = ?2 AND call_event_json IS NULL",
            )?
            .query_row([conversation_id, user_id], |row| row.get(0))?;
        Ok(optional_from_millis(newest))
    }

    /// Oldest-first page of the `limit` oldest messages strictly newer than `after`.
    pub fn messages_after(
        &self,
        conversation_id: &str,
        after: DateTime<Utc>,
        limit: usize,
    ) -> Result<Vec<MessageRecord>> {
        let connection = self.read()?;
        let mut statement = connection.prepare_cached(&format!(
            "SELECT {MESSAGE_COLUMNS} FROM messages
             WHERE conversation_id = ?1 AND created_at > ?2
             ORDER BY created_at ASC, message_id ASC LIMIT ?3"
        ))?;
        let messages = statement
            .query_map(
                params![conversation_id, to_millis(after), limit as i64],
                message_from_row,
            )?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(messages)
    }

    pub fn message_in_thread(
        &self,
        conversation_id: &str,
        root_id: &str,
        message_id: &str,
    ) -> Result<bool> {
        let connection = self.read()?;
        let mut statement = connection.prepare_cached(
            "SELECT EXISTS (SELECT 1 FROM messages WHERE conversation_id = ?1
             AND message_id = ?2 AND COALESCE(reply_to_id, message_id) = ?3)",
        )?;
        Ok(
            statement.query_row(params![conversation_id, message_id, root_id], |row| {
                row.get(0)
            })?,
        )
    }

    /// Oldest-first root and replies of one channel thread.
    pub fn thread_messages(
        &self,
        conversation_id: &str,
        root_id: &str,
    ) -> Result<Vec<MessageRecord>> {
        let connection = self.read()?;
        let mut statement = connection.prepare_cached(&format!(
            "SELECT {MESSAGE_COLUMNS} FROM messages
             WHERE conversation_id = ?1 AND message_id = ?2
             UNION ALL
             SELECT {MESSAGE_COLUMNS} FROM messages
             WHERE conversation_id = ?1 AND reply_to_id = ?2 AND message_id != ?2
             ORDER BY created_at ASC, message_id ASC"
        ))?;
        let messages = statement
            .query_map(params![conversation_id, root_id], message_from_row)?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(messages)
    }

    /// A post and its newest `replies`, oldest first.
    pub fn latest_thread_messages(
        &self,
        conversation_id: &str,
        root_id: &str,
        replies: usize,
    ) -> Result<Vec<MessageRecord>> {
        let connection = self.read()?;
        let mut statement = connection.prepare_cached(&format!(
            "SELECT {MESSAGE_COLUMNS} FROM messages
             WHERE conversation_id = ?1 AND message_id = ?2
             UNION ALL
             SELECT * FROM (
                 SELECT {MESSAGE_COLUMNS} FROM messages
                 WHERE conversation_id = ?1 AND reply_to_id = ?2 AND message_id != ?2
                 ORDER BY created_at DESC, message_id DESC LIMIT ?3
             )
             ORDER BY created_at ASC, message_id ASC"
        ))?;
        let limit = i64::try_from(replies).unwrap_or(i64::MAX);
        let messages = statement
            .query_map(params![conversation_id, root_id, limit], message_from_row)?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(messages)
    }

    /// The notices of the calls in a thread, such as the one that a meeting ended.
    pub fn thread_call_notices(
        &self,
        conversation_id: &str,
        root_id: &str,
    ) -> Result<Vec<MessageRecord>> {
        let connection = self.read()?;
        let mut statement = connection.prepare_cached(&format!(
            "SELECT {MESSAGE_COLUMNS} FROM messages
             WHERE conversation_id = ?1 AND reply_to_id = ?2 AND message_id != ?2
               AND call_event_json IS NOT NULL
             ORDER BY created_at ASC, message_id ASC"
        ))?;
        let notices = statement
            .query_map(params![conversation_id, root_id], message_from_row)?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(notices)
    }

    /// The replies people wrote to a post, without the deleted ones.
    pub fn reply_count(&self, conversation_id: &str, root_id: &str) -> Result<usize> {
        let connection = self.read()?;
        let mut statement = connection.prepare_cached(
            "SELECT COUNT(*) FROM messages
             WHERE conversation_id = ?1 AND reply_to_id = ?2 AND message_id != ?2
               AND deleted = 0 AND call_event_json IS NULL",
        )?;
        let count: i64 =
            statement.query_row(params![conversation_id, root_id], |row| row.get(0))?;
        Ok(usize::try_from(count).unwrap_or_default())
    }

    /// Deleted messages that have replies, which keep the way into their thread.
    pub fn answered_deletes(
        &self,
        conversation_id: &str,
        messages: &[MessageRecord],
    ) -> Result<HashSet<String>> {
        let connection = self.read()?;
        let mut statement = connection.prepare_cached(
            "SELECT EXISTS (SELECT 1 FROM messages
             WHERE conversation_id = ?1 AND reply_to_id = ?2 AND reply_to_id IS NOT NULL
               AND message_id != ?2 AND deleted = 0)",
        )?;
        let mut answered = HashSet::new();
        for message in messages.iter().filter(|message| message.deleted) {
            if statement.query_row(params![conversation_id, message.message_id], |row| {
                row.get(0)
            })? {
                answered.insert(message.message_id.clone());
            }
        }
        Ok(answered)
    }

    pub fn recent_messages(
        &self,
        scopes: &[RecentScope],
        before: Option<(DateTime<Utc>, &str, &str)>,
        limit: usize,
    ) -> Result<Vec<MessageRecord>> {
        let scope_json = serde_json::to_string(
            &scopes
                .iter()
                .map(|scope| {
                    serde_json::json!({
                        "conversation_id": scope.conversation_id,
                        "after": to_millis(scope.after),
                    })
                })
                .collect::<Vec<_>>(),
        )
        .unwrap_or_else(|_| "[]".to_owned());
        let (before_time, before_message_id, before_conversation_id) = match before {
            Some((time, message_id, conversation_id)) => (
                Some(to_millis(time)),
                Some(message_id),
                Some(conversation_id),
            ),
            None => (None, None, None),
        };
        let connection = self.read()?;
        let mut statement = connection.prepare_cached(&format!(
            "SELECT {MESSAGE_COLUMNS} FROM messages
             JOIN json_each(?1) AS scope
               ON messages.conversation_id = json_extract(scope.value, '$.conversation_id')
             WHERE deleted = 0 AND created_at > json_extract(scope.value, '$.after')
               AND (?2 IS NULL OR (created_at, message_id, messages.conversation_id) < (?2, ?3, ?4))
             ORDER BY created_at DESC, message_id DESC, messages.conversation_id DESC LIMIT ?5"
        ))?;
        let messages = statement
            .query_map(
                params![
                    scope_json,
                    before_time,
                    before_message_id,
                    before_conversation_id,
                    limit as i64
                ],
                message_from_row,
            )?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(messages)
    }

    pub fn messages_with_attachment_type(
        &self,
        conversation_id: &str,
        content_type: &str,
    ) -> Result<Vec<MessageRecord>> {
        let connection = self.read()?;
        let mut statement = connection.prepare_cached(&format!(
            "SELECT {MESSAGE_COLUMNS} FROM messages
             WHERE conversation_id = ?1 AND instr(attachments_json, ?2) > 0"
        ))?;
        let needle = format!("\"content_type\":\"{content_type}\"");
        let messages = statement
            .query_map(params![conversation_id, needle], message_from_row)?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(messages)
    }

    /// Chats, newest first, holding an attachment of `content_type` without content that is not marked unavailable.
    pub fn conversations_with_stale_attachments(&self, content_type: &str) -> Result<Vec<String>> {
        let connection = self.read()?;
        let mut statement = connection.prepare_cached(
            "SELECT chats.id FROM chats
             WHERE EXISTS (
                SELECT 1 FROM messages, json_each(messages.attachments_json) AS attachment
                WHERE messages.conversation_id = chats.id
                  AND instr(messages.attachments_json, ?1) > 0
                  AND json_extract(attachment.value, '$.content_type') = ?2
                  AND json_extract(attachment.value, '$.content') IS NULL
                  AND NOT coalesce(json_extract(attachment.value, '$.unavailable'), 0)
             )
             ORDER BY chats.last_message_at DESC",
        )?;
        let needle = format!("\"content_type\":\"{content_type}\"");
        let conversation_ids = statement
            .query_map(params![needle, content_type], |row| row.get(0))?
            .collect::<rusqlite::Result<Vec<String>>>()?;
        Ok(conversation_ids)
    }

    pub fn messages_by_id(
        &self,
        conversation_id: &str,
        message_ids: &[String],
    ) -> Result<HashMap<String, MessageRecord>> {
        let connection = self.read()?;
        let mut statement = connection.prepare_cached(&format!(
            "SELECT {MESSAGE_COLUMNS} FROM messages
             WHERE conversation_id = ?1 AND message_id IN (SELECT value FROM json_each(?2))"
        ))?;
        let ids = serde_json::to_string(message_ids).unwrap_or_else(|_| "[]".to_owned());
        let rows = statement.query_map(
            params_from_iter([conversation_id, ids.as_str()]),
            message_from_row,
        )?;
        let mut found = HashMap::new();
        for row in rows {
            let message = row?;
            found.insert(message.message_id.clone(), message);
        }
        Ok(found)
    }

    /// Newest first: the lines about people, names and pins. Calls are not among them.
    pub fn system_messages(
        &self,
        conversation_id: &str,
        limit: usize,
    ) -> Result<Vec<MessageRecord>> {
        let connection = self.read()?;
        let mut statement = connection.prepare_cached(&format!(
            "SELECT {MESSAGE_COLUMNS} FROM messages
             WHERE conversation_id = ?1 AND deleted = 0 AND call_event_json IS NOT NULL
               AND json_valid(call_event_json)
               AND json_extract(call_event_json, '$.roster.change') IS NOT NULL
             ORDER BY created_at DESC, message_id DESC LIMIT ?2"
        ))?;
        let rows = statement.query_map(params![conversation_id, limit as i64], message_from_row)?;
        rows.collect::<rusqlite::Result<_>>().map_err(Into::into)
    }

    /// Newest first: (message_id, reactions_json) of the sender's undeleted messages.
    pub fn reaction_state_of_sender(
        &self,
        conversation_id: &str,
        sender_id: &str,
        limit: usize,
    ) -> Result<Vec<(String, String)>> {
        let connection = self.read()?;
        let mut statement = connection.prepare_cached(
            "SELECT message_id, reactions_json FROM messages
             WHERE conversation_id = ?1 AND sender_id = ?2 AND deleted = 0
             ORDER BY created_at DESC, message_id DESC LIMIT ?3",
        )?;
        let rows = statement
            .query_map(params![conversation_id, sender_id, limit as i64], |row| {
                Ok((row.get(0)?, row.get(1)?))
            })?
            .collect::<rusqlite::Result<_>>()?;
        Ok(rows)
    }

    /// Newest first: when each message was written and edited, and whether it is deleted.
    pub fn message_versions(
        &self,
        conversation_id: &str,
        limit: usize,
    ) -> Result<Vec<(String, MessageVersion)>> {
        let connection = self.read()?;
        let mut statement = connection.prepare_cached(
            "SELECT message_id, created_at, edited_at, deleted FROM messages
             WHERE conversation_id = ?1
             ORDER BY created_at DESC, message_id DESC LIMIT ?2",
        )?;
        let rows = statement
            .query_map(params![conversation_id, limit as i64], |row| {
                let version = MessageVersion {
                    created_at: from_millis(row.get(1)?),
                    edited_at: optional_from_millis(row.get(2)?),
                    deleted: row.get(3)?,
                };
                Ok((row.get(0)?, version))
            })?
            .collect::<rusqlite::Result<_>>()?;
        Ok(rows)
    }

    /// (user_id, display name) of the senders and mentioned people in the newest `scan` messages.
    pub fn conversation_people(
        &self,
        conversation_id: &str,
        scan: usize,
    ) -> Result<Vec<(String, String)>> {
        let connection = self.read()?;
        let mut statement = connection.prepare_cached(
            "WITH recent AS (
                SELECT sender_id, sender_name, mentions_json FROM messages
                WHERE conversation_id = ?1 ORDER BY created_at DESC, message_id DESC LIMIT ?2)
             SELECT DISTINCT sender_id, sender_name FROM recent
             WHERE sender_id IS NOT NULL AND sender_name IS NOT NULL AND sender_name NOT LIKE 'orgid:%'
             UNION
             SELECT DISTINCT json_extract(mention.value, '$.user_id'), json_extract(mention.value, '$.name')
             FROM recent, json_each(CASE WHEN json_valid(mentions_json) THEN mentions_json ELSE '[]' END) AS mention
             WHERE json_extract(mention.value, '$.user_id') IS NOT NULL
               AND json_extract(mention.value, '$.name') IS NOT NULL",
        )?;
        let people = statement
            .query_map(params![conversation_id, scan as i64], |row| {
                Ok((row.get(0)?, row.get(1)?))
            })?
            .collect::<rusqlite::Result<_>>()?;
        Ok(people)
    }

    /// The name of everybody in a cached chat or message.
    pub fn known_names(&self) -> Result<Vec<String>> {
        let connection = self.read()?;
        let mut statement = connection.prepare(
            "SELECT display_name FROM chat_members
             UNION
             SELECT (SELECT sender_name FROM messages
                     WHERE sender_id = sender.id AND sender_name NOT IN ('', '?')
                       AND sender_name NOT LIKE 'orgid:%'
                     ORDER BY created_at DESC LIMIT 1)
             FROM (SELECT DISTINCT sender_id AS id FROM messages INDEXED BY messages_by_sender) sender",
        )?;
        let names = statement
            .query_map([], |row| row.get::<_, Option<String>>(0))?
            .filter_map(|name| name.transpose())
            .collect::<rusqlite::Result<_>>()?;
        Ok(names)
    }

    pub fn display_names(&self, user_ids: &[String]) -> Result<HashMap<String, String>> {
        if user_ids.is_empty() {
            return Ok(HashMap::new());
        }
        let connection = self.read()?;
        let mut statement = connection.prepare_cached(
            "SELECT value, COALESCE(
                 (SELECT display_name FROM chat_members
                  WHERE user_id = value AND display_name NOT IN ('', '?', ?2)
                    AND display_name NOT LIKE 'orgid:%' LIMIT 1),
                 (SELECT sender_name FROM messages
                  WHERE sender_id = value AND sender_name NOT IN ('', '?', ?2)
                    AND sender_name NOT LIKE 'orgid:%'
                  ORDER BY created_at DESC LIMIT 1))
             FROM (SELECT DISTINCT value FROM json_each(?1))",
        )?;
        let ids = serde_json::to_string(user_ids).unwrap_or_else(|_| "[]".to_owned());
        let rows = statement.query_map(params![ids, UNKNOWN_USER_NAME], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, Option<String>>(1)?))
        })?;
        let mut names = HashMap::new();
        for row in rows {
            if let (user_id, Some(name)) = row? {
                names.insert(user_id, name);
            }
        }
        Ok(names)
    }

    pub fn thread_has_sender(
        &self,
        conversation_id: &str,
        root_id: &str,
        user_id: &str,
    ) -> Result<bool> {
        let connection = self.read()?;
        let mut statement = connection.prepare_cached(
            "SELECT EXISTS (
                SELECT 1 FROM messages
                WHERE conversation_id = ?1 AND message_id = ?2 AND sender_id = ?3 AND deleted = 0
             ) OR EXISTS (
                SELECT 1 FROM messages
                WHERE conversation_id = ?1 AND reply_to_id = ?2 AND sender_id = ?3 AND deleted = 0
             )",
        )?;
        Ok(statement.query_row(params![conversation_id, root_id, user_id], |row| row.get(0))?)
    }

    pub fn message_count(&self, conversation_id: &str) -> Result<usize> {
        let connection = self.read()?;
        let mut statement = connection
            .prepare_cached("SELECT COUNT(*) FROM messages WHERE conversation_id = ?1")?;
        let count: i64 = statement.query_row([conversation_id], |row| row.get(0))?;
        Ok(count as usize)
    }

    /// Cached posts of a channel, without their replies.
    pub fn post_count(&self, channel_id: &str) -> Result<usize> {
        let connection = self.read()?;
        let mut statement = connection.prepare_cached(
            "SELECT COUNT(*) FROM messages WHERE conversation_id = ?1 AND reply_to_id IS NULL",
        )?;
        let count: i64 = statement.query_row([channel_id], |row| row.get(0))?;
        Ok(count as usize)
    }
}

/// Whether the stored row (`deleted`, `edited_at` in milliseconds) is a later version than
/// `listed`: edited later, or deleted while `listed` is not. Without a version column, changes that
/// touch neither (reactions) cannot be ordered.
fn upsert_messages_in_tx<'a>(
    transaction: &rusqlite::Transaction<'_>,
    messages: &'a [MessageRecord],
    plain_bodies: &[String],
    keep_newer: bool,
    written: &mut HashMap<(&'a str, &'a str), (bool, MessageRecord)>,
    kept: &mut HashSet<String>,
) -> Result<()> {
    let mut stored_row = transaction.prepare_cached(
        "SELECT deleted, edited_at, sender_name, body_html, sender_id FROM messages
         WHERE conversation_id = ?1 AND message_id = ?2",
    )?;
    let mut upsert = transaction.prepare_cached(&format!(
        "INSERT INTO messages ({MESSAGE_COLUMNS})
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17)
         ON CONFLICT (conversation_id, message_id) DO UPDATE SET
            reply_to_id = excluded.reply_to_id, sender_id = excluded.sender_id,
            sender_name = excluded.sender_name, created_at = excluded.created_at,
            edited_at = excluded.edited_at, deleted = excluded.deleted, body_html = excluded.body_html,
            attachments_json = excluded.attachments_json, reactions_json = excluded.reactions_json,
            mentions_json = excluded.mentions_json,
            sender_application_id = excluded.sender_application_id,
            subject = COALESCE(excluded.subject, messages.subject),
            importance = COALESCE(excluded.importance, messages.importance),
            call_event_json = excluded.call_event_json,
            links_json = CASE WHEN excluded.links_json IN ('', '[]')
                THEN messages.links_json ELSE excluded.links_json END
         WHERE messages.reply_to_id IS NOT excluded.reply_to_id
            OR messages.sender_id IS NOT excluded.sender_id
            OR messages.sender_name IS NOT excluded.sender_name
            OR messages.created_at IS NOT excluded.created_at
            OR messages.edited_at IS NOT excluded.edited_at
            OR messages.deleted IS NOT excluded.deleted
            OR messages.body_html IS NOT excluded.body_html
            OR messages.attachments_json IS NOT excluded.attachments_json
            OR messages.reactions_json IS NOT excluded.reactions_json
            OR messages.mentions_json IS NOT excluded.mentions_json
            OR messages.sender_application_id IS NOT excluded.sender_application_id
            OR (excluded.subject IS NOT NULL AND messages.subject IS NOT excluded.subject)
            OR (excluded.importance IS NOT NULL AND messages.importance IS NOT excluded.importance)
            OR messages.call_event_json IS NOT excluded.call_event_json
            OR (excluded.links_json NOT IN ('', '[]') AND messages.links_json IS NOT excluded.links_json)
         RETURNING {MESSAGE_COLUMNS}"
    ))?;
    let mut mark_shared = transaction.prepare_cached(MARK_SHARED_REPLY)?;
    let mut current = transaction.prepare_cached(&format!(
        "SELECT {MESSAGE_COLUMNS} FROM messages WHERE conversation_id = ?1 AND message_id = ?2"
    ))?;
    let mut limits: HashMap<&str, (Option<i64>, Option<i64>)> = HashMap::new();
    for (listed, body) in messages.iter().zip(plain_bodies) {
        let conversation_id = listed.conversation_id.as_str();
        let (cleared, retained_from) = match limits.get(conversation_id) {
            Some(known) => *known,
            None => {
                let known = (
                    cleared_until(transaction, conversation_id)?,
                    retention_until(transaction, conversation_id)?,
                );
                limits.insert(conversation_id, known);
                known
            }
        };
        let created_at = to_millis(listed.created_at);
        let is_cleared = cleared.is_some_and(|until| created_at <= until);
        let expired = retained_from.filter(|until| created_at <= *until);
        let leftover = match expired {
            Some(until) if !is_cleared && listed.reply_to_id.is_none() => {
                let replied =
                    messages.iter().any(|reply| {
                        reply.conversation_id == listed.conversation_id
                            && reply.reply_to_id.as_ref() == Some(&listed.message_id)
                            && to_millis(reply.created_at) > until
                    }) || has_reply_after(transaction, conversation_id, &listed.message_id, until)?;
                replied.then(|| without_content(listed))
            }
            _ => None,
        };
        if is_cleared || (expired.is_some() && leftover.is_none()) {
            kept.insert(listed.message_id.clone());
            continue;
        }
        let (message, body) = match &leftover {
            Some(leftover) => (leftover, ""),
            None => (listed, body.as_str()),
        };
        let mut stored_sender_id: Option<String> = None;
        let stored: Option<(bool, Option<i64>, Option<String>, String)> = stored_row
            .query_row(
                params![message.conversation_id, message.message_id],
                |row| {
                    stored_sender_id = row.get(4)?;
                    Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?))
                },
            )
            .optional()?;
        // Also from an older version: the mark is only ever added.
        let newly_shared = message.shared_in_main
            && message.reply_to_id.is_some()
            && mark_shared.execute(params![message.conversation_id, message.message_id])? > 0;
        let key = (listed.conversation_id.as_str(), listed.message_id.as_str());
        if keep_newer
            && stored
                .as_ref()
                .is_some_and(|(deleted, edited_at, _, _)| newer_than(*deleted, *edited_at, message))
        {
            kept.insert(message.message_id.clone());
            if newly_shared {
                let record = current.query_row(
                    params![message.conversation_id, message.message_id],
                    message_from_row,
                )?;
                written.entry(key).or_insert((false, record));
            }
            continue;
        }
        // The service sent no name again: keep the one that was looked up.
        let looked_up = stored
            .as_ref()
            .filter(|_| {
                message
                    .sender_name
                    .as_deref()
                    .unwrap_or_default()
                    .is_empty()
                    && message.sender_id == stored_sender_id
            })
            .and_then(|(_, _, sender_name, _)| resolved_name(sender_name.clone()));
        let named = looked_up.map(|name| MessageRecord {
            sender_name: Some(name),
            ..message.clone()
        });
        let record = named.as_ref().unwrap_or(message);
        let search_unchanged =
            stored
                .as_ref()
                .is_some_and(|(deleted, _, sender_name, body_html)| {
                    *deleted == message.deleted
                        && (message.deleted
                            || (sender_name.as_deref().unwrap_or_default()
                                == record.sender_name.as_deref().unwrap_or_default()
                                && *body_html == message.body_html))
                });
        let committed = upsert
            .query_row(
                params![
                    message.conversation_id,
                    message.message_id,
                    message.reply_to_id,
                    message.sender_id,
                    record.sender_name,
                    to_millis(message.created_at),
                    optional_to_millis(message.edited_at),
                    message.deleted,
                    message.body_html,
                    message.attachments_json,
                    message.reactions_json,
                    message.mentions_json,
                    message.sender_application_id,
                    message.links_json,
                    message.subject,
                    message.call_event_json,
                    message.importance.stored(),
                ],
                message_from_row,
            )
            .optional()?;
        let changed = match committed {
            // The stored row keeps what the listed one lacks, such as its links.
            None if newly_shared => Some(current.query_row(
                params![message.conversation_id, message.message_id],
                message_from_row,
            )?),
            committed => committed,
        };
        if let Some(record) = changed {
            match written.entry(key) {
                Entry::Occupied(mut entry) => entry.get_mut().1 = record,
                Entry::Vacant(entry) => {
                    entry.insert((stored.is_none(), record));
                }
            }
        }
        if !search_unchanged {
            index_message(transaction, record, body)?;
        }
    }
    Ok(())
}

fn newer_than(deleted: bool, edited_at: Option<i64>, listed: &MessageRecord) -> bool {
    (deleted && !listed.deleted) || edited_at > optional_to_millis(listed.edited_at)
}

fn message_from_row(row: &Row<'_>) -> rusqlite::Result<MessageRecord> {
    Ok(MessageRecord {
        conversation_id: row.get(0)?,
        message_id: row.get(1)?,
        reply_to_id: row.get(2)?,
        sender_id: row.get(3)?,
        // Rows of earlier versions can hold the id.
        sender_name: resolved_name(row.get(4)?),
        created_at: from_millis(row.get(5)?),
        edited_at: optional_from_millis(row.get(6)?),
        deleted: row.get(7)?,
        body_html: row.get(8)?,
        attachments_json: row.get(9)?,
        reactions_json: row.get(10)?,
        mentions_json: row.get(11)?,
        sender_application_id: row.get(12)?,
        links_json: row.get(13)?,
        subject: row.get(14)?,
        call_event_json: row.get(15)?,
        importance: MessageImportance::from_stored(row.get::<_, Option<String>>(16)?.as_deref()),
        shared_in_main: false,
    })
}

/// The `+` keeps SQLite off the index that is sorted by time but reads every message of the chat:
/// only the few call events are wanted, and they have an index of their own.
fn saved_recordings_sql(filter: &str) -> String {
    format!(
        "SELECT message_id, created_at, json_extract(call_event_json, '$.recording.url'),
                json_extract(call_event_json, '$.recording.name'),
                json_extract(call_event_json, '$.duration_seconds'),
                (SELECT MAX(began.created_at) FROM messages began
                 WHERE began.conversation_id = ready.conversation_id
                   AND began.created_at <= ready.created_at
                   AND began.call_event_json IS NOT NULL
                   AND json_valid(began.call_event_json)
                   AND json_extract(began.call_event_json, '$.phase') = 'RecordingStarted'
                   AND json_extract(began.call_event_json, '$.call_id')
                       = json_extract(ready.call_event_json, '$.call_id')),
                json_extract(call_event_json, '$.recording.organizer_id')
         FROM messages ready
         WHERE conversation_id = ?1 AND deleted = 0 AND {filter}
           AND call_event_json IS NOT NULL AND json_valid(call_event_json)
           AND json_extract(call_event_json, '$.phase') = 'RecordingSaved'
           AND json_extract(call_event_json, '$.recording.url') IS NOT NULL
         ORDER BY +created_at DESC, message_id DESC"
    )
}

#[cfg(test)]
mod tests {
    use chrono::TimeZone;

    use super::*;

    fn at(minute: u32) -> DateTime<Utc> {
        Utc.with_ymd_and_hms(2026, 4, 10, 9, minute, 0).unwrap()
    }

    fn sample_message(id: &str, minute: u32, body_html: &str) -> MessageRecord {
        MessageRecord {
            conversation_id: "c".to_owned(),
            message_id: id.to_owned(),
            reply_to_id: None,
            sender_id: Some("user-ada".to_owned()),
            sender_name: Some("Ada".to_owned()),
            created_at: at(minute),
            edited_at: None,
            deleted: false,
            body_html: body_html.to_owned(),
            attachments_json: "[]".to_owned(),
            reactions_json: "[]".to_owned(),
            mentions_json: "[]".to_owned(),
            sender_application_id: None,
            links_json: "[]".to_owned(),
            subject: None,
            call_event_json: None,
            importance: MessageImportance::Normal,
            shared_in_main: false,
        }
    }

    #[test]
    fn a_deleted_message_is_answered_while_a_reply_is_left() {
        let store = Store::open_in_memory().unwrap();
        let gone = |id: &str| MessageRecord {
            deleted: true,
            ..sample_message(id, 1, "")
        };
        let reply = |id: &str, root: &str, deleted| MessageRecord {
            reply_to_id: Some(root.to_owned()),
            deleted,
            ..sample_message(id, 2, "hello")
        };
        let deletes = [gone("alone"), gone("answered"), gone("only-gone-replies")];
        store.upsert_messages(&deletes).unwrap();
        store
            .upsert_messages(&[
                reply("r1", "answered", false),
                reply("r2", "only-gone-replies", true),
            ])
            .unwrap();
        let answered = store.answered_deletes("c", &deletes).unwrap();
        assert_eq!(answered, HashSet::from(["answered".to_owned()]));
    }

    #[test]
    fn a_search_through_a_whole_conversation_uses_its_index() {
        let store = Store::open_in_memory().unwrap();
        for (sql, index) in [
            (super::HAS_MESSAGE_FROM, "messages_by_sender_time"),
            (super::RECORDING_EVENTS, "messages_by_call_event"),
            (super::CALL_EVENTS_NAMING, "messages_by_call_event"),
        ] {
            let plan = explain_plan(&store, sql);
            assert!(plan.iter().any(|line| line.contains(index)), "{plan:?}");
        }
    }

    #[test]
    fn unread_messages_are_counted_without_reading_them() {
        let store = Store::open_in_memory().unwrap();
        let plan = explain_plan(&store, super::COUNT_MESSAGES_AFTER);
        assert!(
            plan[0].contains("USING COVERING INDEX messages_by_unread"),
            "{plan:?}"
        );
    }

    fn explain_plan(store: &Store, sql: &str) -> Vec<String> {
        let connection = store.read().unwrap();
        let mut statement = connection
            .prepare(&format!("EXPLAIN QUERY PLAN {sql}"))
            .unwrap();
        let parameters = vec![rusqlite::types::Null; statement.parameter_count()];
        statement
            .query_map(rusqlite::params_from_iter(parameters), |row| {
                row.get::<_, String>(3)
            })
            .unwrap()
            .collect::<rusqlite::Result<Vec<_>>>()
            .unwrap()
    }

    #[test]
    fn recordings_of_a_chat_are_found_without_reading_its_messages() {
        let store = Store::open_in_memory().unwrap();
        let plan = explain_plan(
            &store,
            &super::saved_recordings_sql("created_at BETWEEN ?2 AND ?3"),
        );
        let searches: Vec<&String> = plan.iter().filter(|s| s.starts_with("SEARCH")).collect();
        assert_eq!(searches.len(), 2, "{plan:?}");
        assert!(
            searches
                .iter()
                .all(|s| s.contains("messages_by_call_event")),
            "{plan:?}"
        );
    }

    #[test]
    fn upsert_waits_for_another_wal_writer_before_reading() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("cache.sqlite3");
        let store = Store::open(&path).unwrap();
        let other = Store::open(&path).unwrap();
        let message = sample_message("m1", 1, "<p>before</p>");
        store
            .upsert_messages(std::slice::from_ref(&message))
            .unwrap();

        // Another process holds the WAL writer lock while committing a newer body.
        // Our upsert must wait before reading its snapshot, not try to promote a
        // stale deferred read into a write after the other process commits.
        let mut connection = other.lock().unwrap();
        let transaction = connection.transaction().unwrap();
        transaction
            .execute("UPDATE messages SET body_html = '<p>competing</p>'", [])
            .unwrap();
        std::thread::scope(|scope| {
            let (started, waiting) = std::sync::mpsc::channel();
            let store = &store;
            let message = &message;
            let pending = scope.spawn(move || {
                started.send(()).unwrap();
                store.upsert_messages(std::slice::from_ref(message))
            });
            waiting.recv().unwrap();
            std::thread::sleep(std::time::Duration::from_millis(100));
            transaction.commit().unwrap();
            pending.join().unwrap().unwrap();
        });
        let saved = store.messages_by_id("c", &["m1".to_owned()]).unwrap();
        assert_eq!(saved["m1"], message);
    }

    #[test]
    fn upsert_reports_actual_committed_changes_after_another_writer() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("cache.sqlite3");
        let store = Store::open(&path).unwrap();
        let other = Store::open(&path).unwrap();
        store
            .lock()
            .unwrap()
            .execute(
                "INSERT INTO chats (id, kind, title) VALUES ('c', 'group', 'C')",
                [],
            )
            .unwrap();

        let original = sample_message("m1", 1, "<p>before</p>");
        let mut deleted = original.clone();
        deleted.deleted = true;
        deleted.body_html.clear();
        let first = store
            .upsert_message_changes(std::slice::from_ref(&deleted), false)
            .unwrap();
        assert_eq!(first.added, [deleted.clone()]);
        assert!(first.updated.is_empty());
        // The refresh sees a matching deletion marker, then a different writer
        // commits an old copy, so the resulting deletion must still be reported.
        let initial = store.messages_by_id("c", &["m1".to_owned()]).unwrap();
        assert_eq!(initial["m1"], deleted);
        other.upsert_messages(&[original]).unwrap();
        assert_eq!(store.search_messages("before", None, 10).unwrap().len(), 1);
        let changes = store
            .upsert_message_changes(std::slice::from_ref(&deleted), false)
            .unwrap();
        assert!(changes.added.is_empty());
        assert_eq!(changes.updated, [deleted.clone()]);
        assert!(
            store
                .search_messages("before", None, 10)
                .unwrap()
                .is_empty()
        );

        let repeated = store.upsert_message_changes(&[deleted], false).unwrap();
        assert!(repeated.added.is_empty());
        assert!(repeated.updated.is_empty());
    }

    #[test]
    fn unchanged_upsert_skips_rewrites_and_fts5_churn_while_edits_update_index() {
        let store = Store::open_in_memory().unwrap();
        store
            .lock()
            .unwrap()
            .execute(
                "INSERT INTO chats (id, kind, title) VALUES ('c', 'group', 'C')",
                [],
            )
            .unwrap();
        let mut msg = sample_message("m1", 1, "<p>Quarterly budget review</p>");
        store.upsert_messages(std::slice::from_ref(&msg)).unwrap();
        assert_eq!(store.search_messages("budget", None, 10).unwrap().len(), 1);

        let before = store.lock().unwrap().total_changes();
        // Exact repeat: neither messages nor FTS5 should be modified.
        store.upsert_messages(std::slice::from_ref(&msg)).unwrap();
        let after_repeat = store.lock().unwrap().total_changes();
        assert_eq!(after_repeat, before, "unchanged upsert must make 0 writes");
        assert_eq!(store.search_messages("budget", None, 10).unwrap().len(), 1);

        // Reaction-only update: only the messages row changes (1 write), FTS5 is untouched.
        msg.reactions_json = r#"[{"reactionType":"like"}]"#.to_owned();
        store.upsert_messages(std::slice::from_ref(&msg)).unwrap();
        let after_reaction = store.lock().unwrap().total_changes();
        assert_eq!(
            after_reaction - after_repeat,
            1,
            "non-searchable field update must not reindex FTS5"
        );
        assert_eq!(store.search_messages("budget", None, 10).unwrap().len(), 1);

        // Markup-only change with identical plain text: messages updates (1 write), FTS5 skips delete+insert.
        msg.body_html = "<div>Quarterly   budget\nreview</div>".to_owned();
        store.upsert_messages(std::slice::from_ref(&msg)).unwrap();
        let after_markup = store.lock().unwrap().total_changes();
        assert_eq!(
            after_markup - after_reaction,
            1,
            "identical plain text must not rewrite FTS5"
        );
        assert_eq!(store.search_messages("budget", None, 10).unwrap().len(), 1);

        // Actual searchable edit updates FTS5.
        msg.body_html = "<p>Revised roadmap</p>".to_owned();
        msg.sender_name = Some("Grace".to_owned());
        store.upsert_messages(std::slice::from_ref(&msg)).unwrap();
        assert!(
            store
                .search_messages("budget", None, 10)
                .unwrap()
                .is_empty()
        );
        assert_eq!(
            store
                .search_messages("from:Grace roadmap", None, 10)
                .unwrap()
                .len(),
            1
        );

        // Deleting removes it from FTS5, and re-upserting the deleted row does 0 writes.
        msg.deleted = true;
        store.upsert_messages(std::slice::from_ref(&msg)).unwrap();
        assert!(
            store
                .search_messages("roadmap", None, 10)
                .unwrap()
                .is_empty()
        );
        let after_delete = store.lock().unwrap().total_changes();
        store.upsert_messages(std::slice::from_ref(&msg)).unwrap();
        assert_eq!(store.lock().unwrap().total_changes(), after_delete);
    }

    #[test]
    fn messages_pagination_seeks_index_for_both_before_and_latest_queries() {
        let store = Store::open_in_memory().unwrap();
        let batch = vec![
            sample_message("m1", 1, "<p>one</p>"),
            sample_message("m2", 2, "<p>two</p>"),
            sample_message("m3", 2, "<p>three</p>"),
            sample_message("m4", 4, "<p>four</p>"),
            sample_message("m5", 5, "<p>five</p>"),
        ];
        store.upsert_messages(&batch).unwrap();

        let latest: Vec<String> = store
            .messages("c", None, 2)
            .unwrap()
            .into_iter()
            .map(|m| m.message_id)
            .collect();
        assert_eq!(latest, ["m4", "m5"]);

        let older: Vec<String> = store
            .messages("c", Some(at(4)), 2)
            .unwrap()
            .into_iter()
            .map(|m| m.message_id)
            .collect();
        assert_eq!(older, ["m2", "m3"]);

        let oldest: Vec<String> = store
            .messages("c", Some(at(2)), 2)
            .unwrap()
            .into_iter()
            .map(|m| m.message_id)
            .collect();
        assert_eq!(oldest, ["m1"]);

        let plan_with_before = explain_plan(
            &store,
            "SELECT message_id FROM messages
             WHERE conversation_id = 'c' AND created_at < 1000
             ORDER BY created_at DESC, message_id DESC LIMIT 20",
        );
        assert!(
            plan_with_before
                .iter()
                .any(|line| line.contains("messages_by_conversation_time")
                    && line.contains("created_at<?")),
            "expected index seek on created_at: {plan_with_before:?}"
        );
        assert!(
            !plan_with_before
                .iter()
                .any(|line| line.contains("TEMP B-TREE")),
            "unexpected temp sort: {plan_with_before:?}"
        );

        let plan_without_before = explain_plan(
            &store,
            "SELECT message_id FROM messages
             WHERE conversation_id = 'c'
             ORDER BY created_at DESC, message_id DESC LIMIT 20",
        );
        assert!(
            plan_without_before
                .iter()
                .any(|line| line.contains("messages_by_conversation_time")
                    && line.contains("conversation_id=?")),
            "expected index seek on conversation_id: {plan_without_before:?}"
        );
        assert!(
            !plan_without_before
                .iter()
                .any(|line| line.contains("TEMP B-TREE")),
            "unexpected temp sort: {plan_without_before:?}"
        );

        let plan_recent_chats = explain_plan(
            &store,
            "SELECT id FROM chats ORDER BY last_message_at DESC, id LIMIT 50",
        );
        assert!(
            plan_recent_chats
                .iter()
                .any(|line| line.contains("chats_by_last_message_id")),
            "expected chats_by_last_message_id scan: {plan_recent_chats:?}"
        );
        assert!(
            !plan_recent_chats
                .iter()
                .any(|line| line.contains("TEMP B-TREE")),
            "unexpected temp sort for recent_chats: {plan_recent_chats:?}"
        );

        let plan_avatars = explain_plan(
            &store,
            "SELECT value FROM json_each('[\"u1\"]')
             WHERE NOT EXISTS (
                 SELECT 1 FROM avatars
                 WHERE avatars.user_id = json_each.value AND avatars.fetched_at >= 100
             )",
        );
        assert!(
            plan_avatars
                .iter()
                .any(|line| line.contains("SEARCH avatars USING PRIMARY KEY (user_id=?)")),
            "expected primary-key lookup on avatars: {plan_avatars:?}"
        );
    }
}
