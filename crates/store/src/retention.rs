use rusqlite::{Connection, OptionalExtension, Transaction, TransactionBehavior, params};

use crate::chat_history::delete_messages_where;
use crate::error::Result;
use crate::models::MessageRecord;
use crate::store::Store;

/// Messages up to `?2` that go. A first post that newer replies hang on stays, without its text.
const EXPIRED: &str = "conversation_id = ?1 AND created_at <= ?2
    AND (reply_to_id IS NOT NULL OR message_id NOT IN (
        SELECT reply.reply_to_id FROM messages reply
        WHERE reply.conversation_id = ?1 AND reply.created_at > ?2
          AND reply.reply_to_id IS NOT NULL))";

const EMPTY_LIST: &str = "[]";

impl Store {
    /// Applies the retention policy of the organization: per conversation the time in milliseconds
    /// up to which its content is gone. An earlier time than the known one changes nothing.
    /// `changed` gets each conversation that lost something shown.
    pub fn apply_retention(
        &self,
        retained_from: &[(String, i64)],
        mut changed: impl FnMut(&str),
    ) -> Result<()> {
        for (conversation_id, until) in retained_from {
            if self
                .retention_until(conversation_id)?
                .is_some_and(|known| known >= *until)
            {
                continue;
            }
            let mut connection = self.lock()?;
            let transaction =
                connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
            transaction.execute(
                "INSERT INTO message_retention (conversation_id, retained_from) VALUES (?1, ?2)
                 ON CONFLICT (conversation_id) DO UPDATE SET
                    retained_from = max(retained_from, excluded.retained_from)",
                params![conversation_id, until],
            )?;
            let deleted = delete_messages_where(&transaction, EXPIRED, conversation_id, *until)?;
            let emptied = empty_old_posts(&transaction, conversation_id, *until)?;
            let line = hide_expired_line(&transaction, conversation_id)?;
            transaction.commit()?;
            drop(connection);
            if deleted || emptied || line {
                changed(conversation_id);
            }
        }
        Ok(())
    }

    /// The time in milliseconds up to which the retention policy removed the conversation's content.
    pub fn retention_until(&self, conversation_id: &str) -> Result<Option<i64>> {
        retention_until(&*self.read()?, conversation_id)
    }
}

pub(crate) fn retention_until(
    connection: &Connection,
    conversation_id: &str,
) -> Result<Option<i64>> {
    Ok(connection
        .prepare_cached("SELECT retained_from FROM message_retention WHERE conversation_id = ?1")?
        .query_row([conversation_id], |row| row.get(0))
        .optional()?)
}

pub(crate) fn has_reply_after(
    connection: &Connection,
    conversation_id: &str,
    root_id: &str,
    after: i64,
) -> Result<bool> {
    Ok(connection
        .prepare_cached(
            "SELECT EXISTS (SELECT 1 FROM messages
             WHERE conversation_id = ?1 AND reply_to_id = ?2 AND created_at > ?3)",
        )?
        .query_row(params![conversation_id, root_id, after], |row| row.get(0))?)
}

/// What is left of an old post that newer replies hang on.
pub(crate) fn without_content(post: &MessageRecord) -> MessageRecord {
    MessageRecord {
        conversation_id: post.conversation_id.clone(),
        message_id: post.message_id.clone(),
        sender_id: post.sender_id.clone(),
        sender_name: post.sender_name.clone(),
        sender_application_id: post.sender_application_id.clone(),
        created_at: post.created_at,
        deleted: true,
        attachments_json: EMPTY_LIST.to_owned(),
        reactions_json: EMPTY_LIST.to_owned(),
        mentions_json: EMPTY_LIST.to_owned(),
        links_json: EMPTY_LIST.to_owned(),
        ..MessageRecord::default()
    }
}

/// A chat whose last message is too old keeps its place in the list with an empty line. The line's
/// time moves to the policy's, so that the listing, which still names the message, is older.
pub(crate) fn hide_expired_line(transaction: &Transaction<'_>, chat_id: &str) -> Result<bool> {
    let Some(until) = retention_until(transaction, chat_id)? else {
        return Ok(false);
    };
    let hidden = transaction
        .prepare_cached(
            "UPDATE chats SET preview_at = ?2, last_message_preview = NULL,
                last_message_sender_id = NULL, last_message_sender_name = NULL,
                last_message_deleted = 0
             WHERE id = ?1 AND (
                (preview_at <= ?2 AND (last_message_preview IS NOT NULL OR last_message_deleted))
                OR (preview_at IS NULL AND last_message_at <= ?2))",
        )?
        .execute(params![chat_id, until])?;
    Ok(hidden > 0)
}

fn empty_old_posts(
    transaction: &Transaction<'_>,
    conversation_id: &str,
    until: i64,
) -> Result<bool> {
    let old = "conversation_id = ?1 AND created_at <= ?2 AND NOT deleted";
    for sql in [
        format!(
            "DELETE FROM message_search WHERE rowid IN (
                SELECT id FROM search_keys WHERE conversation_id = ?1 AND message_id IN (
                    SELECT message_id FROM messages WHERE {old}))"
        ),
        format!(
            "DELETE FROM search_keys WHERE conversation_id = ?1 AND message_id IN (
                SELECT message_id FROM messages WHERE {old})"
        ),
    ] {
        transaction.execute(&sql, params![conversation_id, until])?;
    }
    let emptied = transaction.execute(
        &format!(
            "UPDATE messages SET deleted = 1, edited_at = NULL, body_html = '',
                attachments_json = ?3, reactions_json = ?3, mentions_json = ?3,
                links_json = ?3, subject = NULL, call_event_json = NULL
             WHERE {old}"
        ),
        params![conversation_id, until, EMPTY_LIST],
    )?;
    Ok(emptied > 0)
}
