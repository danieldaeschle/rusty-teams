use rusqlite::{Connection, OptionalExtension, Transaction, params};

use crate::error::Result;
use crate::models::{ConversationHit, MessageRecord, SearchHit};
use crate::store::{Store, json_ids};
use crate::text::plain_text;
use crate::time::from_millis;

const SNIPPET_TOKENS: i64 = 12;
const SENDER_FILTER: &str = "from:";
// Removed conversations keep their cached history, but must not take a slot in the result limit.
const LISTED_CONVERSATION: &str = "(k.conversation_id IN (SELECT id FROM chats)
    OR k.conversation_id IN (SELECT id FROM channels))";

pub const HIGHLIGHT_START: char = '\u{1}';
pub const HIGHLIGHT_END: char = '\u{2}';

pub(crate) fn index_message(
    connection: &Connection,
    message: &MessageRecord,
    body: &str,
) -> Result<()> {
    let existing: Option<i64> = connection
        .prepare_cached(
            "SELECT id FROM search_keys WHERE conversation_id = ?1 AND message_id = ?2",
        )?
        .query_row(
            params![message.conversation_id, message.message_id],
            |row| row.get(0),
        )
        .optional()?;
    if body.is_empty() {
        if let Some(id) = existing {
            connection
                .prepare_cached("DELETE FROM message_search WHERE rowid = ?1")?
                .execute([id])?;
            connection
                .prepare_cached("DELETE FROM search_keys WHERE id = ?1")?
                .execute([id])?;
        }
        return Ok(());
    }
    let sender = message.sender_name.as_deref().unwrap_or_default();
    let id = match existing {
        Some(id) => {
            let current: Option<(String, String)> = connection
                .prepare_cached("SELECT body, sender FROM message_search WHERE rowid = ?1")?
                .query_row([id], |row| Ok((row.get(0)?, row.get(1)?)))
                .optional()?;
            if current
                .as_ref()
                .is_some_and(|(indexed_body, indexed_sender)| {
                    indexed_body == body && indexed_sender == sender
                })
            {
                return Ok(());
            }
            connection
                .prepare_cached("DELETE FROM message_search WHERE rowid = ?1")?
                .execute([id])?;
            id
        }
        None => {
            connection
                .prepare_cached(
                    "INSERT INTO search_keys (conversation_id, message_id) VALUES (?1, ?2)",
                )?
                .execute(params![message.conversation_id, message.message_id])?;
            connection.last_insert_rowid()
        }
    };
    connection
        .prepare_cached("INSERT INTO message_search (rowid, body, sender) VALUES (?1, ?2, ?3)")?
        .execute(params![id, body, sender])?;
    Ok(())
}

pub(crate) fn backfill(transaction: &Transaction<'_>) -> Result<()> {
    let mut statement = transaction.prepare(
        "SELECT conversation_id, message_id, sender_name, body_html FROM messages WHERE deleted = 0",
    )?;
    let rows = statement
        .query_map([], |row| {
            Ok(MessageRecord {
                conversation_id: row.get(0)?,
                message_id: row.get(1)?,
                sender_name: row.get(2)?,
                body_html: row.get(3)?,
                ..MessageRecord::default()
            })
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    for message in &rows {
        let body = plain_text(&message.body_html);
        index_message(transaction, message, &body)?;
    }
    Ok(())
}

/// Prefix-AND query. `from:name` filters on the sender. `None` when nothing searchable is left.
fn match_expression(query: &str) -> Option<String> {
    let terms: Vec<String> = query
        .split_whitespace()
        .filter_map(|word| {
            let (column, text) = match word.strip_prefix(SENDER_FILTER) {
                Some(rest) => ("sender : ", rest),
                None => ("", word),
            };
            text.chars()
                .any(char::is_alphanumeric)
                .then(|| format!("{column}\"{}\"*", text.replace('"', "\"\"")))
        })
        .collect();
    (!terms.is_empty()).then(|| terms.join(" "))
}

impl Store {
    /// Newest first. Snippets wrap matches in `HIGHLIGHT_START` and `HIGHLIGHT_END`.
    pub fn search_messages(
        &self,
        query: &str,
        conversation_id: Option<&str>,
        limit: usize,
    ) -> Result<Vec<SearchHit>> {
        let Some(expression) = match_expression(query) else {
            return Ok(Vec::new());
        };
        let connection = self.read()?;
        let mut statement = connection.prepare_cached(&format!(
            "SELECT k.conversation_id, k.message_id, m.sender_name, m.created_at,
                    snippet(message_search, 0, char({}), char({}), '...', {SNIPPET_TOKENS})
             FROM message_search
             JOIN search_keys k ON k.id = message_search.rowid
             JOIN messages m ON m.conversation_id = k.conversation_id AND m.message_id = k.message_id
             WHERE message_search MATCH ?1
               AND message_search.rowid IN (
                   SELECT k.id FROM message_search
                   JOIN search_keys k ON k.id = message_search.rowid
                   JOIN messages m ON m.conversation_id = k.conversation_id AND m.message_id = k.message_id
                   WHERE message_search MATCH ?1 AND (?2 IS NULL OR k.conversation_id = ?2)
                     AND {LISTED_CONVERSATION}
                   ORDER BY m.created_at DESC LIMIT ?3)
             ORDER BY m.created_at DESC",
            HIGHLIGHT_START as u32, HIGHLIGHT_END as u32
        ))?;
        let hits = statement
            .query_map(params![expression, conversation_id, limit as i64], |row| {
                Ok(SearchHit {
                    conversation_id: row.get(0)?,
                    message_id: row.get(1)?,
                    sender_name: row.get(2)?,
                    created_at: from_millis(row.get(3)?),
                    snippet: row.get(4)?,
                })
            })?
            .collect::<rusqlite::Result<_>>()?;
        Ok(hits)
    }

    /// Like `search_messages`, restricted to `conversation_ids` before the limit applies.
    pub fn search_messages_in(
        &self,
        query: &str,
        conversation_ids: &[String],
        limit: usize,
    ) -> Result<Vec<SearchHit>> {
        let Some(expression) = match_expression(query) else {
            return Ok(Vec::new());
        };
        let connection = self.read()?;
        let mut statement = connection.prepare_cached(&format!(
            "SELECT k.conversation_id, k.message_id, m.sender_name, m.created_at,
                    snippet(message_search, 0, char({}), char({}), '...', {SNIPPET_TOKENS})
             FROM message_search
             JOIN search_keys k ON k.id = message_search.rowid
             JOIN messages m ON m.conversation_id = k.conversation_id AND m.message_id = k.message_id
             WHERE message_search MATCH ?1
               AND message_search.rowid IN (
                   SELECT k.id FROM message_search
                   JOIN search_keys k ON k.id = message_search.rowid
                   JOIN messages m ON m.conversation_id = k.conversation_id AND m.message_id = k.message_id
                   WHERE message_search MATCH ?1 AND k.conversation_id IN (SELECT value FROM json_each(?2))
                     AND {LISTED_CONVERSATION}
                   ORDER BY m.created_at DESC LIMIT ?3)
             ORDER BY m.created_at DESC",
            HIGHLIGHT_START as u32, HIGHLIGHT_END as u32
        ))?;
        let hits = statement
            .query_map(
                params![expression, json_ids(conversation_ids), limit as i64],
                |row| {
                    Ok(SearchHit {
                        conversation_id: row.get(0)?,
                        message_id: row.get(1)?,
                        sender_name: row.get(2)?,
                        created_at: from_millis(row.get(3)?),
                        snippet: row.get(4)?,
                    })
                },
            )?
            .collect::<rusqlite::Result<_>>()?;
        Ok(hits)
    }

    pub fn search_conversations(&self, query: &str, limit: usize) -> Result<Vec<ConversationHit>> {
        let Some(expression) = match_expression(query).filter(|_| !query.contains(SENDER_FILTER))
        else {
            return Ok(Vec::new());
        };
        let connection = self.read()?;
        let mut statement = connection.prepare_cached(
            "SELECT conversation_id, title FROM title_search WHERE title_search MATCH ?1 ORDER BY rank LIMIT ?2",
        )?;
        let hits = statement
            .query_map(params![expression, limit as i64], |row| {
                Ok(ConversationHit {
                    conversation_id: row.get(0)?,
                    title: row.get(1)?,
                })
            })?
            .collect::<rusqlite::Result<_>>()?;
        Ok(hits)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn expression_quotes_and_prefixes_every_word() {
        assert_eq!(match_expression("bud pla").unwrap(), "\"bud\"* \"pla\"*");
        assert_eq!(
            match_expression("from:ada rep\"ort").unwrap(),
            "sender : \"ada\"* \"rep\"\"ort\"*"
        );
    }

    #[test]
    fn expression_drops_punctuation_only_words() {
        assert!(match_expression("- ::").is_none());
        assert!(match_expression("   ").is_none());
    }
}
